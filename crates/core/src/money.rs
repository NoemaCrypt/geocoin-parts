//! Exact integer minor-unit money, strict ISO-4217 currency, and ISO-3166 country codes.
//! Floating-point arithmetic is never used for monetary values.

use std::fmt;
use std::str::FromStr;

use serde::{Deserialize, Deserializer, Serialize, Serializer};
use thiserror::Error;

pub const DEFAULT_CURRENCY: &str = "EUR";

/// Upper bound for a single contract/entry amount: 10^13 major units (10^15 minor units).
/// Leaves wide headroom against `i64::MAX` (~9.22e18) across cumulative balances.
pub const MAX_MONEY_MINOR: i64 = 1_000_000_000_000_000;

#[derive(Debug, Error, PartialEq, Eq)]
pub enum MoneyError {
    #[error("invalid monetary amount: {0}")]
    InvalidAmount(String),
    #[error("monetary amount must be positive")]
    NonPositive,
    #[error("monetary amount exceeds maximum allowed bound")]
    ExceedsBound,
    #[error("monetary arithmetic overflow")]
    Overflow,
    #[error("invalid tranche percentages: {0}")]
    InvalidPercents(String),
    #[error("invalid ISO-4217 currency code (expected 3 uppercase ASCII letters)")]
    InvalidCurrency,
    #[error("invalid ISO-3166 alpha-2 country code (expected 2 uppercase ASCII letters)")]
    InvalidCountry,
}

/// Monetary amount in integer minor units (1 EUR = 100 cents).
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Default, Debug, Serialize)]
#[serde(transparent)]
pub struct Money(pub i64);

impl<'de> Deserialize<'de> for Money {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let minor = i64::deserialize(deserializer)?;
        Self::new_cumulative(minor)
            .map_err(|_| serde::de::Error::custom("monetary amount exceeds cumulative bound"))
    }
}

impl Money {
    pub const ZERO: Self = Self(0);

    /// Upper bound for cumulative ledger balances (`100 * MAX_MONEY_MINOR`).
    pub const MAX_CUMULATIVE_MINOR: u64 = (MAX_MONEY_MINOR as u64) * 100;

    pub fn new(minor: i64) -> Result<Self, MoneyError> {
        if minor.unsigned_abs() > MAX_MONEY_MINOR as u64 {
            return Err(MoneyError::ExceedsBound);
        }
        Ok(Self(minor))
    }

    pub fn new_cumulative(minor: i64) -> Result<Self, MoneyError> {
        if minor.unsigned_abs() > Self::MAX_CUMULATIVE_MINOR {
            return Err(MoneyError::ExceedsBound);
        }
        Ok(Self(minor))
    }

    pub fn new_positive(minor: i64) -> Result<Self, MoneyError> {
        if minor <= 0 {
            return Err(MoneyError::NonPositive);
        }
        if minor > MAX_MONEY_MINOR {
            return Err(MoneyError::ExceedsBound);
        }
        Ok(Self(minor))
    }

    #[must_use]
    pub const fn minor(self) -> i64 {
        self.0
    }

    pub fn checked_add(self, rhs: Self) -> Result<Self, MoneyError> {
        let v = self.0.checked_add(rhs.0).ok_or(MoneyError::Overflow)?;
        if v.unsigned_abs() > Self::MAX_CUMULATIVE_MINOR {
            return Err(MoneyError::Overflow);
        }
        Ok(Self(v))
    }

    pub fn checked_sub(self, rhs: Self) -> Result<Self, MoneyError> {
        let v = self.0.checked_sub(rhs.0).ok_or(MoneyError::Overflow)?;
        if v.unsigned_abs() > Self::MAX_CUMULATIVE_MINOR {
            return Err(MoneyError::Overflow);
        }
        Ok(Self(v))
    }
}

impl fmt::Display for Money {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&format_money(*self))
    }
}

