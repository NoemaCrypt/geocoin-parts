// Тесты бизнес-логики финансового контура: округление траншей, эскроу
// (идемпотентность выплат), рассрочка (пороги/срок), бонусы (серые зоны),
// целостность журнала (дебет == кредит, хеш-цепочка).
package finance

import (
	"errors"
	"testing"
)

func newTestEngine(t *testing.T, demoUnits int) (*Engine, *DemoSource, *Contract) {
	t.Helper()
	src := NewDemoSource()
	batchID := "DEMO-LOT-0001"
	if demoUnits != 240 {
		src.batches[batchID].UnitsTotal = demoUnits
	}
	store := NewContractStore("")
	led := NewLedger("")
	eng := NewEngine(store, led, src, src, t.TempDir())
	c := store.Create(&Contract{
		Kind: KindEscrow, BatchID: batchID, Currency: "EUR",
		Sum: 4_800_000_00, Manufacturer: "Завод", Distributor: "ФармДистр",
		Zone:        Zone{DealerID: "dist-madrid", Name: "Мадрид", Country: "ES"},
		AutoRelease: true,
	})
	return eng, src, c
}

// TestSplitByPercents — распределение суммы по траншам сходится точно.
func TestSplitByPercents(t *testing.T) {
	total := Money(4_800_000_00)
	got := SplitByPercents(total, []int{30, 30, 40})
	sum := Money(0)
	for _, m := range got {
		sum += m
	}
	if sum != total {
		t.Fatalf("сумма %d != %d", sum, total)
	}
	// «некрасивые» проценты: остаток округления — последнему
	got = SplitByPercents(Money(1001), []int{33, 33, 34})
	sum = 0
	for _, m := range got {
		sum += m
	}
	if sum != 1001 {
		t.Fatalf("сумма %d != 1001", sum)
	}
	if got[2] <= 0 {
		t.Fatalf("последний транш пуст: %v", got)
	}
}

// TestEscrowFlow — депозит → приёмка в геозоне → авто-выплата; повторная
// выплата невозможна; балансы сходятся.
func TestEscrowFlow(t *testing.T) {
	eng, src, c := newTestEngine(t, 240)

	if err := eng.LockEscrow(c.ID); err != nil {
		t.Fatalf("lock: %v", err)
	}
	got, _ := eng.store.Get(c.ID)
	if got.Status != StatusLocked {
		t.Fatalf("статус после lock: %s", got.Status)
	}
	// приёмка не в той геозоне — выплата не происходит
	_ = src.DemoTransfer(c.BatchID, "dist-warsaw", "Варшава", "PL")
	eng.Reconcile(c.ID)
	got, _ = eng.store.Get(c.ID)
	if got.Status != StatusLocked {
		t.Fatalf("чужая геозона не должна принимать: %s", got.Status)
	}
	// приёмка в геозоне дистрибьютора → accepted → auto-release
	_ = src.DemoTransfer(c.BatchID, "dist-madrid", "Мадрид", "ES")
	eng.Reconcile(c.ID)
	got, _ = eng.store.Get(c.ID)
	if got.Status != StatusReleased {
		t.Fatalf("статус после приёмки: %s", got.Status)
	}
	if got.ReleasedAt == 0 {
		t.Fatal("ReleasedAt не зафиксирован")
	}
	// повторная выплата — ошибка
	if _, err := eng.ReleaseEscrow(c.ID); !errors.Is(err, ErrNotPayable) {
		t.Fatalf("повторная выплата: %v", err)
	}
	// балансы: escrow=0, mfr=+sum, dist=-sum
	bal := eng.led.Balances()
	if bal[c.AccountEscrow()+"|EUR"] != 0 {
		t.Fatalf("escrow баланс %d != 0", bal[c.AccountEscrow()+"|EUR"])
	}
	if bal[c.AccountMfr()+"|EUR"] != c.Sum {
		t.Fatalf("mfr баланс %d != %d", bal[c.AccountMfr()+"|EUR"], c.Sum)
	}
	if bal[c.AccountDist()+"|EUR"] != -c.Sum {
		t.Fatalf("dist баланс %d != %d", bal[c.AccountDist()+"|EUR"], -c.Sum)
	}
}

// TestInstallmentTranches — пороги выбытия и срок договора открывают транши,
// выплата до порога запрещена.
func TestInstallmentTranches(t *testing.T) {
	eng, src, c := newTestEngine(t, 240)
	c.Kind = KindInstallment
	c.Tranches = []Tranche{
		{RedeemPct: 25, PayPct: 30, Status: TranchePending},
		{RedeemPct: 50, PayPct: 30, Status: TranchePending},
		{RedeemPct: 75, PayPct: 40, Status: TranchePending},
	}
	c.Status = StatusActive
	c.DueAt = c.DueDateTs()
	eng.store.Save(c)

	// 10% — тишина
	_, _ = src.DemoRedeem(c.BatchID, 24, "ES")
	eng.Reconcile(c.ID)
	got, _ := eng.store.Get(c.ID)
	for i, tr := range got.Tranches {
		if tr.Status != TranchePending {
			t.Fatalf("транш %d открыт при 10%% выбытия", i)
		}
	}
	// выплата до порога — 409
	if _, err := eng.PayTranche(c.ID, 0); !errors.Is(err, ErrNotPayable) {
		t.Fatalf("выплата до порога: %v", err)
	}
	// 25% → транш 0 payable; сумма 30%
	_, _ = src.DemoRedeem(c.BatchID, 36, "ES") // 60/240 = 25%
	eng.Reconcile(c.ID)
	got, _ = eng.store.Get(c.ID)
	if got.Tranches[0].Status != TranchePayable {
		t.Fatalf("транш 0 не открыт при 25%%: %s", got.Tranches[0].Status)
	}
	if got.Tranches[0].Amount != Money(4_800_000_00)*30/100 {
		t.Fatalf("сумма транша 0: %d", got.Tranches[0].Amount)
	}
	if got.Tranches[1].Status != TranchePending {
		t.Fatal("транш 1 открыт при 25%")
	}
	entry, err := eng.PayTranche(c.ID, 0)
	if err != nil {
		t.Fatalf("pay: %v", err)
	}
	if entry.Kind != EntryTranchePayout {
		t.Fatalf("тип проводки: %s", entry.Kind)
	}
	// повторная выплата того же транша — ошибка
	if _, err := eng.PayTranche(c.ID, 0); err == nil {
		t.Fatal("повторная выплата транша прошла")
	}
}

