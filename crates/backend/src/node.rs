//! Hardened GeoCoin L1 JSON-RPC 2.0 client & accounting sidechain anchorer.
//!
//! Security & reliability guarantees:
//! - Private key is NEVER passed in CLI `argv`; `falcon-signer` receives key & payload
//!   over stdin (`--key-stdin`) with a 15-second subprocess timeout.
//! - Private key and RPC password are held in `Zeroizing<String>`.
//! - Non-loopback RPC URLs require `https://` (unless explicitly overridden for dev).
//! - HTTP redirects are disabled and RPC responses are capped at 16 MiB.
//! - All sidechain state (`genesis_hash`, `namespace`, `lock_txid`, `next_height`,
//!   `last_l1_height`, `registered`, `last_anchor_root`) is persisted atomically in SQLite
//!   so restarts never trigger duplicate `LOCK_DEPOSIT` transactions.
//! - Checkpoint v3 metadata is strictly gated behind node confirmation (`getaccountingcheckpointv3info`).

use std::path::PathBuf;
use std::process::Stdio;
use std::sync::Arc;
use std::time::Duration;

use anyhow::{Context, Result, bail};
use geocoin_parts_core::Hash32;
use rand::RngCore;
use rand::rngs::OsRng;
use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use tokio::io::AsyncWriteExt;
use tokio::process::Command;
use tokio::sync::{Mutex, Notify, RwLock};
use url::{Host, Url};
use zeroize::Zeroizing;

use crate::db::{AnchorStateRow, BackendStore};

const MAX_RPC_BODY_BYTES: usize = 16 * 1024 * 1024;
const SIGNER_TIMEOUT: Duration = Duration::from_secs(15);
const DUST_THRESHOLD_ANGLES: u64 = 1_000;
const LOCK_BASE_FEE_ANGLES: u64 = 40_000;
const LOCK_PER_INPUT_FEE_ANGLES: u64 = 20_000;
const MAX_LOCK_INPUTS: usize = 50;
const COINBASE_MATURITY: u64 = 100;
const MAX_METADATA_BYTES: usize = 512;

/// Typed RPC error separating explicit JSON-RPC error codes from transient transport failures.
#[derive(Debug, thiserror::Error)]
pub enum RpcCallError {
    #[error("RPC {method} error {code}: {message}")]
    Protocol {
        method: String,
        code: i64,
        message: String,
    },
    #[error(transparent)]
    Other(#[from] anyhow::Error),
}

/// Typed anchorer error separating normal deferrals (registration/cooldown) from hard failures.
#[derive(Debug, thiserror::Error)]
pub enum AnchorerError {
    #[error("sidechain not yet registered")]
    NotRegistered,
    #[error("anchor deferred: L1 interval >= 5 blocks required (last={last}, current={current})")]
    Cooldown { last: u64, current: u64 },
    #[error("no spendable mature UTXOs for {owner} covering {needed} angles")]
    InsufficientUtxos { owner: String, needed: u64 },
    #[error("sidechain genesis {genesis_hash} is in terminal status {status:?}")]
    TerminalStatus {
        genesis_hash: String,
        status: String,
    },
    #[error(transparent)]
    Other(#[from] anyhow::Error),
}

#[derive(Clone)]
pub struct NodeClient {
    url: String,
    user: String,
    pass: Zeroizing<String>,
    http: reqwest::Client,
    signer: PathBuf,
    priv_key: Zeroizing<String>,
}

impl NodeClient {
    pub fn new(
        raw_url: &str,
        user: String,
        pass: Zeroizing<String>,
        signer: PathBuf,
        priv_key: Zeroizing<String>,
        allow_insecure_http: bool,
    ) -> Result<Self> {
        let parsed = Url::parse(raw_url).with_context(|| format!("invalid RPC URL {raw_url:?}"))?;
        if !parsed.username().is_empty() || parsed.password().is_some() {
            bail!("RPC URL must not embed credentials in userinfo");
        }
        if parsed.fragment().is_some() {
            bail!("RPC URL must not contain a fragment");
        }
        let is_loopback = match parsed.host() {
            Some(Host::Domain(d)) => d.eq_ignore_ascii_case("localhost"),
            Some(Host::Ipv4(v4)) => v4.is_loopback(),
            Some(Host::Ipv6(v6)) => v6.is_loopback(),
            None => false,
        };
        match parsed.scheme() {
            "https" => {}
            "http" if is_loopback || allow_insecure_http => {}
            "http" => bail!(
                "refusing plaintext HTTP Basic Auth to non-loopback RPC host {raw_url:?} (use https:// or pass --allow-insecure-rpc-http)"
            ),
            other => bail!("unsupported RPC URL scheme {other:?}"),
        }
        Hash32::from_hex(priv_key.as_str())
            .context("node private key must be 32 bytes (64 hex chars)")?;

        let http = reqwest::Client::builder()
            .connect_timeout(Duration::from_secs(5))
            .timeout(Duration::from_secs(60))
            .redirect(reqwest::redirect::Policy::none())
            .build()
            .context("build RPC HTTP client")?;

        Ok(Self {
            url: parsed.to_string(),
            user,
            pass,
            http,
            signer,
            priv_key,
        })
    }

