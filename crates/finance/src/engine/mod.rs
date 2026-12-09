//! ACID SQLite WAL financial engine, double-entry hash-chained ledger, and
//! settlement report generator.

mod ledger;
mod reconcile;
mod reports;

use std::collections::{BTreeMap, HashSet};
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, MutexGuard};

use anyhow::{Context, Result};
use chrono::Utc;
use geocoin_parts_core::{
    CountryCode, Currency, Hash32, Money, share_pct, split_by_percents, validate_batch_id_param,
    validate_party_name,
};
use rusqlite::{Connection, OptionalExtension, Transaction, TransactionBehavior, params};
use thiserror::Error;

use crate::model::{
    ACC_SETTLEMENT, Checkpoint, Contract, ContractKind, ContractSnapshot, ContractStatus,
    ENTRY_BONUS_PAYOUT, ENTRY_ESCROW_CANCEL, ENTRY_ESCROW_LOCK, ENTRY_ESCROW_RELEASE,
    ENTRY_TRANCHE_PAYOUT, LedgerEntry, Note, StateSnapshot, Tranche, TrancheStatus, Zone,
};
use crate::source::BatchSource;

use ledger::{
    balance_of_tx, balances_tx, current_root_tx, entries_by_ref_tx, entries_tail_tx,
    list_checkpoints_tx, post_entry_tx, verify_ledger_integrity,
};
use reports::{backfill_reports_index, list_reports_tx};

pub const MAX_TERM_DAYS: u32 = 3_650;
pub const MAX_TRANCHES: usize = 24;

#[derive(Debug, Error)]
pub enum FinanceError {
    #[error("contract not found: {0}")]
    NotFound(String),
    #[error("action not allowed in current contract/tranche status: {0}")]
    NotPayable(String),
    #[error("validation error: {0}")]
    Validation(String),
    #[error("upstream batch source unavailable: {0}")]
    SourceUnavailable(String),
    #[error("internal error: {0}")]
    Internal(#[from] anyhow::Error),
}

pub struct CreateEscrowInput {
    pub batch_id: String,
    pub currency: Currency,
    pub sum: Money,
    pub manufacturer: String,
    pub distributor: String,
    pub zone: Zone,
    pub auto_release: bool,
}

pub struct CreateInstallmentInput {
    pub batch_id: String,
    pub currency: Currency,
    pub sum: Money,
    pub manufacturer: String,
    pub distributor: String,
    pub zone: Zone,
    pub term_days: u32,
    pub tranches: Vec<(u8, u8)>, // (redeem_pct, pay_pct)
}

pub struct CreateBonusInput {
    pub batch_id: String,
    pub currency: Currency,
    pub pool: Money,
    pub manufacturer: String,
    pub chain_id: String,
    pub chain_name: String,
    pub allowed_countries: Vec<CountryCode>,
}

pub struct FinanceEngine {
    conn: Mutex<Connection>,
    source: Arc<BatchSource>,
    reports_dir: PathBuf,
}

impl FinanceEngine {
    pub fn open(
        db_path: Option<&Path>,
        reports_dir: PathBuf,
        source: Arc<BatchSource>,
    ) -> Result<Self> {
        fs::create_dir_all(&reports_dir)
            .with_context(|| format!("mkdir {}", reports_dir.display()))?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let _ = fs::set_permissions(&reports_dir, fs::Permissions::from_mode(0o700));
        }

        let mut conn = match db_path {
            Some(p) => {
                if let Some(parent) = p.parent().filter(|d| !d.as_os_str().is_empty()) {
                    fs::create_dir_all(parent)?;
                    #[cfg(unix)]
                    {
                        use std::os::unix::fs::PermissionsExt;
                        let _ = fs::set_permissions(parent, fs::Permissions::from_mode(0o700));
                    }
                }
                #[cfg(unix)]
                {
                    use std::os::unix::fs::OpenOptionsExt;
                    if !p.exists() {
                        let _ = fs::OpenOptions::new()
                            .create_new(true)
                            .write(true)
                            .mode(0o600)
                            .open(p);
                    }
                }
                let c = Connection::open(p)
                    .with_context(|| format!("open finance sqlite {}", p.display()))?;
                #[cfg(unix)]
                {
                    use std::os::unix::fs::PermissionsExt;
                    let _ = fs::set_permissions(p, fs::Permissions::from_mode(0o600));
                }
                c
            }
            None => Connection::open_in_memory().context("open in-memory finance sqlite")?,
        };

        conn.execute_batch(
            "PRAGMA journal_mode = WAL;
             PRAGMA synchronous = FULL;
             PRAGMA foreign_keys = ON;
             PRAGMA busy_timeout = 5000;

             CREATE TABLE IF NOT EXISTS contracts (
                 id TEXT PRIMARY KEY,
                 kind TEXT NOT NULL,
                 batch_id TEXT NOT NULL,
                 json TEXT NOT NULL,
                 created_at INTEGER NOT NULL
             );

             CREATE TABLE IF NOT EXISTS processed_redemptions (
                 contract_id TEXT NOT NULL REFERENCES contracts(id),
                 unit_id TEXT NOT NULL,
                 eligible INTEGER NOT NULL DEFAULT 1,
                 PRIMARY KEY (contract_id, unit_id)
             );

             CREATE TABLE IF NOT EXISTS ledger_entries (
                 seq INTEGER PRIMARY KEY,
                 ts INTEGER NOT NULL,
                 kind TEXT NOT NULL,
                 debit TEXT NOT NULL,
                 credit TEXT NOT NULL,
                 amount INTEGER NOT NULL,
                 currency TEXT NOT NULL,
                 ref TEXT NOT NULL,
                 note TEXT NOT NULL,
                 note_key TEXT NOT NULL,
                 note_args_json TEXT NOT NULL,
                 entry_hash TEXT NOT NULL
             );

             CREATE TABLE IF NOT EXISTS account_balances (
                 account TEXT NOT NULL,
                 currency TEXT NOT NULL,
                 balance INTEGER NOT NULL,
                 PRIMARY KEY (account, currency)
             );

             CREATE TABLE IF NOT EXISTS checkpoints (
                 height INTEGER PRIMARY KEY,
                 root TEXT NOT NULL,
                 ts INTEGER NOT NULL,
                 entries INTEGER NOT NULL,
                 kind TEXT NOT NULL
             );

             CREATE TABLE IF NOT EXISTS reports (
                 report_id TEXT PRIMARY KEY,
                 contract_id TEXT NOT NULL,
                 kind TEXT NOT NULL,
                 total_minor INTEGER NOT NULL,
                 currency TEXT NOT NULL,
                 seq INTEGER NOT NULL,
                 generated_at INTEGER NOT NULL,
                 stem TEXT NOT NULL
             );
             CREATE INDEX IF NOT EXISTS idx_reports_chrono
                 ON reports(generated_at DESC, seq DESC, report_id DESC);

             CREATE TABLE IF NOT EXISTS meta (
                 key TEXT PRIMARY KEY,
                 value TEXT NOT NULL
             );",
        )
        .context("initialize finance sqlite schema")?;

