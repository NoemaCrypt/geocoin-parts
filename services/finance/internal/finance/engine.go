// Движок финансового контура: сверка с учётным контуром и перевод товарных
// событий в обязательства.
//
// Цикл сверки (по таймеру и перед ответами API):
//  1. для каждого договора берём BatchState(batch_id) из Source;
//  2. эскроу: custody в геозоне дистрибьютора → «приёмка» → (auto_release)
//     проводка ESCROW_RELEASE + settlement-отчёт;
//  3. рассрочка: доля погашенных упаковок пересекает порог транша (или
//     наступил срок договора) → транш становится payable;
//  4. бонусы: новые погашения внутри allowed_countries → проводка
//     BONUS_ACCRUAL; вне стран — счётчик серых (без начисления).
//
// Все мутации договоров и проводки — под мьютексом движка: триггеры
// срабатывают ровно один раз (идемпотентность по статусам и курсорам).
package finance

import (
        "errors"
        "fmt"
        "log"
        "os"
        "strconv"
        "sync"
        "time"
)

// Engine — согласовывает договоры, журнал и источник товарных данных.
type Engine struct {
        mu         sync.Mutex
        store      *ContractStore
        led        *Ledger
        src        Source
        demo       *DemoSource // nil, если работаем с backend'ом
        reportsDir string
        Logf       func(string, ...any)
}

func NewEngine(store *ContractStore, led *Ledger, src Source, demo *DemoSource, reportsDir string) *Engine {
        e := &Engine{store: store, led: led, src: src, demo: demo, reportsDir: reportsDir, Logf: log.Printf}
        _ = os.MkdirAll(reportsDir, 0o755)
        return e
}

// ErrNotPayable — транш ещё не к выплате / договор не в нужном статусе.
var ErrNotPayable = errors.New("операция недоступна в текущем статусе договора")

// ReconcileAll — проход сверки по всем договорам (вызывается по таймеру).
func (e *Engine) ReconcileAll() {
        for _, c := range e.store.List() {
                // отменённые не сверяем (партия могла быть удалена); выплаченные/
                // завершённые сверяем ради свежих счётчиков выбытия в панели —
                // триггеры всё равно не сработают (проверка статуса в каждом
                // reconcile-методе).
                if c.Status == StatusCancelled {
                        continue
                }
                if err := e.Reconcile(c.ID); err != nil {
                        e.Logf("сверка %s: %v", c.ID, err)
                }
        }
}

// Reconcile — сверка одного договора с учётным контуром.
func (e *Engine) Reconcile(id string) error {
        e.mu.Lock()
        defer e.mu.Unlock()
        c, ok := e.store.Get(id)
        if !ok {
                return fmt.Errorf("договор %s не найден", id)
        }
        st, err := e.src.BatchState(c.BatchID)
        if err != nil {
                return fmt.Errorf("учётный контур: %w", err)
        }

        c.UnitsTotal = st.UnitsTotal
        c.UnitsRedeemed = st.UnitsRedeemed
        if c.Label == "" {
                c.Label = st.Label
        }

        switch c.Kind {
        case KindEscrow:
                e.reconcileEscrow(c, st)
        case KindInstallment:
                e.reconcileInstallment(c, st)
        case KindBonus:
                e.reconcileBonus(c, st)
        }
        e.store.Save(c)
        return nil
}

// reconcileEscrow — приёмка партии в геозоне дистрибьютора → выплата.
func (e *Engine) reconcileEscrow(c *Contract, st *BatchState) {
        if c.Status != StatusLocked && c.Status != StatusDraft {
                return
        }
        if c.Zone.DealerID == "" || st.Holder() != c.Zone.DealerID {
                return
        }
        c.Status = StatusAccepted
        c.CustodyHolder = st.Holder()
        c.CustodyCountry = st.Country()
        c.AcceptedAt = time.Now().Unix()
        e.Logf("эскроу %s: партия принята в геозоне %s (%s)", c.ID, c.Zone.DealerID, c.Zone.Country)
        if c.AutoRelease {
                _, err := e.releaseLocked(c, Note{Text: "авто-выплата: приёмка подтверждена custody-чекпоинтом учётного контура", Key: "note.releaseAuto"})
                if err != nil {
                        e.Logf("эскроу %s: авто-выплата: %v", c.ID, err)
                }
        }
}

