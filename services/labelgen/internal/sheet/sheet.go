// Package sheet — тиражный профиль печати этикеток «GeoCoin Parts».
//
// Один лист A4 — сетка этикеток. На каждой этикетке:
//   - открытая зона: QR с unit_id (проверка до покупки) + публичный серийник;
//   - СКРЕТЧ-ЗОНА (пунктирная рамка): QR с claim_code + текстовый дубль
//     Base58 группами по 6 — закрывается скретч-наклейкой при печати тиража;
//   - сервисная строка: метка партии и индекс лист/этикетка для сверочника.
//
// Выход: labels.svg (вектор, просмотр/веб) и labels.pdf (вектор, печать) —
// модули QR рисуются прямоугольниками, шрифты base-14 (текст только ASCII).
package sheet

import (
	"fmt"
	"strings"
)

const (
	// A4 в мм
	A4W = 210.0
	A4H = 297.0

	// DefaultLabel geometry
	LabelW    = 90.0
	LabelH    = 54.0
	Cols      = 2
	Rows      = 5
	MarginX   = 12.5
	MarginY   = 11.5
	GapX      = 5.0
	GapY      = 2.5 // 5×54 + 4×2.5 + поля ≤ 297 — иначе нижний ряд уходит за лист
)

// Label — данные одной этикетки.
type Label struct {
	UnitID           string // hex64
	ClaimCode        string // XXXXXX-XXXXXX-XXXXXX-XXXXXX
	BatchName        string
	Serial           string // короткий публичный серийник (первые 16 hex)
	PublicURL        string // что кодирует внешний QR (страница проверки)
	RedeemURL        string // что кодирует scratch-QR: глубокая ссылка активации /r/{code}
	Item             string // наименование имущества (детали)
	IssueAddress     string // адрес выпуска (типография)
	RecipientName    string // кому передана партия: наименование
	RecipientAddress string // кому передана партия: адрес
}

// issuedTo — строка «выпущено: адрес · передано: наименование, адрес» для шапки листа.
func issuedTo(labels []Label) string {
	l := labels[0]
	var parts []string
	if l.IssueAddress != "" {
		parts = append(parts, "issued: "+l.IssueAddress)
	}
	if l.RecipientName != "" || l.RecipientAddress != "" {
		parts = append(parts, "to: "+strings.TrimSpace(l.RecipientName+", "+l.RecipientAddress))
	}
	return strings.Join(parts, " · ")
}

// SheetsCount — сколько листов A4 нужно для n этикеток.
func SheetsCount(n int) int {
	per := Cols * Rows
	return (n + per - 1) / per
}

// mm→pt
func mm(v float64) float64 { return v * 72.0 / 25.4 }

// gridPosSVG — позиция этикетки на листе (мм, от ЛЕВОГО ВЕРХНЕГО угла — SVG).
func gridPosSVG(idx int) (x, y float64) {
	col := idx % Cols
	row := (idx / Cols) % Rows
	x = MarginX + float64(col)*(LabelW+GapX)
	y = MarginY + float64(row)*(LabelH+GapY)
	return x, y
}

// gridPosPDF — та же позиция от ЛЕВОГО НИЖНЕГО угла (PDF); возвращает верх этикетки.
func gridPosPDF(idx int) (x, y float64) {
	x, yt := gridPosSVG(idx)
	return x, A4H - yt
}

// ─────────────────────────────────────────────────────────────────────────────
// SVG

// SVGSheet — один лист этикеток в SVG.
func SVGSheet(labels []Label, sheetIdx int) string {
	var b strings.Builder
	fmt.Fprintf(&b, "<svg xmlns=\"http://www.w3.org/2000/svg\" width=\"%.1fmm\" height=\"%.1fmm\" viewBox=\"0 0 %.1f %.1f\">",
		A4W, A4H, A4W, A4H)
	fmt.Fprintf(&b, "<rect width=\"%.1f\" height=\"%.1f\" fill=\"white\"/>", A4W, A4H)
	issTo := issuedTo(labels)
	sheetTitle := "GeoCoin Parts · " + svgEsc(labels[0].BatchName) + " · sheet " + fmt.Sprint(sheetIdx)
	if issTo != "" {
		sheetTitle += " · " + svgEsc(issTo)
	}
	fmt.Fprintf(&b, "<text x=\"%.1f\" y=\"%.1f\" font-size=\"3.2\" fill=\"#888\" font-family=\"monospace\">%s</text>",
		6.0, 6.5, sheetTitle)

	for i, l := range labels {
		x, y := gridPosSVG(i)
		drawLabelSVG(&b, l, x, y)
	}
	b.WriteString("</svg>")
	return b.String()
}

