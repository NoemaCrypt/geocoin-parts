//! Hardened HTTP API and embedded web UI for the financial contour.

use std::collections::BTreeMap;
use std::fs::{self, File};
use std::io::Read;
use std::sync::Arc;

const MAX_REPORT_BYTES: usize = 16 * 1024 * 1024;

use axum::body::Bytes;
use axum::extract::{DefaultBodyLimit, Path, Request, State};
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
    CountryCode, Currency, DEFAULT_CURRENCY, Money, is_safe_asset_path, mime_for_asset_path,
    parse_major_decimal, validate_report_filename,
};
use rust_embed::RustEmbed;
use serde::{Deserialize, Serialize};
use serde_json::json;
use zeroize::Zeroizing;

use crate::engine::{
    CreateBonusInput, CreateEscrowInput, CreateInstallmentInput, FinanceEngine, FinanceError,
};
use crate::model::{Contract, ContractKind, ContractStatus, TrancheStatus, Zone};

const FINANCE_SECURITY_HEADERS: SecurityHeaders = SecurityHeaders::new(
    "default-src 'self'; script-src 'self' 'unsafe-inline'; style-src 'self' 'unsafe-inline'; img-src 'self' data:; font-src 'self'; connect-src 'self'; object-src 'none'; form-action 'self'; frame-ancestors 'none'; base-uri 'self'",
    "geolocation=(), camera=(), microphone=()",
);

#[derive(RustEmbed)]
#[folder = "web/"]
struct FinanceWebAssets;

pub struct FinanceServerState {
    pub eng: Arc<FinanceEngine>,
    pub demo: bool,
    pub source_label: String,
    pub admin_token: Option<Zeroizing<String>>,
    pub allow_insecure_dev: bool,
    /// When unauthenticated dev/demo mode is active on loopback, validates `Host` against
    /// these allowed loopback authorities to block DNS-rebinding attacks.
    pub allowed_hosts: Option<Vec<String>>,
}

pub fn build_router(state: Arc<FinanceServerState>) -> Router {
    Router::new()
        .route("/healthz", get(handle_healthz))
        .route("/api/finance/escrow", post(handle_create_escrow))
        .route("/api/finance/escrow/{id}/lock", post(handle_escrow_lock))
        .route(
            "/api/finance/escrow/{id}/release",
            post(handle_escrow_release),
        )
        .route(
            "/api/finance/escrow/{id}/cancel",
            post(handle_escrow_cancel),
        )
        .route("/api/finance/installment", post(handle_create_installment))
        .route(
            "/api/finance/installment/{id}/pay",
            post(handle_tranche_pay),
        )
        .route("/api/finance/bonus", post(handle_create_bonus))
        .route("/api/finance/bonus/{id}/payout", post(handle_bonus_payout))
        .route("/api/finance/bonus/{id}/close", post(handle_bonus_close))
        .route("/api/finance/checkpoint", post(handle_checkpoint))
        .route("/api/finance/state", get(handle_state))
        .route("/api/finance/contract/{id}", get(handle_contract))
        .route("/api/finance/reports", get(handle_reports))
        .route("/reports/{file}", get(handle_report_file))
        .route("/api/finance/demo/transfer", post(handle_demo_transfer))
        .route("/api/finance/demo/redeem", post(handle_demo_redeem))
        .route("/", get(handle_web_index))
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
    State(state): State<Arc<FinanceServerState>>,
    req: Request,
    next: Next,
) -> Response {
    if let Some(ref allowed) = state.allowed_hosts {
        if !check_loopback_host(req.headers(), allowed) {
            return fail(StatusCode::FORBIDDEN, "BAD_HOST", "Invalid Host header");
        }
    }
    next.run(req).await
}

async fn sec_headers_middleware(req: Request, next: Next) -> Response {
    let no_store =
        req.uri().path().starts_with("/api/") || req.uri().path().starts_with("/reports/");
    let mut resp = next.run(req).await;
    FINANCE_SECURITY_HEADERS.apply(resp.headers_mut());
    if no_store {
        resp.headers_mut().insert(
            header::CACHE_CONTROL,
            HeaderValue::from_static("no-store, max-age=0"),
        );
    }
    resp
}

fn parse_json_body<T: serde::de::DeserializeOwned>(body: &Bytes) -> Result<T, Response> {
    serde_json::from_slice(body).map_err(|_| {
        fail(
            StatusCode::BAD_REQUEST,
            "BAD_JSON",
            "Invalid or malformed JSON request body",
        )
    })
}

fn fail(code: StatusCode, err: &str, msg: &str) -> Response {
    (
        code,
        Json(json!({ "ok": false, "error": err, "message": msg })),
    )
        .into_response()
}

fn map_err(e: FinanceError) -> Response {
    match e {
        FinanceError::NotFound(m) => fail(StatusCode::NOT_FOUND, "NOT_FOUND", &m),
        FinanceError::NotPayable(m) => fail(StatusCode::CONFLICT, "NOT_PAYABLE", &m),
        FinanceError::Validation(m) => fail(StatusCode::BAD_REQUEST, "VALIDATION", &m),
        FinanceError::SourceUnavailable(m) => {
            fail(StatusCode::BAD_GATEWAY, "SOURCE_UNAVAILABLE", &m)
        }
        FinanceError::Internal(err) => {
            tracing::error!("finance internal error: {err}");
            fail(
                StatusCode::INTERNAL_SERVER_ERROR,
                "INTERNAL",
                "Internal error",
            )
        }
    }
}

async fn run_blocking<T, F>(f: F) -> Result<T, Response>
where
    T: Send + 'static,
    F: FnOnce() -> Result<T, FinanceError> + Send + 'static,
{
    match tokio::task::spawn_blocking(f).await {
        Ok(Ok(val)) => Ok(val),
        Ok(Err(e)) => Err(map_err(e)),
        Err(_) => Err(fail(
            StatusCode::INTERNAL_SERVER_ERROR,
            "INTERNAL",
            "Internal error",
        )),
    }
}

