//! GeoCoin L1 Base58 encoding and GEO address derivation
//! matching `src/geocoin/crypto/addresses.cpp` and `signatures.cpp`.

use ripemd::Ripemd160;
use sha2::{Digest, Sha256};

const BASE58_ALPHABET: &[u8; 58] = b"123456789ABCDEFGHJKLMNPQRSTUVWXYZabcdefghijkmnopqrstuvwxyz";

pub fn sha256(data: &[u8]) -> [u8; 32] {
    let mut h = Sha256::new();
    h.update(data);
    let out = h.finalize();
    let mut arr = [0u8; 32];
    arr.copy_from_slice(&out);
    arr
}

pub fn double_sha256(data: &[u8]) -> [u8; 32] {
    let first = sha256(data);
    sha256(&first)
}

pub fn ripemd160(data: &[u8]) -> [u8; 20] {
    let mut h = Ripemd160::new();
    h.update(data);
    let out = h.finalize();
    let mut arr = [0u8; 20];
    arr.copy_from_slice(&out);
    arr
}

pub fn base58_encode(data: &[u8]) -> String {
    if data.is_empty() {
        return String::new();
    }
    let leading_zeros = data.iter().take_while(|&&b| b == 0).count();
    let size = (data.len() / 100) * 138 + ((data.len() % 100) * 138) / 100 + 1;
    let mut b58 = vec![0u8; size];

    for &byte in data {
        let mut carry = u32::from(byte);
        for slot in b58.iter_mut().rev() {
            carry += 256 * u32::from(*slot);
            *slot = (carry % 58) as u8;
            carry /= 58;
        }
    }

    let start = b58.iter().position(|&b| b != 0).unwrap_or(size);
    let mut out = String::with_capacity(leading_zeros + (size - start));
    for _ in 0..leading_zeros {
        out.push('1');
    }
    for &idx in &b58[start..] {
        out.push(BASE58_ALPHABET[usize::from(idx)] as char);
    }
    out
}

/// Derives the canonical `GEO...` address from an 897-byte Falcon-512 public key,
/// matching `geocoin::crypto::address_from_public_key`.
pub fn address_from_public_key(public_key: &[u8]) -> Option<String> {
    if public_key.is_empty() {
        return None;
    }
    let s = sha256(public_key);
    let r = ripemd160(&s);
    let mut version_hash = [0u8; 21];
    version_hash[0] = 0x00;
    version_hash[1..21].copy_from_slice(&r);
    let checksum = double_sha256(&version_hash);

    let mut full = [0u8; 25];
    full[..21].copy_from_slice(&version_hash);
    full[21..25].copy_from_slice(&checksum[..4]);

    Some(format!("GEO{}", base58_encode(&full)))
}
