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
	LabelW  = 90.0
	LabelH  = 54.0
	Cols    = 2
	Rows    = 5
	MarginX = 12.5
	MarginY = 11.5
	GapX    = 5.0
	GapY    = 2.5 // 5×54 + 4×2.5 + поля ≤ 297 — иначе нижний ряд уходит за лист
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
func SVGSheet(labels []Label, sheetIdx int, brand *Brand) string {
	br := brandOr(brand)
	var b strings.Builder
	fmt.Fprintf(&b, "<svg xmlns=\"http://www.w3.org/2000/svg\" width=\"%.1fmm\" height=\"%.1fmm\" viewBox=\"0 0 %.1f %.1f\">",
		A4W, A4H, A4W, A4H)
	fmt.Fprintf(&b, "<rect width=\"%.1f\" height=\"%.1f\" fill=\"white\"/>", A4W, A4H)
	issTo := issuedTo(labels)
	sheetTitle := br.Name + " · " + svgEsc(labels[0].BatchName) + " · sheet " + fmt.Sprint(sheetIdx)
	if issTo != "" {
		sheetTitle += " · " + svgEsc(issTo)
	}
	// сервисная строка над листом: держим в пределах страницы, иначе режется по краю
	titleSz := autoSize(sheetTitle, 3.2, A4W-12, 0.62)
	fmt.Fprintf(&b, "<text x=\"%.1f\" y=\"%.1f\" font-size=\"%.2f\" fill=\"#888\" font-family=\"monospace\">%s</text>",
		6.0, 6.5, titleSz, sheetTitle)

	for i, l := range labels {
		x, y := gridPosSVG(i)
		drawLabelSVG(&b, l, x, y, br)
	}
	b.WriteString("</svg>")
	return b.String()
}

