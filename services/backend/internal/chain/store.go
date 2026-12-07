// Дисковое состояние учётного контура на Pebble (формат RocksDB, чистый Go,
// без cgo) — часть пакета chain, чтобы Chain сам владел своим состоянием.
//
// Что здесь живёт: индекс единиц (unit_id → партия и claim_hash), погашения и
// сканы. Это горячий путь проверки: раньше каждая проверка перебирала карту
// батчей, а сканы читались сплошным проходом по scans.jsonl — на 1 000 000
// упаковок это секунды на запрос. Теперь это точечные чтения по ключу и
// префиксный итератор.
//
// Метаданные партий и Merkle-деревья по-прежнему строятся в памяти при старте:
// они нужны для пруфов и стоят ~32 МБ на миллион единиц.
package chain

import (
	"bufio"
	"encoding/hex"
	"encoding/json"
	"fmt"
	"os"
	"strconv"
	"strings"
	"sync"

	"github.com/cockroachdb/pebble"
)

const (
	pfxUnit  = "unit:"  // unit:<hex64> → {batch_id, claim_hash}
	pfxSpent = "spent:" // spent:<hex64> → unix ts (десятичный)
	pfxScan  = "scan:"  // scan:<hex64>:<ts:020d>:<seq> → JSON ScanRecord
	pfxMeta  = "meta:"  // служебные отметки (однократный импорт старых файлов)
)

// UnitRecord — то, что нужно проверке единицы: её партия и хеш claim-кода.
type UnitRecord struct {
	BatchID   string `json:"batch_id"`
	ClaimHash string `json:"claim_hash"`
}

// Store — обёртка над Pebble с типами контура.
type Store struct {
	db  *pebble.DB
	mu  sync.Mutex // сериализует «проверил и записал» для погашений
	seq uint64
}

func Open(path string) (*Store, error) {
	db, err := pebble.Open(path, &pebble.Options{})
	if err != nil {
		return nil, fmt.Errorf("store: открыть %s: %w", path, err)
	}
	return &Store{db: db}, nil
}

func (s *Store) Close() error { return s.db.Close() }

// ─────────────────────────────────────────────────────────────── единицы

// PutUnit индексирует единицу партии (идемпотентно).
func (s *Store) PutUnit(unitIDHex, batchID string, claimHash [32]byte) error {
	rec, err := json.Marshal(UnitRecord{BatchID: batchID, ClaimHash: hex.EncodeToString(claimHash[:])})
	if err != nil {
		return err
	}
	return s.db.Set([]byte(pfxUnit+unitIDHex), rec, pebble.Sync)
}

// PutUnitsBulk индексирует пачку единиц одной транзакцией: 200 записей
// поштучно с fsync — это 200 синхронизаций диска, пачкой — одна.
func (s *Store) PutUnitsBulk(units map[string]UnitRecord) error {
	if len(units) == 0 {
		return nil
	}
	b := s.db.NewBatch()
	defer b.Close()
	for unitIDHex, rec := range units {
		raw, err := json.Marshal(rec)
		if err != nil {
			return err
		}
		if err := b.Set([]byte(pfxUnit+unitIDHex), raw, nil); err != nil {
			return err
		}
	}
	return b.Commit(pebble.Sync)
}

// Unit отдаёт запись единицы; ok=false — единицы нет в индексе.
func (s *Store) Unit(unitIDHex string) (UnitRecord, bool, error) {
	v, closer, err := s.db.Get([]byte(pfxUnit + unitIDHex))
	if err == pebble.ErrNotFound {
		return UnitRecord{}, false, nil
	}
	if err != nil {
		return UnitRecord{}, false, err
	}
	defer closer.Close()
	var rec UnitRecord
	if err := json.Unmarshal(v, &rec); err != nil {
		return UnitRecord{}, false, err
	}
	return rec, true, nil
}

// Indexed сообщает, что партия уже проиндексирована с тем же числом единиц:
// рестарт на миллионе упаковок не должен переписывать индекс целиком.
func (s *Store) Indexed(batchID string, units int) bool {
	v, closer, err := s.db.Get([]byte(pfxMeta + "index:" + batchID))
	if err != nil {
		return false
	}
	defer closer.Close()
	return string(v) == strconv.Itoa(units)
}

// MarkIndexed фиксирует, что партия проиндексирована.
func (s *Store) MarkIndexed(batchID string, units int) error {
	return s.db.Set([]byte(pfxMeta+"index:"+batchID), []byte(strconv.Itoa(units)), pebble.Sync)
}

// ────────────────────────────────────────────────────────────── погашения

// Spent сообщает, погашена ли единица, и когда.
func (s *Store) Spent(unitIDHex string) (bool, int64, error) {
	v, closer, err := s.db.Get([]byte(pfxSpent + unitIDHex))
	if err == pebble.ErrNotFound {
		return false, 0, nil
	}
	if err != nil {
		return false, 0, err
	}
	defer closer.Close()
	ts, _ := strconv.ParseInt(string(v), 10, 64)
	return true, ts, nil
}

