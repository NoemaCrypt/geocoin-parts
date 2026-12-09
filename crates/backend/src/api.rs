//! Hardened HTTP API and embedded web checker for GeoCoin Parts backend.

use std::collections::BTreeMap;
use std::net::SocketAddr;
use std::sync::Arc;
use std::time::Duration;

use axum::body::Bytes;
use axum::extract::{ConnectInfo, DefaultBodyLimit, Path, Request, State};
use axum::http::{HeaderMap, HeaderValue, StatusCode, header};
use axum::middleware::{self, Next};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use axum::{Json, Router};
use geocoin_parts_core::server::{
    SecurityHeaders, check_bearer_auth, check_csrf_headers, check_loopback_host,
    require_json_content_type,
};
use geocoin_parts_core::{
    Coords, DealerZone, FinanceBatchState, Hash32, ScanRecord, ScanSource, evaluate,
    is_safe_asset_path, mime_for_asset_path, validate_claim_code,
};
use ipnet::IpNet;
use rust_embed::RustEmbed;
use serde::{Deserialize, Serialize};
use serde_json::json;
use zeroize::Zeroizing;

use crate::db::{
    BackendStore, BatchLookupError, BatchSeal, CustodyError, RedeemError, validate_dealer_zone,
};
use crate::node::{Anchorer, AnchorerError};
use crate::scanlimit::{RateLimiter, ReplayCache, client_ip, rate_limit_ip_key, verify_scan_token};

const BACKEND_SEC_HEADERS: SecurityHeaders = SecurityHeaders::new(
    "default-src 'self'; script-src 'self' 'unsafe-inline'; style-src 'self' 'unsafe-inline'; img-src 'self' data:; font-src 'self'; connect-src 'self'; object-src 'none'; form-action 'self'; frame-ancestors 'none'; base-uri 'self'",
    "geolocation=(self), camera=(), microphone=()",
);

#[derive(RustEmbed)]
#[folder = "web/"]
struct WebAssets;

pub struct ServerConfig {
    pub brand: Option<String>,
    pub demo_scan: bool,
    pub admin_token: Option<Zeroizing<String>>,
    pub allow_insecure_dev_admin: bool,
    pub allowed_hosts: Option<Vec<String>>,
    pub scan_key: Option<Zeroizing<Vec<u8>>>,
    pub scan_limit_unit: usize,
    pub scan_limit_ip: usize,
    pub redeem_limit_ip: usize,
    pub scan_limit_window: Duration,
    pub trusted_proxies: Vec<IpNet>,
}

pub struct AppState {
    pub store: Arc<BackendStore>,
    pub anchorer: Option<Arc<Anchorer>>,
    pub brand: Option<String>,
    pub demo_scan: bool,
    pub rendered_index: String,
    pub admin_token: Option<Zeroizing<String>>,
    pub allow_insecure_dev_admin: bool,
    pub allowed_hosts: Option<Vec<String>>,
    pub scan_key: Option<Zeroizing<Vec<u8>>>,
    pub trusted_proxies: Vec<IpNet>,
    pub scan_limit_unit: RateLimiter,
    pub scan_limit_ip: RateLimiter,
    pub redeem_limit_ip: RateLimiter,
    pub code_lookup_limit_ip: RateLimiter,
    pub replay_cache: ReplayCache,
}

impl AppState {
    pub fn new(
        store: Arc<BackendStore>,
        anchorer: Option<Arc<Anchorer>>,
        cfg: ServerConfig,
    ) -> anyhow::Result<Self> {
        if let Some(ref b) = cfg.brand {
            if !has_brand(b) {
                anyhow::bail!("unknown brand profile {b:?}");
            }
        }
        let admin_token = match cfg.admin_token {
            Some(tok) => {
                let trimmed = tok.trim().to_string();
                if trimmed.is_empty() {
                    anyhow::bail!("admin_token must not be empty");
                }
                Some(Zeroizing::new(trimmed))
            }
            None => None,
        };
        let raw_html = WebAssets::get("index.html")
            .ok_or_else(|| anyhow::anyhow!("missing embedded web/index.html"))?;
        let mut html = String::from_utf8(raw_html.data.into_owned())?;
        if !cfg.demo_scan {
            html = strip_demo_scan(&html);
        }
        if let Some(ref b) = cfg.brand {
            html = inject_brand(&html, b);
        }

        Ok(Self {
            store,
            anchorer,
            brand: cfg.brand,
            demo_scan: cfg.demo_scan,
            rendered_index: html,
            admin_token,
            allow_insecure_dev_admin: cfg.allow_insecure_dev_admin,
            allowed_hosts: cfg.allowed_hosts,
            scan_key: cfg.scan_key,
            trusted_proxies: cfg.trusted_proxies,
            scan_limit_unit: RateLimiter::new(cfg.scan_limit_window, cfg.scan_limit_unit),
            scan_limit_ip: RateLimiter::new(cfg.scan_limit_window, cfg.scan_limit_ip),
            redeem_limit_ip: RateLimiter::new(Duration::from_secs(60), cfg.redeem_limit_ip),
            code_lookup_limit_ip: RateLimiter::new(Duration::from_secs(60), 10),
            replay_cache: ReplayCache::new(Duration::from_secs(660)),
        })
    }
}

pub fn has_brand(name: &str) -> bool {
    if name.is_empty()
        || !name
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
    {
        return false;
    }
    WebAssets::get(&format!("brands/{name}/brand.css")).is_some()
}

fn strip_demo_scan(html: &str) -> String {
    let mut s = html.to_string();
    const BEGIN: &str = "<!--DEMO-SCAN-BEGIN-->";
    const END: &str = "<!--DEMO-SCAN-END-->";
    while let Some(i) = s.find(BEGIN) {
        let Some(rel_j) = s[i..].find(END) else {
            break;
        };
        let end = i + rel_j + END.len();
        s.replace_range(i..end, "");
    }
    s
}

fn inject_brand(html: &str, brand: &str) -> String {
    let mut out = html.to_string();
    if WebAssets::get(&format!("brands/{brand}/brand.css")).is_some() {
        out = out.replacen(
            "</head>",
            "<link rel=\"stylesheet\" href=\"/brand/brand.css\">\n</head>",
            1,
        );
    }
    if WebAssets::get(&format!("brands/{brand}/brand.js")).is_some() {
        out = out.replacen(
            "</head>",
            "<script src=\"/brand/brand.js\" defer></script>\n</head>",
            1,
        );
    }
    out
}