fn check_post_and_auth(state: &FinanceServerState, headers: &HeaderMap) -> Result<(), Response> {
    // Enforce authentication FIRST so unauthenticated callers receive 401/403 before MIME/CSRF checks.
    check_auth(state, headers)?;
    if !require_json_content_type(headers) {
        return Err(fail(
            StatusCode::UNSUPPORTED_MEDIA_TYPE,
            "BAD_CONTENT_TYPE",
            "Content-Type: application/json required",
        ));
    }
    if let Err(msg) = check_csrf_headers(headers) {
        return Err(fail(StatusCode::FORBIDDEN, "CSRF_BLOCKED", msg));
    }
    Ok(())
}

fn check_auth(state: &FinanceServerState, headers: &HeaderMap) -> Result<(), Response> {
    if let Some(ref expected) = state.admin_token {
        if !check_bearer_auth(headers, expected.as_str()) {
            let mut resp = fail(
                StatusCode::UNAUTHORIZED,
                "AUTH_REQUIRED",
                "Valid Bearer token required",
            );
            resp.headers_mut()
                .insert(header::WWW_AUTHENTICATE, HeaderValue::from_static("Bearer"));
            return Err(resp);
        }
        return Ok(());
    }
    if state.allow_insecure_dev || state.demo {
        return Ok(());
    }
    Err(fail(
        StatusCode::FORBIDDEN,
        "AUTH_NOT_CONFIGURED",
        "Configure --admin-token-file / GEOCOIN_FINANCE_TOKEN (or pass --demo / --allow-insecure-dev for local stands)",
    ))
}

/// Parses exact money from either `minor` integer or `major` decimal string / integer
/// without ever routing through binary `f64` floats.
fn parse_money_fields(
    minor: Option<i64>,
    major: Option<&serde_json::Value>,
) -> Result<Money, Response> {
    if minor.is_some() && major.is_some() {
        return Err(fail(
            StatusCode::BAD_REQUEST,
            "VALIDATION",
            "provide either *_minor or *_major, not both",
        ));
    }
    if let Some(m) = minor {
        return Money::new_positive(m)
            .map_err(|e| fail(StatusCode::BAD_REQUEST, "VALIDATION", &e.to_string()));
    }
    if let Some(v) = major {
        let as_str = match v {
            serde_json::Value::String(s) => s.clone(),
            serde_json::Value::Number(n) if n.is_i64() || n.is_u64() => n.to_string(),
            _ => {
                return Err(fail(
                    StatusCode::BAD_REQUEST,
                    "VALIDATION",
                    "amount must be integer minor units or decimal string (JSON floats are rejected)",
                ));
            }
        };
        return parse_major_decimal(&as_str)
            .map_err(|e| fail(StatusCode::BAD_REQUEST, "VALIDATION", &e.to_string()));
    }
    Err(fail(
        StatusCode::BAD_REQUEST,
        "VALIDATION",
        "provide sum_minor/pool_minor (exact integer minor units) or decimal string",
    ))
}

async fn handle_healthz() -> Response {
    Json(json!({ "ok": true, "service": "geocoin-parts-finance" })).into_response()
}

#[derive(Deserialize)]
struct EscrowReq {
    batch_id: String,
    #[serde(default)]
    currency: String,
    #[serde(default)]
    sum_minor: Option<i64>,
    #[serde(default)]
    sum_major: Option<serde_json::Value>,
    manufacturer: String,
    distributor: String,
    zone: Zone,
    #[serde(default)]
    auto_release: Option<bool>,
}

async fn handle_create_escrow(
    State(state): State<Arc<FinanceServerState>>,
    headers: HeaderMap,
    body: Bytes,
) -> Response {
    if let Err(r) = check_post_and_auth(&state, &headers) {
        return r;
    }
    let req: EscrowReq = match parse_json_body(&body) {
        Ok(r) => r,
        Err(r) => return r,
    };
    let sum = match parse_money_fields(req.sum_minor, req.sum_major.as_ref()) {
        Ok(m) => m,
        Err(r) => return r,
    };
    let currency = match Currency::parse(&req.currency) {
        Ok(c) => c,
        Err(e) => return fail(StatusCode::BAD_REQUEST, "VALIDATION", &e.to_string()),
    };
    let eng = state.eng.clone();
    let created = match run_blocking(move || {
        eng.create_escrow(CreateEscrowInput {
            batch_id: req.batch_id,
            currency,
            sum,
            manufacturer: req.manufacturer,
            distributor: req.distributor,
            zone: req.zone,
            auto_release: req.auto_release.unwrap_or(true),
        })
    })
    .await
    {
        Ok(c) => c,
        Err(r) => return r,
    };
    // Note: reconcile on a Draft escrow only populates batch units/custody metadata;
    // it NEVER accepts or auto-releases until lock_escrow() is called.
    let _ = state.eng.reconcile_one(&created.id).await;
    contract_response(&state, &created.id).await
}

async fn handle_escrow_lock(
    State(state): State<Arc<FinanceServerState>>,
    headers: HeaderMap,
    Path(id): Path<String>,
) -> Response {
    if let Err(r) = check_post_and_auth(&state, &headers) {
        return r;
    }
    let eng = state.eng.clone();
    let id_c = id.clone();
    if let Err(r) = run_blocking(move || eng.lock_escrow(&id_c)).await {
        return r;
    }
    let _ = state.eng.reconcile_one(&id).await;
    contract_response(&state, &id).await
}