/// Parses a human-entered decimal string (e.g. `"48000"`, `"48000.50"`, `"48 000,50"`)
/// into exact integer minor units without any floating-point conversion.
pub fn parse_major_decimal(input: &str) -> Result<Money, MoneyError> {
    let trimmed = input.trim();
    if trimmed.is_empty() {
        return Err(MoneyError::InvalidAmount("empty string".into()));
    }
    if trimmed.chars().any(char::is_control) {
        return Err(MoneyError::InvalidAmount(
            "control characters not allowed".into(),
        ));
    }
    if trimmed.starts_with('-') || trimmed.starts_with('+') {
        return Err(MoneyError::InvalidAmount(
            "sign prefix not allowed for positive amounts".into(),
        ));
    }

    // Normalize decimal separator: allow at most one '.' or ','
    let sep_count = trimmed.chars().filter(|&c| c == '.' || c == ',').count();
    if sep_count > 1 {
        return Err(MoneyError::InvalidAmount(
            "multiple decimal separators".into(),
        ));
    }
    let (raw_whole, frac_str) = match trimmed.find(['.', ',']) {
        Some(idx) => {
            let (w, rest) = trimmed.split_at(idx);
            let f = &rest[1..];
            if f.is_empty() {
                return Err(MoneyError::InvalidAmount(
                    "trailing decimal separator without digits".into(),
                ));
            }
            (w, f)
        }
        None => (trimmed, ""),
    };

    // Strip thousands separators ONLY from the integer part; never allow spaces/underscores
    // inside the fractional digits (e.g. `"1. 5"` must be rejected).
    let whole_str: String = raw_whole
        .chars()
        .filter(|&c| c != ' ' && c != '\u{00A0}' && c != '_')
        .collect();

    if whole_str.is_empty() || !whole_str.bytes().all(|b| b.is_ascii_digit()) {
        return Err(MoneyError::InvalidAmount(
            "whole part must contain digits".into(),
        ));
    }
    if frac_str.len() > 2 || !frac_str.bytes().all(|b| b.is_ascii_digit()) {
        return Err(MoneyError::InvalidAmount(
            "fractional part must be 0..2 ASCII digits".into(),
        ));
    }

    let whole: i64 = whole_str.parse().map_err(|_| MoneyError::ExceedsBound)?;
    let frac: i64 = match frac_str.len() {
        0 => 0,
        1 => {
            frac_str
                .parse::<i64>()
                .map_err(|_| MoneyError::InvalidAmount("bad fraction".into()))?
                * 10
        }
        2 => frac_str
            .parse::<i64>()
            .map_err(|_| MoneyError::InvalidAmount("bad fraction".into()))?,
        _ => unreachable!(),
    };

    let minor = whole
        .checked_mul(100)
        .and_then(|v| v.checked_add(frac))
        .ok_or(MoneyError::ExceedsBound)?;
    Money::new_positive(minor)
}

/// Formats minor units as space-grouped major with decimal comma (safe even for `i64::MIN`).
#[must_use]
pub fn format_money(m: Money) -> String {
    let neg = m.0 < 0;
    let abs = m.0.unsigned_abs();
    let major = abs / 100;
    let minor = abs % 100;
    let digits = major.to_string();
    let mut grouped = String::with_capacity(digits.len() + digits.len() / 3 + 4);
    if neg {
        grouped.push('-');
    }
    let len = digits.len();
    for (i, ch) in digits.chars().enumerate() {
        if i > 0 && (len - i) % 3 == 0 {
            grouped.push(' ');
        }
        grouped.push(ch);
    }
    grouped.push(',');
    grouped.push((b'0' + (minor / 10) as u8) as char);
    grouped.push((b'0' + (minor % 10) as u8) as char);
    grouped
}

/// Formats minor units as ungrouped major with decimal comma (`"48000,00"`) for CSV export.
#[must_use]
pub fn format_major_comma(m: Money) -> String {
    let neg = m.0 < 0;
    let abs = m.0.unsigned_abs();
    let major = abs / 100;
    let minor = abs % 100;
    if neg {
        format!("-{major},{minor:02}")
    } else {
        format!("{major},{minor:02}")
    }
}