pub fn build_router(state: Arc<AppState>) -> Router {
    Router::new()
        .route("/healthz", get(handle_healthz))
        .route("/api/unit/{id}", get(handle_unit))
        .route("/api/unit/{id}/proof", get(handle_proof))
        .route("/api/unit-by-code/{code}", get(handle_unit_by_code))
        .route("/api/batch/{id}", get(handle_batch))
        .route("/api/batch/{id}/finance", get(handle_batch_finance))
        .route("/api/scan", post(handle_scan))
        .route("/api/redeem", post(handle_redeem))
        .route("/api/custody/transfer", post(handle_custody_transfer))
        .route("/api/anchor", post(handle_anchor))
        .route("/", get(handle_web_index))
        .route("/r", get(handle_web_index_nostore))
        .route("/r/", get(handle_web_index_nostore))
        .route("/u/{id}", get(handle_web_index))
        .route("/r/{code}", get(handle_web_index_nostore))
        .route("/batch/{id}", get(handle_web_index))
        .route("/brand/{*file}", get(handle_brand_asset))
        .route("/assets/{*file}", get(handle_static_asset))
        .layer(middleware::from_fn_with_state(
            state.clone(),
            host_guard_middleware,
        ))
        .layer(middleware::from_fn(sec_headers_middleware))
        .layer(DefaultBodyLimit::max(64 * 1024))
        .with_state(state)
}

async fn host_guard_middleware(
    State(state): State<Arc<AppState>>,
    req: Request,
    next: Next,
) -> Response {
    if let Some(ref allowed) = state.allowed_hosts {
        if !check_loopback_host(req.headers(), allowed) {
            return json_err(
                StatusCode::FORBIDDEN,
                "INVALID_HOST",
                "Host header rejected (loopback dev-admin protection)",
            );
        }
    }
    next.run(req).await
}

async fn sec_headers_middleware(req: Request, next: Next) -> Response {
    let path = req.uri().path().to_string();
    let mut resp = next.run(req).await;
    BACKEND_SEC_HEADERS.apply(resp.headers_mut());
    if !resp.headers().contains_key(header::CACHE_CONTROL)
        && (path.starts_with("/api/")
            || path == "/healthz"
            || path == "/r"
            || path.starts_with("/r/")
            || resp.status().is_client_error()
            || resp.status().is_server_error())
    {
        resp.headers_mut().insert(
            header::CACHE_CONTROL,
            HeaderValue::from_static("no-store, max-age=0"),
        );
    }
    resp
}

fn parse_json_body<T: serde::de::DeserializeOwned>(body: &Bytes) -> Result<T, Response> {
    serde_json::from_slice(body).map_err(|_| {
        json_err(
            StatusCode::BAD_REQUEST,
            "BAD_JSON",
            "Invalid or malformed JSON request body",
        )
    })
}

fn json_err(code: StatusCode, err: &str, msg: &str) -> Response {
    (
        code,
        Json(json!({ "ok": false, "error": err, "message": msg })),
    )
        .into_response()
}

fn rate_limited_resp(code: &str, msg: &str, wait_secs: u64) -> Response {
    let mut resp = json_err(StatusCode::TOO_MANY_REQUESTS, code, msg);
    if let Ok(hv) = HeaderValue::from_str(&wait_secs.to_string()) {
        resp.headers_mut().insert(header::RETRY_AFTER, hv);
    }
    resp
}

async fn run_blocking<T, F>(f: F) -> Result<T, Response>
where
    T: Send + 'static,
    F: FnOnce() -> T + Send + 'static,
{
    tokio::task::spawn_blocking(f).await.map_err(|e| {
        tracing::error!("blocking task failed: {e}");
        json_err(
            StatusCode::INTERNAL_SERVER_ERROR,
            "DB_ERROR",
            "Internal error",
        )
    })
}

fn require_json_post(headers: &HeaderMap) -> Result<(), Response> {
    if !require_json_content_type(headers) {
        return Err(json_err(
            StatusCode::UNSUPPORTED_MEDIA_TYPE,
            "BAD_CONTENT_TYPE",
            "Content-Type: application/json required",
        ));
    }
    check_csrf_headers(headers).map_err(|msg| json_err(StatusCode::FORBIDDEN, "CSRF_BLOCKED", msg))
}

fn require_admin_auth(state: &AppState, headers: &HeaderMap) -> Result<(), Response> {
    if let Some(ref expected) = state.admin_token {
        if !check_bearer_auth(headers, expected.as_str()) {
            let mut resp = json_err(
                StatusCode::UNAUTHORIZED,
                "ADMIN_AUTH_REQUIRED",
                "Valid Bearer admin token required",
            );
            resp.headers_mut()
                .insert(header::WWW_AUTHENTICATE, HeaderValue::from_static("Bearer"));
            return Err(resp);
        }
        return Ok(());
    }
    if state.allow_insecure_dev_admin {
        return Ok(());
    }
    Err(json_err(
        StatusCode::FORBIDDEN,
        "ADMIN_DISABLED",
        "Admin endpoints are disabled without --admin-token-file / GEOCOIN_ADMIN_TOKEN",
    ))
}

async fn handle_healthz() -> Response {
    Json(json!({ "ok": true, "service": "geocoin-parts-backend" })).into_response()
}

#[derive(Serialize)]
struct UnitStateResp {
    unit_id: String,
    found: bool,
    status: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    redeemed_at: Option<i64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    batch_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    batch_root: Option<String>,
    #[serde(skip_serializing_if = "String::is_empty")]
    item: String,
    #[serde(skip_serializing_if = "String::is_empty")]
    issue_address: String,
    #[serde(skip_serializing_if = "String::is_empty")]
    recipient_name: String,
    #[serde(skip_serializing_if = "String::is_empty")]
    recipient_address: String,
    scans_total: usize,
    scans_24h: usize,
    risk_score: u8,
    flags: Vec<String>,
    message: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    custody: Option<serde_json::Value>,
    #[serde(skip_serializing_if = "Option::is_none")]
    batch_anchor: Option<BatchSeal>,
}