func drawLabelSVG(b *strings.Builder, l Label, x, y float64) {
	// рамка этикетки
	fmt.Fprintf(b, "<rect x=\"%.1f\" y=\"%.1f\" width=\"%.1f\" height=\"%.1f\" fill=\"none\" stroke=\"#000\" stroke-width=\"0.3\"/>", x, y, LabelW, LabelH)

	// шапка
	title := "GeoCoin Parts — original part"
	if l.Item != "" {
		title = "GeoCoin Parts — " + svgEsc(l.Item)
	}
	fmt.Fprintf(b, "<text x=\"%.1f\" y=\"%.1f\" font-size=\"3.4\" font-weight=\"bold\" font-family=\"sans-serif\" fill=\"#000\">%s</text>", x+3, y+6, title)
	fmt.Fprintf(b, "<text x=\"%.1f\" y=\"%.1f\" font-size=\"2.6\" font-family=\"sans-serif\" fill=\"#000\">Scan the outer QR to verify before installation</text>", x+3, y+10.5)
	fmt.Fprintf(b, "<text x=\"%.1f\" y=\"%.1f\" font-size=\"2.6\" font-family=\"monospace\" fill=\"#000\">unit %s…</text>", x+3, y+14.5, l.Serial)
	fmt.Fprintf(b, "<text x=\"%.1f\" y=\"%.1f\" font-size=\"2.2\" font-family=\"monospace\" fill=\"#555\">batch %s</text>", x+3, y+18, svgEsc(l.BatchName))

	// открытый QR (unit_id), слева
	outerData := l.PublicURL
	if outerData == "" {
		outerData = l.UnitID
	}
	drawQRSVG(b, outerData, x+3, y+20.5, 28)

	// подпись под открытым QR
	fmt.Fprintf(b, "<text x=\"%.1f\" y=\"%.1f\" font-size=\"2.3\" font-family=\"sans-serif\" fill=\"#000\">PUBLIC · verify on geocoin.network</text>", x+3, y+53)

	// скретч-зона (справа)
	sx, sy, sw, sh := x+36, y+20.5, LabelW-36-3, 32.0
	fmt.Fprintf(b, "<rect x=\"%.1f\" y=\"%.1f\" width=\"%.1f\" height=\"%.1f\" fill=\"none\" stroke=\"#000\" stroke-width=\"0.3\" stroke-dasharray=\"1.4 1\"/>", sx, sy, sw, sh)
	fmt.Fprintf(b, "<text x=\"%.1f\" y=\"%.1f\" font-size=\"2.4\" font-weight=\"bold\" font-family=\"sans-serif\" fill=\"#000\">INSTALL CODE — under scratch</text>", sx+2, sy+5)
	scratchData := l.RedeemURL
	if scratchData == "" { // фолбэк для старых батчей без RedeemURL
		scratchData = strings.ReplaceAll(l.ClaimCode, "-", "")
	}
	drawQRSVG(b, scratchData, sx+2, sy+6.5, 15.5)
	fmt.Fprintf(b, "<text x=\"%.1f\" y=\"%.1f\" font-size=\"2.5\" font-family=\"monospace\" fill=\"#000\">%s</text>", sx+2, sy+27, l.ClaimCode)
	fmt.Fprintf(b, "<text x=\"%.1f\" y=\"%.1f\" font-size=\"1.9\" font-family=\"sans-serif\" fill=\"#555\">or type the code, groups of 6, no 0/O/1/I/l</text>", sx+2, sy+30.2)

	// низ: сервисная строка
}

