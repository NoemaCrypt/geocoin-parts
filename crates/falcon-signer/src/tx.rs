//! GeoCoin L1 binary transaction codec, signing, and verification for sidechain transactions
//! matching `src/geocoin/core/transaction_{ser,sidechain,fields,sign,coinbase}.cpp`.

use thiserror::Error;

use crate::address::{double_sha256, sha256};
use crate::falcon::{ExpandedKeyPair, PUBLIC_KEY_BYTES};
use crate::signatures::{
    recover_signer_address_from_signed_message, sign_recoverable_message,
    sign_transaction_input_detached, verify_transaction_input_detached,
};

const MAX_TX_INPUTS: u64 = 1000;
const MAX_TX_OUTPUTS: u64 = 1000;
const MAX_SCRIPT_SIG_SIZE: u64 = 10_000;
const MAX_SCRIPT_PUBKEY_SIZE: u64 = 10_000;
const MAX_SIGNATURE_SIZE: u64 = 4096;
const MAX_WITNESS_SIG_SIZE: u64 = 4096;
const MAX_ADDRESS_SIZE: u64 = 128;
const WITNESS_FORMAT_VERSION_CURRENT: u8 = 1;
const WITNESS_PUBKEY_SIZE: usize = PUBLIC_KEY_BYTES; // 897
const MAX_SIDECHAIN_TOKEN_SYMBOL_SIZE: u64 = 1024;
const MAX_SIDECHAIN_NAMESPACE: u64 = 64;
const MAX_SIDECHAIN_COMMITTEE_MEMBERS: u64 = 64;
const MAX_SIDECHAIN_COMMITTEE_SIGNATURES: u64 = 128;
const MAX_BATCH_SIDECHAIN_CHECKPOINTS: u64 = 256;
const MAX_BATCH_CHECKPOINT_PROOF: u64 = 4096;

