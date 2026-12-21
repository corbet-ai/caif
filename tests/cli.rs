use std::path::Path;
use std::process::Command;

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
