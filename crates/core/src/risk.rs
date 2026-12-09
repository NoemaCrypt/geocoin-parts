//! WGS84 geodesic distance (Vincenty inverse with sphere fallback) and
//! secondary risk engine for GeoCoin Parts.

use std::collections::{HashSet, VecDeque};

use serde::{Deserialize, Deserializer, Serialize};
use thiserror::Error;

use crate::dto::{DealerZone, ScanRecord, ScanSource};

/// Impossible-travel threshold in km/h (commercial jet + margin).
pub const MAX_CIVIL_SPEED_KMH: f64 = 900.0;
/// Yellow banner threshold for unique ~1 km scan cells within 24 hours.
pub const YELLOW_SCANS_24H: usize = 10;
/// Red banner threshold for unique ~1 km scan cells within 24 hours.
pub const RED_SCANS_24H: usize = 45;
/// Maximum allowed forward clock skew for the 24h rolling window (seconds).
pub const MAX_FUTURE_SKEW_SECS: i64 = 300;
/// Maximum allowed geofence radius (half Earth circumference, km).
pub const MAX_RADIUS_KM: f64 = 20_050.0;

#[derive(Debug, Error, PartialEq, Eq)]
pub enum GeoError {
    #[error("latitude must be finite and within [-90, 90]")]
    InvalidLatitude,
    #[error("longitude must be finite and within [-180, 180]")]
    InvalidLongitude,
    #[error("radius_km must be finite and within (0, 20050]")]
    InvalidRadius,
}

/// Validated WGS84 geographic coordinates (guarantees finite values within range).
#[derive(Clone, Copy, Debug, PartialEq, Serialize)]
pub struct Coords {
    pub lat: f64,
    pub lon: f64,
}

impl<'de> Deserialize<'de> for Coords {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        #[derive(Deserialize)]
        struct RawCoords {
            lat: f64,
            lon: f64,
        }
        let raw = RawCoords::deserialize(deserializer)?;
        Self::new(raw.lat, raw.lon).map_err(serde::de::Error::custom)
    }
}

impl Coords {
    pub fn new(lat: f64, lon: f64) -> Result<Self, GeoError> {
        if !lat.is_finite() || !(-90.0..=90.0).contains(&lat) {
            return Err(GeoError::InvalidLatitude);
        }
        if !lon.is_finite() || !(-180.0..=180.0).contains(&lon) {
            return Err(GeoError::InvalidLongitude);
        }
        // Normalize -0.0 to +0.0 for canonical signing/formatting.
        let lat = if lat == 0.0 { 0.0 } else { lat };
        let lon = if lon == 0.0 { 0.0 } else { lon };
        Ok(Self { lat, lon })
    }
}

/// Outcome of [`evaluate`]. Returning `scans_24h` alongside `score` and `flags`
/// guarantees UI counters and risk flags use the exact same deduplication grid.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RiskVerdict {
    pub score: u8,
    pub flags: Vec<String>,
    pub scans_24h: usize,
}