        // Forward-compatible migration if opening a pre-existing DB without `eligible`.
        let has_eligible = {
            let mut stmt = conn.prepare("PRAGMA table_info(processed_redemptions)")?;
            let cols = stmt.query_map([], |r| r.get::<_, String>(1))?;
            let mut found = false;
            for c in cols {
                if c? == "eligible" {
                    found = true;
                    break;
                }
            }
            found
        };
        if !has_eligible {
            conn.execute(
                "ALTER TABLE processed_redemptions ADD COLUMN eligible INTEGER NOT NULL DEFAULT 1",
                [],
            )
            .context("migrate processed_redemptions.eligible")?;
        }

        verify_ledger_integrity(&mut conn)?;
        backfill_reports_index(&conn, &reports_dir);

        Ok(Self {
            conn: Mutex::new(conn),
            source,
            reports_dir,
        })
    }

    #[must_use]
    pub fn source(&self) -> &Arc<BatchSource> {
        &self.source
    }

    #[must_use]
    pub fn reports_dir(&self) -> &Path {
        &self.reports_dir
    }

    pub(super) fn lock_conn(&self) -> Result<MutexGuard<'_, Connection>, FinanceError> {
        self.conn
            .lock()
            .map_err(|_| FinanceError::Internal(anyhow::anyhow!("sqlite mutex poisoned")))
    }

    fn with_write_tx<T, F>(&self, f: F) -> Result<T, FinanceError>
    where
        F: FnOnce(&Transaction<'_>) -> Result<T, FinanceError>,
    {
        let mut conn = self.lock_conn()?;
        let tx = conn
            .transaction_with_behavior(TransactionBehavior::Immediate)
            .map_err(|e| FinanceError::Internal(e.into()))?;
        let out = f(&tx)?;
        tx.commit().map_err(|e| FinanceError::Internal(e.into()))?;
        Ok(out)
    }

    fn with_read_tx<T, F>(&self, f: F) -> Result<T, FinanceError>
    where
        F: FnOnce(&Transaction<'_>) -> Result<T, FinanceError>,
    {
        let mut conn = self.lock_conn()?;
        let tx = conn
            .transaction_with_behavior(TransactionBehavior::Deferred)
            .map_err(|e| FinanceError::Internal(e.into()))?;
        f(&tx)
    }

    pub fn create_escrow(&self, input: CreateEscrowInput) -> Result<Contract, FinanceError> {
        let batch_id = normalize_batch_id(&input.batch_id)?;
        let manufacturer = validate_party_name(&input.manufacturer, 128)
            .map_err(|e| FinanceError::Validation(format!("manufacturer: {e}")))?;
        let distributor = validate_party_name(&input.distributor, 128)
            .map_err(|e| FinanceError::Validation(format!("distributor: {e}")))?;
        let zone = validate_zone_input(&input.zone)?;
        let sum = Money::new_positive(input.sum.minor())
            .map_err(|e| FinanceError::Validation(e.to_string()))?;

        self.with_write_tx(|tx| {
            let id = next_contract_id(tx, ContractKind::Escrow)?;
            let c = Contract {
                id,
                kind: ContractKind::Escrow,
                batch_id,
                label: String::new(),
                currency: input.currency,
                sum,
                manufacturer,
                distributor,
                zone,
                auto_release: input.auto_release,
                term_days: 0,
                tranches: Vec::new(),
                chain_id: String::new(),
                allowed_countries: Vec::new(),
                pool: Money::ZERO,
                status: ContractStatus::Draft,
                created_at: Utc::now().timestamp(),
                units_total: 0,
                units_redeemed: 0,
                custody_holder: String::new(),
                custody_country: String::new(),
                custody_since: 0,
                accepted_at: 0,
                released_at: 0,
                blocked_units: 0,
                blocked_money: Money::ZERO,
                accrued_money: Money::ZERO,
                paid_money: Money::ZERO,
                due_at: 0,
            };
            insert_contract_tx(tx, &c)?;
            Ok(c)
        })
    }

    pub fn create_installment(
        &self,
        input: CreateInstallmentInput,
    ) -> Result<Contract, FinanceError> {
        let batch_id = normalize_batch_id(&input.batch_id)?;
        let manufacturer = validate_party_name(&input.manufacturer, 128)
            .map_err(|e| FinanceError::Validation(format!("manufacturer: {e}")))?;
        let distributor = validate_party_name(&input.distributor, 128)
            .map_err(|e| FinanceError::Validation(format!("distributor: {e}")))?;
        let zone = validate_zone_input(&input.zone)?;
        let sum = Money::new_positive(input.sum.minor())
            .map_err(|e| FinanceError::Validation(e.to_string()))?;

        if input.term_days > MAX_TERM_DAYS {
            return Err(FinanceError::Validation(format!(
                "term_days must be in 0..={MAX_TERM_DAYS}"
            )));
        }
        if input.tranches.is_empty() || input.tranches.len() > MAX_TRANCHES {
            return Err(FinanceError::Validation(format!(
                "tranches count must be in 1..={MAX_TRANCHES}"
            )));
        }
        let mut pay_pcts = Vec::with_capacity(input.tranches.len());
        let mut tranches = Vec::with_capacity(input.tranches.len());
        for &(redeem_pct, pay_pct) in &input.tranches {
            if redeem_pct > 100 {
                return Err(FinanceError::Validation(format!(
                    "redeem_pct must be in 0..=100, got {redeem_pct}"
                )));
            }
            if redeem_pct == 0 && input.term_days == 0 {
                return Err(FinanceError::Validation(
                    "tranche with redeem_pct=0 requires term_days > 0".into(),
                ));
            }
            pay_pcts.push(pay_pct);
            tranches.push(Tranche {
                redeem_pct,
                pay_pct,
                status: TrancheStatus::Pending,
                amount: Money::ZERO,
                paid_at: 0,
                note: String::new(),
                note_key: String::new(),
                note_args: Vec::new(),
            });
        }
        // Validates each pay_pct in 1..=100, sum == 100, and exact split without overflow.
        split_by_percents(sum, &pay_pcts).map_err(|e| FinanceError::Validation(e.to_string()))?;

        self.with_write_tx(|tx| {
            let id = next_contract_id(tx, ContractKind::Installment)?;
            let now = Utc::now().timestamp();
            let mut c = Contract {
                id,
                kind: ContractKind::Installment,
                batch_id,
                label: String::new(),
                currency: input.currency,
                sum,
                manufacturer,
                distributor,
                zone,
                auto_release: false,
                term_days: input.term_days,
                tranches,
                chain_id: String::new(),
                allowed_countries: Vec::new(),
                pool: Money::ZERO,
                status: ContractStatus::Active,
                created_at: now,
                units_total: 0,
                units_redeemed: 0,
                custody_holder: String::new(),
                custody_country: String::new(),
                custody_since: 0,
                accepted_at: 0,
                released_at: 0,
                blocked_units: 0,
                blocked_money: Money::ZERO,
                accrued_money: Money::ZERO,
                paid_money: Money::ZERO,
                due_at: 0,
            };
            c.due_at = c.due_date_ts();
            insert_contract_tx(tx, &c)?;
            Ok(c)
        })
    }

    pub fn create_bonus(&self, input: CreateBonusInput) -> Result<Contract, FinanceError> {
        let batch_id = normalize_batch_id(&input.batch_id)?;
        let manufacturer = validate_party_name(&input.manufacturer, 128)
            .map_err(|e| FinanceError::Validation(format!("manufacturer: {e}")))?;
        let chain_id = validate_party_name(&input.chain_id, 128)
            .map_err(|e| FinanceError::Validation(format!("chain_id: {e}")))?;
        let chain_name = if input.chain_name.trim().is_empty() {
            chain_id.clone()
        } else {
            validate_party_name(&input.chain_name, 128)
                .map_err(|e| FinanceError::Validation(format!("chain_name: {e}")))?
        };
        let pool = Money::new_positive(input.pool.minor())
            .map_err(|e| FinanceError::Validation(e.to_string()))?;
        let mut seen_cc = HashSet::new();
        let allowed_countries: Vec<CountryCode> = input
            .allowed_countries
            .into_iter()
            .filter(|cc| seen_cc.insert(cc.as_str().to_string()))
            .collect();
        if allowed_countries.is_empty() || allowed_countries.len() > 64 {
            return Err(FinanceError::Validation(
                "allowed_countries must contain 1..=64 ISO-3166 alpha-2 codes".into(),
            ));
        }

        self.with_write_tx(|tx| {
            let id = next_contract_id(tx, ContractKind::Bonus)?;
            let c = Contract {
                id,
                kind: ContractKind::Bonus,
                batch_id,
                label: String::new(),
                currency: input.currency,
                sum: pool,
                manufacturer,
                distributor: chain_name,
                zone: Zone::default(),
                auto_release: false,
                term_days: 0,
                tranches: Vec::new(),
                chain_id,
                allowed_countries,
                pool,
                status: ContractStatus::Active,
                created_at: Utc::now().timestamp(),
                units_total: 0,
                units_redeemed: 0,
                custody_holder: String::new(),
                custody_country: String::new(),
                custody_since: 0,
                accepted_at: 0,
                released_at: 0,
                blocked_units: 0,
                blocked_money: Money::ZERO,
                accrued_money: Money::ZERO,
                paid_money: Money::ZERO,
                due_at: 0,
            };
            insert_contract_tx(tx, &c)?;
            Ok(c)
        })
    }

    /// Locks distributor deposit for a `Draft` escrow contract atomically.
    pub fn lock_escrow(&self, id: &str) -> Result<Contract, FinanceError> {
        self.with_write_tx(|tx| {
            let mut c = load_contract_of_kind_tx(tx, id, ContractKind::Escrow)?;
            if c.status != ContractStatus::Draft {
                return Err(FinanceError::NotPayable(format!(
                    "escrow {id} status is {:?}, expected draft",
                    c.status
                )));
            }
            post_entry_tx(
                tx,
                &c.account_escrow(),
                &c.account_dist(),
                c.sum,
                &c.currency,
                ENTRY_ESCROW_LOCK,
                &c.id,
                Note {
                    text: format!(
                        "депозит эскроу заблокирован дистрибьютором {}",
                        c.distributor
                    ),
                    key: "note.escrowLock".into(),
                    args: vec![c.distributor.clone()],
                },
            )?;
            c.status = ContractStatus::Locked;
            update_contract_tx(tx, &c)?;
            Ok(c)
        })
    }

    /// Releases an `Accepted` escrow contract to the manufacturer atomically.
    pub fn release_escrow(&self, id: &str) -> Result<LedgerEntry, FinanceError> {
        let (entry, contract, root) = self.with_write_tx(|tx| {
            let mut c = load_contract_of_kind_tx(tx, id, ContractKind::Escrow)?;
            let entry = release_escrow_tx(
                tx,
                &mut c,
                Note {
                    text: "выплата по команде оператора (приёмка подтверждена)".into(),
                    key: "note.releaseManual".into(),
                    args: vec![],
                },
            )?;
            let root = current_root_tx(tx)?;
            Ok((entry, c, root))
        })?;
        if let Err(e) = self.write_report(
            &contract,
            std::slice::from_ref(&entry),
            "escrow-release",
            &root,
        ) {
            tracing::error!("escrow {} settlement report error: {e}", contract.id);
        }
        Ok(entry)
    }

    /// Cancels a `Draft`, `Locked`, or `Accepted` escrow (rejects `Released` AND `Cancelled`).
    pub fn cancel_escrow(&self, id: &str, reason: &str) -> Result<Contract, FinanceError> {
        let clean_reason: String = reason
            .trim()
            .chars()
            .filter(|c| !c.is_control())
            .take(256)
            .collect();
        let clean_reason = if clean_reason.is_empty() {
            "отмена оператором".to_string()
        } else {
            clean_reason
        };
        self.with_write_tx(|tx| {
            let mut c = load_contract_of_kind_tx(tx, id, ContractKind::Escrow)?;
            if matches!(
                c.status,
                ContractStatus::Released | ContractStatus::Cancelled
            ) {
                return Err(FinanceError::NotPayable(format!(
                    "escrow {id} already finalized ({:?})",
                    c.status
                )));
            }
            let bal = balance_of_tx(tx, &c.account_escrow(), &c.currency)?;
            if bal.minor() > 0 {
                post_entry_tx(
                    tx,
                    &c.account_dist(),
                    &c.account_escrow(),
                    bal,
                    &c.currency,
                    ENTRY_ESCROW_CANCEL,
                    &c.id,
                    Note {
                        text: format!("отмена эскроу: {clean_reason}"),
                        key: "note.escrowCancel".into(),
                        args: vec![clean_reason],
                    },
                )?;
            }
            c.status = ContractStatus::Cancelled;
            update_contract_tx(tx, &c)?;
            Ok(c)
        })
    }

    /// Pays a `Payable` installment tranche atomically and writes settlement report.
    pub fn pay_tranche(&self, id: &str, tranche_idx: usize) -> Result<LedgerEntry, FinanceError> {
        let (entry, contract, root) = self.with_write_tx(|tx| {
            let mut c = load_contract_of_kind_tx(tx, id, ContractKind::Installment)?;
            if c.status != ContractStatus::Active {
                return Err(FinanceError::NotPayable(format!(
                    "installment {id} status is {:?}",
                    c.status
                )));
            }
            if tranche_idx >= c.tranches.len() {
                return Err(FinanceError::Validation(format!(
                    "tranche {tranche_idx} out of range"
                )));
            }
            if c.tranches[tranche_idx].status != TrancheStatus::Payable {
                return Err(FinanceError::NotPayable(format!(
                    "tranche {tranche_idx} is {:?}, waiting for {}% redemption (current {}%)",
                    c.tranches[tranche_idx].status,
                    c.tranches[tranche_idx].redeem_pct,
                    share_pct(c.units_redeemed, c.units_total)
                )));
            }
            let amount = c.tranches[tranche_idx].amount;
            let tr_note = c.tranches[tranche_idx].note.clone();
            let tr_note_key = c.tranches[tranche_idx].note_key.clone();
            let tr_note_args = c.tranches[tranche_idx].note_args.clone();
            let total_tr = c.tranches.len();
            let tr_num = (tranche_idx + 1).to_string();
            let tr_tot = total_tr.to_string();
            let (note_key, note_args) = match tr_note_key.as_str() {
                "tranche.threshold" if tr_note_args.len() >= 2 => (
                    "note.trancheThreshold".into(),
                    vec![
                        tr_num,
                        tr_tot,
                        tr_note_args[0].clone(),
                        tr_note_args[1].clone(),
                    ],
                ),
                "tranche.term" => ("note.trancheTerm".into(), vec![tr_num, tr_tot]),
                "tranche.due" => ("note.trancheDue".into(), vec![tr_num, tr_tot]),
                _ => ("note.tranche".into(), vec![tr_num, tr_tot, tr_note.clone()]),
            };
            let entry = post_entry_tx(
                tx,
                &c.account_mfr(),
                &c.account_dist(),
                amount,
                &c.currency,
                ENTRY_TRANCHE_PAYOUT,
                &format!("{}/tranche-{tranche_idx}", c.id),
                Note {
                    text: format!("транш {}/{total_tr}: {tr_note}", tranche_idx + 1),
                    key: note_key,
                    args: note_args,
                },
            )?;
            c.tranches[tranche_idx].status = TrancheStatus::Settled;
            c.tranches[tranche_idx].paid_at = entry.ts;
            c.paid_money = c
                .paid_money
                .checked_add(amount)
                .map_err(|e| FinanceError::Internal(e.into()))?;
            if c.tranches
                .iter()
                .all(|t| t.status == TrancheStatus::Settled)
            {
                c.status = ContractStatus::Completed;
            }
            update_contract_tx(tx, &c)?;
            let root = current_root_tx(tx)?;
            Ok((entry, c, root))
        })?;
        if let Err(e) = self.write_report(&contract, std::slice::from_ref(&entry), "tranche", &root)
        {
            tracing::error!("installment {} report error: {e}", contract.id);
        }
        Ok(entry)
    }

    /// Pays accrued retro-bonuses atomically (Debit `settlement:bank`, Credit `bonus:accrued:<chain>`)
    /// after verifying the ledger balance on `bonus:accrued:<chain>` covers `pay_amount`.
    pub fn payout_bonus(&self, id: &str) -> Result<LedgerEntry, FinanceError> {
        let (entry, contract, root) = self.with_write_tx(|tx| {
            let mut c = load_contract_of_kind_tx(tx, id, ContractKind::Bonus)?;
            if c.status != ContractStatus::Active {
                return Err(FinanceError::NotPayable(format!(
                    "bonus {id} is {:?}",
                    c.status
                )));
            }
            if c.accrued_money.minor() <= 0 {
                return Err(FinanceError::NotPayable(format!(
                    "no accrued bonus available for {id}"
                )));
            }
            let pay_amount = c.accrued_money;
            let ledger_bal = balance_of_tx(tx, &c.account_accrued(), &c.currency)?;
            if ledger_bal.minor() < pay_amount.minor() {
                return Err(FinanceError::NotPayable(format!(
                    "bonus {id} ledger balance ({ledger_bal}) is below accrued_money ({pay_amount})"
                )));
            }
            let entry = post_entry_tx(
                tx,
                ACC_SETTLEMENT,
                &c.account_accrued(),
                pay_amount,
                &c.currency,
                ENTRY_BONUS_PAYOUT,
                &c.id,
                Note {
                    text: format!(
                        "выплата ретро-бонуса сети {} по подтверждённым погашениям",
                        c.chain_id
                    ),
                    key: "note.bonusPayout".into(),
                    args: vec![c.chain_id.clone()],
                },
            )?;
            c.paid_money = c
                .paid_money
                .checked_add(pay_amount)
                .map_err(|e| FinanceError::Internal(e.into()))?;
            c.accrued_money = Money::ZERO;
            update_contract_tx(tx, &c)?;
            let root = current_root_tx(tx)?;
            Ok((entry, c, root))
        })?;
        if let Err(e) = self.write_report(
            &contract,
            std::slice::from_ref(&entry),
            "bonus-payout",
            &root,
        ) {
            tracing::error!("bonus {} report error: {e}", contract.id);
        }
        Ok(entry)
    }

    pub fn close_bonus(&self, id: &str) -> Result<Contract, FinanceError> {
        self.with_write_tx(|tx| {
            let mut c = load_contract_of_kind_tx(tx, id, ContractKind::Bonus)?;
            if c.status != ContractStatus::Active {
                return Err(FinanceError::NotPayable(format!(
                    "bonus {id} is already {:?}",
                    c.status
                )));
            }
            if c.accrued_money.minor() > 0 {
                return Err(FinanceError::NotPayable(format!(
                    "bonus {id} has unpaid accrued balance ({}); run payout before closing",
                    c.accrued_money
                )));
            }
            c.status = ContractStatus::Closed;
            update_contract_tx(tx, &c)?;
            Ok(c)
        })
    }

    pub fn checkpoint_fix(&self, kind: &str) -> Result<Checkpoint, FinanceError> {
        self.with_write_tx(|tx| {
            let root = current_root_tx(tx)?;
            let entries_cnt: i64 = tx
                .query_row("SELECT COUNT(*) FROM ledger_entries", [], |r| r.get(0))
                .map_err(|e| FinanceError::Internal(e.into()))?;
            let max_h: i64 = tx
                .query_row(
                    "SELECT COALESCE(MAX(height), 0) FROM checkpoints",
                    [],
                    |r| r.get(0),
                )
                .map_err(|e| FinanceError::Internal(e.into()))?;
            let cp = Checkpoint {
                height: max_h + 1,
                root,
                ts: Utc::now().timestamp(),
                entries: entries_cnt as usize,
                kind: kind.to_string(),
            };
            tx.execute(
                "INSERT INTO checkpoints (height, root, ts, entries, kind) VALUES (?1, ?2, ?3, ?4, ?5)",
                params![cp.height, &cp.root, cp.ts, cp.entries as i64, &cp.kind],
            )
            .map_err(|e| FinanceError::Internal(e.into()))?;
            Ok(cp)
        })
    }

    pub fn get_contract(&self, id: &str) -> Result<Option<Contract>, FinanceError> {
        let conn = self.lock_conn()?;
        load_contract_tx(&conn, id)
    }

    pub fn list_contracts(&self) -> Result<Vec<Contract>, FinanceError> {
        let conn = self.lock_conn()?;
        list_contracts_tx(&conn)
    }

    pub fn ledger_root(&self) -> Result<String, FinanceError> {
        let conn = self.lock_conn()?;
        current_root_tx(&conn)
    }

    pub fn balances(&self) -> Result<BTreeMap<String, Money>, FinanceError> {
        let conn = self.lock_conn()?;
        balances_tx(&conn)
    }

    /// Atomic single-transaction snapshot of the full contour state (contracts, O(K) balances,
    /// checkpoints, ledger tail, ledger root, and indexed settlement reports).
    pub fn state_snapshot_with_reports(
        &self,
        tail_limit: usize,
    ) -> Result<(StateSnapshot, Vec<crate::model::ReportListItem>), FinanceError> {
        self.with_read_tx(|tx| {
            let contracts = list_contracts_tx(tx)?;
            let balances = balances_tx(tx)?;
            let ledger_root = current_root_tx(tx)?;
            let checkpoints = list_checkpoints_tx(tx)?;
            let ledger_tail = entries_tail_tx(tx, tail_limit)?;
            let reps = list_reports_tx(tx);
            Ok((
                StateSnapshot {
                    contracts,
                    balances,
                    ledger_root,
                    checkpoints,
                    ledger_tail,
                },
                reps,
            ))
        })
    }

    pub fn state_snapshot(&self, tail_limit: usize) -> Result<StateSnapshot, FinanceError> {
        Ok(self.state_snapshot_with_reports(tail_limit)?.0)
    }

    /// Atomic single-transaction snapshot of one contract plus its entries and current root.
    pub fn contract_snapshot(&self, id: &str) -> Result<Option<ContractSnapshot>, FinanceError> {
        self.with_read_tx(|tx| {
            let Some(contract) = load_contract_tx(tx, id)? else {
                return Ok(None);
            };
            let entries = entries_by_ref_tx(tx, id)?;
            let ledger_root = current_root_tx(tx)?;
            Ok(Some(ContractSnapshot {
                contract,
                entries,
                ledger_root,
            }))
        })
    }

    pub fn entries_tail(&self, n: usize) -> Result<Vec<LedgerEntry>, FinanceError> {
        let conn = self.lock_conn()?;
        entries_tail_tx(&conn, n)
    }

    pub fn entries_by_ref(&self, r: &str) -> Result<Vec<LedgerEntry>, FinanceError> {
        let conn = self.lock_conn()?;
        entries_by_ref_tx(&conn, r)
    }

    pub fn checkpoints(&self) -> Result<Vec<Checkpoint>, FinanceError> {
        let conn = self.lock_conn()?;
        list_checkpoints_tx(&conn)
    }
}

pub(super) fn is_terminal(s: ContractStatus) -> bool {
    matches!(
        s,
        ContractStatus::Released
            | ContractStatus::Cancelled
            | ContractStatus::Completed
            | ContractStatus::Closed
    )
}

fn normalize_batch_id(raw: &str) -> Result<String, FinanceError> {
    let valid =
        validate_batch_id_param(raw).map_err(|e| FinanceError::Validation(e.to_string()))?;
    if let Ok(h) = Hash32::from_hex(&valid) {
        Ok(h.to_hex())
    } else {
        Ok(valid)
    }
}

fn validate_zone_input(zone: &Zone) -> Result<Zone, FinanceError> {
    let dealer_id = validate_party_name(&zone.dealer_id, 128)
        .map_err(|e| FinanceError::Validation(format!("zone.dealer_id: {e}")))?;
    let country = if zone.country.trim().is_empty() {
        String::new()
    } else {
        CountryCode::parse(&zone.country)
            .map_err(|e| FinanceError::Validation(e.to_string()))?
            .to_string()
    };
    let name: String = zone
        .name
        .trim()
        .chars()
        .filter(|c| !c.is_control())
        .take(128)
        .collect();
    Ok(Zone {
        dealer_id,
        name,
        country,
    })
}

pub(super) fn release_escrow_tx(
    tx: &Transaction<'_>,
    c: &mut Contract,
    note: Note,
) -> Result<LedgerEntry, FinanceError> {
    if c.status != ContractStatus::Accepted {
        return Err(FinanceError::NotPayable(format!(
            "escrow {} status is {:?}, expected accepted",
            c.id, c.status
        )));
    }
    let bal = balance_of_tx(tx, &c.account_escrow(), &c.currency)?;
    // NEVER silently auto-topup: deposit MUST already be locked in escrow.
    if bal.minor() < c.sum.minor() {
        return Err(FinanceError::NotPayable(format!(
            "escrow {} insufficient locked deposit ({} < {})",
            c.id, bal, c.sum
        )));
    }
    let entry = post_entry_tx(
        tx,
        &c.account_mfr(),
        &c.account_escrow(),
        c.sum,
        &c.currency,
        ENTRY_ESCROW_RELEASE,
        &c.id,
        note,
    )?;
    c.status = ContractStatus::Released;
    c.released_at = entry.ts;
    update_contract_tx(tx, c)?;
    Ok(entry)
}

fn next_contract_id(tx: &Transaction<'_>, kind: ContractKind) -> Result<String, FinanceError> {
    let raw: Option<String> = tx
        .query_row(
            "SELECT value FROM meta WHERE key = 'contract_seq'",
            [],
            |r| r.get(0),
        )
        .optional()
        .map_err(|e| FinanceError::Internal(e.into()))?;
    let cur = match raw {
        None => 0i64,
        Some(s) => s.trim().parse::<i64>().map_err(|e| {
            FinanceError::Internal(anyhow::anyhow!("corrupt meta.contract_seq {s:?}: {e}"))
        })?,
    };
    let next = cur
        .checked_add(1)
        .ok_or_else(|| FinanceError::Internal(anyhow::anyhow!("contract_seq overflow")))?;
    tx.execute(
        "INSERT INTO meta (key, value) VALUES ('contract_seq', ?1)
         ON CONFLICT(key) DO UPDATE SET value = excluded.value",
        params![next.to_string()],
    )
    .map_err(|e| FinanceError::Internal(e.into()))?;
    Ok(format!("{}-{next:04}", kind.prefix()))
}

fn insert_contract_tx(tx: &Transaction<'_>, c: &Contract) -> Result<(), FinanceError> {
    let raw = serde_json::to_string(c).map_err(|e| FinanceError::Internal(e.into()))?;
    tx.execute(
        "INSERT INTO contracts (id, kind, batch_id, json, created_at)
         VALUES (?1, ?2, ?3, ?4, ?5)",
        params![&c.id, c.kind.as_str(), &c.batch_id, raw, c.created_at],
    )
    .map_err(|e| FinanceError::Internal(e.into()))?;
    Ok(())
}

pub(super) fn update_contract_tx(tx: &Transaction<'_>, c: &Contract) -> Result<(), FinanceError> {
    let raw = serde_json::to_string(c).map_err(|e| FinanceError::Internal(e.into()))?;
    let affected = tx
        .execute(
            "UPDATE contracts SET json = ?2 WHERE id = ?1",
            params![&c.id, raw],
        )
        .map_err(|e| FinanceError::Internal(e.into()))?;
    if affected != 1 {
        return Err(FinanceError::NotFound(c.id.clone()));
    }
    Ok(())
}

pub(super) fn load_contract_tx(
    conn: &Connection,
    id: &str,
) -> Result<Option<Contract>, FinanceError> {
    let raw: Option<String> = conn
        .query_row(
            "SELECT json FROM contracts WHERE id = ?1",
            params![id],
            |r| r.get(0),
        )
        .optional()
        .map_err(|e| FinanceError::Internal(e.into()))?;
    match raw {
        Some(s) => Ok(Some(
            serde_json::from_str(&s).map_err(|e| FinanceError::Internal(e.into()))?,
        )),
        None => Ok(None),
    }
}

fn load_contract_of_kind_tx(
    conn: &Connection,
    id: &str,
    kind: ContractKind,
) -> Result<Contract, FinanceError> {
    load_contract_tx(conn, id)?
        .filter(|c| c.kind == kind)
        .ok_or_else(|| FinanceError::NotFound(id.into()))
}

pub(super) fn list_contracts_tx(conn: &Connection) -> Result<Vec<Contract>, FinanceError> {
    let mut stmt = conn
        .prepare("SELECT json FROM contracts ORDER BY created_at DESC, rowid DESC")
        .map_err(|e| FinanceError::Internal(e.into()))?;
    let rows = stmt
        .query_map([], |r| r.get::<_, String>(0))
        .map_err(|e| FinanceError::Internal(e.into()))?;
    let mut out = Vec::new();
    for r in rows {
        let s = r.map_err(|e| FinanceError::Internal(e.into()))?;
        let c: Contract = serde_json::from_str(&s).map_err(|e| FinanceError::Internal(e.into()))?;
        out.push(c);
    }
    Ok(out)
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used)]
mod tests {
    use super::*;
    use crate::source::{BackendSource, DemoSource};
    use geocoin_parts_core::MAX_MONEY_MINOR;