    pub async fn call_rpc<T: DeserializeOwned>(
        &self,
        method: &str,
        params: Value,
    ) -> std::result::Result<T, RpcCallError> {
        let payload = json!({
            "jsonrpc": "2.0",
            "id": 1,
            "method": method,
            "params": params,
        });
        let mut resp = self
            .http
            .post(&self.url)
            .basic_auth(&self.user, Some(self.pass.as_str()))
            .json(&payload)
            .send()
            .await
            .with_context(|| format!("RPC {method} network error"))?;

        let status = resp.status();
        if let Some(len) = resp.content_length() {
            if len > MAX_RPC_BODY_BYTES as u64 {
                return Err(RpcCallError::Other(anyhow::anyhow!(
                    "RPC {method} response exceeds {MAX_RPC_BODY_BYTES} bytes"
                )));
            }
        }
        // Stream chunk-by-chunk to bound memory even on chunked Transfer-Encoding responses.
        let mut body = Vec::new();
        while let Some(chunk) = resp
            .chunk()
            .await
            .with_context(|| format!("RPC {method} read body"))?
        {
            if body.len().saturating_add(chunk.len()) > MAX_RPC_BODY_BYTES {
                return Err(RpcCallError::Other(anyhow::anyhow!(
                    "RPC {method} response exceeds {MAX_RPC_BODY_BYTES} bytes"
                )));
            }
            body.extend_from_slice(&chunk);
        }

        #[derive(Deserialize)]
        struct RpcResp {
            result: Option<Value>,
            error: Option<RpcErr>,
        }
        #[derive(Deserialize)]
        struct RpcErr {
            code: i64,
            message: String,
        }

        let parsed: RpcResp = serde_json::from_slice(&body).with_context(|| {
            let preview = String::from_utf8_lossy(&body[..body.len().min(200)]);
            format!("RPC {method} HTTP {status} invalid JSON: {preview}")
        })?;
        if let Some(err) = parsed.error {
            return Err(RpcCallError::Protocol {
                method: method.to_string(),
                code: err.code,
                message: err.message,
            });
        }
        if !status.is_success() {
            return Err(RpcCallError::Other(anyhow::anyhow!(
                "RPC {method} returned HTTP {status}"
            )));
        }
        let result = parsed
            .result
            .filter(|v| !v.is_null())
            .ok_or_else(|| anyhow::anyhow!("RPC {method} returned null/empty result"))?;
        Ok(
            serde_json::from_value(result)
                .with_context(|| format!("RPC {method} decode result"))?,
        )
    }

    pub async fn call<T: DeserializeOwned>(&self, method: &str, params: Value) -> Result<T> {
        self.call_rpc(method, params).await.map_err(Into::into)
    }

    /// Invokes `falcon-signer` securely passing the private key and hex payload on `stdin`
    /// (`falcon-signer --key-stdin <mode>`), never via `argv`, with a bounded 15s timeout.
    async fn run_signer(&self, mode: &str, data_hex: &str) -> Result<String> {
        let mut child = Command::new(&self.signer)
            .arg("--key-stdin")
            .arg(mode)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .kill_on_drop(true)
            .spawn()
            .with_context(|| format!("spawn falcon-signer ({})", self.signer.display()))?;

        let stdin_opt = child.stdin.take();
        let priv_key = self.priv_key.clone();
        let data_owned = data_hex.to_string();

        // Wrap BOTH stdin write and wait_with_output under SIGNER_TIMEOUT; tolerate BrokenPipe
        // so stderr diagnostics from early signer exit are never masked.
        let output = tokio::time::timeout(SIGNER_TIMEOUT, async move {
            let write_fut = async move {
                if let Some(mut stdin) = stdin_opt {
                    let mut input =
                        Zeroizing::new(format!("{}\n{data_owned}\n", priv_key.as_str()));
                    if let Err(e) = stdin.write_all(input.as_bytes()).await {
                        if e.kind() != std::io::ErrorKind::BrokenPipe {
                            return Err(e);
                        }
                    }
                    let _ = stdin.shutdown().await;
                    input.clear();
                }
                Ok::<(), std::io::Error>(())
            };
            let (write_res, out_res) = tokio::join!(write_fut, child.wait_with_output());
            let out = out_res?;
            if out.status.success() {
                write_res?;
            }
            Ok::<std::process::Output, std::io::Error>(out)
        })
        .await
        .context("falcon-signer timed out")?
        .context("communicate with falcon-signer")?;

        if !output.status.success() {
            let stderr = String::from_utf8_lossy(&output.stderr);
            bail!(
                "falcon-signer {mode} failed ({:?}): {}",
                output.status.code(),
                stderr.trim()
            );
        }
        Ok(String::from_utf8_lossy(&output.stdout).trim().to_string())
    }

