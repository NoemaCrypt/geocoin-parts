//! Local web UI server for `batch-studio serve`:
//! - Strictly loopback-only (`127.0.0.1` / `::1`)
//! - Strict `Host` header allowlist middleware on ALL routes (blocks DNS rebinding)
//! - Per-session random CSRF token (`X-Studio-Token`) + `Sec-Fetch-Site` + `Origin` checks
//!   enforced BEFORE JSON deserialization
//! - Uses directory basename (`dir`) for labels / deploy / shred so batches where `dir != label`
//!   always resolve cleanly and never silently no-op

use std::net::SocketAddr;
use std::path::PathBuf;
use std::sync::Arc;

use anyhow::{Result, bail};
use axum::body::Bytes;
use axum::extract::{DefaultBodyLimit, Request, State};
use axum::http::{HeaderMap, HeaderValue, StatusCode, header};
use axum::middleware::{self, Next};
use axum::response::{Html, IntoResponse, Response};
use axum::routing::{get, post};
use axum::{Json, Router};
use geocoin_parts_core::validate_batch_label;
use geocoin_parts_labelgen::{Brand, LabelgenConfig, generate_labels, validate_public_url};
use geocoin_parts_provisioning::{ProvisionConfig, provision_batch};
use rand::RngCore;
use rand::rngs::OsRng;
use serde::{Deserialize, Serialize};
use subtle::ConstantTimeEq;

use geocoin_parts_batch_studio::{
    DeployConfig, deploy_public_batch, ensure_real_dir, list_secret_artifacts, shred_batch_secrets,
    stage_public_upload,
};

const MAX_WEB_LABEL_RENDER: usize = 10_000;

struct StudioState {
    work_dir: PathBuf,
    csrf_token: String,
    bind_addr: String,
    allowed_hosts: Vec<String>,
}

#[derive(Deserialize)]
struct GenerateReq {
    label: String,
    units: usize,
    #[serde(default)]
    item: String,
    #[serde(default)]
    issue_address: String,
    #[serde(default)]
    recipient_name: String,
    #[serde(default)]
    recipient_address: String,
    #[serde(default)]
    brand: String,
    #[serde(default)]
    public_url: String,
    #[serde(default)]
    render_labels: bool,
    #[serde(default)]
    label_limit: usize,
    #[serde(default)]
    allow_http: bool,
}

#[derive(Deserialize)]
struct LabelsReq {
    dir: String,
    #[serde(default)]
    brand: String,
    #[serde(default)]
    public_url: String,
    #[serde(default)]
    limit: usize,
    #[serde(default)]
    allow_http: bool,
}

#[derive(Deserialize)]
struct DeployReq {
    dir: String,
    host: String,
    remote_dir: String,
    #[serde(default)]
    ssh_key: String,
    #[serde(default)]
    known_hosts: String,
    #[serde(default)]
    restart_service: String,
    #[serde(default)]
    allow_overwrite_remote: bool,
}

#[derive(Deserialize)]
struct ShredReq {
    dir: String,
}

#[derive(Serialize)]
struct ApiErr {
    ok: bool,
    error: String,
}

fn err_resp(code: StatusCode, msg: impl Into<String>) -> Response {
    sec_headers(
        (
            code,
            Json(ApiErr {
                ok: false,
                error: msg.into(),
            }),
        )
            .into_response(),
    )
}

fn sec_headers(mut resp: Response) -> Response {
    let h = resp.headers_mut();
    h.insert(
        header::X_CONTENT_TYPE_OPTIONS,
        HeaderValue::from_static("nosniff"),
    );
    h.insert(header::X_FRAME_OPTIONS, HeaderValue::from_static("DENY"));
    h.insert(
        header::REFERRER_POLICY,
        HeaderValue::from_static("no-referrer"),
    );
    h.insert(
        header::CACHE_CONTROL,
        HeaderValue::from_static("no-store, max-age=0"),
    );
    h.insert(
        header::CONTENT_SECURITY_POLICY,
        HeaderValue::from_static(
            "default-src 'self'; script-src 'self' 'unsafe-inline'; style-src 'self' 'unsafe-inline'; connect-src 'self'; object-src 'none'; base-uri 'none'; form-action 'none'; frame-ancestors 'none'",
        ),
    );
    resp
}

/// Middleware enforcing a strict `Host` header allowlist (`127.0.0.1:<port>`, `[::1]:<port>`,
/// `localhost:<port>`) on EVERY route (including `GET /`) to neutralize DNS rebinding attacks.
async fn host_and_headers_middleware(
    State(state): State<Arc<StudioState>>,
    req: Request,
    next: Next,
) -> Response {
    let host = req
        .headers()
        .get(header::HOST)
        .and_then(|v| v.to_str().ok())
        .map(str::trim)
        .unwrap_or("");
    if !state
        .allowed_hosts
        .iter()
        .any(|h| h.eq_ignore_ascii_case(host))
    {
        return err_resp(
            StatusCode::FORBIDDEN,
            "Host header rejected (loopback access only)",
        );
    }
    sec_headers(next.run(req).await)
}

