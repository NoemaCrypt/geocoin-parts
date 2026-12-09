//! Goods-state data sources for the financial contour (live backend REST client
//! and synthetic demo source).

use std::collections::HashMap;
use std::sync::Mutex;
use std::time::Duration;

use anyhow::{Context, Result, bail};
use geocoin_parts_core::{
    CountryCode, FinanceBatchState, FinanceCustody, FinanceRedemption, Hash32,
    validate_batch_id_param, validate_party_name,
};
use url::{Host, Url};
use zeroize::Zeroizing;

const MAX_BACKEND_RESP_BYTES: usize = 16 * 1024 * 1024;

pub enum BatchSource {
    Backend(BackendSource),
    Demo(DemoSource),
}

impl BatchSource {
    pub async fn batch_state(&self, batch_id: &str) -> Result<FinanceBatchState> {
        match self {
            Self::Backend(b) => b.batch_state(batch_id).await,
            Self::Demo(d) => d.batch_state(batch_id),
        }
    }

    #[must_use]
    pub fn as_demo(&self) -> Option<&DemoSource> {
        match self {
            Self::Demo(d) => Some(d),
            Self::Backend(_) => None,
        }
    }
}

/// Hardened HTTP client polling `GET /api/batch/{id}/finance` on the accounting backend.
/// - Validates `batch_id` and builds URL via `url::Url::path_segments_mut` (immune to path traversal/SSRF).
/// - Disables HTTP redirects (`redirect::Policy::none()`).
/// - Caps response body size to 16 MiB and enforces a 5-second timeout.
pub struct BackendSource {
    base: Url,
    client: reqwest::Client,
    bearer_token: Option<Zeroizing<String>>,
}

impl BackendSource {
    pub fn new(
        base_url: &str,
        bearer_token: Option<Zeroizing<String>>,
        allow_insecure_http: bool,
    ) -> Result<Self> {
        let base =
            Url::parse(base_url).with_context(|| format!("invalid backend URL {base_url:?}"))?;
        if !base.username().is_empty() || base.password().is_some() {
            bail!("backend URL must not contain userinfo credentials");
        }
        if base.query().is_some() || base.fragment().is_some() {
            bail!("backend base URL must not contain query or fragment");
        }
        let is_loopback = match base.host() {
            Some(Host::Domain(d)) => d.eq_ignore_ascii_case("localhost"),
            Some(Host::Ipv4(v4)) => v4.is_loopback(),
            Some(Host::Ipv6(v6)) => v6.is_loopback(),
            None => false,
        };
        match base.scheme() {
            "https" => {}
            "http" if is_loopback || allow_insecure_http => {}
            "http" => bail!(
                "refusing plaintext HTTP to non-loopback backend {base_url:?} (use https:// or pass --allow-insecure-backend-http)"
            ),
            _ => bail!("backend URL must be http:// or https://"),
        }
        let client = reqwest::Client::builder()
            .connect_timeout(Duration::from_secs(3))
            .timeout(Duration::from_secs(5))
            .redirect(reqwest::redirect::Policy::none())
            .build()
            .context("build backend HTTP client")?;
        Ok(Self {
            base,
            client,
            bearer_token,
        })
    }

    pub async fn batch_state(&self, batch_id: &str) -> Result<FinanceBatchState> {
        let safe_id = validate_batch_id_param(batch_id)?;
        let mut target = self.base.clone();
        {
            let mut segs = target
                .path_segments_mut()
                .map_err(|()| anyhow::anyhow!("backend base URL cannot be a base"))?;
            segs.pop_if_empty();
            segs.push("api");
            segs.push("batch");
            segs.push(&safe_id);
            segs.push("finance");
        }

        let mut req = self.client.get(target.clone());
        if let Some(ref tok) = self.bearer_token {
            req = req.bearer_auth(tok.as_str());
        }
        let mut resp = req.send().await.with_context(|| format!("GET {target}"))?;
        if !resp.status().is_success() {
            let status = resp.status();
            if status == reqwest::StatusCode::UNAUTHORIZED
                || status == reqwest::StatusCode::FORBIDDEN
            {
                tracing::error!(
                    "backend {target} rejected finance poll with HTTP {status} (check --backend-token-file / GEOCOIN_ADMIN_TOKEN)"
                );
            }
            bail!("backend {target} returned HTTP {status}");
        }
        if let Some(len) = resp.content_length() {
            if len > MAX_BACKEND_RESP_BYTES as u64 {
                bail!("backend response too large ({len} bytes)");
            }
        }
        // Stream chunk-by-chunk so chunked responses cannot cause unbounded RAM allocation.
        let mut bytes = Vec::new();
        while let Some(chunk) = resp.chunk().await? {
            if bytes.len().saturating_add(chunk.len()) > MAX_BACKEND_RESP_BYTES {
                bail!("backend response exceeded {MAX_BACKEND_RESP_BYTES} bytes");
            }
            bytes.extend_from_slice(&chunk);
        }
        let st: FinanceBatchState = serde_json::from_slice(&bytes)
            .with_context(|| format!("decode BatchState from {target}"))?;
        if !st.ok {
            bail!("backend {target} returned ok=false for batch {safe_id}");
        }
        if st.batch_id.trim().is_empty() {
            bail!("backend {target} returned empty batch_id for {safe_id}");
        }
        let id_matches = if Hash32::from_hex(&safe_id).is_ok() {
            st.batch_id.trim().eq_ignore_ascii_case(&safe_id)
        } else {
            st.batch_id.trim() == safe_id
        };
        if !id_matches {
            bail!(
                "backend {target} returned mismatched batch_id {:?} for {safe_id}",
                st.batch_id
            );
        }
        Ok(st)
    }
}