// releaseLocked — проводка выплаты производителю (общая для авто и ручной).
// Вызывается под мьютексом движка.
func (e *Engine) releaseLocked(c *Contract, note Note) (Entry, error) {
        if c.Status != StatusAccepted {
                return Entry{}, ErrNotPayable
        }
        if c.Sum <= 0 {
                return Entry{}, errors.New("эскроу: сумма договора не задана")
        }
        // Проводка: mfr ← escrow (депозит, ранее заблокированный dist → escrow,
        // переводится производителю). Если депозит ещё не заблокирован —
        // фиксируем и его, чтобы балансы сходились.
        if bal := e.led.Balances()[c.AccountEscrow()+"|"+c.Currency]; bal < c.Sum {
                if _, err := e.led.Post(c.AccountEscrow(), c.AccountDist(), c.Sum-bal, c.Currency,
                        EntryEscrowLock, c.ID, Note{Text: "докрытие депозита эскроу перед выплатой", Key: "note.escrowTopup"}); err != nil {
                        return Entry{}, err
                }
        }
        entry, err := e.led.Post(c.AccountMfr(), c.AccountEscrow(), c.Sum, c.Currency,
                EntryEscrowRelease, c.ID, note)
        if err != nil {
                return Entry{}, err
        }
        c.Status = StatusReleased
        c.ReleasedAt = entry.TS
        if _, err := e.writeReport(c, []Entry{entry}, "escrow-release"); err != nil {
                e.Logf("эскроу %s: отчёт: %v", c.ID, err)
        }
        e.Logf("эскроу %s: выплата производителю %s %s", c.ID, FormatMoney(c.Sum), c.Currency)
        return entry, nil
}

// ReleaseEscrow — ручная выплата по эскроу (кнопка панели).
func (e *Engine) ReleaseEscrow(id string) (Entry, error) {
        e.mu.Lock()
        defer e.mu.Unlock()
        c, ok := e.store.Get(id)
        if !ok || c.Kind != KindEscrow {
                return Entry{}, fmt.Errorf("эскроу %s не найден", id)
        }
        return e.releaseLocked(c, Note{Text: "выплата по команде оператора (приёмка подтверждена)", Key: "note.releaseManual"})
}

// CancelEscrow — отмена эскроу: возврат депозита дистрибьютору.
func (e *Engine) CancelEscrow(id, reason string) error {
        e.mu.Lock()
        defer e.mu.Unlock()
        c, ok := e.store.Get(id)
        if !ok || c.Kind != KindEscrow {
                return fmt.Errorf("эскроу %s не найден", id)
        }
        if c.Status == StatusReleased {
                return ErrNotPayable
        }
        // гарантируем, что депозит был зафиксирован, и возвращаем его
        bal := e.led.Balances()[c.AccountEscrow()+"|"+c.Currency]
        if bal > 0 {
                if _, err := e.led.Post(c.AccountDist(), c.AccountEscrow(), bal, c.Currency,
                        EntryEscrowCancel, c.ID, Note{Text: "возврат депозита: " + reason, Key: "note.escrowCancel", Args: []string{reason}}); err != nil {
                        return err
                }
        }
        c.Status = StatusCancelled
        e.store.Save(c)
        e.Logf("эскроу %s: отменён (%s)", c.ID, reason)
        return nil
}

