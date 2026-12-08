//! ACID SQLite WAL financial engine, double-entry hash-chained ledger, and
//! settlement report generator.
//!
//! Guarantees & audit fixes:
//! - Single SQLite transaction wraps contract state update + double-entry ledger post +
//!   processed-redemption deduplication (zero double payouts on restart!).
//! - Fixed double-entry bonus accounting:
//!   - Accrual: Debit `bonus:accrued:<chain>`, Credit `bonus:pool:<id>`
//!   - Payout:  Debit `settlement:bank`,       Credit `bonus:accrued:<chain>`
//!
//! `bonus:accrued:<chain>` zeroes out cleanly!
//! - Escrow strictly requires `Locked` status before acceptance/release (no draft auto-release,
//!   no silent auto-topup) and checks `zone.country`.
//! - Installment term tranche (`redeem_pct == 0`) triggers ONLY on `term_due` (never after 24h).
//! - Processed bonus redemptions tracked by `(contract_id, unit_id)` set (immune to same-second
//!   ordering shifts), enforces `accrued + paid + per_unit <= pool`, excludes `custody_mismatch` /
//!   `custody_critical` flags.
//! - Ledger hash chain and all balances are strictly verified on startup.
//! - Network polling of `BatchSource` executes OUTSIDE the DB lock.
//! - Settlement reports include ledger `seq` (no same-second filename collisions), sanitize CSV
//!   cells against formula injection, write CSV atomically before JSON (`0o600`), and expose
//!   exact integer `total` minor units.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use anyhow::{Context, Result, bail};
use chrono::Utc;
use geocoin_parts_core::{
    CountryCode, Currency, FinanceBatchState, MAX_MONEY_MINOR, Money, atomic_write_file,
    format_major_comma, sanitize_csv_cell, share_pct, split_by_percents, validate_batch_id_param,
    validate_party_name,
};
use rusqlite::{Connection, OptionalExtension, Transaction, TransactionBehavior, params};
use sha2::{Digest, Sha256};
use thiserror::Error;