async fn handle_escrow_release(
    State(state): State<Arc<FinanceServerState>>,
    headers: HeaderMap,
    Path(id): Path<String>,
) -> Response {
    if let Err(r) = check_post_and_auth(&state, &headers) {
        return r;
    }
    let eng = state.eng.clone();
    match run_blocking(move || eng.release_escrow(&id)).await {
        Ok(entry) => Json(json!({ "ok": true, "entry": entry })).into_response(),
        Err(r) => r,
    }
}

#[derive(Deserialize, Default)]
struct CancelReq {
    #[serde(default)]
    reason: String,
}

async fn handle_escrow_cancel(
    State(state): State<Arc<FinanceServerState>>,
    headers: HeaderMap,
    Path(id): Path<String>,
    body: Bytes,
) -> Response {
    if let Err(r) = check_post_and_auth(&state, &headers) {
        return r;
    }
    let req: CancelReq = if body.iter().all(|b| b.is_ascii_whitespace()) {
        CancelReq::default()
    } else {
        match parse_json_body(&body) {
            Ok(r) => r,
            Err(r) => return r,
        }
    };
    let reason = if req.reason.trim().is_empty() {
        "отмена оператором".to_string()
    } else {
        req.reason
    };
    let eng = state.eng.clone();
    let id_c = id.clone();
    if let Err(r) = run_blocking(move || eng.cancel_escrow(&id_c, &reason)).await {
        return r;
    }
    contract_response(&state, &id).await
}

#[derive(Deserialize)]
struct TrancheIn {
    redeem_pct: u8,
    pay_pct: u8,
}

#[derive(Deserialize)]
struct InstallmentReq {
    batch_id: String,
    #[serde(default)]
    currency: String,
    #[serde(default)]
    sum_minor: Option<i64>,
    #[serde(default)]
    sum_major: Option<serde_json::Value>,
    manufacturer: String,
    distributor: String,
    zone: Zone,
    #[serde(default)]
    term_days: u32,
    tranches: Vec<TrancheIn>,
}

async fn handle_create_installment(
    State(state): State<Arc<FinanceServerState>>,
    headers: HeaderMap,
    body: Bytes,
) -> Response {
    if let Err(r) = check_post_and_auth(&state, &headers) {
        return r;
    }
    let req: InstallmentReq = match parse_json_body(&body) {
        Ok(r) => r,
        Err(r) => return r,
    };
    let sum = match parse_money_fields(req.sum_minor, req.sum_major.as_ref()) {
        Ok(m) => m,
        Err(r) => return r,
    };
    let currency = match Currency::parse(&req.currency) {
        Ok(c) => c,
        Err(e) => return fail(StatusCode::BAD_REQUEST, "VALIDATION", &e.to_string()),
    };
    let tranches: Vec<(u8, u8)> = req
        .tranches
        .into_iter()
        .map(|t| (t.redeem_pct, t.pay_pct))
        .collect();
    let eng = state.eng.clone();
    let created = match run_blocking(move || {
        eng.create_installment(CreateInstallmentInput {
            batch_id: req.batch_id,
            currency,
            sum,
            manufacturer: req.manufacturer,
            distributor: req.distributor,
            zone: req.zone,
            term_days: req.term_days,
            tranches,
        })
    })
    .await
    {
        Ok(c) => c,
        Err(r) => return r,
    };
    let _ = state.eng.reconcile_one(&created.id).await;
    contract_response(&state, &created.id).await
}

#[derive(Deserialize)]
struct PayTrancheReq {
    tranche: usize,
}

async fn handle_tranche_pay(
    State(state): State<Arc<FinanceServerState>>,
    headers: HeaderMap,
    Path(id): Path<String>,
    body: Bytes,
) -> Response {
    if let Err(r) = check_post_and_auth(&state, &headers) {
        return r;
    }
    let req: PayTrancheReq = match parse_json_body(&body) {
        Ok(r) => r,
        Err(r) => return r,
    };
    let eng = state.eng.clone();
    match run_blocking(move || eng.pay_tranche(&id, req.tranche)).await {
        Ok(entry) => Json(json!({ "ok": true, "entry": entry })).into_response(),
        Err(r) => r,
    }
}

#[derive(Deserialize)]
struct BonusReq {
    batch_id: String,
    #[serde(default)]
    currency: String,
    #[serde(default)]
    pool_minor: Option<i64>,
    #[serde(default)]
    pool_major: Option<serde_json::Value>,
    chain_id: String,
    #[serde(default)]
    chain_name: String,
    allowed_countries: Vec<String>,
    #[serde(default)]
    manufacturer: String,
}

async fn handle_create_bonus(
    State(state): State<Arc<FinanceServerState>>,
    headers: HeaderMap,
    body: Bytes,
) -> Response {
    if let Err(r) = check_post_and_auth(&state, &headers) {
        return r;
    }
    let req: BonusReq = match parse_json_body(&body) {
        Ok(r) => r,
        Err(r) => return r,
    };
    let pool = match parse_money_fields(req.pool_minor, req.pool_major.as_ref()) {
        Ok(m) => m,
        Err(r) => return r,
    };
    let currency = match Currency::parse(&req.currency) {
        Ok(c) => c,
        Err(e) => return fail(StatusCode::BAD_REQUEST, "VALIDATION", &e.to_string()),
    };
    let mut allowed = Vec::with_capacity(req.allowed_countries.len());
    for raw_cc in &req.allowed_countries {
        match CountryCode::parse(raw_cc) {
            Ok(cc) => allowed.push(cc),
            Err(e) => return fail(StatusCode::BAD_REQUEST, "VALIDATION", &e.to_string()),
        }
    }
    let manufacturer = if req.manufacturer.trim().is_empty() {
        "manufacturer".to_string()
    } else {
        req.manufacturer
    };
    let eng = state.eng.clone();
    let created = match run_blocking(move || {
        eng.create_bonus(CreateBonusInput {
            batch_id: req.batch_id,
            currency,
            pool,
            manufacturer,
            chain_id: req.chain_id,
            chain_name: req.chain_name,
            allowed_countries: allowed,
        })
    })
    .await
    {
        Ok(c) => c,
        Err(r) => return r,
    };
    let _ = state.eng.reconcile_one(&created.id).await;
    contract_response(&state, &created.id).await
}

