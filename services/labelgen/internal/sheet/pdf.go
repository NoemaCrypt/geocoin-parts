package sheet

import (
	"bytes"
	"compress/zlib"
	"fmt"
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
	buf      bytes.Buffer
	font     string
	size     float64
	gray     float64
	r, g, b  float64 // RGB-режим (fill+stroke), используется вместе с rgb=true
	rgb      bool
	dash     string
	curFont  string
	curSize  float64
	curGray  float64
	hasGray  bool
	curR, curG, curB float64
	curRGB   bool
	hasColor bool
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

// Text — ASCII текст; (x,y) — мм от левого НИЖНЕГО угла (базовая линия).
func (c *content) Text(xmm, ymm float64, s string) *content {
	c.ensureColor()
	if c.curFont != c.font || c.curSize != c.size {
		// размер шрифта в Tf — ПУНКТЫ (не мм)
		fmt.Fprintf(&c.buf, "BT /%s %.2f Tf ET\n", c.font, c.size)
		c.curFont, c.curSize = c.font, c.size
	}
	escaped := strings.ReplaceAll(s, "\\", "\\\\")
	escaped = strings.ReplaceAll(escaped, "(", "\\(")
	escaped = strings.ReplaceAll(escaped, ")", "\\)")
	fmt.Fprintf(&c.buf, "%.3f %.3f Td (%s) Tj\n", mm(xmm), mm(ymm), escaped)
	return c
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