fn build_unit_state(state: &AppState, raw_id: &str, now: i64) -> Result<UnitStateResp, Response> {
    let Ok(uid) = Hash32::from_hex(raw_id) else {
        // Do NOT echo unvalidated raw strings back (prevents Reflected XSS).
        return Ok(UnitStateResp {
            unit_id: String::new(),
            found: false,
            status: "unknown".into(),
            redeemed_at: None,
            batch_id: None,
            batch_root: None,
            item: String::new(),
            issue_address: String::new(),
            recipient_name: String::new(),
            recipient_address: String::new(),
            scans_total: 0,
            scans_24h: 0,
            risk_score: 0,
            flags: Vec::new(),
            message: "Некорректный unit_id".into(),
            custody: None,
            batch_anchor: None,
        });
    };
    let uid_hex = uid.to_hex();

    let st = state.store.unit_status(&uid).map_err(|e| {
        tracing::error!("unit_status failed: {e}");
        json_err(
            StatusCode::INTERNAL_SERVER_ERROR,
            "DB_ERROR",
            "Internal storage error",
        )
    })?;

    if !st.found {
        return Ok(UnitStateResp {
            unit_id: uid_hex,
            found: false,
            status: "unknown".into(),
            redeemed_at: None,
            batch_id: None,
            batch_root: None,
            item: String::new(),
            issue_address: String::new(),
            recipient_name: String::new(),
            recipient_address: String::new(),
            scans_total: 0,
            scans_24h: 0,
            risk_score: 0,
            flags: Vec::new(),
            message: "Единица не найдена в якоренных батчах (подделка или другая сеть)".into(),
            custody: None,
            batch_anchor: None,
        });
    }

    let bid = st.batch_id.ok_or_else(|| {
        json_err(
            StatusCode::INTERNAL_SERVER_ERROR,
            "DB_ERROR",
            "Missing batch_id",
        )
    })?;
    let meta = state
        .store
        .get_batch(&bid)
        .map_err(|_| {
            json_err(
                StatusCode::INTERNAL_SERVER_ERROR,
                "DB_ERROR",
                "Storage error",
            )
        })?
        .ok_or_else(|| {
            json_err(
                StatusCode::INTERNAL_SERVER_ERROR,
                "DB_ERROR",
                "Missing batch metadata",
            )
        })?;
    let seal = state.store.get_seal(&bid).map_err(|_| {
        json_err(
            StatusCode::INTERNAL_SERVER_ERROR,
            "DB_ERROR",
            "Storage error",
        )
    })?;

    let custody = state.store.custody_for_unit(&uid, &bid).map_err(|_| {
        json_err(
            StatusCode::INTERNAL_SERVER_ERROR,
            "DB_ERROR",
            "Custody read error",
        )
    })?;
    let (scans, scans_total) = state.store.get_scans(&uid).map_err(|_| {
        json_err(
            StatusCode::INTERNAL_SERVER_ERROR,
            "DB_ERROR",
            "Scan read error",
        )
    })?;

    let (zone_ref, since) = match &custody {
        Some(bc) => (bc.zone.as_ref(), Some(bc.last_change_ts)),
        None => (None, None),
    };
    let verdict = evaluate(&scans, now, zone_ref, since);

    let custody_json = custody.as_ref().map(|bc| {
        let path: Vec<serde_json::Value> = bc
            .history
            .iter()
            .map(|ev| {
                json!({
                    "from": ev.from,
                    "to": ev.to,
                    "ts": ev.ts,
                    "country": ev.zone.country,
                    "name": ev.zone.name,
                    "names": ev.zone.names,
                })
            })
            .collect();
        let mut obj = json!({
            "holder": bc.holder,
            "since": bc.last_change_ts,
            "path": path,
        });
        if let Some(z) = &bc.zone {
            obj["zone"] = json!({
                "dealer_id": z.dealer_id,
                "name": z.name,
                "names": z.names,
                "country": z.country,
                "lat": z.lat,
                "lon": z.lon,
                "radius_km": z.radius_km,
            });
        }
        obj
    });

    if st.spent {
        let mut flags = Vec::with_capacity(verdict.flags.len() + 1);
        flags.push("already_redeemed".into());
        flags.extend(verdict.flags);
        return Ok(UnitStateResp {
            unit_id: uid_hex,
            found: true,
            status: "redeemed".into(),
            redeemed_at: st.redeemed_at,
            batch_id: Some(bid.to_hex()),
            batch_root: Some(meta.batch_root.to_hex()),
            item: meta.item,
            issue_address: meta.issue_address,
            recipient_name: meta.recipient_name,
            recipient_address: meta.recipient_address,
            scans_total,
            scans_24h: verdict.scans_24h,
            risk_score: 100,
            flags,
            message: "Код уже был погашен. Высокий риск подделки (клонированная этикетка).".into(),
            custody: custody_json,
            batch_anchor: seal,
        });
    }

    let msg = if verdict.flags.iter().any(|f| f == "custody_critical") {
        "КРИТИЧЕСКАЯ АНОМАЛИЯ: товар вне региона официального дистрибьютора и есть признаки клонирования. Рекомендовано расследование и freeze партии.".to_string()
    } else if verdict.flags.iter().any(|f| f == "geo_velocity") {
        "ВНИМАНИЕ: сканы из географически невозможных точек. Код, вероятно, клонирован.".to_string()
    } else if verdict
        .flags
        .iter()
        .any(|f| f == "scan_count_red" || f == "scan_count_yellow")
    {
        format!(
            "Подозрительная активность: этот код проверяли {} раз за сутки.",
            verdict.scans_24h
        )
    } else if verdict.flags.iter().any(|f| f == "custody_mismatch") {
        "Серый импорт или подделка: товар числится за официальным дистрибьютором, но отсканирован вне его региона.".to_string()
    } else {
        "Оригинал. Выпущено производителем, ещё не активирован.".to_string()
    };

    Ok(UnitStateResp {
        unit_id: uid_hex,
        found: true,
        status: "issued".into(),
        redeemed_at: None,
        batch_id: Some(bid.to_hex()),
        batch_root: Some(meta.batch_root.to_hex()),
        item: meta.item,
        issue_address: meta.issue_address,
        recipient_name: meta.recipient_name,
        recipient_address: meta.recipient_address,
        scans_total,
        scans_24h: verdict.scans_24h,
        risk_score: verdict.score,
        flags: verdict.flags,
        message: msg,
        custody: custody_json,
        batch_anchor: seal,
    })
}

async fn handle_unit(State(state): State<Arc<AppState>>, Path(id): Path<String>) -> Response {
    let now = chrono::Utc::now().timestamp();
    match run_blocking(move || build_unit_state(&state, &id, now)).await {
        Ok(Ok(st)) => Json(st).into_response(),
        Ok(Err(resp)) | Err(resp) => resp,
    }
}

async fn handle_proof(State(state): State<Arc<AppState>>, Path(id): Path<String>) -> Response {
    let Ok(uid) = Hash32::from_hex(&id) else {
        return json_err(StatusCode::BAD_REQUEST, "BAD_UNIT", "Invalid unit_id");
    };
    let store = state.store.clone();
    match run_blocking(move || store.unit_proof(&uid)).await {
        Ok(Ok(Some((bid, root, proof)))) => {
            let ph: Vec<String> = proof.iter().map(Hash32::to_hex).collect();
            (
                [(header::CACHE_CONTROL, "public, max-age=300")],
                Json(json!({
                    "ok": true,
                    "batch_id": bid.to_hex(),
                    "batch_root": root.to_hex(),
                    "proof": ph,
                })),
            )
                .into_response()
        }
        Ok(Ok(None)) => json_err(StatusCode::NOT_FOUND, "UNIT_NOT_FOUND", "Unit not found"),
        Ok(Err(e)) => {
            tracing::error!("proof error: {e}");
            json_err(
                StatusCode::INTERNAL_SERVER_ERROR,
                "DB_ERROR",
                "Internal error",
            )
        }
        Err(resp) => resp,
    }
}

