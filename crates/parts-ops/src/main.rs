//! Lightweight Rust operations & scripting helper (`parts-ops`) for GeoCoin Parts.
//! Replaces all ad-hoc `python3`, `jq`, and `sqlite3` CLI invocations in `scripts/*.sh`
//! with a single zero-runtime-dependency binary using workspace crates and bundled SQLite.

use std::fs::File;
use std::io::{self, BufRead, BufReader, Read};
use std::path::{Path, PathBuf};
use std::time::Duration;

use anyhow::{Context, Result, bail};
use clap::{CommandFactory, FromArgMatches, Parser, Subcommand, ValueEnum};
use geocoin_parts_core::{Money, format_money, read_secret_file};
use rand::RngCore;
use rand::rngs::OsRng;
use rusqlite::{Connection, OpenFlags, OptionalExtension};
use serde_json::{Value, json};
use zeroize::Zeroizing;

const MAX_JSON_BYTES: usize = 16 * 1024 * 1024;
const MAX_SECRET_FILE_BYTES: usize = 64 * 1024;

#[derive(Parser, Debug)]
#[command(
    name = "parts-ops",
    about = "Zero-dependency Rust helper for GeoCoin Parts shell scripts (JSON, tokens, RPC, bundled SQLite)"
)]
struct Cli {
    #[command(subcommand)]
    cmd: Cmd,
}

#[derive(Clone, Copy, Debug, ValueEnum)]
enum AnchorField {
    Status,
    Genesis,
    Json,
}

#[derive(Subcommand, Debug)]
enum Cmd {
    /// Generate a CSPRNG hex token via OsRng
    Token {
        /// Number of random bytes (default 24 -> 48 hex chars)
        #[arg(long, default_value_t = 24)]
        bytes: usize,
    },

    /// Extract a value, length, or first key from JSON (stdin or --file)
    JsonGet {
        /// Dot-separated path (e.g. "contract.tranches.0.status", ".contract.id", or "." for root)
        path: String,
        /// Optional literal final map key (for keys containing dots/colons, e.g. "bonus:accrued:x|EUR")
        #[arg(long)]
        key: Option<String>,
        /// Read JSON from file instead of stdin
        #[arg(long)]
        file: Option<PathBuf>,
        /// Fallback output if path/key is missing or null
        #[arg(long)]
        default: Option<String>,
        /// Print length of array/object/string at target
        #[arg(long, default_value_t = false, conflicts_with = "first_key")]
        len: bool,
        /// Print first key of object at target
        #[arg(long, default_value_t = false)]
        first_key: bool,
    },

    /// Pretty-print JSON from stdin
    JsonPretty,

    /// Format an integer minor amount (cents) with space thousands and comma decimal (e.g. 4800000 -> "48 000,00")
    FmtMinor {
        /// Amount in minor units (e.g. cents)
        minor: i64,
    },

    /// Validate a JSON-RPC response on stdin has null/absent error and non-null result
    RpcCheck,

    /// Build a JSON-RPC 2.0 request safely, reading sensitive params from files in exact CLI order
    RpcReq {
        /// JSON-RPC method name
        method: String,
        /// Ordered plain string params
        #[arg(long = "param")]
        params: Vec<String>,
        /// Ordered sensitive string params read from files (trimmed, zeroized after emit)
        #[arg(long = "param-file")]
        param_files: Vec<PathBuf>,
    },

    /// Extract and validate a 64-hex private key from a dumpprivkey JSON-RPC response on stdin
    RpcPrivkey,

    /// Redeem a slice of units from secrets.tsv against a verification backend API
    RedeemSlice {
        /// Verification backend base URL (e.g. http://127.0.0.1:8087)
        #[arg(long)]
        url: String,
        /// Path to secrets.tsv
        #[arg(long)]
        secrets: PathBuf,
        /// Zero-based starting data row index
        #[arg(long)]
        start: usize,
        /// Number of units to redeem
        #[arg(long)]
        count: usize,
    },

    /// Clear mutable demo tables in backend SQLite DB while preserving anchor_state/seals/batches/units
    DbResetDemo {
        /// Path to backend SQLite database
        #[arg(long)]
        db: PathBuf,
    },

    /// Query anchor_state and pending_anchor_events in backend SQLite DB (read-only)
    DbAnchorStatus {
        /// Path to backend SQLite database
        #[arg(long)]
        db: PathBuf,
        /// Output mode: status (registered:next_height:pending), genesis, or json
        #[arg(long, value_enum, default_value_t = AnchorField::Status)]
        field: AnchorField,
    },
}

