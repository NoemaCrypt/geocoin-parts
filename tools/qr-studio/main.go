// qr-studio — брендовые QR-коды для презентаций и печати.
//
// Рендерит векторный SVG с фирменным оформлением: скруглённые модули,
// стилизованные «глаза» поиска, градиент бренда и эмблема в центре с
// вырезанной областью (коррекция ошибок H — до 30% площади).
//
//	go run . -url https://check.geocoin.network -out qr-verify.svg
//	go run . -url https://check.geocoin.network -style dark -out qr-dark.svg
//	go run . -url ... -logo=false -out qr-plain.svg
package main

import (
	"flag"
	"fmt"
	"image"
	"log"
	"os"
	"strings"

	"github.com/boombuler/barcode"
	"github.com/boombuler/barcode/qr"
)

type style struct {
	BG      string // фон карточки кода ("" — прозрачный)
	FG      string // цвет модулей
	FG2     string // второй цвет градиента ("" — однотонный)
	Emblem  string // цвет эмблемы в центре
	Knockout string // цвет «выреза» под эмблемой
	Logo    bool
}

var palettes = map[string]style{
	"light": {
		BG: "#ffffff", Knockout: "#ffffff",
		FG: "#165c7d", FG2: "#0d4560", Emblem: "#165c7d", Logo: true,
	},
	"dark": {
		BG: "#165c7d", Knockout: "#165c7d",
		FG: "#ffffff", FG2: "#d9edf2", Emblem: "#ffffff", Logo: true,
	},
	"ink": {
		BG: "#ffffff", Knockout: "#ffffff",
		FG: "#0b2531", FG2: "#165c7d", Emblem: "#165c7d", Logo: true,
	},
}

func main() {
	url := flag.String("url", "https://check.geocoin.network", "данные QR (URL проверки)")
	out := flag.String("out", "qr.svg", "выходной SVG")
	name := flag.String("style", "light", "стиль: light | dark | ink")
	logo := flag.Bool("logo", true, "эмблема в центре (вырез)")
	quiet := flag.Int("quiet", 4, "тихая зона в модулях")
	flag.Parse()

	st, ok := palettes[*name]
	if !ok {
		log.Fatalf("неизвестный стиль %q (light|dark|ink)", *name)
	}
	if !*logo {
		st.Logo = false
	}

	code, err := qr.Encode(*url, qr.H, qr.Unicode)
	if err != nil {
		log.Fatalf("qr: %v", err)
	}
	code, err = barcode.Scale(code, code.Bounds().Dx(), code.Bounds().Dy())
	if err != nil {
		log.Fatalf("scale: %v", err)
	}

	m := matrix(code)
	n := len(m)
	if n == 0 {
		log.Fatal("пустая матрица")
	}

	svg := render(m, st, *quiet)
	if err := os.WriteFile(*out, []byte(svg), 0o644); err != nil {
		log.Fatal(err)
	}
	log.Printf("%s: %d×%d модулей, стиль %s → %s", *url, n, n, *name, *out)
}

// matrix вытаскивает модули из отрисованного кода в массив bool.
func matrix(code barcode.Barcode) [][]bool {
	b := code.Bounds()
	m := make([][]bool, b.Dy())
	for y := b.Min.Y; y < b.Max.Y; y++ {
		row := make([]bool, b.Dx())
		for x := b.Min.X; x < b.Max.X; x++ {
			r, _, _, _ := code.At(x, y).RGBA()
			row[x-b.Min.X] = r < 0x8000
		}
		m[y-b.Min.Y] = row
	}
	// Простая проверка: ровно три глаза поиска — каждый 7×7.
	if !hasFinder(m, 0, 0) || !hasFinder(m, len(m[0])-7, 0) || !hasFinder(m, 0, len(m)-7) {
		log.Fatalf("матрица не похожа на QR: нет глаз поиска")
	}
	return m
}

func hasFinder(m [][]bool, x0, y0 int) bool {
	if y0+7 > len(m) || x0+7 > len(m[0]) {
		return false
	}
	for y := 0; y < 7; y++ {
		for x := 0; x < 7; x++ {
			edge := y == 0 || y == 6 || x == 0 || x == 6
			inner := y >= 2 && y <= 4 && x >= 2 && x <= 4
			want := edge || inner
			if m[y0+y][x0+x] != want {
				return false
			}
		}
	}
	return true
}

// finderAt сообщает, входит ли модуль в один из трёх глаз поиска.
func finderAt(n, x, y int) bool {
	return (x < 7 && y < 7) || (x >= n-7 && y < 7) || (x < 7 && y >= n-7)
}

