// Package api — HTTP-интерфейс verification backend (Фаза 0, mock).
//
//   - GET  /api/unit/{id}        — статус, счётчик, risk (то видит покупатель)
//   - POST /api/scan             — фиксация скана {unit_id, lat, lon, ts?, source?}
//   - GET  /api/unit/{id}/proof  — Merkle-прут против batch_root
//   - POST /api/redeem           — погашение {unit_id, claim_code}
//   - GET  /                     — web-checker (PWA-каркас)
package api

import (
	"bytes"
	"crypto/hmac"
	"crypto/sha256"
	"embed"
	"encoding/hex"
	"encoding/json"
	"errors"
	"fmt"
	"log"
	"net/http"
	"os"
	"sort"
	"strconv"
	"strings"
	"time"

	"geocoin.parts/backend/internal/chain"
	"geocoin.parts/backend/internal/node"
	"geocoin.parts/backend/internal/risk"
)

//go:embed web/index.html
var webCheckerFS embed.FS

//go:embed web/assets
var webAssetsFS embed.FS

//go:embed web/brands
var webBrandsFS embed.FS

var webChecker, _ = webCheckerFS.ReadFile("web/index.html")

// HasBrand сообщает, есть ли вшитый бренд-профиль чекера (web/brands/<name>).
func HasBrand(name string) bool {
	if name == "" {
		return false
	}
	st, err := webBrandsFS.ReadDir("web/brands/" + name)
	return err == nil && len(st) > 0
}

// injectBrand добавляет CSS/JS бренд-профиля в HTML чекера.
func injectBrand(html []byte, name string) []byte {
	if !HasBrand(name) {
		return html
	}
	head := []byte("<link rel=\"stylesheet\" href=\"/brand/brand.css\">\n<script src=\"/brand/brand.js\" defer></script>\n")
	i := bytes.Index(html, []byte("</head>"))
	if i < 0 {
		return html
	}
	out := make([]byte, 0, len(html)+len(head))
	out = append(out, html[:i]...)
	out = append(out, head...)
	out = append(out, html[i:]...)
	return out
}

var (
	demoScanHTML = []byte("<!-- demo-scan disabled: run backend with -demo-scan -->")
	// демо-блок в index.html: кнопка и функция demoScan()
	demoScanOpen  = []byte("<!--DEMO-SCAN-BEGIN-->")
	demoScanClose = []byte("<!--DEMO-SCAN-END-->")
)

// stripDemoScan убирает кнопку/функцию «Демо-скан» из HTML (прод-режим).
func stripDemoScan(html []byte) []byte {
	out := make([]byte, 0, len(html))
	rest := html
	for {
		i := bytes.Index(rest, demoScanOpen)
		if i < 0 {
			out = append(out, rest...)
			break
		}
		j := bytes.Index(rest[i:], demoScanClose)
		if j < 0 {
			out = append(out, rest...)
			break
		}
		out = append(out, rest[:i]...)
		out = append(out, demoScanHTML...)
		rest = rest[i+j+len(demoScanClose):]
	}
	return out
}

type Server struct {
	Chain    *chain.Chain
	ScanLog  string                 // путь к JSONL-логу сканов
	DemoScan bool                   // показывать кнопку «Демо-скан» и принимать demo-сканы (-demo-scan)
	Custody  *chain.CustodyRegistry // custody «Завод → Дилер» (Фаза 1)
	Brand    string                 // бренд-профиль чекера (-brand): web/brands/<name>

	// Якорение в L1 (опционально, -anchor): состояние/чекпоинты учётного сайдчейна
	Anchor          *node.Anchorer
	AnchorRoot      string       // последнее ЗАКРЕПЛЁННОЕ state_root (hex, пусто — ничего)
	BaseRoot        string       // batch_root — база состояния до первого чекпоинта
	PendingBaseline bool         // batch_root ещё не закреплён
	Pending         []receipt    // погашения, ожидающие чекпоинта
	CustodyPending  []custodyRec // custody-события, ожидающие чекпоинта

	// Seals — «печати» партий: batch_id → чекпоинт L1 (переживает рестарт).
	Seals    map[string]BatchSeal
	sealPath string

	// Защита /api/scan: лимиты на unit_id и на адрес сканера + опциональный
	// подписанный токен сканера (-scan-key). Координаты — единственный вход,
	// который влияет на risk score, поэтому он не должен быть безграничным.
	ScanKey       []byte
	ScanLimitUnit *rateLimiter
	ScanLimitIP   *rateLimiter
}