func drawLabelSVG(b *strings.Builder, l Label, x, y float64, br *Brand) {
	c := svgColor(br.RGB)
	dark := svgColor(br.Dark)

	// рамка этикетки
	fmt.Fprintf(b, "<rect x=\"%.1f\" y=\"%.1f\" width=\"%.1f\" height=\"%.1f\" fill=\"none\" stroke=\"%s\" stroke-width=\"0.3\"/>", x, y, LabelW, LabelH, c)

	// шапка: плашка бренда + локап
	fmt.Fprintf(b, "<rect x=\"%.1f\" y=\"%.1f\" width=\"%.1f\" height=\"9\" fill=\"%s\"/>", x, y, LabelW, c)
	if br.Emblem {
		// фирменный логотип клиента: вектор, белым по плашке
		sc := 5.0 / cantabriaLogoH
		fmt.Fprintf(b, "<g transform=\"translate(%.2f %.2f) scale(%.4f)\">%s</g>",
			x+2.8, y+1.9, sc, cantabriaLogoSVG("#ffffff", "#cfe7f0", "#ffffff"))
	} else {
		nameSize := autoSize(br.Name, 3.9, LabelW*0.5, 0.62)
		fmt.Fprintf(b, "<text x=\"%.1f\" y=\"%.1f\" font-size=\"%.2f\" font-weight=\"bold\" letter-spacing=\"0.45\" font-family=\"sans-serif\" fill=\"#fff\" textLength=\"%.1f\" lengthAdjust=\"spacing\">%s</text>",
			x+11.5, y+6.0, nameSize, svgTextLen(br.Name, nameSize, LabelW*0.5), svgEsc(br.Name))
	}
	if br.Line != "" {
		lineSize := autoSize(br.Line, 2.0, LabelW*0.42, 0.55)
		fmt.Fprintf(b, "<text x=\"%.1f\" y=\"%.1f\" font-size=\"%.2f\" letter-spacing=\"0.2\" font-family=\"sans-serif\" fill=\"#e8f4f7\" text-anchor=\"end\" textLength=\"%.1f\" lengthAdjust=\"spacing\">%s</text>",
			x+LabelW-2.5, y+5.9, lineSize, svgTextLen(br.Line, lineSize, LabelW*0.42), svgEsc(br.Line))
	}

	// название продукта и подсказка
	title := l.Item
	if title == "" {
		title = l.BatchName
	}
	titleSize := autoSize(title, 3.6, LabelW-6, 0.56)
	fmt.Fprintf(b, "<text x=\"%.1f\" y=\"%.1f\" font-size=\"%.2f\" font-weight=\"bold\" font-family=\"sans-serif\" fill=\"%s\" textLength=\"%.1f\" lengthAdjust=\"spacingAndGlyphs\">%s</text>",
		x+3, y+14.6, titleSize, dark, svgTextLen(title, titleSize, LabelW-6), svgEsc(title))
	hintSize := autoSize(br.Texts.VerifyHint, 2.3, LabelW-6, 0.52)
	fmt.Fprintf(b, "<text x=\"%.1f\" y=\"%.1f\" font-size=\"%.2f\" font-family=\"sans-serif\" fill=\"#5a6f78\" textLength=\"%.1f\" lengthAdjust=\"spacingAndGlyphs\">%s</text>",
		x+3, y+18.4, hintSize, svgTextLen(br.Texts.VerifyHint, hintSize, LabelW-6), svgEsc(br.Texts.VerifyHint))
	fmt.Fprintf(b, "<text x=\"%.1f\" y=\"%.1f\" font-size=\"2.1\" font-family=\"monospace\" fill=\"#8b9ba1\" textLength=\"%.1f\" lengthAdjust=\"spacingAndGlyphs\">batch %s · unit %s…</text>",
		x+3, y+21.4, LabelW-6, svgEsc(l.BatchName), l.Serial)

	// открытый QR (unit_id), слева
	outerData := l.PublicURL
	if outerData == "" {
		outerData = l.UnitID
	}
	drawQRSVG(b, outerData, x+3, y+23.5, 26, c, true)

	// подпись под открытым QR
	capSize := autoSize(br.Texts.PublicCap, 2.15, LabelW*0.5, 0.52)
	fmt.Fprintf(b, "<text x=\"%.1f\" y=\"%.1f\" font-size=\"%.2f\" letter-spacing=\"0.15\" font-family=\"sans-serif\" fill=\"%s\" textLength=\"%.1f\" lengthAdjust=\"spacing\">%s</text>",
		x+3, y+52.4, capSize, c, LabelW*0.5, svgEsc(br.Texts.PublicCap))

	// скретч-зона (справа)
	sx, sy, sw, sh := x+34, y+23.5, LabelW-34-3, 25.0
	fmt.Fprintf(b, "<rect x=\"%.1f\" y=\"%.1f\" width=\"%.1f\" height=\"%.1f\" rx=\"1.2\" fill=\"#f5f8f9\" stroke=\"%s\" stroke-width=\"0.3\" stroke-dasharray=\"1.4 1\"/>", sx, sy, sw, sh, c)
	scratchSize := autoSize(br.Texts.Scratch, 2.05, sw-4, 0.52)
	fmt.Fprintf(b, "<text x=\"%.1f\" y=\"%.1f\" font-size=\"%.2f\" font-weight=\"bold\" font-family=\"sans-serif\" fill=\"%s\" textLength=\"%.1f\" lengthAdjust=\"spacingAndGlyphs\">%s</text>",
		sx+2, sy+3.0, scratchSize, c, svgTextLen(br.Texts.Scratch, scratchSize, sw-4), svgEsc(br.Texts.Scratch))
	scratchData := l.RedeemURL
	if scratchData == "" { // фолбэк для старых батчей без RedeemURL
		scratchData = strings.ReplaceAll(l.ClaimCode, "-", "")
	}
	drawQRSVG(b, scratchData, sx+2.2, sy+5.3, 13.6, svgColor(br.Dark), false)
	codeSize := autoSize(l.ClaimCode, 2.4, sw-20.5, 0.62)
	fmt.Fprintf(b, "<text x=\"%.1f\" y=\"%.1f\" font-size=\"%.2f\" font-family=\"monospace\" fill=\"%s\" textLength=\"%.1f\" lengthAdjust=\"spacingAndGlyphs\">%s</text>",
		sx+18.5, sy+9.2, codeSize, dark, sw-20.5, svgEsc(l.ClaimCode))
	hintSz := autoSize(br.Texts.ScratchHint, 1.75, sw-20.5, 0.5)
	noteSz := autoSize(br.Texts.ScratchNote, 1.75, sw-20.5, 0.5)
	fmt.Fprintf(b, "<text x=\"%.1f\" y=\"%.1f\" font-size=\"%.2f\" font-family=\"sans-serif\" fill=\"#5a6f78\">%s</text>", sx+18.5, sy+12.4, hintSz, svgEsc(br.Texts.ScratchHint))
	fmt.Fprintf(b, "<text x=\"%.1f\" y=\"%.1f\" font-size=\"%.2f\" font-family=\"sans-serif\" fill=\"#5a6f78\">%s</text>", sx+18.5, sy+14.9, noteSz, svgEsc(br.Texts.ScratchNote))
	fmt.Fprintf(b, "<text x=\"%.1f\" y=\"%.1f\" font-size=\"1.7\" font-family=\"sans-serif\" fill=\"#8b9ba1\">Cantabria Labs SL · celebrate life</text>", sx+18.5, sy+22.8)

	// низ: сервисная строка бренда
	if br.Texts.Footer != "" {
		fmt.Fprintf(b, "<text x=\"%.1f\" y=\"%.1f\" font-size=\"1.8\" letter-spacing=\"0.12\" font-family=\"monospace\" fill=\"#9aa8ad\" text-anchor=\"end\">%s</text>",
			x+LabelW-2.5, y+52.6, svgEsc(br.Texts.Footer))
	}
}

