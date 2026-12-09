//! Settlement report generation (atomic CSV + JSON) and SQLite-indexed chronological listing.

use std::fs;
use std::path::Path;

use anyhow::Result;
use chrono::Utc;
use geocoin_parts_core::{Money, atomic_write_file, format_major_comma, sanitize_csv_cell};
use rusqlite::{Connection, params};

use super::FinanceEngine;
use crate::model::{Contract, LedgerEntry, ReportLine, ReportListItem, SettlementReport};

impl FinanceEngine {
    /// Writes CSV first (sanitized against formula injection) and JSON second, both atomically
    /// with `0o600` permissions, using `seq` in the filename so same-second payouts never collide,
    /// and indexes the report metadata in SQLite for O(1) chronological listing.
    pub(super) fn write_report(
        &self,
        c: &Contract,
        entries: &[LedgerEntry],
        kind: &str,
        ledger_root: &str,
    ) -> Result<SettlementReport> {
        let now = Utc::now();
        let seq = entries.last().map_or(0, |e| e.seq);
        let report_id = format!("{}-{kind}-seq{seq}-{}", c.id, now.format("%Y%m%d-%H%M%S"));

        let mut total = Money::ZERO;
        let mut lines = Vec::with_capacity(entries.len());
        for e in entries {
            total = total.checked_add(e.amount)?;
            lines.push(ReportLine {
                seq: e.seq,
                ts: e.ts,
                kind: e.kind.clone(),
                debit: e.debit.clone(),
                credit: e.credit.clone(),
                amount: e.amount,
                currency: e.currency.to_string(),
                r#ref: e.r#ref.clone(),
                reason: e.note.clone(),
            });
        }

        let rep = SettlementReport {
            report_id: report_id.clone(),
            generated_at: now.timestamp(),
            ts: now.timestamp(),
            contract_id: c.id.clone(),
            batch_id: c.batch_id.clone(),
            kind: kind.to_string(),
            currency: c.currency.to_string(),
            total,
            ledger_root: ledger_root.to_string(),
            lines,
        };

        // 1. CSV (UTF-8 BOM + ';' delimiter for Excel/LibreOffice, formula-injection sanitized)
        let mut csv_bytes: Vec<u8> = vec![0xEF, 0xBB, 0xBF];
        {
            let mut wtr = csv::WriterBuilder::new()
                .delimiter(b';')
                .from_writer(&mut csv_bytes);
            wtr.write_record([
                "report_id",
                &sanitize_csv_cell(&rep.report_id),
                "contract",
                &sanitize_csv_cell(&rep.contract_id),
                "kind",
                &sanitize_csv_cell(&rep.kind),
                "total_major",
                &format_major_comma(rep.total),
                "currency",
                &sanitize_csv_cell(&rep.currency),
            ])?;
            wtr.write_record([
                "report_id",
                "seq",
                "ts_utc",
                "kind",
                "debit",
                "credit",
                "amount_major",
                "currency",
                "ref",
                "reason",
            ])?;
            for l in &rep.lines {
                let ts_str = chrono::DateTime::from_timestamp(l.ts, 0)
                    .map(|dt| dt.format("%Y-%m-%dT%H:%M:%SZ").to_string())
                    .unwrap_or_default();
                wtr.write_record([
                    sanitize_csv_cell(&rep.report_id),
                    l.seq.to_string(),
                    ts_str,
                    sanitize_csv_cell(&l.kind),
                    sanitize_csv_cell(&l.debit),
                    sanitize_csv_cell(&l.credit),
                    format_major_comma(l.amount),
                    sanitize_csv_cell(&l.currency),
                    sanitize_csv_cell(&l.r#ref),
                    sanitize_csv_cell(&l.reason),
                ])?;
            }
            wtr.flush()?;
        }
        atomic_write_file(
            &self.reports_dir.join(format!("{report_id}.csv")),
            &csv_bytes,
            0o600,
        )?;

        // 2. JSON (written AFTER CSV so reports_list never advertises missing CSV)
        let mut json_bytes = serde_json::to_vec_pretty(&rep)?;
        json_bytes.push(b'\n');
        atomic_write_file(
            &self.reports_dir.join(format!("{report_id}.json")),
            &json_bytes,
            0o600,
        )?;

        // 3. Index metadata in SQLite so polling `/api/finance/state` stays O(1) without disk reads.
        if let Ok(conn) = self.lock_conn() {
            if let Err(e) = index_report_row(&conn, &rep, &report_id, seq) {
                tracing::warn!("failed to index settlement report {report_id} in SQLite: {e}");
            }
        }

        Ok(rep)
    }

    /// Returns generated settlement reports sorted chronologically (`generated_at DESC, seq DESC`).
    pub fn reports_list(&self) -> Vec<ReportListItem> {
        let Ok(conn) = self.lock_conn() else {
            return Vec::new();
        };
        list_reports_tx(&conn)
    }
}

pub(super) fn list_reports_tx(conn: &Connection) -> Vec<ReportListItem> {
    let Ok(mut stmt) = conn.prepare(
        "SELECT report_id, contract_id, kind, total_minor, currency, stem
         FROM reports
         ORDER BY generated_at DESC, seq DESC, report_id DESC",
    ) else {
        return Vec::new();
    };
    let Ok(rows) = stmt.query_map([], |r| {
        let report_id: String = r.get(0)?;
        let contract: String = r.get(1)?;
        let kind: String = r.get(2)?;
        let total_minor: i64 = r.get(3)?;
        let currency: String = r.get(4)?;
        let stem: String = r.get(5)?;
        let total = Money(total_minor);
        Ok(ReportListItem {
            report_id,
            contract,
            kind,
            total,
            total_major: format_major_comma(total),
            currency,
            json: format!("/reports/{stem}.json"),
            csv: format!("/reports/{stem}.csv"),
        })
    }) else {
        return Vec::new();
    };
    let mut out = Vec::new();
    for r in rows.flatten() {
        out.push(r);
    }
    out
}

fn index_report_row(
    conn: &Connection,
    rep: &SettlementReport,
    stem: &str,
    seq: i64,
) -> rusqlite::Result<()> {
    conn.execute(
        "INSERT OR REPLACE INTO reports
         (report_id, contract_id, kind, total_minor, currency, seq, generated_at, stem)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)",
        params![
            &rep.report_id,
            &rep.contract_id,
            &rep.kind,
            rep.total.minor(),
            &rep.currency,
            seq,
            rep.generated_at,
            stem,
        ],
    )?;
    Ok(())
}

/// One-time startup backfill: indexes any pre-existing report JSON files on disk into SQLite.
pub(super) fn backfill_reports_index(conn: &Connection, reports_dir: &Path) {
    let Ok(entries) = fs::read_dir(reports_dir) else {
        return;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        let Some(name) = path.file_name().and_then(|s| s.to_str()) else {
            continue;
        };
        let Ok(meta) = fs::symlink_metadata(&path) else {
            continue;
        };
        if !name.ends_with(".json") || !meta.file_type().is_file() {
            continue;
        }
        let Ok(raw) = fs::read(&path) else { continue };
        let Ok(rep) = serde_json::from_slice::<SettlementReport>(&raw) else {
            continue;
        };
        let stem = name.trim_end_matches(".json");
        let seq = rep.lines.last().map_or(0, |l| l.seq);
        let _ = index_report_row(conn, &rep, stem, seq);
    }
}