// TestBonusGeo — начисление только в разрешённых странах; серые погашения
// считаются отдельно и не начисляются.
func TestBonusGeo(t *testing.T) {
	eng, src, c := newTestEngine(t, 240)
	c.Kind = KindBonus
	c.Pool = 240_000_00 // 1 000,00 за упаковку при 240 шт
	c.ChainID = "farmacias-madrid"
	c.AllowedCountries = []string{"ES"}
	c.Status = StatusActive
	eng.store.Save(c)

	_, _ = src.DemoRedeem(c.BatchID, 40, "ES") // разрешено
	_, _ = src.DemoRedeem(c.BatchID, 5, "MA")  // серый экспорт
	eng.Reconcile(c.ID)
	got, _ := eng.store.Get(c.ID)
	want := Money(1000_00) * 40
	if got.AccruedMoney != want {
		t.Fatalf("начислено %d, ожидалось %d", got.AccruedMoney, want)
	}
	if got.BlockedUnits != 5 || got.BlockedMoney != Money(1000_00)*5 {
		t.Fatalf("серые: units=%d money=%d", got.BlockedUnits, got.BlockedMoney)
	}
	// проводка начисления в журнале (Ref = "<contract>/<unit>")
	accruals := 0
	for _, e := range eng.led.EntriesTail(100) {
		if e.Kind == EntryBonusAccrual && len(e.Ref) > len(got.ID) && e.Ref[:len(got.ID)] == got.ID {
			accruals++
		}
	}
	if accruals < 40 {
		t.Fatalf("проводок начисления %d < 40", accruals)
	}
	// выплата
	if _, err := eng.PayoutBonus(got.ID); err != nil {
		t.Fatalf("payout: %v", err)
	}
	got, _ = eng.store.Get(got.ID)
	if got.AccruedMoney != 0 || got.PaidMoney != want {
		t.Fatalf("после выплаты: accrued=%d paid=%d", got.AccruedMoney, got.PaidMoney)
	}
	// повторная выплата — нечего выплачивать
	if _, err := eng.PayoutBonus(got.ID); err == nil {
		t.Fatal("повторная выплата бонуса прошла")
	}
}

// TestLedgerIntegrity — сумма дебетов == сумме кредитов; хеш-цепочка
// детерминирована (перезагрузка даёт тот же корень).
func TestLedgerIntegrity(t *testing.T) {
	dir := t.TempDir()
	path := dir + "/ledger.json"
	led := NewLedger(path)
	_, _ = led.Post("escrow:C1", "dist:D", 100_00, "EUR", EntryEscrowLock, "C1", Note{})
	_, _ = led.Post("mfr:M", "escrow:C1", 100_00, "EUR", EntryEscrowRelease, "C1", Note{})
	_, _ = led.Post("bonus:pool:B", "bonus:accrued:CH", 5_00, "EUR", EntryBonusAccrual, "B", Note{})
	// дебет == кредит
	var debit, credit Money
	for _, v := range led.Balances() {
		if v > 0 {
			debit += v
		} else {
			credit += -v
		}
	}
	if debit != credit {
		t.Fatalf("дебет %d != кредит %d", debit, credit)
	}
	root := led.Root()
	// перезагрузка — корень тот же
	led2 := NewLedger(path)
	if led2.Root() != root {
		t.Fatalf("хеш-цепочка после загрузки: %s != %s", led2.Root(), root)
	}
	// чекпоинт фиксирует высоту и корень
	cp := led.CheckpointFix("demo")
	if cp.Height != 1 || cp.Root == "" || cp.Entries != 3 {
		t.Fatalf("чекпоинт: %+v", cp)
	}
}

// TestReconcileIdempotent — повторные сверки не создают лишних проводок.
func TestReconcileIdempotent(t *testing.T) {
	eng, src, c := newTestEngine(t, 240)
	_ = eng.LockEscrow(c.ID)
	_ = src.DemoTransfer(c.BatchID, "dist-madrid", "Мадрид", "ES")
	for i := 0; i < 5; i++ {
		eng.Reconcile(c.ID)
	}
	var releases int
	for _, e := range eng.led.EntriesByRef(c.ID) {
		if e.Kind == EntryEscrowRelease {
			releases++
		}
	}
	if releases != 1 {
		t.Fatalf("выплат %d, ожидалась 1", releases)
	}
}