async fn handle_unit_by_code(
    State(state): State<Arc<AppState>>,
    ConnectInfo(peer): ConnectInfo<SocketAddr>,
    headers: HeaderMap,
    Path(code): Path<String>,
) -> Response {
    let ip_key = rate_limit_ip_key(&client_ip(peer, &headers, &state.trusted_proxies));
    if let Err(wait) = state.code_lookup_limit_ip.allow(&ip_key) {
        return rate_limited_resp(
            "RATE_LIMITED",
            "Too many code lookup attempts; use /r#u=<unit>&c=<code> links",
            wait,
        );
    }
    let Ok(canon) = validate_claim_code(&code) else {
        return json_err(
            StatusCode::NOT_FOUND,
            "UNIT_NOT_FOUND",
            "Единица по коду не найдена.",
        );
    };
    let store = state.store.clone();
    match run_blocking(move || store.find_unit_by_code(&canon, 50_000)).await {
        Ok(Ok(Some((uid, bid)))) => Json(json!({
            "ok": true,
            "unit_id": uid.to_hex(),
            "batch_id": bid.to_hex(),
        }))
        .into_response(),
        Ok(Ok(None)) => json_err(
            StatusCode::NOT_FOUND,
            "UNIT_NOT_FOUND",
            "Единица по коду не найдена.",
        ),
        Ok(Err(e)) => {
            tracing::error!("find_unit_by_code error: {e}");
            json_err(
                StatusCode::INTERNAL_SERVER_ERROR,
                "DB_ERROR",
                "Internal error",
            )
        }
        Err(resp) => resp,
    }
}

async fn handle_batch(State(state): State<Arc<AppState>>, Path(id): Path<String>) -> Response {
    let Ok(bid) = Hash32::from_hex(&id) else {
        return json_err(
            StatusCode::NOT_FOUND,
            "BATCH_NOT_FOUND",
            "Партия не найдена.",
        );
    };
    let store = state.store.clone();
    let fetched = run_blocking(move || -> anyhow::Result<Option<_>> {
        let Some(meta) = store.get_batch(&bid)? else {
            return Ok(None);
        };
        let seal = store.get_seal(&bid)?;
        Ok(Some((meta, seal)))
    })
    .await;
    let (meta, seal) = match fetched {
        Ok(Ok(Some(pair))) => pair,
        Ok(Ok(None)) => {
            return json_err(
                StatusCode::NOT_FOUND,
                "BATCH_NOT_FOUND",
                "Партия не найдена.",
            );
        }
        Ok(Err(e)) => {
            tracing::error!("handle_batch storage error: {e}");
            return json_err(
                StatusCode::INTERNAL_SERVER_ERROR,
                "DB_ERROR",
                "Storage error",
            );
        }
        Err(resp) => return resp,
    };
    let mut resp = json!({
        "ok": true,
        "batch_id": bid.to_hex(),
        "batch_root": meta.batch_root.to_hex(),
        "label": meta.label,
        "item": meta.item,
        "units": meta.units,
        "issue_address": meta.issue_address,
        "recipient_name": meta.recipient_name,
        "recipient_address": meta.recipient_address,
    });
    if let Some(s) = seal {
        resp["anchor"] = json!(s);
    }
    Json(resp).into_response()
}

async fn handle_batch_finance(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    Path(id): Path<String>,
) -> Response {
    // Always fail closed: require admin/service Bearer token (or explicit --allow-insecure-dev-admin).
    if let Err(r) = require_admin_auth(&state, &headers) {
        return r;
    }
    let Ok(bid) = Hash32::from_hex(&id) else {
        return json_err(
            StatusCode::NOT_FOUND,
            "BATCH_NOT_FOUND",
            "Партия не найдена.",
        );
    };
    let store = state.store.clone();
    let fetched = run_blocking(move || -> anyhow::Result<Option<FinanceBatchState>> {
        let Some(meta) = store.get_batch(&bid)? else {
            return Ok(None);
        };
        let redemptions = store.batch_redemptions(&bid)?;
        let custody = store.finance_custody_for_batch(&bid)?;
        Ok(Some(FinanceBatchState {
            ok: true,
            batch_id: bid.to_hex(),
            label: meta.label,
            item: meta.item,
            units_total: meta.units,
            units_redeemed: redemptions.len(),
            custody,
            redemptions,
        }))
    })
    .await;
    match fetched {
        Ok(Ok(Some(p))) => Json(p).into_response(),
        Ok(Ok(None)) => json_err(
            StatusCode::NOT_FOUND,
            "BATCH_NOT_FOUND",
            "Партия не найдена.",
        ),
        Ok(Err(e)) => {
            tracing::error!("handle_batch_finance storage error: {e}");
            json_err(
                StatusCode::INTERNAL_SERVER_ERROR,
                "DB_ERROR",
                "Storage error",
            )
        }
        Err(resp) => resp,
    }
}

#[derive(Deserialize)]
struct ScanReq {
    unit_id: String,
    lat: Option<f64>,
    lon: Option<f64>,
    #[serde(default)]
    ts: Option<i64>,
    #[serde(default)]
    source: Option<String>,
    #[serde(default)]
    nonce: Option<String>,
}

