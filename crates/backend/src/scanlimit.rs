//! Hardened sliding-window rate limiter, trusted-proxy IP extraction,
//! and replay-protected HMAC scanner token verification.

use std::collections::{HashMap, VecDeque};
use std::net::{IpAddr, SocketAddr};
use std::sync::Mutex;
use std::time::{Duration, Instant};

use axum::http::HeaderMap;
use geocoin_parts_core::{ScanSource, ct_eq_str};
use hmac::{Hmac, Mac};
use ipnet::IpNet;
use sha2::Sha256;

type HmacSha256 = Hmac<Sha256>;

/// Hard upper bound on tracked keys per limiter to guarantee OOM DoS immunity.
const MAX_LIMITER_KEYS: usize = 100_000;
/// Hard upper bound on replay cache entries for the ±300s scanner token window.
const MAX_REPLAY_ENTRIES: usize = 200_000;
/// Minimum cooldown between capacity-triggered full-map sweeps (prevents O(N) mutex-convoy DoS).
const MIN_CAP_SWEEP_INTERVAL: Duration = Duration::from_secs(1);

/// Sliding-window rate limiter using monotonic [`Instant`] clocks with automatic
/// expiration sweeping and a strict upper bound on map cardinality.
pub struct RateLimiter {
    window: Duration,
    max: usize,
    inner: Mutex<LimiterState>,
}

struct LimiterState {
    hits: HashMap<String, VecDeque<Instant>>,
    last_sweep: Instant,
}

impl RateLimiter {
    #[must_use]
    pub fn new(window: Duration, max: usize) -> Self {
        Self {
            window,
            max,
            inner: Mutex::new(LimiterState {
                hits: HashMap::new(),
                last_sweep: Instant::now(),
            }),
        }
    }

    /// Returns `Ok(())` if allowed, or `Err(retry_after_secs)` if rate-limited.
    pub fn allow(&self, key: &str) -> Result<(), u64> {
        if self.max == 0 || self.window.is_zero() {
            return Ok(());
        }
        let now = Instant::now();
        let mut st = match self.inner.lock() {
            Ok(g) => g,
            Err(p) => p.into_inner(),
        };

        // Periodically sweep expired keys, throttling cap-triggered sweeps to prevent O(N) DoS.
        let elapsed = now.saturating_duration_since(st.last_sweep);
        let need_sweep = elapsed >= self.window
            || (st.hits.len() >= MAX_LIMITER_KEYS
                && !st.hits.contains_key(key)
                && elapsed >= MIN_CAP_SWEEP_INTERVAL);
        if need_sweep {
            let window = self.window;
            st.hits.retain(|_, q| {
                while let Some(&front) = q.front() {
                    if now.saturating_duration_since(front) >= window {
                        q.pop_front();
                    } else {
                        break;
                    }
                }
                !q.is_empty()
            });
            st.last_sweep = now;
        }
        // If still at cap under active flood, reject unknown keys conservatively in O(1).
        if st.hits.len() >= MAX_LIMITER_KEYS && !st.hits.contains_key(key) {
            return Err(self.window.as_secs().max(1));
        }

        let entry = match st.hits.get_mut(key) {
            Some(q) => q,
            None => st.hits.entry(key.to_string()).or_default(),
        };
        while let Some(&front) = entry.front() {
            if now.saturating_duration_since(front) >= self.window {
                entry.pop_front();
            } else {
                break;
            }
        }
        if entry.len() >= self.max {
            let wait = entry
                .front()
                .map(|&oldest| {
                    let rem = self
                        .window
                        .saturating_sub(now.saturating_duration_since(oldest));
                    (rem.as_millis().div_ceil(1000) as u64).max(1)
                })
                .unwrap_or(1);
            return Err(wait);
        }
        entry.push_back(now);
        Ok(())
    }
}

