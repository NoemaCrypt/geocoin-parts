//! ACID SQLite WAL persistence for GeoCoin Parts backend.
//!
//! Replaces Pebble + fragmented JSON files (`spent-state.json`, `custody-state.json`,
//! `seal-state.json`, `anchor-state.json`, `scans.jsonl`) with a single transactional
//! SQLite database so redemptions, scans, custody transfers, batch seals, anchor state,
//! and pending L1 checkpoint queues stay 100% crash-consistent and race-free.

use std::collections::{BTreeMap, HashMap};
use std::fs::{self, File};
use std::io::BufReader;
use std::path::Path;
use std::sync::{Mutex, MutexGuard};

use anyhow::{Context, Result, bail};
use geocoin_parts_core::{
    BatchCustody, BatchMeta, Coords, CustodyEvent, DealerZone, FinanceCustody, FinanceRedemption,
    Hash32, ScanRecord, ScanSource, evaluate, verify_claim_hash,
};
use geocoin_parts_merkle::{LEAF_DOMAIN, NODE_DOMAIN, Tree, leaf, verify_unit_proof};
use rusqlite::{Connection, OptionalExtension, TransactionBehavior, params};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use thiserror::Error;

pub const MAX_BATCH_UNITS_LOAD: usize = 5_000_000;
/// Upper bound on per-unit scan rows loaded into memory for risk evaluation.
const MAX_SCANS_EVAL: usize = 5_000;