enum OrderedRpcParam {
    Plain(String),
    File(PathBuf),
}

fn extract_ordered_rpc_params(matches: &clap::ArgMatches) -> Vec<OrderedRpcParam> {
    let mut indexed: Vec<(usize, OrderedRpcParam)> = Vec::new();
    if let Some(("rpc-req", sub)) = matches.subcommand() {
        if let (Some(idxs), Some(vals)) =
            (sub.indices_of("params"), sub.get_many::<String>("params"))
        {
            for (idx, val) in idxs.zip(vals) {
                indexed.push((idx, OrderedRpcParam::Plain(val.clone())));
            }
        }
        if let (Some(idxs), Some(vals)) = (
            sub.indices_of("param_files"),
            sub.get_many::<PathBuf>("param_files"),
        ) {
            for (idx, val) in idxs.zip(vals) {
                indexed.push((idx, OrderedRpcParam::File(val.clone())));
            }
        }
    }
    indexed.sort_by_key(|(idx, _)| *idx);
    indexed.into_iter().map(|(_, p)| p).collect()
}

#[tokio::main]
async fn main() -> Result<()> {
    let matches = Cli::command().get_matches();
    let ordered_rpc = extract_ordered_rpc_params(&matches);
    let cli = Cli::from_arg_matches(&matches)?;
    match cli.cmd {
        Cmd::Token { bytes } => cmd_token(bytes),
        Cmd::JsonGet {
            path,
            key,
            file,
            default,
            len,
            first_key,
        } => cmd_json_get(
            &path,
            key.as_deref(),
            file.as_deref(),
            default.as_deref(),
            len,
            first_key,
        ),
        Cmd::JsonPretty => cmd_json_pretty(),
        Cmd::FmtMinor { minor } => {
            println!("{}", format_money(Money(minor)));
            Ok(())
        }
        Cmd::RpcCheck => cmd_rpc_check(),
        Cmd::RpcReq { method, .. } => cmd_rpc_req(&method, &ordered_rpc),
        Cmd::RpcPrivkey => cmd_rpc_privkey(),
        Cmd::RedeemSlice {
            url,
            secrets,
            start,
            count,
        } => cmd_redeem_slice(&url, &secrets, start, count).await,
        Cmd::DbResetDemo { db } => cmd_db_reset_demo(&db),
        Cmd::DbAnchorStatus { db, field } => cmd_db_anchor_status(&db, field),
    }
}

fn read_bounded<R: Read>(reader: R, max_bytes: usize, label: &str) -> Result<Vec<u8>> {
    let mut buf = Vec::new();
    reader
        .take((max_bytes as u64).saturating_add(1))
        .read_to_end(&mut buf)
        .with_context(|| format!("read {label}"))?;
    if buf.len() > max_bytes {
        bail!("{label} exceeds {max_bytes} bytes");
    }
    Ok(buf)
}

fn read_json_input(file: Option<&Path>) -> Result<Value> {
    let raw = match file {
        Some(p) => {
            let f = File::open(p).with_context(|| format!("open {}", p.display()))?;
            read_bounded(f, MAX_JSON_BYTES, &p.display().to_string())?
        }
        None => read_bounded(io::stdin(), MAX_JSON_BYTES, "stdin")?,
    };
    serde_json::from_slice(&raw).context("parse JSON")
}

fn cmd_token(bytes: usize) -> Result<()> {
    if !(1..=256).contains(&bytes) {
        bail!("--bytes must be in 1..=256");
    }
    let mut buf = Zeroizing::new(vec![0u8; bytes]);
    OsRng.try_fill_bytes(&mut buf).context("OS CSPRNG failed")?;
    let hex_tok = Zeroizing::new(hex::encode(&*buf));
    println!("{}", hex_tok.as_str());
    Ok(())
}

fn resolve_json_path<'a>(
    root: &'a Value,
    path: &str,
    literal_key: Option<&str>,
) -> Option<&'a Value> {
    let mut cur = root;
    let normalized = path.strip_prefix('.').unwrap_or(path);
    if !normalized.is_empty() {
        for seg in normalized.split('.') {
            if let Some(arr) = cur.as_array() {
                let idx: usize = seg.parse().ok()?;
                cur = arr.get(idx)?;
            } else {
                cur = cur.get(seg)?;
            }
        }
    }
    if let Some(k) = literal_key {
        cur = cur.get(k)?;
    }
    Some(cur)
}

fn format_json_value(v: &Value) -> String {
    match v {
        Value::Null => String::new(),
        Value::String(s) => s.clone(),
        Value::Bool(b) => b.to_string(),
        Value::Number(n) => n.to_string(),
        other => other.to_string(),
    }
}

