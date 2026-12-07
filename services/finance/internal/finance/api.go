// HTTP-интерфейс финансового контура.
//
//      POST /api/finance/escrow               — создать эскроу-договор (DvP)
//      POST /api/finance/escrow/{id}/lock     — зафиксировать депозит
//      POST /api/finance/escrow/{id}/release  — выплатить производителю
//      POST /api/finance/escrow/{id}/cancel   — отменить, вернуть депозит
//      POST /api/finance/installment          — создать рассрочку (транши)
//      POST /api/finance/installment/{id}/pay — выплатить транш {tranche: n}
//      POST /api/finance/bonus                — создать ретро-бонусы (пул+гео)
//      POST /api/finance/bonus/{id}/payout    — выплатить начисленное
//      POST /api/finance/checkpoint           — чекпоинт журнала контура
//      GET  /api/finance/state                — снимок для панели (KPI, списки)
//      GET  /api/finance/contract/{id}        — карточка договора
//      GET  /api/finance/reports              — список settlement-отчётов
//      GET  /reports/{file}                   — скачать JSON/CSV отчёт
//      POST /api/finance/demo/transfer        — (демо) приёмка партии
//      POST /api/finance/demo/redeem          — (демо) N погашений в стране
package finance

import (
        "encoding/json"
        "errors"
        "fmt"
        "net/http"
        "os"
        "path/filepath"
        "strconv"
        "strings"
        "time"
)

type httpResp struct {
        OK      bool   `json:"ok"`
        Error   string `json:"error,omitempty"`
        Message string `json:"message,omitempty"`
}

func writeJSON(w http.ResponseWriter, v any, code int) {
        w.Header().Set("Content-Type", "application/json; charset=utf-8")
        w.WriteHeader(code)
        _ = json.NewEncoder(w).Encode(v)
}

func fail(w http.ResponseWriter, code int, errCode, msg string) {
        writeJSON(w, httpResp{OK: false, Error: errCode, Message: msg}, code)
}

// Server — HTTP-сервер финансового контура.
type Server struct {
        Eng    *Engine
        Demo   bool   // флаг -demo: кнопки симуляции в панели
        Source string // описание источника для панели: URL backend'а или "demo"
}

func (s *Server) Router() *http.ServeMux {
        mux := http.NewServeMux()
        mux.HandleFunc("POST /api/finance/escrow", s.handleCreateEscrow)
        mux.HandleFunc("POST /api/finance/escrow/{id}/lock", s.handleEscrowLock)
        mux.HandleFunc("POST /api/finance/escrow/{id}/release", s.handleEscrowRelease)
        mux.HandleFunc("POST /api/finance/escrow/{id}/cancel", s.handleEscrowCancel)
        mux.HandleFunc("POST /api/finance/installment", s.handleCreateInstallment)
        mux.HandleFunc("POST /api/finance/installment/{id}/pay", s.handleTranchePay)
        mux.HandleFunc("POST /api/finance/bonus", s.handleCreateBonus)
        mux.HandleFunc("POST /api/finance/bonus/{id}/payout", s.handleBonusPayout)
        mux.HandleFunc("POST /api/finance/checkpoint", s.handleCheckpoint)
        mux.HandleFunc("GET /api/finance/state", s.handleState)
        mux.HandleFunc("GET /api/finance/contract/{id}", s.handleContract)
        mux.HandleFunc("GET /api/finance/reports", s.handleReports)
        mux.HandleFunc("GET /reports/{file}", s.handleReportFile)
        mux.HandleFunc("POST /api/finance/demo/transfer", s.handleDemoTransfer)
        mux.HandleFunc("POST /api/finance/demo/redeem", s.handleDemoRedeem)
        mux.HandleFunc("GET /", s.handleWeb)
        return mux
}

type zoneReq struct {
        DealerID string `json:"dealer_id"`
        Name     string `json:"name"`
        Country  string `json:"country"`
}

type escrowReq struct {
        BatchID      string  `json:"batch_id"`
        Currency     string  `json:"currency"`
        SumMajor     float64 `json:"sum_major"` // сумма в мажорных единицах (для удобства ввода)
        Manufacturer string  `json:"manufacturer"`
        Distributor  string  `json:"distributor"`
        Zone         zoneReq `json:"zone"`
        AutoRelease  *bool   `json:"auto_release"`
        TermDays     int     `json:"term_days,omitempty"`
}