    pub async fn sign_payload(&self, payload_hex: &str) -> Result<String> {
        self.run_signer("payload", payload_hex).await
    }

    pub async fn sign_tx(&self, tx_hex: &str) -> Result<String> {
        self.run_signer("tx", tx_hex).await
    }

    pub async fn owner_address(&self) -> Result<String> {
        self.run_signer("addr", "").await
    }

    pub async fn checkpoint_v3_info(&self) -> Result<CheckpointV3Info> {
        self.call("getaccountingcheckpointv3info", json!([])).await
    }
}

#[derive(Clone, Debug, Deserialize, Serialize)]
pub struct CheckpointV3Info {
    #[serde(default)]
    pub ready: bool,
    #[serde(default)]
    pub enabled: bool,
    #[serde(default)]
    pub activation_height: u64,
    #[serde(default)]
    pub height: u64,
    #[serde(default)]
    pub reason: String,
}

/// Pure gate logic for Checkpoint v3 readiness (testable without live node).
pub fn check_v3_gate(metadata_v3_requested: bool, info: &CheckpointV3Info) -> Result<()> {
    if !metadata_v3_requested {
        bail!("checkpoint v3 disabled (--anchor-metadata is off)");
    }
    if !info.ready || !info.enabled {
        let reason = if info.reason.is_empty() {
            "ready=false or enabled=false"
        } else {
            &info.reason
        };
        bail!("node not ready for checkpoint v3: {reason}");
    }
    if info.activation_height > 0 && info.height < info.activation_height {
        bail!(
            "checkpoint v3 activates at height {} (current {})",
            info.activation_height,
            info.height
        );
    }
    Ok(())
}

#[derive(Clone, Debug)]
pub struct AnchorerConfig {
    pub schema_hash: String,
    pub namespace: String,
    pub chain_name: String,
    pub deposit_angles: u64,
    pub check_fee_angles: u64,
    pub unique_namespace: bool,
    pub metadata_v3: bool,
}

#[derive(Clone, Debug, Serialize)]
pub struct AnchorReceipt {
    pub state_root: String,
    pub txid: String,
    pub sidechain_id: String,
    pub checkpoint_height: u64,
}

pub struct Anchorer {
    client: NodeClient,
    store: Arc<BackendStore>,
    cfg: AnchorerConfig,
    /// Single-flight mutex serializing L1 RPC mutations without blocking state reads.
    op_mu: Mutex<()>,
    state: RwLock<AnchorStateRow>,
    flush_notify: Arc<Notify>,
}

impl Anchorer {
    pub fn load(client: NodeClient, store: Arc<BackendStore>, cfg: AnchorerConfig) -> Result<Self> {
        let state = store
            .load_anchor_state()?
            .unwrap_or_else(|| AnchorStateRow {
                genesis_hash: String::new(),
                namespace: cfg.namespace.clone(),
                lock_txid: String::new(),
                register_txid: String::new(),
                next_height: 1,
                last_l1_height: 0,
                registered: false,
                last_anchor_root: String::new(),
            });
        Ok(Self {
            client,
            store,
            cfg,
            op_mu: Mutex::new(()),
            state: RwLock::new(state),
            flush_notify: Arc::new(Notify::new()),
        })
    }

    pub fn trigger_flush(&self) {
        self.flush_notify.notify_one();
    }

    #[must_use]
    pub fn flush_notifier(&self) -> Arc<Notify> {
        self.flush_notify.clone()
    }

    pub async fn is_registered(&self) -> bool {
        self.state.read().await.registered
    }

    pub async fn v3_ready(&self) -> Result<()> {
        if !self.cfg.metadata_v3 {
            bail!("checkpoint v3 disabled (--anchor-metadata is off)");
        }
        let info = self.client.checkpoint_v3_info().await?;
        check_v3_gate(self.cfg.metadata_v3, &info)
    }

    async fn save_state_blocking(&self, st: &AnchorStateRow) -> Result<()> {
        let store = self.store.clone();
        let st_clone = st.clone();
        tokio::task::spawn_blocking(move || store.save_anchor_state(&st_clone))
            .await
            .context("save_anchor_state task panicked")??;
        *self.state.write().await = st.clone();
        Ok(())
    }

