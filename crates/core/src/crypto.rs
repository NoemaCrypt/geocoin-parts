//! Cryptographic primitives and identifiers for GeoCoin Parts.

use std::fmt;
use std::str::FromStr;

use serde::{Deserialize, Deserializer, Serialize, Serializer};
use sha2::{Digest, Sha256};
use subtle::ConstantTimeEq;
use thiserror::Error;
use zeroize::Zeroizing;

pub const CLAIM_DOMAIN: &[u8] = b"geocoin:parts:claim:v1";
pub const BATCH_DOMAIN: &[u8] = b"geocoin:parts:batch:v1";
pub const BASE58_ALPHABET: &[u8; 58] =
    b"123456789ABCDEFGHJKLMNPQRSTUVWXYZabcdefghijkmnopqrstuvwxyz";

/// Canonical length of a dash-stripped Base58 claim code (128-bit secret padded to 24 chars).
pub const CANONICAL_CLAIM_CODE_LEN: usize = 24;

#[derive(Debug, Error, PartialEq, Eq)]
pub enum CryptoError {
    #[error("invalid 32-byte hex identifier")]
    InvalidHex32,
    #[error("invalid claim code format")]
    InvalidClaimCode,
}

/// Strictly validated 32-byte identifier/digest serialized as 64 lowercase hex chars.
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Default)]
pub struct Hash32(pub [u8; 32]);

impl Hash32 {
    #[must_use]
    pub const fn as_bytes(&self) -> &[u8; 32] {
        &self.0
    }

    #[must_use]
    pub fn to_hex(&self) -> String {
        hex::encode(self.0)
    }

    pub fn from_hex(s: &str) -> Result<Self, CryptoError> {
        let trimmed = s.trim();
        if trimmed.len() != 64 {
            return Err(CryptoError::InvalidHex32);
        }
        let mut out = [0u8; 32];
        hex::decode_to_slice(trimmed, &mut out).map_err(|_| CryptoError::InvalidHex32)?;
        Ok(Self(out))
    }

    #[must_use]
    pub fn ct_eq(&self, other: &Self) -> bool {
        bool::from(self.0.ct_eq(&other.0))
    }
}

impl fmt::Debug for Hash32 {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "Hash32({})", self.to_hex())
    }
}

impl fmt::Display for Hash32 {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.to_hex())
    }
}

impl FromStr for Hash32 {
    type Err = CryptoError;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        Self::from_hex(s)
    }
}

impl From<[u8; 32]> for Hash32 {
    fn from(v: [u8; 32]) -> Self {
        Self(v)
    }
}

impl Serialize for Hash32 {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.serialize_str(&self.to_hex())
    }
}

impl<'de> Deserialize<'de> for Hash32 {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let s = String::deserialize(deserializer)?;
        Self::from_hex(&s).map_err(serde::de::Error::custom)
    }
}

/// Encodes a 128-bit secret as fixed-width 24-char Base58 (left-padded with `'1'`),
/// grouped by 6 characters with hyphens: `XXXXXX-XXXXXX-XXXXXX-XXXXXX`.
///
/// The Base58 alphabet excludes `0`, `O`, `I`, and `l` (it includes `'1'`).
#[must_use]
pub fn encode_claim_code(secret: &[u8; 16]) -> String {
    let mut val = u128::from_be_bytes(*secret);
    let mut digits = Zeroizing::new([b'1'; CANONICAL_CLAIM_CODE_LEN]);
    let mut pos = CANONICAL_CLAIM_CODE_LEN;
    while val > 0 && pos > 0 {
        pos -= 1;
        let rem = (val % 58) as usize;
        val /= 58;
        digits[pos] = BASE58_ALPHABET[rem];
    }
    let mut out = String::with_capacity(27);
    for (idx, chunk) in digits.chunks(6).enumerate() {
        if idx > 0 {
            out.push('-');
        }
        for &b in chunk {
            out.push(b as char);
        }
    }
    out
}

/// Strips hyphens and non-control whitespace (e.g. ASCII spaces, NBSP) from a claim code
/// while preserving case.
#[must_use]
pub fn canonicalize_claim_code(raw: &str) -> String {
    raw.chars()
        .filter(|&c| c != '-' && (c.is_control() || !c.is_whitespace()))
        .collect()
}