#[derive(Debug, Error)]
pub enum RedeemError {
    #[error("unit not found")]
    UnitNotFound,
    #[error("unit already redeemed")]
    AlreadySpent,
    #[error("claim code does not match claim_hash")]
    BadClaimCode,
    #[error("merkle proof verification failed")]
    BadProof,
    #[error("internal storage error: {0}")]
    Internal(#[from] anyhow::Error),
}

#[derive(Debug, thiserror::Error)]
pub enum CustodyError {
    #[error("batch not found")]
    BatchNotFound,
    #[error("{0}")]
    HolderMismatch(String),
    #[error("storage error: {0}")]
    Internal(#[from] anyhow::Error),
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct BatchSeal {
    pub batch_id: String,
    pub checkpoint: u64,
    pub txid: String,
    pub sidechain_id: String,
    pub sealed_at: i64,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct AnchorStateRow {
    pub genesis_hash: String,
    pub namespace: String,
    pub lock_txid: String,
    #[serde(default)]
    pub register_txid: String,
    pub next_height: u64,
    pub last_l1_height: u64,
    pub registered: bool,
    pub last_anchor_root: String,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct PendingAnchorEvent {
    pub id: i64,
    pub kind: String, // "redeem" | "custody"
    pub target: String,
    pub payload_json: String,
    pub ts: i64,
}

#[derive(Clone, Debug)]
pub struct UnitStatus {
    pub found: bool,
    pub batch_id: Option<Hash32>,
    pub spent: bool,
    pub redeemed_at: Option<i64>,
}

/// Thread-safe backend store combining SQLite ACID storage with verified in-memory
/// Merkle trees for O(log N) proof generation.
pub struct BackendStore {
    conn: Mutex<Connection>,
    trees: Mutex<HashMap<Hash32, Tree>>,
    batches: Mutex<HashMap<Hash32, BatchMeta>>,
}

#[derive(Debug)]
pub enum BatchLookupError {
    AmbiguousLabel(String),
    Internal(anyhow::Error),
}

impl BackendStore {
    /// Opens (or creates) the SQLite WAL database at `db_path` (or in-memory if `None`).
    pub fn open(db_path: Option<&Path>) -> Result<Self> {
        let conn = match db_path {
            Some(p) => {
                if let Some(parent) = p.parent().filter(|d| !d.as_os_str().is_empty()) {
                    fs::create_dir_all(parent)?;
                }
                // Pre-create private 0600 file before sqlite opens it to close TOCTOU permission window.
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
                    .with_context(|| format!("open sqlite db {}", p.display()))?;
                #[cfg(unix)]
                {
                    use std::os::unix::fs::PermissionsExt;
                    let _ = fs::set_permissions(p, fs::Permissions::from_mode(0o600));
                }
                c
            }
            None => Connection::open_in_memory().context("open in-memory sqlite db")?,
        };

        conn.execute_batch(
            "PRAGMA journal_mode = WAL;
             PRAGMA synchronous = FULL;
             PRAGMA foreign_keys = ON;
             PRAGMA busy_timeout = 5000;

             CREATE TABLE IF NOT EXISTS batches (
                 batch_id TEXT PRIMARY KEY,
                 label TEXT NOT NULL,
                 batch_root TEXT NOT NULL,
                 units_count INTEGER NOT NULL,
                 item TEXT NOT NULL,
                 issue_address TEXT NOT NULL,
                 recipient_name TEXT NOT NULL,
                 recipient_address TEXT NOT NULL,
                 loaded_at INTEGER NOT NULL
             );

             CREATE TABLE IF NOT EXISTS units (
                 unit_id TEXT PRIMARY KEY,
                 batch_id TEXT NOT NULL REFERENCES batches(batch_id),
                 claim_hash TEXT NOT NULL,
                 leaf_index INTEGER NOT NULL
             );
             CREATE INDEX IF NOT EXISTS idx_units_batch ON units(batch_id, leaf_index);

             CREATE TABLE IF NOT EXISTS redemptions (
                 unit_id TEXT PRIMARY KEY REFERENCES units(unit_id),
                 batch_id TEXT NOT NULL,
                 redeemed_at INTEGER NOT NULL,
                 custody_holder TEXT NOT NULL,
                 custody_country TEXT NOT NULL,
                 risk_flags_json TEXT NOT NULL
             );
             CREATE INDEX IF NOT EXISTS idx_redemptions_batch ON redemptions(batch_id, redeemed_at, unit_id);

             CREATE TABLE IF NOT EXISTS scans (
                 id INTEGER PRIMARY KEY AUTOINCREMENT,
                 unit_id TEXT NOT NULL REFERENCES units(unit_id),
                 ts INTEGER NOT NULL,
                 lat REAL NOT NULL,
                 lon REAL NOT NULL,
                 source TEXT NOT NULL
             );
             CREATE INDEX IF NOT EXISTS idx_scans_unit ON scans(unit_id, ts, id);

             CREATE TABLE IF NOT EXISTS custody_batches (
                 batch_id TEXT PRIMARY KEY,
                 holder TEXT NOT NULL,
                 zone_json TEXT,
                 history_json TEXT NOT NULL,
                 last_change_ts INTEGER NOT NULL
             );

             CREATE TABLE IF NOT EXISTS custody_units (
                 unit_id TEXT PRIMARY KEY,
                 batch_id TEXT NOT NULL,
                 holder TEXT NOT NULL,
                 zone_json TEXT,
                 history_json TEXT NOT NULL,
                 last_change_ts INTEGER NOT NULL
             );

             CREATE TABLE IF NOT EXISTS seals (
                 batch_id TEXT PRIMARY KEY,
                 checkpoint INTEGER NOT NULL,
                 txid TEXT NOT NULL,
                 sidechain_id TEXT NOT NULL,
                 sealed_at INTEGER NOT NULL
             );

             CREATE TABLE IF NOT EXISTS anchor_state (
                 id INTEGER PRIMARY KEY CHECK (id = 1),
                 genesis_hash TEXT NOT NULL,
                 namespace TEXT NOT NULL,
                 lock_txid TEXT NOT NULL,
                 register_txid TEXT NOT NULL DEFAULT '',
                 next_height INTEGER NOT NULL,
                 last_l1_height INTEGER NOT NULL,
                 registered INTEGER NOT NULL,
                 last_anchor_root TEXT NOT NULL
             );

             CREATE TABLE IF NOT EXISTS pending_anchor_events (
                 id INTEGER PRIMARY KEY AUTOINCREMENT,
                 kind TEXT NOT NULL,
                 target TEXT NOT NULL,
                 payload_json TEXT NOT NULL,
                 ts INTEGER NOT NULL
             );",
        )
        .context("initialize backend sqlite schema")?;

        // Forward-compatible migration if opening a pre-existing DB without register_txid.
        let has_register_txid = {
            let mut stmt = conn.prepare("PRAGMA table_info(anchor_state)")?;
            let cols = stmt.query_map([], |r| r.get::<_, String>(1))?;
            let mut found = false;
            for c in cols {
                if c? == "register_txid" {
                    found = true;
                    break;
                }
            }
            found
        };
        if !has_register_txid {
            conn.execute(
                "ALTER TABLE anchor_state ADD COLUMN register_txid TEXT NOT NULL DEFAULT ''",
                [],
            )
            .context("migrate anchor_state.register_txid")?;
        }

        Ok(Self {
            conn: Mutex::new(conn),
            trees: Mutex::new(HashMap::new()),
            batches: Mutex::new(HashMap::new()),
        })
    }

    fn lock_conn(&self) -> Result<MutexGuard<'_, Connection>> {
        self.conn
            .lock()
            .map_err(|_| anyhow::anyhow!("database lock poisoned"))
    }

    fn lock_batches(&self) -> Result<MutexGuard<'_, HashMap<Hash32, BatchMeta>>> {
        self.batches
            .lock()
            .map_err(|_| anyhow::anyhow!("batches lock poisoned"))
    }

    fn lock_trees(&self) -> Result<MutexGuard<'_, HashMap<Hash32, Tree>>> {
        self.trees
            .lock()
            .map_err(|_| anyhow::anyhow!("trees lock poisoned"))
    }

    /// Loads, cryptographically verifies, and indexes a batch directory (`batch.json` + `units.csv`).
    /// - Rejects empty/oversized batches, malformed CSV, duplicate `unit_id`s, wrong `leaf_domain`,
    ///   and Merkle root mismatches **before** mutating any state.
    /// - Skips re-inserting into SQLite ONLY if BOTH `batch_root` AND `units_count` match.
    pub fn load_batch_dir(&self, dir: &Path) -> Result<BatchMeta> {
        let meta_path = dir.join("batch.json");
        let raw_meta =
            fs::read(&meta_path).with_context(|| format!("read {}", meta_path.display()))?;
        let meta: BatchMeta = serde_json::from_slice(&raw_meta)
            .with_context(|| format!("parse {}", meta_path.display()))?;

        if meta.units == 0 || meta.units > MAX_BATCH_UNITS_LOAD {
            bail!("batch {} invalid units count {}", meta.label, meta.units);
        }
        if meta.label.trim().is_empty() {
            bail!("batch {} missing label", meta.batch_id);
        }
        if meta.leaf_domain.as_bytes() != LEAF_DOMAIN {
            bail!("unsupported leaf_domain {:?}", meta.leaf_domain);
        }
        if meta.node_domain.as_bytes() != NODE_DOMAIN {
            bail!("unsupported node_domain {:?}", meta.node_domain);
        }

        let units_path = dir.join("units.csv");
        let file =
            File::open(&units_path).with_context(|| format!("open {}", units_path.display()))?;
        let mut rdr = csv::ReaderBuilder::new()
            .has_headers(true)
            .from_reader(BufReader::new(file));

        let headers = rdr.headers().context("read units.csv header")?;
        if headers.len() < 2
            || headers.get(0) != Some("unit_id_hex")
            || headers.get(1) != Some("claim_hash_hex")
        {
            bail!("unexpected units.csv header in {}", units_path.display());
        }

        let cap = meta.units.min(100_000);
        let mut units: Vec<(Hash32, Hash32)> = Vec::with_capacity(cap);
        let mut leaves: Vec<[u8; 32]> = Vec::with_capacity(cap);
        let mut seen_uids: HashMap<Hash32, ()> = HashMap::with_capacity(cap);

        for (idx, row_res) in rdr.records().enumerate() {
            if idx >= meta.units {
                bail!(
                    "batch {} units.csv has more rows than declared units ({})",
                    meta.label,
                    meta.units
                );
            }
            let rec = row_res.with_context(|| {
                format!(
                    "CSV parse error in {} row {}",
                    units_path.display(),
                    idx + 2
                )
            })?;
            if rec.len() < 2 {
                bail!("malformed row {} in {}", idx + 2, units_path.display());
            }
            let uid = Hash32::from_hex(&rec[0])
                .with_context(|| format!("bad unit_id at row {}", idx + 2))?;
            let ch = Hash32::from_hex(&rec[1])
                .with_context(|| format!("bad claim_hash at row {}", idx + 2))?;
            if seen_uids.insert(uid, ()).is_some() {
                bail!("duplicate unit_id {} in batch {}", uid, meta.label);
            }
            leaves.push(leaf(uid.as_bytes(), ch.as_bytes()));
            units.push((uid, ch));
        }

        if units.len() != meta.units {
            bail!(
                "batch {} unit count mismatch: meta={}, csv={}",
                meta.label,
                meta.units,
                units.len()
            );
        }

        // Build and verify Merkle tree BEFORE committing anything.
        let tree = Tree::new(leaves).context("build Merkle tree")?;
        if tree.root() != *meta.batch_root.as_bytes() {
            bail!(
                "batch {} Merkle root mismatch: meta={} computed={}",
                meta.label,
                meta.batch_root,
                hex::encode(tree.root())
            );
        }

        // Check in-memory duplicate batch_id.
        if self.lock_batches()?.contains_key(&meta.batch_id) {
            bail!("duplicate batch_id {}", meta.batch_id);
        }

        // Persist into SQLite atomically if not already indexed with matching root & count.
        {
            let mut conn = self.lock_conn()?;
            let bid_hex = meta.batch_id.to_hex();
            let root_hex = meta.batch_root.to_hex();

            let existing: Option<(String, i64)> = conn
                .query_row(
                    "SELECT batch_root, units_count FROM batches WHERE batch_id = ?1",
                    params![&bid_hex],
                    |r| Ok((r.get(0)?, r.get(1)?)),
                )
                .optional()?;

            let need_index = match existing {
                Some((ref r, cnt)) if r == &root_hex && cnt as usize == meta.units => false,
                Some((ref r, cnt)) => {
                    bail!(
                        "batch_id {} already exists in DB with different metadata (db root={r} units={cnt}, new root={root_hex} units={})",
                        bid_hex,
                        meta.units
                    );
                }
                None => true,
            };

            if need_index {
                let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
                let now = chrono::Utc::now().timestamp();
                tx.execute(
                    "INSERT INTO batches (batch_id, label, batch_root, units_count, item, issue_address, recipient_name, recipient_address, loaded_at)
                     VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9)",
                    params![
                        &bid_hex,
                        &meta.label,
                        &root_hex,
                        meta.units as i64,
                        &meta.item,
                        &meta.issue_address,
                        &meta.recipient_name,
                        &meta.recipient_address,
                        now
                    ],
                )?;
                {
                    let mut stmt = tx.prepare(
                        "INSERT INTO units (unit_id, batch_id, claim_hash, leaf_index) VALUES (?1, ?2, ?3, ?4)",
                    )?;
                    for (idx, (uid, ch)) in units.iter().enumerate() {
                        stmt.execute(params![uid.to_hex(), &bid_hex, ch.to_hex(), idx as i64])
                            .with_context(|| {
                                format!(
                                    "insert unit {} (possible cross-batch duplicate unit_id)",
                                    uid
                                )
                            })?;
                    }
                }
                tx.commit()?;
            }
        }

        // Only insert into in-memory caches after DB commit succeeded.
        {
            let mut trees = self.lock_trees()?;
            let mut batches = self.lock_batches()?;
            trees.insert(meta.batch_id, tree);
            batches.insert(meta.batch_id, meta.clone());
        }

        Ok(meta)
    }