async fn handle_bonus_payout(
    State(state): State<Arc<FinanceServerState>>,
    headers: HeaderMap,
    Path(id): Path<String>,
) -> Response {
    if let Err(r) = check_post_and_auth(&state, &headers) {
        return r;
    }
    let eng = state.eng.clone();
    match run_blocking(move || eng.payout_bonus(&id)).await {
        Ok(entry) => Json(json!({ "ok": true, "entry": entry })).into_response(),
        Err(r) => r,
    }
}

async fn handle_bonus_close(
    State(state): State<Arc<FinanceServerState>>,
    headers: HeaderMap,
    Path(id): Path<String>,
) -> Response {
    if let Err(r) = check_post_and_auth(&state, &headers) {
        return r;
    }
    // Fail closed if upstream batch source is unreachable: closing must never silently forfeit
    // recently completed sales when reconciliation fails.
    if let Err(e) = state.eng.reconcile_one_strict(&id).await {
        return map_err(e);
    }
    let eng = state.eng.clone();
    let id_c = id.clone();
    if let Err(r) = run_blocking(move || eng.close_bonus(&id_c)).await {
        return r;
    }
    contract_response(&state, &id).await
}

async fn handle_checkpoint(
    State(state): State<Arc<FinanceServerState>>,
    headers: HeaderMap,
) -> Response {
    if let Err(r) = check_post_and_auth(&state, &headers) {
        return r;
    }
    let eng = state.eng.clone();
    let kind = if state.demo { "demo" } else { "local" };
    match run_blocking(move || eng.checkpoint_fix(kind)).await {
        Ok(cp) => Json(json!({
            "ok": true,
            "checkpoint": cp,
            "note": "local ledger checkpoint; production anchors via financial sidechain SCP2",
        }))
        .into_response(),
        Err(r) => r,
    }
}

#[derive(Deserialize)]
struct DemoTransferReq {
    batch_id: String,
    holder: String,
    #[serde(default)]
    zone: String,
    country: String,
}

async fn handle_demo_transfer(
    State(state): State<Arc<FinanceServerState>>,
    headers: HeaderMap,
    body: Bytes,
) -> Response {
    if let Err(r) = check_post_and_auth(&state, &headers) {
        return r;
    }
    let req: DemoTransferReq = match parse_json_body(&body) {
        Ok(r) => r,
        Err(r) => return r,
    };
    let Some(demo) = state.eng.source().as_demo().filter(|_| state.demo) else {
        return fail(
            StatusCode::FORBIDDEN,
            "DEMO_DISABLED",
            "Start service with --demo",
        );
    };
    if let Err(e) = demo.demo_transfer(&req.batch_id, &req.holder, &req.zone, &req.country) {
        return fail(StatusCode::BAD_REQUEST, "DEMO_FAILED", &e.to_string());
    }
    let _ = state.eng.reconcile_all().await;
    Json(json!({ "ok": true })).into_response()
}

#[derive(Deserialize)]
struct DemoRedeemReq {
    batch_id: String,
    count: usize,
    #[serde(default)]
    country: String,
}

async fn handle_demo_redeem(
    State(state): State<Arc<FinanceServerState>>,
    headers: HeaderMap,
    body: Bytes,
) -> Response {
    if let Err(r) = check_post_and_auth(&state, &headers) {
        return r;
    }
    let req: DemoRedeemReq = match parse_json_body(&body) {
        Ok(r) => r,
        Err(r) => return r,
    };
    let Some(demo) = state.eng.source().as_demo().filter(|_| state.demo) else {
        return fail(
            StatusCode::FORBIDDEN,
            "DEMO_DISABLED",
            "Start service with --demo",
        );
    };
    let n = match demo.demo_redeem(&req.batch_id, req.count, &req.country) {
        Ok(n) => n,
        Err(e) => return fail(StatusCode::BAD_REQUEST, "DEMO_FAILED", &e.to_string()),
    };
    let _ = state.eng.reconcile_all().await;
    Json(json!({ "ok": true, "redeemed": n })).into_response()
}

async fn handle_contract(
    State(state): State<Arc<FinanceServerState>>,
    headers: HeaderMap,
    Path(id): Path<String>,
) -> Response {
    if let Err(r) = check_auth(&state, &headers) {
        return r;
    }
    contract_response(&state, &id).await
}

async fn contract_response(state: &FinanceServerState, id: &str) -> Response {
    let eng = state.eng.clone();
    let id_owned = id.to_string();
    let snap = match run_blocking(move || eng.contract_snapshot(&id_owned)).await {
        Ok(Some(s)) => s,
        Ok(None) => return fail(StatusCode::NOT_FOUND, "NOT_FOUND", "Contract not found"),
        Err(r) => return r,
    };
    Json(json!({
        "ok": true,
        "contract": snap.contract,
        "entries": snap.entries,
        "ledger_root": snap.ledger_root,
    }))
    .into_response()
}

#[derive(Clone, Serialize, Default)]
struct Kpi {
    escrow_locked: Money,
    payable_now: Money,
    bonuses_accrued: Money,
    blocked_units: usize,
    contracts: usize,
}