    #[tokio::test]
    async fn bonus_double_entry_zeroes_accrued_and_prevents_double_payout_after_restart() {
        let tmp = tempfile::tempdir().expect("tmp");
        let db = tmp.path().join("finance.sqlite");
        let rep = tmp.path().join("reports");
        let demo = Arc::new(BatchSource::Demo(DemoSource::new()));
        let ds = demo.as_demo().expect("demo");
        ds.demo_transfer("DEMO-LOT-0001", "dist-madrid", "Madrid", "ES")
            .expect("transfer");

        let eng =
            Arc::new(FinanceEngine::open(Some(&db), rep.clone(), demo.clone()).expect("open"));
        let bon = eng
            .create_bonus(CreateBonusInput {
                batch_id: "DEMO-LOT-0001".into(),
                currency: Currency::parse("EUR").unwrap(),
                pool: Money(240_000),
                manufacturer: "Cantabria Labs SL".into(),
                chain_id: "farmacias-madrid".into(),
                chain_name: "Farmacias Madrid".into(),
                allowed_countries: vec![CountryCode::parse("ES").unwrap()],
            })
            .expect("create bonus");

        ds.demo_redeem("DEMO-LOT-0001", 10, "ES").expect("es");
        ds.demo_redeem("DEMO-LOT-0001", 5, "MA").expect("ma");

        eng.reconcile_all().await.expect("reconcile 1");
        eng.reconcile_all().await.expect("reconcile 2");

        let c = eng.get_contract(&bon.id).unwrap().unwrap();
        assert_eq!(c.accrued_money, Money(10_000));
        assert_eq!(c.blocked_units, 5);
        assert_eq!(c.blocked_money, Money(5_000));

        let bal_pre = eng.balances().unwrap();
        assert_eq!(bal_pre["bonus:accrued:farmacias-madrid|EUR"], Money(10_000));
        assert_eq!(
            bal_pre[&format!("bonus:pool:{}|EUR", bon.id)],
            Money(-10_000)
        );

        eng.payout_bonus(&bon.id).expect("payout");

        let bal_post = eng.balances().unwrap();
        assert_eq!(bal_post["bonus:accrued:farmacias-madrid|EUR"], Money(0));
        assert_eq!(bal_post["settlement:bank|EUR"], Money(10_000));
        assert_eq!(
            bal_post[&format!("bonus:pool:{}|EUR", bon.id)],
            Money(-10_000)
        );
        let total_sum: i64 = bal_post.values().map(|m| m.minor()).sum();
        assert_eq!(total_sum, 0);

        drop(eng);
        let eng2 = FinanceEngine::open(Some(&db), rep, demo).expect("reopen verified");
        assert!(eng2.payout_bonus(&bon.id).is_err());
        assert_eq!(eng2.reports_list().len(), 1);
    }

