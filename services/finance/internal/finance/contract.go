// Договоры финансового контура: эскроу (DvP), рассрочка с траншами по
// подтверждённому выбытию, ретро-бонусы по геозонам.
//
// Договор всегда привязан к партии учётного контура (batch_id) и получает
// от backend'а геопартии (custody) и счётчик погашений — это «источник
// истины» о товаре; финансовый контур только переводит товарные события
// в обязательства и проводки. В проде договоры живут в финансовом
// сайдчейне (профиль `financial`, policy 2/2); в демо — JSON-файл.
package finance

import (
	"encoding/json"
	"fmt"
	"os"
	"sort"
	"strconv"
	"strings"
	"sync"
	"time"
)

// Kind — тип договора.
const (
	KindEscrow      = "escrow"      // Сценарий А: поставка Delivery-vs-Payment
	KindInstallment = "installment" // Сценарий Б: отсрочка платежа под выбытие
	KindBonus       = "bonus"       // Сценарий В: ретро-бонусы за подтверждённую реализацию
)

// Статусы договоров.
const (
	StatusDraft     = "draft"     // создан, депозит не зафиксирован
	StatusLocked    = "locked"    // эскроу: депозит заблокирован, ожидает отгрузки
	StatusActive    = "active"    // рассрочка/бонусы: договор в работе
	StatusAccepted  = "accepted"  // эскроу: партия принята на склад дистрибьютора
	StatusReleased  = "released"  // эскроу: оплата производителю выплачена
	StatusCancelled = "cancelled" // эскроу: возврат депозита
	StatusCompleted = "completed" // рассрочка: все транши выплачены
	StatusClosed    = "closed"    // бонусы: пул закрыт/выплачен
)

// Статусы траншей рассрочки.
const (
	TranchePending = "pending" // порог погашения не достигнут
	TranchePayable = "payable" // порог достигнут (или срок договора) — к выплате
	TrancheSettled = "settled" // выплачен (проводка + settlement-отчёт)
)

// Tranche — транш рассрочки: порог по подтверждённому выбытию и доля суммы
// договора. pay_pct траншей сходится в 100 (остаток округления — последний).
type Tranche struct {
	RedeemPct int    `json:"redeem_pct"` // порог: % погашенных упаковок партии
	PayPct    int    `json:"pay_pct"`    // доля суммы договора, %
	Status    string `json:"status"`
	Amount    Money  `json:"amount"` // фиксируется при переводе в payable
	PaidAt    int64  `json:"paid_at,omitempty"`
	Note      string   `json:"note,omitempty"` // причина перевода (порог/срок)
	NoteKey   string   `json:"note_key,omitempty"`
	NoteArgs  []string `json:"note_args,omitempty"`
}

// Zone — геозона стороны договора (совместима с DealerZone учётного контура).
type Zone struct {
	DealerID string `json:"dealer_id"`
	Name     string `json:"name"`
	Country  string `json:"country"` // ISO-3166 alpha-2
}

// Contract — договор финансового контура.
// DefaultCurrency — валюта контура, если запрос не указал свою.
const DefaultCurrency = "EUR"

type Contract struct {
	ID           string    `json:"id"` // ESC-0001 / INS-0001 / BON-0001
	Kind         string    `json:"kind"`
	BatchID      string    `json:"batch_id"`            // партия учётного контура
	Label        string    `json:"label,omitempty"`     // человекочитаемая метка партии
	Currency     string    `json:"currency"`            // ISO-4217 (EUR по умолчанию)
	Sum          Money     `json:"sum"`                 // сумма договора (минорные единицы)
	Manufacturer string    `json:"manufacturer"`        // наименование/идентификатор завода
	Distributor  string    `json:"distributor"`         // наименование/идентификатор дистрибьютора
	Zone         Zone      `json:"zone"`                // допустимая геозона дистрибьютора
	AutoRelease  bool      `json:"auto_release"`        // эскроу: авто-выплата при приёмке
	TermDays     int       `json:"term_days,omitempty"` // срок рассрочки, дней (60–120)
	Tranches     []Tranche `json:"tranches,omitempty"`  // рассрочка
	// Ретро-бонусы: пул на партию, распределяемый по погашенным упаковкам
	// внутри разрешённых стран. Бонус за единицу = Pool / UnitsTotal.
	ChainID          string   `json:"chain_id,omitempty"` // аптечная сеть/дистрибьютор
	AllowedCountries []string `json:"allowed_countries,omitempty"`
	Pool             Money    `json:"pool,omitempty"` // пул бонусов
	Status           string   `json:"status"`
	CreatedAt        int64    `json:"created_at"`

	// — runtime-данные, обновляются сверкой с учётным контуром —
	UnitsTotal     int    `json:"units_total,omitempty"`
	UnitsRedeemed  int    `json:"units_redeemed,omitempty"`
	CustodyHolder  string `json:"custody_holder,omitempty"`
	CustodyCountry string `json:"custody_country,omitempty"`
	AcceptedAt     int64  `json:"accepted_at,omitempty"`
	ReleasedAt     int64  `json:"released_at,omitempty"`
	// BlockedUnits/BlockedMoney — погашения за пределами разрешённых стран
	// (серый экспорт): не начисляются, показываются в панели.
	BlockedUnits int   `json:"blocked_units,omitempty"`
	BlockedMoney Money `json:"blocked_money,omitempty"`
	// LastRedemCount — курсор сверки: сколько погашений из списка учётного
	// контура уже обработано (список отсортирован по времени, дописывается
	// в конец; счётчик устойчив к погашениям в одну секунду).
	LastRedemCount int   `json:"last_redem_count,omitempty"`
	AccruedMoney   Money `json:"accrued_money,omitempty"` // начислено (проводками)
	PaidMoney      Money `json:"paid_money,omitempty"`    // выплачено (settlement)
	DueAt          int64 `json:"due_at,omitempty"`        // срок оплаты рассрочки
}

