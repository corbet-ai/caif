//! Farm: free AI model allowances — loader and validator for `farm.toml`.
//!
//! Tools ask for a bucket (kind and tier), never a model; free and local sources first.

use std::collections::HashSet;
use std::path::Path;

use anyhow::{Context, Result, bail};
use serde::{Deserialize, Serialize};

const ALLOWED_CLAIMS: &[&str] = &["api key signup", "oauth", "promotion code", "none"];
const ALLOWED_RENEWALS: &[&str] = &["daily", "monthly", "one-off", "unknown"];
const ALLOWED_TRAINS: &[&str] = &["yes", "no", "unknown"];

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
        if !a.expires.is_empty() && !is_iso_date(&a.expires) {
            bail!(
                "farm allowance #{idx} ({}): invalid expires date {:?}",
                a.vendor,
                a.expires
            );
        }
        if !is_iso_date(&a.read_on) {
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