// emblemPDF — знак Cantabria Labs для PDF: две разорванные дуги и точка.
func emblemPDF(c *content, cx, cy, r float64) {
	c.SetRGB(0.086, 0.361, 0.490)
	c.StrokeWidth(r * 0.30)
	c.Arc(cx, cy, r*0.78, -38, 200)
	c.StrokeWidth(r * 0.26)
	c.Arc(cx, cy, r*0.36, 126, 281)
	c.Circle(cx, cy, r*0.17)
}

// autoSize — кегль, при котором строка влезает в maxMM. Браузеры игнорируют
// textLength с lengthAdjust="spacingAndGlyphs" (проверено на печатных листах:
// код активации выезжал за скретч-зону), поэтому размер подгоняем сами, а
// textLength оставляем как верхнюю границу для тех, кто его соблюдает.
// perChar — доля кегля на символ для конкретного семейства.
func autoSize(text string, base, maxMM, perChar float64) float64 {
	if text == "" || perChar <= 0 {
		return base
	}
	if fit := maxMM / (float64(len([]rune(text))) * perChar); fit < base {
		return fit
	}
	return base
}

// svgTextLen — длина textLength: только ограничивает, но не растягивает строку.
func svgTextLen(text string, size, maxMM float64) float64 {
	natural := float64(len([]rune(text))) * size * 0.58
	if natural > maxMM {
		return maxMM
	}
	return natural
}

// svgColor — RGB 0..1 → #rrggbb.
func svgColor(rgb [3]float64) string {
	return fmt.Sprintf("#%02x%02x%02x", int(rgb[0]*255+0.5), int(rgb[1]*255+0.5), int(rgb[2]*255+0.5))
}

// emblemBody — знак Cantabria Labs (40×40, без подложки) заданным цветом.
func emblemBody(color string) string {
	return "<g fill=\"none\" stroke=\"" + color + "\" stroke-width=\"2.6\" stroke-linecap=\"round\">" +
		"<circle cx=\"20\" cy=\"20\" r=\"12.5\" stroke-dasharray=\"52 27\" transform=\"rotate(-38 20 20)\"/>" +
		"<circle cx=\"20\" cy=\"20\" r=\"7.4\" stroke-dasharray=\"20 27\" transform=\"rotate(126 20 20)\"/></g>" +
		"<circle cx=\"20\" cy=\"20\" r=\"3.1\" fill=\"" + color + "\"/>"
}