    pub fn get_batch(&self, batch_id: &Hash32) -> Result<Option<BatchMeta>> {
        Ok(self.lock_batches()?.get(batch_id).cloned())
    }

    /// Resolves a batch strictly by `batch_id` when supplied (never falling back to `label`),
    /// or unambiguously by `label` when only `label` is provided.
    pub fn find_batch_by_id_or_label(
        &self,
        batch_id: Option<&str>,
        label: Option<&str>,
    ) -> std::result::Result<Option<BatchMeta>, BatchLookupError> {
        let batches = self
            .batches
            .lock()
            .map_err(|_| BatchLookupError::Internal(anyhow::anyhow!("lock poisoned")))?;
        let bid_opt = batch_id.map(str::trim).filter(|s| !s.is_empty());
        let lbl_opt = label.map(str::trim).filter(|s| !s.is_empty());

        if let Some(bid_str) = bid_opt {
            let Ok(bid) = Hash32::from_hex(bid_str) else {
                return Ok(None);
            };
            let Some(m) = batches.get(&bid) else {
                return Ok(None);
            };
            if let Some(lbl) = lbl_opt {
                if m.label != lbl {
                    return Ok(None);
                }
            }
            return Ok(Some(m.clone()));
        }

        if let Some(lbl) = lbl_opt {
            let mut matches: Vec<BatchMeta> = batches
                .values()
                .filter(|m| m.label == lbl)
                .cloned()
                .collect();
            if matches.len() > 1 {
                return Err(BatchLookupError::AmbiguousLabel(format!(
                    "multiple active batches share label {lbl:?}; specify batch_id"
                )));
            }
            return Ok(matches.pop());
        }
        Ok(None)
    }

    pub fn all_batches_sorted(&self) -> Result<Vec<BatchMeta>> {
        let batches = self
            .batches
            .lock()
            .map_err(|_| anyhow::anyhow!("lock poisoned"))?;
        let mut out: Vec<BatchMeta> = batches.values().cloned().collect();
        out.sort_by_key(|a| a.batch_id);
        Ok(out)
    }