async fn handle_scan(
    State(state): State<Arc<AppState>>,
    ConnectInfo(peer): ConnectInfo<SocketAddr>,
    headers: HeaderMap,
    body: Bytes,
) -> Response {
    if let Err(r) = require_json_post(&headers) {
        return r;
    }
    let ip_key = rate_limit_ip_key(&client_ip(peer, &headers, &state.trusted_proxies));

    // 1. Check IP rate limit FIRST before parsing JSON or touching DB.
    if let Err(wait) = state.scan_limit_ip.allow(&ip_key) {
        return rate_limited_resp(
            "SCAN_RATE_LIMITED",
            "слишком много сканов с этого адреса, попробуйте позже",
            wait,
        );
    }

    let req: ScanReq = match parse_json_body(&body) {
        Ok(r) => r,
        Err(resp) => return resp,
    };

    // 2. Validate unit_id and required coordinates (never default missing coords to 0,0).
    let Ok(uid) = Hash32::from_hex(&req.unit_id) else {
        return json_err(StatusCode::BAD_REQUEST, "BAD_UNIT", "Некорректный unit_id");
    };
    let (Some(lat), Some(lon)) = (req.lat, req.lon) else {
        return json_err(
            StatusCode::BAD_REQUEST,
            "INVALID_COORDINATES",
            "lat и lon обязательны",
        );
    };
    let Ok(coords) = Coords::new(lat, lon) else {
        return json_err(
            StatusCode::BAD_REQUEST,
            "INVALID_COORDINATES",
            "lat/lon вне допустимого диапазона",
        );
    };

    // 3. Validate source allowlist; "dealer" requires cryptographic scanner token (or explicit demo mode).
    let source = match req.source.as_deref().unwrap_or("public").trim() {
        "" | "public" => ScanSource::Public,
        "dealer" => {
            if state.scan_key.is_none() && !state.demo_scan {
                return json_err(
                    StatusCode::FORBIDDEN,
                    "DEALER_AUTH_REQUIRED",
                    "source=dealer requires signed scanner token (--scan-key-file)",
                );
            }
            ScanSource::Dealer
        }
        _ => {
            return json_err(
                StatusCode::BAD_REQUEST,
                "INVALID_SOURCE",
                "source must be 'public' or 'dealer'",
            );
        }
    };

    let server_now = chrono::Utc::now().timestamp();
    let scan_ts = match req.ts {
        Some(ts) => {
            let drift = server_now.saturating_sub(ts).abs();
            // Enforce tight clock skew unless demo_scan mode allows historical demo timestamps.
            if drift > 300
                && !(state.demo_scan
                    && state.scan_key.is_none()
                    && ts >= 0
                    && ts <= server_now + 300)
            {
                return json_err(
                    StatusCode::BAD_REQUEST,
                    "INVALID_TIMESTAMP",
                    "метка времени скана вне допустимого окна ±5 минут",
                );
            }
            ts
        }
        None => server_now,
    };

    // 4. Verify HMAC scanner token when scan_key is configured (replay insertion happens
    //    AFTER unit existence & per-unit rate-limit checks so 404/429 do not burn valid tokens).
    let mut verified_scan_token: Option<String> = None;
    if let Some(ref key) = state.scan_key {
        let token = headers
            .get("x-scan-token")
            .and_then(|v| v.to_str().ok())
            .unwrap_or("")
            .trim()
            .to_ascii_lowercase();
        if token.is_empty() {
            return json_err(
                StatusCode::UNAUTHORIZED,
                "SCAN_TOKEN_REQUIRED",
                "сканы принимаются только с подписью сканера",
            );
        }
        let nonce = req.nonce.as_deref().unwrap_or("");
        if nonce.len() > 128 {
            return json_err(StatusCode::BAD_REQUEST, "BAD_NONCE", "nonce too long");
        }
        if !verify_scan_token(
            key.as_slice(),
            &token,
            &uid.to_hex(),
            coords.lat,
            coords.lon,
            scan_ts,
            source,
            nonce,
        ) {
            return json_err(
                StatusCode::UNAUTHORIZED,
                "SCAN_TOKEN_INVALID",
                "подпись сканера не совпадает",
            );
        }
        verified_scan_token = Some(token);
    }

    // 5. Verify unit exists BEFORE consuming per-unit rate limiter, replay cache, or writing to SQLite.
    let store_check = state.store.clone();
    let status = match run_blocking(move || store_check.unit_status(&uid)).await {
        Ok(Ok(s)) => s,
        Ok(Err(e)) => {
            tracing::error!("unit_status failed in handle_scan: {e}");
            return json_err(
                StatusCode::INTERNAL_SERVER_ERROR,
                "DB_ERROR",
                "Storage error",
            );
        }
        Err(resp) => return resp,
    };
    if !status.found {
        return json_err(
            StatusCode::NOT_FOUND,
            "UNIT_NOT_FOUND",
            "Единица не найдена.",
        );
    }

    if let Err(wait) = state.scan_limit_unit.allow(&uid.to_hex()) {
        return rate_limited_resp(
            "SCAN_RATE_LIMITED",
            "слишком много сканов этой упаковки, попробуйте позже",
            wait,
        );
    }

    if let Some(ref token) = verified_scan_token {
        if !state.replay_cache.check_and_insert(token) {
            return json_err(
                StatusCode::CONFLICT,
                "SCAN_TOKEN_REPLAY",
                "повторное использование токена сканера",
            );
        }
    }

    let rec = ScanRecord {
        unit_id: uid,
        ts: scan_ts,
        lat: coords.lat,
        lon: coords.lon,
        source,
    };
    let state_write = state.clone();
    let uid_hex = uid.to_hex();
    match run_blocking(move || {
        if let Err(e) = state_write.store.add_scan(&rec) {
            tracing::error!("add_scan error: {e}");
            return Err(json_err(
                StatusCode::INTERNAL_SERVER_ERROR,
                "DB_ERROR",
                "Storage error",
            ));
        }
        // Always evaluate state against server_now (never client-supplied ts).
        build_unit_state(&state_write, &uid_hex, server_now)
    })
    .await
    {
        Ok(Ok(st)) => Json(st).into_response(),
        Ok(Err(resp)) | Err(resp) => resp,
    }
}

#[derive(Deserialize)]
struct RedeemReq {
    unit_id: String,
    claim_code: String,
}