fn cmd_json_get(
    path: &str,
    literal_key: Option<&str>,
    file: Option<&Path>,
    default: Option<&str>,
    len_mode: bool,
    first_key_mode: bool,
) -> Result<()> {
    let root = read_json_input(file)?;
    let target = resolve_json_path(&root, path, literal_key);

    if first_key_mode {
        if let Some(Value::Object(map)) = target {
            if let Some(first) = map.keys().next() {
                println!("{first}");
                return Ok(());
            }
        }
        if let Some(def) = default {
            println!("{def}");
            return Ok(());
        }
        bail!("object at {path:?} is missing or empty");
    }

    if len_mode {
        match target {
            Some(Value::Array(a)) => {
                println!("{}", a.len());
                return Ok(());
            }
            Some(Value::Object(m)) => {
                println!("{}", m.len());
                return Ok(());
            }
            Some(Value::String(s)) => {
                println!("{}", s.chars().count());
                return Ok(());
            }
            _ => {
                if let Some(def) = default {
                    println!("{def}");
                    return Ok(());
                }
                bail!("value at {path:?} has no length");
            }
        }
    }

    match target {
        Some(v) if !v.is_null() => {
            println!("{}", format_json_value(v));
            Ok(())
        }
        _ => {
            if let Some(def) = default {
                println!("{def}");
                Ok(())
            } else {
                bail!("JSON path {path:?} not found or null");
            }
        }
    }
}

fn cmd_json_pretty() -> Result<()> {
    let val = read_json_input(None)?;
    println!("{}", serde_json::to_string_pretty(&val)?);
    Ok(())
}

fn cmd_rpc_check() -> Result<()> {
    let val = read_json_input(None)?;
    let err = val.get("error");
    if let Some(e) = err {
        if !e.is_null() {
            bail!("RPC returned error: {e}");
        }
    }
    match val.get("result") {
        Some(r) if !r.is_null() => Ok(()),
        _ => bail!("RPC response missing result"),
    }
}

fn build_rpc_request_json(method: &str, ordered: &[OrderedRpcParam]) -> Result<Zeroizing<String>> {
    let mut all_params: Vec<Value> = Vec::with_capacity(ordered.len());
    for item in ordered {
        match item {
            OrderedRpcParam::Plain(s) => all_params.push(Value::String(s.clone())),
            OrderedRpcParam::File(pf) => {
                let val = read_secret_file(pf, MAX_SECRET_FILE_BYTES)
                    .with_context(|| format!("read param file {}", pf.display()))?;
                all_params.push(Value::String(val.as_str().to_string()));
            }
        }
    }
    let req = json!({
        "jsonrpc": "2.0",
        "id": 1,
        "method": method,
        "params": all_params,
    });
    Ok(Zeroizing::new(serde_json::to_string(&req)?))
}

fn cmd_rpc_req(method: &str, ordered: &[OrderedRpcParam]) -> Result<()> {
    let serialized = build_rpc_request_json(method, ordered)?;
    println!("{}", serialized.as_str());
    Ok(())
}

fn cmd_rpc_privkey() -> Result<()> {
    let raw = Zeroizing::new(read_bounded(io::stdin(), MAX_SECRET_FILE_BYTES, "stdin")?);
    let val: Value = serde_json::from_slice(&raw).context("parse dumpprivkey response")?;
    if let Some(err) = val.get("error").filter(|v| !v.is_null()) {
        bail!("dumpprivkey RPC error: {err}");
    }
    let pk = val
        .get("result")
        .and_then(Value::as_str)
        .ok_or_else(|| anyhow::anyhow!("dumpprivkey returned non-string result"))?;
    let trimmed = Zeroizing::new(pk.trim().to_string());
    if trimmed.len() != 64 || !trimmed.bytes().all(|b| b.is_ascii_hexdigit()) {
        bail!("dumpprivkey result is not a 64-hex private key");
    }
    println!("{}", trimmed.as_str());
    Ok(())
}

