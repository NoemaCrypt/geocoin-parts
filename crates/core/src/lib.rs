//! Shared domain types, cryptographic primitives, exact integer money,
//! WGS84 geodesic risk engine, shared cross-service DTOs, and security helpers
//! for GeoCoin Parts.

pub mod crypto;
pub mod dto;
pub mod money;
pub mod risk;
pub mod security;
#[cfg(feature = "server")]
pub mod server;

pub use crypto::{
    BASE58_ALPHABET, BATCH_DOMAIN, CLAIM_DOMAIN, CryptoError, Hash32, canonicalize_claim_code,
    compute_batch_id, compute_claim_hash, encode_claim_code, validate_claim_code,
    verify_claim_hash,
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
    Coords, GeoError, MAX_CIVIL_SPEED_KMH, MAX_RADIUS_KM, RED_SCANS_24H, RiskVerdict,
    YELLOW_SCANS_24H, distance_km, evaluate, great_circle_km, norm_lon,
};
pub use security::{
    MAX_SECRET_FILE_BYTES, ValidationError, atomic_write_file, ct_eq_str, is_safe_asset_path,
    load_secret_from_file_or_env, mime_for_asset_path, read_secret_file, sanitize_csv_cell,
    validate_batch_id_param, validate_batch_label, validate_party_name, validate_report_filename,
    verify_bearer_header,
};