/// Extracts client IP safely: ONLY honors `X-Forwarded-For` / `X-Real-IP` when
/// `peer` belongs to an explicitly configured trusted-proxy CIDR list.
/// Canonicalizes IPv4-mapped IPv6 addresses (`::ffff:a.b.c.d` -> `a.b.c.d`), matches
/// both native and IPv4-mapped IPv6 proxy CIDRs, fails closed on non-UTF-8 or malformed
/// `X-Forwarded-For` (never falling through to `X-Real-IP` when `X-Forwarded-For` is
/// present), and never returns a trusted proxy IP from `X-Real-IP`.
#[must_use]
pub fn client_ip(peer: SocketAddr, headers: &HeaderMap, trusted_proxies: &[IpNet]) -> String {
    let peer_ip = peer.ip().to_canonical();
    let is_trusted = |ip: IpAddr| {
        let canon = ip.to_canonical();
        trusted_proxies.iter().any(|net| {
            net.contains(&canon)
                || match canon {
                    IpAddr::V4(v4) => net.contains(&IpAddr::V6(v4.to_ipv6_mapped())),
                    IpAddr::V6(_) => false,
                }
        })
    };

    if is_trusted(peer_ip) {
        let xff_all = headers.get_all("x-forwarded-for");
        let mut xff_vals: Vec<&str> = Vec::new();
        for hv in xff_all {
            let Ok(raw) = hv.to_str() else {
                // Fail closed on non-UTF-8 X-Forwarded-For instead of skipping or falling back.
                return peer_ip.to_string();
            };
            xff_vals.push(raw);
        }
        if !xff_vals.is_empty() {
            for xff in xff_vals.into_iter().rev() {
                for part in xff.rsplit(',') {
                    let token = part.trim();
                    if token.is_empty() {
                        continue;
                    }
                    match token.parse::<IpAddr>() {
                        Ok(ip) => {
                            let canon = ip.to_canonical();
                            if !is_trusted(canon) {
                                return canon.to_string();
                            }
                        }
                        // Abort on malformed hop and fail closed to peer_ip (never fall back to X-Real-IP).
                        Err(_) => return peer_ip.to_string(),
                    }
                }
            }
            return peer_ip.to_string();
        }

        let mut xri_val: Option<&str> = None;
        for hv in headers.get_all("x-real-ip") {
            let Ok(raw) = hv.to_str() else {
                return peer_ip.to_string();
            };
            if xri_val.is_some() {
                return peer_ip.to_string();
            }
            xri_val = Some(raw.trim());
        }
        if let Some(xri) = xri_val {
            if let Ok(ip) = xri.parse::<IpAddr>() {
                let canon = ip.to_canonical();
                if !is_trusted(canon) {
                    return canon.to_string();
                }
            }
        }
    }
    peer_ip.to_string()
}

/// Normalizes IPv6 client addresses to their `/64` prefix for rate-limiter keys so a single
/// client rotating addresses across a `/64` allocation cannot exhaust `MAX_LIMITER_KEYS`.
#[must_use]
pub fn rate_limit_ip_key(ip_str: &str) -> String {
    match ip_str.parse::<IpAddr>() {
        Ok(IpAddr::V6(v6)) => {
            let canon = IpAddr::V6(v6).to_canonical();
            match canon {
                IpAddr::V4(v4) => v4.to_string(),
                IpAddr::V6(v6c) => {
                    let segs = v6c.segments();
                    format!(
                        "{:x}:{:x}:{:x}:{:x}::/64",
                        segs[0], segs[1], segs[2], segs[3]
                    )
                }
            }
        }
        Ok(IpAddr::V4(v4)) => v4.to_string(),
        Err(_) => ip_str.to_string(),
    }
}

/// Computes HMAC-SHA256 scanner signature covering unit_id, normalized coordinates,
/// timestamp, source (`public`|`dealer`), and optional replay nonce.
#[must_use]
pub fn compute_scan_token(
    key: &[u8],
    unit_id_hex: &str,
    lat: f64,
    lon: f64,
    ts: i64,
    source: ScanSource,
    nonce: &str,
) -> String {
    let lat_n = if lat == 0.0 { 0.0 } else { lat };
    let lon_n = if lon == 0.0 { 0.0 } else { lon };
    // HmacSha256 accepts any key length; new_from_slice cannot fail for SHA-256.
    #[allow(clippy::expect_used)]
    let mut mac = HmacSha256::new_from_slice(key).expect("HMAC-SHA256 accepts any key size");
    let msg = if nonce.is_empty() {
        format!(
            "{unit_id_hex}|{lat_n:.6}|{lon_n:.6}|{ts}|{}",
            source.as_str()
        )
    } else {
        format!(
            "{unit_id_hex}|{lat_n:.6}|{lon_n:.6}|{ts}|{}|{nonce}",
            source.as_str()
        )
    };
    mac.update(msg.as_bytes());
    hex::encode(mac.finalize().into_bytes())
}

