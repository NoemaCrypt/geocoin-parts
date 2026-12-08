//! Domain models for the GeoCoin Parts financial contour.

use geocoin_parts_core::{CountryCode, Currency, Money};
use serde::{Deserialize, Serialize};

pub const ACC_SETTLEMENT: &str = "settlement:bank";

pub const ENTRY_ESCROW_LOCK: &str = "ESCROW_DEPOSIT_LOCK";
pub const ENTRY_ESCROW_RELEASE: &str = "ESCROW_RELEASE";
pub const ENTRY_ESCROW_CANCEL: &str = "ESCROW_CANCEL";
pub const ENTRY_TRANCHE_PAYOUT: &str = "TRANCHE_PAYOUT";
pub const ENTRY_BONUS_ACCRUAL: &str = "BONUS_ACCRUAL";
pub const ENTRY_BONUS_PAYOUT: &str = "BONUS_PAYOUT";

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ContractKind {
    Escrow,
    Installment,
    Bonus,
}

impl ContractKind {
    #[must_use]
    pub const fn prefix(self) -> &'static str {
        match self {
            Self::Escrow => "ESC",
            Self::Installment => "INS",
            Self::Bonus => "BON",
        }
    }

    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Escrow => "escrow",
            Self::Installment => "installment",
            Self::Bonus => "bonus",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ContractStatus {
    Draft,
    Locked,
    Active,
    Accepted,
    Released,
    Cancelled,
    Completed,
    Closed,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum TrancheStatus {
    Pending,
    Payable,
    Settled,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Tranche {
    pub redeem_pct: u8,
    pub pay_pct: u8,
    pub status: TrancheStatus,
    pub amount: Money,
    #[serde(default, skip_serializing_if = "is_zero_i64")]
    pub paid_at: i64,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub note: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub note_key: String,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub note_args: Vec<String>,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct Zone {
    pub dealer_id: String,
    #[serde(default)]
    pub name: String,
    #[serde(default)]
    pub country: String,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Contract {
    pub id: String,
    pub kind: ContractKind,
    pub batch_id: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub label: String,
    pub currency: Currency,
    pub sum: Money,
    pub manufacturer: String,
    pub distributor: String,
    #[serde(default)]
    pub zone: Zone,
    #[serde(default)]
    pub auto_release: bool,
    #[serde(default, skip_serializing_if = "is_zero_u32")]
    pub term_days: u32,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub tranches: Vec<Tranche>,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub chain_id: String,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub allowed_countries: Vec<CountryCode>,
    #[serde(default, skip_serializing_if = "is_zero_money")]
    pub pool: Money,
    pub status: ContractStatus,
    pub created_at: i64,

    // Runtime fields updated during reconciliation
    #[serde(default, skip_serializing_if = "is_zero_usize")]
    pub units_total: usize,
    #[serde(default, skip_serializing_if = "is_zero_usize")]
    pub units_redeemed: usize,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub custody_holder: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub custody_country: String,
    #[serde(default, skip_serializing_if = "is_zero_i64")]
    pub accepted_at: i64,
    #[serde(default, skip_serializing_if = "is_zero_i64")]
    pub released_at: i64,
    #[serde(default, skip_serializing_if = "is_zero_usize")]
    pub blocked_units: usize,
    #[serde(default, skip_serializing_if = "is_zero_money")]
    pub blocked_money: Money,
    #[serde(default, skip_serializing_if = "is_zero_money")]
    pub accrued_money: Money,
    #[serde(default, skip_serializing_if = "is_zero_money")]
    pub paid_money: Money,
    #[serde(default, skip_serializing_if = "is_zero_i64")]
    pub due_at: i64,
}

impl Contract {
    #[must_use]
    pub fn account_dist(&self) -> String {
        format!("dist:{}", self.distributor)
    }

    #[must_use]
    pub fn account_mfr(&self) -> String {
        format!("mfr:{}", self.manufacturer)
    }

    #[must_use]
    pub fn account_escrow(&self) -> String {
        format!("escrow:{}", self.id)
    }

    #[must_use]
    pub fn account_pool(&self) -> String {
        format!("bonus:pool:{}", self.id)
    }

    #[must_use]
    pub fn account_accrued(&self) -> String {
        format!("bonus:accrued:{}", self.chain_id)
    }

    #[must_use]
    pub fn bonus_per_unit(&self) -> Money {
        let Ok(units_i64) = i64::try_from(self.units_total) else {
            return Money::ZERO;
        };
        if units_i64 <= 0 {
            return Money::ZERO;
        }
        Money(self.pool.minor() / units_i64)
    }

    #[must_use]
    pub fn due_date_ts(&self) -> i64 {
        if self.term_days == 0 {
            return 0;
        }
        self.created_at
            .saturating_add(i64::from(self.term_days).saturating_mul(86_400))
    }
}

#[derive(Clone, Debug, Default)]
pub struct Note {
    pub text: String,
    pub key: String,
    pub args: Vec<String>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct LedgerEntry {
    pub seq: i64,
    pub ts: i64,
    pub kind: String,
    pub debit: String,
    pub credit: String,
    pub amount: Money,
    pub currency: Currency,
    pub r#ref: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub note: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub note_key: String,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub note_args: Vec<String>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Checkpoint {
    pub height: i64,
    pub root: String,
    pub ts: i64,
    pub entries: usize,
    pub kind: String,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct ReportLine {
    pub seq: i64,
    pub ts: i64,
    pub kind: String,
    pub debit: String,
    pub credit: String,
    pub amount: Money,
    pub currency: String,
    pub r#ref: String,
    pub reason: String,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct SettlementReport {
    pub report_id: String,
    pub generated_at: i64,
    #[serde(default)]
    pub ts: i64,
    pub contract_id: String,
    pub batch_id: String,
    pub kind: String,
    pub currency: String,
    pub total: Money,
    pub ledger_root: String,
    pub lines: Vec<ReportLine>,
}

#[derive(Clone, Debug)]
pub struct StateSnapshot {
    pub contracts: Vec<Contract>,
    pub balances: std::collections::BTreeMap<String, Money>,
    pub ledger_root: String,
    pub checkpoints: Vec<Checkpoint>,
    pub ledger_tail: Vec<LedgerEntry>,
}

#[derive(Clone, Debug)]
pub struct ContractSnapshot {
    pub contract: Contract,
    pub entries: Vec<LedgerEntry>,
    pub ledger_root: String,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct ReportListItem {
    pub report_id: String,
    pub contract: String,
    pub kind: String,
    pub total: Money,
    pub total_major: String,
    pub currency: String,
    pub json: String,
    pub csv: String,
}

fn is_zero_i64(v: &i64) -> bool {
    *v == 0
}
fn is_zero_u32(v: &u32) -> bool {
    *v == 0
}
fn is_zero_usize(v: &usize) -> bool {
    *v == 0
}
fn is_zero_money(v: &Money) -> bool {
    v.0 == 0
}