// SetScanProtection включает лимиты сканов (0 — выключить конкретный лимит) и,
// если задан hex-ключ, требует HMAC-токен сканера.
func (s *Server) SetScanProtection(perUnit, perIP int, window time.Duration, keyHex string) error {
	if window <= 0 {
		window = time.Minute
	}
	s.ScanLimitUnit = newRateLimiter(window, perUnit)
	s.ScanLimitIP = newRateLimiter(window, perIP)
	if keyHex != "" {
		key, err := hex.DecodeString(strings.TrimSpace(keyHex))
		if err != nil || len(key) < 16 {
			return errors.New("scan-key: ожидается hex длиной не меньше 32 символов (16 байт)")
		}
		s.ScanKey = key
	}
	return nil
}

// SetSealPath задаёт файл печатей партий; вызывается до LoadSeals.
func (s *Server) SetSealPath(p string) { s.sealPath = p }

// LoadSeals восстанавливает печати партий после перезапуска.
func (s *Server) LoadSeals() {
	s.Seals = map[string]BatchSeal{}
	if s.sealPath == "" {
		return
	}
	raw, err := os.ReadFile(s.sealPath)
	if err != nil {
		return
	}
	_ = json.Unmarshal(raw, &s.Seals)
}

func (s *Server) saveSeals() {
	if s.sealPath == "" {
		return
	}
	raw, err := json.MarshalIndent(s.Seals, "", "  ")
	if err != nil {
		return
	}
	_ = os.WriteFile(s.sealPath, raw, 0o600)
}

// sealBatches — после успешного чекпоинта фиксирует, что все текущие партии
// вошли в state_root (их корни включены в receiptsRoot).
func (s *Server) sealBatches(txid string) {
	if s.Anchor == nil {
		return
	}
	if s.Seals == nil {
		s.Seals = map[string]BatchSeal{}
	}
	changed := false
	for id := range s.Chain.Batches {
		if _, ok := s.Seals[id]; ok {
			continue
		}
		s.Seals[id] = BatchSeal{
			BatchID: id, Checkpoint: s.Anchor.NextHeight - 1,
			TxID: txid, SidechainID: s.Anchor.GenesisHash, SealedAt: time.Now().Unix(),
		}
		changed = true
	}
	if changed {
		s.saveSeals()
	}
}

// custodyRec — custody-событие для state_root.
type custodyRec struct {
	Target  string
	To      string
	Country string
	TS      int64
}

// receipt — погашение для следующего чекпоинта.
type receipt struct {
	UnitID string
	TS     int64
}

// receiptsRoot — корень состояния для якорения:
// SHA-256("geocoin:parts:state:v1" || batch_root || N || SHA-256(последняя запись))
func (s *Server) receiptsRoot() string {
	h := sha256.New()
	h.Write([]byte("geocoin:parts:state:v1"))
	if s.BaseRoot != "" {
		b, _ := hex.DecodeString(s.BaseRoot)
		h.Write(b)
	}
	var last [32]byte
	for _, r := range s.Pending {
		u, _ := hex.DecodeString(r.UnitID)
		sum := sha256.Sum256(append(append([]byte("geocoin:parts:redeem:v1"), u...), []byte(fmt.Sprint(r.TS))...))
		last = sum
	}
	h.Write([]byte(fmt.Sprint(len(s.Pending))))
	h.Write(last[:])
	var lastCust [32]byte
	for _, ce := range s.CustodyPending {
		sum := sha256.Sum256(append(append(append([]byte("geocoin:parts:custody:v1"), []byte(ce.Target)...), []byte(ce.To+ce.Country)...), []byte(fmt.Sprint(ce.TS))...))
		lastCust = sum
	}
	h.Write([]byte(fmt.Sprint(len(s.CustodyPending))))
	h.Write(lastCust[:])
	// Корни всех загруженных партий: batch_id становится доказуемым в L1 —
	// любой может пересчитать merkle-дерево batch.json и сверить с якорем.
	batchIDs := make([]string, 0, len(s.Chain.Batches))
	for id := range s.Chain.Batches {
		batchIDs = append(batchIDs, id)
	}
	sort.Strings(batchIDs)
	for _, id := range batchIDs {
		b := s.Chain.Batches[id]
		h.Write([]byte("geocoin:parts:batch:v1"))
		h.Write([]byte(id))
		h.Write(b.Root[:])
	}
	return hex.EncodeToString(h.Sum(nil))
}

