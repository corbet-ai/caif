use std::path::Path;

fn make(vendor: &str, what: &str, expires: &str, read_on: &str, source_url: &str) -> caif::Allowance {
    caif::Allowance {
        vendor: vendor.to_string(),
        url: "https://example.com".to_string(),
        what: what.to_string(),
        limits: "limited".to_string(),
        claim: "none".to_string(),
        renewal: "unknown".to_string(),
        expires: expires.to_string(),
        trains_on_prompts: "unknown".to_string(),
        kinds: vec!["text".to_string()],
        source_url: source_url.to_string(),
        read_on: read_on.to_string(),
    }
}

#[test]
fn classifies_hand_built_entries() {
    let entries = vec![
        make(
            "ExpiredCo",
            "old offer",
            "2026-01-01",
            "2025-12-01",
            "https://raw.githubusercontent.com/mnfst/awesome-free-llm-apis/main/README.md",
        ),
        make(
            "ExpiringCo",
            "soon offer",
            "2026-12-31",
            "2026-12-01",
            "https://raw.githubusercontent.com/mnfst/awesome-free-llm-apis/main/README.md",
        ),
        make(
            "StaleCo",
            "stale offer",
            "",
            "2026-01-01",
            "https://raw.githubusercontent.com/mnfst/awesome-free-llm-apis/main/README.md",
        ),
        make(
            "OffListCo",
            "off-list offer",
            "",
            "2026-12-01",
            "https://example.com/not-a-tracked-list",
        ),
        make(
            "CleanCo",
            "clean offer",
            "2027-06-01",
            "2026-12-01",
            "https://freellmapi.co/some-page",
        ),
    ];

    let report = caif::freshness(&entries, "2026-12-20", 90);

    assert_eq!(report.expired.len(), 1);
    assert_eq!(report.expired[0].vendor, "ExpiredCo");

    assert_eq!(report.expiring.len(), 1);
    assert_eq!(report.expiring[0].vendor, "ExpiringCo");

    assert_eq!(report.stale.len(), 2);
    assert!(report.stale.iter().any(|a| a.vendor == "ExpiredCo"));
    assert!(report.stale.iter().any(|a| a.vendor == "StaleCo"));

    assert_eq!(report.off_list.len(), 1);
    assert_eq!(report.off_list[0].vendor, "OffListCo");

    // Clean entry appears nowhere.
    assert!(!report.expired.iter().any(|a| a.vendor == "CleanCo"));
    assert!(!report.expiring.iter().any(|a| a.vendor == "CleanCo"));
    assert!(!report.stale.iter().any(|a| a.vendor == "CleanCo"));
    assert!(!report.off_list.iter().any(|a| a.vendor == "CleanCo"));
}

#[test]
fn real_catalog_at_read_date_has_no_flags() {
    let path = Path::new(env!("CARGO_MANIFEST_DIR")).join("farm.toml");
    let entries = caif::load(&path).unwrap();
    let report = caif::freshness(&entries, "2026-12-20", 90);
    assert!(report.expired.is_empty(), "expired: {:?}", report.expired);
    assert!(report.expiring.is_empty(), "expiring: {:?}", report.expiring);
    assert!(report.stale.is_empty(), "stale count {}", report.stale.len());
    assert!(report.off_list.is_empty(), "off_list count {}", report.off_list.len());
}

#[test]
fn real_catalog_at_future_date_flags_expired_and_stale() {
    let path = Path::new(env!("CARGO_MANIFEST_DIR")).join("farm.toml");
    let entries = caif::load(&path).unwrap();
    let report = caif::freshness(&entries, "2027-06-01", 90);

    assert_eq!(report.expired.len(), 1);
    assert_eq!(report.expired[0].expires, "2027-05-07");
    assert!(report.expired[0].vendor.contains("Google"));

    // Every entry's read_on is 2026-12-20, which is far more than 90 days before 2027-06-01.
    assert_eq!(report.stale.len(), entries.len());
    assert_eq!(report.stale.len(), 115);

    assert!(report.off_list.is_empty(), "off_list count {}", report.off_list.len());
}

#[test]
fn source_host_splits_on_slash_question_hash_and_lowercases() {
    assert_eq!(
        caif::source_host("https://Raw.GitHubUserContent.com/owner/repo/main/README.md"),
        Some("raw.githubusercontent.com".to_string())
    );
    assert_eq!(
        caif::source_host("https://freellmapi.co"),
        Some("freellmapi.co".to_string())
    );
    assert_eq!(
        caif::source_host("https://freellmapi.co?ref=x"),
        Some("freellmapi.co".to_string())
    );
    assert_eq!(
        caif::source_host("https://freellmapi.co#section"),
        Some("freellmapi.co".to_string())
    );
    assert_eq!(caif::source_host("not-a-url"), None);
}
