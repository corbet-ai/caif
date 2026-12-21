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