// flushPending якорит накопленное состояние очередным чекпоинтом.
func (s *Server) FlushPending() (string, error) {
	root := s.receiptsRoot()
	txid, err := s.Anchor.AnchorState(root)
	if err != nil {
		return "", err
	}
	s.AnchorRoot = root
	s.PendingBaseline = false
	s.Pending = nil
	s.CustodyPending = nil
	s.sealBatches(txid)
	return txid, nil
}

// pendingWork — есть ли что якорить.
func (s *Server) HasPendingWork() bool {
	return s.Anchor != nil && (s.PendingBaseline || len(s.Pending) > 0 || len(s.CustodyPending) > 0)
}

func (s *Server) Router() *http.ServeMux {
	mux := http.NewServeMux()
	mux.HandleFunc("GET /api/unit/{id}", s.handleUnit)
	mux.HandleFunc("GET /api/unit-by-code/{code}", s.handleUnitByCode)
	mux.HandleFunc("GET /u/{id}", s.handleWeb)
	mux.HandleFunc("GET /r/{code}", s.handleWeb)
	mux.HandleFunc("GET /batch/{id}", s.handleWeb)
	mux.HandleFunc("GET /api/batch/{id}", s.handleBatch)
	mux.HandleFunc("GET /api/batch/{id}/finance", s.handleBatchFinance)
	mux.HandleFunc("GET /api/unit/{id}/proof", s.handleProof)
	mux.HandleFunc("POST /api/scan", s.handleScan)
	mux.HandleFunc("POST /api/redeem", s.handleRedeem)
	mux.HandleFunc("POST /api/anchor", s.handleAnchor)
	mux.HandleFunc("POST /api/custody/transfer", s.handleCustodyTransfer)
	mux.HandleFunc("GET /", s.handleWeb)
	return mux
}

// handleAnchor — принудительный чекпоинт накопленных погашений в L1.
func (s *Server) handleAnchor(w http.ResponseWriter, r *http.Request) {
	if s.Anchor == nil {
		writeJSON(w, httpResp{OK: false, Error: "ANCHORING_DISABLED", Message: "Запустите backend с -anchor"}, 400)
		return
	}
	root := s.receiptsRoot()
	txid, err := s.FlushPending()
	if err != nil {
		writeJSON(w, httpResp{OK: false, Error: "ANCHOR_FAILED", Message: err.Error()}, 502)
		return
	}
	writeJSON(w, map[string]any{
		"ok": true, "state_root": root, "txid": txid,
		"sidechain_id": s.Anchor.GenesisHash, "checkpoint_height": s.Anchor.NextHeight - 1,
	})
}

// handleCustodyTransfer — перевод прав (партия или единица) дилеру с геозоной.
// Dev-режим Фазы 1: подпись operations имитируется; на проде — operations quorum.
func (s *Server) handleCustodyTransfer(w http.ResponseWriter, r *http.Request) {
	var req struct {
		BatchID string `json:"batch_id,omitempty"`
		Label   string `json:"label,omitempty"`
		UnitID  string `json:"unit_id,omitempty"`
		From    string `json:"from,omitempty"`
		Zone    struct {
			DealerID string          `json:"dealer_id"`
			Country  string          `json:"country"`
			Name     json.RawMessage `json:"name"` // строка ИЛИ объект {ru,en,de,es,zh}
			Lat      float64         `json:"lat"`
			Lon      float64         `json:"lon"`
			RadiusKm float64         `json:"radius_km"`
		} `json:"zone"`
	}
	if err := json.NewDecoder(r.Body).Decode(&req); err != nil {
		http.Error(w, err.Error(), 400)
		return
	}
	if req.Zone.DealerID == "" {
		writeJSON(w, httpResp{OK: false, Error: "BAD_REQUEST", Message: "zone.dealer_id обязателен"}, 400)
		return
	}
	zone := chain.DealerZone{
		DealerID: req.Zone.DealerID, Country: req.Zone.Country,
		Lat: req.Zone.Lat, Lon: req.Zone.Lon, RadiusKm: req.Zone.RadiusKm,
	}
	// name: строка (fallback) или карта локализаций {ru:…, en:…, …}
	if len(req.Zone.Name) > 0 {
		var one string
		if json.Unmarshal(req.Zone.Name, &one) == nil {
			zone.Name = one
		} else {
			var many map[string]string
			if json.Unmarshal(req.Zone.Name, &many) == nil {
				zone.Names = many
				zone.Name = many["ru"]
				if zone.Name == "" {
					zone.Name = many["en"]
				}
			}
		}
	}
	ts := time.Now().Unix()
	var target string
	switch {
	case req.UnitID != "":
		var uid [32]byte
		b, err := hex.DecodeString(strings.ToLower(req.UnitID))
		if err != nil || len(b) != 32 {
			writeJSON(w, httpResp{OK: false, Error: "BAD_UNIT", Message: "Некорректный unit_id"}, 400)
			return
		}
		copy(uid[:], b)
		var bid [32]byte
		for _, batch := range s.Chain.Batches {
			if _, ok := batch.Units[uid]; ok {
				copy(bid[:], mustHex(batch.ID))
				break
			}
		}
		s.Custody.TransferUnit(uid, bid, zone, ts)
		target = "unit:" + req.UnitID
		s.CustodyPending = append(s.CustodyPending, custodyRec{Target: target, To: zone.DealerID, Country: zone.Country, TS: ts})
	default:
		var bid [32]byte
		var found bool
		for _, batch := range s.Chain.Batches {
			if req.BatchID != "" && batch.ID == strings.ToLower(req.BatchID) {
				copy(bid[:], mustHex(batch.ID))
				found = true
				break
			}
			if req.Label != "" && batch.Label == req.Label {
				copy(bid[:], mustHex(batch.ID))
				found = true
				break
			}
		}
		if !found {
			writeJSON(w, httpResp{OK: false, Error: "BAD_BATCH", Message: "Партия не найдена (batch_id или label)"}, 404)
			return
		}
		s.Custody.Transfer(bid, req.From, zone, ts)
		target = "batch:" + hex.EncodeToString(bid[:])
		// custody-событие — в очередь чекпоинта состояния L1
		s.CustodyPending = append(s.CustodyPending, custodyRec{Target: target, To: zone.DealerID, Country: zone.Country, TS: ts})
	}
	writeJSON(w, map[string]any{"ok": true, "target": target, "holder": zone.DealerID, "zone": zone})
}