    /// Single non-blocking idempotent step toward sidechain `active` status.
    /// Persists `genesis_hash`, `namespace`, `lock_txid`, and `register_txid` atomically after
    /// each phase so restarts NEVER lock a duplicate 8 GC deposit.
    pub async fn ensure_registered_step(&self) -> std::result::Result<bool, AnchorerError> {
        let _guard = self.op_mu.lock().await;
        let mut st = self.state.read().await.clone();

        if !st.genesis_hash.is_empty() {
            #[derive(Deserialize)]
            struct GenesisInfo {
                #[serde(default)]
                status: String,
                #[serde(default)]
                checkpoint_height: Option<u64>,
            }
            // Before REGISTER_ACCOUNTING_SIDECHAIN is mined, GeoCoin L1 returns RPC_INVALID_PARAMETER (-8)
            // ("sidechain_id не найден"). Treat -8/-5 as "not registered yet" so LOCK_DEPOSIT and
            // REGISTER_ACCOUNTING_SIDECHAIN can proceed, while propagating transient transport/HTTP errors.
            match self
                .client
                .call_rpc::<GenesisInfo>("getsidechaingenesis", json!([st.genesis_hash]))
                .await
            {
                Ok(g) => {
                    let status_lc = g.status.trim().to_ascii_lowercase();
                    if status_lc == "active" {
                        let mut changed = !st.registered;
                        st.registered = true;
                        if let Some(cp_h) = g.checkpoint_height {
                            let reconciled = cp_h.saturating_add(1);
                            if reconciled > st.next_height {
                                st.next_height = reconciled;
                                changed = true;
                            }
                        }
                        if changed {
                            self.save_state_blocking(&st).await?;
                        }
                        return Ok(true);
                    }
                    if !status_lc.is_empty()
                        && !matches!(
                            status_lc.as_str(),
                            "pending" | "locking" | "unregistered" | "draft" | "init"
                        )
                    {
                        if st.registered {
                            st.registered = false;
                            self.save_state_blocking(&st).await?;
                        }
                        return Err(AnchorerError::TerminalStatus {
                            genesis_hash: st.genesis_hash.clone(),
                            status: g.status,
                        });
                    }
                    if st.registered {
                        st.registered = false;
                        self.save_state_blocking(&st).await?;
                    }
                }
                Err(RpcCallError::Protocol { code: -8 | -5, .. }) => {
                    if st.registered {
                        st.registered = false;
                        self.save_state_blocking(&st).await?;
                    }
                }
                Err(e) => {
                    return Err(AnchorerError::Other(
                        anyhow::Error::from(e).context("getsidechaingenesis"),
                    ));
                }
            }
        } else {
            if self.cfg.unique_namespace {
                let suffix = (OsRng.next_u32() & 0x00FF_FFFF) as u64;
                st.namespace = format!("{}-{suffix:06x}", self.cfg.namespace);
            } else {
                st.namespace = self.cfg.namespace.clone();
            }

            #[derive(Deserialize)]
            struct GenResp {
                genesis_hash: String,
            }
            let nonce = OsRng.next_u32();
            let gen_req = json!({
                "version": 2,
                "timestamp": chrono::Utc::now().timestamp(),
                "nonce": nonce,
                "chain_name": self.cfg.chain_name,
                "meta": "GeoCoin Parts registry",
                "sidechain_kind": "accounting",
                "schema_hash": self.cfg.schema_hash,
            });
            let genesis_resp: GenResp = self
                .client
                .call("createsidechaingenesis", json!({ "request": gen_req }))
                .await
                .context("createsidechaingenesis")?;
            st.genesis_hash = genesis_resp.genesis_hash;
            self.save_state_blocking(&st).await?;
            tracing::info!("sidechain genesis created: {}", st.genesis_hash);
        }

        let owner = self.client.owner_address().await?;

        // Verify persisted lock_txid still exists on node (clear ONLY on explicit RPC -5).
        if !st.lock_txid.is_empty() {
            match self
                .client
                .call_rpc::<Value>("getrawtransaction", json!([st.lock_txid]))
                .await
            {
                Ok(_) => {}
                Err(RpcCallError::Protocol { code: -5, .. }) => {
                    tracing::warn!(
                        "sidechain lock tx {} not found on node (-5); clearing lock_txid",
                        st.lock_txid
                    );
                    st.lock_txid.clear();
                    st.register_txid.clear();
                    self.save_state_blocking(&st).await?;
                }
                Err(e) => {
                    return Err(AnchorerError::Other(e.into()));
                }
            }
        }

        if st.lock_txid.is_empty() {
            let cur_h: u64 = self.client.call("getblockcount", json!({})).await?;
            let lock_tx = self
                .lock_deposit(&st.genesis_hash, &owner, cur_h, cur_h + 200)
                .await?;
            st.lock_txid = lock_tx;
            self.save_state_blocking(&st).await?;
            tracing::info!("LOCK_DEPOSIT broadcast: {}", st.lock_txid);
        }

        // If REGISTER_ACCOUNTING_SIDECHAIN was already broadcast, verify whether it is still
        // in mempool/chain before broadcasting a duplicate. Only clear register_txid on explicit
        // RPC -5 (not found); propagate transient transport/HTTP/other errors untouched.
        if !st.register_txid.is_empty() {
            match self
                .client
                .call_rpc::<Value>("getrawtransaction", json!([st.register_txid]))
                .await
            {
                Ok(_) => {
                    tracing::debug!(
                        "sidechain register tx {} awaiting confirmation",
                        st.register_txid
                    );
                    return Ok(false);
                }
                Err(RpcCallError::Protocol { code: -5, .. }) => {
                    tracing::warn!(
                        "sidechain register tx {} not found on node (-5); re-broadcasting",
                        st.register_txid
                    );
                    st.register_txid.clear();
                    self.save_state_blocking(&st).await?;
                }
                Err(e) => {
                    return Err(AnchorerError::Other(e.into()));
                }
            }
        }

        // Attempt registration once; only set `registered = true` once L1 confirms `status == "active"`.
        match self.register(&st.genesis_hash, &st.namespace, &owner).await {
            Ok(reg_tx) => {
                st.register_txid = reg_tx.clone();
                self.save_state_blocking(&st).await?;
                tracing::info!("REGISTER_ACCOUNTING_SIDECHAIN broadcast: {reg_tx}");
                Ok(false)
            }
            Err(err) => {
                tracing::debug!("sidechain register pending deposit confirmation: {err}");
                Err(AnchorerError::Other(err))
            }
        }
    }