/// Evaluates secondary anomaly signals over scan history for a single unit.
///
/// - Clones and stably sorts records (never mutates caller's slice).
/// - Ignores `ScanSource::Dealer` scans for 24h counter and custody mismatch.
/// - Detects impossible travel including **simultaneous clones (`dt == 0`)**
///   and equal-timestamp clusters (>50 km apart).
/// - Only checks scans with `ts >= custody_since` against `zone` so legitimate
///   pre-transfer scans from an earlier distributor do not trigger false
///   `custody_mismatch` alerts.
#[must_use]
pub fn evaluate(
    records: &[ScanRecord],
    now: i64,
    zone: Option<&DealerZone>,
    custody_since: Option<i64>,
) -> RiskVerdict {
    let mut recs: Vec<&ScanRecord> = records
        .iter()
        .filter(|r| Coords::new(r.lat, r.lon).is_ok())
        .collect();
    recs.sort_by_key(|r| r.ts);

    let day_ago = now.saturating_sub(24 * 3600);
    let max_ts = now.saturating_add(MAX_FUTURE_SKEW_SECS);
    let mut seen_cells: HashSet<(i64, i64)> = HashSet::new();
    for r in &recs {
        if r.ts < day_ago || r.ts > max_ts || r.source == ScanSource::Dealer {
            continue;
        }
        seen_cells.insert(coord_cell(r.lat, r.lon));
    }
    let scans_24h = seen_cells.len();

    let mut score: u16 = 0;
    let mut flags: Vec<String> = Vec::new();

    if scans_24h > RED_SCANS_24H {
        score += 50;
        flags.push("scan_count_red".into());
    } else if scans_24h > YELLOW_SCANS_24H {
        score += 20;
        flags.push("scan_count_yellow".into());
    }

    // Geo-velocity: check ALL scans (including dealer scans, matching Go parity) for impossible
    // travel, including simultaneous dt == 0 clusters. Deduplicate each timestamp cluster into
    // bounded extreme representatives so evaluation stays near-O(N) even under burst attacks.
    let mut clusters: Vec<(i64, Vec<(f64, f64)>)> = Vec::new();
    let mut i = 0;
    while i < recs.len() {
        let ts = recs[i].ts;
        let mut j = i + 1;
        while j < recs.len() && recs[j].ts == ts {
            j += 1;
        }
        let mut seen_cells: HashSet<(i64, i64)> = HashSet::new();
        let mut unique_pts: Vec<(f64, f64)> = Vec::new();
        for r in &recs[i..j] {
            if seen_cells.insert(coord_cell(r.lat, r.lon)) {
                unique_pts.push((r.lat, r.lon));
            }
        }
        clusters.push((ts, unique_pts));
        i = j;
    }

    // Representative extreme points of a cluster (anchor, min/max lat, relative min/max lon
    // across ±180°, 4 diagonal extremes, farthest from anchor, and farthest from that point).
    // Strictly O(N) while catching diagonal and antimeridian simultaneous clones.
    let cluster_extremes = |pts: &[(f64, f64)]| -> Vec<(f64, f64)> {
        if pts.len() <= 11 {
            return pts.to_vec();
        }
        let anchor = pts[0];
        let cos_lat = anchor.0.to_radians().cos().abs().max(0.05);
        let mut min_lat = anchor;
        let mut max_lat = anchor;
        let mut min_dlon_pt = anchor;
        let mut max_dlon_pt = anchor;
        let mut min_dlon = 0.0_f64;
        let mut max_dlon = 0.0_f64;
        let mut min_diag_a_pt = anchor;
        let mut max_diag_a_pt = anchor;
        let mut min_diag_a = 0.0_f64;
        let mut max_diag_a = 0.0_f64;
        let mut min_diag_b_pt = anchor;
        let mut max_diag_b_pt = anchor;
        let mut min_diag_b = 0.0_f64;
        let mut max_diag_b = 0.0_f64;
        let mut farthest = anchor;
        let mut max_d = 0.0_f64;

        for &p in &pts[1..] {
            if p.0 < min_lat.0 {
                min_lat = p;
            }
            if p.0 > max_lat.0 {
                max_lat = p;
            }
            let dlat = p.0 - anchor.0;
            let dlon = norm_lon(p.1 - anchor.1);
            if dlon < min_dlon {
                min_dlon = dlon;
                min_dlon_pt = p;
            }
            if dlon > max_dlon {
                max_dlon = dlon;
                max_dlon_pt = p;
            }
            let dlon_scaled = dlon * cos_lat;
            let diag_a = dlat + dlon_scaled;
            if diag_a < min_diag_a {
                min_diag_a = diag_a;
                min_diag_a_pt = p;
            }
            if diag_a > max_diag_a {
                max_diag_a = diag_a;
                max_diag_a_pt = p;
            }
            let diag_b = dlat - dlon_scaled;
            if diag_b < min_diag_b {
                min_diag_b = diag_b;
                min_diag_b_pt = p;
            }
            if diag_b > max_diag_b {
                max_diag_b = diag_b;
                max_diag_b_pt = p;
            }
            let d = distance_km(anchor.0, anchor.1, p.0, p.1);
            if d > max_d {
                max_d = d;
                farthest = p;
            }
        }
        // Second O(N) pass: find the point farthest from `farthest` to approximate cluster diameter.
        let mut farthest2 = anchor;
        let mut max_d2 = 0.0_f64;
        for &p in pts {
            let d = distance_km(farthest.0, farthest.1, p.0, p.1);
            if d > max_d2 {
                max_d2 = d;
                farthest2 = p;
            }
        }
        let mut reps = Vec::with_capacity(11);
        for p in [
            anchor,
            min_lat,
            max_lat,
            min_dlon_pt,
            max_dlon_pt,
            min_diag_a_pt,
            max_diag_a_pt,
            min_diag_b_pt,
            max_diag_b_pt,
            farthest,
            farthest2,
        ] {
            if !reps.contains(&p) {
                reps.push(p);
            }
        }
        reps
    };

    let check_pair_velocity =
        |prev_ts: i64, prev_reps: &[(f64, f64)], ts: i64, reps: &[(f64, f64)]| -> bool {
            let dt = ts.saturating_sub(prev_ts);
            if dt <= 0 {
                return false;
            }
            let hours = dt as f64 / 3600.0;
            for &(lat1, lon1) in prev_reps {
                for &(lat2, lon2) in reps {
                    let d = distance_km(lat1, lon1, lat2, lon2);
                    if d > 50.0 && (d / hours) > MAX_CIVIL_SPEED_KMH {
                        return true;
                    }
                }
            }
            false
        };

    // Timed cluster extremes helper for the 200-second sliding burst window:
    // preserves each representative point's exact timestamp while staying O(N).
    let bucket_extremes = |pts: &[(i64, f64, f64)]| -> Vec<(i64, f64, f64)> {
        if pts.len() <= 11 {
            return pts.to_vec();
        }
        let anchor = pts[0];
        let cos_lat = anchor.1.to_radians().cos().abs().max(0.05);
        let mut min_lat = anchor;
        let mut max_lat = anchor;
        let mut min_dlon_pt = anchor;
        let mut max_dlon_pt = anchor;
        let mut min_dlon = 0.0_f64;
        let mut max_dlon = 0.0_f64;
        let mut min_diag_a_pt = anchor;
        let mut max_diag_a_pt = anchor;
        let mut min_diag_a = 0.0_f64;
        let mut max_diag_a = 0.0_f64;
        let mut min_diag_b_pt = anchor;
        let mut max_diag_b_pt = anchor;
        let mut min_diag_b = 0.0_f64;
        let mut max_diag_b = 0.0_f64;
        let mut farthest = anchor;
        let mut max_d = 0.0_f64;

        for &p in &pts[1..] {
            if p.1 < min_lat.1 {
                min_lat = p;
            }
            if p.1 > max_lat.1 {
                max_lat = p;
            }
            let dlat = p.1 - anchor.1;
            let dlon = norm_lon(p.2 - anchor.2);
            if dlon < min_dlon {
                min_dlon = dlon;
                min_dlon_pt = p;
            }
            if dlon > max_dlon {
                max_dlon = dlon;
                max_dlon_pt = p;
            }
            let dlon_scaled = dlon * cos_lat;
            let diag_a = dlat + dlon_scaled;
            if diag_a < min_diag_a {
                min_diag_a = diag_a;
                min_diag_a_pt = p;
            }
            if diag_a > max_diag_a {
                max_diag_a = diag_a;
                max_diag_a_pt = p;
            }
            let diag_b = dlat - dlon_scaled;
            if diag_b < min_diag_b {
                min_diag_b = diag_b;
                min_diag_b_pt = p;
            }
            if diag_b > max_diag_b {
                max_diag_b = diag_b;
                max_diag_b_pt = p;
            }
            let d = distance_km(anchor.1, anchor.2, p.1, p.2);
            if d > max_d {
                max_d = d;
                farthest = p;
            }
        }
        let mut farthest2 = anchor;
        let mut max_d2 = 0.0_f64;
        for &p in pts {
            let d = distance_km(farthest.1, farthest.2, p.1, p.2);
            if d > max_d2 {
                max_d2 = d;
                farthest2 = p;
            }
        }
        let mut reps = Vec::with_capacity(11);
        for p in [
            anchor,
            min_lat,
            max_lat,
            min_dlon_pt,
            max_dlon_pt,
            min_diag_a_pt,
            max_diag_a_pt,
            min_diag_b_pt,
            max_diag_b_pt,
            farthest,
            farthest2,
        ] {
            if !reps.contains(&p) {
                reps.push(p);
            }
        }
        reps
    };

    // Bounded 200s sliding window (50 km / 900 km/h = 200s) grouped into 20-second buckets
    // (at most 11 buckets x 11 extreme points) so ping-pong / baseline-reset bursts like
    // `t=0 A -> t=1 B(+33km) -> t=2 A -> t=3 D(-33km)` cannot evade velocity detection.
    const BURST_WINDOW_SECS: i64 = 200;
    const BURST_BUCKET_SECS: i64 = 20;
    type BurstBucket = (i64, Vec<(i64, f64, f64)>);
    let mut recent_buckets: VecDeque<BurstBucket> = VecDeque::new();

    let mut geo_velocity = false;
    let mut prev_ts_reps: Option<(i64, Vec<(f64, f64)>)> = None;
    // Velocity baseline anchor also catches multi-hop bursts stretching beyond 200s.
    let mut anchor_ts_reps: Option<(i64, Vec<(f64, f64)>)> = None;
    for (ts, pts) in &clusters {
        let reps = cluster_extremes(pts);
        // Simultaneous scans (dt == 0): >50 km implies infinite velocity.
        'intra: for a_idx in 0..reps.len() {
            for b_idx in (a_idx + 1)..reps.len() {
                if distance_km(reps[a_idx].0, reps[a_idx].1, reps[b_idx].0, reps[b_idx].1) > 50.0 {
                    geo_velocity = true;
                    break 'intra;
                }
            }
        }
        if geo_velocity {
            break;
        }
        if let Some((prev_ts, ref prev_reps)) = prev_ts_reps {
            if check_pair_velocity(prev_ts, prev_reps, *ts, &reps) {
                geo_velocity = true;
                break;
            }
        }
        // Check against all recent extremes in the 200s sliding burst window.
        while let Some((b_id, _)) = recent_buckets.front() {
            let bucket_max_ts = b_id
                .saturating_mul(BURST_BUCKET_SECS)
                .saturating_add(BURST_BUCKET_SECS - 1);
            if ts.saturating_sub(bucket_max_ts) > BURST_WINDOW_SECS {
                recent_buckets.pop_front();
            } else {
                break;
            }
        }
        'window: for (_, b_pts) in &recent_buckets {
            for &(prev_ts, lat1, lon1) in b_pts {
                let dt = ts.saturating_sub(prev_ts);
                if dt < 0 {
                    continue;
                }
                for &(lat2, lon2) in &reps {
                    let d = distance_km(lat1, lon1, lat2, lon2);
                    if d > 50.0 && (dt == 0 || (d / (dt as f64 / 3600.0)) > MAX_CIVIL_SPEED_KMH) {
                        geo_velocity = true;
                        break 'window;
                    }
                }
            }
        }
        if geo_velocity {
            break;
        }
        let b_id = ts.div_euclid(BURST_BUCKET_SECS);
        if let Some((last_id, last_pts)) = recent_buckets.back_mut()
            && *last_id == b_id
        {
            for &(lat, lon) in &reps {
                last_pts.push((*ts, lat, lon));
            }
            if last_pts.len() > 11 {
                *last_pts = bucket_extremes(last_pts);
            }
        } else {
            let timed: Vec<(i64, f64, f64)> =
                reps.iter().map(|&(lat, lon)| (*ts, lat, lon)).collect();
            recent_buckets.push_back((b_id, timed));
        }

        if let Some((anc_ts, ref anc_reps)) = anchor_ts_reps {
            if check_pair_velocity(anc_ts, anc_reps, *ts, &reps) {
                geo_velocity = true;
                break;
            }
            // Advance baseline anchor ONLY when every transition from anchor to current cluster
            // is within legal travel speed (or exact same point), so sub-50 km impossible-travel
            // hops keep accumulating displacement against the burst origin.
            let dt = ts.saturating_sub(anc_ts);
            let hours = dt as f64 / 3600.0;
            let all_legal = anc_reps.iter().all(|&(lat1, lon1)| {
                reps.iter().all(|&(lat2, lon2)| {
                    let d = distance_km(lat1, lon1, lat2, lon2);
                    d == 0.0 || (dt > 0 && (d / hours) <= MAX_CIVIL_SPEED_KMH)
                })
            });
            if all_legal {
                anchor_ts_reps = Some((*ts, reps.clone()));
            }
        } else {
            anchor_ts_reps = Some((*ts, reps.clone()));
        }
        prev_ts_reps = Some((*ts, reps));
    }

    if geo_velocity {
        score += 50;
        flags.push("geo_velocity".into());
    }

    // Custody geofence mismatch: evaluate ONLY non-dealer scans occurring on/after custody_since.
    let public_recs: Vec<&ScanRecord> = recs
        .iter()
        .copied()
        .filter(|r| r.source != ScanSource::Dealer)
        .collect();
    let mut custody_mismatch = false;
    if let Some(z) = zone {
        if z.radius_km.is_finite()
            && z.radius_km > 0.0
            && z.radius_km <= MAX_RADIUS_KM
            && Coords::new(z.lat, z.lon).is_ok()
        {
            let min_ts = custody_since.unwrap_or(i64::MIN);
            for r in &public_recs {
                if r.ts < min_ts || r.ts > max_ts {
                    continue;
                }
                if distance_km(r.lat, r.lon, z.lat, z.lon) > z.radius_km {
                    custody_mismatch = true;
                    break;
                }
            }
        }
    }

    if custody_mismatch && (geo_velocity || scans_24h > RED_SCANS_24H) {
        score += 60;
        flags.push("custody_critical".into());
    } else if custody_mismatch {
        score += 30;
        flags.push("custody_mismatch".into());
    }

    RiskVerdict {
        score: score.min(100) as u8,
        flags,
        scans_24h,
    }
}