    #[tokio::test]
    async fn escrow_cannot_auto_release_from_draft_and_prevents_double_release_after_restart() {
        let tmp = tempfile::tempdir().expect("tmp");
        let db = tmp.path().join("escrow.sqlite");
        let rep = tmp.path().join("reports");
        let demo = Arc::new(BatchSource::Demo(DemoSource::new()));
        let ds = demo.as_demo().expect("demo");
        ds.demo_transfer("DEMO-LOT-0001", "dist-madrid", "Madrid", "ES")
            .expect("transfer");

        let eng =
            Arc::new(FinanceEngine::open(Some(&db), rep.clone(), demo.clone()).expect("open"));
        let esc = eng
            .create_escrow(CreateEscrowInput {
                batch_id: "DEMO-LOT-0001".into(),
                currency: Currency::parse("EUR").unwrap(),
                sum: Money(4_800_000),
                manufacturer: "Mfr".into(),
                distributor: "Dist".into(),
                zone: Zone {
                    dealer_id: "dist-madrid".into(),
                    name: "Madrid".into(),
                    country: "ES".into(),
                },
                auto_release: true,
            })
            .expect("create");

        eng.reconcile_all().await.expect("reconcile draft");
        assert_eq!(
            eng.get_contract(&esc.id).unwrap().unwrap().status,
            ContractStatus::Draft
        );

        eng.lock_escrow(&esc.id).expect("lock");
        eng.reconcile_all().await.expect("reconcile locked");
        assert_eq!(
            eng.get_contract(&esc.id).unwrap().unwrap().status,
            ContractStatus::Released
        );

        drop(eng);
        let eng2 = FinanceEngine::open(Some(&db), rep, demo).expect("reopen");
        assert!(eng2.release_escrow(&esc.id).is_err());
    }