/// Splits `total` across tranche percentages `pcts`, strictly requiring every `p in 1..=100`
/// and `sum(pcts) == 100`. Uses `i128` intermediate math (zero overflow risk) and assigns any
/// integer-division rounding remainder to the final tranche so the sum equals `total` exactly.
pub fn split_by_percents(total: Money, pcts: &[u8]) -> Result<Vec<Money>, MoneyError> {
    if total.0 <= 0 {
        return Err(MoneyError::NonPositive);
    }
    if total.0 > MAX_MONEY_MINOR {
        return Err(MoneyError::ExceedsBound);
    }
    if pcts.is_empty() {
        return Err(MoneyError::InvalidPercents("tranche list is empty".into()));
    }
    let mut pct_sum: u32 = 0;
    for &p in pcts {
        if p == 0 || p > 100 {
            return Err(MoneyError::InvalidPercents(format!(
                "each pay_pct must be in 1..=100, got {p}"
            )));
        }
        pct_sum += u32::from(p);
        if pct_sum > 100 {
            return Err(MoneyError::InvalidPercents(format!(
                "sum of pay_pct exceeds 100 (at {pct_sum})"
            )));
        }
    }
    if pct_sum != 100 {
        return Err(MoneyError::InvalidPercents(format!(
            "sum of pay_pct must be 100, got {pct_sum}"
        )));
    }

    let total128 = i128::from(total.0);
    let mut out = Vec::with_capacity(pcts.len());
    let mut acc: i128 = 0;
    for &p in pcts {
        let part = (total128 * i128::from(p)) / 100;
        acc += part;
        let minor = i64::try_from(part).map_err(|_| MoneyError::Overflow)?;
        out.push(Money(minor));
    }
    let rem = total128 - acc;
    if rem != 0 {
        let last = out
            .last_mut()
            .ok_or_else(|| MoneyError::InvalidPercents("empty".into()))?;
        let adjusted = i128::from(last.0) + rem;
        last.0 = i64::try_from(adjusted).map_err(|_| MoneyError::Overflow)?;
    }
    if out.iter().any(|m| m.0 <= 0) {
        return Err(MoneyError::InvalidPercents(
            "contract sum too small to produce positive amounts for every tranche".into(),
        ));
    }
    Ok(out)
}

/// Integer floor percentage `(redeemed * 100) / total`, clamped to `0..=100`.
#[must_use]
pub fn share_pct(redeemed: usize, total: usize) -> u8 {
    if total == 0 || redeemed == 0 {
        return 0;
    }
    let pct = (redeemed as u128).saturating_mul(100) / (total as u128);
    pct.min(100) as u8
}

/// Validated ISO-4217 3-letter uppercase ASCII currency code (e.g. `"EUR"`, `"USD"`).
#[derive(Clone, PartialEq, Eq, PartialOrd, Ord, Hash, Debug)]
pub struct Currency(String);

impl Currency {
    pub fn parse(raw: &str) -> Result<Self, MoneyError> {
        let trimmed = raw.trim();
        let s = if trimmed.is_empty() {
            DEFAULT_CURRENCY.to_string()
        } else {
            trimmed.to_ascii_uppercase()
        };
        if s.len() != 3 || !s.bytes().all(|b| b.is_ascii_uppercase()) {
            return Err(MoneyError::InvalidCurrency);
        }
        Ok(Self(s))
    }

    #[must_use]
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl Default for Currency {
    fn default() -> Self {
        Self(DEFAULT_CURRENCY.to_string())
    }
}

impl fmt::Display for Currency {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

impl FromStr for Currency {
    type Err = MoneyError;
    fn from_str(s: &str) -> Result<Self, Self::Err> {
        Self::parse(s)
    }
}

impl Serialize for Currency {
    fn serialize<S: Serializer>(&self, s: S) -> Result<S::Ok, S::Error> {
        s.serialize_str(&self.0)
    }
}

impl<'de> Deserialize<'de> for Currency {
    fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        let raw = String::deserialize(d)?;
        Self::parse(&raw).map_err(serde::de::Error::custom)
    }
}

/// Validated ISO-3166 alpha-2 uppercase ASCII country code (e.g. `"ES"`, `"DE"`).
#[derive(Clone, PartialEq, Eq, PartialOrd, Ord, Hash, Debug)]
pub struct CountryCode(String);

impl CountryCode {
    pub fn parse(raw: &str) -> Result<Self, MoneyError> {
        let s = raw.trim().to_ascii_uppercase();
        if s.len() != 2 || !s.bytes().all(|b| b.is_ascii_uppercase()) {
            return Err(MoneyError::InvalidCountry);
        }
        Ok(Self(s))
    }