/// Normalizes a longitude delta in degrees to `(-180, 180]` in O(1) time.
/// Immune to infinite-loop DoS on large finite or non-finite inputs.
#[must_use]
pub fn norm_lon(d: f64) -> f64 {
    if !d.is_finite() {
        return 0.0;
    }
    let m = (d + 180.0).rem_euclid(360.0);
    if m == 0.0 { 180.0 } else { m - 180.0 }
}

/// Geodesic distance on the WGS84 ellipsoid (Vincenty inverse formula), in km.
/// Falls back cleanly to [`great_circle_km`] for antipodal or non-convergent pairs.
#[must_use]
pub fn distance_km(lat1: f64, lon1: f64, lat2: f64, lon2: f64) -> f64 {
    if !lat1.is_finite() || !lon1.is_finite() || !lat2.is_finite() || !lon2.is_finite() {
        return 0.0;
    }
    if lat1 == lat2 && lon1 == lon2 {
        return 0.0;
    }
    const A: f64 = 6_378_137.0;
    const F: f64 = 1.0 / 298.257_223_563;
    const B: f64 = A * (1.0 - F);

    let l = norm_lon(lon2 - lon1).to_radians();
    let u1 = ((1.0 - F) * lat1.to_radians().tan()).atan();
    let u2 = ((1.0 - F) * lat2.to_radians().tan()).atan();
    let (sin_u1, cos_u1) = u1.sin_cos();
    let (sin_u2, cos_u2) = u2.sin_cos();

    let mut lambda = l;
    let mut sin_sigma = 0.0;
    let mut cos_sigma = 0.0;
    let mut sigma = 0.0;
    let mut cos2_alpha = 0.0;
    let mut cos2_sigma_m = 0.0;

    for iter in 0..200 {
        let (sin_l, cos_l) = lambda.sin_cos();
        sin_sigma = (cos_u2 * sin_l).hypot(cos_u1 * sin_u2 - sin_u1 * cos_u2 * cos_l);
        cos_sigma = sin_u1 * sin_u2 + cos_u1 * cos_u2 * cos_l;
        if sin_sigma == 0.0 {
            return if cos_sigma > 0.0 {
                0.0
            } else {
                great_circle_km(lat1, lon1, lat2, lon2)
            };
        }
        sigma = sin_sigma.atan2(cos_sigma);
        let sin_alpha = cos_u1 * cos_u2 * sin_l / sin_sigma;
        cos2_alpha = 1.0 - sin_alpha * sin_alpha;
        cos2_sigma_m = if cos2_alpha != 0.0 {
            cos_sigma - 2.0 * sin_u1 * sin_u2 / cos2_alpha
        } else {
            0.0
        };
        let c = F / 16.0 * cos2_alpha * (4.0 + F * (4.0 - 3.0 * cos2_alpha));
        let prev = lambda;
        lambda = l
            + (1.0 - c)
                * F
                * sin_alpha
                * (sigma
                    + c * sin_sigma
                        * (cos2_sigma_m
                            + c * cos_sigma * (-1.0 + 2.0 * cos2_sigma_m * cos2_sigma_m)));
        if (lambda - prev).abs() < 1e-12 {
            break;
        }
        if iter == 199 {
            return great_circle_km(lat1, lon1, lat2, lon2);
        }
    }

    let u2_sq = cos2_alpha * (A * A - B * B) / (B * B);
    let big_a =
        1.0 + u2_sq / 16384.0 * (4096.0 + u2_sq * (-768.0 + u2_sq * (320.0 - 175.0 * u2_sq)));
    let big_b = u2_sq / 1024.0 * (256.0 + u2_sq * (-128.0 + u2_sq * (74.0 - 47.0 * u2_sq)));
    let d_sigma = big_b
        * sin_sigma
        * (cos2_sigma_m
            + big_b / 4.0
                * (cos_sigma * (-1.0 + 2.0 * cos2_sigma_m * cos2_sigma_m)
                    - big_b / 6.0
                        * cos2_sigma_m
                        * (-3.0 + 4.0 * sin_sigma * sin_sigma)
                        * (-3.0 + 4.0 * cos2_sigma_m * cos2_sigma_m)));
    B * big_a * (sigma - d_sigma) / 1000.0
}

