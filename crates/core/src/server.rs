//! Shared HTTP security, Host/CSRF/Content-Type validation, and graceful shutdown
//! helpers for GeoCoin Parts web services (`backend`, `finance`, `batch-studio`).

use std::net::SocketAddr;

use axum::body::Body;
use axum::http::{HeaderMap, HeaderValue, StatusCode, header};
use axum::response::{IntoResponse, Response};
use serde_json::json;

use crate::security::{is_safe_asset_path, mime_for_asset_path, verify_bearer_header};

/// Returns the static bytes of a shared UI brand/font asset embedded once in `crates/core/assets/`.
#[must_use]
pub fn shared_web_asset(file: &str) -> Option<&'static [u8]> {
    match file {
        "geocoin-mark.png" => Some(include_bytes!("../assets/geocoin-mark.png")),
        "jetbrains-mono-cyrillic-wght-normal.woff2" => Some(include_bytes!(
            "../assets/jetbrains-mono-cyrillic-wght-normal.woff2"
        )),
        "jetbrains-mono-latin-wght-normal.woff2" => Some(include_bytes!(
            "../assets/jetbrains-mono-latin-wght-normal.woff2"
        )),
        "manrope-cyrillic-wght-normal.woff2" => Some(include_bytes!(
            "../assets/manrope-cyrillic-wght-normal.woff2"
        )),
        "manrope-latin-wght-normal.woff2" => {
            Some(include_bytes!("../assets/manrope-latin-wght-normal.woff2"))
        }
        "oswald-cyrillic-wght-normal.woff2" => Some(include_bytes!(
            "../assets/oswald-cyrillic-wght-normal.woff2"
        )),
        "oswald-latin-wght-normal.woff2" => {
            Some(include_bytes!("../assets/oswald-latin-wght-normal.woff2"))
        }
        _ => None,
    }
}

/// Serves a validated shared UI static asset from `/assets/{file}` with canonical MIME type
/// and long-lived immutable browser caching.
pub fn serve_shared_asset(file: &str) -> Response<Body> {
    if !is_safe_asset_path(file) || file.contains('/') {
        return StatusCode::NOT_FOUND.into_response();
    }
    let Some(bytes) = shared_web_asset(file) else {
        return StatusCode::NOT_FOUND.into_response();
    };
    let ct = mime_for_asset_path(file);
    (
        [
            (header::CONTENT_TYPE, ct),
            (header::CACHE_CONTROL, "public, max-age=86400"),
        ],
        bytes,
    )
        .into_response()
}

/// Security response header policy applied to all HTTP responses from a service.
#[derive(Clone, Copy, Debug)]
pub struct SecurityHeaders {
    pub csp: &'static str,
    pub permissions_policy: &'static str,
}

impl SecurityHeaders {
    pub const fn new(csp: &'static str, permissions_policy: &'static str) -> Self {
        Self {
            csp,
            permissions_policy,
        }
    }

    /// Applies hardened default browser security headers to `headers`.
    pub fn apply(&self, headers: &mut HeaderMap) {
        headers.insert(
            header::X_CONTENT_TYPE_OPTIONS,
            HeaderValue::from_static("nosniff"),
        );
        headers.insert(header::X_FRAME_OPTIONS, HeaderValue::from_static("DENY"));
        headers.insert(
            header::REFERRER_POLICY,
            HeaderValue::from_static("no-referrer"),
        );
        headers.insert(
            header::HeaderName::from_static("permissions-policy"),
            HeaderValue::from_static(self.permissions_policy),
        );
        headers.insert(
            header::HeaderName::from_static("cross-origin-opener-policy"),
            HeaderValue::from_static("same-origin"),
        );
        headers.insert(
            header::HeaderName::from_static("cross-origin-resource-policy"),
            HeaderValue::from_static("same-origin"),
        );
        headers.insert(
            header::CONTENT_SECURITY_POLICY,
            HeaderValue::from_static(self.csp),
        );
    }
}

/// Builds the allowed `Host` header values for a loopback-bound HTTP server
/// (used to block DNS-rebinding attacks on unauthenticated local UIs).
#[must_use]
pub fn build_loopback_allowed_hosts(addr: SocketAddr) -> Vec<String> {
    let port = addr.port();
    let mut hosts = vec![
        format!("127.0.0.1:{port}"),
        format!("localhost:{port}"),
        format!("[::1]:{port}"),
    ];
    let bound_host = if addr.ip().is_ipv6() {
        format!("[{}]:{port}", addr.ip())
    } else {
        format!("{}:{port}", addr.ip())
    };
    if !hosts.iter().any(|h| h.eq_ignore_ascii_case(&bound_host)) {
        hosts.push(bound_host);
    }
    if port == 80 {
        hosts.push("127.0.0.1".into());
        hosts.push("localhost".into());
        hosts.push("[::1]".into());
    }
    hosts
}

