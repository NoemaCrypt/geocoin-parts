//! GeoCoin L1 `F512` packed recoverable Falcon-512 signature envelope and
//! transaction input signing/verification matching `src/geocoin/crypto/signatures.cpp`.

use crate::address::{address_from_public_key, sha256};
use crate::falcon::{ExpandedKeyPair, verify_digest32};

const FALCON_MAGIC: [u8; 4] = *b"F512";
const FALCON_SIG_HEADER_SIZE: usize = 4 + 2 + 2;
const FALCON_SIG_MIN_SIZE: usize = FALCON_SIG_HEADER_SIZE + 2;
const FALCON_SIG_MAX_SIZE: usize = 4096;

pub fn pack_falcon_signature(public_key: &[u8], signature: &[u8]) -> Option<Vec<u8>> {
    if public_key.is_empty() || signature.is_empty() {
        return None;
    }
    let total = FALCON_SIG_HEADER_SIZE
        .checked_add(public_key.len())?
        .checked_add(signature.len())?;
    if total > FALCON_SIG_MAX_SIZE {
        return None;
    }
    let pub_len = u16::try_from(public_key.len()).ok()?;
    let sig_len = u16::try_from(signature.len()).ok()?;
    let mut out = Vec::with_capacity(total);
    out.extend_from_slice(&FALCON_MAGIC);
    out.extend_from_slice(&pub_len.to_be_bytes());
    out.extend_from_slice(&sig_len.to_be_bytes());
    out.extend_from_slice(public_key);
    out.extend_from_slice(signature);
    Some(out)
}

pub fn unpack_falcon_signature(payload: &[u8]) -> Option<(&[u8], &[u8])> {
    if payload.len() < FALCON_SIG_MIN_SIZE || payload.len() > FALCON_SIG_MAX_SIZE {
        return None;
    }
    if payload[..4] != FALCON_MAGIC {
        return None;
    }
    let pub_len = usize::from(u16::from_be_bytes([payload[4], payload[5]]));
    let sig_len = usize::from(u16::from_be_bytes([payload[6], payload[7]]));
    if pub_len == 0 || sig_len == 0 {
        return None;
    }
    if FALCON_SIG_HEADER_SIZE + pub_len + sig_len != payload.len() {
        return None;
    }
    let pk = &payload[FALCON_SIG_HEADER_SIZE..FALCON_SIG_HEADER_SIZE + pub_len];
    let sig = &payload[FALCON_SIG_HEADER_SIZE + pub_len..];
    Some((pk, sig))
}

pub fn sign_recoverable_message(
    msg32: &[u8; 32],
    keypair: &ExpandedKeyPair,
) -> Result<Vec<u8>, &'static str> {
    let sig = keypair.sign_digest32(msg32)?;
    pack_falcon_signature(&keypair.public_key, &sig).ok_or("signature envelope overflow")
}

pub fn recover_signer_address_from_signed_message(
    msg32: &[u8; 32],
    signature: &[u8],
    require_canonical: bool,
) -> Option<String> {
    let (pk, sig) = unpack_falcon_signature(signature)?;
    if !verify_digest32(msg32, pk, sig, require_canonical) {
        return None;
    }
    address_from_public_key(pk)
}

pub fn standard_input_message_hash(tx_hash: &[u8; 32], input_index: usize) -> [u8; 32] {
    let mut data = [0u8; 40];
    data[..32].copy_from_slice(tx_hash);
    data[32..40].copy_from_slice(&(input_index as u64).to_le_bytes());
    sha256(&data)
}

pub fn sign_transaction_input_detached(
    tx_hash: &[u8; 32],
    input_index: usize,
    keypair: &ExpandedKeyPair,
) -> Result<(Vec<u8>, Vec<u8>), &'static str> {
    let msg = standard_input_message_hash(tx_hash, input_index);
    let sig = keypair.sign_digest32(&msg)?;
    Ok((keypair.public_key.to_vec(), sig))
}

pub fn verify_transaction_input_detached(
    tx_hash: &[u8; 32],
    input_index: usize,
    public_key: &[u8],
    signature: &[u8],
    require_canonical: bool,
) -> bool {
    let msg = standard_input_message_hash(tx_hash, input_index);
    verify_digest32(&msg, public_key, signature, require_canonical)
}