fn verify_csrf(state: &StudioState, headers: &HeaderMap) -> Result<(), Response> {
    let ct = headers
        .get(header::CONTENT_TYPE)
        .and_then(|v| v.to_str().ok())
        .unwrap_or("");
    if !ct.to_ascii_lowercase().starts_with("application/json") {
        return Err(err_resp(
            StatusCode::UNSUPPORTED_MEDIA_TYPE,
            "Content-Type: application/json required",
        ));
    }
    if let Some(sfs) = headers.get("sec-fetch-site").and_then(|v| v.to_str().ok()) {
        if sfs != "same-origin" && sfs != "none" {
            return Err(err_resp(
                StatusCode::FORBIDDEN,
                "cross-site request blocked",
            ));
        }
    }
    if let Some(origin) = headers.get(header::ORIGIN).and_then(|v| v.to_str().ok()) {
        let ok_origin = state.allowed_hosts.iter().any(|h| {
            origin.eq_ignore_ascii_case(&format!("http://{h}"))
                || origin.eq_ignore_ascii_case(&format!("https://{h}"))
        });
        if !ok_origin {
            return Err(err_resp(
                StatusCode::FORBIDDEN,
                "cross-origin request blocked",
            ));
        }
    }
    let got = headers
        .get("x-studio-token")
        .and_then(|v| v.to_str().ok())
        .unwrap_or("");
    let ok = got.len() == state.csrf_token.len()
        && bool::from(got.as_bytes().ct_eq(state.csrf_token.as_bytes()));
    if !ok {
        return Err(err_resp(
            StatusCode::FORBIDDEN,
            "missing or invalid X-Studio-Token",
        ));
    }
    Ok(())
}

fn parse_json<T: serde::de::DeserializeOwned>(body: &Bytes) -> Result<T, Response> {
    serde_json::from_slice(body)
        .map_err(|_| err_resp(StatusCode::BAD_REQUEST, "invalid JSON request body"))
}

async fn handle_index(State(state): State<Arc<StudioState>>) -> Response {
    let page = STUDIO_HTML.replace("__STUDIO_CSRF_TOKEN__", &state.csrf_token);
    Html(page).into_response()
}

async fn handle_batches(State(state): State<Arc<StudioState>>) -> Response {
    let work_dir = state.work_dir.clone();
    let bind_addr = state.bind_addr.clone();
    let res = tokio::task::spawn_blocking(move || {
        let mut rows = Vec::new();
        if let Ok(entries) = std::fs::read_dir(&work_dir) {
            for entry in entries.flatten() {
                if !entry
                    .file_type()
                    .is_ok_and(|ft| ft.is_dir() && !ft.is_symlink())
                {
                    continue;
                }
                let p = entry.path();
                let Some(dir_name) = p.file_name().and_then(|s| s.to_str()) else {
                    continue;
                };
                if validate_batch_label(dir_name).is_err() {
                    continue;
                }
                let meta_path = p.join("batch.json");
                if !std::fs::symlink_metadata(&meta_path)
                    .is_ok_and(|m| m.file_type().is_file() && !m.file_type().is_symlink())
                {
                    continue;
                }
                if let Ok(raw) = std::fs::read(&meta_path) {
                    if let Ok(meta) = serde_json::from_slice::<geocoin_parts_core::BatchMeta>(&raw)
                    {
                        let secret_files = list_secret_artifacts(&p, None);
                        let has_secrets_tsv = std::fs::symlink_metadata(p.join("secrets.tsv"))
                            .is_ok_and(|m| m.file_type().is_file() && !m.file_type().is_symlink());
                        let has_staged = std::fs::symlink_metadata(p.join("server-upload"))
                            .is_ok_and(|m| m.file_type().is_dir() && !m.file_type().is_symlink())
                            && std::fs::symlink_metadata(
                                p.join("server-upload").join("batch.json"),
                            )
                            .is_ok_and(|m| m.file_type().is_file() && !m.file_type().is_symlink());
                        rows.push(serde_json::json!({
                            "dir": dir_name,
                            "label": meta.label,
                            "batch_id": meta.batch_id,
                            "batch_root": meta.batch_root,
                            "units": meta.units,
                            "item": meta.item,
                            "has_secrets_tsv": has_secrets_tsv,
                            "secret_files_count": secret_files.len(),
                            "has_any_secrets": !secret_files.is_empty(),
                            "has_staged": has_staged,
                        }));
                    }
                }
            }
        }
        rows.sort_by(|a, b| b["dir"].as_str().cmp(&a["dir"].as_str()));
        serde_json::json!({
            "ok": true,
            "work_dir": work_dir.display().to_string(),
            "bind": bind_addr,
            "batches": rows,
        })
    })
    .await;

    match res {
        Ok(val) => Json(val).into_response(),
        Err(e) => err_resp(
            StatusCode::INTERNAL_SERVER_ERROR,
            format!("worker error: {e}"),
        ),
    }
}

