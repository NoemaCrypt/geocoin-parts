//! Double-entry hash-chained ledger, O(1) materialized account balances, and
//! full startup integrity verification.

use std::collections::{BTreeMap, HashMap};

use anyhow::{Result, bail};
use chrono::Utc;
use geocoin_parts_core::{Currency, MAX_MONEY_MINOR, Money};
use rusqlite::{Connection, OptionalExtension, Transaction, TransactionBehavior, params};
use sha2::{Digest, Sha256};

use super::FinanceError;
use crate::model::{Checkpoint, LedgerEntry, Note};

/// Canonical language-independent hash link:
/// `SHA-256("geocoin:finance:ledger:v1" || prev_32B || seq_be || ts_be || lp(kind) || lp(debit) || lp(credit) || lp(currency) || lp(ref) || amount_be)`
pub(super) fn hash_entry(prev: &[u8; 32], e: &LedgerEntry) -> [u8; 32] {
    let mut h = Sha256::new();
    h.update(b"geocoin:finance:ledger:v1");
    h.update(prev);
    h.update(e.seq.to_be_bytes());
    h.update(e.ts.to_be_bytes());
    for field in [
        e.kind.as_bytes(),
        e.debit.as_bytes(),
        e.credit.as_bytes(),
        e.currency.as_str().as_bytes(),
        e.r#ref.as_bytes(),
    ] {
        h.update((field.len() as u32).to_be_bytes());
        h.update(field);
    }
    h.update(e.amount.minor().to_be_bytes());
    h.finalize().into()
}

pub(super) fn current_root_bytes_tx(conn: &Connection) -> Result<[u8; 32], FinanceError> {
    let last: Option<String> = conn
        .query_row(
            "SELECT entry_hash FROM ledger_entries ORDER BY seq DESC LIMIT 1",
            [],
            |r| r.get(0),
        )
        .optional()
        .map_err(|e| FinanceError::Internal(e.into()))?;
    match last {
        None => Ok([0u8; 32]),
        Some(h) => {
            let mut out = [0u8; 32];
            hex::decode_to_slice(&h, &mut out)
                .map_err(|e| FinanceError::Internal(anyhow::anyhow!("corrupt ledger hash: {e}")))?;
            Ok(out)
        }
    }
}

pub(super) fn current_root_tx(conn: &Connection) -> Result<String, FinanceError> {
    Ok(hex::encode(current_root_bytes_tx(conn)?))
}

/// O(1) lookup of a single account balance from the materialized `account_balances` table.
pub(super) fn balance_of_tx(
    conn: &Connection,
    account: &str,
    currency: &Currency,
) -> Result<Money, FinanceError> {
    let val: Option<i64> = conn
        .query_row(
            "SELECT balance FROM account_balances WHERE account = ?1 AND currency = ?2",
            params![account, currency.as_str()],
            |r| r.get(0),
        )
        .optional()
        .map_err(|e| FinanceError::Internal(e.into()))?;
    match val {
        Some(m) => Money::new_cumulative(m).map_err(|e| FinanceError::Internal(e.into())),
        None => Ok(Money::ZERO),
    }
}

/// O(K) snapshot of all account balances from the materialized `account_balances` table.
pub(super) fn balances_tx(conn: &Connection) -> Result<BTreeMap<String, Money>, FinanceError> {
    let mut stmt = conn
        .prepare("SELECT account, currency, balance FROM account_balances")
        .map_err(|e| FinanceError::Internal(e.into()))?;
    let rows = stmt
        .query_map([], |r| {
            Ok((
                r.get::<_, String>(0)?,
                r.get::<_, String>(1)?,
                r.get::<_, i64>(2)?,
            ))
        })
        .map_err(|e| FinanceError::Internal(e.into()))?;
    let mut bal = BTreeMap::new();
    for r in rows {
        let (acc, ccy, minor) = r.map_err(|e| FinanceError::Internal(e.into()))?;
        let m = Money::new_cumulative(minor).map_err(|e| FinanceError::Internal(e.into()))?;
        bal.insert(format!("{acc}|{ccy}"), m);
    }
    Ok(bal)
}