/// Spherical haversine distance (km) with clamped radicand.
#[must_use]
pub fn great_circle_km(lat1: f64, lon1: f64, lat2: f64, lon2: f64) -> f64 {
    const R: f64 = 6_371.008_8;
    let p1 = lat1.to_radians();
    let p2 = lat2.to_radians();
    let dp = p2 - p1;
    let dl = norm_lon(lon2 - lon1).to_radians();
    let h =
        ((dp / 2.0).sin().powi(2) + p1.cos() * p2.cos() * (dl / 2.0).sin().powi(2)).clamp(0.0, 1.0);
    2.0 * R * h.sqrt().asin()
}

/// Quantizes coordinates into ~1.2 km cells using `floor` and `cos(lat)` longitude
/// scaling with antimeridian wraparound.
fn coord_cell(lat: f64, lon: f64) -> (i64, i64) {
    const CELLS_PER_DEG: f64 = 90.0; // ~1.23 km
    let lat_cell = (lat * CELLS_PER_DEG).floor() as i64;
    let cos_lat = lat.to_radians().cos().abs().max(0.05);
    let lon_cells_total = (360.0 * CELLS_PER_DEG * cos_lat).round().max(1.0) as i64;
    let wrapped_lon = (lon + 180.0).rem_euclid(360.0);
    let lon_cell =
        ((wrapped_lon / 360.0) * lon_cells_total as f64).floor() as i64 % lon_cells_total;
    (lat_cell, lon_cell)
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used)]
mod tests {
    use super::*;
    use crate::crypto::Hash32;