func mustHex(s string) []byte {
	b, _ := hex.DecodeString(s)
	return b
}

// unitState — ответ для покупателя (тот же JSON, что рендерит web-checker).
type unitState struct {
	UnitID     string `json:"unit_id"`
	Found      bool   `json:"found"`
	Status     string `json:"status"` // issued | redeemed | unknown
	RedeemedAt int64  `json:"redeemed_at,omitempty"`
	BatchID    string `json:"batch_id,omitempty"`
	BatchRoot  string `json:"batch_root,omitempty"`
	// Метаданные партии (те же поля, что задаёт batch-studio при выпуске):
	Item             string         `json:"item,omitempty"`
	IssueAddress     string         `json:"issue_address,omitempty"`
	RecipientName    string         `json:"recipient_name,omitempty"`
	RecipientAddress string         `json:"recipient_address,omitempty"`
	ScansTotal       int            `json:"scans_total"`
	Scans24h         int            `json:"scans_24h"`
	RiskScore        int            `json:"risk_score"`
	Flags            []string       `json:"flags"`
	Message          string         `json:"message"`
	Custody          map[string]any `json:"custody,omitempty"`
	BatchAnchor      *BatchSeal     `json:"batch_anchor,omitempty"` // «запечатано в L1»
}

// BatchSeal — привязка партии к чекпоинту L1 (первое включение batch_root
// в state_root якорения).
type BatchSeal struct {
	BatchID     string `json:"batch_id"`
	Checkpoint  uint64 `json:"checkpoint"`
	TxID        string `json:"txid"`
	SidechainID string `json:"sidechain_id"`
	SealedAt    int64  `json:"sealed_at"`
}