    #[test]
    fn ledger_detects_tampering_on_startup() {
        let tmp = tempfile::tempdir().expect("tmp");
        let db = tmp.path().join("tamper.sqlite");
        let rep = tmp.path().join("reports");
        let demo = Arc::new(BatchSource::Demo(DemoSource::new()));
        {
            let eng = FinanceEngine::open(Some(&db), rep.clone(), demo.clone()).expect("open");
            let esc = eng
                .create_escrow(CreateEscrowInput {
                    batch_id: "DEMO-LOT-0001".into(),
                    currency: Currency::parse("EUR").unwrap(),
                    sum: Money(10_000),
                    manufacturer: "M".into(),
                    distributor: "D".into(),
                    zone: Zone {
                        dealer_id: "d".into(),
                        name: "N".into(),
                        country: "ES".into(),
                    },
                    auto_release: false,
                })
                .expect("esc");
            eng.lock_escrow(&esc.id).expect("lock");
        }
        let raw_conn = Connection::open(&db).expect("raw");
        raw_conn
            .execute(
                "UPDATE ledger_entries SET amount = 999999 WHERE seq = 1",
                [],
            )
            .expect("tamper");
        drop(raw_conn);

        assert!(FinanceEngine::open(Some(&db), rep, demo).is_err());
    }

