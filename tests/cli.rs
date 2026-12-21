use std::path::Path;
use std::process::Command;

fn run_caif(args: &[&str], env_today: Option<&str>) -> std::process::Output {
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_caif"));
    cmd.args(args);
    match env_today {
        Some(v) => {
            cmd.env("CAIF_TODAY", v);
        }
        None => {
            cmd.env_remove("CAIF_TODAY");
        }
    }
    cmd.output().expect("run caif")
}

#[test]
fn caif_farm_lists_and_filters_by_kind() {
    let path = Path::new(env!("CARGO_MANIFEST_DIR")).join("farm.toml");
    let all = caif::load(&path).unwrap();

    let out_all = Command::new(env!("CARGO_BIN_EXE_caif"))
        .arg("--farm")
        .arg(&path)
        .args(["farm"])
        .output()
        .expect("run caif farm");
    assert!(
        out_all.status.success(),
        "caif farm failed: {}",
        String::from_utf8_lossy(&out_all.stderr)
    );
    let table_text = String::from_utf8(out_all.stdout).unwrap();
    let lines: Vec<&str> = table_text.lines().collect();
    assert_eq!(lines.len(), all.len() + 1, "header + all allowance rows");

    let out_embed = Command::new(env!("CARGO_BIN_EXE_caif"))
        .arg("--farm")
        .arg(&path)
        .args(["farm", "--kind", "embedding", "--json"])
        .output()
        .expect("run caif farm --kind embedding --json");
    assert!(
        out_embed.status.success(),
        "caif farm --kind embedding failed: {}",
        String::from_utf8_lossy(&out_embed.stderr)
    );
    let filtered: Vec<caif::Allowance> = serde_json::from_slice(&out_embed.stdout).unwrap();
    assert!(!filtered.is_empty());
    assert!(filtered.iter().all(|a| a.kinds.iter().any(|k| k == "embedding")));
    assert_eq!(filtered.len(), caif::filter_by_kind(&all, Some("embedding")).len());
}

#[test]
fn check_fresh_json_clean_at_read_date() {
    let path = Path::new(env!("CARGO_MANIFEST_DIR")).join("farm.toml");
    let out = run_caif(
        &["--farm", path.to_str().unwrap(), "farm", "--check-fresh", "--json"],
        Some("2026-12-20"),
    );
    assert!(
        out.status.success(),
        "expected exit 0, got {:?}\nstderr: {}",
        out.status.code(),
        String::from_utf8_lossy(&out.stderr)
    );
    let v: serde_json::Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(v["expired"].as_array().unwrap().len(), 0);
    assert_eq!(v["expiring"].as_array().unwrap().len(), 0);
    assert_eq!(v["stale"].as_array().unwrap().len(), 0);
    assert_eq!(v["off_list"].as_array().unwrap().len(), 0);
}

#[test]
fn check_fresh_json_flags_at_future_date() {
    let path = Path::new(env!("CARGO_MANIFEST_DIR")).join("farm.toml");
    let out = run_caif(
        &["--farm", path.to_str().unwrap(), "farm", "--check-fresh", "--json"],
        Some("2027-06-01"),
    );
    assert_eq!(
        out.status.code(),
        Some(1),
        "stderr: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    let v: serde_json::Value = serde_json::from_slice(&out.stdout).unwrap();
    let expired = v["expired"].as_array().unwrap();
    assert!(!expired.is_empty());
    assert!(expired.iter().any(|e| e["expires"] == "2027-05-07"));
    let stale = v["stale"].as_array().unwrap();
    assert_eq!(stale.len(), 115);
}

#[test]
fn check_fresh_plain_clean_at_read_date() {
    let path = Path::new(env!("CARGO_MANIFEST_DIR")).join("farm.toml");
    let out = run_caif(
        &["--farm", path.to_str().unwrap(), "farm", "--check-fresh"],
        Some("2026-12-20"),
    );
    assert!(
        out.status.success(),
        "expected exit 0, got {:?}\nstderr: {}",
        out.status.code(),
        String::from_utf8_lossy(&out.stderr)
    );
    let text = String::from_utf8(out.stdout).unwrap();
    assert!(text.contains("expired: 0"), "{text}");
    assert!(text.contains("expiring: 0"), "{text}");
    assert!(text.contains("stale: 0"), "{text}");
    assert!(text.contains("off-list: 0"), "{text}");
}

#[test]
fn check_fresh_rejects_invalid_today() {
    let path = Path::new(env!("CARGO_MANIFEST_DIR")).join("farm.toml");
    let out = run_caif(
        &["--farm", path.to_str().unwrap(), "farm", "--check-fresh"],
        Some("not-a-date"),
    );
    assert!(!out.status.success());
    assert_eq!(out.status.code(), Some(2));
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(stderr.contains("CAIF_TODAY"), "{stderr}");
    let stdout = String::from_utf8_lossy(&out.stdout);
    assert!(!stdout.contains("\"expired\""), "{stdout}");
    assert!(!stdout.contains("expired:"), "{stdout}");
}

#[test]
fn check_fresh_rejects_kind_combination() {
    let path = Path::new(env!("CARGO_MANIFEST_DIR")).join("farm.toml");
    let out = run_caif(
        &[
            "--farm",
            path.to_str().unwrap(),
            "farm",
            "--kind",
            "embedding",
            "--check-fresh",
        ],
        Some("2026-12-20"),
    );
    assert!(!out.status.success());
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(stderr.contains("--kind"), "{stderr}");
    assert!(stderr.contains("--check-fresh"), "{stderr}");
}