fn compute_kpis(contracts: &[Contract]) -> (String, Kpi, BTreeMap<String, Kpi>) {
    #[derive(Default)]
    struct KpiAcc {
        contracts: usize,
        escrow_locked: i128,
        payable_now: i128,
        bonuses_accrued: i128,
        blocked_units: usize,
    }
    let mut kpi_acc: BTreeMap<String, KpiAcc> = BTreeMap::new();
    let mut total_blocked_units: usize = 0;
    for c in contracts {
        let entry = kpi_acc.entry(c.currency.as_str().to_string()).or_default();
        entry.contracts = entry.contracts.saturating_add(1);
        match c.kind {
            ContractKind::Escrow => {
                if matches!(c.status, ContractStatus::Locked | ContractStatus::Accepted) {
                    entry.escrow_locked = entry
                        .escrow_locked
                        .saturating_add(i128::from(c.sum.minor()));
                }
            }
            ContractKind::Installment => {
                for t in &c.tranches {
                    if t.status == TrancheStatus::Payable {
                        entry.payable_now = entry
                            .payable_now
                            .saturating_add(i128::from(t.amount.minor()));
                    }
                }
            }
            ContractKind::Bonus => {
                if c.status == ContractStatus::Active {
                    entry.bonuses_accrued = entry
                        .bonuses_accrued
                        .saturating_add(i128::from(c.accrued_money.minor()));
                }
                entry.blocked_units = entry.blocked_units.saturating_add(c.blocked_units);
                total_blocked_units = total_blocked_units.saturating_add(c.blocked_units);
            }
        }
    }
    let clamp_money = |v: i128| Money(v.clamp(i128::from(i64::MIN), i128::from(i64::MAX)) as i64);
    let kpi_by_currency: BTreeMap<String, Kpi> = kpi_acc
        .into_iter()
        .map(|(ccy, a)| {
            (
                ccy,
                Kpi {
                    contracts: a.contracts,
                    escrow_locked: clamp_money(a.escrow_locked),
                    payable_now: clamp_money(a.payable_now),
                    bonuses_accrued: clamp_money(a.bonuses_accrued),
                    blocked_units: a.blocked_units,
                },
            )
        })
        .collect();

    let has_active_money = |k: &Kpi| {
        k.escrow_locked.minor() > 0 || k.payable_now.minor() > 0 || k.bonuses_accrued.minor() > 0
    };
    // Prefer DEFAULT_CURRENCY if it has active obligations, else any currency with active
    // obligations, else DEFAULT_CURRENCY if present, else the most recent contract's currency.
    let currency = if kpi_by_currency
        .get(DEFAULT_CURRENCY)
        .is_some_and(has_active_money)
    {
        DEFAULT_CURRENCY.to_string()
    } else if let Some((ccy, _)) = kpi_by_currency.iter().find(|(_, k)| has_active_money(k)) {
        ccy.clone()
    } else if kpi_by_currency.contains_key(DEFAULT_CURRENCY) {
        DEFAULT_CURRENCY.to_string()
    } else {
        contracts
            .first()
            .map(|c| c.currency.as_str().to_string())
            .unwrap_or_else(|| DEFAULT_CURRENCY.to_string())
    };

    let mut primary_kpi = kpi_by_currency.get(&currency).cloned().unwrap_or_default();
    primary_kpi.contracts = contracts.len();
    primary_kpi.blocked_units = total_blocked_units;
    (currency, primary_kpi, kpi_by_currency)
}

async fn handle_state(
    State(state): State<Arc<FinanceServerState>>,
    headers: HeaderMap,
) -> Response {
    if let Err(r) = check_auth(&state, &headers) {
        return r;
    }
    let eng = state.eng.clone();
    let (snap, reports) = match run_blocking(move || eng.state_snapshot_with_reports(30)).await {
        Ok(pair) => pair,
        Err(r) => return r,
    };

    let (currency, primary_kpi, kpi_by_currency) = compute_kpis(&snap.contracts);

    Json(json!({
        "ok": true,
        "demo": state.demo,
        "source": state.source_label,
        "currency": currency,
        "ledger_root": snap.ledger_root,
        "checkpoints": snap.checkpoints,
        "kpi": primary_kpi,
        "kpi_by_currency": kpi_by_currency,
        "contracts": snap.contracts,
        "balances": snap.balances,
        "ledger_tail": snap.ledger_tail,
        "reports": reports,
        "ts": chrono::Utc::now().timestamp(),
    }))
    .into_response()
}

async fn handle_reports(
    State(state): State<Arc<FinanceServerState>>,
    headers: HeaderMap,
) -> Response {
    if let Err(r) = check_auth(&state, &headers) {
        return r;
    }
    let eng = state.eng.clone();
    let Ok(reports) = tokio::task::spawn_blocking(move || eng.reports_list()).await else {
        return fail(
            StatusCode::INTERNAL_SERVER_ERROR,
            "INTERNAL",
            "Internal error",
        );
    };
    Json(json!({ "ok": true, "reports": reports })).into_response()
}

