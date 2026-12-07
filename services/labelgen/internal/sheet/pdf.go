package sheet

import (
	"bytes"
	"compress/zlib"
	"fmt"
	"math"
	"strings"
)

// pdfWriter — минимальный генератор векторного PDF (A4, base-14 шрифты).
// Достаточно для этикеток: страницы с content-потоками (rects/text), без
// растровых изображений и внешних шрифтов.
type pdfWriter struct {
	pages [][]byte
}

func NewPDF() *pdfWriter { return &pdfWriter{} }

func (p *pdfWriter) AddPage(f func(*content)) {
	c := &content{}
	f(c)
	p.pages = append(p.pages, c.buf.Bytes())
}

// Build собирает PDF и возвращает его байты.
func (p *pdfWriter) Build() []byte {
	var out bytes.Buffer
	write := func(s string) { out.WriteString(s) }

	write("%PDF-1.4\n%\xE2\xE3\xCF\xD3\n")

	// 1: Catalog, 2: Pages, 3..: Page/Contents pairs, затем шрифты
	nPages := len(p.pages)
	catalogObj := 1
	pagesObj := 2
	fontF1 := 3
	fontF2 := 4
	fontF3 := 5
	firstPageObj := 6
	const objsPerPage = 2

	offsets := map[int]int{}

	flushObj := func(num int, body string) {
		offsets[num] = out.Len()
		write(fmt.Sprintf("%d 0 obj\n%s\nendobj\n", num, body))
	}

	flushObj(catalogObj, fmt.Sprintf("<< /Type /Catalog /Pages %d 0 R >>", pagesObj))

	kids := make([]string, nPages)
	for i := range kids {
		kids[i] = fmt.Sprintf("%d 0 R", firstPageObj+i*objsPerPage)
	}
	flushObj(pagesObj, fmt.Sprintf("<< /Type /Pages /Kids [%s] /Count %d >>",
		strings.Join(kids, " "), nPages))

	flushObj(fontF1, "<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica /Encoding /WinAnsiEncoding >>")
	flushObj(fontF2, "<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica-Bold /Encoding /WinAnsiEncoding >>")
	flushObj(fontF3, "<< /Type /Font /Subtype /Type1 /BaseFont /Courier /Encoding /WinAnsiEncoding >>")

	w, h := mm(A4W), mm(A4H)
	for i, stream := range p.pages {
		pageObj := firstPageObj + i*objsPerPage
		contObj := pageObj + 1
		flushObj(pageObj, fmt.Sprintf(
			"<< /Type /Page /Parent %d 0 R /MediaBox [0 0 %.2f %.2f] /Resources << /Font << /F1 %d 0 R /F2 %d 0 R /F3 %d 0 R >> >> /Contents %d 0 R >>",
			pagesObj, w, h, fontF1, fontF2, fontF3, contObj))
		// content: Flate
		var z bytes.Buffer
		zw := zlib.NewWriter(&z)
		_, _ = zw.Write(stream)
		_ = zw.Close()
		offsets[contObj] = out.Len()
		fmt.Fprintf(&out, "%d 0 obj\n<< /Length %d /Filter /FlateDecode >>\nstream\n", contObj, z.Len())
		out.Write(z.Bytes())
		write("\nendstream\nendobj\n")
	}

	total := firstPageObj + nPages*objsPerPage
	xref := out.Len()
	fmt.Fprintf(&out, "xref\n0 %d\n", total)
	write("0000000000 65535 f \n")
	for i := 1; i < total; i++ {
		fmt.Fprintf(&out, "%010d 00000 n \n", offsets[i])
	}
	fmt.Fprintf(&out, "trailer\n<< /Size %d /Root %d 0 R >>\nstartxref\n%d\n%%%%EOF\n", total, catalogObj, xref)
	return out.Bytes()
}

// content — построение страницы: текст (ASCII) и прямоугольники.
type content struct {
	buf              bytes.Buffer
	font             string
	size             float64
	gray             float64
	r, g, b          float64 // RGB-режим (fill+stroke), используется вместе с rgb=true
	rgb              bool
	dash             string
	curFont          string
	curSize          float64
	curGray          float64
	hasGray          bool
	curR, curG, curB float64
	curRGB           bool
	hasColor         bool
}

// ensureColor — оператор цвета обязателен: без "g/G"/"rg/RG" PDF рисует всё
// чёрным (раньше «белые» квадраты глазков QR рисовались чёрным — QR не читался).
func (c *content) ensureColor() {
	if c.rgb {
		if !c.hasColor || !c.curRGB || c.curR != c.r || c.curG != c.g || c.curB != c.b {
			fmt.Fprintf(&c.buf, "%.3f %.3f %.3f rg %.3f %.3f %.3f RG\n", c.r, c.g, c.b, c.r, c.g, c.b)
			c.curR, c.curG, c.curB, c.curRGB, c.hasColor = c.r, c.g, c.b, true, true
		}
		return
	}
	if !c.hasColor || c.curRGB || c.curGray != c.gray {
		fmt.Fprintf(&c.buf, "%.3f g %.3f G\n", c.gray, c.gray)
		c.curGray, c.curRGB, c.hasColor = c.gray, false, true
	}
}