    #[tokio::test]
    async fn close_bonus_rejects_unpaid_accrued_and_strict_reconcile_fails_closed() {
        let tmp = tempfile::tempdir().expect("tmp");
        let db = tmp.path().join("fin2.sqlite");
        let rep = tmp.path().join("reports");
        let demo = Arc::new(BatchSource::Demo(DemoSource::new()));
        {
            let eng =
                Arc::new(FinanceEngine::open(Some(&db), rep.clone(), demo.clone()).expect("open"));
            let bon = eng
                .create_bonus(CreateBonusInput {
                    batch_id: "DEMO-LOT-0001".into(),
                    currency: Currency::parse("EUR").unwrap(),
                    pool: Money(240_000),
                    manufacturer: "Cantabria".into(),
                    chain_id: "chain-1".into(),
                    chain_name: "Chain 1".into(),
                    allowed_countries: vec![
                        CountryCode::parse("ES").unwrap(),
                        CountryCode::parse("es").unwrap(),
                    ],
                })
                .expect("bon");
            assert_eq!(bon.allowed_countries.len(), 1);
            demo.as_demo()
                .unwrap()
                .demo_redeem("DEMO-LOT-0001", 5, "ES")
                .expect("redeem");
            eng.reconcile_all().await.expect("reconcile");
            assert!(eng.close_bonus(&bon.id).is_err());
            eng.payout_bonus(&bon.id).expect("payout");
            assert_eq!(
                eng.close_bonus(&bon.id).expect("close").status,
                ContractStatus::Closed
            );

            // Strict reconcile against a missing batch returns SourceUnavailable
            let missing_bon = eng
                .create_bonus(CreateBonusInput {
                    batch_id: "NONEXISTENT-BATCH".into(),
                    currency: Currency::parse("EUR").unwrap(),
                    pool: Money(100_000),
                    manufacturer: "Cantabria".into(),
                    chain_id: "chain-2".into(),
                    chain_name: "Chain 2".into(),
                    allowed_countries: vec![CountryCode::parse("ES").unwrap()],
                })
                .expect("missing bon");
            assert!(matches!(
                eng.reconcile_one_strict(&missing_bon.id).await,
                Err(FinanceError::SourceUnavailable(_))
            ));
        }

        // Tamper currency column from "EUR" -> "INVALID"
        let raw = Connection::open(&db).expect("raw");
        raw.execute(
            "UPDATE ledger_entries SET currency = 'INVALID' WHERE seq = 1",
            [],
        )
        .expect("tamper");
        drop(raw);
        assert!(FinanceEngine::open(Some(&db), rep, demo).is_err());
    }