/// Validates that a raw or canonical claim code consists strictly of Base58 characters
/// (with optional interior hyphens/non-control spaces), contains no control characters,
/// and has canonical length between 16 and 64 chars.
pub fn validate_claim_code(raw: &str) -> Result<String, CryptoError> {
    if raw.chars().any(|c| c.is_control()) {
        return Err(CryptoError::InvalidClaimCode);
    }
    let trimmed = raw.trim();
    if trimmed.starts_with('-') || trimmed.ends_with('-') || trimmed.contains("--") {
        return Err(CryptoError::InvalidClaimCode);
    }
    let canon = canonicalize_claim_code(trimmed);
    if canon.len() < 16 || canon.len() > 64 {
        return Err(CryptoError::InvalidClaimCode);
    }
    if !canon.bytes().all(|b| BASE58_ALPHABET.contains(&b)) {
        return Err(CryptoError::InvalidClaimCode);
    }
    Ok(canon)
}

/// Computes `claim_hash = SHA-256("geocoin:parts:claim:v1" || unit_id_32B || canonical_code_bytes)`.
/// Both prefix fields (`CLAIM_DOMAIN` 22B, `unit_id` 32B) are fixed-length.
#[must_use]
pub fn compute_claim_hash(unit_id: &Hash32, canonical_code: &str) -> Hash32 {
    let mut h = Sha256::new();
    h.update(CLAIM_DOMAIN);
    h.update(unit_id.as_bytes());
    h.update(canonical_code.as_bytes());
    Hash32(h.finalize().into())
}

/// Verifies `claim_code` against `expected_claim_hash` in constant time.
#[must_use]
pub fn verify_claim_hash(
    unit_id: &Hash32,
    canonical_code: &str,
    expected_claim_hash: &Hash32,
) -> bool {
    let actual = compute_claim_hash(unit_id, canonical_code);
    actual.ct_eq(expected_claim_hash)
}

/// Computes `batch_id` bound to BOTH `batch_root` and trimmed `label`, eliminating
/// collisions when two independent batches reuse the same human-readable label:
/// `SHA-256("geocoin:parts:batch:v1" || batch_root_32B || u32_be(len(label)) || label_utf8)`.
#[must_use]
pub fn compute_batch_id(batch_root: &Hash32, label: &str) -> Hash32 {
    let trimmed = label.trim().as_bytes();
    let label_len = u32::try_from(trimmed.len()).unwrap_or(u32::MAX);
    let mut h = Sha256::new();
    h.update(BATCH_DOMAIN);
    h.update(batch_root.as_bytes());
    h.update(label_len.to_be_bytes());
    h.update(trimmed);
    Hash32(h.finalize().into())
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used)]
mod tests {
    use super::*;

    #[test]
    fn encode_claim_code_format_and_injectivity() {
        let zero = encode_claim_code(&[0u8; 16]);
        assert_eq!(zero, "111111-111111-111111-111111");

        let max = encode_claim_code(&[0xFFu8; 16]);
        assert_eq!(max.len(), 27);
        assert_eq!(canonicalize_claim_code(&max).len(), 24);
        assert!(validate_claim_code(&max).is_ok());
        assert_ne!(zero, max);

        // No visually ambiguous 0, O, I, l characters
        for forbidden in ['0', 'O', 'I', 'l'] {
            assert!(!max.contains(forbidden));
        }
    }

    #[test]
    fn claim_hash_constant_time_verification() {
        let uid = Hash32([0x42u8; 32]);
        let code = encode_claim_code(&[1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12, 13, 14, 15, 16]);
        let canon = canonicalize_claim_code(&code);
        let ch = compute_claim_hash(&uid, &canon);

        assert!(verify_claim_hash(&uid, &canon, &ch));
        assert!(!verify_claim_hash(&uid, "111111111111111111111111", &ch));

        // NBSP handling must match between validate_claim_code and canonicalize_claim_code;
        // control characters must be rejected.
        let nbsp = format!("\u{00A0}{code}\u{00A0}");
        assert_eq!(
            validate_claim_code(&nbsp).expect("nbsp valid"),
            canonicalize_claim_code(&nbsp)
        );
        assert!(validate_claim_code(&format!("{code}\r")).is_err());
        assert!(validate_claim_code("111111\x0C111111111111111111").is_err());
        assert!(validate_claim_code("111111--111111-111111-111111").is_err());
    }

    #[test]
    fn batch_id_binds_batch_root() {
        let r1 = Hash32([1u8; 32]);
        let r2 = Hash32([2u8; 32]);
        assert_ne!(
            compute_batch_id(&r1, "batch-0001"),
            compute_batch_id(&r2, "batch-0001")
        );
        assert_eq!(
            compute_batch_id(&r1, " batch-0001 "),
            compute_batch_id(&r1, "batch-0001")
        );
    }
}