    async fn lock_deposit(
        &self,
        genesis_hash: &str,
        owner: &str,
        cur_height: u64,
        unlock_height: u64,
    ) -> std::result::Result<String, AnchorerError> {
        let candidates: Vec<RpcUtxo> = match self
            .client
            .call_rpc("getaddressutxos", json!([owner]))
            .await
        {
            Ok(v) => v,
            Err(RpcCallError::Protocol { code: -32601, .. }) => {
                let all: Vec<RpcUtxo> = self
                    .client
                    .call("listunspent", json!({}))
                    .await
                    .context("listunspent fallback")?;
                all.into_iter().filter(|u| u.address == owner).collect()
            }
            Err(e) => return Err(AnchorerError::Other(e.into())),
        };

        let (selected, total_in, fee) =
            select_lock_utxos(candidates, cur_height, self.cfg.deposit_angles).ok_or_else(
                || AnchorerError::InsufficientUtxos {
                    owner: owner.to_string(),
                    needed: self
                        .cfg
                        .deposit_angles
                        .saturating_add(LOCK_BASE_FEE_ANGLES + LOCK_PER_INPUT_FEE_ANGLES),
                },
            )?;

        let need_angles = self
            .cfg
            .deposit_angles
            .checked_add(fee)
            .ok_or_else(|| anyhow::anyhow!("deposit overflow"))?;
        let change = total_in.saturating_sub(need_angles);
        // Omit dust change (<1000 angles) so it adds cleanly to fee instead of draining fee.
        let outputs = if change >= DUST_THRESHOLD_ANGLES {
            vec![json!({ "address": owner, "value": change })]
        } else {
            Vec::new()
        };
        let inputs_json: Vec<Value> = selected
            .iter()
            .map(|u| json!({ "txid": u.txid, "vout": u.vout }))
            .collect();

        #[derive(Deserialize)]
        struct LockPayload {
            tx_hex: String,
        }
        let req = json!({
            "genesis_hash": genesis_hash,
            "owner_address": owner,
            "amount": self.cfg.deposit_angles,
            "inputs": inputs_json,
            "outputs": outputs,
            "unlock_height": unlock_height,
            "validate": true,
        });
        let lock: LockPayload = self
            .client
            .call("createsidechainlockpayload", json!([req]))
            .await
            .context("createsidechainlockpayload")?;
        let signed = self.client.sign_tx(&lock.tx_hex).await?;
        self.preflight_accept(&signed, "lock").await?;
        let txid: String = self
            .client
            .call("sendrawtransaction", json!([signed]))
            .await
            .context("sendrawtransaction lock")?;
        Ok(txid)
    }