func (r *escrowReq) validate() error {
        if r.BatchID == "" || r.Manufacturer == "" || r.Distributor == "" {
                return errors.New("заполните batch_id, manufacturer, distributor")
        }
        if r.SumMajor <= 0 {
                return errors.New("сумма договора должна быть положительной")
        }
        if r.Currency == "" {
                r.Currency = DefaultCurrency
        }
        if len(r.Currency) != 3 {
                return errors.New("currency: трёхбуквенный код ISO-4217")
        }
        if r.Zone.DealerID == "" {
                return errors.New("заполните геозону дистрибьютора (zone.dealer_id)")
        }
        return nil
}

func moneyFromMajor(major float64) Money {
        return Money(int64(major*100 + 0.5))
}

func (s *Server) handleCreateEscrow(w http.ResponseWriter, r *http.Request) {
        var req escrowReq
        if err := json.NewDecoder(r.Body).Decode(&req); err != nil {
                fail(w, 400, "BAD_JSON", err.Error())
                return
        }
        if err := req.validate(); err != nil {
                fail(w, 400, "VALIDATION", err.Error())
                return
        }
        auto := true
        if req.AutoRelease != nil {
                auto = *req.AutoRelease
        }
        c := &Contract{
                Kind: KindEscrow, BatchID: req.BatchID, Currency: req.Currency,
                Sum:          moneyFromMajor(req.SumMajor),
                Manufacturer: req.Manufacturer, Distributor: req.Distributor,
                Zone: Zone(req.Zone), AutoRelease: auto, Status: StatusDraft,
        }
        created := s.Eng.store.Create(c)
        // сразу сверяем с учётным контуром: партия могла уже быть у дистрибьютора
        _ = s.Eng.Reconcile(created.ID)
        s.writeContract(w, created.ID)
}

func (s *Server) handleEscrowLock(w http.ResponseWriter, r *http.Request) {
        id := r.PathValue("id")
        if err := s.Eng.LockEscrow(id); err != nil {
                fail(w, 409, "LOCK_FAILED", err.Error())
                return
        }
        s.writeContract(w, id)
}

func (s *Server) handleEscrowRelease(w http.ResponseWriter, r *http.Request) {
        id := r.PathValue("id")
        entry, err := s.Eng.ReleaseEscrow(id)
        if err != nil {
                fail(w, 409, "RELEASE_FAILED", err.Error())
                return
        }
        writeJSON(w, map[string]any{"ok": true, "entry": entry}, 200)
}

func (s *Server) handleEscrowCancel(w http.ResponseWriter, r *http.Request) {
        id := r.PathValue("id")
        var req struct {
                Reason string `json:"reason"`
        }
        _ = json.NewDecoder(r.Body).Decode(&req)
        if req.Reason == "" {
                req.Reason = "отмена оператором"
        }
        if err := s.Eng.CancelEscrow(id, req.Reason); err != nil {
                fail(w, 409, "CANCEL_FAILED", err.Error())
                return
        }
        s.writeContract(w, id)
}

type installmentReq struct {
        escrowReq
        Tranches []struct {
                RedeemPct int `json:"redeem_pct"`
                PayPct    int `json:"pay_pct"`
        } `json:"tranches"`
}

func (s *Server) handleCreateInstallment(w http.ResponseWriter, r *http.Request) {
        var req installmentReq
        if err := json.NewDecoder(r.Body).Decode(&req); err != nil {
                fail(w, 400, "BAD_JSON", err.Error())
                return
        }
        if err := req.validate(); err != nil {
                fail(w, 400, "VALIDATION", err.Error())
                return
        }
        if len(req.Tranches) == 0 {
                fail(w, 400, "VALIDATION", "укажите транши: [{redeem_pct, pay_pct}, ...]")
                return
        }
        sumPct := 0
        for _, t := range req.Tranches {
                sumPct += t.PayPct
        }
        if sumPct != 100 {
                fail(w, 400, "VALIDATION", fmt.Sprintf("сумма pay_pct траншей должна быть 100 (сейчас %d)", sumPct))
                return
        }
        c := &Contract{
                Kind: KindInstallment, BatchID: req.BatchID, Currency: req.Currency,
                Sum:          moneyFromMajor(req.SumMajor),
                Manufacturer: req.Manufacturer, Distributor: req.Distributor,
                Zone: Zone(req.Zone), TermDays: req.TermDays, Status: StatusActive,
        }
        for _, t := range req.Tranches {
                c.Tranches = append(c.Tranches, Tranche{
                        RedeemPct: t.RedeemPct, PayPct: t.PayPct, Status: TranchePending,
                })
        }
        created := s.Eng.store.Create(c)
        c.DueAt = c.DueDateTs()
        _ = s.Eng.Reconcile(created.ID)
        s.writeContract(w, created.ID)
}

