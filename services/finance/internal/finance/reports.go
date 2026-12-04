// Settlement-отчёты финансового контура: JSON + CSV (разделитель «;»,
// суммы в мажорных единицах с запятой — открывается в Excel/LibreOffice
// без настроек). Отчёт — единственное основание для реального платежа
// вне контура: в демо-режиме переводы не выходят за журнал.
package finance

import (
	"encoding/csv"
	"encoding/json"
	"fmt"
	"os"
	"path/filepath"
	"sort"
	"strings"
	"time"
)

// ReportLine — строка платежа settlement-отчёта.
type ReportLine struct {
	Seq      int64  `json:"seq"`
	TS       int64  `json:"ts"`
	Debit    string `json:"debit"`
	Credit   string `json:"credit"`
	Amount   Money  `json:"amount"`
	Currency string `json:"currency"`
	Reason   string `json:"reason"`
	Ref      string `json:"ref"`
}

// Report — settlement-отчёт (документ-основание для бухгалтерии).
type Report struct {
	ReportID   string       `json:"report_id"`
	ContractID string       `json:"contract_id"`
	Kind       string       `json:"kind"` // escrow-release | tranche | bonus-payout
	TS         int64        `json:"ts"`
	Currency   string       `json:"currency"`
	Total      Money        `json:"total"`
	Lines      []ReportLine `json:"lines"`
	Note       string       `json:"note,omitempty"`
}

// writeReport формирует отчёт из проводок и пишет <id>.json + <id>.csv.
// Вызывается под мьютексом движка.
func (e *Engine) writeReport(c *Contract, entries []Entry, kind string) (string, error) {
	if len(entries) == 0 {
		return "", fmt.Errorf("отчёт: нет проводок")
	}
	sort.Slice(entries, func(i, j int) bool { return entries[i].Seq < entries[j].Seq })
	rep := Report{
		ContractID: c.ID, Kind: kind, TS: time.Now().Unix(),
		Currency: c.Currency, Lines: make([]ReportLine, 0, len(entries)),
	}
	for _, en := range entries {
		rep.Total += en.Amount
		rep.Lines = append(rep.Lines, ReportLine{
			Seq: en.Seq, TS: en.TS, Debit: en.Debit, Credit: en.Credit,
			Amount: en.Amount, Currency: en.Currency, Reason: en.Note, Ref: en.Ref,
		})
	}
	rep.ReportID = fmt.Sprintf("%s-%s-%s", c.ID, kind, time.Unix(rep.TS, 0).Format("20060102-150405"))
	jsonPath := filepath.Join(e.reportsDir, rep.ReportID+".json")
	raw, err := json.MarshalIndent(rep, "", "  ")
	if err != nil {
		return "", err
	}
	if err := os.WriteFile(jsonPath, raw, 0o644); err != nil {
		return "", err
	}
	csvPath := filepath.Join(e.reportsDir, rep.ReportID+".csv")
	if err := writeCSVReport(csvPath, &rep); err != nil {
		return "", err
	}
	return rep.ReportID, nil
}

// writeCSVReport — CSV с «;» и BOM (Excel совместимость), суммы мажорные.
func writeCSVReport(path string, rep *Report) error {
	f, err := os.Create(path)
	if err != nil {
		return err
	}
	defer f.Close()
	// UTF-8 BOM — Excel открывает кириллицу без импорта
	if _, err := f.Write([]byte{0xEF, 0xBB, 0xBF}); err != nil {
		return err
	}
	w := csv.NewWriter(f)
	w.Comma = ';'
	_ = w.Write([]string{
		"report_id", rep.ReportID,
		"contract", rep.ContractID,
		"type", rep.Kind,
		"currency", rep.Currency,
		"total_major", majorStr(rep.Total),
	})
	_ = w.Write([]string{"seq", "ts_utc", "debit", "credit", "amount_major", "currency", "reason", "ref"})
	for _, l := range rep.Lines {
		_ = w.Write([]string{
			fmt.Sprintf("%d", l.Seq),
			time.Unix(l.TS, 0).UTC().Format(time.RFC3339),
			l.Debit, l.Credit,
			majorStr(l.Amount), l.Currency,
			strings.ReplaceAll(l.Reason, ";", ","), l.Ref,
		})
	}
	w.Flush()
	return w.Error()
}

// majorStr — мажорные единицы с запятой (для CSV).
func majorStr(m Money) string {
	neg := m < 0
	if neg {
		m = -m
	}
	s := fmt.Sprintf("%d,%02d", int64(m)/100, int64(m)%100)
	if neg {
		s = "-" + s
	}
	return s
}

// ReportsList — список отчётов в каталоге (новые сверху).
func (e *Engine) ReportsList() []map[string]string {
	entries, err := os.ReadDir(e.reportsDir)
	if err != nil {
		return nil
	}
	var out []map[string]string
	for _, en := range entries {
		if en.IsDir() || !strings.HasSuffix(en.Name(), ".json") {
			continue
		}
		raw, err := os.ReadFile(filepath.Join(e.reportsDir, en.Name()))
		if err != nil {
			continue
		}
		var rep Report
		if json.Unmarshal(raw, &rep) != nil {
			continue
		}
		out = append(out, map[string]string{
			"report_id": rep.ReportID, "contract": rep.ContractID, "kind": rep.Kind,
			"total_major": majorStr(rep.Total), "currency": rep.Currency,
			"json": "/reports/" + rep.ReportID + ".json", "csv": "/reports/" + rep.ReportID + ".csv",
		})
	}
	sort.Slice(out, func(i, j int) bool { return out[i]["report_id"] > out[j]["report_id"] })
	return out
}