    pub fn unit_status(&self, unit_id: &Hash32) -> Result<UnitStatus> {
        let conn = self
            .conn
            .lock()
            .map_err(|_| anyhow::anyhow!("lock poisoned"))?;
        let uid_hex = unit_id.to_hex();
        let row: Option<(String, Option<i64>)> = conn
            .query_row(
                "SELECT u.batch_id, r.redeemed_at
                 FROM units u
                 LEFT JOIN redemptions r ON r.unit_id = u.unit_id
                 WHERE u.unit_id = ?1",
                params![uid_hex],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .optional()?;
        match row {
            None => Ok(UnitStatus {
                found: false,
                batch_id: None,
                spent: false,
                redeemed_at: None,
            }),
            Some((bid_hex, redeemed_at)) => {
                let bid = Hash32::from_hex(&bid_hex).context("corrupt batch_id in DB")?;
                // Verify batch is actually loaded in active registry
                let batches = self
                    .batches
                    .lock()
                    .map_err(|_| anyhow::anyhow!("lock poisoned"))?;
                if !batches.contains_key(&bid) {
                    return Ok(UnitStatus {
                        found: false,
                        batch_id: None,
                        spent: false,
                        redeemed_at: None,
                    });
                }
                Ok(UnitStatus {
                    found: true,
                    batch_id: Some(bid),
                    spent: redeemed_at.is_some(),
                    redeemed_at,
                })
            }
        }
    }

    pub fn unit_proof(&self, unit_id: &Hash32) -> Result<Option<(Hash32, Hash32, Vec<Hash32>)>> {
        let (bid, ch) = {
            let conn = self
                .conn
                .lock()
                .map_err(|_| anyhow::anyhow!("lock poisoned"))?;
            let row: Option<(String, String)> = conn
                .query_row(
                    "SELECT batch_id, claim_hash FROM units WHERE unit_id = ?1",
                    params![unit_id.to_hex()],
                    |r| Ok((r.get(0)?, r.get(1)?)),
                )
                .optional()?;
            match row {
                Some((b, c)) => (Hash32::from_hex(&b)?, Hash32::from_hex(&c)?),
                None => return Ok(None),
            }
        };

        let trees = self
            .trees
            .lock()
            .map_err(|_| anyhow::anyhow!("lock poisoned"))?;
        let batches = self
            .batches
            .lock()
            .map_err(|_| anyhow::anyhow!("lock poisoned"))?;
        let (Some(tree), Some(meta)) = (trees.get(&bid), batches.get(&bid)) else {
            return Ok(None);
        };
        let l = leaf(unit_id.as_bytes(), ch.as_bytes());
        let Some(proof) = tree.proof(&l) else {
            return Ok(None);
        };
        Ok(Some((
            bid,
            meta.batch_root,
            proof.into_iter().map(Hash32).collect(),
        )))
    }

    /// Atomically verifies `claim_code` (constant-time) and Merkle proof, then marks the unit
    /// redeemed inside a single SQLite IMMEDIATE transaction while snapshotting custody holder,
    /// country, and risk flags at redemption time and enqueueing an L1 anchor event.
    pub fn redeem(
        &self,
        unit_id: &Hash32,
        canonical_code: &str,
        now: i64,
    ) -> Result<Hash32, RedeemError> {
        let uid_hex = unit_id.to_hex();

        // 1. Lookup unit & batch
        let (bid, expected_ch) = {
            let conn = self
                .conn
                .lock()
                .map_err(|_| RedeemError::Internal(anyhow::anyhow!("lock poisoned")))?;
            let row: Option<(String, String)> = conn
                .query_row(
                    "SELECT batch_id, claim_hash FROM units WHERE unit_id = ?1",
                    params![&uid_hex],
                    |r| Ok((r.get(0)?, r.get(1)?)),
                )
                .optional()
                .map_err(|e| RedeemError::Internal(e.into()))?;
            match row {
                Some((b, c)) => (
                    Hash32::from_hex(&b).map_err(|e| RedeemError::Internal(e.into()))?,
                    Hash32::from_hex(&c).map_err(|e| RedeemError::Internal(e.into()))?,
                ),
                None => return Err(RedeemError::UnitNotFound),
            }
        };

        // 2. Verify Merkle proof against batch_root BEFORE checking secret or mutating DB
        {
            let trees = self
                .trees
                .lock()
                .map_err(|_| RedeemError::Internal(anyhow::anyhow!("lock poisoned")))?;
            let batches = self
                .batches
                .lock()
                .map_err(|_| RedeemError::Internal(anyhow::anyhow!("lock poisoned")))?;
            let (Some(tree), Some(meta)) = (trees.get(&bid), batches.get(&bid)) else {
                return Err(RedeemError::UnitNotFound);
            };
            let l = leaf(unit_id.as_bytes(), expected_ch.as_bytes());
            let Some(proof) = tree.proof(&l) else {
                return Err(RedeemError::BadProof);
            };
            if !verify_unit_proof(
                unit_id.as_bytes(),
                expected_ch.as_bytes(),
                meta.batch_root.as_bytes(),
                &proof,
            ) {
                return Err(RedeemError::BadProof);
            }
        }

        // 3. Open IMMEDIATE transaction, check AlreadySpent BEFORE BadClaimCode (Go UX parity:
        //    redemption state is already public via GET /api/unit/{id}), then verify claim_hash.
        let mut conn = self
            .conn
            .lock()
            .map_err(|_| RedeemError::Internal(anyhow::anyhow!("lock poisoned")))?;
        let tx = conn
            .transaction_with_behavior(TransactionBehavior::Immediate)
            .map_err(|e| RedeemError::Internal(e.into()))?;

        let already: Option<i64> = tx
            .query_row(
                "SELECT redeemed_at FROM redemptions WHERE unit_id = ?1",
                params![&uid_hex],
                |r| r.get(0),
            )
            .optional()
            .map_err(|e| RedeemError::Internal(e.into()))?;
        if already.is_some() {
            return Err(RedeemError::AlreadySpent);
        }

        // 4. Constant-time claim_hash verification
        if !verify_claim_hash(unit_id, canonical_code, &expected_ch) {
            return Err(RedeemError::BadClaimCode);
        }

        let custody = load_custody_for_unit_tx(&tx, &uid_hex, &bid.to_hex())
            .map_err(RedeemError::Internal)?;
        let scans = load_scans_tx(&tx, &uid_hex).map_err(RedeemError::Internal)?;
        let (holder, country, zone_ref, since) = match &custody {
            Some(bc) => (
                bc.holder.clone(),
                bc.zone
                    .as_ref()
                    .map(|z| z.country.clone())
                    .unwrap_or_default(),
                bc.zone.as_ref(),
                Some(bc.last_change_ts),
            ),
            None => (String::new(), String::new(), None, None),
        };
        let verdict = evaluate(&scans, now, zone_ref, since);
        let flags_json =
            serde_json::to_string(&verdict.flags).map_err(|e| RedeemError::Internal(e.into()))?;

        tx.execute(
            "INSERT INTO redemptions (unit_id, batch_id, redeemed_at, custody_holder, custody_country, risk_flags_json)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
            params![&uid_hex, bid.to_hex(), now, holder, country, flags_json],
        )
        .map_err(|e| RedeemError::Internal(e.into()))?;

        let payload_json = serde_json::json!({ "unit_id": uid_hex, "ts": now }).to_string();
        tx.execute(
            "INSERT INTO pending_anchor_events (kind, target, payload_json, ts) VALUES ('redeem', ?1, ?2, ?3)",
            params![&uid_hex, payload_json, now],
        )
        .map_err(|e| RedeemError::Internal(e.into()))?;

        tx.commit().map_err(|e| RedeemError::Internal(e.into()))?;
        Ok(bid)
    }

    pub fn add_scan(&self, rec: &ScanRecord) -> Result<bool> {
        let uid_hex = rec.unit_id.to_hex();
        let bid_hex: Option<String> = {
            let conn = self
                .conn
                .lock()
                .map_err(|_| anyhow::anyhow!("lock poisoned"))?;
            conn.query_row(
                "SELECT batch_id FROM units WHERE unit_id = ?1",
                params![&uid_hex],
                |r| r.get(0),
            )
            .optional()?
        };
        let Some(bid_hex) = bid_hex else {
            return Ok(false);
        };
        let bid = Hash32::from_hex(&bid_hex)?;
        {
            let batches = self
                .batches
                .lock()
                .map_err(|_| anyhow::anyhow!("lock poisoned"))?;
            if !batches.contains_key(&bid) {
                return Ok(false);
            }
        }
        let conn = self
            .conn
            .lock()
            .map_err(|_| anyhow::anyhow!("lock poisoned"))?;
        conn.execute(
            "INSERT INTO scans (unit_id, ts, lat, lon, source) VALUES (?1, ?2, ?3, ?4, ?5)",
            params![&uid_hex, rec.ts, rec.lat, rec.lon, rec.source.as_str()],
        )?;
        Ok(true)
    }

    pub fn get_scans(&self, unit_id: &Hash32) -> Result<(Vec<ScanRecord>, usize)> {
        let conn = self.lock_conn()?;
        let uid_hex = unit_id.to_hex();
        let total: i64 = conn.query_row(
            "SELECT COUNT(*) FROM scans WHERE unit_id = ?1",
            params![&uid_hex],
            |r| r.get(0),
        )?;
        let scans = load_scans_tx(&conn, &uid_hex)?;
        Ok((scans, total.max(0) as usize))
    }

    pub fn custody_by_batch(&self, batch_id: &Hash32) -> Result<Option<BatchCustody>> {
        let conn = self
            .conn
            .lock()
            .map_err(|_| anyhow::anyhow!("lock poisoned"))?;
        load_custody_batch_tx(&conn, &batch_id.to_hex())
    }

    pub fn custody_for_unit(
        &self,
        unit_id: &Hash32,
        batch_id: &Hash32,
    ) -> Result<Option<BatchCustody>> {
        let conn = self
            .conn
            .lock()
            .map_err(|_| anyhow::anyhow!("lock poisoned"))?;
        load_custody_for_unit_tx(&conn, &unit_id.to_hex(), &batch_id.to_hex())
    }

    /// Transfers custody of an entire batch atomically and enqueues an L1 custody anchor event.
    /// Allows `"factory"` or `"factory-*"` on the initial transfer (`history.is_empty()`),
    /// and enforces strict `from == cur.holder` on every subsequent hop.
    pub fn transfer_batch_custody(
        &self,
        batch_id: &Hash32,
        from: Option<&str>,
        zone: DealerZone,
        ts: i64,
    ) -> Result<BatchCustody, CustodyError> {
        if !self
            .lock_batches()
            .map_err(CustodyError::Internal)?
            .contains_key(batch_id)
        {
            return Err(CustodyError::BatchNotFound);
        }
        let mut conn = self.lock_conn().map_err(CustodyError::Internal)?;
        let tx = conn
            .transaction_with_behavior(TransactionBehavior::Immediate)
            .map_err(|e| CustodyError::Internal(e.into()))?;
        let bid_hex = batch_id.to_hex();

        let mut cur = load_custody_batch_tx(&tx, &bid_hex)
            .map_err(CustodyError::Internal)?
            .unwrap_or(BatchCustody {
                holder: "factory".into(),
                zone: None,
                history: Vec::new(),
                last_change_ts: ts,
            });

        let ev_from = resolve_transfer_from(&cur, from)?;

        let ev = CustodyEvent {
            from: ev_from,
            to: zone.dealer_id.clone(),
            zone: zone.clone(),
            ts,
            label: bid_hex.clone(),
        };
        cur.history.push(ev);
        cur.holder = zone.dealer_id.clone();
        cur.zone = Some(zone.clone());
        cur.last_change_ts = ts;

        let zone_json =
            serde_json::to_string(&cur.zone).map_err(|e| CustodyError::Internal(e.into()))?;
        let hist_json =
            serde_json::to_string(&cur.history).map_err(|e| CustodyError::Internal(e.into()))?;
        tx.execute(
            "INSERT INTO custody_batches (batch_id, holder, zone_json, history_json, last_change_ts)
             VALUES (?1, ?2, ?3, ?4, ?5)
             ON CONFLICT(batch_id) DO UPDATE SET
               holder = excluded.holder,
               zone_json = excluded.zone_json,
               history_json = excluded.history_json,
               last_change_ts = excluded.last_change_ts",
            params![&bid_hex, &cur.holder, zone_json, hist_json, cur.last_change_ts],
        )
        .map_err(|e| CustodyError::Internal(e.into()))?;

        enqueue_custody_anchor_tx(&tx, &format!("batch:{bid_hex}"), &zone, ts)
            .map_err(CustodyError::Internal)?;

        tx.commit().map_err(|e| CustodyError::Internal(e.into()))?;
        Ok(cur)
    }

    /// Transfers custody of an individual verified unit (inherits batch history if first override).
    pub fn transfer_unit_custody(
        &self,
        unit_id: &Hash32,
        from: Option<&str>,
        zone: DealerZone,
        ts: i64,
    ) -> Result<Option<BatchCustody>, CustodyError> {
        let uid_hex = unit_id.to_hex();
        let active_batches: HashMap<Hash32, ()> = {
            let batches = self
                .batches
                .lock()
                .map_err(|_| CustodyError::Internal(anyhow::anyhow!("lock poisoned")))?;
            batches.keys().map(|&k| (k, ())).collect()
        };
        let mut conn = self
            .conn
            .lock()
            .map_err(|_| CustodyError::Internal(anyhow::anyhow!("lock poisoned")))?;
        let tx = conn
            .transaction_with_behavior(TransactionBehavior::Immediate)
            .map_err(|e| CustodyError::Internal(e.into()))?;

        let bid_hex: Option<String> = tx
            .query_row(
                "SELECT batch_id FROM units WHERE unit_id = ?1",
                params![&uid_hex],
                |r| r.get(0),
            )
            .optional()
            .map_err(|e| CustodyError::Internal(e.into()))?;
        let Some(bid_hex) = bid_hex else {
            return Ok(None);
        };
        let bid = Hash32::from_hex(&bid_hex).map_err(|e| CustodyError::Internal(e.into()))?;
        if !active_batches.contains_key(&bid) {
            return Ok(None);
        }

        let mut cur =
            match load_custody_unit_only_tx(&tx, &uid_hex).map_err(CustodyError::Internal)? {
                Some(u) => u,
                None => load_custody_batch_tx(&tx, &bid_hex)
                    .map_err(CustodyError::Internal)?
                    .unwrap_or(BatchCustody {
                        holder: "factory".into(),
                        zone: None,
                        history: Vec::new(),
                        last_change_ts: ts,
                    }),
            };

        let ev_from = resolve_transfer_from(&cur, from)?;

        let ev = CustodyEvent {
            from: ev_from,
            to: zone.dealer_id.clone(),
            zone: zone.clone(),
            ts,
            label: uid_hex.clone(),
        };
        cur.history.push(ev);
        cur.holder = zone.dealer_id.clone();
        cur.zone = Some(zone.clone());
        cur.last_change_ts = ts;

        let zone_json =
            serde_json::to_string(&cur.zone).map_err(|e| CustodyError::Internal(e.into()))?;
        let hist_json =
            serde_json::to_string(&cur.history).map_err(|e| CustodyError::Internal(e.into()))?;
        tx.execute(
            "INSERT INTO custody_units (unit_id, batch_id, holder, zone_json, history_json, last_change_ts)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6)
             ON CONFLICT(unit_id) DO UPDATE SET
               holder = excluded.holder,
               zone_json = excluded.zone_json,
               history_json = excluded.history_json,
               last_change_ts = excluded.last_change_ts",
            params![&uid_hex, &bid_hex, &cur.holder, zone_json, hist_json, cur.last_change_ts],
        )
        .map_err(|e| CustodyError::Internal(e.into()))?;

        enqueue_custody_anchor_tx(&tx, &format!("unit:{uid_hex}"), &zone, ts)
            .map_err(CustodyError::Internal)?;

        tx.commit().map_err(|e| CustodyError::Internal(e.into()))?;
        Ok(Some(cur))
    }

    /// Returns deterministically ordered redemptions (`ORDER BY redeemed_at ASC, unit_id ASC`)
    /// with custody-at-redemption and risk flags captured at redemption time — fixes CR-08 and HI-11!
    pub fn batch_redemptions(&self, batch_id: &Hash32) -> Result<Vec<FinanceRedemption>> {
        let conn = self
            .conn
            .lock()
            .map_err(|_| anyhow::anyhow!("lock poisoned"))?;
        let mut stmt = conn.prepare(
            "SELECT unit_id, redeemed_at, custody_holder, custody_country, risk_flags_json
             FROM redemptions
             WHERE batch_id = ?1
             ORDER BY redeemed_at ASC, unit_id ASC",
        )?;
        let rows = stmt.query_map(params![batch_id.to_hex()], |r| {
            let flags_str: String = r.get(4)?;
            let risk_flags: Vec<String> = serde_json::from_str(&flags_str).map_err(|e| {
                rusqlite::Error::FromSqlConversionFailure(
                    4,
                    rusqlite::types::Type::Text,
                    Box::new(e),
                )
            })?;
            Ok(FinanceRedemption {
                unit_id: r.get(0)?,
                ts: r.get(1)?,
                holder: r.get(2)?,
                country: r.get(3)?,
                risk_flags,
            })
        })?;
        let mut out = Vec::new();
        for row in rows {
            out.push(row?);
        }
        Ok(out)
    }

    /// Bounded lookup by `claim_code` alone across active batches only.
    /// Uses O(N) keyset pagination (`leaf_index > last_leaf`) in 1,000-row chunks and releases
    /// the DB mutex before hashing so concurrent reads/writes are never stalled.
    pub fn find_unit_by_code(
        &self,
        canonical_code: &str,
        max_scan: usize,
    ) -> Result<Option<(Hash32, Hash32)>> {
        const CHUNK_SIZE: usize = 1_000;
        let active_batches: Vec<Hash32> = {
            let batches = self.lock_batches()?;
            let mut ids: Vec<Hash32> = batches.keys().copied().collect();
            ids.sort();
            ids
        };

        let mut remaining = max_scan;
        for bid in active_batches {
            if remaining == 0 {
                break;
            }
            let bid_hex = bid.to_hex();
            let mut last_leaf: i64 = -1;
            while remaining > 0 {
                let take = remaining.min(CHUNK_SIZE);
                let chunk: Vec<(i64, String, String)> = {
                    let conn = self.lock_conn()?;
                    let mut stmt = conn.prepare(
                        "SELECT leaf_index, unit_id, claim_hash FROM units
                         WHERE batch_id = ?1 AND leaf_index > ?2
                         ORDER BY leaf_index ASC
                         LIMIT ?3",
                    )?;
                    let rows = stmt.query_map(params![&bid_hex, last_leaf, take as i64], |r| {
                        Ok((
                            r.get::<_, i64>(0)?,
                            r.get::<_, String>(1)?,
                            r.get::<_, String>(2)?,
                        ))
                    })?;
                    let mut buf = Vec::with_capacity(take);
                    for row in rows {
                        buf.push(row?);
                    }
                    buf
                };
                if chunk.is_empty() {
                    break;
                }
                let got = chunk.len();
                remaining = remaining.saturating_sub(got);
                if let Some((leaf_idx, _, _)) = chunk.last() {
                    last_leaf = *leaf_idx;
                }

                // Hash outside the SQLite lock so concurrent requests never block.
                for (_, u_hex, ch_hex) in chunk {
                    let Ok(uid) = Hash32::from_hex(&u_hex) else {
                        continue;
                    };
                    let Ok(ch) = Hash32::from_hex(&ch_hex) else {
                        continue;
                    };
                    if verify_claim_hash(&uid, canonical_code, &ch) {
                        return Ok(Some((uid, bid)));
                    }
                }
                if got < take {
                    break;
                }
            }
        }
        Ok(None)
    }

    pub fn get_seal(&self, batch_id: &Hash32) -> Result<Option<BatchSeal>> {
        let conn = self
            .conn
            .lock()
            .map_err(|_| anyhow::anyhow!("lock poisoned"))?;
        conn.query_row(
            "SELECT batch_id, checkpoint, txid, sidechain_id, sealed_at FROM seals WHERE batch_id = ?1",
            params![batch_id.to_hex()],
            |r| {
                Ok(BatchSeal {
                    batch_id: r.get(0)?,
                    checkpoint: r.get::<_, i64>(1)? as u64,
                    txid: r.get(2)?,
                    sidechain_id: r.get(3)?,
                    sealed_at: r.get(4)?,
                })
            },
        )
        .optional()
        .map_err(Into::into)
    }

    pub fn load_anchor_state(&self) -> Result<Option<AnchorStateRow>> {
        let conn = self
            .conn
            .lock()
            .map_err(|_| anyhow::anyhow!("lock poisoned"))?;
        conn.query_row(
            "SELECT genesis_hash, namespace, lock_txid, register_txid, next_height, last_l1_height, registered, last_anchor_root
             FROM anchor_state WHERE id = 1",
            [],
            |r| {
                Ok(AnchorStateRow {
                    genesis_hash: r.get(0)?,
                    namespace: r.get(1)?,
                    lock_txid: r.get(2)?,
                    register_txid: r.get(3)?,
                    next_height: r.get::<_, i64>(4)? as u64,
                    last_l1_height: r.get::<_, i64>(5)? as u64,
                    registered: r.get::<_, i64>(6)? != 0,
                    last_anchor_root: r.get(7)?,
                })
            },
        )
        .optional()
        .map_err(Into::into)
    }

    pub fn save_anchor_state(&self, st: &AnchorStateRow) -> Result<()> {
        let conn = self.lock_conn()?;
        upsert_anchor_state_tx(&conn, st, &st.last_anchor_root)
    }

    pub fn pending_anchor_events(&self) -> Result<Vec<PendingAnchorEvent>> {
        let conn = self
            .conn
            .lock()
            .map_err(|_| anyhow::anyhow!("lock poisoned"))?;
        let mut stmt = conn.prepare(
            "SELECT id, kind, target, payload_json, ts FROM pending_anchor_events ORDER BY id ASC",
        )?;
        let rows = stmt.query_map([], |r| {
            Ok(PendingAnchorEvent {
                id: r.get(0)?,
                kind: r.get(1)?,
                target: r.get(2)?,
                payload_json: r.get(3)?,
                ts: r.get(4)?,
            })
        })?;
        let mut out = Vec::new();
        for r in rows {
            out.push(r?);
        }
        Ok(out)
    }

    pub fn has_unsealed_batches(&self) -> Result<bool> {
        let batches = self.all_batches_sorted()?;
        let conn = self
            .conn
            .lock()
            .map_err(|_| anyhow::anyhow!("lock poisoned"))?;
        for b in batches {
            let exists: Option<i64> = conn
                .query_row(
                    "SELECT 1 FROM seals WHERE batch_id = ?1",
                    params![b.batch_id.to_hex()],
                    |r| r.get(0),
                )
                .optional()?;
            if exists.is_none() {
                return Ok(true);
            }
        }
        Ok(false)
    }

    /// Computes canonical `state_root` committing to:
    /// 1. Previous `last_anchor_root` (hash-chain continuity across L1 checkpoints)
    /// 2. ALL snapshotted pending redemptions and custody events (never drops `0..N-2`!)
    /// 3. ALL loaded batch roots sorted deterministically by `batch_id`
    ///
    /// All variable-length fields are length-prefixed (`u32` BE) to eliminate encoding ambiguity.
    pub fn compute_state_root(
        &self,
        prev_anchor_root: &str,
        events: &[PendingAnchorEvent],
    ) -> Result<String> {
        let batches = self.all_batches_sorted()?;
        let mut h = Sha256::new();
        h.update(b"geocoin:parts:state:v1");

        let write_lp = |hasher: &mut Sha256, data: &[u8]| {
            hasher.update((data.len() as u32).to_be_bytes());
            hasher.update(data);
        };

        write_lp(&mut h, prev_anchor_root.as_bytes());
        h.update((events.len() as u64).to_be_bytes());
        for ev in events {
            let mut eh = Sha256::new();
            eh.update(b"geocoin:parts:event:v1");
            write_lp(&mut eh, ev.kind.as_bytes());
            write_lp(&mut eh, ev.target.as_bytes());
            write_lp(&mut eh, ev.payload_json.as_bytes());
            eh.update(ev.ts.to_be_bytes());
            let digest: [u8; 32] = eh.finalize().into();
            h.update(digest);
        }

        h.update((batches.len() as u64).to_be_bytes());
        for b in &batches {
            h.update(b"geocoin:parts:batch:v1");
            h.update(b.batch_id.as_bytes());
            h.update(b.batch_root.as_bytes());
        }

        Ok(hex::encode(h.finalize()))
    }

    /// Atomically deletes ONLY snapshotted events (`id <= max_event_id`) and seals any
    /// unsealed batches in SQLite after L1 checkpoint broadcast succeeds.
    pub fn commit_checkpoint(
        &self,
        max_event_id: Option<i64>,
        state_root: &str,
        checkpoint_height: u64,
        txid: &str,
        sidechain_id: &str,
        anchor_state: &AnchorStateRow,
    ) -> Result<()> {
        let batches = self.all_batches_sorted()?;
        let mut conn = self
            .conn
            .lock()
            .map_err(|_| anyhow::anyhow!("lock poisoned"))?;
        let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;

        if let Some(max_id) = max_event_id {
            tx.execute(
                "DELETE FROM pending_anchor_events WHERE id <= ?1",
                params![max_id],
            )?;
        }

        let now = chrono::Utc::now().timestamp();
        for b in &batches {
            tx.execute(
                "INSERT OR IGNORE INTO seals (batch_id, checkpoint, txid, sidechain_id, sealed_at)
                 VALUES (?1, ?2, ?3, ?4, ?5)",
                params![
                    b.batch_id.to_hex(),
                    checkpoint_height as i64,
                    txid,
                    sidechain_id,
                    now
                ],
            )?;
        }

        upsert_anchor_state_tx(&tx, anchor_state, state_root)?;

        tx.commit()?;
        Ok(())
    }

    pub fn finance_custody_for_batch(&self, batch_id: &Hash32) -> Result<Option<FinanceCustody>> {
        let Some(bc) = self.custody_by_batch(batch_id)? else {
            return Ok(None);
        };
        Ok(Some(FinanceCustody {
            holder: bc.holder,
            zone: bc
                .zone
                .as_ref()
                .map(|z| z.dealer_id.clone())
                .unwrap_or_default(),
            zone_name: bc.zone.as_ref().map(|z| z.name.clone()).unwrap_or_default(),
            country: bc
                .zone
                .as_ref()
                .map(|z| z.country.clone())
                .unwrap_or_default(),
            since_ts: bc.last_change_ts,
        }))
    }
}

fn upsert_anchor_state_tx(conn: &Connection, st: &AnchorStateRow, last_root: &str) -> Result<()> {
    conn.execute(
        "INSERT INTO anchor_state (id, genesis_hash, namespace, lock_txid, register_txid, next_height, last_l1_height, registered, last_anchor_root)
         VALUES (1, ?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)
         ON CONFLICT(id) DO UPDATE SET
           genesis_hash = excluded.genesis_hash,
           namespace = excluded.namespace,
           lock_txid = excluded.lock_txid,
           register_txid = excluded.register_txid,
           next_height = excluded.next_height,
           last_l1_height = excluded.last_l1_height,
           registered = excluded.registered,
           last_anchor_root = excluded.last_anchor_root",
        params![
            &st.genesis_hash,
            &st.namespace,
            &st.lock_txid,
            &st.register_txid,
            st.next_height as i64,
            st.last_l1_height as i64,
            if st.registered { 1i64 } else { 0i64 },
            last_root
        ],
    )?;
    Ok(())
}

fn enqueue_custody_anchor_tx(
    conn: &Connection,
    target: &str,
    zone: &DealerZone,
    ts: i64,
) -> Result<()> {
    let payload_json = serde_json::json!({
        "target": target,
        "to": zone.dealer_id,
        "country": zone.country,
        "ts": ts,
    })
    .to_string();
    conn.execute(
        "INSERT INTO pending_anchor_events (kind, target, payload_json, ts) VALUES ('custody', ?1, ?2, ?3)",
        params![target, payload_json, ts],
    )?;
    Ok(())
}

fn load_scans_tx(conn: &Connection, uid_hex: &str) -> Result<Vec<ScanRecord>> {
    let uid = Hash32::from_hex(uid_hex)?;
    // Cap evaluation window to the latest MAX_SCANS_EVAL scans to guarantee bounded memory & latency.
    let mut stmt = conn.prepare(
        "SELECT ts, lat, lon, source FROM (
             SELECT ts, lat, lon, source, id FROM scans
             WHERE unit_id = ?1
             ORDER BY ts DESC, id DESC
             LIMIT ?2
         ) ORDER BY ts ASC, id ASC",
    )?;
    let rows = stmt.query_map(params![uid_hex, MAX_SCANS_EVAL as i64], |r| {
        let src: String = r.get(3)?;
        let source = if src == "dealer" {
            ScanSource::Dealer
        } else {
            ScanSource::Public
        };
        Ok(ScanRecord {
            unit_id: uid,
            ts: r.get(0)?,
            lat: r.get(1)?,
            lon: r.get(2)?,
            source,
        })
    })?;
    let mut out = Vec::new();
    for r in rows {
        out.push(r?);
    }
    Ok(out)
}

fn parse_custody_row(
    holder: String,
    zone_json: Option<String>,
    history_json: String,
    last_change_ts: i64,
) -> Result<BatchCustody> {
    let zone: Option<DealerZone> = match zone_json {
        Some(s) if !s.is_empty() && s != "null" => Some(serde_json::from_str(&s)?),
        _ => None,
    };
    let history: Vec<CustodyEvent> = serde_json::from_str(&history_json)?;
    Ok(BatchCustody {
        holder,
        zone,
        history,
        last_change_ts,
    })
}

fn load_custody_batch_tx(conn: &Connection, bid_hex: &str) -> Result<Option<BatchCustody>> {
    let row: Option<(String, Option<String>, String, i64)> = conn
        .query_row(
            "SELECT holder, zone_json, history_json, last_change_ts FROM custody_batches WHERE batch_id = ?1",
            params![bid_hex],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)),
        )
        .optional()?;
    match row {
        Some((h, z, hist, ts)) => Ok(Some(parse_custody_row(h, z, hist, ts)?)),
        None => Ok(None),
    }
}