/// Validates that the request carries exactly one valid UTF-8 `Host` header
/// matching `allowed_hosts` (case-insensitively). Rejects missing, duplicated,
/// or non-UTF-8 `Host` headers to prevent DNS rebinding.
#[must_use]
pub fn check_loopback_host(headers: &HeaderMap, allowed_hosts: &[String]) -> bool {
    let mut seen: Option<&str> = None;
    for hv in headers.get_all(header::HOST) {
        let Ok(raw) = hv.to_str() else {
            return false;
        };
        if seen.is_some() {
            return false;
        }
        seen = Some(raw.trim());
    }
    let Some(host) = seen else {
        return false;
    };
    allowed_hosts.iter().any(|h| h.eq_ignore_ascii_case(host))
}

/// Validates that every `Content-Type` header on the request is valid UTF-8 and
/// has exact media-type essence `application/json` (ignoring optional parameters
/// after `;`, such as `; charset=utf-8`). Requires at least one header.
#[must_use]
pub fn require_json_content_type(headers: &HeaderMap) -> bool {
    let mut count = 0usize;
    for hv in headers.get_all(header::CONTENT_TYPE) {
        let Ok(raw) = hv.to_str() else {
            return false;
        };
        let essence = raw.split(';').next().unwrap_or("").trim();
        if !essence.eq_ignore_ascii_case("application/json") {
            return false;
        }
        count += 1;
    }
    count > 0
}

/// Normalizes an HTTP/HTTPS authority (`host` or `host:port`, including `[ipv6]:port`)
/// to lowercase and strips the scheme's default port (`:80` for `http`, `:443` for `https`).
fn normalize_authority(scheme: &str, authority: &str) -> Option<String> {
    let auth = authority.trim();
    if auth.is_empty()
        || auth.contains('/')
        || auth.contains('?')
        || auth.contains('#')
        || auth.contains('@')
        || auth.bytes().any(|b| b.is_ascii_whitespace() || b < 0x21)
    {
        return None;
    }
    let default_port = match scheme {
        "http" => "80",
        "https" => "443",
        _ => return None,
    };
    let lower = auth.to_ascii_lowercase();
    if let Some(rest) = lower.strip_prefix('[') {
        let (addr, after) = rest.split_once(']')?;
        if addr.is_empty() {
            return None;
        }
        if after.is_empty() {
            return Some(format!("[{addr}]"));
        }
        let port = after.strip_prefix(':')?;
        if port.is_empty() || !port.bytes().all(|b| b.is_ascii_digit()) {
            return None;
        }
        if port == default_port {
            Some(format!("[{addr}]"))
        } else {
            Some(format!("[{addr}]:{port}"))
        }
    } else if let Some((host, port)) = lower.rsplit_once(':') {
        if host.is_empty()
            || host.contains(':')
            || port.is_empty()
            || !port.bytes().all(|b| b.is_ascii_digit())
        {
            return None;
        }
        if port == default_port {
            Some(host.to_string())
        } else {
            Some(format!("{host}:{port}"))
        }
    } else {
        Some(lower)
    }
}