async fn handle_redeem(
    State(state): State<Arc<AppState>>,
    ConnectInfo(peer): ConnectInfo<SocketAddr>,
    headers: HeaderMap,
    body: Bytes,
) -> Response {
    if let Err(r) = require_json_post(&headers) {
        return r;
    }
    let ip_key = rate_limit_ip_key(&client_ip(peer, &headers, &state.trusted_proxies));
    if let Err(wait) = state.redeem_limit_ip.allow(&ip_key) {
        return rate_limited_resp(
            "RATE_LIMITED",
            "Too many redemption attempts; retry later",
            wait,
        );
    }

    let req: RedeemReq = match parse_json_body(&body) {
        Ok(r) => r,
        Err(resp) => return resp,
    };

    let Ok(uid) = Hash32::from_hex(&req.unit_id) else {
        return json_err(StatusCode::BAD_REQUEST, "BAD_UNIT", "Некорректный unit_id");
    };
    let Ok(canon_raw) = validate_claim_code(&req.claim_code) else {
        return json_err(
            StatusCode::FORBIDDEN,
            "BAD_CLAIM_CODE",
            "Код не совпадает с заявленным хешем.",
        );
    };
    let canon = Zeroizing::new(canon_raw);

    let now = chrono::Utc::now().timestamp();
    let store_red = state.store.clone();
    match run_blocking(move || store_red.redeem(&uid, &canon, now)).await {
        Ok(Ok(_)) => {
            // Wake single coalescing background anchorer without spawning unbounded tasks.
            if let Some(ref anc) = state.anchorer {
                anc.trigger_flush();
            }
            let uid_hex = uid.to_hex();
            let state_read = state.clone();
            match run_blocking(move || build_unit_state(&state_read, &uid_hex, now)).await {
                Ok(Ok(unit)) => Json(json!({
                    "ok": true,
                    "message": "Товар активирован первым владельцем. Жизненный цикл закрыт.",
                    "unit": unit,
                }))
                .into_response(),
                Ok(Err(resp)) | Err(resp) => resp,
            }
        }
        Ok(Err(RedeemError::AlreadySpent)) => json_err(
            StatusCode::CONFLICT,
            "UNIT_ALREADY_SPENT",
            "Код уже был погашен. Высокий риск подделки.",
        ),
        Ok(Err(RedeemError::BadClaimCode)) => json_err(
            StatusCode::FORBIDDEN,
            "BAD_CLAIM_CODE",
            "Код не совпадает с заявленным хешем.",
        ),
        Ok(Err(RedeemError::BadProof)) => json_err(
            StatusCode::FORBIDDEN,
            "BAD_PROOF",
            "Merkle-пруф не подтверждает принадлежность батчу.",
        ),
        Ok(Err(RedeemError::UnitNotFound)) => json_err(
            StatusCode::NOT_FOUND,
            "UNIT_NOT_FOUND",
            "Единица не найдена.",
        ),
        Ok(Err(RedeemError::Internal(e))) => {
            tracing::error!("redeem internal error: {e}");
            json_err(
                StatusCode::INTERNAL_SERVER_ERROR,
                "INTERNAL",
                "Internal error",
            )
        }
        Err(resp) => resp,
    }
}

#[derive(Deserialize)]
struct CustodyTransferReq {
    #[serde(default)]
    batch_id: Option<String>,
    #[serde(default)]
    label: Option<String>,
    #[serde(default)]
    unit_id: Option<String>,
    #[serde(default)]
    from: Option<String>,
    zone: ZoneInput,
}

#[derive(Deserialize)]
struct ZoneInput {
    dealer_id: String,
    country: String,
    #[serde(default)]
    name: serde_json::Value,
    #[serde(default)]
    names: BTreeMap<String, String>,
    lat: f64,
    lon: f64,
    #[serde(default)]
    radius_km: f64,
}

async fn handle_custody_transfer(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    body: Bytes,
) -> Response {
    if let Err(r) = require_admin_auth(&state, &headers) {
        return r;
    }
    if let Err(r) = require_json_post(&headers) {
        return r;
    }
    let req: CustodyTransferReq = match parse_json_body(&body) {
        Ok(r) => r,
        Err(resp) => return resp,
    };

    let has_unit = req.unit_id.as_deref().is_some_and(|s| !s.trim().is_empty());
    let has_batch = req
        .batch_id
        .as_deref()
        .is_some_and(|s| !s.trim().is_empty())
        || req.label.as_deref().is_some_and(|s| !s.trim().is_empty());
    if has_unit && has_batch {
        return json_err(
            StatusCode::BAD_REQUEST,
            "AMBIGUOUS_TARGET",
            "Specify either unit_id or batch_id/label, not both",
        );
    }

    let mut zone_name = String::new();
    let mut zone_names = req.zone.names;
    match &req.zone.name {
        serde_json::Value::String(s) => zone_name = s.clone(),
        serde_json::Value::Object(map) => {
            for (k, v) in map {
                if let Some(s) = v.as_str() {
                    zone_names.insert(k.clone(), s.to_string());
                }
            }
            zone_name = zone_names
                .get("en")
                .or_else(|| zone_names.get("ru"))
                .cloned()
                .unwrap_or_default();
        }
        _ => {}
    }

    let raw_zone = DealerZone {
        dealer_id: req.zone.dealer_id,
        country: req.zone.country,
        name: zone_name,
        names: zone_names,
        lat: req.zone.lat,
        lon: req.zone.lon,
        radius_km: req.zone.radius_km,
    };
    let zone = match validate_dealer_zone(&raw_zone) {
        Ok(z) => z,
        Err(e) => return json_err(StatusCode::BAD_REQUEST, "BAD_ZONE", &e.to_string()),
    };

    let ts = chrono::Utc::now().timestamp();
    if let Some(uid_str) = req.unit_id.as_deref().filter(|s| !s.trim().is_empty()) {
        let Ok(uid) = Hash32::from_hex(uid_str) else {
            return json_err(StatusCode::BAD_REQUEST, "BAD_UNIT", "Некорректный unit_id");
        };
        let store = state.store.clone();
        let from_owned = req.from.clone();
        let zone_for_db = zone.clone();
        match run_blocking(move || {
            store.transfer_unit_custody(&uid, from_owned.as_deref(), zone_for_db, ts)
        })
        .await
        {
            Ok(Ok(Some(_))) => {
                if let Some(ref anc) = state.anchorer {
                    anc.trigger_flush();
                }
                Json(json!({
                    "ok": true,
                    "target": format!("unit:{}", uid.to_hex()),
                    "holder": zone.dealer_id,
                    "zone": zone,
                }))
                .into_response()
            }
            Ok(Ok(None)) => json_err(
                StatusCode::NOT_FOUND,
                "UNIT_NOT_FOUND",
                "Единица не найдена.",
            ),
            Ok(Err(CustodyError::BatchNotFound)) => {
                json_err(StatusCode::NOT_FOUND, "BAD_BATCH", "Партия не найдена.")
            }
            Ok(Err(CustodyError::HolderMismatch(msg))) => {
                json_err(StatusCode::CONFLICT, "TRANSFER_REJECTED", &msg)
            }
            Ok(Err(CustodyError::Internal(e))) => {
                tracing::error!("transfer_unit_custody internal error: {e}");
                json_err(
                    StatusCode::INTERNAL_SERVER_ERROR,
                    "DB_ERROR",
                    "Storage error",
                )
            }
            Err(resp) => resp,
        }
    } else {
        let store = state.store.clone();
        let bid_opt = req.batch_id.clone();
        let lbl_opt = req.label.clone();
        let from_owned = req.from.clone();
        let zone_for_db = zone.clone();
        let meta = match run_blocking(move || {
            store.find_batch_by_id_or_label(bid_opt.as_deref(), lbl_opt.as_deref())
        })
        .await
        {
            Ok(Ok(Some(m))) => m,
            Ok(Ok(None)) => {
                return json_err(
                    StatusCode::NOT_FOUND,
                    "BAD_BATCH",
                    "Партия не найдена (batch_id или label)",
                );
            }
            Ok(Err(BatchLookupError::AmbiguousLabel(msg))) => {
                return json_err(StatusCode::CONFLICT, "AMBIGUOUS_BATCH_LABEL", &msg);
            }
            Ok(Err(BatchLookupError::Internal(e))) => {
                tracing::error!("find_batch_by_id_or_label error: {e}");
                return json_err(
                    StatusCode::INTERNAL_SERVER_ERROR,
                    "DB_ERROR",
                    "Storage error",
                );
            }
            Err(resp) => return resp,
        };
        let store2 = state.store.clone();
        let bid = meta.batch_id;
        match run_blocking(move || {
            store2.transfer_batch_custody(&bid, from_owned.as_deref(), zone_for_db, ts)
        })
        .await
        {
            Ok(Ok(_)) => {
                if let Some(ref anc) = state.anchorer {
                    anc.trigger_flush();
                }
                Json(json!({
                    "ok": true,
                    "target": format!("batch:{}", meta.batch_id.to_hex()),
                    "holder": zone.dealer_id,
                    "zone": zone,
                }))
                .into_response()
            }
            Ok(Err(CustodyError::BatchNotFound)) => {
                json_err(StatusCode::NOT_FOUND, "BAD_BATCH", "Партия не найдена.")
            }
            Ok(Err(CustodyError::HolderMismatch(msg))) => {
                json_err(StatusCode::CONFLICT, "TRANSFER_REJECTED", &msg)
            }
            Ok(Err(CustodyError::Internal(e))) => {
                tracing::error!("transfer_batch_custody internal error: {e}");
                json_err(
                    StatusCode::INTERNAL_SERVER_ERROR,
                    "DB_ERROR",
                    "Storage error",
                )
            }
            Err(resp) => resp,
        }
    }
}

