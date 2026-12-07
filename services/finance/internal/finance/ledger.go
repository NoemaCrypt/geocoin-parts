// Журнал расчётов финансового контура (demo-MVP для презентации B2B).
//
// Двойная запись: каждая проводкаdebit/credit по двум счетам. Балансы
// считаются по счёту и валюте. Все проводки образуют хеш-цепочку
// h_i = SHA-256(h_{i-1} || canonical(entry_i)) — «state_root» контура,
// который в проде якорится чекпоинтами финансового сайдчейна (SCP2,
// checkpoint policy/version 2/2). В демо-контуре чекпоинты — локальные
// записи журнала (высота + корень), см. docs/FINANCE_MVP_RU.md.
package finance

import (
	"crypto/sha256"
	"encoding/hex"
	"encoding/json"
	"errors"
	"fmt"
	"os"
	"sync"
	"time"
)

// Типы проводок (kind).
const (
	EntryEscrowLock    = "ESCROW_DEPOSIT_LOCK" // депозит дистрибьютора заблокирован на эскроу-счёте
	EntryEscrowRelease = "ESCROW_RELEASE"      // выплата производителю по приёмке партии
	EntryEscrowCancel  = "ESCROW_CANCEL"       // возврат депозита (отмена/спор)
	EntryTranchePayout = "TRANCHE_PAYOUT"      // выплата транша рассрочки
	EntryBonusAccrual  = "BONUS_ACCRUAL"       // начисление ретро-бонуса за погашенную упаковку
	EntryBonusPayout   = "BONUS_PAYOUT"        // выплата начисленных бонусов (settlement)
	EntryDemoSeed      = "DEMO_SEED"           // демо-начисление (только -demo)
)

// Имена счетов контура. Схема счетов плоская: <домен>:<id>.
//
//	escrow:<contract>   — счёт эскроу конкретного договора
//	dist:<party>        — расчётный счёт дистрибьютора
//	mfr:<party>         — расчётный счёт производителя
//	bonus:pool:<c>      — пул ретро-бонусов договора
//	bonus:accrued:<ch>  — начисленные (не выплаченные) бонусы аптечной сети
//	settlement:bank     — «внешний мир»: суммы, ушедшие в settlement-отчёт
const (
	AccSettlement = "settlement:bank"
)

// Entry — проводка двойной записи.
type Entry struct {
	Seq      int64  `json:"seq"`
	TS       int64  `json:"ts"`
	Kind     string `json:"kind"`
	Debit    string `json:"debit"`
	Credit   string `json:"credit"`
	Amount   Money  `json:"amount"`
	Currency string `json:"currency"`
	Ref      string   `json:"ref"`            // contract_id / unit_id / tranche
	Note     string   `json:"note,omitempty"` // человекочитаемая причина (аудит, экспорт)
	NoteKey  string   `json:"note_key,omitempty"`
	NoteArgs []string `json:"note_args,omitempty"`
}

// Note — причина проводки: канонический текст для аудита и экспорта плюс
// ключ перевода с аргументами для мультиязычной панели.
type Note struct {
	Text string
	Key  string
	Args []string
}

// Checkpoint — зафиксированное состояние журнала контура. В проде это
// чекпоинт финансового сайдчейна с SCP2-доказательством; в демо — локальная
// запись (высота + корень хеш-цепочки), отображается в панели.
type Checkpoint struct {
	Height  int64  `json:"height"`
	Root    string `json:"root"`
	TS      int64  `json:"ts"`
	Entries int    `json:"entries"`
	Kind    string `json:"kind"` // demo | scp2 (roadmap)
}

type ledgerSnapshot struct {
	Entries     []Entry          `json:"entries"`
	Balances    map[string]Money `json:"balances"` // ключ "счёт|валюта"
	Checkpoints []Checkpoint     `json:"checkpoints"`
	Chain       string           `json:"chain"` // hex последнего звена хеш-цепочки
}

// Ledger — журнал расчётов (в памяти + JSON-файл, как custody в backend).
type Ledger struct {
	mu          sync.Mutex
	entries     []Entry
	balances    map[string]Money
	checkpoints []Checkpoint
	chain       [32]byte
	path        string
}

func NewLedger(path string) *Ledger {
	l := &Ledger{balances: map[string]Money{}, path: path}
	l.Load()
	return l
}