#[allow(clippy::too_many_arguments)]
pub(super) fn post_entry_tx(
    tx: &Transaction<'_>,
    debit: &str,
    credit: &str,
    amount: Money,
    currency: &Currency,
    kind: &str,
    r#ref: &str,
    note: Note,
) -> Result<LedgerEntry, FinanceError> {
    if Money::new_positive(amount.minor()).is_err() {
        return Err(FinanceError::Validation(
            "entry amount must be positive and within ledger bounds".into(),
        ));
    }
    if debit.is_empty() || credit.is_empty() || kind.is_empty() {
        return Err(FinanceError::Validation(
            "debit, credit, and kind must be non-empty".into(),
        ));
    }
    if debit == credit {
        return Err(FinanceError::Validation(
            "self-transfer (debit == credit) is forbidden".into(),
        ));
    }
    if debit.contains('|') || credit.contains('|') {
        return Err(FinanceError::Validation(
            "account names must not contain '|'".into(),
        ));
    }

    // O(1) cumulative balance check and update via materialized `account_balances`.
    let debit_bal = balance_of_tx(tx, debit, currency)?;
    let credit_bal = balance_of_tx(tx, credit, currency)?;
    let new_debit_bal = debit_bal.checked_add(amount).map_err(|_| {
        FinanceError::Validation("account balance would exceed ledger limit".into())
    })?;
    let new_credit_bal = credit_bal.checked_sub(amount).map_err(|_| {
        FinanceError::Validation("account balance would exceed ledger limit".into())
    })?;

    let max_seq: i64 = tx
        .query_row(
            "SELECT COALESCE(MAX(seq), 0) FROM ledger_entries",
            [],
            |r| r.get(0),
        )
        .map_err(|e| FinanceError::Internal(e.into()))?;
    let prev_hash = current_root_bytes_tx(tx)?;

    let entry = LedgerEntry {
        seq: max_seq + 1,
        ts: Utc::now().timestamp(),
        kind: kind.to_string(),
        debit: debit.to_string(),
        credit: credit.to_string(),
        amount,
        currency: currency.clone(),
        r#ref: r#ref.to_string(),
        note: note.text,
        note_key: note.key,
        note_args: note.args,
    };

    let next_hash = hash_entry(&prev_hash, &entry);
    let args_json =
        serde_json::to_string(&entry.note_args).map_err(|e| FinanceError::Internal(e.into()))?;

    tx.execute(
        "INSERT INTO ledger_entries (seq, ts, kind, debit, credit, amount, currency, ref, note, note_key, note_args_json, entry_hash)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12)",
        params![
            entry.seq,
            entry.ts,
            &entry.kind,
            &entry.debit,
            &entry.credit,
            entry.amount.minor(),
            entry.currency.as_str(),
            &entry.r#ref,
            &entry.note,
            &entry.note_key,
            args_json,
            hex::encode(next_hash),
        ],
    )
    .map_err(|e| FinanceError::Internal(e.into()))?;

    upsert_balance_tx(tx, debit, currency.as_str(), new_debit_bal)?;
    upsert_balance_tx(tx, credit, currency.as_str(), new_credit_bal)?;

    Ok(entry)
}

fn upsert_balance_tx(
    tx: &Transaction<'_>,
    account: &str,
    currency: &str,
    balance: Money,
) -> Result<(), FinanceError> {
    tx.execute(
        "INSERT INTO account_balances (account, currency, balance) VALUES (?1, ?2, ?3)
         ON CONFLICT(account, currency) DO UPDATE SET balance = excluded.balance",
        params![account, currency, balance.minor()],
    )
    .map_err(|e| FinanceError::Internal(e.into()))?;
    Ok(())
}

pub(super) fn entries_tail_tx(
    conn: &Connection,
    n: usize,
) -> Result<Vec<LedgerEntry>, FinanceError> {
    let mut stmt = conn
        .prepare(
            "SELECT seq, ts, kind, debit, credit, amount, currency, ref, note, note_key, note_args_json
             FROM ledger_entries ORDER BY seq DESC LIMIT ?1",
        )
        .map_err(|e| FinanceError::Internal(e.into()))?;
    let rows = stmt
        .query_map(params![n as i64], row_to_entry_strict)
        .map_err(|e| FinanceError::Internal(e.into()))?;
    let mut out = Vec::new();
    for r in rows {
        out.push(r.map_err(|e| FinanceError::Internal(e.into()))?);
    }
    out.reverse();
    Ok(out)
}

pub(super) fn entries_by_ref_tx(
    conn: &Connection,
    r: &str,
) -> Result<Vec<LedgerEntry>, FinanceError> {
    let escaped = r
        .replace('\\', "\\\\")
        .replace('%', "\\%")
        .replace('_', "\\_");
    let mut stmt = conn
        .prepare(
            "SELECT seq, ts, kind, debit, credit, amount, currency, ref, note, note_key, note_args_json
             FROM ledger_entries WHERE ref = ?1 OR ref LIKE ?2 ESCAPE '\\' ORDER BY seq ASC",
        )
        .map_err(|e| FinanceError::Internal(e.into()))?;
    let rows = stmt
        .query_map(params![r, format!("{escaped}/%")], row_to_entry_strict)
        .map_err(|e| FinanceError::Internal(e.into()))?;
    let mut out = Vec::new();
    for row in rows {
        out.push(row.map_err(|e| FinanceError::Internal(e.into()))?);
    }
    Ok(out)
}

