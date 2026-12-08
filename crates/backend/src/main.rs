use std::fs;
use std::net::SocketAddr;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use anyhow::{Context, Result, bail};
use clap::Parser;
use geocoin_parts_backend::api::{AppState, ServerConfig, build_router, has_brand};
use geocoin_parts_backend::db::BackendStore;
use geocoin_parts_backend::node::{Anchorer, AnchorerConfig, NodeClient};
use ipnet::IpNet;
use zeroize::Zeroizing;

#[derive(Parser, Debug)]
#[command(
    name = "backend",
    about = "GeoCoin Parts verification backend (Rust + SQLite WAL)"
)]
struct Args {
    /// Directory containing batch subdirectories (batch.json + units.csv)
    #[arg(long = "batches", default_value = "provisioning-out")]
    batches: PathBuf,

    /// SQLite WAL database path (default: <batches>/geocoin-backend.sqlite; "memory" for in-memory)
    #[arg(long = "db")]
    db: Option<String>,

    /// HTTP listen address (loopback by default for safety)
    #[arg(long = "addr", default_value = "127.0.0.1:8087")]
    addr: SocketAddr,

    /// File containing Bearer admin token (or set GEOCOIN_ADMIN_TOKEN env)
    #[arg(long = "admin-token-file")]
    admin_token_file: Option<PathBuf>,

    /// Allow unauthenticated admin endpoints (ONLY for isolated local dev/demo)
    #[arg(long = "allow-insecure-dev-admin", default_value_t = false)]
    allow_insecure_dev_admin: bool,

    /// Enable "Demo scan" UI button (demo stands only)
    #[arg(long = "demo-scan", default_value_t = false)]
    demo_scan: bool,

    /// Brand profile for embedded web checker (e.g. cantabria)
    #[arg(long = "brand")]
    brand: Option<String>,

    /// Per-unit scan rate limit per window (0 = unlimited)
    #[arg(long = "scan-limit-unit", default_value_t = 20)]
    scan_limit_unit: usize,

    /// Per-IP scan rate limit per window (0 = unlimited)
    #[arg(long = "scan-limit-ip", default_value_t = 120)]
    scan_limit_ip: usize,

    /// Per-IP redemption rate limit per minute (0 = unlimited; default 30)
    #[arg(long = "redeem-limit-ip", default_value_t = 30)]
    redeem_limit_ip: usize,

    /// Rate-limit sliding window in seconds
    #[arg(long = "scan-limit-window-secs", default_value_t = 60)]
    scan_limit_window_secs: u64,

    /// File containing hex HMAC scanner key (>=16 bytes; or set GEOCOIN_SCAN_KEY env)
    #[arg(long = "scan-key-file")]
    scan_key_file: Option<PathBuf>,

    /// Comma-separated trusted reverse-proxy CIDRs allowed to set X-Forwarded-For / X-Real-IP
    #[arg(long = "trusted-proxies", default_value = "")]
    trusted_proxies: String,

    /// Enable L1 anchoring via GeoCoin node RPC
    #[arg(long = "anchor", default_value_t = false)]
    anchor: bool,

    /// Request Checkpoint v3 metadata (only activates if node confirms readiness)
    #[arg(long = "anchor-metadata", default_value_t = false)]
    anchor_metadata: bool,

    #[arg(long = "rpc-url", default_value = "http://127.0.0.1:23033/")]
    rpc_url: String,

    #[arg(long = "rpc-user", default_value = "admin")]
    rpc_user: String,

    #[arg(long = "rpc-pass-file", default_value = "data/rpc-admin-pass")]
    rpc_pass_file: PathBuf,

    #[arg(long = "node-key-file", default_value = "data/node-key")]
    node_key_file: PathBuf,

    /// Path to `falcon-signer` binary (defaults to sibling `falcon-signer` next to `backend`)
    #[arg(long = "signer")]
    signer: Option<PathBuf>,

    #[arg(
        long = "schema-hash",
        default_value = "1df5c03de9b074d6768d9c79a97e06f924c11c9d1fbad116ddf3621c2c9e068f"
    )]
    schema_hash: String,

    #[arg(long = "sidechain-name", default_value = "geocoin-parts-units")]
    sidechain_name: String,

    #[arg(long = "sidechain-namespace", default_value = "parts-units")]
    sidechain_namespace: String,

    #[arg(long = "unique-namespace", default_value_t = true, action = clap::ArgAction::Set)]
    unique_namespace: bool,

    /// Allow plaintext HTTP RPC to non-loopback hosts (NOT recommended)
    #[arg(long = "allow-insecure-rpc-http", default_value_t = false)]
    allow_insecure_rpc_http: bool,
}