// drawQRSVG рисует матрицу QR чёрными квадратами (мм координаты).
// drawQRSVG рисует QR в фирменном стиле: тихая зона с золотой рамкой,
// круглые модули-точки, скруглённые глазки-искатели.
func drawQRSVG(b *strings.Builder, data string, x, y, size float64) {
	qr, err := encodeQR(data)
	if err != nil {
		return
	}
	bd := qr.Bounds()
	n := bd.Dx() // квадрат
	step := size / float64(n)

	// тихая зона: тонкая золотая рамка
	pad := 1.2
	fmt.Fprintf(b, "<rect x=\"%.2f\" y=\"%.2f\" width=\"%.2f\" height=\"%.2f\" rx=\"1.2\" fill=\"none\" stroke=\"#d6a84f\" stroke-width=\"0.35\"/>",
		x-pad, y-pad, size+2*pad, size+2*pad)

	fmt.Fprintf(b, "<g fill=\"#000\">")
	for j := 0; j < bd.Dy(); j++ {
		for i := 0; i < bd.Dx(); i++ {
			if !qr.At(i, j) || inFinder(i, j, n) {
				continue
			}
			fmt.Fprintf(b, "<circle cx=\"%.2f\" cy=\"%.2f\" r=\"%.2f\"/>",
				x+(float64(i)+0.5)*step, y+(float64(j)+0.5)*step, step*0.46)
		}
	}
	b.WriteString("</g>")

	// глазки: скруглённое кольцо + точка в центре
	fmt.Fprintf(b, "<g stroke=\"#000\" fill=\"none\">")
	for _, f := range [][2]int{{0, 0}, {n - 7, 0}, {0, n - 7}} {
		fx, fy := x+float64(f[0])*step, y+float64(f[1])*step
		fmt.Fprintf(b, "<rect x=\"%.2f\" y=\"%.2f\" width=\"%.2f\" height=\"%.2f\" rx=\"%.2f\" stroke-width=\"%.2f\"/>",
			fx+step*0.5, fy+step*0.5, step*6, step*6, step*1.4, step*1.0)
	}
	b.WriteString("</g><g fill=\"#000\">")
	for _, f := range [][2]int{{0, 0}, {n - 7, 0}, {0, n - 7}} {
		fx, fy := x+float64(f[0])*step, y+float64(f[1])*step
		fmt.Fprintf(b, "<circle cx=\"%.2f\" cy=\"%.2f\" r=\"%.2f\"/>",
			fx+step*3.5, fy+step*3.5, step*1.4)
	}
	b.WriteString("</g>")
}

// ascii — только печатные ASCII для PDF (base-14 шрифты).
func ascii(s string) string {
	var b strings.Builder
	for _, r := range s {
		if r >= 32 && r < 127 {
			b.WriteRune(r)
		} else {
			b.WriteRune('?')
		}
	}
	return b.String()
}

func svgEsc(s string) string {
	s = strings.ReplaceAll(s, "&", "&amp;")
	s = strings.ReplaceAll(s, "<", "&lt;")
	s = strings.ReplaceAll(s, ">", "&gt;")
	return s
}

// ─────────────────────────────────────────────────────────────────────────────
// PDF (вектор, base-14 шрифты, ASCII-текст)

// PDFSheet добавляет лист в документ pdfWriter.
func PDFSheet(p *pdfWriter, labels []Label, sheetIdx int) {
	p.AddPage(func(c *content) {
		issTo := issuedTo(labels)
		sheetTitle := fmt.Sprintf("GeoCoin Parts - %s - sheet %d", ascii(labels[0].BatchName), sheetIdx)
		if issTo != "" {
			sheetTitle += " - " + ascii(issTo)
		}
		c.Font("F1", 7).SetGray(0.5).Text(6, A4H-6, sheetTitle).SetGray(0)
		for i, l := range labels {
			x, y := gridPosPDF(i)
			drawLabelPDF(c, l, x, y)
		}
	})
}

