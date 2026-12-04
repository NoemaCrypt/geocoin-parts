package finance

import "fmt"

// Money — сумма в минорных единицах (копейках) выбранной валюты.
// Только целочисленная арифметика: float в деньгах запрещён (ошибка округления
// недопустима в расчётах эскроу/траншей/бонусов).
type Money int64

// FormatMoney — «4 800 000,00» (мажорные единицы, разделители тысяч — пробел,
// десятичный разделитель — запятая). Отображение, не для CSV/JSON.
func FormatMoney(m Money) string {
	neg := m < 0
	if neg {
		m = -m
	}
	major := int64(m) / 100
	minor := int64(m) % 100
	digits := fmt.Sprintf("%d", major)
	// вставляем пробелы справа налево
	out := make([]byte, 0, len(digits)+len(digits)/3+1)
	for i, d := range []byte(digits) {
		if i > 0 && (len(digits)-i)%3 == 0 {
			out = append(out, ' ')
		}
		out = append(out, d)
	}
	s := fmt.Sprintf("%s,%02d", string(out), minor)
	if neg {
		s = "-" + s
	}
	return s
}

// SplitByPercents распределяет total по процентам pct (целочисленно).
// Остаток округления (total − Σ⌊total·pct/100⌋) добавляется к последнему
// ненулевому траншу — сумма распределения всегда сходится точно в total.
// Длина результата совпадает с длиной pct.
func SplitByPercents(total Money, pct []int) []Money {
	out := make([]Money, len(pct))
	sum := Money(0)
	for i, p := range pct {
		if p < 0 {
			p = 0
		}
		out[i] = total * Money(p) / 100
		sum += out[i]
	}
	for i := len(pct) - 1; i >= 0; i-- {
		if pct[i] > 0 {
			out[i] += total - sum
			break
		}
	}
	return out
}

// SharePct — доля redeemed/total в процентах 0..100 (0 при total == 0).
func SharePct(redeemed, total int) int {
	if total <= 0 {
		return 0
	}
	return 100 * redeemed / total
}