// LockEscrow — фиксация депозита дистрибьютора (перевод draft → locked).
func (e *Engine) LockEscrow(id string) error {
        e.mu.Lock()
        defer e.mu.Unlock()
        c, ok := e.store.Get(id)
        if !ok || c.Kind != KindEscrow {
                return fmt.Errorf("эскроу %s не найден", id)
        }
        if c.Status != StatusDraft {
                return ErrNotPayable
        }
        if _, err := e.led.Post(c.AccountEscrow(), c.AccountDist(), c.Sum, c.Currency,
                EntryEscrowLock, c.ID, Note{Text: "депозит дистрибьютора заблокирован под поставку", Key: "note.escrowLock"}); err != nil {
                return err
        }
        c.Status = StatusLocked
        e.store.Save(c)
        e.Logf("эскроу %s: депозит %s %s заблокирован", c.ID, FormatMoney(c.Sum), c.Currency)
        return nil
}

// reconcileInstallment — пересчёт статусов траншей по доле выбытия и сроку.
func (e *Engine) reconcileInstallment(c *Contract, st *BatchState) {
        if c.Status != StatusActive {
                return
        }
        share := SharePct(st.UnitsRedeemed, st.UnitsTotal)
        now := time.Now().Unix()
        termDue := c.DueAt > 0 && now >= c.DueAt
        amounts := SplitByPercents(c.Sum, tranchePcts(c.Tranches))
        for i := range c.Tranches {
                t := &c.Tranches[i]
                if t.Status != TranchePending {
                        continue
                }
                switch {
                case share >= t.RedeemPct && t.RedeemPct > 0:
                        t.Status = TranchePayable
                        t.Amount = amounts[i]
                        t.Note = fmt.Sprintf("порог %d%% выбытия достигнут (факт %d%%)", t.RedeemPct, share)
                        t.NoteKey = "tranche.threshold"
                        t.NoteArgs = []string{strconv.Itoa(t.RedeemPct), strconv.Itoa(share)}
                case t.RedeemPct == 0 && (now >= c.CreatedAt+86_400 || termDue):
                        // финальный транш «по завершению срока», если порог не задан
                        t.Status = TranchePayable
                        t.Amount = amounts[i]
                        t.Note = "по сроку договора"
                        t.NoteKey = "tranche.term"
                case termDue:
                        t.Status = TranchePayable
                        t.Amount = amounts[i]
                        t.Note = "наступил срок договора — плановая выплата"
                        t.NoteKey = "tranche.due"
                }
        }
}

func tranchePcts(ts []Tranche) []int {
        out := make([]int, len(ts))
        for i := range ts {
                out[i] = ts[i].PayPct
        }
        return out
}

// PayTranche — выплата транша рассрочки: проводка + settlement-отчёт.
func (e *Engine) PayTranche(id string, n int) (Entry, error) {
        e.mu.Lock()
        defer e.mu.Unlock()
        c, ok := e.store.Get(id)
        if !ok || c.Kind != KindInstallment {
                return Entry{}, fmt.Errorf("рассрочка %s не найдена", id)
        }
        if c.Status != StatusActive {
                return Entry{}, ErrNotPayable
        }
        if n < 0 || n >= len(c.Tranches) {
                return Entry{}, fmt.Errorf("транш %d не найден", n)
        }
        t := &c.Tranches[n]
        if t.Status != TranchePayable {
                return Entry{}, fmt.Errorf("%w: транш %d ожидает порога %d%% выбытия (сейчас %d%%)",
                        ErrNotPayable, n, t.RedeemPct, SharePct(c.UnitsRedeemed, c.UnitsTotal))
        }
        entry, err := e.led.Post(c.AccountMfr(), c.AccountDist(), t.Amount, c.Currency,
                EntryTranchePayout, fmt.Sprintf("%s/tranche-%d", c.ID, n),
                Note{
                        Text: fmt.Sprintf("транш %d/%d: %s", n+1, len(c.Tranches), t.Note),
                        Key:  "note.tranche",
                        Args: []string{strconv.Itoa(n + 1), strconv.Itoa(len(c.Tranches)), t.Note},
                })
        if err != nil {
                return Entry{}, err
        }
        t.Status = TrancheSettled
        t.PaidAt = entry.TS
        c.PaidMoney += t.Amount
        if _, err := e.writeReport(c, []Entry{entry}, "tranche"); err != nil {
                e.Logf("рассрочка %s: отчёт: %v", c.ID, err)
        }
        // все транши выплачены → договор закрыт
        done := true
        for i := range c.Tranches {
                if c.Tranches[i].Status != TrancheSettled {
                        done = false
                        break
                }
        }
        if done {
                c.Status = StatusCompleted
                e.Logf("рассрочка %s: все транши выплачены, договор закрыт", c.ID)
        }
        e.store.Save(c)
        return entry, nil
}

