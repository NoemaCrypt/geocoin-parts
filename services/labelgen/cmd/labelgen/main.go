// labelgen — тиражный профиль печати этикеток GeoCoin Parts.
//
// Использование:
//
//	go run ./cmd/labelgen -batch ../../provisioning-out/batch-0001 \
//	  -out ../../provisioning-out/labels-batch-0001 [-limit 24]
//
// Вход: batch.json + secrets.tsv из provisioning (сырые коды читаются только
// здесь, каталог вывода в .gitignore). Выход: labels.svg, labels.pdf
// (листы A4, сетка 2×5 этикеток 90×54 мм) и print-manifest.csv
// (лист/позиция ↔ unit ↔ код — для контроля тиража, уничтожить после печати).
package main

import (
	"encoding/csv"
	"encoding/json"
	"flag"
	"fmt"
	"log"
	"os"
	"path/filepath"
	"strings"

	"geocoin.parts/labelgen/internal/sheet"
)

func main() {
	batchDir := flag.String("batch", "provisioning-out/batch", "каталог батча (batch.json + secrets.tsv)")
	outDir := flag.String("out", "provisioning-out/labels", "каталог вывода")
	limit := flag.Int("limit", 0, "ограничить число этикеток (0 = весь батч)")
	urlTmpl := flag.String("public-url", "https://check.geocoin.network/u/{unit}", "шаблон URL для внешнего QR; {unit} = unit_id")
	brandName := flag.String("brand", "", "бренд этикетки: geocoin (по умолчанию) | cantabria")
	flag.Parse()

	brand, err := sheet.BrandByName(*brandName)
	if err != nil {
		log.Fatal(err)
	}

	raw, err := os.ReadFile(filepath.Join(*batchDir, "batch.json"))
	if err != nil {
		log.Fatal(err)
	}
	var meta struct {
		Units            int    `json:"units"`
		Label            string `json:"label"`
		BatchRoot        string `json:"batch_root"`
		Item             string `json:"item"`
		IssueAddress     string `json:"issue_address"`
		RecipientName    string `json:"recipient_name"`
		RecipientAddress string `json:"recipient_address"`
	}
	if err := json.Unmarshal(raw, &meta); err != nil {
		log.Fatal(err)
	}

	f, err := os.Open(filepath.Join(*batchDir, "secrets.tsv"))
	if err != nil {
		log.Fatal(err)
	}
	defer f.Close()

	// redeemURLBase — база публичного URL: urlTmpl без хвоста "/u/{unit}".
	// https://host/u/{unit} -> https://host
	redeemURLBase := func(tmpl string) string {
		if i := strings.Index(tmpl, "/u/{unit}"); i >= 0 {
			return tmpl[:i]
		}
		return strings.TrimSuffix(tmpl, "/")
	}

	var labels []sheet.Label
	cr := csv.NewReader(f)
	cr.Comma = '\t'
	cr.FieldsPerRecord = -1
	for {
		rec, err := cr.Read()
		if err != nil {
			break
		}
		if len(rec) < 2 || len(rec[0]) < 16 {
			continue
		}
		if *limit > 0 && len(labels) >= *limit {
			break
		}
		labels = append(labels, sheet.Label{
			UnitID:           rec[0],
			ClaimCode:        rec[1],
			BatchName:        meta.Label,
			Serial:           rec[0][:16],
			PublicURL:        strings.ReplaceAll(*urlTmpl, "{unit}", rec[0]),
			// scratch-QR -> глубокая ссылка активации: база urlTmpl (без /u/{unit}) + /r/{code}
			RedeemURL:        redeemURLBase(*urlTmpl) + "/r/" + strings.ReplaceAll(rec[1], "-", ""),
			Item:             meta.Item,
			IssueAddress:     meta.IssueAddress,
			RecipientName:    meta.RecipientName,
			RecipientAddress: meta.RecipientAddress,
		})
	}

	if len(labels) == 0 {
		log.Fatal("нет этикеток для печати")
	}

	if err := os.MkdirAll(*outDir, 0o700); err != nil {
		log.Fatal(err)
	}

	perSheet := sheet.Cols * sheet.Rows
	totalSheets := sheet.SheetsCount(len(labels))

	// SVG: один файл со всеми листами (страницы — <g transform>)
	var svg strings.Builder
	svg.WriteString("<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n")
	svg.WriteString("<html><head><meta charset=\"utf-8\"><title>GeoCoin Parts labels</title><style>body{background:#666;margin:0}.sheet{background:#fff;margin:8px auto;display:block;box-shadow:0 2px 8px rgba(0,0,0,.5)}</style></head><body>\n")
	for s := 0; s < totalSheets; s++ {
		start := s * perSheet
		end := start + perSheet
		if end > len(labels) {
			end = len(labels)
		}
		inner := sheet.SVGSheet(labels[start:end], s+1, brand)
		// вырезаем внутренности svg-элемента
		inner = strings.TrimSuffix(strings.TrimPrefix(inner, "<svg xmlns=\"http://www.w3.org/2000/svg\""), "</svg>")
		_ = inner
	}
	svg.WriteString("</body></html>")

	// проще: отдельные svg-файлы на лист + один html-просмотрщик
	accent := fmt.Sprintf("#%02x%02x%02x", int(brand.RGB[0]*255+.5), int(brand.RGB[1]*255+.5), int(brand.RGB[2]*255+.5))
	html := "<html><head><meta charset=\"utf-8\"><title>" + brand.Name + " — print preview</title>" +
		"<style>body{background:#080b10;margin:0;font-family:sans-serif}" +
		"header{padding:18px 28px 14px;border-bottom:1px solid " + accent + "}" +
		"header h1{color:#ffffff;font-size:18px;margin:0;letter-spacing:2px}" +
		"header p{color:#b8c0cc;font-size:12px;margin:5px 0 0}" +
		".sheet{background:#fff;margin:16px auto;width:210mm;display:block;box-shadow:0 0 0 1px " + accent + ",0 2px 14px rgba(0,0,0,.65)}" +
		"h2{color:" + accent + ";font-size:13px;margin:18px 0 4px 28px;letter-spacing:1px;text-transform:uppercase}</style></head><body>" +
		fmt.Sprintf("<header><h1>%s · PRINT PREVIEW</h1><p>%d · %d A4</p></header>\n", brand.Name, len(labels), totalSheets)
	for s := 0; s < totalSheets; s++ {
		start := s * perSheet
		end := start + perSheet
		if end > len(labels) {
			end = len(labels)
		}
		svgData := sheet.SVGSheet(labels[start:end], s+1, brand)
		name := fmt.Sprintf("sheet-%02d.svg", s+1)
		if err := os.WriteFile(filepath.Join(*outDir, name), []byte(svgData), 0o600); err != nil {
			log.Fatal(err)
		}
		html += fmt.Sprintf("<h2>Sheet %d / %d</h2><img class=\"sheet\" src=\"%s\">\n", s+1, totalSheets, name)
	}
	html += "</body></html>"
	if err := os.WriteFile(filepath.Join(*outDir, "preview.html"), []byte(html), 0o600); err != nil {
		log.Fatal(err)
	}

	// PDF
	pdf := sheet.NewPDF()
	for s := 0; s < totalSheets; s++ {
		start := s * perSheet
		end := start + perSheet
		if end > len(labels) {
			end = len(labels)
		}
		sheet.PDFSheet(pdf, labels[start:end], s+1, brand)
	}
	if err := os.WriteFile(filepath.Join(*outDir, "labels.pdf"), pdf.Build(), 0o600); err != nil {
		log.Fatal(err)
	}

	// print-manifest: сверка тиража (содержит коды — в .gitignore, уничтожить после печати)
	mf, err := os.Create(filepath.Join(*outDir, "print-manifest.csv"))
	if err != nil {
		log.Fatal(err)
	}
	mw := csv.NewWriter(mf)
	_ = mw.Write([]string{"sheet", "pos", "unit_id_hex", "claim_code", "batch_root", "item", "issued_at", "recipient"})
	for s := 0; s < totalSheets; s++ {
		for k := 0; k < perSheet; k++ {
			idx := s*perSheet + k
			if idx >= len(labels) {
				break
			}
			_ = mw.Write([]string{fmt.Sprint(s + 1), fmt.Sprint(k + 1), labels[idx].UnitID, labels[idx].ClaimCode, meta.BatchRoot,
				meta.Item, meta.IssueAddress, strings.TrimSpace(meta.RecipientName + ", " + meta.RecipientAddress)})
		}
	}
	mw.Flush()
	_ = mf.Close()
	_ = os.Chmod(filepath.Join(*outDir, "print-manifest.csv"), 0o600)

	fmt.Printf("этикетки: %d шт → %d листов A4 (%d×%d, %g×%g мм)\n  %s/labels.pdf\n  %s/preview.html\n  %s/print-manifest.csv (уничтожить после печати)\n",
		len(labels), totalSheets, sheet.Cols, sheet.Rows, sheet.LabelW, sheet.LabelH, *outDir, *outDir, *outDir)
}