pub(super) fn list_checkpoints_tx(conn: &Connection) -> Result<Vec<Checkpoint>, FinanceError> {
    let mut stmt = conn
        .prepare("SELECT height, root, ts, entries, kind FROM checkpoints ORDER BY height ASC")
        .map_err(|e| FinanceError::Internal(e.into()))?;
    let rows = stmt
        .query_map([], |r| {
            Ok(Checkpoint {
                height: r.get(0)?,
                root: r.get(1)?,
                ts: r.get(2)?,
                entries: r.get::<_, i64>(3)? as usize,
                kind: r.get(4)?,
            })
        })
        .map_err(|e| FinanceError::Internal(e.into()))?;
    let mut out = Vec::new();
    for r in rows {
        out.push(r.map_err(|e| FinanceError::Internal(e.into()))?);
    }
    Ok(out)
}

/// Strictly verifies every single ledger entry's invariants & hash link, every stored checkpoint
/// root & monotonicity, per-currency double-entry zero-sum balances, and materialized
/// `account_balances` consistency inside a single atomic snapshot transaction on startup.
pub(super) fn verify_ledger_integrity(conn: &mut Connection) -> Result<()> {
    let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
    let mut chain = [0u8; 32];
    let mut roots_by_count: HashMap<usize, String> = HashMap::new();
    roots_by_count.insert(0, hex::encode(chain));
    let mut replayed: BTreeMap<(String, String), Money> = BTreeMap::new();
    let mut total_entries: usize = 0;

    {
        let mut stmt = tx.prepare(
            "SELECT seq, ts, kind, debit, credit, amount, currency, ref, note, note_key, note_args_json, entry_hash
             FROM ledger_entries ORDER BY seq ASC",
        )?;
        let rows = stmt.query_map([], |r| {
            let raw_ccy: String = r.get(6)?;
            let entry = row_to_entry_strict(r)?;
            let stored_hash: String = r.get(11)?;
            Ok((entry, raw_ccy, stored_hash))
        })?;
        for (expected_seq, row) in (1i64..).zip(rows) {
            let (entry, raw_ccy, stored_hash) = row?;
            if entry.seq != expected_seq {
                bail!(
                    "ledger sequence gap: expected {expected_seq}, got {}",
                    entry.seq
                );
            }
            if raw_ccy != entry.currency.as_str() {
                bail!(
                    "ledger currency tamper detected at seq {}: raw={raw_ccy:?} canonical={:?}",
                    entry.seq,
                    entry.currency.as_str()
                );
            }
            if entry.amount.minor() <= 0 || entry.amount.minor() > MAX_MONEY_MINOR {
                bail!(
                    "ledger out-of-range amount {} at seq {}",
                    entry.amount.minor(),
                    entry.seq
                );
            }
            if entry.debit.is_empty()
                || entry.credit.is_empty()
                || entry.debit == entry.credit
                || entry.debit.contains('|')
                || entry.credit.contains('|')
            {
                bail!("ledger invalid accounts at seq {}", entry.seq);
            }
            chain = hash_entry(&chain, &entry);
            let computed = hex::encode(chain);
            if computed != stored_hash {
                bail!(
                    "ledger tamper detected at seq {}: stored={stored_hash} computed={computed}",
                    entry.seq
                );
            }
            let ccy = entry.currency.as_str().to_string();
            let dk = (entry.debit.clone(), ccy.clone());
            let dv = replayed
                .get(&dk)
                .copied()
                .unwrap_or(Money::ZERO)
                .checked_add(entry.amount)?;
            replayed.insert(dk, dv);

            let ck = (entry.credit.clone(), ccy);
            let cv = replayed
                .get(&ck)
                .copied()
                .unwrap_or(Money::ZERO)
                .checked_sub(entry.amount)?;
            replayed.insert(ck, cv);

            total_entries = expected_seq as usize;
            roots_by_count.insert(total_entries, computed);
        }
    }

    // Verify double-entry zero-sum invariant per currency across all replayed accounts.
    let mut sum_by_ccy: HashMap<&str, i128> = HashMap::new();
    for ((_, ccy), bal) in &replayed {
        *sum_by_ccy.entry(ccy.as_str()).or_insert(0) += i128::from(bal.minor());
    }
    for (ccy, sum) in sum_by_ccy {
        if sum != 0 {
            bail!("double-entry imbalance for currency {ccy}: net sum = {sum}");
        }
    }

    // Cross-check materialized `account_balances` table against replayed ledger.
    // If opening a pre-migration DB where `account_balances` is empty while `ledger_entries` is not,
    // backfill `account_balances` atomically inside this startup transaction.
    let stored_count: i64 =
        tx.query_row("SELECT COUNT(*) FROM account_balances", [], |r| r.get(0))?;
    if stored_count == 0 && !replayed.is_empty() {
        for ((acc, ccy), bal) in &replayed {
            upsert_balance_tx(&tx, acc, ccy, *bal)
                .map_err(|e| anyhow::anyhow!("backfill account_balances: {e}"))?;
        }
    } else {
        let mut stored_map: BTreeMap<(String, String), Money> = BTreeMap::new();
        {
            let mut bstmt =
                tx.prepare("SELECT account, currency, balance FROM account_balances")?;
            let brows = bstmt.query_map([], |r| {
                Ok((
                    r.get::<_, String>(0)?,
                    r.get::<_, String>(1)?,
                    r.get::<_, i64>(2)?,
                ))
            })?;
            for r in brows {
                let (acc, ccy, minor) = r?;
                stored_map.insert((acc, ccy), Money::new_cumulative(minor)?);
            }
        }
        if stored_map != replayed {
            bail!("materialized account_balances diverges from ledger_entries");
        }
    }

    // Verify stored checkpoints against hash-chain roots.
    {
        let mut cp_stmt =
            tx.prepare("SELECT height, root, entries FROM checkpoints ORDER BY height ASC")?;
        let cps = cp_stmt.query_map([], |r| {
            Ok((
                r.get::<_, i64>(0)?,
                r.get::<_, String>(1)?,
                r.get::<_, i64>(2)?,
            ))
        })?;
        let mut prev_entries: usize = 0;
        for (expected_h, cp) in (1i64..).zip(cps) {
            let (h, root, entries_i64) = cp?;
            if h != expected_h {
                bail!("checkpoint height gap: expected #{expected_h}, got #{h}");
            }
            let entries = usize::try_from(entries_i64)
                .map_err(|_| anyhow::anyhow!("checkpoint #{h} negative entries {entries_i64}"))?;
            if entries < prev_entries || entries > total_entries {
                bail!(
                    "checkpoint #{h} out-of-range entries {entries} (prev={prev_entries}, total={total_entries})"
                );
            }
            prev_entries = entries;
            match roots_by_count.get(&entries) {
                Some(expected_root) if expected_root == &root => {}
                _ => bail!("checkpoint #{h} root mismatch at entries={entries}"),
            }
        }
    }

    // Verify all contracts deserialize cleanly on startup (fail fast on DB corruption).
    {
        let mut cstmt = tx.prepare("SELECT id, json FROM contracts")?;
        let crows =
            cstmt.query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?)))?;
        for r in crows {
            let (cid, raw) = r?;
            let _: crate::model::Contract = serde_json::from_str(&raw)
                .map_err(|e| anyhow::anyhow!("corrupt contract JSON for {cid}: {e}"))?;
        }
    }

    tx.commit()?;
    Ok(())
}

fn row_to_entry_strict(r: &rusqlite::Row<'_>) -> rusqlite::Result<LedgerEntry> {
    let ccy_str: String = r.get(6)?;
    let currency = Currency::parse(&ccy_str).map_err(|e| {
        rusqlite::Error::FromSqlConversionFailure(
            6,
            rusqlite::types::Type::Text,
            Box::new(std::io::Error::new(
                std::io::ErrorKind::InvalidData,
                e.to_string(),
            )),
        )
    })?;
    let args_str: String = r.get(10)?;
    let note_args: Vec<String> = serde_json::from_str(&args_str).map_err(|e| {
        rusqlite::Error::FromSqlConversionFailure(10, rusqlite::types::Type::Text, Box::new(e))
    })?;
    Ok(LedgerEntry {
        seq: r.get(0)?,
        ts: r.get(1)?,
        kind: r.get(2)?,
        debit: r.get(3)?,
        credit: r.get(4)?,
        amount: Money(r.get(5)?),
        currency,
        r#ref: r.get(7)?,
        note: r.get(8)?,
        note_key: r.get(9)?,
        note_args,
    })
}