func (c *content) Font(name string, size float64) *content {
	c.font, c.size = name, size
	return c
}

func (c *content) SetGray(v float64) *content {
	c.gray, c.rgb = v, false
	return c
}

// SetRGB — цвет fill и stroke в RGB (0..1); операторы rg/RG.
func (c *content) SetRGB(r, g, b float64) *content {
	c.r, c.g, c.b, c.rgb = r, g, b, true
	return c
}

// Text — текст в абсолютной позиции; (x,y) — мм от левого НИЖНЕГО угла
// (базовая линия). Каждая строка — самостоятельный текстовый объект
// BT … ET с Td: позиция не зависит от предыдущих вызовов и не «плывёт»
// в разных просмотрщиках PDF (раньше Td/Tj шли вне BT/ET — невалидный
// поток, из-за которого строки в Okular/Evince съезжали и наезжали).
func (c *content) Text(xmm, ymm float64, s string) *content {
	escaped := strings.ReplaceAll(winAnsi(s), "\\", "\\\\")
	escaped = strings.ReplaceAll(escaped, "(", "\\(")
	escaped = strings.ReplaceAll(escaped, ")", "\\)")
	fmt.Fprintf(&c.buf, "BT /%s %.2f Tf %.3f %.3f Td (%s) Tj ET\n",
		c.font, c.size, mm(xmm), mm(ymm), escaped)
	return c
}

// TextFit — то же, но размер шрифта уменьшается, пока строка не впишется
// в maxMM. Нужен для кодов и подписей: у Helvetica/Courier ширина зависит
// от символов, и «на глаз» такие строки вылезают за рамку этикетки.
func (c *content) TextFit(xmm, ymm float64, s string, maxMM float64) *content {
	size := c.size
	if w := textWidthMM(c.font, s, size); w > maxMM {
		c.size = size * maxMM / w
	}
	c.Text(xmm, ymm, s)
	c.size = size
	return c
}

// textWidthMM — ширина строки в мм (Helvetica/Courier, оценка по средней
// ширине глифа; для Courier ширина точная — моноширинный).
func textWidthMM(font, s string, pt float64) float64 {
	factor := 0.56 // Helvetica
	switch font {
	case "F2":
		factor = 0.60 // Helvetica-Bold
	case "F3":
		factor = 0.60 // Courier
	}
	return float64(len([]rune(s))) * pt * factor * 25.4 / 72
}

// winAnsi перекодирует UTF-8 в однобайтовую WinAnsi (Latin-1): шрифты PDF
// объявлены с /Encoding /WinAnsiEncoding, поэтому «á, ó, ñ» печатаются как надо.
func winAnsi(s string) string {
	var b strings.Builder
	for _, r := range s {
		if r < 0x80 {
			b.WriteByte(byte(r))
			continue
		}
		if r <= 0xFF {
			b.WriteByte(byte(r))
			continue
		}
		if r == 0x2014 { // —
			b.WriteByte(0x97)
			continue
		}
		if r == 0x2013 { // –
			b.WriteByte(0x96)
			continue
		}
		if r == 0x00B7 { // ·
			b.WriteByte(0xB7)
			continue
		}
		if r == 0x2022 { // •
			b.WriteByte(0x95)
			continue
		}
		b.WriteByte('?')
	}
	return b.String()
}

// Rect — прямоугольник (мм от нижнего угла); fill=true — залить чёрным.
func (c *content) Rect(xmm, ymm, wmm, hmm float64, fill bool) *content {
	c.ensureColor()
	if fill {
		fmt.Fprintf(&c.buf, "%.3f %.3f %.3f %.3f re f\n", mm(xmm), mm(ymm), mm(wmm), mm(hmm))
	} else {
		fmt.Fprintf(&c.buf, "%.3f %.3f %.3f %.3f re S\n", mm(xmm), mm(ymm), mm(wmm), mm(hmm))
	}
	return c
}

// DashedRect — пунктирная рамка (скретч-зона).
func (c *content) DashedRect(xmm, ymm, wmm, hmm float64) *content {
	c.ensureColor()
	fmt.Fprintf(&c.buf, "[2 1.4] 0 d\n%.3f %.3f %.3f %.3f re S\n[] 0 d\n", mm(xmm), mm(ymm), mm(wmm), mm(hmm))
	return c
}

// StrokeWidth — толщина линии (мм).
func (c *content) StrokeWidth(wmm float64) *content {
	c.ensureColor()
	fmt.Fprintf(&c.buf, "%.3f w\n", mm(wmm))
	return c
}