async fn handle_generate(
    State(state): State<Arc<StudioState>>,
    headers: HeaderMap,
    body: Bytes,
) -> Response {
    if let Err(r) = verify_csrf(&state, &headers) {
        return r;
    }
    let req: GenerateReq = match parse_json(&body) {
        Ok(r) => r,
        Err(r) => return r,
    };
    let label = match validate_batch_label(&req.label) {
        Ok(l) => l,
        Err(e) => return err_resp(StatusCode::BAD_REQUEST, e.to_string()),
    };
    let brand = if req.brand.trim().is_empty() {
        "geocoin".to_string()
    } else {
        req.brand
    };
    let public_url = if req.public_url.trim().is_empty() {
        "https://check.geocoin.network/u/{unit}".to_string()
    } else {
        req.public_url
    };

    // Pre-validate label options BEFORE provisioning secrets to disk!
    if req.render_labels {
        if let Err(e) = Brand::by_name(&brand) {
            return err_resp(StatusCode::BAD_REQUEST, e.to_string());
        }
        if let Err(e) = validate_public_url(&public_url, req.allow_http) {
            return err_resp(StatusCode::BAD_REQUEST, e.to_string());
        }
        let effective_render = if req.label_limit > 0 {
            req.label_limit.min(req.units)
        } else {
            req.units
        };
        if effective_render > MAX_WEB_LABEL_RENDER {
            return err_resp(
                StatusCode::BAD_REQUEST,
                format!(
                    "web UI label render capped at {MAX_WEB_LABEL_RENDER} labels to prevent OOM; set Label Limit <= {MAX_WEB_LABEL_RENDER} or use CLI `batch-studio labels`"
                ),
            );
        }
    }

    let out_dir = state.work_dir.join(&label);
    let prov_cfg = ProvisionConfig {
        units: req.units,
        out_dir,
        label: label.clone(),
        item: req.item,
        issue_address: req.issue_address,
        recipient_name: req.recipient_name,
        recipient_address: req.recipient_address,
        force: false,
    };
    let render_labels = req.render_labels;
    let label_limit = req.label_limit;
    let allow_http = req.allow_http;

    let res = tokio::task::spawn_blocking(move || -> Result<serde_json::Value> {
        let pr = provision_batch(&prov_cfg)?;
        let st = stage_public_upload(&pr.out_dir)?;
        let labels_info = if render_labels {
            let lr = generate_labels(&LabelgenConfig {
                batch_dir: pr.out_dir.clone(),
                out_dir: pr.out_dir.join("labels"),
                limit: if label_limit == 0 {
                    None
                } else {
                    Some(label_limit)
                },
                public_url_template: public_url,
                brand,
                allow_http,
            })?;
            Some(serde_json::json!({
                "labels_count": lr.labels_count,
                "sheets_count": lr.sheets_count,
                "pdf": lr.pdf_path.display().to_string(),
            }))
        } else {
            None
        };
        Ok(serde_json::json!({
            "ok": true,
            "dir": label,
            "meta": pr.meta,
            "staged_files": st.files,
            "labels": labels_info,
        }))
    })
    .await;

    match res {
        Ok(Ok(val)) => Json(val).into_response(),
        Ok(Err(e)) => err_resp(StatusCode::BAD_REQUEST, e.to_string()),
        Err(e) => err_resp(
            StatusCode::INTERNAL_SERVER_ERROR,
            format!("worker error: {e}"),
        ),
    }
}