fn load_custody_unit_only_tx(conn: &Connection, uid_hex: &str) -> Result<Option<BatchCustody>> {
    let row: Option<(String, Option<String>, String, i64)> = conn
        .query_row(
            "SELECT holder, zone_json, history_json, last_change_ts FROM custody_units WHERE unit_id = ?1",
            params![uid_hex],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)),
        )
        .optional()?;
    match row {
        Some((h, z, hist, ts)) => Ok(Some(parse_custody_row(h, z, hist, ts)?)),
        None => Ok(None),
    }
}

fn load_custody_for_unit_tx(
    conn: &Connection,
    uid_hex: &str,
    bid_hex: &str,
) -> Result<Option<BatchCustody>> {
    if let Some(u) = load_custody_unit_only_tx(conn, uid_hex)? {
        return Ok(Some(u));
    }
    load_custody_batch_tx(conn, bid_hex)
}

/// Helper to validate `DealerZone` inputs strictly at API boundaries.
pub fn validate_dealer_zone(zone: &DealerZone) -> Result<DealerZone> {
    let dealer_id = geocoin_parts_core::validate_party_name(&zone.dealer_id, 128)?;
    let country = geocoin_parts_core::CountryCode::parse(&zone.country)?;
    let coords = Coords::new(zone.lat, zone.lon)?;
    let radius = if zone.radius_km == 0.0 {
        300.0
    } else if !zone.radius_km.is_finite()
        || zone.radius_km < 0.0
        || zone.radius_km > geocoin_parts_core::risk::MAX_RADIUS_KM
    {
        bail!("zone.radius_km must be within (0, 20050]");
    } else {
        zone.radius_km
    };

    let mut clean_names = BTreeMap::new();
    for (k, v) in &zone.names {
        if matches!(k.as_str(), "ru" | "en" | "de" | "es" | "zh") {
            let trimmed: String = v.trim().chars().filter(|c| !c.is_control()).collect();
            if !trimmed.is_empty() && trimmed.chars().count() <= 128 {
                clean_names.insert(k.clone(), trimmed);
            }
        }
    }
    let clean_name: String = zone
        .name
        .trim()
        .chars()
        .filter(|c| !c.is_control())
        .take(128)
        .collect();
    let name = if clean_name.is_empty() {
        clean_names
            .get("en")
            .or_else(|| clean_names.get("ru"))
            .or_else(|| clean_names.values().next())
            .cloned()
            .unwrap_or_else(|| dealer_id.clone())
    } else {
        clean_name
    };

    Ok(DealerZone {
        dealer_id,
        country: country.to_string(),
        name,
        names: clean_names,
        lat: coords.lat,
        lon: coords.lon,
        radius_km: radius,
    })
}