func render(m [][]bool, st style, quiet int) string {
	n := len(m)
	const pad = 2 // модулей поля внутри карточки сверх тихой зоны
	total := n + 2*(quiet+pad)
	f := func(v float64) string {
		s := fmt.Sprintf("%.2f", v)
		s = strings.TrimRight(strings.TrimRight(s, "0"), ".")
		return s
	}
	var b strings.Builder
	b.WriteString(`<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 `)
	b.WriteString(fmt.Sprint(total) + " " + fmt.Sprint(total))
	b.WriteString(`" width="1024" height="1024" role="img" aria-label="QR-код проверки">` + "\n")
	b.WriteString("<title>QR</title>\n<defs>\n")
	grad := st.FG2 != "" && st.FG2 != st.FG
	if grad {
		b.WriteString(`  <linearGradient id="fg" x1="0" y1="0" x2="1" y2="1">`)
		b.WriteString(`<stop offset="0" stop-color="` + st.FG + `"/><stop offset="1" stop-color="` + st.FG2 + `"/>`)
		b.WriteString("</linearGradient>\n")
	}
	// область выреза под эмблему
	ko := knockoutSize(n)
	kox := (n - ko) / 2
	fill := "url(#fg)"
	if !grad {
		fill = st.FG
	}
	b.WriteString("</defs>\n")

	if st.BG != "" {
		b.WriteString(`<rect width="` + fmt.Sprint(total) + `" height="` + fmt.Sprint(total) + `" fill="` + st.BG + `"/>` + "\n")
	}

	o := float64(quiet + pad)
	// модули
	for y := 0; y < n; y++ {
		for x := 0; x < n; x++ {
			if !m[y][x] || finderAt(n, x, y) {
				continue
			}
			if st.Logo && x >= kox && x < kox+ko && y >= kox && y < kox+ko {
				continue // вырез под эмблему
			}
			b.WriteString(`<rect x="` + f(o+float64(x)+0.06) + `" y="` + f(o+float64(y)+0.06) +
				`" width="0.88" height="0.88" rx="0.36" fill="` + fill + `"/>` + "\n")
		}
	}

	// глаза поиска: внешнее кольцо 7×7 со скруглением + центр 3×3
	eyes := [][2]int{{0, 0}, {n - 7, 0}, {0, n - 7}}
	for _, e := range eyes {
		x, y := o+float64(e[0]), o+float64(e[1])
		b.WriteString(`<path fill="` + fill + `" fill-rule="evenodd" d="` + ringPath(x, y, 7, 5, 1.9) + `"/>` + "\n")
		b.WriteString(`<rect x="` + f(x+2) + `" y="` + f(y+2) + `" width="3" height="3" rx="1.05" fill="` + fill + `"/>` + "\n")
	}

	// эмблема в вырезе
	if st.Logo {
		x := o + float64(kox)
		c := x + float64(ko)/2
		b.WriteString(`<rect x="` + f(x) + `" y="` + f(x) + `" width="` + fmt.Sprint(ko) + `" height="` + fmt.Sprint(ko) +
			`" rx="` + f(float64(ko)*0.22) + `" fill="` + st.Knockout + `"/>` + "\n")
		b.WriteString(emblem(c, float64(ko)*0.40, st.Emblem))
	}

	b.WriteString("</svg>\n")
	return b.String()
}

// knockoutSize — сторона выреза в модулях (~18% стороны кода).
func knockoutSize(n int) int {
	k := n / 100 * 18
	if k < 7 {
		k = 7
	}
	if k%2 != n%2 {
		k++
	}
	return k
}

// ringPath — скруглённое кольцо (внешний квадрат size, внутренний size-inset
// с отступом inset модулей, скругление r).
func ringPath(x, y, size, inner, r float64) string {
	outer := roundRect(x, y, size, size, r)
	ix, iy := x+(size-inner)/2, y+(size-inner)/2
	hole := roundRect(ix, iy, inner, inner, r*inner/size)
	return outer + " " + hole
}

func roundRect(x, y, w, h, r float64) string {
	f := func(v float64) string {
		s := fmt.Sprintf("%.2f", v)
		return strings.TrimRight(strings.TrimRight(s, "0"), ".")
	}
	return "M" + f(x+r) + " " + f(y) +
		"H" + f(x+w-r) + "A" + f(r) + " " + f(r) + " 0 0 1 " + f(x+w) + " " + f(y+r) +
		"V" + f(y+h-r) + "A" + f(r) + " " + f(r) + " 0 0 1 " + f(x+w-r) + " " + f(y+h) +
		"H" + f(x+r) + "A" + f(r) + " " + f(r) + " 0 0 1 " + f(x) + " " + f(y+h-r) +
		"V" + f(y+r) + "A" + f(r) + " " + f(r) + " 0 0 1 " + f(x+r) + " " + f(y) + "Z"
}

// emblem — фирменный знак: две разорванные дуги и точка в центре.
func emblem(cx, r float64, color string) string {
	f := func(v float64) string {
		s := fmt.Sprintf("%.2f", v)
		return strings.TrimRight(strings.TrimRight(s, "0"), ".")
	}
	var b strings.Builder
	b.WriteString(`<g fill="none" stroke="` + color + `" stroke-linecap="round">` + "\n")
	b.WriteString(`<circle cx="` + f(cx) + `" cy="` + f(cx) + `" r="` + f(r*0.78) +
		`" stroke-width="` + f(r*0.30) + `" stroke-dasharray="` + f(2*3.14159*r*0.78*0.56) + ` ` +
		f(2*3.14159*r*0.78*0.44) + `" transform="rotate(-38 ` + f(cx) + ` ` + f(cx) + `)"/>` + "\n")
	b.WriteString(`<circle cx="` + f(cx) + `" cy="` + f(cx) + `" r="` + f(r*0.36) +
		`" stroke-width="` + f(r*0.28) + `" stroke-dasharray="` + f(2*3.14159*r*0.36*0.5) + ` ` +
		f(2*3.14159*r*0.36*0.5) + `" transform="rotate(126 ` + f(cx) + ` ` + f(cx) + `)"/>` + "\n")
	b.WriteString("</g>\n")
	b.WriteString(`<circle cx="` + f(cx) + `" cy="` + f(cx) + `" r="` + f(r*0.17) + `" fill="` + color + `"/>` + "\n")
	return b.String()
}

var _ = image.Rect