    fn mk_scan(ts: i64, lat: f64, lon: f64, source: ScanSource) -> ScanRecord {
        ScanRecord {
            unit_id: Hash32([1u8; 32]),
            ts,
            lat,
            lon,
            source,
        }
    }

    #[test]
    fn norm_lon_o1_on_huge_and_nan() {
        assert!((norm_lon(1e20)).abs() <= 180.0);
        assert_eq!(norm_lon(f64::NAN), 0.0);
        assert_eq!(norm_lon(f64::INFINITY), 0.0);
        assert!((norm_lon(190.0) - (-170.0)).abs() < 1e-9);
        assert!((norm_lon(-180.0) - 180.0).abs() < 1e-9);
    }

    #[test]
    fn vincenty_reference_distances() {
        // Madrid -> Barcelona (~505 km)
        let d = distance_km(40.4168, -3.7038, 41.3874, 2.1686);
        assert!((500.0..=510.0).contains(&d), "Madrid-BCN={d}");
        // Antipodal points must not return 0
        let anti = distance_km(0.0, 0.0, 0.0, 180.0);
        assert!(anti > 19_900.0 && anti < 20_100.0, "antipodal={anti}");
    }

    #[test]
    fn detects_simultaneous_clones_dt_zero() {
        let now = 1_700_000_000;
        let recs = vec![
            mk_scan(now, 53.9, 27.56, ScanSource::Public),  // Minsk
            mk_scan(now, 43.23, 76.88, ScanSource::Public), // Almaty, same second!
        ];
        let v = evaluate(&recs, now, None, None);
        assert!(v.flags.contains(&"geo_velocity".to_string()));
        assert!(v.score >= 50);
        assert_eq!(v.scans_24h, 2);
    }