/// Constant-time verification of `provided_hex` against [`compute_scan_token`].
#[must_use]
#[allow(clippy::too_many_arguments)]
pub fn verify_scan_token(
    key: &[u8],
    provided_hex: &str,
    unit_id_hex: &str,
    lat: f64,
    lon: f64,
    ts: i64,
    source: ScanSource,
    nonce: &str,
) -> bool {
    let expected = compute_scan_token(key, unit_id_hex, lat, lon, ts, source, nonce);
    let got = provided_hex.trim().to_ascii_lowercase();
    ct_eq_str(&got, &expected)
}

/// Bounded replay-protection cache rejecting duplicate scanner tokens within TTL.
pub struct ReplayCache {
    ttl: Duration,
    inner: Mutex<ReplayState>,
}

struct ReplayState {
    entries: HashMap<String, Instant>,
    last_sweep: Instant,
}

impl ReplayCache {
    #[must_use]
    pub fn new(ttl: Duration) -> Self {
        Self {
            ttl,
            inner: Mutex::new(ReplayState {
                entries: HashMap::new(),
                last_sweep: Instant::now(),
            }),
        }
    }

    /// Returns `true` if `token` has NOT been seen within TTL (and records it),
    /// or `false` if this is a replay. Normalizes hex casing so uppercase/mixed-case
    /// variants cannot bypass replay protection.
    pub fn check_and_insert(&self, token: &str) -> bool {
        let key = token.trim().to_ascii_lowercase();
        let now = Instant::now();
        let mut st = match self.inner.lock() {
            Ok(g) => g,
            Err(p) => p.into_inner(),
        };
        let elapsed = now.saturating_duration_since(st.last_sweep);
        if elapsed >= self.ttl
            || (st.entries.len() >= MAX_REPLAY_ENTRIES && elapsed >= MIN_CAP_SWEEP_INTERVAL)
        {
            let ttl = self.ttl;
            st.entries
                .retain(|_, seen| now.saturating_duration_since(*seen) < ttl);
            st.last_sweep = now;
        }
        if let Some(&seen) = st.entries.get(&key) {
            if now.saturating_duration_since(seen) < self.ttl {
                return false;
            }
        }
        if st.entries.len() >= MAX_REPLAY_ENTRIES && !st.entries.contains_key(&key) {
            return false;
        }
        st.entries.insert(key, now);
        true
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used)]
mod tests {
    use super::*;
    use std::net::Ipv4Addr;