async fn cmd_redeem_slice(
    base_url: &str,
    secrets_path: &Path,
    start: usize,
    count: usize,
) -> Result<()> {
    let end = start.saturating_add(count);
    let f = File::open(secrets_path).with_context(|| format!("open {}", secrets_path.display()))?;
    let reader = BufReader::new(f);

    // Stream secrets.tsv keeping ONLY the requested [start, end) slice in memory.
    let mut slice_rows: Vec<(String, Zeroizing<String>)> = Vec::with_capacity(count);
    let mut data_idx: usize = 0;
    for line_res in reader.lines() {
        let line = Zeroizing::new(line_res?);
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }
        let mut parts = trimmed.split('\t');
        let Some(u) = parts.next() else {
            continue;
        };
        let Some(c) = parts.next() else {
            continue;
        };
        if u == "unit_id_hex" {
            continue;
        }
        if data_idx >= start && data_idx < end {
            slice_rows.push((u.to_string(), Zeroizing::new(c.to_string())));
        }
        data_idx += 1;
        if data_idx >= end {
            break;
        }
    }
    if slice_rows.len() < count {
        bail!(
            "requested slice {start}..{end} exceeds {} units available in {}",
            data_idx,
            secrets_path.display()
        );
    }

    let endpoint = format!("{}/api/redeem", base_url.trim_end_matches('/'));
    let client = reqwest::Client::builder()
        .connect_timeout(Duration::from_secs(5))
        .timeout(Duration::from_secs(10))
        .redirect(reqwest::redirect::Policy::none())
        .build()?;

    let mut ok_count: usize = 0;
    for (unit_id, claim_code) in &slice_rows {
        let payload = Zeroizing::new(serde_json::to_string(&json!({
            "unit_id": unit_id,
            "claim_code": claim_code.as_str(),
        }))?);
        let resp = client
            .post(&endpoint)
            .header(reqwest::header::CONTENT_TYPE, "application/json")
            .body(payload.as_str().to_string())
            .send()
            .await
            .with_context(|| format!("POST {endpoint} for {unit_id}"))?;
        let status = resp.status();
        let raw_body = resp
            .text()
            .await
            .with_context(|| format!("read redeem response (HTTP {status}) for {unit_id}"))?;
        let body: Value = serde_json::from_str(&raw_body).with_context(|| {
            let preview: String = raw_body.chars().take(200).collect();
            format!("non-JSON redeem response (HTTP {status}) for {unit_id}: {preview:?}")
        })?;
        if !status.is_success() || body.get("ok").and_then(Value::as_bool) != Some(true) {
            bail!("redeem failed for {unit_id} (HTTP {status}): {body}");
        }
        ok_count += 1;
    }
    if ok_count > 0 {
        println!(
            "  погашено {ok_count} упаковок (индексы {start}..{})",
            start + ok_count - 1
        );
    }
    Ok(())
}

fn cmd_db_reset_demo(db: &Path) -> Result<()> {
    if !db.exists() {
        return Ok(());
    }
    let conn = Connection::open(db).with_context(|| format!("open {}", db.display()))?;
    conn.execute_batch(
        "PRAGMA busy_timeout = 5000;
         BEGIN IMMEDIATE;
         DELETE FROM scans;
         DELETE FROM redemptions;
         DELETE FROM custody_batches;
         DELETE FROM custody_units;
         DELETE FROM pending_anchor_events;
         COMMIT;",
    )
    .context("reset demo tables in backend sqlite")?;
    Ok(())
}

fn cmd_db_anchor_status(db: &Path, field: AnchorField) -> Result<()> {
    let conn = Connection::open_with_flags(
        db,
        OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX,
    )
    .with_context(|| format!("open {} (read-only)", db.display()))?;
    conn.busy_timeout(Duration::from_secs(5))?;

    #[allow(clippy::type_complexity)]
    let row: Option<(String, String, String, i64, i64, i64, String, String)> = conn
        .query_row(
            "SELECT genesis_hash, lock_txid, register_txid, registered, next_height, last_l1_height, last_anchor_root, namespace
             FROM anchor_state WHERE id = 1",
            [],
            |r| {
                Ok((
                    r.get(0)?,
                    r.get(1)?,
                    r.get(2)?,
                    r.get(3)?,
                    r.get(4)?,
                    r.get(5)?,
                    r.get(6)?,
                    r.get(7)?,
                ))
            },
        )
        .optional()?;

    match field {
        AnchorField::Status => {
            let pend: i64 =
                conn.query_row("SELECT COUNT(*) FROM pending_anchor_events", [], |r| {
                    r.get(0)
                })?;
            let (reg, next_h) = row.as_ref().map_or((0, 0), |r| (r.3, r.4));
            println!("{reg}:{next_h}:{pend}");
        }
        AnchorField::Genesis => {
            let Some((genesis, ..)) = row else {
                bail!("anchor_state not initialized");
            };
            if genesis.is_empty() {
                bail!("anchor_state.genesis_hash is empty");
            }
            println!("{genesis}");
        }
        AnchorField::Json => {
            let Some((
                genesis_hash,
                lock_txid,
                register_txid,
                registered,
                next_height,
                last_l1_height,
                last_anchor_root,
                namespace,
            )) = row
            else {
                bail!("anchor_state not initialized");
            };
            let obj = json!({
                "genesis_hash": genesis_hash,
                "lock_txid": lock_txid,
                "register_txid": register_txid,
                "registered": registered,
                "next_height": next_height,
                "last_l1_height": last_l1_height,
                "last_anchor_root": last_anchor_root,
                "namespace": namespace,
            });
            println!("{obj}");
        }
    }
    Ok(())
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used)]
mod tests {
    use super::*;