    #[tokio::test]
    async fn installment_term_due_advances_even_when_backend_source_is_offline() {
        let tmp = tempfile::tempdir().expect("tmp");
        let db = tmp.path().join("offline-ins.sqlite");
        let rep = tmp.path().join("reports");
        // Point BackendSource at an unreachable local port so batch_state() fails.
        let unreachable = Arc::new(BatchSource::Backend(
            BackendSource::new("http://127.0.0.1:1", None, false).unwrap(),
        ));
        let eng = Arc::new(FinanceEngine::open(Some(&db), rep, unreachable).expect("open"));
        let ins = eng
            .create_installment(CreateInstallmentInput {
                batch_id: "DEMO-LOT-0001".into(),
                currency: Currency::parse("EUR").unwrap(),
                sum: Money(100_000),
                manufacturer: "M".into(),
                distributor: "D".into(),
                zone: Zone {
                    dealer_id: "d".into(),
                    name: "Madrid".into(),
                    country: "ES".into(),
                },
                term_days: 1,
                tranches: vec![(0, 100)],
            })
            .expect("ins");

        // Backdate created_at by 2 days so due_date_ts() <= now.
        {
            let mut c = eng.get_contract(&ins.id).unwrap().unwrap();
            c.created_at -= 2 * 86_400;
            c.due_at = c.due_date_ts();
            let conn = eng.lock_conn().unwrap();
            conn.execute(
                "UPDATE contracts SET json = ?2 WHERE id = ?1",
                params![&c.id, serde_json::to_string(&c).unwrap()],
            )
            .unwrap();
        }

        eng.reconcile_all().await.expect("offline reconcile");
        let after = eng.get_contract(&ins.id).unwrap().unwrap();
        assert_eq!(after.tranches[0].status, TrancheStatus::Payable);
        assert_eq!(after.tranches[0].amount, Money(100_000));
    }