async fn handle_anchor(State(state): State<Arc<AppState>>, headers: HeaderMap) -> Response {
    if let Err(r) = require_admin_auth(&state, &headers) {
        return r;
    }
    if let Err(r) = require_json_post(&headers) {
        return r;
    }
    let Some(ref anc) = state.anchorer else {
        return json_err(
            StatusCode::BAD_REQUEST,
            "ANCHORING_DISABLED",
            "Start backend with --anchor",
        );
    };
    match anc.flush_pending().await {
        Ok(Some(receipt)) => Json(json!({
            "ok": true,
            "state_root": receipt.state_root,
            "txid": receipt.txid,
            "sidechain_id": receipt.sidechain_id,
            "checkpoint_height": receipt.checkpoint_height,
        }))
        .into_response(),
        Ok(None) => Json(json!({
            "ok": true,
            "noop": true,
            "message": "No pending events or unsealed batches to anchor",
        }))
        .into_response(),
        Err(AnchorerError::NotRegistered) => json_err(
            StatusCode::SERVICE_UNAVAILABLE,
            "ANCHOR_NOT_REGISTERED",
            "Sidechain registration is still pending confirmation",
        ),
        Err(AnchorerError::Cooldown { last, current }) => json_err(
            StatusCode::SERVICE_UNAVAILABLE,
            "ANCHOR_COOLDOWN",
            &format!(
                "L1 checkpoint cooldown active (last={last}, current={current}, min interval=5 blocks)"
            ),
        ),
        Err(AnchorerError::InsufficientUtxos { .. }) => json_err(
            StatusCode::CONFLICT,
            "INSUFFICIENT_UTXOS",
            "No spendable mature UTXOs available on node",
        ),
        Err(AnchorerError::TerminalStatus { status, .. }) => json_err(
            StatusCode::CONFLICT,
            "SIDECHAIN_TERMINAL_STATUS",
            &format!("Sidechain is in terminal status {status:?}"),
        ),
        Err(AnchorerError::Other(e)) => {
            tracing::error!("manual anchor failed: {e}");
            json_err(
                StatusCode::BAD_GATEWAY,
                "ANCHOR_FAILED",
                "L1 checkpoint failed (see server logs)",
            )
        }
    }
}

async fn handle_web_index(State(state): State<Arc<AppState>>) -> Response {
    (
        [(header::CONTENT_TYPE, "text/html; charset=utf-8")],
        state.rendered_index.clone(),
    )
        .into_response()
}

async fn handle_web_index_nostore(State(state): State<Arc<AppState>>) -> Response {
    (
        [
            (header::CONTENT_TYPE, "text/html; charset=utf-8"),
            (header::CACHE_CONTROL, "no-store, max-age=0"),
        ],
        state.rendered_index.clone(),
    )
        .into_response()
}

async fn handle_brand_asset(
    State(state): State<Arc<AppState>>,
    Path(file): Path<String>,
) -> Response {
    let Some(ref brand) = state.brand else {
        return StatusCode::NOT_FOUND.into_response();
    };
    if !is_safe_asset_path(&file) {
        return StatusCode::NOT_FOUND.into_response();
    }
    serve_embedded(&format!("brands/{brand}/{file}"), "public, max-age=3600")
}

async fn handle_static_asset(Path(file): Path<String>) -> Response {
    if !is_safe_asset_path(&file) || file.contains('/') {
        return StatusCode::NOT_FOUND.into_response();
    }
    serve_embedded(&format!("assets/{file}"), "public, max-age=86400")
}

fn serve_embedded(path: &str, cache_control: &'static str) -> Response {
    let Some(asset) = WebAssets::get(path) else {
        return StatusCode::NOT_FOUND.into_response();
    };
    let mime = mime_for_asset_path(path);
    (
        [
            (header::CONTENT_TYPE, mime),
            (header::CACHE_CONTROL, cache_control),
        ],
        asset.data.into_owned(),
    )
        .into_response()
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used)]
mod tests {
    use super::*;
    use axum::body::Body;
    use axum::http::Request;
    use geocoin_parts_provisioning::{ProvisionConfig, provision_batch};
    use tower::ServiceExt;