    #[test]
    fn untrusted_client_cannot_spoof_x_real_ip() {
        let peer = SocketAddr::new(IpAddr::V4(Ipv4Addr::new(203, 0, 113, 9)), 4444);
        let mut hdrs = HeaderMap::new();
        hdrs.insert("x-real-ip", "1.2.3.4".parse().unwrap());
        hdrs.insert("x-forwarded-for", "5.6.7.8".parse().unwrap());
        // No trusted proxies -> headers MUST be ignored
        assert_eq!(client_ip(peer, &hdrs, &[]), "203.0.113.9");

        // With peer in trusted proxy CIDR -> rightmost untrusted XFF wins across multiple headers
        let trusted: Vec<IpNet> = vec!["203.0.113.0/24".parse().unwrap()];
        hdrs.insert("x-forwarded-for", "9.9.9.9".parse().unwrap());
        hdrs.append("x-forwarded-for", "198.51.100.42".parse().unwrap());
        assert_eq!(client_ip(peer, &hdrs, &trusted), "198.51.100.42");

        // IPv4-mapped IPv6 peer (dual-stack listener) canonicalizes properly
        let mapped_peer = SocketAddr::new(IpAddr::V6("::ffff:203.0.113.9".parse().unwrap()), 44321);
        assert_eq!(client_ip(mapped_peer, &hdrs, &trusted), "198.51.100.42");

        // Malformed rightmost hop aborts XFF walk and MUST NOT fall back to spoofed X-Real-IP
        let mut bad_hdrs = HeaderMap::new();
        bad_hdrs.insert("x-forwarded-for", "1.2.3.4, unknown".parse().unwrap());
        bad_hdrs.insert("x-real-ip", "8.8.8.8".parse().unwrap());
        assert_eq!(client_ip(peer, &bad_hdrs, &trusted), "203.0.113.9");

        // Non-UTF-8 XFF fails closed to peer_ip even if X-Real-IP is valid
        let mut non_utf8 = HeaderMap::new();
        non_utf8.insert(
            "x-forwarded-for",
            axum::http::HeaderValue::from_bytes(&[0xFF, 0xFE]).unwrap(),
        );
        non_utf8.insert("x-real-ip", "8.8.8.8".parse().unwrap());
        assert_eq!(client_ip(peer, &non_utf8, &trusted), "203.0.113.9");

        // X-Real-IP containing a trusted proxy IP is ignored
        let mut xri_trusted = HeaderMap::new();
        xri_trusted.insert("x-real-ip", "203.0.113.5".parse().unwrap());
        assert_eq!(client_ip(peer, &xri_trusted, &trusted), "203.0.113.9");

        // IPv4-mapped IPv6 CIDR matches IPv4 peer
        let mapped_cidr: Vec<IpNet> = vec!["::ffff:203.0.113.0/120".parse().unwrap()];
        let mut xri_ok = HeaderMap::new();
        xri_ok.insert("x-real-ip", "198.51.100.7".parse().unwrap());
        assert_eq!(client_ip(peer, &xri_ok, &mapped_cidr), "198.51.100.7");

        // IPv6 addresses normalize to /64 for rate-limiter keys
        assert_eq!(
            rate_limit_ip_key("2001:db8:abcd:1234::beef"),
            "2001:db8:abcd:1234::/64"
        );
        assert_eq!(
            rate_limit_ip_key("2001:db8:abcd:1234:ffff:ffff:ffff:ffff"),
            "2001:db8:abcd:1234::/64"
        );
        assert_eq!(rate_limit_ip_key("198.51.100.42"), "198.51.100.42");
    }

    #[test]
    fn rate_limiter_enforces_and_evicts() {
        let rl = RateLimiter::new(Duration::from_millis(50), 2);
        assert!(rl.allow("k1").is_ok());
        assert!(rl.allow("k1").is_ok());
        assert!(rl.allow("k1").is_err());
        std::thread::sleep(Duration::from_millis(60));
        assert!(rl.allow("k1").is_ok());
    }

    #[test]
    fn scan_token_binds_source_and_nonce_and_blocks_replay() {
        let key = b"0123456789abcdef0123456789abcdef";
        let uid = "a".repeat(64);
        let tok = compute_scan_token(
            key,
            &uid,
            40.4168,
            -3.7038,
            1_700_000_000,
            ScanSource::Dealer,
            "n1",
        );
        assert!(verify_scan_token(
            key,
            &tok,
            &uid,
            40.4168,
            -3.7038,
            1_700_000_000,
            ScanSource::Dealer,
            "n1"
        ));
        // Changing source invalidates token!
        assert!(!verify_scan_token(
            key,
            &tok,
            &uid,
            40.4168,
            -3.7038,
            1_700_000_000,
            ScanSource::Public,
            "n1"
        ));

        let rc = ReplayCache::new(Duration::from_secs(660));
        assert!(rc.check_and_insert(&tok));
        assert!(!rc.check_and_insert(&tok));
        // Uppercase hex variant MUST NOT bypass replay cache!
        assert!(!rc.check_and_insert(&tok.to_ascii_uppercase()));
    }
}
