package chain

import (
	"crypto/sha256"
	"encoding/hex"
	"fmt"
	"os"
	"path/filepath"
	"testing"

	"geocoin.parts/merkle"
)

func openTestStore(t *testing.T) *Store {
	t.Helper()
	st, err := Open(filepath.Join(t.TempDir(), "db"))
	if err != nil {
		t.Fatalf("Open: %v", err)
	}
	t.Cleanup(func() { _ = st.Close() })
	return st
}

func TestStoreUnitIndex(t *testing.T) {
	st := openTestStore(t)
	var ch [32]byte
	ch[0] = 7
	if err := st.PutUnit("aa", "batch-1", ch); err != nil {
		t.Fatalf("PutUnit: %v", err)
	}
	rec, ok, err := st.Unit("aa")
	if err != nil || !ok {
		t.Fatalf("Unit: ok=%v err=%v", ok, err)
	}
	if rec.BatchID != "batch-1" || rec.ClaimHash != "0700000000000000000000000000000000000000000000000000000000000000" {
		t.Fatalf("неверная запись: %+v", rec)
	}
	if _, ok, _ := st.Unit("bb"); ok {
		t.Fatalf("неизвестная единица должна отсутствовать")
	}
}

func TestStoreScansOrderAndIsolation(t *testing.T) {
	st := openTestStore(t)
	for _, ts := range []int64{300, 100, 200} {
		if err := st.AddScan(ScanRecord{UnitID: "u1", TS: ts, Lat: float64(ts) / 10, Lon: 0, Source: "public"}); err != nil {
			t.Fatalf("AddScan: %v", err)
		}
	}
	if err := st.AddScan(ScanRecord{UnitID: "u2", TS: 150}); err != nil {
		t.Fatalf("AddScan: %v", err)
	}
	got, err := st.Scans("u1")
	if err != nil {
		t.Fatalf("Scans: %v", err)
	}
	if len(got) != 3 {
		t.Fatalf("сканов u1: %d, ожидалось 3", len(got))
	}
	if got[0].TS != 100 || got[1].TS != 200 || got[2].TS != 300 {
		t.Fatalf("порядок сканов нарушен: %d, %d, %d", got[0].TS, got[1].TS, got[2].TS)
	}
	if other, _ := st.Scans("u2"); len(other) != 1 {
		t.Fatalf("сканы u2: %d, ожидался 1", len(other))
	}
}

func TestStoreMarkSpentIsAtomic(t *testing.T) {
	st := openTestStore(t)
	already, _, err := st.MarkSpent("u1", 1000)
	if err != nil || already {
		t.Fatalf("первое погашение: already=%v err=%v", already, err)
	}
	already, prev, err := st.MarkSpent("u1", 2000)
	if err != nil {
		t.Fatalf("второе погашение: %v", err)
	}
	if !already || prev != 1000 {
		t.Fatalf("повтор должен вернуть already=true и исходное время 1000, получено %v/%d", already, prev)
	}
	spent, ts, err := st.Spent("u1")
	if err != nil || !spent || ts != 1000 {
		t.Fatalf("Spent: spent=%v ts=%d err=%v", spent, ts, err)
	}
	if n, _ := st.SpentCount(); n != 1 {
		t.Fatalf("SpentCount = %d, ожидалось 1", n)
	}
}