func (s *Server) handleTranchePay(w http.ResponseWriter, r *http.Request) {
        id := r.PathValue("id")
        var req struct {
                Tranche int `json:"tranche"`
        }
        if err := json.NewDecoder(r.Body).Decode(&req); err != nil {
                fail(w, 400, "BAD_JSON", err.Error())
                return
        }
        entry, err := s.Eng.PayTranche(id, req.Tranche)
        if err != nil {
                if errors.Is(err, ErrNotPayable) {
                        fail(w, 409, "NOT_PAYABLE", err.Error())
                } else {
                        fail(w, 400, "PAY_FAILED", err.Error())
                }
                return
        }
        writeJSON(w, map[string]any{"ok": true, "entry": entry}, 200)
}

type bonusReq struct {
        BatchID          string   `json:"batch_id"`
        Currency         string   `json:"currency"`
        PoolMajor        float64  `json:"pool_major"` // пул бонусов в мажорных
        ChainID          string   `json:"chain_id"`
        ChainName        string   `json:"chain_name,omitempty"`
        AllowedCountries []string `json:"allowed_countries"`
        Manufacturer     string   `json:"manufacturer"`
}

func (s *Server) handleCreateBonus(w http.ResponseWriter, r *http.Request) {
        var req bonusReq
        if err := json.NewDecoder(r.Body).Decode(&req); err != nil {
                fail(w, 400, "BAD_JSON", err.Error())
                return
        }
        if req.BatchID == "" || req.ChainID == "" || req.PoolMajor <= 0 {
                fail(w, 400, "VALIDATION", "заполните batch_id, chain_id, pool_major")
                return
        }
        if len(req.AllowedCountries) == 0 {
                fail(w, 400, "VALIDATION", "укажите allowed_countries (ISO-3166, напр. [\"ES\"])")
                return
        }
        if req.Currency == "" {
                req.Currency = DefaultCurrency
        }
        name := req.ChainName
        if name == "" {
                name = req.ChainID
        }
        c := &Contract{
                Kind: KindBonus, BatchID: req.BatchID, Currency: req.Currency,
                Sum: moneyFromMajor(req.PoolMajor), Pool: moneyFromMajor(req.PoolMajor),
                Manufacturer: req.Manufacturer, Distributor: name,
                ChainID: req.ChainID, AllowedCountries: req.AllowedCountries,
                Status: StatusActive,
        }
        created := s.Eng.store.Create(c)
        _ = s.Eng.Reconcile(created.ID)
        s.writeContract(w, created.ID)
}

func (s *Server) handleBonusPayout(w http.ResponseWriter, r *http.Request) {
        id := r.PathValue("id")
        entry, err := s.Eng.PayoutBonus(id)
        if err != nil {
                fail(w, 409, "PAYOUT_FAILED", err.Error())
                return
        }
        writeJSON(w, map[string]any{"ok": true, "entry": entry}, 200)
}

func (s *Server) handleCheckpoint(w http.ResponseWriter, r *http.Request) {
        cp := s.Eng.led.CheckpointFix("demo")
        writeJSON(w, map[string]any{"ok": true, "checkpoint": cp,
                "note": "демо-чекпоинт журнала; в проде — чекпоинт финансового сайдчейна (SCP2, policy 2/2)"}, 200)
}

func (s *Server) handleDemoTransfer(w http.ResponseWriter, r *http.Request) {
        if !s.Demo || s.Eng.demo == nil {
                fail(w, 403, "DEMO_DISABLED", "запустите сервис с -demo (демо-источник)")
                return
        }
        var req struct {
                BatchID string `json:"batch_id"`
                Holder  string `json:"holder"`
                Zone    string `json:"zone"`
                Country string `json:"country"`
        }
        if err := json.NewDecoder(r.Body).Decode(&req); err != nil {
                fail(w, 400, "BAD_JSON", err.Error())
                return
        }
        if req.BatchID == "" || req.Holder == "" {
                fail(w, 400, "VALIDATION", "заполните batch_id и holder")
                return
        }
        if err := s.Eng.demo.DemoTransfer(req.BatchID, req.Holder, req.Zone, req.Country); err != nil {
                fail(w, 400, "DEMO_FAILED", err.Error())
                return
        }
        writeJSON(w, map[string]any{"ok": true}, 200)
}

