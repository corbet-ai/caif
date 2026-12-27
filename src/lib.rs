//! Farm: free AI model allowances — loader and validator for `farm.toml`.
//!
//! Tools ask for a bucket (kind and tier), never a model; free and local sources first.

#![forbid(unsafe_code)]

use std::collections::HashSet;
use std::path::Path;

use anyhow::{Context, Result, bail};
use serde::{Deserialize, Serialize};

const ALLOWED_CLAIMS: &[&str] = &["api key signup", "oauth", "promotion code", "none"];
const ALLOWED_RENEWALS: &[&str] = &["daily", "monthly", "one-off", "unknown"];
const ALLOWED_TRAINS: &[&str] = &["yes", "no", "unknown"];

/// The three tracked source-list hosts whose URLs are considered in-list.
const ALLOWED_SOURCE_HOSTS: &[&str] = &["raw.githubusercontent.com", "freellmapi.co"];

/// Embedded copy of the repository's `farm.toml` catalog.
pub const EMBEDDED_CATALOG: &str = include_str!("../farm.toml");

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Allowance {
    pub vendor: String,
    pub url: String,
    pub what: String,
    pub limits: String,
    pub claim: String,
    pub renewal: String,
    pub expires: String,
    pub trains_on_prompts: String,
    pub kinds: Vec<String>,
    pub source_url: String,
    pub read_on: String,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct FarmFile {
    #[serde(default)]
    allowance: Vec<Allowance>,
}

fn is_iso_date(s: &str) -> bool {
    let b = s.as_bytes();
    b.len() == 10
        && b[4] == b'-'
        && b[7] == b'-'
        && b[..4].iter().all(u8::is_ascii_digit)
        && b[5..7].iter().all(u8::is_ascii_digit)
        && b[8..10].iter().all(u8::is_ascii_digit)
}

fn is_http_url(s: &str) -> bool {
    s.starts_with("http://") || s.starts_with("https://")
}

fn parse_and_validate(text: &str, source: &str) -> Result<Vec<Allowance>> {
    let parsed: FarmFile = toml::from_str(text).with_context(|| format!("parse {source}"))?;
    validate(&parsed.allowance)?;
    Ok(parsed.allowance)
}

/// Load and validate `farm.toml`.
pub fn load(path: &Path) -> Result<Vec<Allowance>> {
    let text = std::fs::read_to_string(path).with_context(|| format!("cannot read {}", path.display()))?;
    parse_and_validate(&text, &path.display().to_string())
}

/// Parse and validate the embedded `farm.toml` catalog.
pub fn load_embedded() -> Result<Vec<Allowance>> {
    parse_and_validate(EMBEDDED_CATALOG, "embedded farm.toml")
}

/// Validate parsed allowance rows: required fields, enums, dates, URLs, and unique `(vendor, what)`.
pub fn validate(entries: &[Allowance]) -> Result<()> {
    let mut seen = HashSet::new();
    for (idx, a) in entries.iter().enumerate() {
        for (name, val) in [
            ("vendor", &a.vendor),
            ("url", &a.url),
            ("what", &a.what),
            ("limits", &a.limits),
            ("source_url", &a.source_url),
            ("read_on", &a.read_on),
        ] {
            if val.trim().is_empty() {
                bail!("farm allowance #{idx}: empty required field {name}");
            }
        }
        if !is_http_url(&a.url) {
            bail!("farm allowance #{idx} ({}): invalid url {:?}", a.vendor, a.url);
        }
        if !is_http_url(&a.source_url) {
            bail!(
                "farm allowance #{idx} ({}): invalid source_url {:?}",
                a.vendor,
                a.source_url
            );
        }
        if !ALLOWED_CLAIMS.contains(&a.claim.as_str()) {
            bail!("farm allowance #{idx} ({}): invalid claim {:?}", a.vendor, a.claim);
        }
        if !ALLOWED_RENEWALS.contains(&a.renewal.as_str()) {
            bail!("farm allowance #{idx} ({}): invalid renewal {:?}", a.vendor, a.renewal);
        }
        if !ALLOWED_TRAINS.contains(&a.trains_on_prompts.as_str()) {
            bail!(
                "farm allowance #{idx} ({}): invalid trains_on_prompts {:?}",
                a.vendor,
                a.trains_on_prompts
            );
        }
        if !a.expires.is_empty() && parse_iso_days(&a.expires).is_none() {
            bail!(
                "farm allowance #{idx} ({}): invalid expires date {:?}",
                a.vendor,
                a.expires
            );
        }
        if parse_iso_days(&a.read_on).is_none() {
            bail!(
                "farm allowance #{idx} ({}): invalid read_on date {:?}",
                a.vendor,
                a.read_on
            );
        }
        if a.kinds.is_empty() {
            bail!("farm allowance #{idx} ({}): empty kinds list", a.vendor);
        }
        for k in &a.kinds {
            if k.trim().is_empty() || k != &k.to_ascii_lowercase() {
                bail!("farm allowance #{idx} ({}): invalid kind tag {k:?}", a.vendor);
            }
        }
        if !seen.insert((a.vendor.as_str(), a.what.as_str())) {
            bail!(
                "farm allowance #{idx}: duplicate (vendor, what) pair ({:?}, {:?})",
                a.vendor,
                a.what
            );
        }
    }
    Ok(())
}

/// Filter allowances by an optional kind tag.
pub fn filter_by_kind<'a>(entries: &'a [Allowance], kind: Option<&str>) -> Vec<&'a Allowance> {
    match kind {
        None => entries.iter().collect(),
        Some(k) => entries.iter().filter(|a| a.kinds.iter().any(|tag| tag == k)).collect(),
    }
}

