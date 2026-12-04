// Источник товарных данных для финансового контура.
//
// Source абстрагирует «учётный контур»: custody партии, счётчики погашений,
// список погашенных единиц с гео-принадлежностью. Прод-интеграция — polling
// REST API verification backend (/api/batch/{id}/finance); демо-режим без
// backend'а — синтетический источник (демо-партия с управляемым потоком
// погашений для показа траншей/бонусов в панели).
package finance

import (
	"encoding/json"
	"fmt"
	"net/http"
	"sync"
	"time"
)

// Redemption — погашенная единица партии (для начисления бонусов).
type Redemption struct {
	UnitID  string `json:"unit_id"`
	TS      int64  `json:"ts"`
	Holder  string `json:"holder"`  // custody-владелец на момент погашения
	Country string `json:"country"` // ISO-страна custody-зоны
}

// BatchState — товарное состояние партии из учётного контура.
type BatchState struct {
	BatchID       string             `json:"batch_id"`
	Label         string             `json:"label,omitempty"`
	UnitsTotal    int                `json:"units_total"`
	UnitsRedeemed int                `json:"units_redeemed"`
	Custody       *BatchCustodyState `json:"custody,omitempty"`
	Redemptions   []Redemption       `json:"redemptions,omitempty"`
}

// BatchCustodyState — custody партии из учётного контура.
type BatchCustodyState struct {
	Holder   string `json:"holder"`
	Zone     string `json:"zone,omitempty"`
	ZoneName string `json:"zone_name,omitempty"`
	Country  string `json:"country,omitempty"`
	Since    int64  `json:"since_ts,omitempty"`
}

// Holder — custody-владелец партии (пусто — custody ещё не переводилась).
func (s *BatchState) Holder() string {
	if s.Custody != nil {
		return s.Custody.Holder
	}
	return ""
}

// Country — страна текущей custody-зоны.
func (s *BatchState) Country() string {
	if s.Custody != nil {
		return s.Custody.Country
	}
	return ""
}

// Source — источник состояний партий.
type Source interface {
	BatchState(batchID string) (*BatchState, error)
}

// BackendSource — polling REST API verification backend (учётный контур).
type BackendSource struct {
	Base   string // базовый URL, напр. http://127.0.0.1:8087
	Client *http.Client
}

func NewBackendSource(base string) *BackendSource {
	return &BackendSource{Base: base, Client: &http.Client{Timeout: 5 * time.Second}}
}

func (b *BackendSource) BatchState(batchID string) (*BatchState, error) {
	url := fmt.Sprintf("%s/api/batch/%s/finance", b.Base, batchID)
	resp, err := b.Client.Get(url)
	if err != nil {
		return nil, err
	}
	defer resp.Body.Close()
	if resp.StatusCode != http.StatusOK {
		return nil, fmt.Errorf("backend %s: статус %d", url, resp.StatusCode)
	}
	var st BatchState
	if err := json.NewDecoder(resp.Body).Decode(&st); err != nil {
		return nil, err
	}
	return &st, nil
}

// DemoSource — синтетический источник для стендов без учётного контура.
// Предзаготовленная партия + управляемые «продажи» (кнопки панели/скрипт).
type DemoSource struct {
	mu      sync.Mutex
	batches map[string]*BatchState
}

func NewDemoSource() *DemoSource {
	d := &DemoSource{batches: map[string]*BatchState{}}
	// Демо-партия «по умолчанию»: 240 упаковок инсулина, custody у завода.
	d.batches["DEMO-LOT-0001"] = &BatchState{
		BatchID: "DEMO-LOT-0001", Label: "PHARMA-INSULIN-LOT-0001",
		UnitsTotal: 240, Custody: &BatchCustodyState{Holder: "factory", ZoneName: "Завод"},
	}
	return d
}

func (d *DemoSource) BatchState(batchID string) (*BatchState, error) {
	d.mu.Lock()
	defer d.mu.Unlock()
	st, ok := d.batches[batchID]
	if !ok {
		return nil, fmt.Errorf("демо-источник: партия %s не найдена", batchID)
	}
	// копия, чтобы вызывающий код не менял внутренности
	out := *st
	out.Redemptions = append([]Redemption(nil), st.Redemptions...)
	return &out, nil
}

// DemoTransfer — перевод custody партии (демо-приёмка дистрибьютором).
func (d *DemoSource) DemoTransfer(batchID, holder, zone, country string) error {
	d.mu.Lock()
	defer d.mu.Unlock()
	st, ok := d.batches[batchID]
	if !ok {
		return fmt.Errorf("демо-источник: партия %s не найдена", batchID)
	}
	st.Custody = &BatchCustodyState{Holder: holder, Zone: zone, ZoneName: zone, Country: country, Since: time.Now().Unix()}
	return nil
}

// DemoRedeem — регистрирует n погашений в указанной стране (серые — вне
// allowed_countries договора, начисления по ним блокируются).
func (d *DemoSource) DemoRedeem(batchID string, n int, country string) (int, error) {
	if n <= 0 || n > 500 {
		return 0, fmt.Errorf("демо-погашение: n должно быть 1..500")
	}
	d.mu.Lock()
	defer d.mu.Unlock()
	st, ok := d.batches[batchID]
	if !ok {
		return 0, fmt.Errorf("демо-источник: партия %s не найдена", batchID)
	}
	if st.UnitsRedeemed+n > st.UnitsTotal {
		return 0, fmt.Errorf("демо-погашение: превышен размер партии (%d+%d > %d)",
			st.UnitsRedeemed, n, st.UnitsTotal)
	}
	holder := st.Holder()
	if country != "" && st.Custody != nil {
		st.Custody.Country = country
	}
	ts := time.Now().Unix()
	for i := 0; i < n; i++ {
		st.UnitsRedeemed++
		st.Redemptions = append(st.Redemptions, Redemption{
			UnitID:  fmt.Sprintf("%s-%04d", batchID, st.UnitsRedeemed),
			TS:      ts,
			Holder:  holder,
			Country: st.Country(),
		})
	}
	return n, nil
}

// DemoIDs — список демо-партий (для панели).
func (d *DemoSource) DemoIDs() []string {
	d.mu.Lock()
	defer d.mu.Unlock()
	out := make([]string, 0, len(d.batches))
	for id := range d.batches {
		out = append(out, id)
	}
	return out
}
