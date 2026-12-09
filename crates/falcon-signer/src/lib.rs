//! Pure-Rust, `unsafe`-free Falcon-512 signer for GeoCoin L1 sidechain transactions.
//!
//! Matches `GeoCoin` L1 (`PQCLEAN_FALCON512_CLEAN_*`, `F512` recoverable signature envelope,
//! `GEO...` Base58Check addresses, and binary `core::Transaction` codec) bit-for-bit.

pub mod address;
pub mod falcon;
pub mod signatures;
pub mod tx;

use thiserror::Error;
use zeroize::Zeroizing;

use address::{address_from_public_key, sha256};
use falcon::ExpandedKeyPair;
use signatures::{recover_signer_address_from_signed_message, sign_recoverable_message};
use tx::{Transaction, TxError};

#[derive(Debug, Error)]
pub enum SignerError {
    #[error("privkey must be 32 bytes (64 hex chars)")]
    InvalidPrivateKey,
    #[error("invalid hex input: {0}")]
    InvalidHex(&'static str),
    #[error("crypto error: {0}")]
    Crypto(&'static str),
    #[error("transaction error: {0}")]
    Tx(#[from] TxError),
}

pub fn decode_seed32_hex(key_hex: &str) -> Result<Zeroizing<[u8; 32]>, SignerError> {
    let trimmed = key_hex.trim();
    if trimmed.len() != 64 {
        return Err(SignerError::InvalidPrivateKey);
    }
    let mut seed = Zeroizing::new([0u8; 32]);
    hex::decode_to_slice(trimmed, seed.as_mut()).map_err(|_| SignerError::InvalidPrivateKey)?;
    Ok(seed)
}

/// Derives the GeoCoin L1 `GEO...` address from a 32-byte private key seed.
pub fn derive_address_from_seed(seed32: &[u8; 32]) -> Result<String, SignerError> {
    let kp = ExpandedKeyPair::from_seed32(seed32).map_err(SignerError::Crypto)?;
    address_from_public_key(&kp.public_key).ok_or(SignerError::Crypto("address derivation failed"))
}

/// Signs arbitrary payload bytes (hashing with SHA-256 first) into a packed `F512` recoverable
/// signature and verifies that address recovery matches the derived identity address.
pub fn sign_payload_bytes(seed32: &[u8; 32], payload: &[u8]) -> Result<Vec<u8>, SignerError> {
    if payload.is_empty() {
        return Err(SignerError::InvalidHex("payload is empty"));
    }
    let kp = ExpandedKeyPair::from_seed32(seed32).map_err(SignerError::Crypto)?;
    let expected_addr = address_from_public_key(&kp.public_key)
        .ok_or(SignerError::Crypto("address derivation failed"))?;

    let msg32 = sha256(payload);
    let sig = sign_recoverable_message(&msg32, &kp).map_err(SignerError::Crypto)?;
    let recovered = recover_signer_address_from_signed_message(&msg32, &sig, true);
    if recovered.as_deref() != Some(expected_addr.as_str()) {
        return Err(SignerError::Crypto(
            "payload signature self-check failed (address mismatch)",
        ));
    }
    Ok(sig)
}

/// Signs a serialized GeoCoin L1 sidechain transaction (`sidechain_signature` + UTXO inputs),
/// verifies owner match and `tx.verify(true)`, and returns the signed serialized transaction bytes.
pub fn sign_sidechain_tx_bytes(seed32: &[u8; 32], tx_bytes: &[u8]) -> Result<Vec<u8>, SignerError> {
    if tx_bytes.is_empty() {
        return Err(SignerError::InvalidHex("tx is empty"));
    }
    let kp = ExpandedKeyPair::from_seed32(seed32).map_err(SignerError::Crypto)?;
    let expected_addr = address_from_public_key(&kp.public_key)
        .ok_or(SignerError::Crypto("address derivation failed"))?;

    let mut tx = Transaction::deserialize_exact(tx_bytes)?;
    tx.sign_sidechain_owner(&kp, &expected_addr)?;
    Ok(tx.serialize()?)
}

#[cfg(test)]
#[allow(clippy::expect_used)]
mod tests {
    use super::*;
    use crate::tx::{TransactionType, TxInput, TxOutput};

    #[test]
    fn derives_exact_geocoin_cpp_reference_addresses() {
        let vectors = [
            (
                "0000000000000000000000000000000000000000000000000000000000000001",
                "GEO14ugvpafPrAccGua1borZosG9g465kw3Kk",
            ),
            (
                "0000000000000000000000000000000000000000000000000000000000000002",
                "GEO18g7z1N2HtSKZVHZxr6GtwHo1wrgVuLRzH",
            ),
            (
                "0000000000000000000000000000000000000000000000000000000000000003",
                "GEO139MDdEPotUaG4txT9Hr45JNHQWaJNeNgS",
            ),
        ];

        for (key_hex, expected) in vectors {
            let seed = decode_seed32_hex(key_hex).expect("valid hex");
            let addr = derive_address_from_seed(&seed).expect("derive");
            assert_eq!(addr, expected, "address mismatch for key {key_hex}");
        }
    }

    #[test]
    fn signs_and_recovers_payload_and_sidechain_tx() {
        let seed =
            decode_seed32_hex("0000000000000000000000000000000000000000000000000000000000000001")
                .expect("seed");
        let addr = derive_address_from_seed(&seed).expect("addr");

        let payload = b"geocoin-parts-checkpoint-payload-v1";
        let sig = sign_payload_bytes(&seed, payload).expect("sign payload");
        let recovered = recover_signer_address_from_signed_message(&sha256(payload), &sig, true);
        assert_eq!(recovered.as_deref(), Some(addr.as_str()));

        // Tampered payload fails verification
        let bad = recover_signer_address_from_signed_message(&sha256(b"tampered"), &sig, true);
        assert!(bad.is_none());

        // Construct a REGISTER_ACCOUNTING_SIDECHAIN transaction with 1 input + 1 output
        let tx = Transaction {
            version: 2,
            tx_type: TransactionType::RegisterAccountingSidechain,
            timestamp: 1_765_000_000,
            inputs: vec![TxInput {
                prev_tx_hash: [0x11; 32],
                vout: 0,
                script_sig: Vec::new(),
                sequence: 0xFFFF_FFFF,
                signature_hash: [0u8; 32],
            }],
            outputs: vec![TxOutput {
                value: 100_000,
                address: addr.clone(),
                script_pubkey: Vec::new(),
            }],
            lock_time: 0,
            witness_version: 1,
            witnesses: vec![tx::TxWitness::default()],
            sidechain_id: [0x22; 32],
            sidechain_owner: addr.clone(),
            sidechain_amount: 500_000,
            sidechain_unlock_height: 0,
            sidechain_checkpoint: [0u8; 32],
            sidechain_namespace: "parts".to_string(),
            sidechain_schema_hash: [0x33; 32],
            sidechain_checkpoint_policy_id: 3,
            sidechain_checkpoint_version: 1,
            sidechain_committee_m: 1,
            sidechain_committee_n: 1,
            sidechain_committee_members: vec![addr.clone()],
            sidechain_committee_id: [0x44; 32],
            ..Transaction::default()
        };

        let raw = tx.serialize().expect("serialize unsigned");
        let signed_raw = sign_sidechain_tx_bytes(&seed, &raw).expect("sign tx");
        let parsed = Transaction::deserialize_exact(&signed_raw).expect("deserialize signed");
        assert!(parsed.verify(true));
        assert!(parsed.verify_input(0, true));
        assert_eq!(parsed.serialize().expect("re-serialize"), signed_raw);

        // Wrong owner must be rejected
        let wrong_seed =
            decode_seed32_hex("0000000000000000000000000000000000000000000000000000000000000002")
                .expect("wrong seed");
        assert!(matches!(
            sign_sidechain_tx_bytes(&wrong_seed, &raw),
            Err(SignerError::Tx(TxError::OwnerMismatch))
        ));

        // Tampering an input witness on RegisterAccountingSidechain MUST fail verify()
        let mut tampered_input = parsed.clone();
        tampered_input.witnesses[0].signature[0] ^= 0xFF;
        assert!(!tampered_input.verify(true));

        // Coinbase-shaped input on an owner-signed sidechain tx MUST NOT bypass verification
        let mut fake_coinbase = parsed.clone();
        fake_coinbase.inputs[0].prev_tx_hash = [0u8; 32];
        fake_coinbase.inputs[0].vout = 0xFFFF_FFFF;
        fake_coinbase.sidechain_signature.clear();
        assert!(!fake_coinbase.is_coinbase());
        assert!(!fake_coinbase.verify(true));

        // Non-owner sidechain tx type MUST be rejected by sign_sidechain_owner
        let mut checkpoint_tx = Transaction {
            tx_type: TransactionType::SidechainCheckpoint,
            sidechain_owner: addr,
            ..Transaction::default()
        };
        let kp = ExpandedKeyPair::from_seed32(&seed).expect("kp");
        assert!(matches!(
            checkpoint_tx.sign_sidechain_owner(&kp, &checkpoint_tx.sidechain_owner.clone()),
            Err(TxError::UnsupportedOwnerTxType(
                TransactionType::SidechainCheckpoint
            ))
        ));
    }

    #[test]
    fn verifies_real_cpp_geocoin_l1_falcon512_signature_and_rejects_non_canonical_padding() {
        // Real F512 recoverable signature produced by GeoCoin C++ liboqs Falcon-512 for seed 0x00..01
        // over payload b"geocoin-parts-cpp-cross-test-v1".
        const CPP_SIG_HEX: &str = concat!(
            "463531320381029009086d0138874e3931d9f676d557b004a52b303b27a23682",
            "9647a5e2ec9c9e85c743ed3511850a864e649f592d75c70acea8383d7280e305",
            "019d4847a481404d54129253f7e9e6bcae597106c9fc2a22fbf3c25751bf4ddd",
            "90df6de2902a1f13b356e3bfb5741afe809d3afeb189259b66ae3dfe698aa78c",
            "3d3a6624501d2e07213bd71c1c9e78795b36a6d1b0464cd5115610c545226cf2",
            "f651ae03e6d2d2595db896319032d2caad9eaa72662d40a676000683d09e6ebf",
            "8a93f6f94930180e51265b8da5a9f1e86070534e8569d829fa51687f11994644",
            "c1c6176dd30a1e426345f6457a8787e626ee07c2595c4a84865cb3caa99bb282",
            "9300b0df058aee5641b124b303356fcb5d03fd4ed85ad544ed8369657012dd40",
            "b150a4ae27ce8073802dc269aa698c32ac0a59c35183030a82b4ee9fbbab6170",
            "62f9d2055b6806c3486b7d84164b0a7ce16875dc10c5b926cdb0d1d5c20d5fa3",
            "a8cde095692ce961dc5ef9b1222421c04b0b1f19890a566a5418d98958b500d4",
            "4a97cf490d93aab1a341a0422f3485dc44881c8c30ee840a2806e1641fed32b9",
            "b47c56e79b05acb5d092c122949e65d47ad824289c16eae4656d0fa4f2f881c2",
            "4c5b968de5dafe59a3613ac5a03d2029263deb9459ae921de8a7947e59ba5fa1",
            "1f789548b4a312fb8806131322ba3d17ec08720b08971a7bc72997007f030f00",
            "094d1dc6664726dd2a1ec29176acbe29bc5e83108b0e4ac0f852de53240502b3",
            "ab9e95a77ff40418a110d02891fad65aea3167ea78a6488b874f2443ca019a51",
            "28b02914849ca12aa296d4c8864d93a95f94cb269e65657e4361466ba9beee12",
            "61c49b13e222dae8c39d58f57e4345d02b55dca07ba320bdb4c076185384e338",
            "266b77415a1598ecf56bee62341d4483042a62adaa1dcda3344355b886c720d3",
            "23e441411c27d42290ba2d6097d727621b65fca53d5359132505c74dc686b66e",
            "1325ae4c19198deaf1bc085a8b6ccd6394db706fd42908b9c0730bde13c88a05",
            "083634cce8daa89e807c5f7957054177f138d2ba61f9a5fefe338a0f9e2c6ac3",
            "66de66b977b4b8117b0a03273c54bbaa4b8b414d19c1e4e098ba0d46000f0a15",
            "283a2bf65180d066988812791e2b9018b8884a025573225a89a490a2bb82af44",
            "116900bdc80f2662e25d1e90f2f9c11ebfbb3580417e1658b3099f81361bf8a7",
            "d9b35a05e94d4bb1fc220c60d9a3c80682ae1b93b02905c58220cf8100d9ba49",
            "8691401dfd71d2e41a399ef9c1869d293c76a2e8d925e7c146bce32780c0dc0a",
            "9d0206974f2203facc614b4d525473f74297ce94dd27188c1432978b4d1d4fca",
            "dbd1d83bb88dbbafa9b76590d4bedbb79d614575afc8b3daf4023ec5f72f9806",
            "8b1bb9945620a5b2707ccd0a5b325623728caa00f3a5d8ab44a5915afe74bdaa",
            "57d44a786887832c6860290e2fe706bbc3876fd7815f4fbabfbc89e8e3b09621",
            "e35a59520692d777c7c2bb8fa09c0e7f113ce238ba854a2be2d7a66dc531cabd",
            "448280892c98fceb323be9d45757339568a2e96722eecc26f2c4d9eec473ba53",
            "fa92e788a3d3521a1d0ba291c23a12819352094e018a751f699f5cfe7cfd3849",
            "b1c43098b655d38093af7b597bbd9ddf7138419ebc918144db063b72df9a3f5d",
            "0a3ca025ce7cbd45696ad4ebff2d0c54791a8447178ca4b7191184fbe351b4a8",
            "4b7a92678d59dffbcaf22511bd37ae8404f4e007f557b13a62060df653bbbcfd",
            "75a210c5a7699fa999f75b2296fcf22b9f6a2ff8b02a55f9de5dcee6353bca0d",
            "77f586d83ed3c7d4bac692033c61b6523202953f8e4b5537b5ffe58f6e8c9aa6",
            "701e0f59ea5074f728d265628764f951d661554d9ffb81d2ae721023aa9cf27b",
            "3ca4195fe32d03ced5abccab0c823846118ba14521844be6a6fedb7c1fa28d36",
            "f636de14690a4fac1075568434c55da6ceb0b0943970faa28b5683894059cd99",
            "3343a96d027960acf62abb091937f6e537857a87124be5ecdaef51cc6c214d11",
            "ac99932cb2a15167986809a82f6e765761919ee9ba6c3b40451b5f6ca0e3ef15",
            "b2b1bd32cb47063cc14d88a2158224d84978c5f72d28fd270f2db2ca5bbcedf3",
            "63139820c2a0c5f76091ceecab9d5f95a1738b32ec8eb49f3ecc48e6482c59bd",
            "532c9db2f6386b766148a4e08d4f74ac2e7d8270926f61bc80"
        );

        let sig = hex::decode(CPP_SIG_HEX).expect("sig hex");
        let msg32 = sha256(b"geocoin-parts-cpp-cross-test-v1");
        let recovered = recover_signer_address_from_signed_message(&msg32, &sig, true);
        assert_eq!(
            recovered.as_deref(),
            Some("GEO14ugvpafPrAccGua1borZosG9g465kw3Kk")
        );

        // Zero-padding the inner compressed signature to 666 bytes must be rejected when require_canonical=true
        let (pk, raw_sig) = signatures::unpack_falcon_signature(&sig).expect("unpack");
        let mut padded_raw = raw_sig.to_vec();
        padded_raw.resize(falcon::PADDED_SIG_BYTES, 0);
        let padded_packed = signatures::pack_falcon_signature(pk, &padded_raw).expect("pack");
        assert!(recover_signer_address_from_signed_message(&msg32, &padded_packed, true).is_none());
        // Historical non-canonical mode accepts zero-padded 666-byte signature
        assert_eq!(
            recover_signer_address_from_signed_message(&msg32, &padded_packed, false).as_deref(),
            Some("GEO14ugvpafPrAccGua1borZosG9g465kw3Kk")
        );
    }
}