func TestStoreImportsLegacyState(t *testing.T) {
	dir := t.TempDir()
	scans := filepath.Join(dir, "scans.jsonl")
	if err := os.WriteFile(scans, []byte(
		`{"unit_id":"u1","ts":10,"lat":1,"lon":2,"source":"public"}`+"\n"+
			`{"unit_id":"u1","ts":20,"lat":1,"lon":2,"source":"public"}`+"\n"+
			"битая строка\n"), 0o600); err != nil {
		t.Fatal(err)
	}
	spent := filepath.Join(dir, "spent-state.json")
	if err := os.WriteFile(spent, []byte(`{"batches":{"b1":{"u1":{"spent_at":10}}}}`), 0o600); err != nil {
		t.Fatal(err)
	}

	st := openTestStore(t)
	n, err := st.ImportScansJSONL(scans)
	if err != nil || n != 2 {
		t.Fatalf("ImportScansJSONL: n=%d err=%v", n, err)
	}
	if n, err := st.ImportSpentJSON(spent); err != nil || n != 1 {
		t.Fatalf("ImportSpentJSON: n=%d err=%v", n, err)
	}
	// повторный вызов ничего не делает (отметка импорта)
	if n, _ := st.ImportScansJSONL(scans); n != 0 {
		t.Fatalf("повторный импорт сканов: %d, ожидалось 0", n)
	}
	if scans, _ := st.Scans("u1"); len(scans) != 2 {
		t.Fatalf("после импорта сканов u1: %d, ожидалось 2", len(scans))
	}
	if spent, ts, _ := st.Spent("u1"); !spent || ts != 10 {
		t.Fatalf("после импорта погашений: spent=%v ts=%d", spent, ts)
	}
}

func TestChainUsesStoreForStatusAndRedeem(t *testing.T) {
	c, uid, code := mustChain(t)
	st := openTestStore(t)
	c.Store = st
	if n, err := c.IndexUnits(); err != nil || n != 1 {
		t.Fatalf("IndexUnits: n=%d err=%v", n, err)
	}

	spent, _, batchID, ok := c.Status(uid)
	if !ok || spent || batchID == "" {
		t.Fatalf("Status до погашения: ok=%v spent=%v batch=%q", ok, spent, batchID)
	}
	if err := c.Redeem(uid, code, 1234); err != nil {
		t.Fatalf("Redeem: %v", err)
	}
	if spent, ts, _, _ := c.Status(uid); !spent || ts != 1234 {
		t.Fatalf("после погашения: spent=%v ts=%d", spent, ts)
	}
	if err := c.Redeem(uid, code, 2000); err != ErrAlreadySpent {
		t.Fatalf("повторное погашение: %v, ожидался ErrAlreadySpent", err)
	}
}

// mustChain собирает партию из одной единицы так же, как её готовит provision.
func mustChain(t *testing.T) (*Chain, [32]byte, string) {
	t.Helper()
	dir := t.TempDir()
	unitHex := "1111111111111111111111111111111111111111111111111111111111111111"
	code := "AAAAAA-BBBBBB-CCCCCC-DDDDDD"
	var uid, ch [32]byte
	copy(uid[:], mustHex(t, unitHex))
	h := sha256.Sum256(append(append([]byte("geocoin:parts:claim:v1"), uid[:]...), []byte(code)...))
	ch = h
	leaf := merkle.Leaf(uid, ch)
	tree := merkle.NewTree([][32]byte{leaf})
	root := tree.Root()

	meta := fmt.Sprintf(`{"batch_id":"test-batch","label":"TEST","units":1,"batch_root":"%x"}`, root)
	if err := os.WriteFile(filepath.Join(dir, "batch.json"), []byte(meta), 0o600); err != nil {
		t.Fatal(err)
	}
	units := "unit_id_hex,claim_hash_hex\n" + unitHex + "," + hex.EncodeToString(ch[:]) + "\n"
	if err := os.WriteFile(filepath.Join(dir, "units.csv"), []byte(units), 0o600); err != nil {
		t.Fatal(err)
	}
	b, err := LoadBatch(dir)
	if err != nil {
		t.Fatalf("LoadBatch: %v", err)
	}
	c := New()
	if err := c.Anchor(b); err != nil {
		t.Fatalf("Anchor: %v", err)
	}
	return c, uid, code
}

func mustHex(t *testing.T, s string) []byte {
	t.Helper()
	b, err := hex.DecodeString(s)
	if err != nil || len(b) != 32 {
		t.Fatalf("bad hex: %v", err)
	}
	return b
}