    async fn register(&self, genesis_hash: &str, namespace: &str, owner: &str) -> Result<String> {
        #[derive(Deserialize)]
        struct RegPayload {
            tx_hex: String,
            payload_to_sign_hex: String,
        }
        let req = json!({
            "genesis_hash": genesis_hash,
            "owner_address": owner,
            "namespace": namespace,
            "schema_hash": self.cfg.schema_hash,
            "committee_m": 1,
            "committee_members": [owner],
            "validate": true,
        });
        let created: RegPayload = self
            .client
            .call("createaccountingsidechainpayload", json!([req]))
            .await?;
        let sig = self
            .client
            .sign_payload(&created.payload_to_sign_hex)
            .await?;

        #[derive(Deserialize)]
        struct FinResp {
            tx_hex: String,
        }
        let fin: FinResp = self
            .client
            .call("finalizeaccountingsidechain", json!([created.tx_hex, sig]))
            .await?;
        self.preflight_accept(&fin.tx_hex, "register").await?;
        self.client
            .call("sendrawtransaction", json!([fin.tx_hex]))
            .await
    }

    async fn preflight_accept(&self, signed_hex: &str, label: &str) -> Result<()> {
        #[derive(Deserialize)]
        struct PreflightItem {
            allowed: bool,
            #[serde(default)]
            reject_reason: String,
            #[serde(default)]
            txid: String,
        }
        let pf: Vec<PreflightItem> = self
            .client
            .call("testmempoolaccept", json!([[signed_hex]]))
            .await
            .with_context(|| format!("{label} preflight RPC"))?;
        let Some(first) = pf.first() else {
            bail!("{label} preflight returned empty result");
        };
        if pf.len() != 1 || !first.allowed {
            bail!(
                "{label} preflight rejected: allowed={} reason={:?} txid={:?}",
                first.allowed,
                first.reject_reason,
                first.txid
            );
        }
        Ok(())
    }