func (s *Server) unitState(id string, now int64) unitState {
	st := unitState{UnitID: id, Flags: []string{}}
	var uid [32]byte
	b, err := hex.DecodeString(id)
	if err != nil || len(b) != 32 {
		st.Message = "Некорректный unit_id"
		return st
	}
	copy(uid[:], b)
	spent, redeemedAt, batchID, found := s.Chain.Status(uid)
	if !found {
		st.Message = "Единица не найдена в якоренных батчах (подделка или другая сеть)"
		return st
	}
	st.Found = true
	st.BatchID = batchID
	st.BatchRoot = s.Chain.BatchRootHex(batchID)
	if b := s.Chain.Batches[batchID]; b != nil {
		st.Item = b.Item
		st.IssueAddress = b.IssueAddress
		st.RecipientName = b.RecipientName
		st.RecipientAddress = b.RecipientAddress
	}
	if seal, ok := s.Seals[batchID]; ok {
		seal.BatchID = batchID
		st.BatchAnchor = &seal
	}
	if spent {
		st.Status = "redeemed"
		st.RedeemedAt = redeemedAt
		st.RiskScore = 100
		st.Flags = append(st.Flags, "already_redeemed")
		st.Message = "Код уже был погашен. Высокий риск подделки (клонированная этикетка)."
		return st
	}
	st.Status = "issued"

	// custody: путь товара и допустимый регион текущего владельца
	var zone *chain.DealerZone
	if s.Custody != nil {
		var bid [32]byte
		copy(bid[:], mustHex(batchID))
		if bc, ok := s.Custody.HolderForUnit(uid, bid); ok {
			cust := map[string]any{
				"holder": bc.Holder,
				"since":  bc.LastChange,
			}
			if bc.Zone != nil {
				zone = bc.Zone
				cust["zone"] = map[string]any{
					"dealer_id": bc.Zone.DealerID, "name": bc.Zone.Name,
					"names":   bc.Zone.Names,
					"country": bc.Zone.Country, "lat": bc.Zone.Lat,
					"lon": bc.Zone.Lon, "radius_km": bc.Zone.RadiusKm,
				}
			}
			path := make([]map[string]any, 0, len(bc.History))
			for _, ev := range bc.History {
				path = append(path, map[string]any{
					"from": ev.From, "to": ev.To, "ts": ev.TS,
					"country": ev.Zone.Country, "name": ev.Zone.Name,
					"names": ev.Zone.Names,
				})
			}
			cust["path"] = path
			st.Custody = cust
		}
	}

	// риск по сканам: точечное чтение из Pebble, откат на JSONL-лог,
	// если дисковое состояние выключено
	recs := []chain.ScanRecord{}
	if s.Chain != nil && s.Chain.Store != nil {
		if got, err := s.Chain.Store.Scans(id); err == nil {
			recs = got
		}
	} else {
		_ = chain.ScanLines(s.ScanLog, func(r chain.ScanRecord) error {
			if r.UnitID == id {
				recs = append(recs, r)
			}
			return nil
		})
	}
	st.ScansTotal = len(recs)
	dayAgo := now - 24*3600
	seen := map[string]bool{}
	for _, r := range recs {
		if r.TS >= dayAgo && r.Source != "dealer" {
			key := fmt.Sprintf("%.1f:%.1f", r.Lat, r.Lon)
			if !seen[key] {
				seen[key] = true
				st.Scans24h++
			}
		}
	}
	st.RiskScore, st.Flags = risk.Evaluate(recs, now, zone)
	switch {
	case contains(st.Flags, "custody_critical"):
		st.Message = "КРИТИЧЕСКАЯ АНОМАЛИЯ: товар вне региона официального дистрибьютора и есть признаки клонирования. Рекомендовано расследование и freeze партии."
	case contains(st.Flags, "geo_velocity"):
		st.Message = "ВНИМАНИЕ: сканы из географически невозможных точек. Код, вероятно, клонирован."
	case contains(st.Flags, "scan_count_red", "scan_count_yellow"):
		st.Message = "Подозрительная активность: этот код проверяли " + strconv.Itoa(st.Scans24h) + " раз за сутки."
	case contains(st.Flags, "custody_mismatch"):
		st.Message = "Серый импорт или подделка: товар числится за официальным дистрибьютором, но отсканирован вне его региона."
	default:
		st.Message = "Оригинал. Выпущено производителем, ещё не активирован."
	}
	return st
}

func contains(list []string, vals ...string) bool {
	for _, v := range vals {
		for _, x := range list {
			if x == v {
				return true
			}
		}
	}
	return false
}

func (s *Server) handleUnit(w http.ResponseWriter, r *http.Request) {
	id := r.PathValue("id")
	writeJSON(w, s.unitState(strings.ToLower(id), time.Now().Unix()))
}

func (s *Server) handleProof(w http.ResponseWriter, r *http.Request) {
	var uid [32]byte
	b, err := hex.DecodeString(r.PathValue("id"))
	if err != nil || len(b) != 32 {
		http.Error(w, "bad unit id", 400)
		return
	}
	copy(uid[:], b)
	proof, batchID, ok := s.Chain.Proof(uid)
	if !ok {
		http.Error(w, "unit not found", 404)
		return
	}
	ph := make([]string, 0, len(proof))
	for _, p := range proof {
		ph = append(ph, hex.EncodeToString(p[:]))
	}
	writeJSON(w, map[string]any{"batch_id": batchID, "batch_root": s.Chain.BatchRootHex(batchID), "proof": ph})
}