    #[test]
    fn json_path_resolution_handles_nested_arrays_leading_dot_and_literal_keys() {
        let doc = json!({
            "contract": {
                "tranches": [
                    { "status": "payable", "amount": 720000 }
                ]
            },
            "balances": {
                "bonus:accrued:farmacias-madrid|EUR": 0
            },
            "flags": ["geo_velocity"]
        });
        assert_eq!(
            resolve_json_path(&doc, "contract.tranches.0.status", None)
                .map(format_json_value)
                .as_deref(),
            Some("payable")
        );
        assert_eq!(
            resolve_json_path(&doc, ".contract.tranches.0.status", None)
                .map(format_json_value)
                .as_deref(),
            Some("payable")
        );
        assert_eq!(
            resolve_json_path(&doc, "balances", Some("bonus:accrued:farmacias-madrid|EUR"))
                .map(format_json_value)
                .as_deref(),
            Some("0")
        );
        assert_eq!(
            resolve_json_path(&doc, "flags", None)
                .map(format_json_value)
                .as_deref(),
            Some("[\"geo_velocity\"]")
        );
    }

    #[test]
    fn rpc_req_preserves_interleaved_param_and_param_file_order() {
        let tmp = tempfile::tempdir().unwrap();
        let pf = tmp.path().join("secret.txt");
        std::fs::write(&pf, "  s3cr3t  \n").unwrap();

        let matches = Cli::command()
            .try_get_matches_from([
                "parts-ops",
                "rpc-req",
                "customrpc",
                "--param-file",
                pf.to_str().unwrap(),
                "--param",
                "second",
                "--param",
                "third",
            ])
            .unwrap();
        let ordered = extract_ordered_rpc_params(&matches);
        let raw = build_rpc_request_json("customrpc", &ordered).unwrap();
        let parsed: Value = serde_json::from_str(&raw).unwrap();
        assert_eq!(parsed["params"], json!(["s3cr3t", "second", "third"]));
    }

    #[test]
    fn db_anchor_and_reset_work_with_bundled_sqlite() {
        let tmp = tempfile::tempdir().unwrap();
        let db = tmp.path().join("backend.sqlite");
        // Read-only status on nonexistent DB must fail cleanly without creating a file!
        assert!(cmd_db_anchor_status(&db, AnchorField::Status).is_err());
        assert!(!db.exists());

        let conn = Connection::open(&db).unwrap();
        conn.execute_batch(
            "CREATE TABLE anchor_state (
                id INTEGER PRIMARY KEY, genesis_hash TEXT, lock_txid TEXT, register_txid TEXT,
                registered INTEGER, next_height INTEGER, last_l1_height INTEGER,
                last_anchor_root TEXT, namespace TEXT
             );
             CREATE TABLE scans (id INTEGER PRIMARY KEY);
             CREATE TABLE redemptions (id INTEGER PRIMARY KEY);
             CREATE TABLE custody_batches (id INTEGER PRIMARY KEY);
             CREATE TABLE custody_units (id INTEGER PRIMARY KEY);
             CREATE TABLE pending_anchor_events (id INTEGER PRIMARY KEY);
             INSERT INTO anchor_state VALUES (1, 'abcd', 'l1', 'r1', 1, 3, 100, 'root', 'parts-units');
             INSERT INTO scans VALUES (1);
             INSERT INTO redemptions VALUES (1);
             INSERT INTO pending_anchor_events VALUES (1);",
        )
        .unwrap();
        drop(conn);

        cmd_db_reset_demo(&db).unwrap();
        let conn = Connection::open(&db).unwrap();
        let scans: i64 = conn
            .query_row("SELECT COUNT(*) FROM scans", [], |r| r.get(0))
            .unwrap();
        let reg: i64 = conn
            .query_row("SELECT registered FROM anchor_state WHERE id=1", [], |r| {
                r.get(0)
            })
            .unwrap();
        assert_eq!(scans, 0);
        assert_eq!(reg, 1);
    }
}