    /// Snapshots pending SQLite anchor events, computes canonical `state_root`,
    /// broadcasts a signed L1 checkpoint, and removes ONLY the snapshotted events (`id <= max_id`).
    pub async fn flush_pending(&self) -> std::result::Result<Option<AnchorReceipt>, AnchorerError> {
        let _guard = self.op_mu.lock().await;
        let st = self.state.read().await.clone();
        if !st.registered {
            return Err(AnchorerError::NotRegistered);
        }

        let store_snap = self.store.clone();
        let prev_root = st.last_anchor_root.clone();
        let snap = tokio::task::spawn_blocking(move || -> Result<Option<(Option<i64>, String)>> {
            let events = store_snap.pending_anchor_events()?;
            let has_unsealed = store_snap.has_unsealed_batches()?;
            if events.is_empty() && !has_unsealed {
                return Ok(None);
            }
            let max_id = events.last().map(|e| e.id);
            let root = store_snap.compute_state_root(&prev_root, &events)?;
            Ok(Some((max_id, root)))
        })
        .await
        .context("anchor snapshot task panicked")??;
        let Some((max_event_id, state_root)) = snap else {
            return Ok(None);
        };

        let cur: u64 = self.client.call("getblockcount", json!({})).await?;
        if st.last_l1_height > 0 && cur < st.last_l1_height.saturating_add(5) {
            return Err(AnchorerError::Cooldown {
                last: st.last_l1_height,
                current: cur,
            });
        }

        #[derive(Deserialize)]
        struct ProofResp {
            checkpoint: String,
            checkpoint_height: u64,
            proof_hex: String,
        }
        let pf_req = json!({
            "sidechain_id": st.genesis_hash,
            "state_root": state_root,
            "checkpoint_height": st.next_height,
            "schema_hash": self.cfg.schema_hash,
        });
        let proof: ProofResp = self
            .client
            .call("createaccountingcheckpointproofv1", json!([pf_req]))
            .await
            .context("createaccountingcheckpointproofv1")?;

        let mut item = json!({
            "sidechain_id": st.genesis_hash,
            "checkpoint": proof.checkpoint,
            "checkpoint_height": proof.checkpoint_height,
            "fee": self.cfg.check_fee_angles,
            "proof_hex": proof.proof_hex,
        });

        if self.cfg.metadata_v3 {
            match self.client.checkpoint_v3_info().await {
                Ok(info) if check_v3_gate(true, &info).is_ok() => {
                    item["version"] = json!(3);
                    item["metadata"] = json!(registry_metadata(&st.namespace));
                }
                Ok(info) => {
                    tracing::warn!("checkpoint v3 blocked by node gate ({info:?}) — sending v1");
                }
                Err(e) => {
                    tracing::warn!("checkpoint v3 probe failed ({e}) — sending v1");
                }
            }
        }

        #[derive(Deserialize)]
        struct CreatedCp {
            tx_hex: String,
            payloads: Vec<CpPayload>,
        }
        #[derive(Deserialize)]
        struct CpPayload {
            payload_to_sign_hex: String,
        }

        let created: CreatedCp = self
            .client
            .call(
                "createbatchsidechaincheckpointpayload",
                json!([{ "items": [item] }]),
            )
            .await
            .context("createbatchsidechaincheckpointpayload")?;
        if created.payloads.len() != 1 {
            return Err(AnchorerError::Other(anyhow::anyhow!(
                "checkpoint payload count mismatch: expected 1, got {}",
                created.payloads.len()
            )));
        }

        let sig = self
            .client
            .sign_payload(&created.payloads[0].payload_to_sign_hex)
            .await?;

        #[derive(Deserialize)]
        struct FinResp {
            tx_hex: String,
        }
        let fin: FinResp = self
            .client
            .call(
                "finalizebatchsidechaincheckpoint",
                json!([created.tx_hex, [sig]]),
            )
            .await
            .context("finalizebatchsidechaincheckpoint")?;

        self.preflight_accept(&fin.tx_hex, "checkpoint").await?;
        let txid: String = self
            .client
            .call("sendrawtransaction", json!([fin.tx_hex]))
            .await
            .context("sendrawtransaction checkpoint")?;

        let cp_height = st.next_height;
        let mut next_st = st.clone();
        next_st.last_l1_height = cur;
        next_st.next_height = st.next_height.saturating_add(1);
        next_st.last_anchor_root = state_root.clone();

        // Commit SQLite BEFORE mutating in-memory AnchorStateRow so a DB error never desyncs state.
        let store_commit = self.store.clone();
        let root_c = state_root.clone();
        let txid_c = txid.clone();
        let next_st_c = next_st.clone();
        tokio::task::spawn_blocking(move || {
            store_commit.commit_checkpoint(
                max_event_id,
                &root_c,
                cp_height,
                &txid_c,
                &next_st_c.genesis_hash,
                &next_st_c,
            )
        })
        .await
        .context("commit_checkpoint task panicked")??;
        *self.state.write().await = next_st.clone();

        Ok(Some(AnchorReceipt {
            state_root,
            txid,
            sidechain_id: next_st.genesis_hash,
            checkpoint_height: cp_height,
        }))
    }
}

#[derive(Clone, Debug, Deserialize)]
struct RpcUtxo {
    txid: String,
    vout: u32,
    #[serde(default)]
    address: String,
    #[serde(default)]
    value: Option<u64>,
    #[serde(default)]
    amount: f64,
    #[serde(default)]
    coinbase: bool,
    #[serde(default)]
    height: u64,
    #[serde(default)]
    confirmations: Option<u64>,
}

fn utxo_angles(u: &RpcUtxo) -> Option<u64> {
    if let Some(v) = u.value {
        return (v > 0).then_some(v);
    }
    (u.amount.is_finite() && u.amount > 0.0).then(|| (u.amount * 1e8).round() as u64)
}

fn is_utxo_mature(u: &RpcUtxo, cur_height: u64) -> bool {
    if let Some(confs) = u.confirmations {
        if u.coinbase {
            confs >= COINBASE_MATURITY
        } else {
            confs >= 1
        }
    } else {
        if u.height == 0 {
            return false;
        }
        if u.coinbase {
            cur_height >= u.height.saturating_add(COINBASE_MATURITY)
        } else {
            true
        }
    }
}

/// Selects one or more mature UTXOs covering `deposit_angles + scaled_fee`
/// (preferring non-coinbase outputs and largest amounts first to minimize input count).
fn select_lock_utxos(
    candidates: Vec<RpcUtxo>,
    cur_height: u64,
    deposit_angles: u64,
) -> Option<(Vec<RpcUtxo>, u64, u64)> {
    let mut eligible: Vec<(RpcUtxo, u64)> = candidates
        .into_iter()
        .filter(|u| is_utxo_mature(u, cur_height))
        .filter_map(|u| utxo_angles(&u).map(|a| (u, a)))
        .collect();
    // Non-coinbase first, then descending value so we pick the fewest inputs.
    eligible.sort_by(|(ua, va), (ub, vb)| ua.coinbase.cmp(&ub.coinbase).then_with(|| vb.cmp(va)));

    let mut chosen = Vec::new();
    let mut sum: u64 = 0;
    for (u, amt) in eligible {
        if chosen.len() >= MAX_LOCK_INPUTS {
            break;
        }
        sum = sum.saturating_add(amt);
        chosen.push(u);
        let fee = LOCK_BASE_FEE_ANGLES
            .saturating_add(LOCK_PER_INPUT_FEE_ANGLES.saturating_mul(chosen.len() as u64));
        if sum >= deposit_angles.saturating_add(fee) {
            return Some((chosen, sum, fee));
        }
    }
    None
}

fn registry_metadata(namespace: &str) -> String {
    let ns_trimmed = namespace.trim();
    let base = if ns_trimmed.is_empty() || ns_trimmed == "parts-units" {
        json!({
            "namespace": ns_trimmed,
            "name": "GeoCoin Parts",
            "verify_url": "https://check.geocoin.network/batch/{value}",
        })
    } else {
        let mut ns = ns_trimmed.to_string();
        if ns.len() > 256 {
            let mut end = 256;
            while end > 0 && !ns.is_char_boundary(end) {
                end -= 1;
            }
            ns.truncate(end);
        }
        json!({ "namespace": ns })
    };
    let s = base.to_string();
    if s.len() <= MAX_METADATA_BYTES {
        s
    } else {
        json!({ "namespace": "parts-units" }).to_string()
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used)]
mod tests {
    use super::*;

