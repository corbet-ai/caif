use std::path::Path;

#[test]
fn repo_farm_toml_parses_and_validates() {
    let path = Path::new(env!("CARGO_MANIFEST_DIR")).join("farm.toml");
    let entries = caif::load(&path).expect("farm.toml must parse and validate");
    assert!(!entries.is_empty(), "farm.toml must contain entries");
    assert!(entries.len() >= 100, "unexpectedly small farm catalog");
}

#[test]
fn embedded_farm_toml_parses_and_matches_file() {
    let path = Path::new(env!("CARGO_MANIFEST_DIR")).join("farm.toml");
    let from_file = caif::load(&path).expect("farm.toml must parse and validate");
    let from_embedded = caif::load_embedded().expect("embedded farm.toml must parse and validate");
    assert_eq!(from_embedded, from_file);
}

#[test]
fn farm_rejects_duplicate_and_invalid_entries() {
    let dir = tempfile::tempdir().unwrap();
    let dup = dir.path().join("dup.toml");
    std::fs::write(
        &dup,
        r#"
[[allowance]]
vendor = "Acme"
url = "https://acme.example"
what = "model-a"
limits = "10 RPM"
claim = "none"
renewal = "daily"
expires = ""
trains_on_prompts = "unknown"
kinds = ["text"]
source_url = "https://example.org/list"
read_on = "2026-12-20"

[[allowance]]
vendor = "Acme"
url = "https://acme.example"
what = "model-a"
limits = "10 RPM"
claim = "none"
renewal = "daily"
expires = ""
trains_on_prompts = "unknown"
kinds = ["text"]
source_url = "https://example.org/list"
read_on = "2026-12-20"
"#,
    )
    .unwrap();
    let err = caif::load(&dup).unwrap_err();
    assert!(err.to_string().contains("duplicate"), "{err}");

    let bad_enum = dir.path().join("bad.toml");
    std::fs::write(
        &bad_enum,
        r#"
[[allowance]]
vendor = "Acme"
url = "https://acme.example"
what = "model-a"
limits = "10 RPM"
claim = "magic"
renewal = "daily"
expires = ""
trains_on_prompts = "unknown"
kinds = ["text"]
source_url = "https://example.org/list"
read_on = "2026-12-20"
"#,
    )
    .unwrap();
    let err = caif::load(&bad_enum).unwrap_err();
    assert!(err.to_string().contains("invalid claim"), "{err}");
}

#[test]
fn farm_rejects_impossible_calendar_dates() {
    let dir = tempfile::tempdir().unwrap();
    let entry = |expires: &str, read_on: &str| {
        format!(
            r#"
[[allowance]]
vendor = "Acme"
url = "https://acme.example"
what = "model-a"
limits = "10 RPM"
claim = "none"
renewal = "daily"
expires = "{expires}"
trains_on_prompts = "unknown"
kinds = ["text"]
source_url = "https://example.org/list"
read_on = "{read_on}"
"#
        )
    };

    let bad_exp = dir.path().join("bad-exp.toml");
    std::fs::write(&bad_exp, entry("2025-02-29", "2025-02-01")).unwrap();
    let err = caif::load(&bad_exp).unwrap_err();
    assert!(err.to_string().contains("invalid expires date"), "{err}");

    let bad_read_day = dir.path().join("bad-read-day.toml");
    std::fs::write(&bad_read_day, entry("", "2025-04-31")).unwrap();
    let err = caif::load(&bad_read_day).unwrap_err();
    assert!(err.to_string().contains("invalid read_on date"), "{err}");

    let bad_read_month = dir.path().join("bad-read-month.toml");
    std::fs::write(&bad_read_month, entry("", "2025-13-01")).unwrap();
    let err = caif::load(&bad_read_month).unwrap_err();
    assert!(err.to_string().contains("invalid read_on date"), "{err}");

    let leap_ok = dir.path().join("leap-ok.toml");
    std::fs::write(&leap_ok, entry("2024-02-29", "2024-02-29")).unwrap();
    assert!(caif::load(&leap_ok).is_ok());
}