    #[test]
    fn ignores_historical_pre_transfer_scans_for_custody_mismatch() {
        let now = 1_700_000_000;
        let zone = DealerZone {
            dealer_id: "dist-madrid".into(),
            country: "ES".into(),
            name: "Madrid".into(),
            names: Default::default(),
            lat: 40.4168,
            lon: -3.7038,
            radius_km: 250.0,
        };
        let recs = vec![
            mk_scan(now - 7200, 53.9, 27.56, ScanSource::Public), // before transfer
            mk_scan(now - 60, 40.42, -3.70, ScanSource::Public),  // after transfer in Madrid
        ];
        let v = evaluate(&recs, now, Some(&zone), Some(now - 3600));
        assert!(!v.flags.contains(&"custody_mismatch".to_string()));
    }

    #[test]
    fn flags_custody_mismatch_and_critical() {
        let now = 1_700_000_000;
        let zone = DealerZone {
            dealer_id: "dist-madrid".into(),
            country: "ES".into(),
            name: "Madrid".into(),
            names: Default::default(),
            lat: 40.4168,
            lon: -3.7038,
            radius_km: 250.0,
        };
        let recs = vec![
            mk_scan(now - 60, 40.42, -3.70, ScanSource::Public),
            mk_scan(now, 33.57, -7.59, ScanSource::Public), // Casablanca, impossible speed + outside ES
        ];
        let v = evaluate(&recs, now, Some(&zone), Some(now - 3600));
        assert!(v.flags.contains(&"geo_velocity".to_string()));
        assert!(v.flags.contains(&"custody_critical".to_string()));
        assert_eq!(v.score, 100);
    }