fn resolve_transfer_from(cur: &BatchCustody, from: Option<&str>) -> Result<String, CustodyError> {
    if let Some(f) = from.map(str::trim).filter(|s| !s.is_empty()) {
        if f == cur.holder {
            return Ok(cur.holder.clone());
        }
        // Allow initial factory identifiers like "factory-weissach" on the first transfer
        // (matching Go parity and web-checker display rules).
        if cur.history.is_empty() && cur.holder == "factory" && f.starts_with("factory-") {
            let clean = geocoin_parts_core::validate_party_name(f, 128)
                .map_err(|e| CustodyError::HolderMismatch(format!("invalid 'from': {e}")))?;
            return Ok(clean);
        }
        return Err(CustodyError::HolderMismatch(format!(
            "custody transfer 'from' ({f}) does not match current holder ({})",
            cur.holder
        )));
    }
    Ok(cur.holder.clone())
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used)]
mod tests {
    use super::*;
    use geocoin_parts_core::canonicalize_claim_code;
    use geocoin_parts_provisioning::{ProvisionConfig, provision_batch};

    #[test]
    fn sqlite_store_redeem_finance_snapshot_and_state_root_all_events() {
        let tmp = tempfile::tempdir().expect("tmp");
        let bdir = tmp.path().join("lot-1");
        let pr = provision_batch(&ProvisionConfig {
            units: 5,
            out_dir: bdir.clone(),
            label: "lot-1".into(),
            item: "Product A".into(),
            issue_address: "Madrid".into(),
            recipient_name: "Dist ES".into(),
            recipient_address: "ES".into(),
            force: false,
        })
        .expect("provision");

        let db_path = tmp.path().join("backend.sqlite");
        let store = BackendStore::open(Some(&db_path)).expect("open");
        let meta = store.load_batch_dir(&bdir).expect("load");
        assert_eq!(meta.batch_id, pr.meta.batch_id);

        // Custody transfer to Madrid ES
        let zone_es = validate_dealer_zone(&DealerZone {
            dealer_id: "dist-madrid".into(),
            country: "ES".into(),
            name: "Madrid".into(),
            names: Default::default(),
            lat: 40.4168,
            lon: -3.7038,
            radius_km: 250.0,
        })
        .expect("zone");
        store
            .transfer_batch_custody(&meta.batch_id, Some("factory"), zone_es, 1_700_000_000)
            .expect("transfer");

        // Spoofed 'from' must be rejected
        assert!(
            store
                .transfer_batch_custody(
                    &meta.batch_id,
                    Some("wrong-holder"),
                    DealerZone {
                        dealer_id: "other".into(),
                        country: "DE".into(),
                        name: "Berlin".into(),
                        names: Default::default(),
                        lat: 52.52,
                        lon: 13.4,
                        radius_km: 200.0,
                    },
                    1_700_000_010
                )
                .is_err()
        );

        // Read first 2 units from secrets.tsv and redeem both in the same second
        let sec_lines: Vec<String> = fs::read_to_string(&pr.secrets_tsv)
            .expect("secrets")
            .lines()
            .map(String::from)
            .collect();
        let mut redeemed_uids = Vec::new();
        for line in sec_lines.iter().take(2) {
            let cols: Vec<&str> = line.split('\t').collect();
            let uid = Hash32::from_hex(cols[0]).expect("uid");
            let canon = canonicalize_claim_code(cols[1]);
            store.redeem(&uid, &canon, 1_700_000_100).expect("redeem");
            // Second redeem must fail with AlreadySpent
            assert!(matches!(
                store.redeem(&uid, &canon, 1_700_000_101),
                Err(RedeemError::AlreadySpent)
            ));
            redeemed_uids.push(uid);
        }

        // Subsequent custody change to DE must NOT retroactively alter past redemptions' ES snapshot!
        let zone_de = validate_dealer_zone(&DealerZone {
            dealer_id: "dist-berlin".into(),
            country: "DE".into(),
            name: "Berlin".into(),
            names: Default::default(),
            lat: 52.52,
            lon: 13.4,
            radius_km: 200.0,
        })
        .expect("zone de");
        store
            .transfer_batch_custody(&meta.batch_id, Some("dist-madrid"), zone_de, 1_700_000_200)
            .expect("transfer de");

        let reds = store.batch_redemptions(&meta.batch_id).expect("reds");
        assert_eq!(reds.len(), 2);
        assert!(
            reds.iter()
                .all(|r| r.country == "ES" && r.holder == "dist-madrid")
        );
        // Deterministic ordering by (ts, unit_id)
        assert!(reds[0].unit_id < reds[1].unit_id);

        // State root must depend on EVERY pending event (not just the last one!)
        let events = store.pending_anchor_events().expect("pending");
        assert_eq!(events.len(), 4); // 2 custody + 2 redeems
        let root_full = store.compute_state_root("", &events).expect("root full");
        let mut modified = events.clone();
        modified[0].ts += 1;
        let root_mod = store.compute_state_root("", &modified).expect("root mod");
        assert_ne!(root_full, root_mod);
    }