// Post — проводка: debit увеличивается, credit уменьшается на amount.
func (l *Ledger) Post(debit, credit string, amount Money, currency, kind, ref string, note Note) (Entry, error) {
	if amount <= 0 {
		return Entry{}, errors.New("проводка: сумма должна быть положительной")
	}
	if debit == "" || credit == "" || currency == "" || kind == "" {
		return Entry{}, errors.New("проводка: не заполнены счёт/валюта/тип")
	}
	l.mu.Lock()
	defer l.mu.Unlock()
	e := Entry{
		Seq: int64(len(l.entries) + 1), TS: time.Now().Unix(),
		Kind: kind, Debit: debit, Credit: credit,
		Amount: amount, Currency: currency, Ref: ref,
		Note: note.Text, NoteKey: note.Key, NoteArgs: note.Args,
	}
	l.entries = append(l.entries, e)
	l.balances[debit+"|"+currency] += amount
	l.balances[credit+"|"+currency] -= amount
	l.chain = l.hashEntry(e)
	l.persistLocked()
	return e, nil
}

// hashEntry — звено хеш-цепочки: SHA-256(prev || canonical JSON entry).
func (l *Ledger) hashEntry(e Entry) [32]byte {
	raw, _ := json.Marshal(e) // struct → детерминированный порядок полей
	h := sha256.Sum256(append(l.chain[:], raw...))
	return h
}

// Root — корень хеш-цепочки журнала (state_root контура).
func (l *Ledger) Root() string {
	l.mu.Lock()
	defer l.mu.Unlock()
	return hex.EncodeToString(l.chain[:])
}

// CheckpointFix — фиксирует чекпоинт контура (высота+1, текущий корень).
func (l *Ledger) CheckpointFix(kind string) Checkpoint {
	l.mu.Lock()
	defer l.mu.Unlock()
	cp := Checkpoint{
		Height: int64(len(l.checkpoints) + 1), Root: hex.EncodeToString(l.chain[:]),
		TS: time.Now().Unix(), Entries: len(l.entries), Kind: kind,
	}
	l.checkpoints = append(l.checkpoints, cp)
	l.persistLocked()
	return cp
}

// Balances — снимок балансов (ключ "счёт|валюта").
func (l *Ledger) Balances() map[string]Money {
	l.mu.Lock()
	defer l.mu.Unlock()
	out := make(map[string]Money, len(l.balances))
	for k, v := range l.balances {
		out[k] = v
	}
	return out
}

// EntriesTail — последние n проводок (по возрастанию Seq).
func (l *Ledger) EntriesTail(n int) []Entry {
	l.mu.Lock()
	defer l.mu.Unlock()
	if n <= 0 || n > len(l.entries) {
		n = len(l.entries)
	}
	out := make([]Entry, n)
	copy(out, l.entries[len(l.entries)-n:])
	return out
}

// EntriesByRef — все проводки по ref (contract_id).
func (l *Ledger) EntriesByRef(ref string) []Entry {
	l.mu.Lock()
	defer l.mu.Unlock()
	var out []Entry
	for _, e := range l.entries {
		if e.Ref == ref {
			out = append(out, e)
		}
	}
	return out
}

// Checkpoints — снимок списка чекпоинтов.
func (l *Ledger) Checkpoints() []Checkpoint {
	l.mu.Lock()
	defer l.mu.Unlock()
	out := make([]Checkpoint, len(l.checkpoints))
	copy(out, l.checkpoints)
	return out
}

// persistLocked сохраняет журнал в JSON (dev-режим; на проде — RocksDB сайдчейна).
func (l *Ledger) persistLocked() {
	if l.path == "" {
		return
	}
	snap := ledgerSnapshot{
		Entries: l.entries, Balances: l.balances,
		Checkpoints: l.checkpoints, Chain: hex.EncodeToString(l.chain[:]),
	}
	raw, err := json.MarshalIndent(snap, "", "  ")
	if err != nil {
		return
	}
	_ = os.WriteFile(l.path, raw, 0o600)
}

// Load восстанавливает журнал и пересчитывает хеш-цепочку.
func (l *Ledger) Load() {
	if l.path == "" {
		return
	}
	raw, err := os.ReadFile(l.path)
	if err != nil {
		return
	}
	var snap ledgerSnapshot
	if json.Unmarshal(raw, &snap) != nil {
		return
	}
	l.entries = snap.Entries
	l.balances = snap.Balances
	l.checkpoints = snap.Checkpoints
	l.chain = [32]byte{}
	for _, e := range l.entries {
		l.chain = l.hashEntry(e)
	}
	if len(l.balances) == 0 {
		l.balances = map[string]Money{}
	}
}

// String — краткое представление суммы с валютой (для логов/панели).
func (m Money) String() string { return fmt.Sprintf("%d", int64(m)) }
