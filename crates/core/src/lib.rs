//! Shared domain types, cryptographic primitives, exact integer money,
//! WGS84 geodesic risk engine, shared cross-service DTOs, and security helpers
//! for GeoCoin Parts.

pub mod crypto;
pub mod dto;
pub mod money;
pub mod risk;
pub mod security;

pub use crypto::{
    BASE58_ALPHABET, BATCH_DOMAIN, CLAIM_DOMAIN, Hash32, canonicalize_claim_code, compute_batch_id,
    compute_claim_hash, encode_claim_code, verify_claim_hash,
};
pub use dto::{
    BatchCustody, BatchMeta, CustodyEvent, DealerZone, FinanceBatchState, FinanceCustody,
    FinanceRedemption, ScanRecord, ScanSource,
};
pub use money::{
    CountryCode, Currency, DEFAULT_CURRENCY, MAX_MONEY_MINOR, Money, MoneyError,
    format_major_comma, format_money, parse_major_decimal, share_pct, split_by_percents,
};
pub use risk::{
    Coords, MAX_CIVIL_SPEED_KMH, RED_SCANS_24H, RiskVerdict, YELLOW_SCANS_24H, distance_km,
    evaluate, great_circle_km, norm_lon,
};
pub use security::{
    atomic_write_file, sanitize_csv_cell, validate_batch_id_param, validate_batch_label,
    validate_party_name, validate_report_filename,
};