func (s *Server) handleDemoRedeem(w http.ResponseWriter, r *http.Request) {
        if !s.Demo || s.Eng.demo == nil {
                fail(w, 403, "DEMO_DISABLED", "запустите сервис с -demo (демо-источник)")
                return
        }
        var req struct {
                BatchID string `json:"batch_id"`
                Count   int    `json:"count"`
                Country string `json:"country"`
        }
        if err := json.NewDecoder(r.Body).Decode(&req); err != nil {
                fail(w, 400, "BAD_JSON", err.Error())
                return
        }
        n, err := s.Eng.demo.DemoRedeem(req.BatchID, req.Count, req.Country)
        if err != nil {
                fail(w, 400, "DEMO_FAILED", err.Error())
                return
        }
        writeJSON(w, map[string]any{"ok": true, "redeemed": n}, 200)
}

func (s *Server) handleContract(w http.ResponseWriter, r *http.Request) {
        s.writeContract(w, r.PathValue("id"))
}

func (s *Server) writeContract(w http.ResponseWriter, id string) {
        c, ok := s.Eng.store.Get(id)
        if !ok {
                fail(w, 404, "NOT_FOUND", "договор "+id+" не найден")
                return
        }
        st, err := s.Eng.src.BatchState(c.BatchID)
        if err == nil {
                c.UnitsTotal = st.UnitsTotal
                c.UnitsRedeemed = st.UnitsRedeemed
        }
        writeJSON(w, map[string]any{"ok": true, "contract": c,
                "entries": s.Eng.led.EntriesByRef(id), "ledger_root": s.Eng.led.Root()}, 200)
}

// KPI — агрегаты для панели.
type KPI struct {
        EscrowLocked   Money `json:"escrow_locked"` // минорные единицы
        PayableNow     Money `json:"payable_now"`
        BonusesAccrued Money `json:"bonuses_accrued"`
        BlockedUnits   int   `json:"blocked_units"`
        Contracts      int   `json:"contracts"`
}

func (s *Server) handleState(w http.ResponseWriter, r *http.Request) {
        contracts := s.Eng.store.List()
        balances := s.Eng.led.Balances()
        kpi := KPI{Contracts: len(contracts)}
        for _, c := range contracts {
                switch c.Kind {
                case KindEscrow:
                        if c.Status == StatusLocked || c.Status == StatusAccepted {
                                kpi.EscrowLocked += c.Sum
                        }
                case KindInstallment:
                        for _, t := range c.Tranches {
                                if t.Status == TranchePayable {
                                        kpi.PayableNow += t.Amount
                                }
                        }
                case KindBonus:
                        kpi.BonusesAccrued += c.AccruedMoney
                        kpi.BlockedUnits += c.BlockedUnits
                }
        }
        // валюта контура — та, что преобладает в договорах (по умолчанию EUR)
        currency := DefaultCurrency
        if len(contracts) > 0 {
                currency = contracts[0].Currency
                for _, c := range contracts {
                        if c.Currency != currency {
                                currency = DefaultCurrency
                                break
                        }
                }
        }
        writeJSON(w, map[string]any{
                "ok":          true,
                "demo":        s.Demo,
                "source":      s.Source,
                "currency":    currency,
                "ledger_root": s.Eng.led.Root(),
                "checkpoints": s.Eng.led.Checkpoints(),
                "kpi":         kpi,
                "contracts":   contracts,
                "balances":    balances,
                "ledger_tail": s.Eng.led.EntriesTail(30),
                "reports":     s.Eng.ReportsList(),
                "ts":          time.Now().Unix(),
        }, 200)
}

func (s *Server) handleReports(w http.ResponseWriter, r *http.Request) {
        writeJSON(w, map[string]any{"ok": true, "reports": s.Eng.ReportsList()}, 200)
}

func (s *Server) handleReportFile(w http.ResponseWriter, r *http.Request) {
        name := filepath.Base(r.PathValue("file"))
        if !strings.HasSuffix(name, ".json") && !strings.HasSuffix(name, ".csv") {
                http.Error(w, "только .json/.csv", 400)
                return
        }
        p := filepath.Join(s.Eng.reportsDir, name)
        raw, err := os.ReadFile(p)
        if err != nil {
                http.Error(w, "отчёт не найден", 404)
                return
        }
        if strings.HasSuffix(name, ".csv") {
                w.Header().Set("Content-Type", "text/csv; charset=utf-8")
        } else {
                w.Header().Set("Content-Type", "application/json; charset=utf-8")
        }
        w.Header().Set("Content-Disposition", "attachment; filename="+strconv.Quote(name))
        _, _ = w.Write(raw)
}