// drawLabelPDF — мм-арифметика БЕЗ mm() в офсетах: Text/Rect сами конвертируют
// мм→pt; офсет в мм. Двойное преобразование (top-mm(6)) раньше растягивало
// содержимое в 2.83 раза — причина «кривых» листов.
func drawLabelPDF(c *content, l Label, x, y float64) {
	// координаты PDF — снизу вверх; y здесь "верх этикетки" в мм от низа листа
	top := y
	c.Rect(x, top-LabelH, LabelW, LabelH, false) // рамка

	title := "GeoCoin Parts - original part"
	if l.Item != "" {
		title = "GeoCoin Parts - " + ascii(l.Item)
	}
	c.Font("F2", 9.6).Text(x+3, top-6, title)
	c.Font("F1", 7.4).Text(x+3, top-10.5, "Scan the outer QR to verify before installation")
	c.Font("F3", 7.4).Text(x+3, top-14.5, "unit "+l.Serial+"...")
	c.Font("F3", 6.2).SetGray(0.4).Text(x+3, top-18, "batch "+ascii(l.BatchName)).SetGray(0)

	// открытый QR (мм-координаты)
	outerData := l.PublicURL
	if outerData == "" {
		outerData = l.UnitID
	}
	drawQRPDF(c, outerData, x+3, top-20.5-28, 28)
	drawQRFramePDF(c, x+3, top-20.5-28, 28, 1.4, 0.35)
	c.Font("F1", 6.5).Text(x+3, top-52.5, "PUBLIC - verify")

	// скретч-зона
	sx, sw, sh := x+36, LabelW-36-3, 32.0
	c.DashedRect(sx, top-20.5-sh, sw, sh)
	c.Font("F2", 6.8).Text(sx+2, top-25.5, "INSTALL CODE - under scratch")
	scratchData := l.RedeemURL
	if scratchData == "" {
		scratchData = strings.ReplaceAll(l.ClaimCode, "-", "")
	}
	drawQRPDF(c, scratchData, sx+2, top-27-15.5, 15.5)
	drawQRFramePDF(c, sx+2, top-27-15.5, 15.5, 1.2, 0.35)
	c.Font("F3", 7.1).Text(sx+2, top-47, l.ClaimCode)
	c.Font("F1", 5.4).SetGray(0.4).Text(sx+2, top-50.2, "or type the code, groups of 6, no 0/O/1/I/l").SetGray(0)

	c.Font("F3", 5.7).SetGray(0.4).Text(x+3, top-2.2, "geo:claim?u="+l.UnitID[:24]).SetGray(0)
}

// drawQRFramePDF — тонкая золотая рамка-тихая зона вокруг QR (как в SVG: #d6a84f).
func drawQRFramePDF(c *content, px, py, size, pad, w float64) {
	c.SetRGB(0.839, 0.659, 0.310)
	c.Rect(px-pad, py-pad, size+2*pad, size+2*pad, false)
	c.Rect(px-pad+w, py-pad+w, size+2*pad-2*w, size+2*pad-2*w, false)
	c.SetGray(0)
}

// drawQRPDF рисует QR в мм-координатах: (px,py) — нижний левый угол, size в мм.
// Стиль: круглые модули-точки, глазки-искатели квадратами (надёжное распознавание).
func drawQRPDF(c *content, data string, px, py, size float64) {
	qr, err := encodeQR(data)
	if err != nil {
		return
	}
	bd := qr.Bounds()
	n := bd.Dx()
	step := size / float64(n)
	c.SetGray(0)
	for j := 0; j < bd.Dy(); j++ {
		for i := 0; i < bd.Dx(); i++ {
			if !qr.At(i, j) {
				continue
			}
			// глазки-искатели: три квадрата 7×7 (углы), рисуем кольцом
			if inFinder(i, j, n) {
				continue // рисуются ниже
			}
			c.Circle(px+(float64(i)+0.5)*step, py+(float64(n-1-j)+0.5)*step, step*0.46)
		}
	}
	// глазки: три искателя (лево-верх, право-верх, лево-низ);
	// правый нижний угол — НЕ искатель (там alignment), не трогаем
	for _, f := range [][2]int{{0, 0}, {n - 7, 0}, {0, n - 7}} {
		drawFinderPDF(c, px, py, f[0], f[1], n, step)
	}
}

// inFinder — принадлежит ли модуль одному из трёх искателей 7×7.
func inFinder(i, j, n int) bool {
	return (i < 7 && j < 7) || (i >= n-7 && j < 7) || (i < 7 && j >= n-7)
}

func drawFinderPDF(c *content, px, py float64, fx, fy, n int, step float64) {
	// (fx,fy) — верхний левый угол глазка в модульных координатах
	x := px + float64(fx)*step
	top := py + float64(n-fy)*step // верх глазка (мм от низа)
	c.Rect(x, top-7*step, 7*step, 7*step, true)                 // внешний квадрат
	c.SetGray(1)
	c.Rect(x+step, top-6*step, 5*step, 5*step, true)             // белое кольцо
	c.SetGray(0)
	c.Rect(x+2*step, top-5*step, 3*step, 3*step, true)           // центр
}

// encodeQR — QR level M, максимально «грубая» версия для надёжности печати.
func encodeQR(data string) (qrCode, error) {
	return encodeQRInternal(data)
}