use crate::model::{
    ACC_SETTLEMENT, Checkpoint, Contract, ContractKind, ContractSnapshot, ContractStatus,
    ENTRY_BONUS_ACCRUAL, ENTRY_BONUS_PAYOUT, ENTRY_ESCROW_CANCEL, ENTRY_ESCROW_LOCK,
    ENTRY_ESCROW_RELEASE, ENTRY_TRANCHE_PAYOUT, LedgerEntry, Note, ReportLine, ReportListItem,
    SettlementReport, StateSnapshot, Tranche, TrancheStatus, Zone,
};
use crate::source::BatchSource;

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

        let conn = match db_path {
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

             CREATE TABLE IF NOT EXISTS checkpoints (
                 height INTEGER PRIMARY KEY,
                 root TEXT NOT NULL,
                 ts INTEGER NOT NULL,
                 entries INTEGER NOT NULL,
                 kind TEXT NOT NULL
             );

             CREATE TABLE IF NOT EXISTS meta (
                 key TEXT PRIMARY KEY,
                 value TEXT NOT NULL
             );",
        )
        .context("initialize finance sqlite schema")?;

        // Forward-compatible migration if opening a pre-existing DB without `eligible`.
        let _ = conn.execute(
            "ALTER TABLE processed_redemptions ADD COLUMN eligible INTEGER NOT NULL DEFAULT 1",
            [],
        );

        verify_ledger_integrity(&conn)?;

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

    pub fn create_escrow(&self, input: CreateEscrowInput) -> Result<Contract, FinanceError> {
        let batch_id = validate_batch_id_param(&input.batch_id)
            .map_err(|e| FinanceError::Validation(e.to_string()))?;
        let manufacturer = validate_party_name(&input.manufacturer, 128)
            .map_err(|e| FinanceError::Validation(format!("manufacturer: {e}")))?;
        let distributor = validate_party_name(&input.distributor, 128)
            .map_err(|e| FinanceError::Validation(format!("distributor: {e}")))?;
        let dealer_id = validate_party_name(&input.zone.dealer_id, 128)
            .map_err(|e| FinanceError::Validation(format!("zone.dealer_id: {e}")))?;
        let country = if input.zone.country.trim().is_empty() {
            String::new()
        } else {
            CountryCode::parse(&input.zone.country)
                .map_err(|e| FinanceError::Validation(e.to_string()))?
                .to_string()
        };
        let sum = Money::new_positive(input.sum.minor())
            .map_err(|e| FinanceError::Validation(e.to_string()))?;

        let mut conn = self.lock_conn()?;
        let tx = conn
            .transaction_with_behavior(TransactionBehavior::Immediate)
            .map_err(|e| FinanceError::Internal(e.into()))?;
        let id = next_contract_id(&tx, ContractKind::Escrow)?;
        let c = Contract {
            id,
            kind: ContractKind::Escrow,
            batch_id,
            label: String::new(),
            currency: input.currency,
            sum,
            manufacturer,
            distributor,
            zone: Zone {
                dealer_id,
                name: input
                    .zone
                    .name
                    .trim()
                    .chars()
                    .filter(|c| !c.is_control())
                    .take(128)
                    .collect(),
                country,
            },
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
            accepted_at: 0,
            released_at: 0,
            blocked_units: 0,
            blocked_money: Money::ZERO,
            accrued_money: Money::ZERO,
            paid_money: Money::ZERO,
            due_at: 0,
        };
        save_contract_tx(&tx, &c)?;
        tx.commit().map_err(|e| FinanceError::Internal(e.into()))?;
        Ok(c)
    }

    pub fn create_installment(
        &self,
        input: CreateInstallmentInput,
    ) -> Result<Contract, FinanceError> {
        let batch_id = validate_batch_id_param(&input.batch_id)
            .map_err(|e| FinanceError::Validation(e.to_string()))?;
        let manufacturer = validate_party_name(&input.manufacturer, 128)
            .map_err(|e| FinanceError::Validation(format!("manufacturer: {e}")))?;
        let distributor = validate_party_name(&input.distributor, 128)
            .map_err(|e| FinanceError::Validation(format!("distributor: {e}")))?;
        let dealer_id = validate_party_name(&input.zone.dealer_id, 128)
            .map_err(|e| FinanceError::Validation(format!("zone.dealer_id: {e}")))?;
        let country = if input.zone.country.trim().is_empty() {
            String::new()
        } else {
            CountryCode::parse(&input.zone.country)
                .map_err(|e| FinanceError::Validation(e.to_string()))?
                .to_string()
        };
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

        let mut conn = self.lock_conn()?;
        let tx = conn
            .transaction_with_behavior(TransactionBehavior::Immediate)
            .map_err(|e| FinanceError::Internal(e.into()))?;
        let id = next_contract_id(&tx, ContractKind::Installment)?;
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
            zone: Zone {
                dealer_id,
                name: input
                    .zone
                    .name
                    .trim()
                    .chars()
                    .filter(|c| !c.is_control())
                    .take(128)
                    .collect(),
                country,
            },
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
            accepted_at: 0,
            released_at: 0,
            blocked_units: 0,
            blocked_money: Money::ZERO,
            accrued_money: Money::ZERO,
            paid_money: Money::ZERO,
            due_at: 0,
        };
        c.due_at = c.due_date_ts();
        save_contract_tx(&tx, &c)?;
        tx.commit().map_err(|e| FinanceError::Internal(e.into()))?;
        Ok(c)
    }

    pub fn create_bonus(&self, input: CreateBonusInput) -> Result<Contract, FinanceError> {
        let batch_id = validate_batch_id_param(&input.batch_id)
            .map_err(|e| FinanceError::Validation(e.to_string()))?;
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
        // Deduplicate allowed_countries preserving insertion order.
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

        let mut conn = self.lock_conn()?;
        let tx = conn
            .transaction_with_behavior(TransactionBehavior::Immediate)
            .map_err(|e| FinanceError::Internal(e.into()))?;
        let id = next_contract_id(&tx, ContractKind::Bonus)?;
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
            accepted_at: 0,
            released_at: 0,
            blocked_units: 0,
            blocked_money: Money::ZERO,
            accrued_money: Money::ZERO,
            paid_money: Money::ZERO,
            due_at: 0,
        };
        save_contract_tx(&tx, &c)?;
        tx.commit().map_err(|e| FinanceError::Internal(e.into()))?;
        Ok(c)
    }

    /// Locks distributor deposit for a `Draft` escrow contract atomically.
    pub fn lock_escrow(&self, id: &str) -> Result<Contract, FinanceError> {
        let mut conn = self.lock_conn()?;
        let tx = conn
            .transaction_with_behavior(TransactionBehavior::Immediate)
            .map_err(|e| FinanceError::Internal(e.into()))?;
        let mut c = load_contract_tx(&tx, id)?
            .filter(|c| c.kind == ContractKind::Escrow)
            .ok_or_else(|| FinanceError::NotFound(id.into()))?;
        if c.status != ContractStatus::Draft {
            return Err(FinanceError::NotPayable(format!(
                "escrow {id} status is {:?}, expected draft",
                c.status
            )));
        }
        post_entry_tx(
            &tx,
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
        save_contract_tx(&tx, &c)?;
        tx.commit().map_err(|e| FinanceError::Internal(e.into()))?;
        Ok(c)
    }

    /// Releases an `Accepted` escrow contract to the manufacturer atomically (saves contract +
    /// ledger entry in the SAME transaction — prevents double payout on restart!).
    pub fn release_escrow(&self, id: &str) -> Result<LedgerEntry, FinanceError> {
        let (entry, contract, root) = {
            let mut conn = self.lock_conn()?;
            let tx = conn
                .transaction_with_behavior(TransactionBehavior::Immediate)
                .map_err(|e| FinanceError::Internal(e.into()))?;
            let mut c = load_contract_tx(&tx, id)?
                .filter(|c| c.kind == ContractKind::Escrow)
                .ok_or_else(|| FinanceError::NotFound(id.into()))?;
            let entry = release_escrow_tx(
                &tx,
                &mut c,
                Note {
                    text: "выплата по команде оператора (приёмка подтверждена)".into(),
                    key: "note.releaseManual".into(),
                    args: vec![],
                },
            )?;
            let root = current_root_tx(&tx)?;
            tx.commit().map_err(|e| FinanceError::Internal(e.into()))?;
            (entry, c, root)
        };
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
        let mut conn = self.lock_conn()?;
        let tx = conn
            .transaction_with_behavior(TransactionBehavior::Immediate)
            .map_err(|e| FinanceError::Internal(e.into()))?;
        let mut c = load_contract_tx(&tx, id)?
            .filter(|c| c.kind == ContractKind::Escrow)
            .ok_or_else(|| FinanceError::NotFound(id.into()))?;
        if matches!(
            c.status,
            ContractStatus::Released | ContractStatus::Cancelled
        ) {
            return Err(FinanceError::NotPayable(format!(
                "escrow {id} already finalized ({:?})",
                c.status
            )));
        }
        let balances = compute_balances_tx(&tx)?;
        let key = format!("{}|{}", c.account_escrow(), c.currency);
        let bal = balances.get(&key).copied().unwrap_or(Money::ZERO);
        if bal.minor() > 0 {
            post_entry_tx(
                &tx,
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
        save_contract_tx(&tx, &c)?;
        tx.commit().map_err(|e| FinanceError::Internal(e.into()))?;
        Ok(c)
    }

    /// Pays a `Payable` installment tranche atomically and writes settlement report.
    pub fn pay_tranche(&self, id: &str, tranche_idx: usize) -> Result<LedgerEntry, FinanceError> {
        let (entry, contract, root) = {
            let mut conn = self.lock_conn()?;
            let tx = conn
                .transaction_with_behavior(TransactionBehavior::Immediate)
                .map_err(|e| FinanceError::Internal(e.into()))?;
            let mut c = load_contract_tx(&tx, id)?
                .filter(|c| c.kind == ContractKind::Installment)
                .ok_or_else(|| FinanceError::NotFound(id.into()))?;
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
                &tx,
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
            save_contract_tx(&tx, &c)?;
            let root = current_root_tx(&tx)?;
            tx.commit().map_err(|e| FinanceError::Internal(e.into()))?;
            (entry, c, root)
        };
        if let Err(e) = self.write_report(&contract, std::slice::from_ref(&entry), "tranche", &root)
        {
            tracing::error!("installment {} report error: {e}", contract.id);
        }
        Ok(entry)
    }

    /// Pays accrued retro-bonuses atomically (Debit `settlement:bank`, Credit `bonus:accrued:<chain>`)
    /// so `bonus:accrued:<chain>` returns to 0 and contract state is saved in the SAME transaction!
    pub fn payout_bonus(&self, id: &str) -> Result<LedgerEntry, FinanceError> {
        let (entry, contract, root) = {
            let mut conn = self.lock_conn()?;
            let tx = conn
                .transaction_with_behavior(TransactionBehavior::Immediate)
                .map_err(|e| FinanceError::Internal(e.into()))?;
            let mut c = load_contract_tx(&tx, id)?
                .filter(|c| c.kind == ContractKind::Bonus)
                .ok_or_else(|| FinanceError::NotFound(id.into()))?;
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
            let entry = post_entry_tx(
                &tx,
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
            save_contract_tx(&tx, &c)?;
            let root = current_root_tx(&tx)?;
            tx.commit().map_err(|e| FinanceError::Internal(e.into()))?;
            (entry, c, root)
        };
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
        let mut conn = self.lock_conn()?;
        let tx = conn
            .transaction_with_behavior(TransactionBehavior::Immediate)
            .map_err(|e| FinanceError::Internal(e.into()))?;
        let mut c = load_contract_tx(&tx, id)?
            .filter(|c| c.kind == ContractKind::Bonus)
            .ok_or_else(|| FinanceError::NotFound(id.into()))?;
        if c.status != ContractStatus::Active {
            return Err(FinanceError::NotPayable(format!(
                "bonus {id} is already {:?}",
                c.status
            )));
        }
        // Reject closing while unpaid accrued bonuses remain so funds are never stranded
        // and bonus:accrued:<chain> can always settle cleanly to zero.
        if c.accrued_money.minor() > 0 {
            return Err(FinanceError::NotPayable(format!(
                "bonus {id} has unpaid accrued balance ({}); run payout before closing",
                c.accrued_money
            )));
        }
        c.status = ContractStatus::Closed;
        save_contract_tx(&tx, &c)?;
        tx.commit().map_err(|e| FinanceError::Internal(e.into()))?;
        Ok(c)
    }

    /// Reconciles one contract: offloads SQLite reads/writes to `spawn_blocking` and fetches
    /// `BatchState` asynchronously OUTSIDE the DB lock.
    pub async fn reconcile_one(self: &Arc<Self>, id: &str) -> Result<(), FinanceError> {
        let eng_read = Arc::clone(self);
        let id_read = id.to_string();
        let batch_opt =
            tokio::task::spawn_blocking(move || -> Result<Option<String>, FinanceError> {
                let conn = eng_read.lock_conn()?;
                let c = load_contract_tx(&conn, &id_read)?
                    .ok_or_else(|| FinanceError::NotFound(id_read))?;
                if is_terminal(c.status) {
                    return Ok(None);
                }
                Ok(Some(c.batch_id))
            })
            .await
            .map_err(|e| {
                FinanceError::Internal(anyhow::anyhow!("reconcile read panicked: {e}"))
            })??;

        let Some(batch_id) = batch_opt else {
            return Ok(());
        };
        let st = match self.source.batch_state(&batch_id).await {
            Ok(s) => s,
            Err(e) => {
                tracing::debug!("reconcile {id}: source fetch failed: {e}");
                return Ok(());
            }
        };
        let eng_apply = Arc::clone(self);
        let id_apply = id.to_string();
        tokio::task::spawn_blocking(move || eng_apply.apply_reconcile(&id_apply, &st))
            .await
            .map_err(|e| FinanceError::Internal(anyhow::anyhow!("reconcile apply panicked: {e}")))?
    }

    /// Reconciles all non-terminal contracts, deduplicating network fetches per `batch_id`
    /// and running all SQLite/FS work on `spawn_blocking` threads.
    pub async fn reconcile_all(self: &Arc<Self>) -> Result<()> {
        self.reconcile_all_inner(None).await
    }

    /// Same as [`Self::reconcile_all`], but cancels pending HTTP fetches promptly when `shutdown`
    /// signals `true` without interrupting any in-progress SQLite transaction.
    pub async fn reconcile_all_cancellable(
        self: &Arc<Self>,
        shutdown: &mut tokio::sync::watch::Receiver<bool>,
    ) -> Result<()> {
        self.reconcile_all_inner(Some(shutdown)).await
    }

    async fn reconcile_all_inner(
        self: &Arc<Self>,
        mut shutdown: Option<&mut tokio::sync::watch::Receiver<bool>>,
    ) -> Result<()> {
        let eng_list = Arc::clone(self);
        let active: Vec<(String, String)> = tokio::task::spawn_blocking(move || -> Result<_> {
            let conn = eng_list.lock_conn()?;
            Ok(list_contracts_tx(&conn)?
                .into_iter()
                .filter(|c| !is_terminal(c.status))
                .map(|c| (c.id, c.batch_id))
                .collect())
        })
        .await
        .context("reconcile list panicked")??;

        let unique_batches: HashSet<&str> = active.iter().map(|(_, b)| b.as_str()).collect();
        let mut states: HashMap<String, FinanceBatchState> = HashMap::new();
        for bid in unique_batches {
            if let Some(ref rx) = shutdown {
                if *rx.borrow() {
                    return Ok(());
                }
            }
            let fetched = if let Some(ref mut rx) = shutdown {
                tokio::select! {
                    biased;
                    _ = rx.changed() => return Ok(()),
                    res = self.source.batch_state(bid) => res,
                }
            } else {
                self.source.batch_state(bid).await
            };
            match fetched {
                Ok(st) => {
                    states.insert(bid.to_string(), st);
                }
                Err(e) => {
                    tracing::warn!("reconcile fetch failed for batch {bid}: {e}");
                }
            }
        }
        if states.is_empty() {
            return Ok(());
        }
        let eng_apply = Arc::clone(self);
        tokio::task::spawn_blocking(move || {
            for (cid, bid) in active {
                if let Some(st) = states.get(&bid) {
                    if let Err(e) = eng_apply.apply_reconcile(&cid, st) {
                        tracing::warn!("reconcile {cid} failed: {e}");
                    }
                }
            }
        })
        .await
        .context("reconcile apply panicked")?;
        Ok(())
    }

    fn apply_reconcile(&self, id: &str, st: &FinanceBatchState) -> Result<(), FinanceError> {
        let auto_report: Option<(Contract, LedgerEntry, String)> = {
            let mut conn = self.lock_conn()?;
            let tx = conn
                .transaction_with_behavior(TransactionBehavior::Immediate)
                .map_err(|e| FinanceError::Internal(e.into()))?;
            let Some(mut c) = load_contract_tx(&tx, id)? else {
                return Ok(());
            };
            if is_terminal(c.status) {
                return Ok(());
            }
            let before_json =
                serde_json::to_string(&c).map_err(|e| FinanceError::Internal(e.into()))?;
            if !st.label.is_empty() && c.label.is_empty() {
                c.label = st.label.clone();
            }
            c.units_total = st.units_total.max(c.units_total);
            if c.kind != ContractKind::Installment {
                c.units_redeemed = st.units_redeemed.max(c.units_redeemed);
            }
            if let Some(ref cust) = st.custody {
                c.custody_holder = cust.holder.clone();
                c.custody_country = cust.country.clone();
            }

            let mut emitted_report = None;
            let mut bonus_wrote_rows = false;
            match c.kind {
                ContractKind::Escrow => {
                    // STRICT STATE MACHINE: ONLY `Locked` escrows can be accepted & released!
                    // Also verifies `zone.country` when configured.
                    if c.status == ContractStatus::Locked
                        && !c.zone.dealer_id.is_empty()
                        && st.holder() == c.zone.dealer_id
                        && (c.zone.country.is_empty()
                            || st.country().eq_ignore_ascii_case(&c.zone.country))
                    {
                        c.status = ContractStatus::Accepted;
                        c.accepted_at = Utc::now().timestamp();
                        if c.auto_release {
                            let entry = release_escrow_tx(
                                &tx,
                                &mut c,
                                Note {
                                    text: "авто-выплата: приёмка подтверждена custody-чекпоинтом учётного контура".into(),
                                    key: "note.releaseAuto".into(),
                                    args: vec![],
                                },
                            )?;
                            let root = current_root_tx(&tx)?;
                            emitted_report = Some((c.clone(), entry, root));
                        }
                    }
                }
                ContractKind::Installment => {
                    reconcile_installment_in_place(&mut c, st)?;
                }
                ContractKind::Bonus => {
                    bonus_wrote_rows = reconcile_bonus_tx(&tx, &mut c, st)?;
                }
            }

            let after_json =
                serde_json::to_string(&c).map_err(|e| FinanceError::Internal(e.into()))?;
            if after_json != before_json || bonus_wrote_rows || emitted_report.is_some() {
                save_contract_tx(&tx, &c)?;
                tx.commit().map_err(|e| FinanceError::Internal(e.into()))?;
            }
            emitted_report
        };

        if let Some((contract, entry, root)) = auto_report {
            if let Err(e) = self.write_report(&contract, &[entry], "escrow-release", &root) {
                tracing::error!("escrow {} auto-release report error: {e}", contract.id);
            }
        }
        Ok(())
    }

    pub fn checkpoint_fix(&self, kind: &str) -> Result<Checkpoint, FinanceError> {
        let mut conn = self.lock_conn()?;
        let tx = conn
            .transaction_with_behavior(TransactionBehavior::Immediate)
            .map_err(|e| FinanceError::Internal(e.into()))?;
        let root = current_root_tx(&tx)?;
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
        tx.commit().map_err(|e| FinanceError::Internal(e.into()))?;
        Ok(cp)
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
        compute_balances_tx(&conn)
    }

    /// Atomic single-transaction snapshot of the full contour state (prevents torn reads
    /// between contracts, balances, checkpoints, ledger tail, and ledger root).
    pub fn state_snapshot(&self, tail_limit: usize) -> Result<StateSnapshot, FinanceError> {
        let mut conn = self.lock_conn()?;
        let tx = conn
            .transaction_with_behavior(TransactionBehavior::Deferred)
            .map_err(|e| FinanceError::Internal(e.into()))?;
        let contracts = list_contracts_tx(&tx)?;
        let balances = compute_balances_tx(&tx)?;
        let ledger_root = current_root_tx(&tx)?;
        let checkpoints = list_checkpoints_tx(&tx)?;
        let ledger_tail = entries_tail_tx(&tx, tail_limit)?;
        Ok(StateSnapshot {
            contracts,
            balances,
            ledger_root,
            checkpoints,
            ledger_tail,
        })
    }

    /// Atomic single-transaction snapshot of one contract plus its entries and current root.
    pub fn contract_snapshot(&self, id: &str) -> Result<Option<ContractSnapshot>, FinanceError> {
        let mut conn = self.lock_conn()?;
        let tx = conn
            .transaction_with_behavior(TransactionBehavior::Deferred)
            .map_err(|e| FinanceError::Internal(e.into()))?;
        let Some(contract) = load_contract_tx(&tx, id)? else {
            return Ok(None);
        };
        let entries = entries_by_ref_tx(&tx, id)?;
        let ledger_root = current_root_tx(&tx)?;
        Ok(Some(ContractSnapshot {
            contract,
            entries,
            ledger_root,
        }))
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

    /// Writes CSV first (sanitized against formula injection) and JSON second, both atomically
    /// with `0o600` permissions, using `seq` in the filename so same-second payouts never collide.
    fn write_report(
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

        // 1. CSV (UTF-8 BOM + ';' delimiter for Excel/LibreOffice, formula-injection sanitized,
        //    including metadata summary row matching Go settlement report parity)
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

        Ok(rep)
    }

    pub fn reports_list(&self) -> Vec<ReportListItem> {
        let Ok(entries) = fs::read_dir(&self.reports_dir) else {
            return Vec::new();
        };
        let mut out = Vec::new();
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
            out.push(ReportListItem {
                report_id: rep.report_id,
                contract: rep.contract_id,
                kind: rep.kind,
                total: rep.total,
                total_major: format_major_comma(rep.total),
                currency: rep.currency,
                json: format!("/reports/{stem}.json"),
                csv: format!("/reports/{stem}.csv"),
            });
        }
        out.sort_by(|a, b| b.report_id.cmp(&a.report_id));
        out
    }

    fn lock_conn(&self) -> Result<std::sync::MutexGuard<'_, Connection>, FinanceError> {
        self.conn
            .lock()
            .map_err(|_| FinanceError::Internal(anyhow::anyhow!("sqlite mutex poisoned")))
    }
}

fn is_terminal(s: ContractStatus) -> bool {
    matches!(
        s,
        ContractStatus::Released
            | ContractStatus::Cancelled
            | ContractStatus::Completed
            | ContractStatus::Closed
    )
}

fn release_escrow_tx(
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
    let balances = compute_balances_tx(tx)?;
    let key = format!("{}|{}", c.account_escrow(), c.currency);
    let bal = balances.get(&key).copied().unwrap_or(Money::ZERO);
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
    save_contract_tx(tx, c)?;
    Ok(entry)
}

fn reconcile_installment_in_place(
    c: &mut Contract,
    st: &FinanceBatchState,
) -> Result<(), FinanceError> {
    if c.status != ContractStatus::Active {
        return Ok(());
    }
    // Count only non-grey redemptions matching the contract's authorized country (if specified).
    // Always filter out custody_mismatch/custody_critical flags when per-unit redemptions are
    // present, and NEVER fall back to unverified units_redeemed when a country filter is set.
    let eligible_redeemed = if !st.redemptions.is_empty() {
        let unique_ids: HashSet<&str> = st
            .redemptions
            .iter()
            .filter(|r| {
                let country_ok = c.zone.country.is_empty()
                    || r.country.trim().eq_ignore_ascii_case(&c.zone.country);
                let grey = r
                    .risk_flags
                    .iter()
                    .any(|f| f == "custody_mismatch" || f == "custody_critical");
                country_ok && !grey
            })
            .map(|r| r.unit_id.as_str())
            .collect();
        unique_ids.len()
    } else if c.zone.country.is_empty() {
        st.units_redeemed
    } else {
        0
    };
    c.units_redeemed = c.units_redeemed.max(eligible_redeemed);

    let pcts: Vec<u8> = c.tranches.iter().map(|t| t.pay_pct).collect();
    let amounts = split_by_percents(c.sum, &pcts).map_err(|e| FinanceError::Internal(e.into()))?;
    let share = share_pct(c.units_redeemed, c.units_total);
    let now = Utc::now().timestamp();
    let due = c.due_date_ts();
    let term_due = due > 0 && now >= due;

    for (i, tr) in c.tranches.iter_mut().enumerate() {
        if tr.status != TrancheStatus::Pending {
            continue;
        }
        if tr.redeem_pct > 0 && share >= tr.redeem_pct {
            tr.status = TrancheStatus::Payable;
            tr.amount = amounts[i];
            tr.note = format!("порог {}% выбытия достигнут (факт {share}%)", tr.redeem_pct);
            tr.note_key = "tranche.threshold".into();
            tr.note_args = vec![tr.redeem_pct.to_string(), share.to_string()];
        } else if tr.redeem_pct == 0 && term_due {
            // FIXED: term tranche triggers ONLY when contract term expires (never after 24h!).
            tr.status = TrancheStatus::Payable;
            tr.amount = amounts[i];
            tr.note = "по сроку договора".into();
            tr.note_key = "tranche.term".into();
            tr.note_args = vec![];
        } else if term_due {
            tr.status = TrancheStatus::Payable;
            tr.amount = amounts[i];
            tr.note = "наступил срок договора — плановая выплата".into();
            tr.note_key = "tranche.due".into();
            tr.note_args = vec![];
        }
    }
    Ok(())
}

fn reconcile_bonus_tx(
    tx: &Transaction<'_>,
    c: &mut Contract,
    st: &FinanceBatchState,
) -> Result<bool, FinanceError> {
    if c.status != ContractStatus::Active || c.units_total == 0 {
        return Ok(false);
    }
    let units_total_i128 = i128::try_from(c.units_total)
        .map_err(|_| FinanceError::Internal(anyhow::anyhow!("units_total overflow")))?;
    let pool_i128 = i128::from(c.pool.minor());
    if pool_i128 <= 0 {
        return Ok(false);
    }

    let allowed: HashSet<&str> = c
        .allowed_countries
        .iter()
        .map(CountryCode::as_str)
        .collect();

    let mut eligible_count: i64 = tx
        .query_row(
            "SELECT COUNT(*) FROM processed_redemptions WHERE contract_id = ?1 AND eligible = 1",
            params![&c.id],
            |r| r.get(0),
        )
        .map_err(|e| FinanceError::Internal(e.into()))?;

    let mut wrote_any = false;
    for r in &st.redemptions {
        // Deduplicate strictly by (contract_id, unit_id) in SQLite — immune to ordering shifts!
        let seen: Option<i64> = tx
            .query_row(
                "SELECT 1 FROM processed_redemptions WHERE contract_id = ?1 AND unit_id = ?2",
                params![&c.id, &r.unit_id],
                |row| row.get(0),
            )
            .optional()
            .map_err(|e| FinanceError::Internal(e.into()))?;
        if seen.is_some() {
            continue;
        }

        let has_grey_flag = r
            .risk_flags
            .iter()
            .any(|f| f == "custody_mismatch" || f == "custody_critical");
        let country_upper = r.country.trim().to_ascii_uppercase();
        let country_ok = allowed.contains(country_upper.as_str()) && !has_grey_flag;

        if country_ok {
            // Exact cumulative floor (Bresenham) allocation so 100% compliant sell-through
            // distributes the entire pool down to the last cent with zero stranded remainders.
            let prev_k = i128::from(eligible_count);
            let next_k = prev_k + 1;
            let cum_prev = (pool_i128 * prev_k) / units_total_i128;
            let cum_next = (pool_i128 * next_k) / units_total_i128;
            let already = c
                .accrued_money
                .checked_add(c.paid_money)
                .map_err(|e| FinanceError::Internal(e.into()))?;
            let remaining = (c.pool.minor() - already.minor()).max(0);
            let delta = (cum_next - cum_prev).max(0).min(i128::from(remaining)) as i64;
            if delta > 0 {
                let delta_m = Money(delta);
                // Debit `bonus:accrued:<chain>` (+X), Credit `bonus:pool:<id>` (-X).
                // Later `payout_bonus` debits `settlement:bank` (+X) and credits `bonus:accrued:<chain>` (-X) -> 0!
                post_entry_tx(
                    tx,
                    &c.account_accrued(),
                    &c.account_pool(),
                    delta_m,
                    &c.currency,
                    ENTRY_BONUS_ACCRUAL,
                    &format!("{}/{}", c.id, r.unit_id),
                    Note {
                        text: format!(
                            "погашение в разрешённой зоне ({}), custody: {}",
                            country_upper, r.holder
                        ),
                        key: "note.bonusAccrual".into(),
                        args: vec![country_upper, r.holder.clone()],
                    },
                )?;
                c.accrued_money = c
                    .accrued_money
                    .checked_add(delta_m)
                    .map_err(|e| FinanceError::Internal(e.into()))?;
            }
            eligible_count += 1;
        } else {
            let prev_b = i128::try_from(c.blocked_units).unwrap_or(0);
            let next_b = prev_b + 1;
            let b_delta = (((pool_i128 * next_b) / units_total_i128)
                - ((pool_i128 * prev_b) / units_total_i128))
                .max(0) as i64;
            c.blocked_units = c.blocked_units.saturating_add(1);
            if b_delta > 0 {
                c.blocked_money = c
                    .blocked_money
                    .checked_add(Money(b_delta))
                    .map_err(|e| FinanceError::Internal(e.into()))?;
            }
        }

        tx.execute(
            "INSERT INTO processed_redemptions (contract_id, unit_id, eligible) VALUES (?1, ?2, ?3)",
            params![&c.id, &r.unit_id, if country_ok { 1i64 } else { 0i64 }],
        )
        .map_err(|e| FinanceError::Internal(e.into()))?;
        wrote_any = true;
    }
    Ok(wrote_any)
}

fn next_contract_id(tx: &Transaction<'_>, kind: ContractKind) -> Result<String, FinanceError> {
    let cur: i64 = tx
        .query_row(
            "SELECT value FROM meta WHERE key = 'contract_seq'",
            [],
            |r| {
                let s: String = r.get(0)?;
                Ok(s.parse::<i64>().unwrap_or(0))
            },
        )
        .optional()
        .map_err(|e| FinanceError::Internal(e.into()))?
        .unwrap_or(0);
    let next = cur + 1;
    tx.execute(
        "INSERT INTO meta (key, value) VALUES ('contract_seq', ?1)
         ON CONFLICT(key) DO UPDATE SET value = excluded.value",
        params![next.to_string()],
    )
    .map_err(|e| FinanceError::Internal(e.into()))?;
    Ok(format!("{}-{next:04}", kind.prefix()))
}

fn save_contract_tx(tx: &Transaction<'_>, c: &Contract) -> Result<(), FinanceError> {
    let raw = serde_json::to_string(c).map_err(|e| FinanceError::Internal(e.into()))?;
    tx.execute(
        "INSERT INTO contracts (id, kind, batch_id, json, created_at)
         VALUES (?1, ?2, ?3, ?4, ?5)
         ON CONFLICT(id) DO UPDATE SET json = excluded.json",
        params![&c.id, c.kind.as_str(), &c.batch_id, raw, c.created_at],
    )
    .map_err(|e| FinanceError::Internal(e.into()))?;
    Ok(())
}

fn load_contract_tx(conn: &Connection, id: &str) -> Result<Option<Contract>, FinanceError> {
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

fn list_contracts_tx(conn: &Connection) -> Result<Vec<Contract>, FinanceError> {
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

fn entries_tail_tx(conn: &Connection, n: usize) -> Result<Vec<LedgerEntry>, FinanceError> {
    let mut stmt = conn
        .prepare(
            "SELECT seq, ts, kind, debit, credit, amount, currency, ref, note, note_key, note_args_json
             FROM ledger_entries ORDER BY seq DESC LIMIT ?1",
        )
        .map_err(|e| FinanceError::Internal(e.into()))?;
    let rows = stmt
        .query_map(params![n as i64], row_to_entry)
        .map_err(|e| FinanceError::Internal(e.into()))?;
    let mut out = Vec::new();
    for r in rows {
        out.push(r.map_err(|e| FinanceError::Internal(e.into()))?);
    }
    out.reverse();
    Ok(out)
}

fn entries_by_ref_tx(conn: &Connection, r: &str) -> Result<Vec<LedgerEntry>, FinanceError> {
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
        .query_map(params![r, format!("{escaped}/%")], row_to_entry)
        .map_err(|e| FinanceError::Internal(e.into()))?;
    let mut out = Vec::new();
    for row in rows {
        out.push(row.map_err(|e| FinanceError::Internal(e.into()))?);
    }
    Ok(out)
}

fn list_checkpoints_tx(conn: &Connection) -> Result<Vec<Checkpoint>, FinanceError> {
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

/// Canonical language-independent hash link:
/// `SHA-256("geocoin:finance:ledger:v1" || prev_32B || seq_be || ts_be || lp(kind) || lp(debit) || lp(credit) || lp(currency) || lp(ref) || amount_be)`
fn hash_entry(prev: &[u8; 32], e: &LedgerEntry) -> [u8; 32] {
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

fn current_root_bytes_tx(conn: &Connection) -> Result<[u8; 32], FinanceError> {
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

fn current_root_tx(conn: &Connection) -> Result<String, FinanceError> {
    Ok(hex::encode(current_root_bytes_tx(conn)?))
}

#[allow(clippy::too_many_arguments)]
fn post_entry_tx(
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

    // Pre-check cumulative running balances for both affected accounts so inserting this entry
    // can NEVER overflow `compute_balances_tx` or brick `verify_ledger_integrity` on restart.
    {
        let mut stmt = tx
            .prepare(
                "SELECT debit, credit, amount FROM ledger_entries
                 WHERE currency = ?1 AND (debit IN (?2, ?3) OR credit IN (?2, ?3))",
            )
            .map_err(|e| FinanceError::Internal(e.into()))?;
        let mut debit_bal = Money::ZERO;
        let mut credit_bal = Money::ZERO;
        let rows = stmt
            .query_map(params![currency.as_str(), debit, credit], |r| {
                Ok((
                    r.get::<_, String>(0)?,
                    r.get::<_, String>(1)?,
                    r.get::<_, i64>(2)?,
                ))
            })
            .map_err(|e| FinanceError::Internal(e.into()))?;
        for row in rows {
            let (d, c, amt) = row.map_err(|e| FinanceError::Internal(e.into()))?;
            let m = Money(amt);
            if d == debit {
                debit_bal = debit_bal
                    .checked_add(m)
                    .map_err(|e| FinanceError::Internal(e.into()))?;
            } else if c == debit {
                debit_bal = debit_bal
                    .checked_sub(m)
                    .map_err(|e| FinanceError::Internal(e.into()))?;
            }
            if d == credit {
                credit_bal = credit_bal
                    .checked_add(m)
                    .map_err(|e| FinanceError::Internal(e.into()))?;
            } else if c == credit {
                credit_bal = credit_bal
                    .checked_sub(m)
                    .map_err(|e| FinanceError::Internal(e.into()))?;
            }
        }
        if debit_bal.checked_add(amount).is_err() || credit_bal.checked_sub(amount).is_err() {
            return Err(FinanceError::Validation(
                "account balance would exceed ledger limit".into(),
            ));
        }
    }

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

    Ok(entry)
}

fn compute_balances_tx(conn: &Connection) -> Result<BTreeMap<String, Money>, FinanceError> {
    let mut stmt = conn
        .prepare("SELECT debit, credit, amount, currency FROM ledger_entries ORDER BY seq ASC")
        .map_err(|e| FinanceError::Internal(e.into()))?;
    let rows = stmt
        .query_map([], |r| {
            Ok((
                r.get::<_, String>(0)?,
                r.get::<_, String>(1)?,
                r.get::<_, i64>(2)?,
                r.get::<_, String>(3)?,
            ))
        })
        .map_err(|e| FinanceError::Internal(e.into()))?;
    let mut bal: BTreeMap<String, Money> = BTreeMap::new();
    for r in rows {
        let (debit, credit, amt, ccy) = r.map_err(|e| FinanceError::Internal(e.into()))?;
        let m = Money(amt);
        let dk = format!("{debit}|{ccy}");
        let ck = format!("{credit}|{ccy}");
        let dv = bal
            .get(&dk)
            .copied()
            .unwrap_or(Money::ZERO)
            .checked_add(m)
            .map_err(|e| FinanceError::Internal(e.into()))?;
        bal.insert(dk, dv);
        let cv = bal
            .get(&ck)
            .copied()
            .unwrap_or(Money::ZERO)
            .checked_sub(m)
            .map_err(|e| FinanceError::Internal(e.into()))?;
        bal.insert(ck, cv);
    }
    Ok(bal)
}

/// Strictly verifies every single ledger entry's invariants & hash link, every stored checkpoint
/// root & monotonicity, AND per-currency double-entry zero-sum balances on startup — fails loudly
/// if the SQLite ledger was tampered with!
fn verify_ledger_integrity(conn: &Connection) -> Result<()> {
    let mut stmt = conn.prepare(
        "SELECT seq, ts, kind, debit, credit, amount, currency, ref, note, note_key, note_args_json, entry_hash
         FROM ledger_entries ORDER BY seq ASC",
    )?;
    let mut chain = [0u8; 32];
    let mut roots_by_count: HashMap<usize, String> = HashMap::new();
    roots_by_count.insert(0, hex::encode(chain));

    let rows = stmt.query_map([], |r| {
        let raw_ccy: String = r.get(6)?;
        let entry = row_to_entry_strict(r)?;
        let stored_hash: String = r.get(11)?;
        Ok((entry, raw_ccy, stored_hash))
    })?;
    let mut total_entries: usize = 0;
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
        total_entries = expected_seq as usize;
        roots_by_count.insert(total_entries, computed);
    }

    // Verify double-entry zero-sum invariant per currency across all accounts.
    let balances = compute_balances_tx(conn)
        .map_err(|e| anyhow::anyhow!("compute balances during integrity check: {e}"))?;
    let mut sum_by_ccy: HashMap<&str, i128> = HashMap::new();
    for (key, bal) in &balances {
        let Some((_, ccy)) = key.rsplit_once('|') else {
            bail!("malformed balance key {key:?}");
        };
        *sum_by_ccy.entry(ccy).or_insert(0) += i128::from(bal.minor());
    }
    for (ccy, sum) in sum_by_ccy {
        if sum != 0 {
            bail!("double-entry imbalance for currency {ccy}: net sum = {sum}");
        }
    }

    let mut cp_stmt =
        conn.prepare("SELECT height, root, entries FROM checkpoints ORDER BY height ASC")?;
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
    let note_args: Vec<String> = serde_json::from_str(&args_str).unwrap_or_default();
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

fn row_to_entry(r: &rusqlite::Row<'_>) -> rusqlite::Result<LedgerEntry> {
    row_to_entry_strict(r)
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used)]
mod tests {
    use super::*;
    use crate::source::DemoSource;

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
                pool: Money(240_000), // 2400 EUR / 240 units = 10 EUR (1000 minor) per unit
                manufacturer: "Cantabria Labs SL".into(),
                chain_id: "farmacias-madrid".into(),
                chain_name: "Farmacias Madrid".into(),
                allowed_countries: vec![CountryCode::parse("ES").unwrap()],
            })
            .expect("create bonus");

        // 10 valid ES redemptions + 5 grey MA redemptions (same second!)
        ds.demo_redeem("DEMO-LOT-0001", 10, "ES").expect("es");
        ds.demo_redeem("DEMO-LOT-0001", 5, "MA").expect("ma");

        eng.reconcile_all().await.expect("reconcile 1");
        // Reconciling a second time MUST NOT duplicate accruals!
        eng.reconcile_all().await.expect("reconcile 2");

        let c = eng.get_contract(&bon.id).unwrap().unwrap();
        assert_eq!(c.accrued_money, Money(10_000)); // 10 * 1000
        assert_eq!(c.blocked_units, 5);
        assert_eq!(c.blocked_money, Money(5_000));

        // Check balances BEFORE payout: bonus:accrued = +10000, bonus:pool = -10000
        let bal_pre = eng.balances().unwrap();
        assert_eq!(bal_pre["bonus:accrued:farmacias-madrid|EUR"], Money(10_000));
        assert_eq!(
            bal_pre[&format!("bonus:pool:{}|EUR", bon.id)],
            Money(-10_000)
        );

        // Payout bonus
        eng.payout_bonus(&bon.id).expect("payout");

        // Check balances AFTER payout: bonus:accrued MUST BE EXACTLY ZERO! (CR-11 fixed)
        let bal_post = eng.balances().unwrap();
        assert_eq!(bal_post["bonus:accrued:farmacias-madrid|EUR"], Money(0));
        assert_eq!(bal_post["settlement:bank|EUR"], Money(10_000));
        assert_eq!(
            bal_post[&format!("bonus:pool:{}|EUR", bon.id)],
            Money(-10_000)
        );
        // Double-entry invariant: sum of ALL balances == 0
        let total_sum: i64 = bal_post.values().map(|m| m.minor()).sum();
        assert_eq!(total_sum, 0);

        // Reopen DB (simulating process restart): second payout MUST fail! (CR-12 fixed)
        drop(eng);
        let eng2 = FinanceEngine::open(Some(&db), rep, demo).expect("reopen verified");
        assert!(eng2.payout_bonus(&bon.id).is_err());
    }

    #[tokio::test]
    async fn escrow_cannot_auto_release_from_draft_and_prevents_double_release_after_restart() {
        let tmp = tempfile::tempdir().expect("tmp");
        let db = tmp.path().join("escrow.sqlite");
        let rep = tmp.path().join("reports");
        let demo = Arc::new(BatchSource::Demo(DemoSource::new()));
        let ds = demo.as_demo().expect("demo");
        // Batch already transferred to dist-madrid BEFORE escrow creation!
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

        // Reconcile while Draft MUST NOT auto-accept or auto-release! (HI-08 fixed)
        eng.reconcile_all().await.expect("reconcile draft");
        assert_eq!(
            eng.get_contract(&esc.id).unwrap().unwrap().status,
            ContractStatus::Draft
        );

        // Lock deposit, then reconcile -> auto-accepts and auto-releases cleanly!
        eng.lock_escrow(&esc.id).expect("lock");
        eng.reconcile_all().await.expect("reconcile locked");
        assert_eq!(
            eng.get_contract(&esc.id).unwrap().unwrap().status,
            ContractStatus::Released
        );

        // Restart DB -> manual release MUST fail (no double payout!)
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
        // Tamper with amount in SQLite directly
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
    async fn close_bonus_rejects_unpaid_accrued_and_ledger_rejects_currency_tamper() {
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
            // Deduplicated allowed_countries
            assert_eq!(bon.allowed_countries.len(), 1);
            demo.as_demo()
                .unwrap()
                .demo_redeem("DEMO-LOT-0001", 5, "ES")
                .expect("redeem");
            eng.reconcile_all().await.expect("reconcile");
            // Closing while accrued_money > 0 MUST fail!
            assert!(eng.close_bonus(&bon.id).is_err());
            eng.payout_bonus(&bon.id).expect("payout");
            // After payout (accrued_money == 0), close succeeds cleanly
            assert_eq!(
                eng.close_bonus(&bon.id).expect("close").status,
                ContractStatus::Closed
            );
        }
        // Tamper currency column from "EUR" -> "INVALID" (must NOT be silently coerced to EUR!)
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
        // DEMO-LOT-0001 has 240 units: 100 ES + 40 MA = 140 total (>50%), but only 100/240 (41%) ES!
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

        // Add 20 more ES -> 120/240 = 50% ES -> tranche 0 unlocks!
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
            // 100 escrows of MAX_MONEY_MINOR reach exact limit 10^17 on dist:Dist|EUR.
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
            // The 101st lock MUST fail validation before insert instead of bricking the ledger!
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
            // Ledger & balances must still be completely healthy
            assert!(eng.balances().is_ok());
        }
        // Reopening DB must pass verify_ledger_integrity cleanly!
        assert!(FinanceEngine::open(Some(&db), rep, demo).is_ok());
    }

    #[tokio::test]
    async fn bonus_exact_cumulative_allocation_and_small_pool_grey_blocking() {
        let tmp = tempfile::tempdir().expect("tmp");
        let rep = tmp.path().join("reports");

        // 1. Indivisible pool: 100_000 minor / 240 units -> 100% ES sell-through must accrue ALL 100_000!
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

        // 2. Small pool < units_total (200 minor / 240 units): grey-export MA units MUST still be blocked!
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
        assert_eq!(c2.accrued_money, Money(10)); // floor(200 * 12 / 240) = 10
        assert_eq!(c2.blocked_units, 6);
        assert_eq!(c2.blocked_money, Money(5)); // floor(200 * 6 / 240) = 5
    }
}