async fn handle_labels(
    State(state): State<Arc<StudioState>>,
    headers: HeaderMap,
    body: Bytes,
) -> Response {
    if let Err(r) = verify_csrf(&state, &headers) {
        return r;
    }
    let req: LabelsReq = match parse_json(&body) {
        Ok(r) => r,
        Err(r) => return r,
    };
    let dir = match validate_batch_label(&req.dir) {
        Ok(d) => d,
        Err(e) => return err_resp(StatusCode::BAD_REQUEST, e.to_string()),
    };
    let brand = if req.brand.trim().is_empty() {
        "geocoin".to_string()
    } else {
        req.brand
    };
    let public_url = if req.public_url.trim().is_empty() {
        "https://check.geocoin.network/u/{unit}".to_string()
    } else {
        req.public_url
    };
    if let Err(e) = Brand::by_name(&brand) {
        return err_resp(StatusCode::BAD_REQUEST, e.to_string());
    }
    if let Err(e) = validate_public_url(&public_url, req.allow_http) {
        return err_resp(StatusCode::BAD_REQUEST, e.to_string());
    }
    let bdir = state.work_dir.join(&dir);
    let req_limit = req.limit;
    let allow_http = req.allow_http;

    let res = tokio::task::spawn_blocking(move || -> Result<serde_json::Value> {
        ensure_real_dir(&bdir)?;
        let meta_path = bdir.join("batch.json");
        let meta_stat = std::fs::symlink_metadata(&meta_path)?;
        if meta_stat.file_type().is_symlink() || !meta_stat.file_type().is_file() {
            bail!("batch.json must be a regular file");
        }
        let meta: geocoin_parts_core::BatchMeta =
            serde_json::from_slice(&std::fs::read(&meta_path)?)?;
        let effective_render = if req_limit > 0 {
            req_limit.min(meta.units)
        } else {
            meta.units
        };
        if effective_render > MAX_WEB_LABEL_RENDER {
            bail!(
                "label render count ({effective_render}) exceeds web UI cap ({MAX_WEB_LABEL_RENDER}); set Label Limit <= {MAX_WEB_LABEL_RENDER} or use CLI `labelgen`"
            );
        }
        let lr = generate_labels(&LabelgenConfig {
            batch_dir: bdir.clone(),
            out_dir: bdir.join("labels"),
            limit: if req_limit > 0 { Some(req_limit) } else { None },
            public_url_template: public_url,
            brand,
            allow_http,
        })?;
        Ok(serde_json::json!({
            "ok": true,
            "labels_count": lr.labels_count,
            "sheets_count": lr.sheets_count,
            "pdf": lr.pdf_path.display().to_string(),
            "preview": lr.preview_path.display().to_string(),
        }))
    })
    .await;

    match res {
        Ok(Ok(val)) => Json(val).into_response(),
        Ok(Err(e)) => err_resp(StatusCode::BAD_REQUEST, e.to_string()),
        Err(e) => err_resp(
            StatusCode::INTERNAL_SERVER_ERROR,
            format!("worker error: {e}"),
        ),
    }
}

async fn handle_deploy(
    State(state): State<Arc<StudioState>>,
    headers: HeaderMap,
    body: Bytes,
) -> Response {
    if let Err(r) = verify_csrf(&state, &headers) {
        return r;
    }
    let req: DeployReq = match parse_json(&body) {
        Ok(r) => r,
        Err(r) => return r,
    };
    let dir = match validate_batch_label(&req.dir) {
        Ok(d) => d,
        Err(e) => return err_resp(StatusCode::BAD_REQUEST, e.to_string()),
    };
    let cfg = DeployConfig {
        batch_dir: state.work_dir.join(&dir),
        host: req.host,
        remote_dir: req.remote_dir,
        ssh_key: if req.ssh_key.trim().is_empty() {
            None
        } else {
            Some(PathBuf::from(req.ssh_key.trim()))
        },
        known_hosts: if req.known_hosts.trim().is_empty() {
            None
        } else {
            Some(PathBuf::from(req.known_hosts.trim()))
        },
        restart_service: if req.restart_service.trim().is_empty() {
            None
        } else {
            Some(req.restart_service.trim().to_string())
        },
        allow_overwrite_remote: req.allow_overwrite_remote,
    };

    let res = tokio::task::spawn_blocking(move || deploy_public_batch(&cfg)).await;
    match res {
        Ok(Ok(dr)) => Json(serde_json::json!({"ok": true, "deploy": dr})).into_response(),
        Ok(Err(e)) => err_resp(StatusCode::BAD_REQUEST, e.to_string()),
        Err(e) => err_resp(
            StatusCode::INTERNAL_SERVER_ERROR,
            format!("worker error: {e}"),
        ),
    }
}

async fn handle_shred(
    State(state): State<Arc<StudioState>>,
    headers: HeaderMap,
    body: Bytes,
) -> Response {
    if let Err(r) = verify_csrf(&state, &headers) {
        return r;
    }
    let req: ShredReq = match parse_json(&body) {
        Ok(r) => r,
        Err(r) => return r,
    };
    let dir = match validate_batch_label(&req.dir) {
        Ok(d) => d,
        Err(e) => return err_resp(StatusCode::BAD_REQUEST, e.to_string()),
    };
    let bdir = state.work_dir.join(&dir);
    let res = tokio::task::spawn_blocking(move || shred_batch_secrets(&bdir, None)).await;
    match res {
        Ok(Ok(sr)) => Json(serde_json::json!({"ok": true, "shred": sr})).into_response(),
        Ok(Err(e)) => err_resp(StatusCode::BAD_REQUEST, e.to_string()),
        Err(e) => err_resp(
            StatusCode::INTERNAL_SERVER_ERROR,
            format!("worker error: {e}"),
        ),
    }
}