    #[tokio::test]
    async fn installment_excludes_grey_country_redemptions_from_progress_and_tranches() {
        let tmp = tempfile::tempdir().expect("tmp");
        let rep = tmp.path().join("reports");
        let demo = Arc::new(BatchSource::Demo(DemoSource::new()));
        let eng = Arc::new(FinanceEngine::open(None, rep, demo.clone()).expect("open"));
        let ins = eng
            .create_installment(CreateInstallmentInput {
                batch_id: "DEMO-LOT-0001".into(),
                currency: Currency::parse("EUR").unwrap(),
                sum: Money(1_000_000),
                manufacturer: "M".into(),
                distributor: "D".into(),
                zone: Zone {
                    dealer_id: "d".into(),
                    name: "Madrid".into(),
                    country: "ES".into(),
                },
                term_days: 90,
                tranches: vec![(50, 50), (100, 50)],
            })
            .expect("ins");
        demo.as_demo()
            .unwrap()
            .demo_redeem("DEMO-LOT-0001", 100, "ES")
            .expect("es");
        demo.as_demo()
            .unwrap()
            .demo_redeem("DEMO-LOT-0001", 40, "MA")
            .expect("ma");
        eng.reconcile_all().await.expect("reconcile");
        let after = eng.get_contract(&ins.id).expect("get").expect("exists");
        assert_eq!(after.units_redeemed, 100);
        assert_eq!(after.tranches[0].status, TrancheStatus::Pending);

        demo.as_demo()
            .unwrap()
            .demo_redeem("DEMO-LOT-0001", 20, "ES")
            .expect("es2");
        eng.reconcile_all().await.expect("reconcile2");
        let after2 = eng.get_contract(&ins.id).expect("get2").expect("exists2");
        assert_eq!(after2.units_redeemed, 120);
        assert_eq!(after2.tranches[0].status, TrancheStatus::Payable);
    }

    #[test]
    fn post_entry_rejects_cumulative_balance_overflow_without_bricking_db() {
        let tmp = tempfile::tempdir().expect("tmp");
        let db = tmp.path().join("overflow.sqlite");
        let rep = tmp.path().join("reports");
        let demo = Arc::new(BatchSource::Demo(DemoSource::new()));
        {
            let eng = FinanceEngine::open(Some(&db), rep.clone(), demo.clone()).expect("open");
            for _ in 0..100 {
                let esc = eng
                    .create_escrow(CreateEscrowInput {
                        batch_id: "DEMO-LOT-0001".into(),
                        currency: Currency::parse("EUR").unwrap(),
                        sum: Money(MAX_MONEY_MINOR),
                        manufacturer: "Mfr".into(),
                        distributor: "Dist".into(),
                        zone: Zone {
                            dealer_id: "d".into(),
                            name: "N".into(),
                            country: "ES".into(),
                        },
                        auto_release: false,
                    })
                    .expect("create");
                eng.lock_escrow(&esc.id).expect("lock within bound");
            }
            let esc101 = eng
                .create_escrow(CreateEscrowInput {
                    batch_id: "DEMO-LOT-0001".into(),
                    currency: Currency::parse("EUR").unwrap(),
                    sum: Money(MAX_MONEY_MINOR),
                    manufacturer: "Mfr".into(),
                    distributor: "Dist".into(),
                    zone: Zone {
                        dealer_id: "d".into(),
                        name: "N".into(),
                        country: "ES".into(),
                    },
                    auto_release: false,
                })
                .expect("create 101");
            assert!(matches!(
                eng.lock_escrow(&esc101.id),
                Err(FinanceError::Validation(_))
            ));
            assert!(eng.balances().is_ok());
        }
        assert!(FinanceEngine::open(Some(&db), rep, demo).is_ok());
    }

    #[tokio::test]
    async fn bonus_exact_cumulative_allocation_and_small_pool_grey_blocking() {
        let tmp = tempfile::tempdir().expect("tmp");
        let rep = tmp.path().join("reports");

        let demo1 = Arc::new(BatchSource::Demo(DemoSource::new()));
        let eng1 = Arc::new(FinanceEngine::open(None, rep.clone(), demo1.clone()).expect("open1"));
        let bon1 = eng1
            .create_bonus(CreateBonusInput {
                batch_id: "DEMO-LOT-0001".into(),
                currency: Currency::parse("EUR").unwrap(),
                pool: Money(100_000),
                manufacturer: "M".into(),
                chain_id: "c1".into(),
                chain_name: "C1".into(),
                allowed_countries: vec![CountryCode::parse("ES").unwrap()],
            })
            .expect("bon1");
        demo1
            .as_demo()
            .unwrap()
            .demo_redeem("DEMO-LOT-0001", 240, "ES")
            .expect("redeem 240");
        eng1.reconcile_all().await.expect("reconcile1");
        let c1 = eng1.get_contract(&bon1.id).unwrap().unwrap();
        assert_eq!(c1.accrued_money, Money(100_000));

        let demo2 = Arc::new(BatchSource::Demo(DemoSource::new()));
        let eng2 = Arc::new(FinanceEngine::open(None, rep, demo2.clone()).expect("open2"));
        let bon2 = eng2
            .create_bonus(CreateBonusInput {
                batch_id: "DEMO-LOT-0001".into(),
                currency: Currency::parse("EUR").unwrap(),
                pool: Money(200),
                manufacturer: "M".into(),
                chain_id: "c2".into(),
                chain_name: "C2".into(),
                allowed_countries: vec![CountryCode::parse("ES").unwrap()],
            })
            .expect("bon2");
        demo2
            .as_demo()
            .unwrap()
            .demo_redeem("DEMO-LOT-0001", 12, "ES")
            .expect("es 12");
        demo2
            .as_demo()
            .unwrap()
            .demo_redeem("DEMO-LOT-0001", 6, "MA")
            .expect("ma 6");
        eng2.reconcile_all().await.expect("reconcile2");
        let c2 = eng2.get_contract(&bon2.id).unwrap().unwrap();
        assert_eq!(c2.accrued_money, Money(10));
        assert_eq!(c2.blocked_units, 6);
        assert_eq!(c2.blocked_money, Money(5));
    }
}