func (s *Server) handleScan(w http.ResponseWriter, r *http.Request) {
	var req struct {
		UnitID string  `json:"unit_id"`
		Lat    float64 `json:"lat"`
		Lon    float64 `json:"lon"`
		TS     int64   `json:"ts,omitempty"`
		Source string  `json:"source,omitempty"`
	}
	if err := json.NewDecoder(r.Body).Decode(&req); err != nil {
		http.Error(w, err.Error(), 400)
		return
	}
	req.UnitID = strings.ToLower(req.UnitID)
	if req.Lat < -90 || req.Lat > 90 || req.Lon < -180 || req.Lon > 180 {
		writeJSON(w, httpResp{OK: false, Error: "INVALID_COORDINATES", Message: "lat/lon вне допустимого диапазона"}, 400)
		return
	}
	now := req.TS
	if now == 0 {
		now = time.Now().Unix()
	}
	if req.Source == "" {
		req.Source = "public"
	}
	// токен сканера (если включён): HMAC по координатам и метке времени,
	// чтобы координаты нельзя было подбросить из чужого браузера
	if len(s.ScanKey) > 0 {
		token := strings.ToLower(strings.TrimSpace(r.Header.Get("X-Scan-Token")))
		if token == "" {
			writeJSON(w, httpResp{OK: false, Error: "SCAN_TOKEN_REQUIRED", Message: "сканы принимаются только с подписью сканера"}, 401)
			return
		}
		if drift := time.Now().Unix() - now; drift > 300 || drift < -300 {
			writeJSON(w, httpResp{OK: false, Error: "SCAN_TOKEN_INVALID", Message: "метка времени скана вне окна ±5 минут"}, 401)
			return
		}
		if !hmac.Equal([]byte(token), []byte(scanToken(s.ScanKey, req.UnitID, req.Lat, req.Lon, now))) {
			writeJSON(w, httpResp{OK: false, Error: "SCAN_TOKEN_INVALID", Message: "подпись сканера не совпадает"}, 401)
			return
		}
	}
	// лимиты: один unit_id не может набирать сканы бесконечно, один адрес —
	// флудить по всей базе
	if ok, wait := s.ScanLimitUnit.allow(req.UnitID, time.Now()); !ok {
		w.Header().Set("Retry-After", fmt.Sprint(wait))
		writeJSON(w, httpResp{OK: false, Error: "SCAN_RATE_LIMITED", Message: "слишком много сканов этой упаковки, попробуйте позже"}, 429)
		return
	}
	if ok, wait := s.ScanLimitIP.allow(clientIP(r), time.Now()); !ok {
		w.Header().Set("Retry-After", fmt.Sprint(wait))
		writeJSON(w, httpResp{OK: false, Error: "SCAN_RATE_LIMITED", Message: "слишком много сканов с этого адреса, попробуйте позже"}, 429)
		return
	}
	b, err := hex.DecodeString(req.UnitID)
	if err != nil || len(b) != 32 {
		http.Error(w, "bad unit_id", 400)
		return
	}
	rec := chain.ScanRecord{
		UnitID: req.UnitID, TS: now, Lat: req.Lat, Lon: req.Lon, Source: req.Source,
	}
	if s.Chain != nil && s.Chain.Store != nil {
		if err := s.Chain.Store.AddScan(rec); err != nil {
			http.Error(w, err.Error(), 500)
			return
		}
	}
	if s.ScanLog != "" { // JSONL остаётся журналом аудита (append-only)
		if err := chain.AppendScan(s.ScanLog, rec); err != nil {
			http.Error(w, err.Error(), 500)
			return
		}
	}
	writeJSON(w, s.unitState(req.UnitID, now))
}