fn build_studio_router(state: Arc<StudioState>) -> Router {
    Router::new()
        .route("/", get(handle_index))
        .route("/api/studio/batches", get(handle_batches))
        .route("/api/studio/generate", post(handle_generate))
        .route("/api/studio/labels", post(handle_labels))
        .route("/api/studio/deploy", post(handle_deploy))
        .route("/api/studio/shred", post(handle_shred))
        .layer(middleware::from_fn_with_state(
            state.clone(),
            host_and_headers_middleware,
        ))
        .layer(DefaultBodyLimit::max(64 * 1024))
        .with_state(state)
}

pub async fn run_web_ui(addr: SocketAddr, work_dir: PathBuf) -> Result<()> {
    if !addr.ip().is_loopback() {
        bail!(
            "refusing to bind unauthenticated batch-studio web UI on non-loopback address {addr} (use 127.0.0.1:<port> or [::1]:<port>)"
        );
    }
    std::fs::create_dir_all(&work_dir)?;
    let mut tok_bytes = [0u8; 24];
    OsRng.fill_bytes(&mut tok_bytes);
    let csrf_token = hex::encode(tok_bytes);

    let listener = tokio::net::TcpListener::bind(addr).await?;
    let bound = listener.local_addr()?;
    let port = bound.port();
    let mut allowed_hosts = vec![
        bound.to_string(),
        format!("127.0.0.1:{port}"),
        format!("[::1]:{port}"),
        format!("localhost:{port}"),
    ];
    if port == 80 {
        allowed_hosts.push(bound.ip().to_string());
        allowed_hosts.push("127.0.0.1".into());
        allowed_hosts.push("[::1]".into());
        allowed_hosts.push("localhost".into());
    }
    allowed_hosts.sort();
    allowed_hosts.dedup();

    let state = Arc::new(StudioState {
        work_dir,
        csrf_token,
        bind_addr: bound.to_string(),
        allowed_hosts,
    });

    let app = build_studio_router(state);

    tracing::info!("batch-studio web UI listening on http://{bound}/");
    axum::serve(listener, app)
        .with_graceful_shutdown(async {
            let _ = tokio::signal::ctrl_c().await;
        })
        .await?;
    Ok(())
}