#[derive(Debug, Error)]
pub enum TxError {
    #[error("Invalid transaction data: {0}")]
    InvalidData(&'static str),
    #[error("Unsupported transaction type for sidechain signer: {0}")]
    UnsupportedType(u8),
    #[error("Transaction type {0:?} is not an owner-signed sidechain transaction")]
    UnsupportedOwnerTxType(TransactionType),
    #[error("tx missing sidechain_owner")]
    MissingSidechainOwner,
    #[error("tx sidechain_owner does not match signing key")]
    OwnerMismatch,
    #[error("tx.verify() self-check failed")]
    SelfVerifyFailed,
    #[error("Unused transaction field: {0}")]
    UnusedField(&'static str),
    #[error("Signing failed: {0}")]
    Signing(&'static str),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[repr(u8)]
pub enum TransactionType {
    Standard = 0,
    LockDeposit = 30,
    SpendDeposit = 31,
    UnlockDeposit = 32,
    IssueSidechain = 33,
    MintSidechain = 34,
    RedeemSidechain = 35,
    SidechainCheckpoint = 37,
    UpdateSidechainCommittee = 38,
    SlashDeposit = 39,
    BatchSidechainCheckpoint = 40,
    InterestDistribution = 41,
    DecommissionSidechain = 45,
    RegisterAccountingSidechain = 46,
    TopUpSidechainDeposit = 47,
}

impl TransactionType {
    pub fn from_u8(v: u8) -> Result<Self, TxError> {
        match v {
            0 => Ok(Self::Standard),
            30 => Ok(Self::LockDeposit),
            31 => Ok(Self::SpendDeposit),
            32 => Ok(Self::UnlockDeposit),
            33 => Ok(Self::IssueSidechain),
            34 => Ok(Self::MintSidechain),
            35 => Ok(Self::RedeemSidechain),
            37 => Ok(Self::SidechainCheckpoint),
            38 => Ok(Self::UpdateSidechainCommittee),
            39 => Ok(Self::SlashDeposit),
            40 => Ok(Self::BatchSidechainCheckpoint),
            41 => Ok(Self::InterestDistribution),
            45 => Ok(Self::DecommissionSidechain),
            46 => Ok(Self::RegisterAccountingSidechain),
            47 => Ok(Self::TopUpSidechainDeposit),
            other => Err(TxError::UnsupportedType(other)),
        }
    }

    pub fn is_sidechain_transition(self) -> bool {
        matches!(
            self,
            Self::LockDeposit
                | Self::TopUpSidechainDeposit
                | Self::SpendDeposit
                | Self::UnlockDeposit
                | Self::IssueSidechain
                | Self::RegisterAccountingSidechain
                | Self::MintSidechain
                | Self::RedeemSidechain
                | Self::SidechainCheckpoint
                | Self::UpdateSidechainCommittee
                | Self::SlashDeposit
                | Self::BatchSidechainCheckpoint
                | Self::DecommissionSidechain
        )
    }

    pub fn is_owner_signed_sidechain(self) -> bool {
        matches!(
            self,
            Self::LockDeposit
                | Self::TopUpSidechainDeposit
                | Self::SpendDeposit
                | Self::UnlockDeposit
                | Self::IssueSidechain
                | Self::RegisterAccountingSidechain
                | Self::DecommissionSidechain
        )
    }
}

#[derive(Debug, Clone, Default)]
pub struct TxInput {
    pub prev_tx_hash: [u8; 32],
    pub vout: u32,
    pub script_sig: Vec<u8>,
    pub sequence: u32,
    pub signature_hash: [u8; 32],
}

#[derive(Debug, Clone, Default)]
pub struct TxOutput {
    pub value: u64,
    pub address: String,
    pub script_pubkey: Vec<u8>,
}

#[derive(Debug, Clone, Default)]
pub struct TxWitness {
    pub public_key_hash: [u8; 32],
    pub public_key: Vec<u8>,
    pub signature: Vec<u8>,
}

#[derive(Debug, Clone)]
pub struct BatchCheckpointItem {
    pub sidechain_id: [u8; 32],
    pub checkpoint: [u8; 32],
    pub checkpoint_height: u64,
    pub fee: u64,
    pub version: u8,
    pub committee_id: [u8; 32],
    pub committee_signatures: Vec<Vec<u8>>,
    pub proof: Vec<u8>,
}

#[derive(Debug, Clone)]
pub struct Transaction {
    pub version: u32,
    pub tx_type: TransactionType,
    pub timestamp: u64,
    pub inputs: Vec<TxInput>,
    pub outputs: Vec<TxOutput>,
    pub lock_time: u32,
    pub witness_version: u8,
    pub witnesses: Vec<TxWitness>,

    // Sidechain fields
    pub sidechain_id: [u8; 32],
    pub sidechain_owner: String,
    pub sidechain_amount: u64,
    pub sidechain_unlock_height: u64,
    pub sidechain_checkpoint: [u8; 32],
    pub sidechain_checkpoint_height: u64,
    pub sidechain_signature: Vec<u8>,
    pub sidechain_fraud_checkpoint_a: [u8; 32],
    pub sidechain_fraud_checkpoint_b: [u8; 32],
    pub sidechain_fraud_checkpoint_index_a: u16,
    pub sidechain_fraud_checkpoint_index_b: u16,
    pub sidechain_committee_m: u8,
    pub sidechain_committee_n: u8,
    pub sidechain_committee_members: Vec<String>,
    pub sidechain_committee_id: [u8; 32],
    pub sidechain_committee_signatures: Vec<Vec<u8>>,
    pub sidechain_token_symbol: String,
    pub sidechain_multiplier: u32,
    pub sidechain_fee_bps: u32,
    pub sidechain_max_multiplier: u32,
    pub sidechain_checkpoint_policy_id: u8,
    pub sidechain_checkpoint_version: u8,
    pub sidechain_namespace: String,
    pub sidechain_schema_hash: [u8; 32],
    pub sidechain_batch_checkpoints: Vec<BatchCheckpointItem>,
}

impl Default for Transaction {
    fn default() -> Self {
        Self {
            version: 2,
            tx_type: TransactionType::Standard,
            timestamp: 0,
            inputs: Vec::new(),
            outputs: Vec::new(),
            lock_time: 0,
            witness_version: WITNESS_FORMAT_VERSION_CURRENT,
            witnesses: Vec::new(),
            sidechain_id: [0u8; 32],
            sidechain_owner: String::new(),
            sidechain_amount: 0,
            sidechain_unlock_height: 0,
            sidechain_checkpoint: [0u8; 32],
            sidechain_checkpoint_height: 0,
            sidechain_signature: Vec::new(),
            sidechain_fraud_checkpoint_a: [0u8; 32],
            sidechain_fraud_checkpoint_b: [0u8; 32],
            sidechain_fraud_checkpoint_index_a: 0xFFFF,
            sidechain_fraud_checkpoint_index_b: 0xFFFF,
            sidechain_committee_m: 0,
            sidechain_committee_n: 0,
            sidechain_committee_members: Vec::new(),
            sidechain_committee_id: [0u8; 32],
            sidechain_committee_signatures: Vec::new(),
            sidechain_token_symbol: String::new(),
            sidechain_multiplier: 0,
            sidechain_fee_bps: 0,
            sidechain_max_multiplier: 0,
            sidechain_checkpoint_policy_id: 2,
            sidechain_checkpoint_version: 2,
            sidechain_namespace: String::new(),
            sidechain_schema_hash: [0u8; 32],
            sidechain_batch_checkpoints: Vec::new(),
        }
    }
}

fn encode_varint(out: &mut Vec<u8>, value: u64) {
    if value < 0xFD {
        out.push(value as u8);
    } else if value <= 0xFFFF {
        out.push(0xFD);
        out.extend_from_slice(&(value as u16).to_le_bytes());
    } else if value <= 0xFFFF_FFFF {
        out.push(0xFE);
        out.extend_from_slice(&(value as u32).to_le_bytes());
    } else {
        out.push(0xFF);
        out.extend_from_slice(&value.to_le_bytes());
    }
}

fn append_varbytes(out: &mut Vec<u8>, bytes: &[u8]) {
    encode_varint(out, bytes.len() as u64);
    out.extend_from_slice(bytes);
}

fn append_committee_config(out: &mut Vec<u8>, m: u8, n: u8, members: &[String]) {
    out.push(m);
    out.push(n);
    encode_varint(out, members.len() as u64);
    for a in members {
        append_varbytes(out, a.as_bytes());
    }
}

fn append_signature_list(out: &mut Vec<u8>, sigs: &[Vec<u8>]) {
    encode_varint(out, sigs.len() as u64);
    for sig in sigs {
        append_varbytes(out, sig);
    }
}

struct Reader<'a> {
    data: &'a [u8],
    offset: usize,
}

impl<'a> Reader<'a> {
    fn new(data: &'a [u8]) -> Self {
        Self { data, offset: 0 }
    }

    fn remaining(&self) -> usize {
        self.data.len() - self.offset
    }

    fn read_bytes(&mut self, len: usize) -> Result<&'a [u8], TxError> {
        if len > self.remaining() {
            return Err(TxError::InvalidData("unexpected end of data"));
        }
        let s = &self.data[self.offset..self.offset + len];
        self.offset += len;
        Ok(s)
    }

    fn read_u8(&mut self) -> Result<u8, TxError> {
        Ok(self.read_bytes(1)?[0])
    }

    fn read_u16_le(&mut self) -> Result<u16, TxError> {
        let b = self.read_bytes(2)?;
        Ok(u16::from_le_bytes([b[0], b[1]]))
    }

    fn read_u32_le(&mut self) -> Result<u32, TxError> {
        let b = self.read_bytes(4)?;
        Ok(u32::from_le_bytes([b[0], b[1], b[2], b[3]]))
    }

    fn read_u64_le(&mut self) -> Result<u64, TxError> {
        let b = self.read_bytes(8)?;
        Ok(u64::from_le_bytes([
            b[0], b[1], b[2], b[3], b[4], b[5], b[6], b[7],
        ]))
    }

    fn read_hash256(&mut self) -> Result<[u8; 32], TxError> {
        let b = self.read_bytes(32)?;
        let mut h = [0u8; 32];
        h.copy_from_slice(b);
        Ok(h)
    }

    fn read_varint(&mut self) -> Result<u64, TxError> {
        let first = self.read_u8()?;
        if first < 0xFD {
            Ok(u64::from(first))
        } else if first == 0xFD {
            let v = u64::from(self.read_u16_le()?);
            if v < 0xFD {
                return Err(TxError::InvalidData("non-canonical varint"));
            }
            Ok(v)
        } else if first == 0xFE {
            let v = u64::from(self.read_u32_le()?);
            if v <= 0xFFFF {
                return Err(TxError::InvalidData("non-canonical varint"));
            }
            Ok(v)
        } else {
            let v = self.read_u64_le()?;
            if v <= 0xFFFF_FFFF {
                return Err(TxError::InvalidData("non-canonical varint"));
            }
            Ok(v)
        }
    }

    fn read_bounded_vec(
        &mut self,
        max_len: u64,
        err_msg: &'static str,
    ) -> Result<Vec<u8>, TxError> {
        let len = self.read_varint()?;
        if len > max_len {
            return Err(TxError::InvalidData(err_msg));
        }
        Ok(self.read_bytes(len as usize)?.to_vec())
    }

    fn read_bounded_string(
        &mut self,
        max_len: u64,
        err_msg: &'static str,
    ) -> Result<String, TxError> {
        let raw = self.read_bounded_vec(max_len, err_msg)?;
        String::from_utf8(raw).map_err(|_| TxError::InvalidData("invalid UTF-8 string"))
    }

    fn read_committee_members(&mut self) -> Result<Vec<String>, TxError> {
        let count = self.read_varint()?;
        if count > MAX_SIDECHAIN_COMMITTEE_MEMBERS {
            return Err(TxError::InvalidData("committee too large"));
        }
        let mut members = Vec::with_capacity(count as usize);
        for _ in 0..count {
            members.push(self.read_bounded_string(MAX_ADDRESS_SIZE, "committee address too long")?);
        }
        Ok(members)
    }

    fn read_signature_list(&mut self) -> Result<Vec<Vec<u8>>, TxError> {
        let sig_count = self.read_varint()?;
        if sig_count > MAX_SIDECHAIN_COMMITTEE_SIGNATURES {
            return Err(TxError::InvalidData("too many committee signatures"));
        }
        let mut sigs = Vec::with_capacity(sig_count as usize);
        for _ in 0..sig_count {
            sigs.push(self.read_bounded_vec(MAX_SIGNATURE_SIZE, "committee signature too large")?);
        }
        Ok(sigs)
    }
}

impl Transaction {
    pub fn is_coinbase(&self) -> bool {
        self.tx_type == TransactionType::Standard
            && self.inputs.len() == 1
            && self.inputs[0].prev_tx_hash == [0u8; 32]
            && self.inputs[0].vout == 0xFFFF_FFFF
    }

    pub fn unused_payload_field(&self) -> Option<&'static str> {
        let t = self.tx_type;
        let batch = t == TransactionType::BatchSidechainCheckpoint;
        let sidechain = t.is_sidechain_transition() && !batch;
        let financial = t == TransactionType::IssueSidechain;
        let accounting = t == TransactionType::RegisterAccountingSidechain;
        let registration = financial || accounting;
        let checkpoint = t == TransactionType::SidechainCheckpoint;
        let committee_update = t == TransactionType::UpdateSidechainCommittee;
        let slash = t == TransactionType::SlashDeposit;
        let committee_signed = matches!(
            t,
            TransactionType::MintSidechain
                | TransactionType::RedeemSidechain
                | TransactionType::SidechainCheckpoint
                | TransactionType::UpdateSidechainCommittee
                | TransactionType::SlashDeposit
                | TransactionType::DecommissionSidechain
        );
        let owner_signed =
            sidechain && (!committee_signed || t == TransactionType::DecommissionSidechain);

        if !sidechain && self.sidechain_id != [0u8; 32] {
            return Some("sidechain_id");
        }
        if !sidechain && !self.sidechain_owner.is_empty() {
            return Some("sidechain_owner");
        }
        if !sidechain && self.sidechain_amount != 0 {
            return Some("sidechain_amount");
        }
        if !sidechain && self.sidechain_unlock_height != 0 {
            return Some("sidechain_unlock_height");
        }
        if !sidechain && self.sidechain_checkpoint != [0u8; 32] {
            return Some("sidechain_checkpoint");
        }
        if !checkpoint && self.sidechain_checkpoint_height != 0 {
            return Some("sidechain_checkpoint_height");
        }
        if !owner_signed && !self.sidechain_signature.is_empty() {
            return Some("sidechain_signature");
        }
        if !slash && self.sidechain_fraud_checkpoint_a != [0u8; 32] {
            return Some("sidechain_fraud_checkpoint_a");
        }
        if !slash && self.sidechain_fraud_checkpoint_b != [0u8; 32] {
            return Some("sidechain_fraud_checkpoint_b");
        }
        if !slash && self.sidechain_fraud_checkpoint_index_a != 0xFFFF {
            return Some("sidechain_fraud_checkpoint_index_a");
        }
        if !slash && self.sidechain_fraud_checkpoint_index_b != 0xFFFF {
            return Some("sidechain_fraud_checkpoint_index_b");
        }
        if !(registration || committee_update) && self.sidechain_committee_m != 0 {
            return Some("sidechain_committee_m");
        }
        if !(registration || committee_update) && self.sidechain_committee_n != 0 {
            return Some("sidechain_committee_n");
        }
        if !(registration || committee_update || self.sidechain_committee_members.is_empty()) {
            return Some("sidechain_committee_members");
        }
        if !(registration || committee_signed) && self.sidechain_committee_id != [0u8; 32] {
            return Some("sidechain_committee_id");
        }
        if !committee_signed && !self.sidechain_committee_signatures.is_empty() {
            return Some("sidechain_committee_signatures");
        }
        if !financial && !self.sidechain_token_symbol.is_empty() {
            return Some("sidechain_token_symbol");
        }
        if !financial && self.sidechain_multiplier != 0 {
            return Some("sidechain_multiplier");
        }
        if !financial && self.sidechain_fee_bps != 0 {
            return Some("sidechain_fee_bps");
        }
        if !financial && self.sidechain_max_multiplier != 0 {
            return Some("sidechain_max_multiplier");
        }
        if !registration && self.sidechain_checkpoint_policy_id != 2 {
            return Some("sidechain_checkpoint_policy_id");
        }
        if !registration && self.sidechain_checkpoint_version != 2 {
            return Some("sidechain_checkpoint_version");
        }
        if !accounting && !self.sidechain_namespace.is_empty() {
            return Some("sidechain_namespace");
        }
        if !accounting && self.sidechain_schema_hash != [0u8; 32] {
            return Some("sidechain_schema_hash");
        }
        if !batch && !self.sidechain_batch_checkpoints.is_empty() {
            return Some("sidechain_batch_checkpoints");
        }
        None
    }

    pub fn deserialize_exact(data: &[u8]) -> Result<Self, TxError> {
        let mut r = Reader::new(data);
        let version = r.read_u32_le()?;
        let tx_type = TransactionType::from_u8(r.read_u8()?)?;
        let timestamp = r.read_u64_le()?;
        let mut tx = Self {
            version,
            tx_type,
            timestamp,
            ..Self::default()
        };

        let inputs_count = r.read_varint()?;
        if inputs_count > MAX_TX_INPUTS {
            return Err(TxError::InvalidData("too many inputs"));
        }
        tx.inputs = Vec::with_capacity(inputs_count as usize);
        for _ in 0..inputs_count {
            let prev_tx_hash = r.read_hash256()?;
            let vout = r.read_u32_le()?;
            let script_sig = r.read_bounded_vec(MAX_SCRIPT_SIG_SIZE, "script_sig too large")?;
            let sequence = r.read_u32_le()?;
            let signature_hash = r.read_hash256()?;
            tx.inputs.push(TxInput {
                prev_tx_hash,
                vout,
                script_sig,
                sequence,
                signature_hash,
            });
        }

        let outputs_count = r.read_varint()?;
        if outputs_count > MAX_TX_OUTPUTS {
            return Err(TxError::InvalidData("too many outputs"));
        }
        tx.outputs = Vec::with_capacity(outputs_count as usize);
        for _ in 0..outputs_count {
            let value = r.read_u64_le()?;
            let address = r.read_bounded_string(MAX_ADDRESS_SIZE, "address too long")?;
            let script_pubkey =
                r.read_bounded_vec(MAX_SCRIPT_PUBKEY_SIZE, "script_pubkey too large")?;
            tx.outputs.push(TxOutput {
                value,
                address,
                script_pubkey,
            });
        }

        tx.lock_time = r.read_u32_le()?;

        if tx.tx_type.is_sidechain_transition() {
            Self::read_sidechain_payload(&mut tx, &mut r)?;
        }

        tx.witness_version = r.read_u8()?;
        if tx.witness_version != WITNESS_FORMAT_VERSION_CURRENT {
            return Err(TxError::InvalidData("unsupported witness version"));
        }

        let witness_count = r.read_varint()?;
        if witness_count > MAX_TX_INPUTS {
            return Err(TxError::InvalidData("too many witnesses"));
        }
        if witness_count != tx.inputs.len() as u64 {
            return Err(TxError::InvalidData("witness count mismatch"));
        }
        tx.witnesses = Vec::with_capacity(witness_count as usize);
        for _ in 0..witness_count {
            let public_key_hash = r.read_hash256()?;
            let flags = r.read_u8()?;
            if (flags & 0xFE) != 0 {
                return Err(TxError::InvalidData("witness flags invalid"));
            }
            let public_key = if (flags & 0x01) != 0 {
                r.read_bytes(WITNESS_PUBKEY_SIZE)?.to_vec()
            } else {
                Vec::new()
            };
            let signature =
                r.read_bounded_vec(MAX_WITNESS_SIG_SIZE, "witness signature too large")?;
            tx.witnesses.push(TxWitness {
                public_key_hash,
                public_key,
                signature,
            });
        }

        if r.remaining() != 0 {
            return Err(TxError::InvalidData("trailing bytes after transaction"));
        }
        Ok(tx)
    }

    fn read_sidechain_payload(tx: &mut Self, r: &mut Reader<'_>) -> Result<(), TxError> {
        if tx.tx_type == TransactionType::BatchSidechainCheckpoint {
            let count = r.read_varint()?;
            if count > MAX_BATCH_SIDECHAIN_CHECKPOINTS {
                return Err(TxError::InvalidData("batch too large"));
            }
            tx.sidechain_batch_checkpoints = Vec::with_capacity(count as usize);
            for _ in 0..count {
                let sidechain_id = r.read_hash256()?;
                let checkpoint = r.read_hash256()?;
                let checkpoint_height = r.read_u64_le()?;
                let fee = r.read_u64_le()?;
                let version = r.read_u8()?;
                let committee_id = r.read_hash256()?;
                let committee_signatures = r.read_signature_list()?;
                let proof = r.read_bounded_vec(MAX_BATCH_CHECKPOINT_PROOF, "proof too large")?;
                tx.sidechain_batch_checkpoints.push(BatchCheckpointItem {
                    sidechain_id,
                    checkpoint,
                    checkpoint_height,
                    fee,
                    version,
                    committee_id,
                    committee_signatures,
                    proof,
                });
            }
            return Ok(());
        }

        tx.sidechain_id = r.read_hash256()?;
        tx.sidechain_owner = r.read_bounded_string(MAX_ADDRESS_SIZE, "sidechain owner too long")?;
        tx.sidechain_amount = r.read_u64_le()?;
        tx.sidechain_unlock_height = r.read_u64_le()?;
        tx.sidechain_checkpoint = r.read_hash256()?;

        if tx.tx_type == TransactionType::IssueSidechain {
            tx.sidechain_token_symbol =
                r.read_bounded_string(MAX_SIDECHAIN_TOKEN_SYMBOL_SIZE, "token symbol too long")?;
            tx.sidechain_multiplier = r.read_u32_le()?;
            tx.sidechain_fee_bps = r.read_u32_le()?;
            tx.sidechain_max_multiplier = r.read_u32_le()?;
            tx.sidechain_checkpoint_policy_id = r.read_u8()?;
            tx.sidechain_checkpoint_version = r.read_u8()?;
            tx.sidechain_committee_m = r.read_u8()?;
            tx.sidechain_committee_n = r.read_u8()?;
            tx.sidechain_committee_members = r.read_committee_members()?;
        } else if tx.tx_type == TransactionType::RegisterAccountingSidechain {
            tx.sidechain_namespace =
                r.read_bounded_string(MAX_SIDECHAIN_NAMESPACE, "sidechain namespace too long")?;
            tx.sidechain_schema_hash = r.read_hash256()?;
            tx.sidechain_checkpoint_policy_id = r.read_u8()?;
            tx.sidechain_checkpoint_version = r.read_u8()?;
            tx.sidechain_committee_m = r.read_u8()?;
            tx.sidechain_committee_n = r.read_u8()?;
            tx.sidechain_committee_members = r.read_committee_members()?;
        }

        if matches!(
            tx.tx_type,
            TransactionType::IssueSidechain | TransactionType::RegisterAccountingSidechain
        ) {
            tx.sidechain_committee_id = r.read_hash256()?;
        }

        match tx.tx_type {
            TransactionType::MintSidechain
            | TransactionType::RedeemSidechain
            | TransactionType::SlashDeposit => {
                tx.sidechain_committee_id = r.read_hash256()?;
                tx.sidechain_committee_signatures = r.read_signature_list()?;
                if tx.tx_type == TransactionType::SlashDeposit {
                    tx.sidechain_fraud_checkpoint_a = r.read_hash256()?;
                    tx.sidechain_fraud_checkpoint_b = r.read_hash256()?;
                    tx.sidechain_fraud_checkpoint_index_a = r.read_u16_le()?;
                    tx.sidechain_fraud_checkpoint_index_b = r.read_u16_le()?;
                }
            }
            TransactionType::SidechainCheckpoint => {
                tx.sidechain_checkpoint_height = r.read_u64_le()?;
                tx.sidechain_committee_id = r.read_hash256()?;
                tx.sidechain_committee_signatures = r.read_signature_list()?;
            }
            TransactionType::UpdateSidechainCommittee => {
                tx.sidechain_committee_m = r.read_u8()?;
                tx.sidechain_committee_n = r.read_u8()?;
                tx.sidechain_committee_members = r.read_committee_members()?;
                tx.sidechain_committee_id = r.read_hash256()?;
                tx.sidechain_committee_signatures = r.read_signature_list()?;
            }
            TransactionType::DecommissionSidechain => {
                tx.sidechain_signature =
                    r.read_bounded_vec(MAX_SIGNATURE_SIZE, "sidechain signature too large")?;
                tx.sidechain_committee_id = r.read_hash256()?;
                tx.sidechain_committee_signatures = r.read_signature_list()?;
            }
            _ => {
                tx.sidechain_signature =
                    r.read_bounded_vec(MAX_SIGNATURE_SIZE, "sidechain signature too large")?;
            }
        }
        Ok(())
    }

    pub fn serialize_without_witness(&self) -> Result<Vec<u8>, TxError> {
        if let Some(field) = self.unused_payload_field() {
            return Err(TxError::UnusedField(field));
        }

        let mut data = Vec::new();
        data.extend_from_slice(&self.version.to_le_bytes());
        data.push(self.tx_type as u8);
        data.extend_from_slice(&self.timestamp.to_le_bytes());

        encode_varint(&mut data, self.inputs.len() as u64);
        for input in &self.inputs {
            data.extend_from_slice(&input.prev_tx_hash);
            data.extend_from_slice(&input.vout.to_le_bytes());
            append_varbytes(&mut data, &input.script_sig);
            data.extend_from_slice(&input.sequence.to_le_bytes());
            data.extend_from_slice(&input.signature_hash);
        }

        encode_varint(&mut data, self.outputs.len() as u64);
        for output in &self.outputs {
            data.extend_from_slice(&output.value.to_le_bytes());
            append_varbytes(&mut data, output.address.as_bytes());
            append_varbytes(&mut data, &output.script_pubkey);
        }

        data.extend_from_slice(&self.lock_time.to_le_bytes());

        if self.tx_type.is_sidechain_transition() {
            self.append_sidechain_payload(&mut data);
        }
        Ok(data)
    }

    fn append_sidechain_payload(&self, data: &mut Vec<u8>) {
        if self.tx_type == TransactionType::BatchSidechainCheckpoint {
            encode_varint(data, self.sidechain_batch_checkpoints.len() as u64);
            for item in &self.sidechain_batch_checkpoints {
                data.extend_from_slice(&item.sidechain_id);
                data.extend_from_slice(&item.checkpoint);
                data.extend_from_slice(&item.checkpoint_height.to_le_bytes());
                data.extend_from_slice(&item.fee.to_le_bytes());
                data.push(item.version);
                data.extend_from_slice(&item.committee_id);
                append_signature_list(data, &item.committee_signatures);
                append_varbytes(data, &item.proof);
            }
            return;
        }

        data.extend_from_slice(&self.sidechain_id);
        append_varbytes(data, self.sidechain_owner.as_bytes());
        data.extend_from_slice(&self.sidechain_amount.to_le_bytes());
        data.extend_from_slice(&self.sidechain_unlock_height.to_le_bytes());
        data.extend_from_slice(&self.sidechain_checkpoint);

        if self.tx_type == TransactionType::IssueSidechain {
            append_varbytes(data, self.sidechain_token_symbol.as_bytes());
            data.extend_from_slice(&self.sidechain_multiplier.to_le_bytes());
            data.extend_from_slice(&self.sidechain_fee_bps.to_le_bytes());
            data.extend_from_slice(&self.sidechain_max_multiplier.to_le_bytes());
            data.push(self.sidechain_checkpoint_policy_id);
            data.push(self.sidechain_checkpoint_version);
            append_committee_config(
                data,
                self.sidechain_committee_m,
                self.sidechain_committee_n,
                &self.sidechain_committee_members,
            );
        } else if self.tx_type == TransactionType::RegisterAccountingSidechain {
            append_varbytes(data, self.sidechain_namespace.as_bytes());
            data.extend_from_slice(&self.sidechain_schema_hash);
            data.push(self.sidechain_checkpoint_policy_id);
            data.push(self.sidechain_checkpoint_version);
            append_committee_config(
                data,
                self.sidechain_committee_m,
                self.sidechain_committee_n,
                &self.sidechain_committee_members,
            );
        }

        if matches!(
            self.tx_type,
            TransactionType::IssueSidechain | TransactionType::RegisterAccountingSidechain
        ) {
            data.extend_from_slice(&self.sidechain_committee_id);
        }

        match self.tx_type {
            TransactionType::MintSidechain
            | TransactionType::RedeemSidechain
            | TransactionType::SlashDeposit => {
                data.extend_from_slice(&self.sidechain_committee_id);
                append_signature_list(data, &self.sidechain_committee_signatures);
                if self.tx_type == TransactionType::SlashDeposit {
                    data.extend_from_slice(&self.sidechain_fraud_checkpoint_a);
                    data.extend_from_slice(&self.sidechain_fraud_checkpoint_b);
                    data.extend_from_slice(&self.sidechain_fraud_checkpoint_index_a.to_le_bytes());
                    data.extend_from_slice(&self.sidechain_fraud_checkpoint_index_b.to_le_bytes());
                }
            }
            TransactionType::SidechainCheckpoint => {
                data.extend_from_slice(&self.sidechain_checkpoint_height.to_le_bytes());
                data.extend_from_slice(&self.sidechain_committee_id);
                append_signature_list(data, &self.sidechain_committee_signatures);
            }
            TransactionType::UpdateSidechainCommittee => {
                append_committee_config(
                    data,
                    self.sidechain_committee_m,
                    self.sidechain_committee_n,
                    &self.sidechain_committee_members,
                );
                data.extend_from_slice(&self.sidechain_committee_id);
                append_signature_list(data, &self.sidechain_committee_signatures);
            }
            TransactionType::DecommissionSidechain => {
                append_varbytes(data, &self.sidechain_signature);
                data.extend_from_slice(&self.sidechain_committee_id);
                append_signature_list(data, &self.sidechain_committee_signatures);
            }
            _ => {
                append_varbytes(data, &self.sidechain_signature);
            }
        }
    }

    pub fn serialize(&self) -> Result<Vec<u8>, TxError> {
        if self.witness_version != WITNESS_FORMAT_VERSION_CURRENT {
            return Err(TxError::InvalidData("unsupported witness version"));
        }
        if self.witnesses.len() > self.inputs.len() {
            return Err(TxError::InvalidData("witness count exceeds input count"));
        }
        let mut data = self.serialize_without_witness()?;
        let witness_count = self.inputs.len();
        let empty = TxWitness::default();

        data.push(self.witness_version);
        encode_varint(&mut data, witness_count as u64);
        for i in 0..witness_count {
            let w = self.witnesses.get(i).unwrap_or(&empty);
            data.extend_from_slice(&w.public_key_hash);
            let mut flags = 0u8;
            if !w.public_key.is_empty() {
                if w.public_key.len() != WITNESS_PUBKEY_SIZE {
                    return Err(TxError::InvalidData(
                        "invalid witness public key size for serialization",
                    ));
                }
                flags |= 0x01;
            }
            data.push(flags);
            if (flags & 0x01) != 0 {
                data.extend_from_slice(&w.public_key);
            }
            append_varbytes(&mut data, &w.signature);
        }
        Ok(data)
    }

    /// Complete protocol intent before owner/committee/UTXO signatures are attached
    /// (`serialize_protocol_authorization` / `build_sidechain_payload_for_signing`).
    pub fn build_sidechain_payload_for_signing(&self) -> Result<Vec<u8>, TxError> {
        if let Some(field) = self.unused_payload_field() {
            return Err(TxError::UnusedField(field));
        }
        let mut unsigned_tx = self.clone();
        unsigned_tx.sidechain_signature.clear();
        unsigned_tx.sidechain_committee_signatures.clear();
        for input in &mut unsigned_tx.inputs {
            input.signature_hash = [0u8; 32];
        }
        unsigned_tx.serialize_without_witness()
    }

    fn compute_input_signature_message_hash(&self) -> Result<[u8; 32], TxError> {
        let mut temp = self.clone();
        for input in &mut temp.inputs {
            input.signature_hash = [0u8; 32];
        }
        let raw = temp.serialize_without_witness()?;
        Ok(double_sha256(&raw))
    }

    /// Signs all inputs with the given expanded Falcon-512 keypair (`Transaction::sign`).
    pub fn sign_inputs(&mut self, keypair: &ExpandedKeyPair) -> Result<(), TxError> {
        if !keypair.valid() {
            return Err(TxError::Signing("expanded keypair is invalid"));
        }
        if self.inputs.is_empty() {
            return Ok(());
        }
        let tx_hash = self.compute_input_signature_message_hash()?;
        if self.witnesses.len() != self.inputs.len() {
            self.witnesses
                .resize_with(self.inputs.len(), TxWitness::default);
        }
        for i in 0..self.inputs.len() {
            let (pub_key, sig) =
                sign_transaction_input_detached(&tx_hash, i, keypair).map_err(TxError::Signing)?;
            let pk_hash = sha256(&pub_key);
            let sig_hash = sha256(&sig);
            self.witnesses[i].public_key = pub_key;
            self.witnesses[i].signature = sig;
            self.witnesses[i].public_key_hash = pk_hash;
            self.inputs[i].signature_hash = sig_hash;
        }
        Ok(())
    }

    /// Signs a sidechain owner transaction (`sidechain_signature` + all UTXO inputs) and self-verifies.
    /// Stages mutations on a clone so `self` is left untouched if signing or verification fails.
    pub fn sign_sidechain_owner(
        &mut self,
        keypair: &ExpandedKeyPair,
        expected_addr: &str,
    ) -> Result<(), TxError> {
        if !self.tx_type.is_owner_signed_sidechain() {
            return Err(TxError::UnsupportedOwnerTxType(self.tx_type));
        }
        if self.sidechain_owner.is_empty() {
            return Err(TxError::MissingSidechainOwner);
        }
        if self.sidechain_owner != expected_addr {
            return Err(TxError::OwnerMismatch);
        }

        let mut signed = self.clone();
        let payload = signed.build_sidechain_payload_for_signing()?;
        let msg32 = sha256(&payload);
        signed.sidechain_signature =
            sign_recoverable_message(&msg32, keypair).map_err(TxError::Signing)?;

        let recovered =
            recover_signer_address_from_signed_message(&msg32, &signed.sidechain_signature, true);
        if recovered.as_deref() != Some(expected_addr) {
            return Err(TxError::Signing(
                "tx payload signature self-check failed (address mismatch)",
            ));
        }

        signed.sign_inputs(keypair)?;
        if !signed.verify(true) {
            return Err(TxError::SelfVerifyFailed);
        }
        *self = signed;
        Ok(())
    }

    pub fn verify_input(&self, input_index: usize, require_canonical: bool) -> bool {
        if self.unused_payload_field().is_some() {
            return false;
        }
        if self.is_coinbase() {
            return true;
        }
        let Some(input) = self.inputs.get(input_index) else {
            return false;
        };
        let Some(w) = self.witnesses.get(input_index) else {
            return false;
        };
        if w.signature.is_empty() || w.public_key.len() != WITNESS_PUBKEY_SIZE {
            return false;
        }
        if sha256(&w.public_key) != w.public_key_hash {
            return false;
        }
        let Ok(tx_hash) = self.compute_input_signature_message_hash() else {
            return false;
        };
        if !verify_transaction_input_detached(
            &tx_hash,
            input_index,
            &w.public_key,
            &w.signature,
            require_canonical,
        ) {
            return false;
        }
        sha256(&w.signature) == input.signature_hash
    }

    fn verify_all_inputs(&self, require_canonical: bool) -> bool {
        (0..self.inputs.len()).all(|i| self.verify_input(i, require_canonical))
    }

    pub fn verify(&self, require_canonical: bool) -> bool {
        if self.unused_payload_field().is_some() {
            return false;
        }
        if self.witness_version != WITNESS_FORMAT_VERSION_CURRENT {
            return false;
        }
        if self.witnesses.len() != self.inputs.len() {
            return false;
        }
        if self.is_coinbase() {
            return true;
        }

        if matches!(
            self.tx_type,
            TransactionType::MintSidechain
                | TransactionType::RedeemSidechain
                | TransactionType::SidechainCheckpoint
                | TransactionType::UpdateSidechainCommittee
                | TransactionType::SlashDeposit
                | TransactionType::BatchSidechainCheckpoint
                | TransactionType::InterestDistribution
        ) {
            return true;
        }

        if self.tx_type.is_owner_signed_sidechain() {
            let Ok(unsigned_payload) = self.build_sidechain_payload_for_signing() else {
                return false;
            };
            let msg32 = sha256(&unsigned_payload);
            let Some(recovered) = recover_signer_address_from_signed_message(
                &msg32,
                &self.sidechain_signature,
                require_canonical,
            ) else {
                return false;
            };
            if self.sidechain_owner.is_empty() || recovered != self.sidechain_owner {
                return false;
            }
            return self.verify_all_inputs(require_canonical);
        }

        self.verify_all_inputs(require_canonical)
    }
}