/// Freshness classification of catalog entries relative to a reference day.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Freshness {
    pub stale: Vec<Allowance>,
    pub expiring: Vec<Allowance>,
    pub expired: Vec<Allowance>,
    pub off_list: Vec<Allowance>,
}

/// Classify `entries` against `today` (ISO `YYYY-MM-DD`).
///
/// - `expired`: `expires` is non-empty and before `today`.
/// - `expiring`: `expires` is non-empty, on or after `today`, and within 90 days of `today`.
/// - `stale`: `read_on` is more than `max_age_days` before `today`.
/// - `off_list`: the `source_url` host is not one of the tracked source-list hosts.
///
/// An entry may appear in several buckets; `expired` and `expiring` are disjoint.
pub fn freshness(entries: &[Allowance], today: &str, max_age_days: u32) -> Freshness {
    let today_day = parse_iso_days(today);
    let mut out = Freshness {
        stale: Vec::new(),
        expiring: Vec::new(),
        expired: Vec::new(),
        off_list: Vec::new(),
    };
    for a in entries {
        if let (Some(t), Some(read)) = (today_day, parse_iso_days(&a.read_on))
            && t - read > max_age_days as i64
        {
            out.stale.push(a.clone());
        }
        if let (Some(t), Some(exp)) = (today_day, parse_iso_days(&a.expires)) {
            if exp < t {
                out.expired.push(a.clone());
            } else if exp - t <= 90 {
                out.expiring.push(a.clone());
            }
        }
        if !is_tracked_source_host(&a.source_url) {
            out.off_list.push(a.clone());
        }
    }
    out
}

/// Return the lowercase host portion of an HTTP(S) URL, splitting on `/`, `?`, and `#`.
pub fn source_host(url: &str) -> Option<String> {
    let rest = url.strip_prefix("https://").or_else(|| url.strip_prefix("http://"))?;
    let host = rest.split(['/', '?', '#']).next().unwrap_or("");
    if host.is_empty() {
        return None;
    }
    Some(host.to_ascii_lowercase())
}

fn is_tracked_source_host(url: &str) -> bool {
    match source_host(url) {
        Some(h) => ALLOWED_SOURCE_HOSTS.iter().any(|allowed| *allowed == h),
        None => false,
    }
}

/// Parse an ISO `YYYY-MM-DD` date into a day number (days since the civil epoch).
/// Returns `None` for malformed dates.
pub fn parse_iso_days(s: &str) -> Option<i64> {
    if !is_iso_date(s) {
        return None;
    }
    let y: i32 = s[0..4].parse().ok()?;
    let m: u32 = s[5..7].parse().ok()?;
    let d: u32 = s[8..10].parse().ok()?;
    civil_to_days(y, m, d)
}

/// Convert a civil date (Gregorian) to a day count. Returns `None` for impossible dates.
fn civil_to_days(y: i32, m: u32, d: u32) -> Option<i64> {
    if !(1..=12).contains(&m) || !(1..=31).contains(&d) {
        return None;
    }
    // Days in month (Gregorian).
    let dim = days_in_month(y, m);
    if d > dim {
        return None;
    }
    // Howard Hinnant days_from_civil algorithm (public domain).
    let y = y as i64 - if m <= 2 { 1 } else { 0 };
    let era = if y >= 0 { y } else { y - 399 } / 400;
    let yoe = (y - era * 400) as u32; // [0, 399]
    let mp = m as i64 + if m > 2 { -3 } else { 9 }; // Mar=0 .. Jan=10, Feb=11
    let doy = (153 * mp + 2) / 5 + d as i64 - 1; // [0, 365]
    let doe = yoe as i64 * 365 + yoe as i64 / 4 - yoe as i64 / 100 + doy; // [0, 146096]
    Some(era * 146097 + doe - 719468)
}

fn is_leap_year(y: i32) -> bool {
    (y % 4 == 0 && y % 100 != 0) || (y % 400 == 0)
}

fn days_in_month(y: i32, m: u32) -> u32 {
    match m {
        1 | 3 | 5 | 7 | 8 | 10 | 12 => 31,
        4 | 6 | 9 | 11 => 30,
        2 => {
            if is_leap_year(y) {
                29
            } else {
                28
            }
        }
        _ => 0,
    }
}