// reconcileBonus — начисление ретро-бонусов по новым погашениям.
func (e *Engine) reconcileBonus(c *Contract, st *BatchState) {
        if c.Status != StatusActive {
                return
        }
        allowed := map[string]bool{}
        for _, cc := range c.AllowedCountries {
                allowed[cc] = true
        }
        perUnit := c.BonusPerUnit()
        for i, r := range st.Redemptions {
                if i < c.LastRedemCount {
                        continue // уже обработано на прошлых сверках
                }
                if perUnit <= 0 {
                        break
                }
                if allowed[r.Country] {
                        _, err := e.led.Post(c.AccountPool(), c.AccountAccrued(), perUnit, c.Currency,
                                EntryBonusAccrual, fmt.Sprintf("%s/%s", c.ID, r.UnitID),
                                Note{
                                        Text: fmt.Sprintf("погашение в разрешённой зоне (%s), custody: %s", r.Country, r.Holder),
                                        Key:  "note.bonusAccrual",
                                        Args: []string{r.Country, r.Holder},
                                })
                        if err != nil {
                                e.Logf("бонусы %s: начисление: %v", c.ID, err)
                                continue
                        }
                        c.AccruedMoney += perUnit
                } else {
                        c.BlockedUnits++
                        c.BlockedMoney += perUnit
                }
        }
        c.LastRedemCount = len(st.Redemptions)
}

// PayoutBonus — выплата начисленных бонусов: проводка settlement + отчёт.
func (e *Engine) PayoutBonus(id string) (Entry, error) {
        e.mu.Lock()
        defer e.mu.Unlock()
        c, ok := e.store.Get(id)
        if !ok || c.Kind != KindBonus {
                return Entry{}, fmt.Errorf("бонусный договор %s не найден", id)
        }
        if c.Status != StatusActive {
                return Entry{}, ErrNotPayable
        }
        if c.AccruedMoney <= 0 {
                return Entry{}, fmt.Errorf("нет начислений к выплате по %s", id)
        }
        entry, err := e.led.Post(AccSettlement, c.AccountAccrued(), c.AccruedMoney, c.Currency,
                EntryBonusPayout, c.ID, Note{
                        Text: fmt.Sprintf("выплата ретро-бонуса сети %s по подтверждённым погашениям", c.ChainID),
                        Key:  "note.bonusPayout",
                        Args: []string{c.ChainID},
                })
        if err != nil {
                return Entry{}, err
        }
        c.PaidMoney += c.AccruedMoney
        paid := c.AccruedMoney
        c.AccruedMoney = 0
        if _, err := e.writeReport(c, []Entry{entry}, "bonus-payout"); err != nil {
                e.Logf("бонусы %s: отчёт: %v", c.ID, err)
        }
        e.Logf("бонусы %s: выплачено %s %s (%s)", c.ID, FormatMoney(paid), c.Currency, c.ChainID)
        return entry, nil
}

// CloseBonus — закрытие бонусного договора (пул исчерпан или срок вышел).
func (e *Engine) CloseBonus(id string) error {
        e.mu.Lock()
        defer e.mu.Unlock()
        c, ok := e.store.Get(id)
        if !ok || c.Kind != KindBonus {
                return fmt.Errorf("бонусный договор %s не найден", id)
        }
        if c.AccruedMoney > 0 {
                return fmt.Errorf("по %s есть невыплата: %s — сначала PayoutBonus", id, FormatMoney(c.AccruedMoney))
        }
        c.Status = StatusClosed
        e.store.Save(c)
        return nil
}