// emblemSVG — фирменный знак Cantabria Labs в системе координат 40×40.
func emblemSVG() string {
	return "<rect width=\"40\" height=\"40\" rx=\"9\" fill=\"#ffffff\"/>" +
		"<g fill=\"none\" stroke=\"#165c7d\" stroke-width=\"2.6\" stroke-linecap=\"round\">" +
		"<circle cx=\"20\" cy=\"20\" r=\"12.5\" stroke-dasharray=\"52 27\" transform=\"rotate(-38 20 20)\"/>" +
		"<circle cx=\"20\" cy=\"20\" r=\"7.4\" stroke-dasharray=\"20 27\" transform=\"rotate(126 20 20)\"/></g>" +
		"<circle cx=\"20\" cy=\"20\" r=\"3.1\" fill=\"#165c7d\"/>"
}

// drawQRSVG рисует матрицу QR чёрными квадратами (мм координаты).
// drawQRSVG рисует QR в фирменном стиле: тихая зона с золотой рамкой,
// круглые модули-точки, скруглённые глазки-искатели.
func drawQRSVG(b *strings.Builder, data string, x, y, size float64, frame string, withLogo bool) {
	qr, err := encodeQR(data, withLogo)
	if err != nil {
		return
	}
	bd := qr.Bounds()
	n := bd.Dx() // квадрат
	step := size / float64(n)

	// тихая зона: тонкая рамка в цвете бренда
	pad := 1.2
	fmt.Fprintf(b, "<rect x=\"%.2f\" y=\"%.2f\" width=\"%.2f\" height=\"%.2f\" rx=\"1.2\" fill=\"none\" stroke=\"%s\" stroke-width=\"0.3\"/>",
		x-pad, y-pad, size+2*pad, size+2*pad, frame)

	k := logoModules(n, withLogo)
	kx := (n - k) / 2

	fmt.Fprintf(b, "<g fill=\"#000\">")
	for j := 0; j < bd.Dy(); j++ {
		for i := 0; i < bd.Dx(); i++ {
			if !qr.At(i, j) || inFinder(i, j, n) || inLogo(i, j, k, kx) {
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

	// эмблема в центре: белый вырез + знак
	if k > 0 {
		lx, ly, ls := x+float64(kx)*step, y+float64(kx)*step, float64(k)*step
		fmt.Fprintf(b, "<rect x=\"%.2f\" y=\"%.2f\" width=\"%.2f\" height=\"%.2f\" rx=\"%.2f\" fill=\"#fff\"/>",
			lx, ly, ls, ls, ls*0.22)
		// знак логотипа по центру кода: 28.4×21 в системе логотипа
		const iconW, iconH = 28.4, 21.0
		sc := (ls * 0.72) / iconW
		fmt.Fprintf(b, "<g transform=\"translate(%.2f %.2f) scale(%.4f)\">%s</g>",
			lx+(ls-iconW*sc)/2, ly+(ls-iconH*sc)/2, sc, cantabriaIconSVG("#165c7d"))
	}
}

// logoModules — сторона выреза в центре кода (модули); 0 — без эмблемы.
// Кратна чётности n, чтобы центр совпал с модульной сеткой.
func logoModules(n int, withLogo bool) int {
	if !withLogo {
		return 0
	}
	k := int(float64(n)*0.19 + 0.5)
	if k%2 != n%2 {
		k++
	}
	if k < 7 || n-k < 8 {
		return 0
	}
	return k
}

// inLogo — модуль попадает в вырез под эмблему.
func inLogo(i, j, k, kx int) bool {
	return k > 0 && i >= kx && i < kx+k && j >= kx && j < kx+k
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
func PDFSheet(p *pdfWriter, labels []Label, sheetIdx int, brand *Brand) {
	br := brandOr(brand)
	p.AddPage(func(c *content) {
		issTo := issuedTo(labels)
		sheetTitle := fmt.Sprintf("%s - %s - sheet %d", br.Name, labels[0].BatchName, sheetIdx)
		if issTo != "" {
			sheetTitle += " - " + ascii(issTo)
		}
		// тот же предел ширины, что и в SVG: строка не должна резаться о край листа
		titlePt := 7.0
		if w := textWidthMM("F1", sheetTitle, titlePt); w > A4W-12 {
			titlePt *= (A4W - 12) / w
		}
		c.Font("F1", titlePt).SetGray(0.5).Text(6, A4H-6, sheetTitle).SetGray(0)
		for i, l := range labels {
			x, y := gridPosPDF(i)
			drawLabelPDF(c, l, x, y, br)
		}
	})
}

// drawLabelPDF — мм-арифметика БЕЗ mm() в офсетах: Text/Rect сами конвертируют
// мм→pt; офсет в мм. Двойное преобразование (top-mm(6)) раньше растягивало
// содержимое в 2.83 раза — причина «кривых» листов.
func drawLabelPDF(c *content, l Label, x, y float64, br *Brand) {
	// координаты PDF — снизу вверх; y здесь "верх этикетки" в мм от низа листа
	top := y
	c.SetRGB(br.RGB[0], br.RGB[1], br.RGB[2])
	c.Rect(x, top-LabelH, LabelW, LabelH, false) // рамка

	// шапка-плашка с локапом
	c.Rect(x, top-9, LabelW, 9, true)
	if br.Emblem {
		// фирменный логотип клиента — вектор, белым по плашке
		const logoH = 5.0
		logoW := logoH * cantabriaLogoW / cantabriaLogoH
		c.SetRGB(1, 1, 1)
		for _, d := range cantabriaWordmark {
			c.SVGPaths(d, x+2.8, top-1.9, logoW, logoH, cantabriaLogoW, cantabriaLogoH)
		}
		c.SetRGB(0.812, 0.906, 0.941)
		for _, d := range cantabriaTagline {
			c.SVGPaths(d, x+2.8, top-1.9, logoW, logoH, cantabriaLogoW, cantabriaLogoH)
		}
		c.SetRGB(1, 1, 1)
		for _, d := range cantabriaIcon {
			c.SVGPaths(d, x+2.8, top-1.9, logoW, logoH, cantabriaLogoW, cantabriaLogoH)
		}
	} else {
		c.SetRGB(1, 1, 1).Font("F2", 10.4)
		c.TextFit(x+11.2, top-6.0, br.Name, 108-11.2)
	}
	if br.Line != "" {
		const linePt = 5.2
		w := textWidthMM("F1", br.Line, linePt)
		if max := LabelW - 2.5 - 11.2 - 42; w > max { // правая треть шапки
			w = max
		}
		c.Font("F1", linePt).TextFit(x+LabelW-2.5-w, top-5.9, br.Line, LabelW)
	}

	title := l.Item
	if title == "" {
		title = l.BatchName
	}
	c.SetRGB(br.Dark[0], br.Dark[1], br.Dark[2]).Font("F2", 10.2)
	c.TextFit(x+3, top-14.6, title, LabelW-6)
	c.SetGray(0.42).Font("F1", 6.4).TextFit(x+3, top-18.3, br.Texts.VerifyHint, LabelW-6)
	c.SetGray(0.55).Font("F3", 5.8).TextFit(x+3, top-21.2, "batch "+l.BatchName+" · unit "+l.Serial+"…", LabelW-6)

	// открытый QR (мм-координаты)
	outerData := l.PublicURL
	if outerData == "" {
		outerData = l.UnitID
	}
	drawQRPDF(c, outerData, x+3, top-49.8, 25.6, true)
	drawQRFramePDF(c, x+3, top-49.8, 25.6, 1.2, 0.3, br)
	c.SetRGB(br.RGB[0], br.RGB[1], br.RGB[2]).Font("F1", 5.8).TextFit(x+3, top-52.9, br.Texts.PublicCap, LabelW*0.52)

	// скретч-зона: 24.2..49.0 мм от верха
	sx, sw, sh := x+34.5, LabelW-34.5-3, 24.8
	c.SetRGB(br.RGB[0], br.RGB[1], br.RGB[2])
	c.DashedRect(sx, top-24.2-sh, sw, sh)
	c.Font("F2", 5.8).TextFit(sx+2, top-27.2, br.Texts.Scratch, sw-4)
	scratchData := l.RedeemURL
	if scratchData == "" {
		scratchData = strings.ReplaceAll(l.ClaimCode, "-", "")
	}
	drawQRPDF(c, scratchData, sx+2.2, top-43.5, 14.0, false)
	drawQRFramePDF(c, sx+2.2, top-43.5, 14.0, 1.1, 0.25, br)
	c.SetRGB(br.Dark[0], br.Dark[1], br.Dark[2]).Font("F3", 6.4)
	c.TextFit(sx+18.5, top-33.4, l.ClaimCode, sw-20.5)
	c.SetGray(0.42).Font("F1", 5.4)
	c.TextFit(sx+18.5, top-36.8, br.Texts.ScratchHint, sw-20.5)
	c.TextFit(sx+18.5, top-39.6, br.Texts.ScratchNote, sw-20.5)
	c.SetGray(0.55).Font("F1", 5.0)
	c.TextFit(sx+18.5, top-47.6, "Cantabria Labs SL · celebrate life", sw-20.5)
	c.SetGray(0)
}

// drawQRFramePDF — тонкая золотая рамка-тихая зона вокруг QR (как в SVG: #d6a84f).
func drawQRFramePDF(c *content, px, py, size, pad, w float64, br *Brand) {
	c.SetRGB(br.RGB[0], br.RGB[1], br.RGB[2])
	c.Rect(px-pad, py-pad, size+2*pad, size+2*pad, false)
	c.Rect(px-pad+w, py-pad+w, size+2*pad-2*w, size+2*pad-2*w, false)
	c.SetGray(0)
}

// drawQRPDF рисует QR в мм-координатах: (px,py) — нижний левый угол, size в мм.
// Стиль: круглые модули-точки, глазки-искатели квадратами (надёжное распознавание).
func drawQRPDF(c *content, data string, px, py, size float64, withLogo bool) {
	qr, err := encodeQR(data, withLogo)
	if err != nil {
		return
	}
	bd := qr.Bounds()
	n := bd.Dx()
	step := size / float64(n)
	c.SetGray(0)
	k := logoModules(n, withLogo)
	kx := (n - k) / 2
	for j := 0; j < bd.Dy(); j++ {
		for i := 0; i < bd.Dx(); i++ {
			if !qr.At(i, j) || inLogo(i, j, k, kx) {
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

	// эмблема в центре: белый вырез + знак
	if k > 0 {
		ls := float64(k) * step
		lx := px + float64(kx)*step
		ly := py + float64(n-kx-k)*step
		c.SetGray(1)
		c.Rect(lx, ly, ls, ls, true)
		cx, cy := lx+ls/2, ly+ls/2
		emblemPDF(c, cx, cy, ls*0.36)
		c.SetGray(0)
	}
}

// inFinder — принадлежит ли модуль одному из трёх искателей 7×7.
func inFinder(i, j, n int) bool {
	return (i < 7 && j < 7) || (i >= n-7 && j < 7) || (i < 7 && j >= n-7)
}

func drawFinderPDF(c *content, px, py float64, fx, fy, n int, step float64) {
	// (fx,fy) — верхний левый угол глазка в модульных координатах
	x := px + float64(fx)*step
	top := py + float64(n-fy)*step              // верх глазка (мм от низа)
	c.Rect(x, top-7*step, 7*step, 7*step, true) // внешний квадрат
	c.SetGray(1)
	c.Rect(x+step, top-6*step, 5*step, 5*step, true) // белое кольцо
	c.SetGray(0)
	c.Rect(x+2*step, top-5*step, 3*step, 3*step, true) // центр
}

// encodeQR — QR level M, максимально «грубая» версия для надёжности печати.
func encodeQR(data string, withLogo bool) (qrCode, error) {
	return encodeQRInternal(data, withLogo)
}