// MarkSpent атомарно помечает единицу погашенной. already=true — она уже была
// погашена раньше (это и есть защита от повторного погашения на диске).
func (s *Store) MarkSpent(unitIDHex string, ts int64) (already bool, prev int64, err error) {
	s.mu.Lock()
	defer s.mu.Unlock()
	if ok, prevTS, err := s.Spent(unitIDHex); err != nil {
		return false, 0, err
	} else if ok {
		return true, prevTS, nil
	}
	if err := s.db.Set([]byte(pfxSpent+unitIDHex), []byte(strconv.FormatInt(ts, 10)), pebble.Sync); err != nil {
		return false, 0, err
	}
	return false, 0, nil
}

// SpentCount — число погашений (для сверок и метрик).
func (s *Store) SpentCount() (int, error) {
	it, err := s.db.NewIter(&pebble.IterOptions{LowerBound: []byte(pfxSpent), UpperBound: []byte(pfxSpent + "\xff")})
	if err != nil {
		return 0, err
	}
	defer it.Close()
	n := 0
	for it.First(); it.Valid(); it.Next() {
		n++
	}
	return n, it.Error()
}

// ─────────────────────────────────────────────────────────────────── сканы

// AddScan пишет скан с индексом по единице. Порядок сохраняется: ключ
// содержит метку времени, поэтому префиксный итератор отдаёт историю по времени.
func (s *Store) AddScan(rec ScanRecord) error {
	s.mu.Lock()
	s.seq++
	seq := s.seq
	s.mu.Unlock()
	key := fmt.Sprintf("%s%s:%020d:%06d", pfxScan, strings.ToLower(rec.UnitID), rec.TS, seq)
	raw, err := json.Marshal(rec)
	if err != nil {
		return err
	}
	// скан — доказательство для risk score: пишем с fsync, иначе после
	// жёсткого рестарта история сканов «теряется» и риск занижается
	return s.db.Set([]byte(key), raw, pebble.Sync)
}

// Scans — история сканов единицы в порядке возрастания времени.
func (s *Store) Scans(unitIDHex string) ([]ScanRecord, error) {
	prefix := pfxScan + strings.ToLower(unitIDHex) + ":"
	it, err := s.db.NewIter(&pebble.IterOptions{LowerBound: []byte(prefix), UpperBound: []byte(prefix + "\xff")})
	if err != nil {
		return nil, err
	}
	defer it.Close()
	var out []ScanRecord
	for it.First(); it.Valid(); it.Next() {
		var rec ScanRecord
		if json.Unmarshal(it.Value(), &rec) == nil {
			out = append(out, rec)
		}
	}
	return out, it.Error()
}

// ─────────────────────────────────────────────────────── миграция старых файлов

// Imported — была ли уже выполнена однократная миграция с указанным именем.
func (s *Store) Imported(name string) bool {
	_, closer, err := s.db.Get([]byte(pfxMeta + name))
	if err != nil {
		return false
	}
	closer.Close()
	return true
}

func (s *Store) markImported(name string, n int) error {
	return s.db.Set([]byte(pfxMeta+name), []byte(strconv.Itoa(n)), pebble.Sync)
}

// ImportScansJSONL переносит историю сканов из старого JSONL-лога (один раз).
func (s *Store) ImportScansJSONL(path string) (int, error) {
	if path == "" || s.Imported("scans:"+path) {
		return 0, nil
	}
	f, err := os.Open(path)
	if err != nil {
		if os.IsNotExist(err) {
			return 0, s.markImported("scans:"+path, 0)
		}
		return 0, err
	}
	defer f.Close()
	sc := bufio.NewScanner(f)
	sc.Buffer(make([]byte, 0, 64*1024), 1<<20)
	n := 0
	for sc.Scan() {
		line := strings.TrimSpace(sc.Text())
		if line == "" {
			continue
		}
		var rec ScanRecord
		if json.Unmarshal([]byte(line), &rec) != nil || rec.UnitID == "" {
			continue
		}
		if err := s.AddScan(rec); err != nil {
			return n, err
		}
		n++
	}
	return n, s.markImported("scans:"+path, n)
}

// ImportSpentJSON переносит погашения из старого spent-state.json (один раз).
func (s *Store) ImportSpentJSON(path string) (int, error) {
	if path == "" || s.Imported("spent:"+path) {
		return 0, nil
	}
	raw, err := os.ReadFile(path)
	if err != nil {
		if os.IsNotExist(err) {
			return 0, s.markImported("spent:"+path, 0)
		}
		return 0, err
	}
	var snap struct {
		Batches map[string]map[string]struct {
			SpentAt int64 `json:"spent_at"`
		} `json:"batches"`
	}
	if err := json.Unmarshal(raw, &snap); err != nil {
		return 0, err
	}
	n := 0
	for _, units := range snap.Batches {
		for uid, rec := range units {
			if _, _, err := s.MarkSpent(strings.ToLower(uid), rec.SpentAt); err != nil {
				return n, err
			}
			n++
		}
	}
	return n, s.markImported("spent:"+path, n)
}