/// Enforces browser CSRF defenses on state-changing HTTP endpoints:
/// 1. Inspects **all** `Sec-Fetch-Site` headers; fails closed on non-UTF-8 or any value
///    other than `same-origin` / `none`.
/// 2. Inspects **all** `Origin` headers; fails closed on non-UTF-8, duplicates, `"null"`,
///    malformed origins, or mismatch against the request `Host` header (normalizing default
///    ports `:80`/`:443`).
pub fn check_csrf_headers(headers: &HeaderMap) -> Result<(), &'static str> {
    for hv in headers.get_all("sec-fetch-site") {
        let Ok(raw) = hv.to_str() else {
            return Err("invalid Sec-Fetch-Site header");
        };
        let v = raw.trim();
        if !v.eq_ignore_ascii_case("same-origin") && !v.eq_ignore_ascii_case("none") {
            return Err("cross-site request blocked by Sec-Fetch-Site");
        }
    }

    let mut origin_val: Option<&str> = None;
    for hv in headers.get_all(header::ORIGIN) {
        let Ok(raw) = hv.to_str() else {
            return Err("invalid Origin header");
        };
        if origin_val.is_some() {
            return Err("duplicate Origin header");
        }
        origin_val = Some(raw.trim());
    }

    if let Some(origin) = origin_val {
        if origin.is_empty() || origin.eq_ignore_ascii_case("null") {
            return Err("missing or null Origin header");
        }
        let (scheme, authority) = origin.split_once("://").ok_or("malformed Origin header")?;
        let scheme_lc = scheme.to_ascii_lowercase();
        let norm_origin =
            normalize_authority(&scheme_lc, authority).ok_or("malformed Origin authority")?;

        let mut host_val: Option<&str> = None;
        for hv in headers.get_all(header::HOST) {
            let Ok(raw) = hv.to_str() else {
                return Err("invalid Host header");
            };
            if host_val.is_some() {
                return Err("duplicate Host header");
            }
            host_val = Some(raw.trim());
        }
        let host = host_val.ok_or("missing Host header")?;
        let norm_host = normalize_authority(&scheme_lc, host).ok_or("malformed Host header")?;
        if norm_origin != norm_host {
            return Err("cross-origin request blocked");
        }
    }

    Ok(())
}

/// Checks `Authorization: Bearer <token>` from `HeaderMap` in constant time.
/// Fails closed if `expected` is empty or the header is missing/non-UTF-8/mismatched.
#[must_use]
pub fn check_bearer_auth(headers: &HeaderMap, expected: &str) -> bool {
    let mut seen: Option<&str> = None;
    for hv in headers.get_all(header::AUTHORIZATION) {
        let Ok(raw) = hv.to_str() else {
            return false;
        };
        if seen.is_some() {
            return false;
        }
        seen = Some(raw);
    }
    verify_bearer_header(seen, expected)
}

/// Builds a standardized JSON error response (`{"error": code, "message": message}`).
pub fn json_error_response(status: StatusCode, code: &str, message: &str) -> Response<Body> {
    (
        status,
        axum::Json(json!({ "error": code, "message": message })),
    )
        .into_response()
}

/// Builds a `401 Unauthorized` JSON response with `WWW-Authenticate: Bearer`.
pub fn unauthorized_bearer_response(message: &str) -> Response<Body> {
    let mut resp = json_error_response(StatusCode::UNAUTHORIZED, "UNAUTHORIZED", message);
    resp.headers_mut()
        .insert(header::WWW_AUTHENTICATE, HeaderValue::from_static("Bearer"));
    resp
}

/// Resolves when either `SIGINT` (Ctrl-C) or Unix `SIGTERM` is received, allowing
/// axum servers to drain active connections and shut down cleanly.
pub async fn shutdown_signal() {
    let ctrl_c = async {
        let _ = tokio::signal::ctrl_c().await;
    };

    #[cfg(unix)]
    let terminate = async {
        if let Ok(mut sig) =
            tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate())
        {
            sig.recv().await;
        } else {
            std::future::pending::<()>().await;
        }
    };

    #[cfg(not(unix))]
    let terminate = std::future::pending::<()>();

    tokio::select! {
        () = ctrl_c => {},
        () = terminate => {},
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used)]
mod tests {
    use super::*;
    use std::net::{IpAddr, Ipv4Addr, Ipv6Addr};