    #[tokio::test]
    async fn admin_auth_enforced_and_full_redeem_finance_flow_works() {
        let tmp = tempfile::tempdir().expect("tmp");
        let bdir = tmp.path().join("lot-api-1");
        let pr = provision_batch(&ProvisionConfig {
            units: 4,
            out_dir: bdir.clone(),
            label: "lot-api-1".into(),
            item: "Serum 30ml".into(),
            issue_address: "Madrid".into(),
            recipient_name: "Dist ES".into(),
            recipient_address: "ES".into(),
            force: false,
        })
        .expect("provision");

        let store = Arc::new(BackendStore::open(None).expect("mem db"));
        store.load_batch_dir(&bdir).expect("load");

        let state = Arc::new(
            AppState::new(
                store,
                None,
                ServerConfig {
                    brand: Some("cantabria".into()),
                    demo_scan: false,
                    admin_token: Some(Zeroizing::new("super-secret-admin-token".into())),
                    allow_insecure_dev_admin: false,
                    allowed_hosts: None,
                    scan_key: None,
                    scan_limit_unit: 20,
                    scan_limit_ip: 120,
                    redeem_limit_ip: 30,
                    scan_limit_window: Duration::from_secs(60),
                    trusted_proxies: vec![],
                },
            )
            .expect("state"),
        );
        let app = build_router(state);

        // 1. Unauthenticated custody transfer must fail with 401
        let unauth_req = Request::builder()
            .method("POST")
            .uri("/api/custody/transfer")
            .header("content-type", "application/json")
            .body(Body::from(
                json!({
                    "batch_id": pr.meta.batch_id.to_hex(),
                    "zone": { "dealer_id": "dist-es", "country": "ES", "name": "Madrid", "lat": 40.4, "lon": -3.7, "radius_km": 250.0 }
                })
                .to_string(),
            ))
            .unwrap();
        let resp = app.clone().oneshot(unauth_req).await.unwrap();
        assert_eq!(resp.status(), StatusCode::UNAUTHORIZED);

        // 2. Authenticated transfer with huge lon=1e20 must be rejected (400, no infinite loop!)
        let bad_lon_req = Request::builder()
            .method("POST")
            .uri("/api/custody/transfer")
            .header("content-type", "application/json")
            .header("authorization", "Bearer super-secret-admin-token")
            .body(Body::from(
                json!({
                    "batch_id": pr.meta.batch_id.to_hex(),
                    "zone": { "dealer_id": "dist-es", "country": "ES", "name": "Madrid", "lat": 40.4, "lon": 1e20, "radius_km": 250.0 }
                })
                .to_string(),
            ))
            .unwrap();
        let resp = app.clone().oneshot(bad_lon_req).await.unwrap();
        assert_eq!(resp.status(), StatusCode::BAD_REQUEST);

        // 3. Valid authenticated custody transfer succeeds
        let ok_transfer = Request::builder()
            .method("POST")
            .uri("/api/custody/transfer")
            .header("content-type", "application/json")
            .header("authorization", "Bearer super-secret-admin-token")
            .body(Body::from(
                json!({
                    "batch_id": pr.meta.batch_id.to_hex(),
                    "zone": { "dealer_id": "dist-es", "country": "ES", "name": "Madrid", "lat": 40.4, "lon": -3.7, "radius_km": 250.0 }
                })
                .to_string(),
            ))
            .unwrap();
        let resp = app.clone().oneshot(ok_transfer).await.unwrap();
        assert_eq!(resp.status(), StatusCode::OK);

        // 4. Redeem a unit via ConnectInfo-attached request
        let first_sec = std::fs::read_to_string(&pr.secrets_tsv)
            .unwrap()
            .lines()
            .next()
            .unwrap()
            .to_string();
        let cols: Vec<&str> = first_sec.split('\t').collect();
        let mut redeem_req = Request::builder()
            .method("POST")
            .uri("/api/redeem")
            .header("content-type", "application/json")
            .body(Body::from(
                json!({ "unit_id": cols[0], "claim_code": cols[1] }).to_string(),
            ))
            .unwrap();
        redeem_req
            .extensions_mut()
            .insert(ConnectInfo(SocketAddr::from(([127, 0, 0, 1], 12345))));
        let resp = app.clone().oneshot(redeem_req).await.unwrap();
        assert_eq!(resp.status(), StatusCode::OK);

        // 5. /api/batch/{id}/finance reports the redeemed unit (NOT 0!)
        let fin_req = Request::builder()
            .method("GET")
            .uri(format!("/api/batch/{}/finance", pr.meta.batch_id.to_hex()))
            .header("authorization", "Bearer super-secret-admin-token")
            .body(Body::empty())
            .unwrap();
        let resp = app.clone().oneshot(fin_req).await.unwrap();
        assert_eq!(resp.status(), StatusCode::OK);
        let body = axum::body::to_bytes(resp.into_body(), 1024 * 1024)
            .await
            .unwrap();
        let st: FinanceBatchState = serde_json::from_slice(&body).unwrap();
        assert_eq!(st.units_total, 4);
        assert_eq!(st.units_redeemed, 1);
        assert_eq!(st.redemptions.len(), 1);
        assert_eq!(st.redemptions[0].country, "ES");

        // 6. Cross-origin Origin header blocked by CSRF guard on /api/redeem
        let mut csrf_req = Request::builder()
            .method("POST")
            .uri("/api/redeem")
            .header("host", "localhost:8087")
            .header("origin", "https://evil.example")
            .header("content-type", "application/json")
            .body(Body::from(
                json!({ "unit_id": cols[0], "claim_code": cols[1] }).to_string(),
            ))
            .unwrap();
        csrf_req
            .extensions_mut()
            .insert(ConnectInfo(SocketAddr::from(([127, 0, 0, 1], 12345))));
        let resp = app.clone().oneshot(csrf_req).await.unwrap();
        assert_eq!(resp.status(), StatusCode::FORBIDDEN);

        // 7. Redeemed unit still exposes custody & real scan metrics via GET /api/unit/{id}
        let unit_req = Request::builder()
            .method("GET")
            .uri(format!("/api/unit/{}", cols[0]))
            .body(Body::empty())
            .unwrap();
        let resp = app.clone().oneshot(unit_req).await.unwrap();
        assert_eq!(resp.status(), StatusCode::OK);
        let ubody = axum::body::to_bytes(resp.into_body(), 1024 * 1024)
            .await
            .unwrap();
        let uval: serde_json::Value = serde_json::from_slice(&ubody).unwrap();
        assert_eq!(uval["status"], "redeemed");
        assert_eq!(uval["custody"]["holder"], "dist-es");
        assert!(uval["redeemed_at"].as_i64().is_some());

        // 8. Ambiguous custody target (both unit_id and batch_id) rejected with 400
        let ambig_req = Request::builder()
            .method("POST")
            .uri("/api/custody/transfer")
            .header("content-type", "application/json")
            .header("authorization", "Bearer super-secret-admin-token")
            .body(Body::from(
                json!({
                    "unit_id": cols[0],
                    "batch_id": pr.meta.batch_id.to_hex(),
                    "zone": { "dealer_id": "dist-es", "country": "ES", "name": "Madrid", "lat": 40.4, "lon": -3.7, "radius_km": 250.0 }
                })
                .to_string(),
            ))
            .unwrap();
        let resp = app.oneshot(ambig_req).await.unwrap();
        assert_eq!(resp.status(), StatusCode::BAD_REQUEST);
    }
}