// AccountDist / AccountMfr — имена счетов сторон договора.
func (c *Contract) AccountDist() string    { return "dist:" + c.Distributor }
func (c *Contract) AccountMfr() string     { return "mfr:" + c.Manufacturer }
func (c *Contract) AccountEscrow() string  { return "escrow:" + c.ID }
func (c *Contract) AccountPool() string    { return "bonus:pool:" + c.ID }
func (c *Contract) AccountAccrued() string { return "bonus:accrued:" + c.ChainID }

// BonusPerUnit — бонус за единицу (пул / число упаковок, целочисленно вниз).
func (c *Contract) BonusPerUnit() Money {
	if c.UnitsTotal <= 0 {
		return 0
	}
	return c.Pool / Money(c.UnitsTotal)
}

// DueDateTs — срок оплаты рассрочки (created + TermDays), 0 если не задан.
func (c *Contract) DueDateTs() int64 {
	if c.TermDays <= 0 {
		return 0
	}
	return c.CreatedAt + int64(c.TermDays)*86400
}

// ContractStore — хранилище договоров (в памяти + JSON, как custody).
type ContractStore struct {
	mu   sync.Mutex
	byID map[string]*Contract
	seq  int
	path string
}

func NewContractStore(path string) *ContractStore {
	s := &ContractStore{byID: map[string]*Contract{}, path: path}
	s.Load()
	return s
}

// Create — создаёт договор и присваивает идентификатор вида ESC-0001.
func (s *ContractStore) Create(c *Contract) *Contract {
	s.mu.Lock()
	defer s.mu.Unlock()
	var prefix string
	switch c.Kind {
	case KindEscrow:
		prefix = "ESC"
	case KindInstallment:
		prefix = "INS"
	case KindBonus:
		prefix = "BON"
	default:
		prefix = "FIN"
	}
	s.seq++
	c.ID = fmt.Sprintf("%s-%04d", prefix, s.seq)
	if c.CreatedAt == 0 {
		c.CreatedAt = time.Now().Unix()
	}
	switch c.Kind {
	case KindEscrow:
		if c.Status == "" {
			c.Status = StatusDraft
		}
	case KindInstallment, KindBonus:
		c.Status = StatusActive
		if c.Kind == KindInstallment {
			c.DueAt = c.DueDateTs()
		}
	}
	s.byID[c.ID] = c
	s.persistLocked()
	return c
}

// Get — договор по идентификатору.
func (s *ContractStore) Get(id string) (*Contract, bool) {
	s.mu.Lock()
	defer s.mu.Unlock()
	c, ok := s.byID[id]
	return c, ok
}

// Save — сохраняет изменения договора (после мутаций engine).
func (s *ContractStore) Save(c *Contract) {
	s.mu.Lock()
	defer s.mu.Unlock()
	s.persistLocked()
}

// List — снимок списка договоров (сортировка: новые сверху).
func (s *ContractStore) List() []*Contract {
	s.mu.Lock()
	defer s.mu.Unlock()
	out := make([]*Contract, 0, len(s.byID))
	for _, c := range s.byID {
		out = append(out, c)
	}
	sort.Slice(out, func(i, j int) bool { return out[i].ID > out[j].ID })
	return out
}

// persistLocked — JSON-файл состояния.
func (s *ContractStore) persistLocked() {
	if s.path == "" {
		return
	}
	list := make([]*Contract, 0, len(s.byID))
	for _, c := range s.byID {
		list = append(list, c)
	}
	raw, err := json.MarshalIndent(list, "", "  ")
	if err != nil {
		return
	}
	_ = os.WriteFile(s.path, raw, 0o600)
}

// Load восстанавливает договоры и счётчик идентификаторов.
func (s *ContractStore) Load() {
	if s.path == "" {
		return
	}
	raw, err := os.ReadFile(s.path)
	if err != nil {
		return
	}
	var list []*Contract
	if json.Unmarshal(raw, &list) != nil {
		return
	}
	for _, c := range list {
		if c.ID != "" {
			s.byID[c.ID] = c
			if n := seqOf(c.ID); n > s.seq {
				s.seq = n
			}
		}
	}
}

// seqOf — числовой суффикс идентификатора «ESC-0007» → 7.
func seqOf(id string) int {
	i := strings.LastIndexByte(id, '-')
	if i < 0 {
		return 0
	}
	n, err := strconv.Atoi(id[i+1:])
	if err != nil {
		return 0
	}
	return n
}
