package sheet

import "fmt"

// Brand — оформление этикетки: палитра, локап в шапке и тексты шаблона.
// nil в вызовах равносилен DefaultBrand (исходный вид GeoCoin Parts).
type Brand struct {
	Name   string // локап в шапке («GEOCOIN PARTS»)
	Line   string // правая подпись шапки («PARTS · DEFENSE IN DEPTH»)
	RGB    [3]float64
	Dark   [3]float64 // цвет названия продукта
	Texts  BrandTexts
	Emblem bool // эмблема в шапке
}

// BrandTexts — подписи шаблона на этикетке.
type BrandTexts struct {
	VerifyHint  string // строка под названием продукта
	PublicCap   string // подпись под открытым QR
	Scratch     string // заголовок скретч-зоны
	ScratchHint string // подсказка под кодом
	ScratchNote string // вторая строка подсказки
	Footer      string // сервисная строка внизу
}

var DefaultBrand = &Brand{
	Name: "GEOCOIN PARTS",
	Line: "ANTI-COUNTERFEIT REGISTRY",
	RGB:  [3]float64{0.839, 0.659, 0.310},
	Dark: [3]float64{0, 0, 0},
	Texts: BrandTexts{
		VerifyHint:  "Scan the outer QR to verify before installation",
		PublicCap:   "PUBLIC · verify on geocoin.network",
		Scratch:     "INSTALL CODE — under scratch",
		ScratchHint: "or type the code",
		ScratchNote: "groups of 6, no 0/O/1/I/l",
		Footer:      "geo:claim",
	},
}

// CantabriaBrand — Cantabria Labs: бирюза #165c7d, шапка-плашка, испанский текст.
var CantabriaBrand = &Brand{
	Name: "CANTABRIA LABS",
	// логотип клиента уже несёт подпись «celebrate life» — строка справа не нужна
	Line: "",
	RGB:  [3]float64{0.086, 0.361, 0.490},
	Dark: [3]float64{0.043, 0.118, 0.157},
	Texts: BrandTexts{
		VerifyHint:  "Escanee el QR exterior para verificar antes de comprar",
		PublicCap:   "PUBLICO · verifique en check.geocoin.network",
		Scratch:     "CÓDIGO DE ACTIVACIÓN — bajo la capa",
		ScratchHint: "o escriba el código",
		ScratchNote: "grupos de 6, sin 0/O/1/I/l",
		Footer:      "verificación",
	},
	Emblem: true,
}

// BrandByName — профиль оформления по имени флага (-brand).
func BrandByName(name string) (*Brand, error) {
	switch name {
	case "", "geocoin":
		return DefaultBrand, nil
	case "cantabria":
		return CantabriaBrand, nil
	}
	return nil, fmt.Errorf("неизвестный бренд этикеток %q (geocoin|cantabria)", name)
}

// brandOr — nil-safe доступ к профилю в отрисовке.
func brandOr(b *Brand) *Brand {
	if b == nil {
		return DefaultBrand
	}
	return b
}