    #[test]
    fn v3_gate_enforces_flag_ready_enabled_and_activation_height() {
        let ok_info = CheckpointV3Info {
            ready: true,
            enabled: true,
            activation_height: 100,
            height: 100,
            reason: String::new(),
        };
        assert!(check_v3_gate(true, &ok_info).is_ok());
        assert!(check_v3_gate(false, &ok_info).is_err());

        let pre_act = CheckpointV3Info {
            height: 99,
            ..ok_info.clone()
        };
        assert!(check_v3_gate(true, &pre_act).is_err());

        let not_ready = CheckpointV3Info {
            ready: false,
            ..ok_info.clone()
        };
        assert!(check_v3_gate(true, &not_ready).is_err());

        let not_enabled = CheckpointV3Info {
            enabled: false,
            ..ok_info
        };
        assert!(check_v3_gate(true, &not_enabled).is_err());
    }

    #[test]
    fn rpc_client_rejects_plaintext_non_loopback() {
        let res = NodeClient::new(
            "http://203.0.113.10:23033/",
            "admin".into(),
            Zeroizing::new("pw".into()),
            PathBuf::from("falcon-signer"),
            Zeroizing::new("00".repeat(32)),
            false,
        );
        assert!(res.is_err());

        let local = NodeClient::new(
            "http://127.0.0.1:23033/",
            "admin".into(),
            Zeroizing::new("pw".into()),
            PathBuf::from("falcon-signer"),
            Zeroizing::new("00".repeat(32)),
            false,
        );
        assert!(local.is_ok());

        // Invalid priv_key hex must fail upfront
        assert!(
            NodeClient::new(
                "http://127.0.0.1:23033/",
                "admin".into(),
                Zeroizing::new("pw".into()),
                PathBuf::from("falcon-signer"),
                Zeroizing::new("not-hex".into()),
                false,
            )
            .is_err()
        );
    }

    #[test]
    fn select_lock_utxos_accumulates_multiple_and_checks_maturity() {
        let mk =
            |txid: &str, value: u64, coinbase: bool, height: u64, confs: Option<u64>| RpcUtxo {
                txid: txid.into(),
                vout: 0,
                address: "GEO1".into(),
                value: Some(value),
                amount: 0.0,
                coinbase,
                height,
                confirmations: confs,
            };

        // 0-conf non-coinbase & immature coinbase rejected; two 4.5 GC UTXOs accumulate for 8 GC deposit + 80k fee
        let utxos = vec![
            mk("immature-cb", 900_000_000, true, 50, None),
            mk("unconf", 900_000_000, false, 0, Some(0)),
            mk("a", 450_000_000, false, 10, None),
            mk("b", 450_000_000, false, 11, None),
        ];
        let (sel, total, fee) = select_lock_utxos(utxos, 120, 800_000_000).expect("multi-utxo");
        assert_eq!(sel.len(), 2);
        assert_eq!(total, 900_000_000);
        assert_eq!(fee, LOCK_BASE_FEE_ANGLES + 2 * LOCK_PER_INPUT_FEE_ANGLES);

        // listunspent shape (confirmations=105, height=0) mature coinbase accepted
        let cb_ok = vec![mk("mature-cb", 900_000_000, true, 0, Some(105))];
        let (sel2, _, _) = select_lock_utxos(cb_ok, 0, 800_000_000).expect("mature listunspent cb");
        assert_eq!(sel2.len(), 1);

        // Metadata stays <= 512 bytes even on huge namespace
        let meta = registry_metadata(&"x".repeat(1000));
        assert!(meta.len() <= MAX_METADATA_BYTES);
    }
}