/// Synthetic in-memory demo source for standalone financial showcases.
pub struct DemoSource {
    batches: Mutex<HashMap<String, FinanceBatchState>>,
}

impl Default for DemoSource {
    fn default() -> Self {
        Self::new()
    }
}

impl DemoSource {
    #[must_use]
    pub fn new() -> Self {
        let mut map = HashMap::new();
        map.insert(
            "DEMO-LOT-0001".to_string(),
            FinanceBatchState {
                ok: true,
                batch_id: "DEMO-LOT-0001".into(),
                label: "PHARMA-INSULIN-LOT-0001".into(),
                item: "Demo Pharma Lot".into(),
                units_total: 240,
                units_redeemed: 0,
                custody: Some(FinanceCustody {
                    holder: "factory".into(),
                    zone: String::new(),
                    zone_name: "Factory".into(),
                    country: String::new(),
                    since_ts: 0,
                }),
                redemptions: Vec::new(),
            },
        );
        Self {
            batches: Mutex::new(map),
        }
    }

    pub fn batch_state(&self, batch_id: &str) -> Result<FinanceBatchState> {
        let map = self
            .batches
            .lock()
            .map_err(|_| anyhow::anyhow!("demo source lock poisoned"))?;
        map.get(batch_id)
            .cloned()
            .ok_or_else(|| anyhow::anyhow!("demo batch {batch_id:?} not found"))
    }

    pub fn demo_transfer(
        &self,
        batch_id: &str,
        holder: &str,
        zone: &str,
        country: &str,
    ) -> Result<()> {
        let clean_holder = validate_party_name(holder, 128)?;
        let cc = CountryCode::parse(country)?;
        let clean_zone: String = zone
            .trim()
            .chars()
            .filter(|c| !c.is_control())
            .take(128)
            .collect();
        let mut map = self
            .batches
            .lock()
            .map_err(|_| anyhow::anyhow!("demo source lock poisoned"))?;
        let st = map
            .get_mut(batch_id)
            .ok_or_else(|| anyhow::anyhow!("demo batch {batch_id:?} not found"))?;
        st.custody = Some(FinanceCustody {
            holder: clean_holder,
            zone: clean_zone.clone(),
            zone_name: clean_zone,
            country: cc.to_string(),
            since_ts: chrono::Utc::now().timestamp(),
        });
        Ok(())
    }

    /// Simulates `count` redemptions in `country` WITHOUT mutating the batch's custody country.
    pub fn demo_redeem(&self, batch_id: &str, count: usize, country: &str) -> Result<usize> {
        if count == 0 || count > 500 {
            bail!("demo redeem count must be in 1..=500");
        }
        let mut map = self
            .batches
            .lock()
            .map_err(|_| anyhow::anyhow!("demo source lock poisoned"))?;
        let st = map
            .get_mut(batch_id)
            .ok_or_else(|| anyhow::anyhow!("demo batch {batch_id:?} not found"))?;
        if st.units_redeemed.saturating_add(count) > st.units_total {
            bail!(
                "demo redeem exceeds batch size ({} + {} > {})",
                st.units_redeemed,
                count,
                st.units_total
            );
        }
        let holder = st.holder().to_string();
        let redemption_country = if country.trim().is_empty() {
            st.country().to_string()
        } else {
            CountryCode::parse(country)?.to_string()
        };
        let ts = chrono::Utc::now().timestamp();
        for _ in 0..count {
            st.units_redeemed += 1;
            st.redemptions.push(FinanceRedemption {
                unit_id: format!("{batch_id}-{:04}", st.units_redeemed),
                ts,
                holder: holder.clone(),
                country: redemption_country.clone(),
                risk_flags: Vec::new(),
            });
        }
        Ok(count)
    }
}