func (s *Server) handleRedeem(w http.ResponseWriter, r *http.Request) {
	var req struct {
		UnitID    string `json:"unit_id"`
		ClaimCode string `json:"claim_code"`
	}
	if err := json.NewDecoder(r.Body).Decode(&req); err != nil {
		http.Error(w, err.Error(), 400)
		return
	}
	req.UnitID = strings.ToLower(req.UnitID)
	b, err := hex.DecodeString(req.UnitID)
	if err != nil || len(b) != 32 {
		http.Error(w, "bad unit_id", 400)
		return
	}
	var uid [32]byte
	copy(uid[:], b)

	// claim_code: каноническая форма — Base58 без дефисов (регистр сохраняется!)
	code := strings.NewReplacer("-", "", " ", "").Replace(req.ClaimCode)

	now := time.Now().Unix()
	err = s.Chain.Redeem(uid, code, now)
	switch {
	case errors.Is(err, chain.ErrAlreadySpent):
		writeJSON(w, httpResp{OK: false, Error: "UNIT_ALREADY_SPENT", Message: "Код уже был погашен. Высокий риск подделки."}, 409)
	case errors.Is(err, chain.ErrBadClaimCode):
		writeJSON(w, httpResp{OK: false, Error: "BAD_CLAIM_CODE", Message: "Код не совпадает с заявленным хешем."}, 403)
	case errors.Is(err, chain.ErrBadProof):
		writeJSON(w, httpResp{OK: false, Error: "BAD_PROOF", Message: "Merkle-прут не подтверждает принадлежность батчу."}, 403)
	case errors.Is(err, chain.ErrUnitNotFound):
		writeJSON(w, httpResp{OK: false, Error: "UNIT_NOT_FOUND", Message: "Единица не найдена."}, 404)
	case err != nil:
		log.Printf("redeem: %v", err)
		http.Error(w, "internal", 500)
	default:
		st := s.unitState(req.UnitID, now)
		writeJSON(w, httpResp{OK: true, Message: "Товар активирован первым владельцем. Жизненный цикл закрыт.", Unit: st})
		// якорение: погашение уходит в очередь чекпоинта L1
		if s.Anchor != nil {
			s.Pending = append(s.Pending, receipt{UnitID: req.UnitID, TS: now})
			if txid, err := s.FlushPending(); err != nil {
				log.Printf("anchor deferred: %v", err) // интервал/подтверждение — уйдёт следующим тиком
			} else {
				log.Printf("чекпоинт L1 отправлен: txid=%s", txid)
			}
		}
	}
}

type httpResp struct {
	OK      bool      `json:"ok"`
	Error   string    `json:"error,omitempty"`
	Message string    `json:"message,omitempty"`
	Unit    unitState `json:"unit,omitempty"`
}

// handleBatch — карточка партии: метаданные + «печать» в L1 (для /batch/{id}
// и глубоких ссылок из эксплорера).
func (s *Server) handleBatch(w http.ResponseWriter, r *http.Request) {
	id := strings.ToLower(r.PathValue("id"))
	b, ok := s.Chain.Batches[id]
	if !ok {
		writeJSON(w, httpResp{OK: false, Error: "BATCH_NOT_FOUND", Message: "Партия не найдена."}, 404)
		return
	}
	resp := map[string]any{
		"ok": true, "batch_id": id, "batch_root": s.Chain.BatchRootHex(id),
		"label": b.Label, "item": b.Item, "units": len(b.Units),
		"issue_address":  b.IssueAddress,
		"recipient_name": b.RecipientName, "recipient_address": b.RecipientAddress,
	}
	if seal, ok := s.Seals[id]; ok {
		resp["anchor"] = seal
	}
	writeJSON(w, resp)
}

// handleBatchFinance — товарное состояние партии для финансового контура:
// счётчики погашений, текущая custody и список погашенных единиц с
// гео-принадлежностью. Служит источником истины для эскроу/траншей/
// ретро-бонусов (см. services/finance, docs/FINANCE_MVP_RU.md).
func (s *Server) handleBatchFinance(w http.ResponseWriter, r *http.Request) {
	id := strings.ToLower(r.PathValue("id"))
	b, ok := s.Chain.Batches[id]
	if !ok {
		writeJSON(w, httpResp{OK: false, Error: "BATCH_NOT_FOUND", Message: "Партия не найдена."}, 404)
		return
	}
	type redemption struct {
		UnitID  string `json:"unit_id"`
		TS      int64  `json:"ts"`
		Holder  string `json:"holder"`
		Country string `json:"country"`
	}
	reds := make([]redemption, 0, len(b.SpentAt))
	for unitID, ts := range b.SpentAt {
		holder, country := "", ""
		if bc, ok := s.Custody.HolderForUnit(unitID, batchKey(id)); ok {
			holder = bc.Holder
			if bc.Zone != nil {
				country = bc.Zone.Country
			}
		}
		reds = append(reds, redemption{
			UnitID: hex.EncodeToString(unitID[:]), TS: ts,
			Holder: holder, Country: country,
		})
	}
	sort.Slice(reds, func(i, j int) bool { return reds[i].TS < reds[j].TS })
	resp := map[string]any{
		"ok": true, "batch_id": id, "label": b.Label, "item": b.Item,
		"units_total": len(b.Units), "units_redeemed": len(b.SpentAt),
		"redemptions": reds,
	}
	if bc, ok := s.Custody.ByBatch(batchKey(id)); ok {
		cust := map[string]any{"holder": bc.Holder, "since_ts": bc.LastChange}
		if bc.Zone != nil {
			cust["zone"] = bc.Zone.DealerID
			cust["zone_name"] = bc.Zone.Name
			cust["country"] = bc.Zone.Country
		}
		resp["custody"] = cust
	}
	writeJSON(w, resp)
}