async fn handle_report_file(
    State(state): State<Arc<FinanceServerState>>,
    headers: HeaderMap,
    Path(file): Path<String>,
) -> Response {
    if let Err(r) = check_auth(&state, &headers) {
        return r;
    }
    let Ok(valid_name) = validate_report_filename(&file) else {
        return fail(
            StatusCode::BAD_REQUEST,
            "BAD_REPORT_NAME",
            "Invalid report filename",
        );
    };
    let full = state.eng.reports_dir().join(valid_name);
    let read_res = tokio::task::spawn_blocking(
        move || -> Result<Vec<u8>, (StatusCode, &'static str, &'static str)> {
            let lmeta = fs::symlink_metadata(&full)
                .map_err(|_| (StatusCode::NOT_FOUND, "NOT_FOUND", "Report not found"))?;
            if lmeta.file_type().is_symlink() || !lmeta.is_file() {
                return Err((StatusCode::FORBIDDEN, "FORBIDDEN", "Invalid report file"));
            }
            let f = File::open(&full)
                .map_err(|_| (StatusCode::NOT_FOUND, "NOT_FOUND", "Report not found"))?;
            let fmeta = f
                .metadata()
                .map_err(|_| (StatusCode::INTERNAL_SERVER_ERROR, "INTERNAL", "Stat failed"))?;
            if !fmeta.is_file() {
                return Err((StatusCode::FORBIDDEN, "FORBIDDEN", "Invalid report file"));
            }
            #[cfg(unix)]
            {
                use std::os::unix::fs::MetadataExt;
                if lmeta.dev() != fmeta.dev() || lmeta.ino() != fmeta.ino() {
                    return Err((StatusCode::FORBIDDEN, "FORBIDDEN", "Report file replaced"));
                }
            }
            if fmeta.len() > MAX_REPORT_BYTES as u64 {
                return Err((
                    StatusCode::PAYLOAD_TOO_LARGE,
                    "TOO_LARGE",
                    "Report exceeds size limit",
                ));
            }
            let mut raw = Vec::new();
            f.take((MAX_REPORT_BYTES + 1) as u64)
                .read_to_end(&mut raw)
                .map_err(|_| (StatusCode::INTERNAL_SERVER_ERROR, "INTERNAL", "Read failed"))?;
            if raw.len() > MAX_REPORT_BYTES {
                return Err((
                    StatusCode::PAYLOAD_TOO_LARGE,
                    "TOO_LARGE",
                    "Report exceeds size limit",
                ));
            }
            Ok(raw)
        },
    )
    .await;

    let raw = match read_res {
        Ok(Ok(bytes)) => bytes,
        Ok(Err((code, err, msg))) => return fail(code, err, msg),
        Err(_) => {
            return fail(
                StatusCode::INTERNAL_SERVER_ERROR,
                "INTERNAL",
                "Internal error",
            );
        }
    };
    let ct = if valid_name.ends_with(".csv") {
        "text/csv; charset=utf-8"
    } else {
        "application/json; charset=utf-8"
    };
    let disp = format!("attachment; filename=\"{valid_name}\"");
    let mut resp = ([(header::CONTENT_TYPE, ct)], raw).into_response();
    if let Ok(hv) = HeaderValue::from_str(&disp) {
        resp.headers_mut().insert(header::CONTENT_DISPOSITION, hv);
    }
    resp
}

async fn handle_web_index() -> Response {
    let Some(asset) = FinanceWebAssets::get("index.html") else {
        return StatusCode::INTERNAL_SERVER_ERROR.into_response();
    };
    (
        [(header::CONTENT_TYPE, "text/html; charset=utf-8")],
        asset.data.into_owned(),
    )
        .into_response()
}

async fn handle_static_asset(Path(file): Path<String>) -> Response {
    if !is_safe_asset_path(&file) {
        return StatusCode::NOT_FOUND.into_response();
    }
    let Some(asset) = FinanceWebAssets::get(&format!("assets/{file}")) else {
        return StatusCode::NOT_FOUND.into_response();
    };
    let ct = mime_for_asset_path(&file);
    (
        [
            (header::CONTENT_TYPE, ct),
            (header::CACHE_CONTROL, "public, max-age=86400"),
        ],
        asset.data.into_owned(),
    )
        .into_response()
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used)]
mod tests {
    use super::*;
    use std::net::{IpAddr, Ipv4Addr, SocketAddr};

    use axum::body::{Body, to_bytes};
    use geocoin_parts_core::server::build_loopback_allowed_hosts;
    use http::Request as HttpRequest;
    use tower::ServiceExt;

    use crate::source::{BackendSource, BatchSource, DemoSource};

    fn build_test_app_with_source(
        source: Arc<BatchSource>,
        admin_token: Option<&str>,
        allow_insecure_dev: bool,
        demo: bool,
        allowed_hosts: Option<Vec<String>>,
    ) -> (Router, tempfile::TempDir) {
        let tmp = tempfile::tempdir().unwrap();
        let db = tmp.path().join("finance.sqlite");
        let rep = tmp.path().join("reports");
        let eng = Arc::new(FinanceEngine::open(Some(&db), rep, source).unwrap());
        let state = Arc::new(FinanceServerState {
            eng,
            demo,
            source_label: "demo".into(),
            admin_token: admin_token.map(|t| Zeroizing::new(t.to_string())),
            allow_insecure_dev,
            allowed_hosts,
        });
        (build_router(state), tmp)
    }

    fn build_test_app(
        admin_token: Option<&str>,
        allow_insecure_dev: bool,
        demo: bool,
    ) -> (Router, Arc<BatchSource>, tempfile::TempDir) {
        let src = Arc::new(BatchSource::Demo(DemoSource::new()));
        let (router, tmp) =
            build_test_app_with_source(src.clone(), admin_token, allow_insecure_dev, demo, None);
        (router, src, tmp)
    }