const STUDIO_HTML: &str = r#"<!doctype html>
<html lang="en">
<head>
<meta charset="utf-8">
<meta name="viewport" content="width=device-width,initial-scale=1">
<title>GeoCoin Parts — Batch Studio</title>
<style>
  :root{--bg:#0d1218;--panel:#151d26;--border:#263240;--fg:#e8eef5;--muted:#90a0b2;--accent:#d6a84f;--danger:#e05a5a;--ok:#4ec07a}
  *{box-sizing:border-box}
  body{margin:0;background:var(--bg);color:var(--fg);font:14px/1.5 system-ui,-apple-system,sans-serif}
  header{padding:18px 24px;border-bottom:1px solid var(--border);display:flex;justify-content:space-between;align-items:center}
  header h1{margin:0;font-size:18px;letter-spacing:.5px}
  main{max-width:1120px;margin:20px auto;padding:0 16px;display:grid;gap:16px}
  .card{background:var(--panel);border:1px solid var(--border);border-radius:10px;padding:18px}
  .grid{display:grid;grid-template-columns:repeat(auto-fit,minmax(210px,1fr));gap:10px}
  label{display:flex;flex-direction:column;gap:4px;font-size:12px;color:var(--muted)}
  input,select{background:#0b0f14;color:var(--fg);border:1px solid var(--border);border-radius:6px;padding:8px 10px;font-size:14px}
  button{background:var(--accent);color:#111;border:0;border-radius:6px;padding:8px 13px;font-weight:600;cursor:pointer}
  button.secondary{background:#253140;color:var(--fg)}
  button.danger{background:var(--danger);color:#fff}
  button:disabled{opacity:.5;cursor:not-allowed}
  table{width:100%;border-collapse:collapse;font-size:13px}
  th,td{padding:8px;border-bottom:1px solid var(--border);text-align:left}
  .mono{font-family:ui-monospace,monospace;font-size:12px}
  .badge{display:inline-block;padding:2px 7px;border-radius:99px;font-size:11px;font-weight:600}
  .badge.warn{background:#4d2525;color:#ff9e9e}
  .badge.ok{background:#183a28;color:#8ae6aa}
  .acts{display:flex;gap:6px;flex-wrap:wrap}
  pre{background:#090c10;border:1px solid var(--border);border-radius:6px;padding:10px;overflow:auto;max-height:240px;font-size:12px}
</style>
</head>
<body>
<header>
  <h1>GeoCoin Parts — Batch Studio (Rust)</h1>
  <span class="mono" id="workdir"></span>
</header>
<main>
  <section class="card">
    <h2>1. Generate Batch + Print Labels</h2>
    <div class="grid">
      <label>Batch Label (unique, e.g. lot-2026-01)<input id="g-label" placeholder="lot-2026-01"></label>
      <label>Units<input id="g-units" type="number" min="1" max="1000000" value="100"></label>
      <label>Label Limit (0 = full, max 10000 in UI)<input id="g-limit" type="number" min="0" max="10000" value="24"></label>
      <label>Brand<select id="g-brand"><option value="geocoin">geocoin</option><option value="cantabria">cantabria</option></select></label>
      <label>Public URL Template<input id="g-url" value="https://check.geocoin.network/u/{unit}"></label>
      <label>Item / Product<input id="g-item" placeholder="Product name"></label>
      <label>Issue Address<input id="g-issue" placeholder="Factory / city"></label>
      <label>Recipient<input id="g-rec" placeholder="Distributor"></label>
      <label>Recipient Address<input id="g-rec-addr" placeholder="Address"></label>
    </div>
    <p style="margin:12px 0 0;display:flex;gap:14px;align-items:center;flex-wrap:wrap">
      <label style="flex-direction:row;align-items:center;gap:6px"><input id="g-labels" type="checkbox" checked> Render PDF/SVG labels</label>
      <label style="flex-direction:row;align-items:center;gap:6px"><input id="g-http" type="checkbox"> Allow http:// (local dev only)</label>
      <button id="btn-gen" type="button">Generate Batch</button>
    </p>
  </section>

  <section class="card">
    <h2>2. Deploy Hash-Only Files (SSH Key Auth Only, StrictHostKeyChecking=yes)</h2>
    <p style="color:var(--muted);margin-top:0">Uploads ONLY <code>batch.json</code> and <code>units.csv</code>. Secrets never leave this workstation.</p>
    <div class="grid">
      <label>Batch Directory<input id="d-dir" placeholder="lot-2026-01"></label>
      <label>SSH Host (user@host)<input id="d-host" placeholder="deploy@checker.example.com"></label>
      <label>Remote Batches Dir<input id="d-remote" value="/var/lib/geocoin-parts/batches"></label>
      <label>SSH Key Path (optional)<input id="d-key" placeholder="~/.ssh/id_ed25519"></label>
      <label>Known Hosts Path (optional)<input id="d-kh" placeholder="~/.ssh/known_hosts"></label>
      <label>Systemd Unit (optional)<input id="d-svc" placeholder="geocoin-parts"></label>
    </div>
    <p style="margin:12px 0 0;display:flex;gap:14px;align-items:center;flex-wrap:wrap">
      <label style="flex-direction:row;align-items:center;gap:6px"><input id="d-overwrite" type="checkbox"> Allow overwrite remote batch</label>
      <button id="btn-deploy" type="button">Upload Hashes</button>
    </p>
  </section>

  <section class="card">
    <h2>3. Local Batches &amp; Secret Hygiene</h2>
    <table>
      <thead><tr><th>Directory</th><th>Label</th><th>Units</th><th>Batch ID</th><th>Secrets on Disk</th><th>Actions</th></tr></thead>
      <tbody id="batch-rows"></tbody>
    </table>
  </section>

  <section class="card">
    <h2>Log</h2>
    <pre id="log">Ready.</pre>
  </section>
</main>
<script>
'use strict';
const CSRF = '__STUDIO_CSRF_TOKEN__';
const $ = (id) => document.getElementById(id);
function logMsg(msg) { $('log').textContent = (typeof msg === 'string' ? msg : JSON.stringify(msg, null, 2)); }

async function postJson(url, body) {
  const r = await fetch(url, {
    method: 'POST',
    headers: { 'Content-Type': 'application/json', 'X-Studio-Token': CSRF },
    body: JSON.stringify(body),
  });
  const j = await r.json().catch(() => ({ ok: false, error: 'HTTP ' + r.status }));
  if (!j.ok) throw new Error(j.error || ('HTTP ' + r.status));
  return j;
}

async function refresh() {
  try {
    const r = await fetch('/api/studio/batches');
    const d = await r.json();
    if (!r.ok || !d.ok) throw new Error((d && d.error) || ('HTTP ' + r.status));
    $('workdir').textContent = d.work_dir || '';
    const tbody = $('batch-rows');
    tbody.textContent = '';
    for (const b of (d.batches || [])) {
      const tr = document.createElement('tr');
      const tdDir = document.createElement('td'); tdDir.className = 'mono'; tdDir.textContent = b.dir;
      const tdLabel = document.createElement('td'); tdLabel.textContent = b.label;
      const tdUnits = document.createElement('td'); tdUnits.textContent = String(b.units);
      const tdId = document.createElement('td'); tdId.className = 'mono'; tdId.textContent = String(b.batch_id).slice(0, 16) + '…';
      const tdSec = document.createElement('td');
      const sp = document.createElement('span');
      sp.className = 'badge ' + (b.has_any_secrets ? 'warn' : 'ok');
      sp.textContent = b.has_any_secrets
        ? ('SECRETS PRESENT (' + b.secret_files_count + ' files)')
        : 'Clean (hashes only)';
      tdSec.appendChild(sp);

      const tdAct = document.createElement('td');
      const wrap = document.createElement('div');
      wrap.className = 'acts';

      const btnLbl = document.createElement('button');
      btnLbl.type = 'button'; btnLbl.className = 'secondary'; btnLbl.textContent = 'Render Labels';
      btnLbl.disabled = !b.has_secrets_tsv;
      btnLbl.addEventListener('click', async () => {
        btnLbl.disabled = true;
        try {
          const lim = parseInt($('g-limit').value, 10);
          const res = await postJson('/api/studio/labels', {
            dir: b.dir,
            brand: $('g-brand').value,
            public_url: $('g-url').value.trim(),
            limit: Number.isNaN(lim) ? 24 : lim,
            allow_http: $('g-http').checked,
          });
          logMsg(res);
          await refresh();
        } catch (e) { logMsg('ERROR: ' + e.message); btnLbl.disabled = false; }
      });

      const btnShred = document.createElement('button');
      btnShred.type = 'button'; btnShred.className = 'danger'; btnShred.textContent = 'Shred Secrets';
      btnShred.disabled = !b.has_any_secrets;
      btnShred.addEventListener('click', async () => {
        if (!confirm('Overwrite and permanently delete ALL secret files in ' + b.dir + ' (secrets.tsv, labels.pdf, sheet-*.svg, preview.html, print-manifest.csv)?')) return;
        btnShred.disabled = true;
        try { logMsg(await postJson('/api/studio/shred', { dir: b.dir })); await refresh(); }
        catch (e) { logMsg('ERROR: ' + e.message); btnShred.disabled = false; }
      });

      wrap.append(btnLbl, btnShred);
      tdAct.appendChild(wrap);
      tr.append(tdDir, tdLabel, tdUnits, tdId, tdSec, tdAct);
      tbody.appendChild(tr);
    }
  } catch (e) { logMsg('ERROR: ' + e.message); }
}

$('btn-gen').addEventListener('click', async () => {
  $('btn-gen').disabled = true;
  try {
    const res = await postJson('/api/studio/generate', {
      label: $('g-label').value.trim(),
      units: parseInt($('g-units').value, 10) || 0,
      label_limit: parseInt($('g-limit').value, 10) || 0,
      brand: $('g-brand').value,
      public_url: $('g-url').value.trim(),
      item: $('g-item').value.trim(),
      issue_address: $('g-issue').value.trim(),
      recipient_name: $('g-rec').value.trim(),
      recipient_address: $('g-rec-addr').value.trim(),
      render_labels: $('g-labels').checked,
      allow_http: $('g-http').checked,
    });
    $('d-dir').value = res.dir || $('g-label').value.trim();
    logMsg(res);
  } catch (e) { logMsg('ERROR: ' + e.message); }
  finally {
    $('btn-gen').disabled = false;
    await refresh();
  }
});

$('btn-deploy').addEventListener('click', async () => {
  $('btn-deploy').disabled = true;
  try {
    const res = await postJson('/api/studio/deploy', {
      dir: $('d-dir').value.trim(),
      host: $('d-host').value.trim(),
      remote_dir: $('d-remote').value.trim(),
      ssh_key: $('d-key').value.trim(),
      known_hosts: $('d-kh').value.trim(),
      restart_service: $('d-svc').value.trim(),
      allow_overwrite_remote: $('d-overwrite').checked,
    });
    logMsg(res);
  } catch (e) { logMsg('ERROR: ' + e.message); }
  finally { $('btn-deploy').disabled = false; }
});

refresh();
</script>
</body>
</html>
"#;

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used)]
mod tests {
    use super::*;
    use axum::body::{Body, to_bytes};
    use http::Request as HttpRequest;
    use tower::ServiceExt;

    fn test_studio(work_dir: PathBuf) -> (Router, String) {
        let token = "a".repeat(48);
        let state = Arc::new(StudioState {
            work_dir,
            csrf_token: token.clone(),
            bind_addr: "127.0.0.1:8095".into(),
            allowed_hosts: vec![
                "127.0.0.1:8095".into(),
                "[::1]:8095".into(),
                "localhost:8095".into(),
            ],
        });
        (build_studio_router(state), token)
    }

    #[tokio::test]
    async fn host_allowlist_csrf_and_dir_vs_label_lifecycle() {
        let tmp = tempfile::tempdir().unwrap();
        let (app, token) = test_studio(tmp.path().to_path_buf());

        // 1. DNS rebinding attack: disallowed Host header MUST be rejected on GET and POST!
        let evil_get = app
            .clone()
            .oneshot(
                HttpRequest::builder()
                    .uri("/api/studio/batches")
                    .header(header::HOST, "attacker.rebind.example:8095")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(evil_get.status(), StatusCode::FORBIDDEN);

        // 2. Valid Host on GET / returns 200 with security headers
        let ok_index = app
            .clone()
            .oneshot(
                HttpRequest::builder()
                    .uri("/")
                    .header(header::HOST, "127.0.0.1:8095")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(ok_index.status(), StatusCode::OK);
        assert_eq!(
            ok_index.headers().get(header::X_FRAME_OPTIONS).unwrap(),
            "DENY"
        );
        assert!(
            ok_index
                .headers()
                .contains_key(header::CONTENT_SECURITY_POLICY)
        );

        // 3. POST without CSRF token -> 403; wrong Origin -> 403; wrong Content-Type -> 415
        let no_csrf = app
            .clone()
            .oneshot(
                HttpRequest::builder()
                    .method("POST")
                    .uri("/api/studio/generate")
                    .header(header::HOST, "127.0.0.1:8095")
                    .header(header::CONTENT_TYPE, "application/json")
                    .body(Body::from(r#"{"label":"lot-1","units":5}"#))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(no_csrf.status(), StatusCode::FORBIDDEN);

        let bad_origin = app
            .clone()
            .oneshot(
                HttpRequest::builder()
                    .method("POST")
                    .uri("/api/studio/generate")
                    .header(header::HOST, "127.0.0.1:8095")
                    .header(header::CONTENT_TYPE, "application/json")
                    .header(header::ORIGIN, "https://evil.example")
                    .header("x-studio-token", &token)
                    .body(Body::from(r#"{"label":"lot-1","units":5}"#))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(bad_origin.status(), StatusCode::FORBIDDEN);

        let bad_ct = app
            .clone()
            .oneshot(
                HttpRequest::builder()
                    .method("POST")
                    .uri("/api/studio/generate")
                    .header(header::HOST, "127.0.0.1:8095")
                    .header(header::CONTENT_TYPE, "text/plain")
                    .header("x-studio-token", &token)
                    .body(Body::from("{}"))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(bad_ct.status(), StatusCode::UNSUPPORTED_MEDIA_TYPE);

        // 4. Provision a batch where dir basename ("folder-alpha") != batch label ("REAL-LABEL-01")
        let custom_dir = tmp.path().join("folder-alpha");
        provision_batch(&ProvisionConfig {
            units: 12,
            out_dir: custom_dir.clone(),
            label: "REAL-LABEL-01".into(),
            item: "Item".into(),
            issue_address: "Madrid".into(),
            recipient_name: "Dist".into(),
            recipient_address: "ES".into(),
            force: false,
        })
        .unwrap();

        // Render full labels (limit: 0) by `dir` basename
        let lbl_resp = app
            .clone()
            .oneshot(
                HttpRequest::builder()
                    .method("POST")
                    .uri("/api/studio/labels")
                    .header(header::HOST, "127.0.0.1:8095")
                    .header(header::CONTENT_TYPE, "application/json")
                    .header("x-studio-token", &token)
                    .body(Body::from(
                        r#"{"dir":"folder-alpha","brand":"cantabria","limit":0}"#,
                    ))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(lbl_resp.status(), StatusCode::OK);
        let lbl_json: serde_json::Value =
            serde_json::from_slice(&to_bytes(lbl_resp.into_body(), 1024 * 1024).await.unwrap())
                .unwrap();
        assert_eq!(lbl_json["labels_count"], 12);

        // Shred secrets by `dir` basename -> all secret artifacts gone, public hashes preserved
        let shred_resp = app
            .clone()
            .oneshot(
                HttpRequest::builder()
                    .method("POST")
                    .uri("/api/studio/shred")
                    .header(header::HOST, "127.0.0.1:8095")
                    .header(header::CONTENT_TYPE, "application/json")
                    .header("x-studio-token", &token)
                    .body(Body::from(r#"{"dir":"folder-alpha"}"#))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(shred_resp.status(), StatusCode::OK);
        assert!(!custom_dir.join("secrets.tsv").exists());
        assert!(custom_dir.join("batch.json").is_file());
        assert!(custom_dir.join("units.csv").is_file());

        // GET /api/studio/batches reports has_any_secrets == false for folder-alpha
        let list_resp = app
            .oneshot(
                HttpRequest::builder()
                    .uri("/api/studio/batches")
                    .header(header::HOST, "127.0.0.1:8095")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(list_resp.status(), StatusCode::OK);
        let list_json: serde_json::Value =
            serde_json::from_slice(&to_bytes(list_resp.into_body(), 1024 * 1024).await.unwrap())
                .unwrap();
        assert_eq!(list_json["batches"][0]["dir"], "folder-alpha");
        assert_eq!(list_json["batches"][0]["label"], "REAL-LABEL-01");
        assert_eq!(list_json["batches"][0]["has_any_secrets"], false);
    }
}