// batchKey — hex batch_id → [32]byte (для custody-реестра).
func batchKey(hexID string) [32]byte {
	var k [32]byte
	raw, err := hex.DecodeString(hexID)
	if err == nil && len(raw) == 32 {
		copy(k[:], raw)
	}
	return k
}

// handleUnitByCode — поиск unit_id по секретному коду (для глубоких ссылок
// scratch-QR: страница /r/{code} подставляет юнит в поле погашения).
func (s *Server) handleUnitByCode(w http.ResponseWriter, r *http.Request) {
	code := strings.NewReplacer("-", "", " ", "").Replace(r.PathValue("code"))
	uid, batchID, ok := s.Chain.FindUnitByCode(code)
	if !ok {
		writeJSON(w, httpResp{OK: false, Error: "UNIT_NOT_FOUND", Message: "Единица по коду не найдена."}, 404)
		return
	}
	writeJSON(w, map[string]any{
		"ok": true, "unit_id": hex.EncodeToString(uid[:]), "batch_id": batchID,
	})
}

func (s *Server) handleWeb(w http.ResponseWriter, r *http.Request) {
	if r.URL.Path == "/" || strings.HasPrefix(r.URL.Path, "/u/") || strings.HasPrefix(r.URL.Path, "/r/") || strings.HasPrefix(r.URL.Path, "/batch/") {
		w.Header().Set("Content-Type", "text/html; charset=utf-8")
		page := webChecker
		if !s.DemoScan {
			page = stripDemoScan(page)
		}
		if s.Brand != "" {
			page = injectBrand(page, s.Brand)
		}
		_, _ = w.Write(page)
		return
	}
	if strings.HasPrefix(r.URL.Path, "/brand/") && s.Brand != "" {
		name := strings.TrimPrefix(r.URL.Path, "/brand/")
		if name == "" || strings.Contains(name, "..") {
			http.NotFound(w, r)
			return
		}
		raw, err := webBrandsFS.ReadFile("web/brands/" + s.Brand + "/" + name)
		if err != nil {
			http.NotFound(w, r)
			return
		}
		switch {
		case strings.HasSuffix(name, ".css"):
			w.Header().Set("Content-Type", "text/css; charset=utf-8")
		case strings.HasSuffix(name, ".js"):
			w.Header().Set("Content-Type", "text/javascript; charset=utf-8")
		case strings.HasSuffix(name, ".svg"):
			w.Header().Set("Content-Type", "image/svg+xml")
		case strings.HasSuffix(name, ".png"):
			w.Header().Set("Content-Type", "image/png")
		case strings.HasSuffix(name, ".woff2"):
			w.Header().Set("Content-Type", "font/woff2")
		}
		w.Header().Set("Cache-Control", "public, max-age=3600")
		_, _ = w.Write(raw)
		return
	}
	if strings.HasPrefix(r.URL.Path, "/assets/") {
		name := strings.TrimPrefix(r.URL.Path, "/assets/")
		if strings.Contains(name, "..") || strings.Contains(name, "/") {
			http.NotFound(w, r)
			return
		}
		raw, err := webAssetsFS.ReadFile("web/assets/" + name)
		if err != nil {
			http.NotFound(w, r)
			return
		}
		switch {
		case strings.HasSuffix(name, ".png"):
			w.Header().Set("Content-Type", "image/png")
		case strings.HasSuffix(name, ".woff2"):
			w.Header().Set("Content-Type", "font/woff2")
		}
		w.Header().Set("Cache-Control", "public, max-age=86400")
		_, _ = w.Write(raw)
		return
	}
	http.NotFound(w, r)
}

func writeJSON(w http.ResponseWriter, v any, code ...int) {
	w.Header().Set("Content-Type", "application/json; charset=utf-8")
	if len(code) > 0 {
		w.WriteHeader(code[0])
	}
	_ = json.NewEncoder(w).Encode(v)
}