    #[test]
    fn loopback_hosts_format_ipv6_correctly_on_port_80() {
        let hosts80 =
            build_loopback_allowed_hosts(SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), 80));
        assert!(hosts80.contains(&"127.0.0.1".to_string()));
        assert!(hosts80.contains(&"localhost".to_string()));
        assert!(hosts80.contains(&"[::1]".to_string()));
        assert!(!hosts80.contains(&"::1".to_string()));

        let hosts_v6 =
            build_loopback_allowed_hosts(SocketAddr::new(IpAddr::V6(Ipv6Addr::LOCALHOST), 8095));
        assert!(hosts_v6.contains(&"[::1]:8095".to_string()));
        assert!(hosts_v6.contains(&"localhost:8095".to_string()));
    }

    #[test]
    fn check_loopback_host_blocks_rebinding_and_duplicates() {
        let hosts =
            build_loopback_allowed_hosts(SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), 8080));

        let mut ok = HeaderMap::new();
        ok.insert(header::HOST, HeaderValue::from_static("LOCALHOST:8080"));
        assert!(check_loopback_host(&ok, &hosts));

        let mut rebind = HeaderMap::new();
        rebind.insert(header::HOST, HeaderValue::from_static("evil.attacker:8080"));
        assert!(!check_loopback_host(&rebind, &hosts));

        let mut dup = HeaderMap::new();
        dup.append(header::HOST, HeaderValue::from_static("localhost:8080"));
        dup.append(header::HOST, HeaderValue::from_static("evil.attacker"));
        assert!(!check_loopback_host(&dup, &hosts));
    }

    #[test]
    fn require_json_content_type_checks_all_headers_and_essence() {
        let mut h = HeaderMap::new();
        assert!(!require_json_content_type(&h));

        h.insert(
            header::CONTENT_TYPE,
            HeaderValue::from_static("application/json; charset=utf-8"),
        );
        assert!(require_json_content_type(&h));

        // Prefix spoof must be rejected
        h.insert(
            header::CONTENT_TYPE,
            HeaderValue::from_static("application/json+evil"),
        );
        assert!(!require_json_content_type(&h));

        // Duplicate headers where one is text/plain must be rejected
        let mut dup = HeaderMap::new();
        dup.append(
            header::CONTENT_TYPE,
            HeaderValue::from_static("application/json"),
        );
        dup.append(header::CONTENT_TYPE, HeaderValue::from_static("text/plain"));
        assert!(!require_json_content_type(&dup));
    }

    #[test]
    fn check_csrf_headers_handles_default_ports_ipv6_and_malformed() {
        // Matching default HTTP port
        let mut h = HeaderMap::new();
        h.insert(header::HOST, HeaderValue::from_static("example.com"));
        h.insert(
            header::ORIGIN,
            HeaderValue::from_static("http://example.com:80"),
        );
        assert!(check_csrf_headers(&h).is_ok());

        // Matching default HTTPS port on IPv6
        let mut v6 = HeaderMap::new();
        v6.insert(header::HOST, HeaderValue::from_static("[::1]:443"));
        v6.insert(header::ORIGIN, HeaderValue::from_static("https://[::1]"));
        assert!(check_csrf_headers(&v6).is_ok());

        // Cross-origin blocked
        let mut bad_origin = HeaderMap::new();
        bad_origin.insert(header::HOST, HeaderValue::from_static("localhost:8080"));
        bad_origin.insert(header::ORIGIN, HeaderValue::from_static("http://evil.com"));
        assert!(check_csrf_headers(&bad_origin).is_err());

        // Null origin blocked
        let mut null_origin = HeaderMap::new();
        null_origin.insert(header::HOST, HeaderValue::from_static("localhost:8080"));
        null_origin.insert(header::ORIGIN, HeaderValue::from_static("null"));
        assert!(check_csrf_headers(&null_origin).is_err());

        // Duplicate Sec-Fetch-Site where second is cross-site -> blocked
        let mut dup_sfs = HeaderMap::new();
        dup_sfs.append("sec-fetch-site", HeaderValue::from_static("same-origin"));
        dup_sfs.append("sec-fetch-site", HeaderValue::from_static("cross-site"));
        assert!(check_csrf_headers(&dup_sfs).is_err());

        // Non-UTF-8 Sec-Fetch-Site -> fail closed
        let mut non_utf8 = HeaderMap::new();
        non_utf8.insert(
            "sec-fetch-site",
            HeaderValue::from_bytes(&[0xFF, 0xFE]).unwrap(),
        );
        assert!(check_csrf_headers(&non_utf8).is_err());
    }

    #[test]
    fn serve_shared_asset_returns_known_files_and_rejects_traversal() {
        for name in [
            "geocoin-mark.png",
            "jetbrains-mono-cyrillic-wght-normal.woff2",
            "jetbrains-mono-latin-wght-normal.woff2",
            "manrope-cyrillic-wght-normal.woff2",
            "manrope-latin-wght-normal.woff2",
            "oswald-cyrillic-wght-normal.woff2",
            "oswald-latin-wght-normal.woff2",
        ] {
            let resp = serve_shared_asset(name);
            assert_eq!(resp.status(), StatusCode::OK, "asset {name}");
            assert!(resp.headers().contains_key(header::CONTENT_TYPE));
        }
        assert_eq!(
            serve_shared_asset("../Cargo.toml").status(),
            StatusCode::NOT_FOUND
        );
        assert_eq!(
            serve_shared_asset("missing.woff2").status(),
            StatusCode::NOT_FOUND
        );
    }
}