    #[test]
    fn find_batch_rejects_ambiguous_label_and_invalid_id_fallback() {
        let tmp = tempfile::tempdir().expect("tmp");
        let b1 = tmp.path().join("b1");
        let b2 = tmp.path().join("b2");
        let pr1 = provision_batch(&ProvisionConfig {
            units: 5,
            out_dir: b1.clone(),
            label: "DUP-LABEL".into(),
            item: String::new(),
            issue_address: String::new(),
            recipient_name: String::new(),
            recipient_address: String::new(),
            force: false,
        })
        .expect("p1");
        let _pr2 = provision_batch(&ProvisionConfig {
            units: 5,
            out_dir: b2.clone(),
            label: "DUP-LABEL".into(),
            item: String::new(),
            issue_address: String::new(),
            recipient_name: String::new(),
            recipient_address: String::new(),
            force: false,
        })
        .expect("p2");

        let store = BackendStore::open(None).expect("mem db");
        store.load_batch_dir(&b1).expect("load 1");
        store.load_batch_dir(&b2).expect("load 2");

        // Duplicate label alone MUST return AmbiguousLabel (never arbitrary HashMap element)
        assert!(matches!(
            store.find_batch_by_id_or_label(None, Some("DUP-LABEL")),
            Err(BatchLookupError::AmbiguousLabel(_))
        ));
        // Invalid/unknown batch_id MUST NOT fall back to label
        assert!(matches!(
            store.find_batch_by_id_or_label(Some(&"00".repeat(32)), Some("DUP-LABEL")),
            Ok(None)
        ));
        // Exact batch_id succeeds cleanly
        let found = store
            .find_batch_by_id_or_label(Some(&pr1.meta.batch_id.to_hex()), None)
            .expect("ok")
            .expect("some");
        assert_eq!(found.batch_id, pr1.meta.batch_id);
    }
}
