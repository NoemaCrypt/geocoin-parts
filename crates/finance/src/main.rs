use std::fs;
use std::net::SocketAddr;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use anyhow::{Context, Result, bail};
use clap::Parser;
use geocoin_parts_finance::api::{FinanceServerState, build_router};
use geocoin_parts_finance::engine::FinanceEngine;
use geocoin_parts_finance::source::{BackendSource, BatchSource, DemoSource};
use zeroize::Zeroizing;

#[derive(Parser, Debug)]
#[command(
    name = "finance",
    about = "GeoCoin Parts financial contour (Rust + SQLite WAL)"
)]
struct Args {
    /// HTTP listen address (loopback by default for security)
    #[arg(long = "addr", default_value = "127.0.0.1:8091")]
    addr: SocketAddr,

    /// Data directory for SQLite ledger and settlement reports
    #[arg(long = "data", default_value = "data/finance")]
    data: PathBuf,

    /// Verification backend base URL (empty or with --demo uses synthetic demo source)
    #[arg(long = "backend", default_value = "http://127.0.0.1:8087")]
    backend: String,

    /// File containing Bearer token used when polling backend's /api/batch/{id}/finance
    #[arg(long = "backend-token-file")]
    backend_token_file: Option<PathBuf>,

    /// File containing Bearer token protecting finance API (or set GEOCOIN_FINANCE_TOKEN env)
    #[arg(long = "admin-token-file")]
    admin_token_file: Option<PathBuf>,

    /// Allow unauthenticated API access for local dev stands
    #[arg(long = "allow-insecure-dev", default_value_t = false)]
    allow_insecure_dev: bool,

    /// Enable standalone demo mode (synthetic batch DEMO-LOT-0001 + UI simulation controls)
    #[arg(long = "demo", default_value_t = false)]
    demo: bool,

    /// Allow plaintext HTTP with Bearer token to non-loopback backend (NOT recommended)
    #[arg(long = "allow-insecure-backend-http", default_value_t = false)]
    allow_insecure_backend_http: bool,

    /// Polling interval in seconds (clamped to >= 1)
    #[arg(long = "poll", default_value_t = 5)]
    poll_secs: u64,
}

fn read_secret_file(p: &PathBuf) -> Result<Zeroizing<String>> {
    let raw =
        Zeroizing::new(fs::read_to_string(p).with_context(|| format!("read {}", p.display()))?);
    let trimmed = raw.trim().to_string();
    if trimmed.is_empty() {
        bail!("secret file {} is empty", p.display());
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
    fs::create_dir_all(&args.data)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = fs::set_permissions(&args.data, fs::Permissions::from_mode(0o700));
    }

    // Decouple demo source selection from demo UI/mutation privilege (`args.demo`).
    let use_demo_source = args.demo || args.backend.trim().is_empty();
    let (source, source_label) = if use_demo_source {
        (
            Arc::new(BatchSource::Demo(DemoSource::new())),
            "demo".to_string(),
        )
    } else {
        let backend_tok = if let Some(ref p) = args.backend_token_file {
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
        let bs = BackendSource::new(&args.backend, backend_tok, args.allow_insecure_backend_http)?;
        (Arc::new(BatchSource::Backend(bs)), args.backend.clone())
    };

    let admin_token = if let Some(ref p) = args.admin_token_file {
        Some(read_secret_file(p)?)
    } else if let Ok(v) = std::env::var("GEOCOIN_FINANCE_TOKEN") {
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

    if admin_token.is_none()
        && (args.allow_insecure_dev || args.demo)
        && !args.addr.ip().is_loopback()
    {
        bail!(
            "refusing to bind unauthenticated --demo / --allow-insecure-dev finance API on non-loopback address {} (configure --admin-token-file / GEOCOIN_FINANCE_TOKEN or bind to 127.0.0.1)",
            args.addr
        );
    }

    let db_path = args.data.join("finance.sqlite");
    let reports_dir = args.data.join("reports");
    let eng = Arc::new(FinanceEngine::open(Some(&db_path), reports_dir, source)?);

    let (shutdown_tx, shutdown_rx) = tokio::sync::watch::channel(false);
    let poll_dur = Duration::from_secs(args.poll_secs.max(1));
    let bg_handle = {
        let eng_bg = eng.clone();
        let mut bg_rx = shutdown_rx.clone();
        tokio::spawn(async move {
            let mut ticker = tokio::time::interval(poll_dur);
            ticker.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
            loop {
                if *bg_rx.borrow() {
                    break;
                }
                tokio::select! {
                    biased;
                    _ = bg_rx.changed() => break,
                    _ = ticker.tick() => {
                        if let Err(e) = eng_bg.reconcile_all_cancellable(&mut bg_rx).await {
                            tracing::warn!("background reconcile error: {e}");
                        }
                    }
                }
            }
        })
    };

    let state = Arc::new(FinanceServerState {
        eng,
        demo: args.demo,
        source_label,
        admin_token,
        allow_insecure_dev: args.allow_insecure_dev,
    });
    let app = build_router(state);
    let listener = tokio::net::TcpListener::bind(args.addr).await?;
    tracing::info!(
        "GeoCoin Parts finance contour listening on http://{} (demo={})",
        args.addr,
        args.demo
    );

    axum::serve(listener, app)
        .with_graceful_shutdown(async move {
            shutdown_signal().await;
            let _ = shutdown_tx.send(true);
        })
        .await?;

    let _ = bg_handle.await;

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
}