    #[tokio::test]
    async fn finance_api_enforces_fail_closed_auth_csrf_mime_and_report_traversal() {
        // 1. Fail-closed when no auth and no dev/demo flag configured -> 403 AUTH_NOT_CONFIGURED
        let (closed_app, _, _tmp0) = build_test_app(None, false, false);
        let r0 = closed_app
            .oneshot(
                HttpRequest::builder()
                    .uri("/api/finance/state")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(r0.status(), StatusCode::FORBIDDEN);
        let j0: serde_json::Value =
            serde_json::from_slice(&to_bytes(r0.into_body(), 1024 * 1024).await.unwrap()).unwrap();
        assert_eq!(j0["error"], "AUTH_NOT_CONFIGURED");

        // 2. Bearer auth configured
        let tok = "super-secret-finance-token";
        let (app, src, _tmp) = build_test_app(Some(tok), false, false);

        // Unauthenticated POST without Content-Type MUST return 401 AUTH_REQUIRED (auth checked first!)
        let r_unauth = app
            .clone()
            .oneshot(
                HttpRequest::builder()
                    .method("POST")
                    .uri("/api/finance/checkpoint")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(r_unauth.status(), StatusCode::UNAUTHORIZED);
        let j_unauth: serde_json::Value =
            serde_json::from_slice(&to_bytes(r_unauth.into_body(), 1024 * 1024).await.unwrap())
                .unwrap();
        assert_eq!(j_unauth["error"], "AUTH_REQUIRED");

        // Authenticated POST with loose/wrong Content-Type -> 415 BAD_CONTENT_TYPE
        let r_mime = app
            .clone()
            .oneshot(
                HttpRequest::builder()
                    .method("POST")
                    .uri("/api/finance/checkpoint")
                    .header(header::AUTHORIZATION, format!("Bearer {tok}"))
                    .header(header::CONTENT_TYPE, "application/json-evil")
                    .body(Body::from("{}"))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(r_mime.status(), StatusCode::UNSUPPORTED_MEDIA_TYPE);

        // Cross-site Sec-Fetch-Site and cross-origin / non-UTF-8 Origin -> 403 CSRF_BLOCKED
        let r_sfs = app
            .clone()
            .oneshot(
                HttpRequest::builder()
                    .method("POST")
                    .uri("/api/finance/checkpoint")
                    .header(header::AUTHORIZATION, format!("Bearer {tok}"))
                    .header(header::CONTENT_TYPE, "application/json")
                    .header("sec-fetch-site", "cross-site")
                    .body(Body::from("{}"))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(r_sfs.status(), StatusCode::FORBIDDEN);

        let r_origin = app
            .clone()
            .oneshot(
                HttpRequest::builder()
                    .method("POST")
                    .uri("/api/finance/checkpoint")
                    .header(header::AUTHORIZATION, format!("Bearer {tok}"))
                    .header(header::CONTENT_TYPE, "application/json")
                    .header(header::HOST, "127.0.0.1:8091")
                    .header(header::ORIGIN, "https://evil.example")
                    .body(Body::from("{}"))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(r_origin.status(), StatusCode::FORBIDDEN);

        let r_non_utf8 = app
            .clone()
            .oneshot(
                HttpRequest::builder()
                    .method("POST")
                    .uri("/api/finance/checkpoint")
                    .header(header::AUTHORIZATION, format!("Bearer {tok}"))
                    .header(header::CONTENT_TYPE, "application/json")
                    .header(header::HOST, "127.0.0.1:8091")
                    .header(
                        header::ORIGIN,
                        HeaderValue::from_bytes(&[0xFF, 0xFE]).unwrap(),
                    )
                    .body(Body::from("{}"))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(r_non_utf8.status(), StatusCode::FORBIDDEN);

        // 3. Authenticated escrow lifecycle -> generates settlement report -> test /reports/{file}
        src.as_demo()
            .unwrap()
            .demo_transfer("DEMO-LOT-0001", "dist-madrid", "Madrid", "ES")
            .unwrap();

        let create_resp = app
            .clone()
            .oneshot(
                HttpRequest::builder()
                    .method("POST")
                    .uri("/api/finance/escrow")
                    .header(header::AUTHORIZATION, format!("Bearer {tok}"))
                    .header(header::CONTENT_TYPE, "application/json")
                    .header(header::HOST, "127.0.0.1:8091")
                    .header(header::ORIGIN, "http://127.0.0.1:8091")
                    .body(Body::from(
                        r#"{"batch_id":"DEMO-LOT-0001","sum_major":"1000.00","currency":"EUR","manufacturer":"Mfr","distributor":"Dist","zone":{"dealer_id":"dist-madrid","name":"Madrid","country":"ES"},"auto_release":true}"#,
                    ))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(create_resp.status(), StatusCode::OK);
        let created: serde_json::Value = serde_json::from_slice(
            &to_bytes(create_resp.into_body(), 1024 * 1024)
                .await
                .unwrap(),
        )
        .unwrap();
        let cid = created["contract"]["id"].as_str().unwrap().to_string();

        // Lock triggers auto-release because custody is already at dist-madrid (ES)
        let lock_resp = app
            .clone()
            .oneshot(
                HttpRequest::builder()
                    .method("POST")
                    .uri(format!("/api/finance/escrow/{cid}/lock"))
                    .header(header::AUTHORIZATION, format!("Bearer {tok}"))
                    .header(header::CONTENT_TYPE, "application/json")
                    .body(Body::from("{}"))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(lock_resp.status(), StatusCode::OK);
        let locked: serde_json::Value =
            serde_json::from_slice(&to_bytes(lock_resp.into_body(), 1024 * 1024).await.unwrap())
                .unwrap();
        assert_eq!(locked["contract"]["status"], "released");

        // Fetch state with Cache-Control: no-store and grab generated CSV report href
        let st_resp = app
            .clone()
            .oneshot(
                HttpRequest::builder()
                    .uri("/api/finance/state")
                    .header(header::AUTHORIZATION, format!("Bearer {tok}"))
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(st_resp.status(), StatusCode::OK);
        assert_eq!(
            st_resp.headers().get(header::CACHE_CONTROL).unwrap(),
            "no-store, max-age=0"
        );
        let st_json: serde_json::Value =
            serde_json::from_slice(&to_bytes(st_resp.into_body(), 1024 * 1024).await.unwrap())
                .unwrap();
        let csv_href = st_json["reports"][0]["csv"].as_str().unwrap().to_string();

        // Path traversal attempt on /reports/ MUST be rejected!
        let trav = app
            .clone()
            .oneshot(
                HttpRequest::builder()
                    .uri("/reports/..%2Ffinance.sqlite")
                    .header(header::AUTHORIZATION, format!("Bearer {tok}"))
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert!(matches!(
            trav.status(),
            StatusCode::BAD_REQUEST | StatusCode::NOT_FOUND
        ));

        // Unauthenticated report download -> 401; authenticated -> 200 CSV + no-store
        let unauth_rep = app
            .clone()
            .oneshot(
                HttpRequest::builder()
                    .uri(&csv_href)
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(unauth_rep.status(), StatusCode::UNAUTHORIZED);

        let ok_rep = app
            .oneshot(
                HttpRequest::builder()
                    .uri(&csv_href)
                    .header(header::AUTHORIZATION, format!("Bearer {tok}"))
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(ok_rep.status(), StatusCode::OK);
        assert_eq!(
            ok_rep.headers().get(header::CACHE_CONTROL).unwrap(),
            "no-store, max-age=0"
        );
    }

    #[tokio::test]
    async fn unauthenticated_host_guard_blocks_dns_rebinding() {
        let allowed =
            build_loopback_allowed_hosts(SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), 8091));
        let src = Arc::new(BatchSource::Demo(DemoSource::new()));
        let (app, _tmp) = build_test_app_with_source(src, None, false, true, Some(allowed));

        let evil = app
            .clone()
            .oneshot(
                HttpRequest::builder()
                    .uri("/api/finance/state")
                    .header(header::HOST, "attacker.example:8091")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(evil.status(), StatusCode::FORBIDDEN);
        assert!(evil.headers().contains_key(header::X_FRAME_OPTIONS));

        let ok = app
            .oneshot(
                HttpRequest::builder()
                    .uri("/api/finance/state")
                    .header(header::HOST, "localhost:8091")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(ok.status(), StatusCode::OK);
    }

    #[tokio::test]
    async fn bonus_close_fails_closed_when_source_unavailable() {
        // Bind an ephemeral port and immediately drop the listener so connection is refused.
        let dead_listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let dead_addr = dead_listener.local_addr().unwrap();
        drop(dead_listener);

        let bs = BackendSource::new(&format!("http://{dead_addr}"), None, false).unwrap();
        let src = Arc::new(BatchSource::Backend(bs));
        let tok = "finance-strict-close-token";
        let (app, _tmp) = build_test_app_with_source(src, Some(tok), false, false, None);

        let create_resp = app
            .clone()
            .oneshot(
                HttpRequest::builder()
                    .method("POST")
                    .uri("/api/finance/bonus")
                    .header(header::AUTHORIZATION, format!("Bearer {tok}"))
                    .header(header::CONTENT_TYPE, "application/json")
                    .body(Body::from(
                        r#"{"batch_id":"LOT-OFFLINE-1","pool_major":"1000.00","currency":"EUR","chain_id":"chain-1","chain_name":"Chain 1","allowed_countries":["ES"]}"#,
                    ))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(create_resp.status(), StatusCode::OK);
        let created: serde_json::Value = serde_json::from_slice(
            &to_bytes(create_resp.into_body(), 1024 * 1024)
                .await
                .unwrap(),
        )
        .unwrap();
        let cid = created["contract"]["id"].as_str().unwrap();

        let close_resp = app
            .oneshot(
                HttpRequest::builder()
                    .method("POST")
                    .uri(format!("/api/finance/bonus/{cid}/close"))
                    .header(header::AUTHORIZATION, format!("Bearer {tok}"))
                    .header(header::CONTENT_TYPE, "application/json")
                    .body(Body::from("{}"))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(close_resp.status(), StatusCode::BAD_GATEWAY);
        let j: serde_json::Value =
            serde_json::from_slice(&to_bytes(close_resp.into_body(), 1024 * 1024).await.unwrap())
                .unwrap();
        assert_eq!(j["error"], "SOURCE_UNAVAILABLE");
    }

    #[tokio::test]
    async fn money_rejects_json_float_and_auth_returns_www_authenticate_and_local_checkpoint() {
        let tok = "finance-token-check";
        let (app, _, _tmp) = build_test_app(Some(tok), false, false);

        // 401 must carry WWW-Authenticate: Bearer
        let r_unauth = app
            .clone()
            .oneshot(
                HttpRequest::builder()
                    .uri("/api/finance/state")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(r_unauth.status(), StatusCode::UNAUTHORIZED);
        assert_eq!(
            r_unauth.headers().get(header::WWW_AUTHENTICATE).unwrap(),
            "Bearer"
        );

        // JSON float sum_major must be rejected
        let r_float = app
            .clone()
            .oneshot(
                HttpRequest::builder()
                    .method("POST")
                    .uri("/api/finance/escrow")
                    .header(header::AUTHORIZATION, format!("Bearer {tok}"))
                    .header(header::CONTENT_TYPE, "application/json")
                    .body(Body::from(
                        r#"{"batch_id":"DEMO-LOT-0001","sum_major":100.1,"currency":"EUR","manufacturer":"M","distributor":"D","zone":{"dealer_id":"d1","country":"ES"}}"#,
                    ))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(r_float.status(), StatusCode::BAD_REQUEST);

        // Default-port :80 Origin matches bare Host; non-demo checkpoint records kind="local"
        let r_cp = app
            .oneshot(
                HttpRequest::builder()
                    .method("POST")
                    .uri("/api/finance/checkpoint")
                    .header(header::AUTHORIZATION, format!("Bearer {tok}"))
                    .header(header::CONTENT_TYPE, "application/json")
                    .header(header::HOST, "127.0.0.1")
                    .header(header::ORIGIN, "http://127.0.0.1:80")
                    .body(Body::from("{}"))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(r_cp.status(), StatusCode::OK);
        let j_cp: serde_json::Value =
            serde_json::from_slice(&to_bytes(r_cp.into_body(), 1024 * 1024).await.unwrap())
                .unwrap();
        assert_eq!(j_cp["checkpoint"]["kind"], "local");
    }
}