    #[test]
    fn detects_diagonal_and_antimeridian_simultaneous_clusters_and_multihop_bursts() {
        let now = 1_700_000_000;
        // 1. Diagonal simultaneous cluster (> 11 points to exercise cluster_extremes):
        // (0.198, 0.198) <-> (-0.197, -0.197) is ~61.98 km > 50 km.
        let mut diag = vec![
            mk_scan(now, 0.0, 0.0, ScanSource::Public),
            mk_scan(now, 0.198, 0.198, ScanSource::Public),
            mk_scan(now, -0.197, -0.197, ScanSource::Public),
            mk_scan(now, -0.199, 0.0, ScanSource::Public),
            mk_scan(now, 0.199, 0.0, ScanSource::Public),
            mk_scan(now, 0.0, -0.199, ScanSource::Public),
            mk_scan(now, 0.0, 0.199, ScanSource::Public),
        ];
        for k in 1..=6 {
            diag.push(mk_scan(now, 0.02 * k as f64, 0.0, ScanSource::Public));
        }
        let v_diag = evaluate(&diag, now, None, None);
        assert!(v_diag.flags.contains(&"geo_velocity".to_string()));

        // 2. Antimeridian-straddling simultaneous cluster (> 11 points):
        // (0.0, 179.58) <-> (0.0, -179.58) is ~93.5 km > 50 km.
        let mut anti = vec![
            mk_scan(now, 0.0, 180.0, ScanSource::Public),
            mk_scan(now, 0.0, 179.58, ScanSource::Public),
            mk_scan(now, 0.0, -179.58, ScanSource::Public),
            mk_scan(now, 0.0, -179.98, ScanSource::Public),
            mk_scan(now, 0.0, -179.90, ScanSource::Public),
            mk_scan(now, 0.0, 179.90, ScanSource::Public),
            mk_scan(now, 0.0, 179.95, ScanSource::Public),
        ];
        for k in 1..=6 {
            anti.push(mk_scan(now, 0.02 * k as f64, 179.92, ScanSource::Public));
        }
        let v_anti = evaluate(&anti, now, None, None);
        assert!(v_anti.flags.contains(&"geo_velocity".to_string()));

        // 3. Multi-hop sub-50 km burst: 44.4 km/s over 2s = 88.9 km in 2s!
        let hops = vec![
            mk_scan(now - 2, 40.0, 0.0, ScanSource::Public),
            mk_scan(now - 1, 40.4, 0.0, ScanSource::Public),
            mk_scan(now, 40.8, 0.0, ScanSource::Public),
        ];
        let v_hops = evaluate(&hops, now, None, None);
        assert!(v_hops.flags.contains(&"geo_velocity".to_string()));

        // 4. Multi-hop ping-pong anchor-reset evasion attack:
        // t=0 A -> t=1 B(+33.3km) -> t=2 A(would reset baseline anchor!) -> t=3 D(-33.3km)
        // B <-> D is 66.6 km in 2s (~120,000 km/h) and MUST be flagged.
        let pingpong = vec![
            mk_scan(now - 3, 40.0, 0.0, ScanSource::Public),
            mk_scan(now - 2, 40.3, 0.0, ScanSource::Public),
            mk_scan(now - 1, 40.0, 0.0, ScanSource::Public),
            mk_scan(now, 39.7, 0.0, ScanSource::Public),
        ];
        let v_pp = evaluate(&pingpong, now, None, None);
        assert!(v_pp.flags.contains(&"geo_velocity".to_string()));

        // 5. Future-dated scan beyond MAX_FUTURE_SKEW_SECS does not trigger custody_mismatch.
        let zone = DealerZone {
            dealer_id: "dist-madrid".into(),
            country: "ES".into(),
            name: "Madrid".into(),
            names: Default::default(),
            lat: 40.4168,
            lon: -3.7038,
            radius_km: 250.0,
        };
        let future_scan = vec![mk_scan(
            now + MAX_FUTURE_SKEW_SECS + 100,
            33.57,
            -7.59,
            ScanSource::Public,
        )];
        let v_future = evaluate(&future_scan, now, Some(&zone), Some(now - 3600));
        assert!(!v_future.flags.contains(&"custody_mismatch".to_string()));

        // 6. Coords Deserialize enforces WGS84 bounds.
        assert!(serde_json::from_str::<Coords>(r#"{"lat":999.0,"lon":0.0}"#).is_err());
        assert!(serde_json::from_str::<Coords>(r#"{"lat":40.0,"lon":-200.0}"#).is_err());
        assert!(serde_json::from_str::<Coords>(r#"{"lat":40.0,"lon":-3.7}"#).is_ok());
    }
}
