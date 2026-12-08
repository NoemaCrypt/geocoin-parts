//! Shared cross-service DTOs (provisioning, labelgen, backend, finance).

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};

use crate::crypto::Hash32;

/// Metadata stored in `batch.json`.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct BatchMeta {
    pub schema_id: String,
    pub schema_version: u32,
    pub batch_id: Hash32,
    pub label: String,
    pub units: usize,
    pub batch_root: Hash32,
    pub leaf_domain: String,
    pub node_domain: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub item: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub issue_address: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub recipient_name: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub recipient_address: String,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ScanSource {
    Public,
    Dealer,
}

impl ScanSource {
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Public => "public",
            Self::Dealer => "dealer",
        }
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct ScanRecord {
    pub unit_id: Hash32,
    pub ts: i64,
    pub lat: f64,
    pub lon: f64,
    pub source: ScanSource,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct DealerZone {
    pub dealer_id: String,
    pub country: String,
    pub name: String,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub names: BTreeMap<String, String>,
    pub lat: f64,
    pub lon: f64,
    pub radius_km: f64,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct CustodyEvent {
    pub from: String,
    pub to: String,
    pub zone: DealerZone,
    pub ts: i64,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub label: String,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct BatchCustody {
    pub holder: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub zone: Option<DealerZone>,
    #[serde(default)]
    pub history: Vec<CustodyEvent>,
    pub last_change_ts: i64,
}

/// Redemption entry exported by `GET /api/batch/{id}/finance` and consumed by `finance`.
/// Captures custody holder/country and risk flags **at redemption time**.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct FinanceRedemption {
    pub unit_id: String,
    pub ts: i64,
    pub holder: String,
    pub country: String,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub risk_flags: Vec<String>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct FinanceCustody {
    pub holder: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub zone: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub zone_name: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub country: String,
    #[serde(default)]
    pub since_ts: i64,
}

/// Canonical payload returned by `GET /api/batch/{id}/finance`.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct FinanceBatchState {
    #[serde(default)]
    pub ok: bool,
    pub batch_id: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub label: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub item: String,
    pub units_total: usize,
    pub units_redeemed: usize,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub custody: Option<FinanceCustody>,
    #[serde(default)]
    pub redemptions: Vec<FinanceRedemption>,
}

impl FinanceBatchState {
    #[must_use]
    pub fn holder(&self) -> &str {
        self.custody.as_ref().map_or("", |c| c.holder.as_str())
    }

    #[must_use]
    pub fn country(&self) -> &str {
        self.custody.as_ref().map_or("", |c| c.country.as_str())
    }
}