fn read_secret_file(path: &PathBuf) -> Result<Zeroizing<String>> {
    let raw = Zeroizing::new(
        fs::read_to_string(path).with_context(|| format!("read secret file {}", path.display()))?,
    );
    let trimmed = raw.trim().to_string();
    if trimmed.is_empty() {
        bail!("secret file {} is empty", path.display());
    }
    Ok(Zeroizing::new(trimmed))
}

#[tokio::main]
async fn main() -> Result<()> {
    tracing_subscriber::fmt()
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_default_env().unwrap_or_else(|_| "info".into()),
        )
        .init();

    let args = Args::parse();
    let brand = args
        .brand
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(String::from);
    if let Some(ref b) = brand {
        if !has_brand(b) {
            bail!("brand profile {b:?} not found in embedded web/brands");
        }
    }

    let db_path = match args.db.as_deref() {
        Some("memory") | Some("none") => None,
        Some(custom) => Some(PathBuf::from(custom)),
        None => Some(args.batches.join("geocoin-backend.sqlite")),
    };

    let store = Arc::new(BackendStore::open(db_path.as_deref())?);

    // Load batches in deterministic alphabetical order.
    let mut dirs: Vec<PathBuf> = fs::read_dir(&args.batches)
        .with_context(|| format!("read batches dir {}", args.batches.display()))?
        .filter_map(|e| e.ok().map(|x| x.path()))
        .filter(|p| p.is_dir() && p.join("batch.json").is_file())
        .collect();
    dirs.sort();

    for dir in dirs {
        match store.load_batch_dir(&dir) {
            Ok(meta) => {
                tracing::info!(
                    "loaded batch {} ({}): {} units, root {}",
                    meta.batch_id,
                    meta.label,
                    meta.units,
                    meta.batch_root
                );
            }
            Err(e) => {
                tracing::warn!("skipped batch dir {}: {e}", dir.display());
            }
        }
    }

    let admin_token = if let Some(ref p) = args.admin_token_file {
        Some(read_secret_file(p)?)
    } else if let Ok(v) = std::env::var("GEOCOIN_ADMIN_TOKEN") {
        let v = Zeroizing::new(v);
        let t = v.trim().to_string();
        if t.is_empty() {
            None
        } else {
            Some(Zeroizing::new(t))
        }
    } else {
        None
    };

    let scan_key = {
        let raw_hex = if let Some(ref p) = args.scan_key_file {
            Some(read_secret_file(p)?)
        } else if let Ok(v) = std::env::var("GEOCOIN_SCAN_KEY") {
            let v = Zeroizing::new(v);
            let t = v.trim().to_string();
            if t.is_empty() {
                None
            } else {
                Some(Zeroizing::new(t))
            }
        } else {
            None
        };
        match raw_hex {
            Some(h) => {
                let bytes = hex::decode(h.as_str()).context("scan key must be valid hex")?;
                if bytes.len() < 16 {
                    bail!("scan key must be at least 16 bytes (32 hex chars)");
                }
                Some(Zeroizing::new(bytes))
            }
            None => None,
        }
    };

    let mut trusted_proxies = Vec::new();
    for part in args
        .trusted_proxies
        .split(',')
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        let net: IpNet = part
            .parse()
            .with_context(|| format!("invalid CIDR in --trusted-proxies: {part:?}"))?;
        trusted_proxies.push(net);
    }

    let anchorer = if args.anchor {
        let rpc_pass = read_secret_file(&args.rpc_pass_file)?;
        let node_key = read_secret_file(&args.node_key_file)?;
        let signer_path = match args.signer {
            Some(p) => p,
            None => std::env::current_exe()
                .ok()
                .and_then(|exe| exe.parent().map(|d| d.join("falcon-signer")))
                .filter(|p| p.is_file())
                .unwrap_or_else(|| PathBuf::from("falcon-signer")),
        };
        let client = NodeClient::new(
            &args.rpc_url,
            args.rpc_user,
            rpc_pass,
            signer_path,
            node_key,
            args.allow_insecure_rpc_http,
        )?;
        let anc = Arc::new(Anchorer::load(
            client,
            store.clone(),
            AnchorerConfig {
                schema_hash: args.schema_hash,
                namespace: args.sidechain_namespace,
                chain_name: args.sidechain_name,
                deposit_angles: 800_000_000, // 8.0 GC
                check_fee_angles: 5_000,
                unique_namespace: args.unique_namespace,
                metadata_v3: args.anchor_metadata,
            },
        )?);
        if args.anchor_metadata {
            match anc.v3_ready().await {
                Ok(()) => tracing::info!("checkpoint v3 confirmed ready by node"),
                Err(e) => tracing::warn!("checkpoint v3 blocked by node ({e}); using v1"),
            }
        }
        // Single non-blocking attempt; background loop continues cleanly.
        if let Err(e) = anc.ensure_registered_step().await {
            tracing::info!("sidechain registration pending (will retry in background): {e}");
        }
        Some(anc)
    } else {
        None
    };

    let state = Arc::new(AppState::new(
        store,
        anchorer.clone(),
        ServerConfig {
            brand,
            demo_scan: args.demo_scan,
            admin_token,
            allow_insecure_dev_admin: args.allow_insecure_dev_admin,
            scan_key,
            scan_limit_unit: args.scan_limit_unit,
            scan_limit_ip: args.scan_limit_ip,
            redeem_limit_ip: args.redeem_limit_ip,
            scan_limit_window: Duration::from_secs(args.scan_limit_window_secs.max(1)),
            trusted_proxies,
        },
    )?);

    let (shutdown_tx, shutdown_rx) = tokio::sync::watch::channel(false);

    let anchor_handle = if let Some(anc) = anchorer {
        let mut bg_rx = shutdown_rx.clone();
        let notify = anc.flush_notifier();
        Some(tokio::spawn(async move {
            let mut ticker = tokio::time::interval(Duration::from_secs(10));
            ticker.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
            loop {
                if *bg_rx.borrow() {
                    break;
                }
                tokio::select! {
                    biased;
                    _ = bg_rx.changed() => break,
                    _ = ticker.tick() => {}
                    _ = notify.notified() => {}
                }
                if !anc.is_registered().await {
                    match anc.ensure_registered_step().await {
                        Ok(true) => {}
                        Ok(false) => continue,
                        Err(e) => {
                            tracing::debug!("anchor retry (register): {e}");
                            continue;
                        }
                    }
                }
                match anc.flush_pending().await {
                    Ok(Some(r)) => tracing::info!(
                        "L1 checkpoint broadcast: txid={} h={}",
                        r.txid,
                        r.checkpoint_height
                    ),
                    Ok(None) => {}
                    Err(e) => tracing::debug!("anchor retry: {e}"),
                }
            }
        }))
    } else {
        None
    };

    let app = build_router(state);
    let listener = tokio::net::TcpListener::bind(args.addr).await?;
    tracing::info!(
        "GeoCoin Parts verification backend listening on http://{} (anchor={})",
        args.addr,
        args.anchor
    );

    axum::serve(
        listener,
        app.into_make_service_with_connect_info::<SocketAddr>(),
    )
    .with_graceful_shutdown(async move {
        shutdown_signal().await;
        let _ = shutdown_tx.send(true);
    })
    .await?;

    // Wait for any in-flight L1 broadcast + SQLite commit to finish cleanly before exit.
    if let Some(handle) = anchor_handle {
        let _ = handle.await;
    }

    Ok(())
}

async fn shutdown_signal() {
    let ctrl_c = async {
        let _ = tokio::signal::ctrl_c().await;
    };
    #[cfg(unix)]
    let terminate = async {
        match tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate()) {
            Ok(mut sig) => {
                sig.recv().await;
            }
            Err(e) => {
                tracing::error!("failed to register SIGTERM handler: {e}");
                std::future::pending::<()>().await;
            }
        }
    };
    #[cfg(not(unix))]
    let terminate = std::future::pending::<()>();

    tokio::select! {
        _ = ctrl_c => {},
        _ = terminate => {},
    }
    tracing::info!("shutdown signal received, draining connections");
}