    #[must_use]
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl fmt::Display for CountryCode {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

impl FromStr for CountryCode {
    type Err = MoneyError;
    fn from_str(s: &str) -> Result<Self, Self::Err> {
        Self::parse(s)
    }
}

impl Serialize for CountryCode {
    fn serialize<S: Serializer>(&self, s: S) -> Result<S::Ok, S::Error> {
        s.serialize_str(&self.0)
    }
}

impl<'de> Deserialize<'de> for CountryCode {
    fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        let raw = String::deserialize(d)?;
        Self::parse(&raw).map_err(serde::de::Error::custom)
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used)]
mod tests {
    use super::*;

    #[test]
    fn parse_major_decimal_exact_without_float_drift() {
        assert_eq!(parse_major_decimal("1.00").unwrap(), Money(100));
        assert_eq!(parse_major_decimal("1.01").unwrap(), Money(101));
        assert_eq!(parse_major_decimal("48 000,50").unwrap(), Money(4_800_050));
        assert_eq!(parse_major_decimal("48000,5").unwrap(), Money(4_800_050));
        assert!(parse_major_decimal("0.001").is_err());
        assert!(parse_major_decimal("0").is_err());
        assert!(parse_major_decimal("-10").is_err());
        assert!(parse_major_decimal("100.").is_err());
        assert!(parse_major_decimal("100,").is_err());
        assert!(parse_major_decimal("10\n0").is_err());
        assert!(parse_major_decimal("1. 5").is_err());
        assert!(parse_major_decimal("1._5").is_err());
        assert_eq!(
            parse_major_decimal("999999999999999999"),
            Err(MoneyError::ExceedsBound)
        );
        // Regression test: Money::new(i64::MIN) must reject without panic or wrap!
        assert!(Money::new(i64::MIN).is_err());
        assert!(serde_json::from_str::<Money>(&i64::MIN.to_string()).is_err());
        assert_eq!(
            split_by_percents(Money(MAX_MONEY_MINOR + 1), &[50, 50]),
            Err(MoneyError::ExceedsBound)
        );
    }

    #[test]
    fn split_by_percents_rejects_bad_and_converges_exactly() {
        let parts = split_by_percents(Money(100_001), &[30, 30, 40]).unwrap();
        assert_eq!(parts.iter().map(|m| m.0).sum::<i64>(), 100_001);

        // Large value that would overflow i64 * 50 without i128
        let big = Money(MAX_MONEY_MINOR);
        let big_parts = split_by_percents(big, &[50, 50]).unwrap();
        assert_eq!(big_parts[0].0 + big_parts[1].0, MAX_MONEY_MINOR);

        // Invalid slices rejected
        assert!(split_by_percents(Money(10_000), &[0, 100]).is_err());
        assert!(split_by_percents(Money(10_000), &[200]).is_err());
        assert!(split_by_percents(Money(10_000), &[50, 40]).is_err());
        // Sum too small to give positive minor units to every tranche must be rejected
        assert!(split_by_percents(Money(1), &[50, 50]).is_err());
        assert!(split_by_percents(Money(5), &[10, 90]).is_err());
    }

    #[test]
    fn format_money_handles_i64_min_without_overflow() {
        let s = format_money(Money(i64::MIN));
        assert!(s.starts_with('-'));
        let c = format_major_comma(Money(i64::MIN));
        assert!(c.starts_with('-'));
    }

    #[test]
    fn currency_and_country_strict() {
        assert_eq!(Currency::parse("eur").unwrap().as_str(), "EUR");
        assert!(Currency::parse("<script>").is_err());
        assert!(Currency::parse("EU").is_err());
        assert_eq!(CountryCode::parse("es").unwrap().as_str(), "ES");
        assert!(CountryCode::parse("ESP").is_err());
    }
}