// Arc — дуга окружности (мм; углы в градусах, по часовой стрелке от 3 часов),
// обводится текущей толщиной линии. Нужна для эмблемы.
func (c *content) Arc(cxmm, cymm, rmm, a0deg, a1deg float64) *content {
	c.ensureColor()
	cx, cy, r := mm(cxmm), mm(cymm), mm(rmm)
	rad := func(a float64) float64 { return a * 3.14159265358979 / 180 }
	pt := func(a float64) (float64, float64) {
		return cx + r*math.Cos(rad(a)), cy + r*math.Sin(rad(a))
	}
	segs := int(math.Ceil(math.Abs(a1deg-a0deg) / 90))
	if segs < 1 {
		segs = 1
	}
	step := (a1deg - a0deg) / float64(segs)
	x0, y0 := pt(a0deg)
	fmt.Fprintf(&c.buf, "%.3f %.3f m\n", x0, y0)
	for i := 0; i < segs; i++ {
		as, ae := a0deg+step*float64(i), a0deg+step*float64(i+1)
		k := 4.0 / 3.0 * math.Tan(rad((ae-as)/4))
		x1, y1 := pt(as)
		x2, y2 := pt(ae)
		c1x := x1 - k*r*math.Sin(rad(as))
		c1y := y1 + k*r*math.Cos(rad(as))
		c2x := x2 + k*r*math.Sin(rad(ae))
		c2y := y2 - k*r*math.Cos(rad(ae))
		fmt.Fprintf(&c.buf, "%.3f %.3f %.3f %.3f %.3f %.3f c\n", c1x, c1y, c2x, c2y, x2, y2)
	}
	c.buf.WriteString("S\n")
	return c
}

// Circle — заполненный круг (мм, центр + радиус) через 4 кривые Безье.
func (c *content) Circle(xmm, ymm, rmm float64) *content {
	c.ensureColor()
	x, y, r := mm(xmm), mm(ymm), mm(rmm)
	k := 0.5522847498 * r
	fmt.Fprintf(&c.buf, "%.3f %.3f m "+
		"%.3f %.3f %.3f %.3f %.3f %.3f c "+
		"%.3f %.3f %.3f %.3f %.3f %.3f c "+
		"%.3f %.3f %.3f %.3f %.3f %.3f c "+
		"%.3f %.3f %.3f %.3f %.3f %.3f c f\n",
		x-r, y,
		x-r, y+k, x-k, y+r, x, y+r,
		x+k, y+r, x+r, y+k, x+r, y,
		x+r, y-k, x+k, y-r, x, y-r,
		x-k, y-r, x-r, y-k, x-r, y)
	return c
}

// SVGPaths — заливка векторного контура (логотипа) операторами PDF: понимает
// абсолютные M/L/H/V/C/Z из исходного SVG, точку (0,0) системы контура кладёт
// в левый верх области (xmm, topmm), ось Y переворачивает (PDF растёт вверх).
func (c *content) SVGPaths(d string, xmm, topmm, wmm, hmm, sysW, sysH float64) *content {
	c.ensureColor()
	sx, sy := wmm/sysW, hmm/sysH
	X := func(px float64) string { return fmt.Sprintf("%.3f", mm(xmm+px*sx)) }
	Y := func(py float64) string { return fmt.Sprintf("%.3f", mm(topmm-py*sy)) }

	var cmd byte
	var nums []float64

	// emit повторяет координаты текущей команды, пока их хватает: в SVG после
	// первого набора они идут подряд без буквы (M a b c d → M, затем L).
	emit := func() {
		need := map[byte]int{'M': 2, 'L': 2, 'H': 1, 'V': 1, 'C': 6}[cmd]
		for need > 0 && len(nums) >= need {
			v := nums[:need]
			nums = nums[need:]
			switch cmd {
			case 'M':
				fmt.Fprintf(&c.buf, "%s %s m\n", X(v[0]), Y(v[1]))
				cmd = 'L'
				need = 2
			case 'L':
				fmt.Fprintf(&c.buf, "%s %s l\n", X(v[0]), Y(v[1]))
			case 'H':
				fmt.Fprintf(&c.buf, "%s %s l\n", X(v[0]), Y(0))
			case 'V':
				fmt.Fprintf(&c.buf, "%s %s l\n", X(0), Y(v[0]))
			case 'C':
				fmt.Fprintf(&c.buf, "%s %s %s %s %s %s c\n",
					X(v[0]), Y(v[1]), X(v[2]), Y(v[3]), X(v[4]), Y(v[5]))
			}
		}
	}

	for i := 0; i < len(d); {
		ch := d[i]
		switch {
		case ch == ' ' || ch == ',' || ch == '\n' || ch == '\t' || ch == '\r':
			i++
		case ch >= 'A' && ch <= 'Z':
			if cmd == 'Z' {
				fmt.Fprintf(&c.buf, "h f\n")
			}
			cmd = ch
			nums = nums[:0]
			if ch == 'Z' {
				nums = nil
			}
			i++
			emit()
		case ch == '-' || ch == '+' || ch == '.' || (ch >= '0' && ch <= '9'):
			j := i + 1
			for j < len(d) && (d[j] == '.' || (d[j] >= '0' && d[j] <= '9')) {
				j++
			}
			var f float64
			if _, err := fmt.Sscanf(d[i:j], "%g", &f); err == nil {
				nums = append(nums, f)
			}
			i = j
			emit()
		default:
			i++
		}
	}
	if cmd != 0 && cmd != 'Z' {
		fmt.Fprintf(&c.buf, "h f\n")
	}
	return c
}
