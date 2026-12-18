//! End-to-end: drives the real `skillz build` binary on a copy of the
//! 3-plugin fixture marketplace (no `init`, no network) and asserts the
//! output tree, both catalogs, `codex-agents/`, `SHA256SUMS` and the report.

use std::collections::BTreeMap;
use std::fs;
use std::path::Path;
use std::process::Command;

use sha2::{Digest, Sha256};

fn copy_dir(from: &Path, to: &Path) {
    fs::create_dir_all(to).unwrap();
    for entry in fs::read_dir(from).unwrap() {
        let entry = entry.unwrap();
        let dest = to.join(entry.file_name());
        if entry.file_type().unwrap().is_dir() {
            copy_dir(&entry.path(), &dest);
        } else {
            fs::copy(entry.path(), dest).unwrap();
        }
    }
}

fn json(path: &Path) -> serde_json::Value {
    serde_json::from_str(&fs::read_to_string(path).unwrap()).unwrap()
}

fn names(catalog: &serde_json::Value) -> Vec<&str> {
    catalog["plugins"]
        .as_array()
        .unwrap()
        .iter()
        .map(|p| p["name"].as_str().unwrap())
        .collect()
}

fn files(root: &Path, dir: &Path, out: &mut Vec<String>) {
    for entry in fs::read_dir(dir).unwrap() {
        let path = entry.unwrap().path();
        if path.is_dir() {
            files(root, &path, out);
        } else {
            out.push(
                path.strip_prefix(root)
                    .unwrap()
                    .to_string_lossy()
                    .into_owned(),
            );
        }
    }
}

#[test]
fn builds_three_plugin_marketplace_with_real_binary() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path().join("market");
    copy_dir(
        &Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/marketplace"),
        &root,
    );

    let run = Command::new(env!("CARGO_BIN_EXE_skillz"))
        .args(["build", "--output", "out"])
        .current_dir(&root)
        .env_remove("GITHUB_REF_TYPE")
        .env_remove("GITHUB_SHA")
        .env_remove("GITHUB_ACTION_REF")
        .output()
        .expect("spawn skillz");
    assert!(
        run.status.success(),
        "skillz build failed: {}",
        String::from_utf8_lossy(&run.stderr)
    );
    let out = root.join("out");

    // Output tree.
    for n in ["alpha", "beta", "gamma"] {
        assert!(
            out.join(format!("claude/{n}/.claude-plugin/plugin.json"))
                .is_file()
        );
        assert!(
            out.join(format!("claude/{n}/skills/{n}-skill/SKILL.md"))
                .is_file()
        );
    }
    assert!(out.join("codex/alpha/.codex-plugin/plugin.json").is_file());
    assert!(
        out.join("codex/alpha/skills/alpha-skill/SKILL.md")
            .is_file()
    );
    assert!(out.join("codex/gamma/.codex-plugin/plugin.json").is_file());
    assert!(
        !out.join("codex/beta").exists(),
        "beta is excluded from codex"
    );
    let manifest = json(&out.join("codex/gamma/.codex-plugin/plugin.json"));
    assert_eq!(manifest["name"], "gamma");
    assert_eq!(manifest["version"], "1.2.3");

    // Both catalogs.
    let claude = json(&out.join(".claude-plugin/marketplace.json"));
    assert_eq!(claude["name"], "fixture-market");
    assert_eq!(names(&claude), ["alpha", "beta", "gamma"]);
    assert_eq!(claude["plugins"][1]["source"], "./claude/beta");
    let codex = json(&out.join(".agents/plugins/marketplace.json"));
    assert_eq!(names(&codex), ["alpha", "gamma"]);
    assert_eq!(codex["plugins"][1]["source"]["path"], "./codex/gamma");

    // codex-agents/ collects the gamma agent.
    let agent = fs::read_to_string(out.join("codex-agents/gamma-helper.toml")).unwrap();
    assert!(
        agent.contains("helper") && agent.contains("You help."),
        "{agent}"
    );

    // SHA256SUMS covers every file (including the new ones) with correct digests.
    let sums = fs::read_to_string(out.join("SHA256SUMS")).unwrap();
    let listed: BTreeMap<&str, &str> = sums
        .lines()
        .map(|l| l.split_once("  ").map(|(d, p)| (p, d)).expect("sum line"))
        .collect();
    for covered in [
        ".claude-plugin/marketplace.json",
        ".agents/plugins/marketplace.json",
        "codex-agents/gamma-helper.toml",
        "codex/alpha/.codex-plugin/plugin.json",
    ] {
        assert!(
            listed.contains_key(covered),
            "{covered} missing from {sums}"
        );
    }
    let mut all = Vec::new();
    files(&out, &out, &mut all);
    for rel in all.iter().filter(|r| *r != "SHA256SUMS") {
        let digest: String = Sha256::digest(fs::read(out.join(rel)).unwrap())
            .iter()
            .map(|b| format!("{b:02x}"))
            .collect();
        assert_eq!(listed.get(rel.as_str()), Some(&digest.as_str()), "{rel}");
    }

    // Report per_plugin.
    let report = json(&out.join("skillz-report.json"));
    let per = report["per_plugin"].as_array().unwrap();
    assert_eq!(per.len(), 3);
    assert_eq!(per[0]["name"], "alpha");
    assert_eq!(per[0]["targets"]["codex"]["status"], "built");
    assert_eq!(per[1]["name"], "beta");
    assert_eq!(per[1]["targets"]["claude"]["status"], "built");
    assert_eq!(per[1]["targets"]["codex"]["status"], "excluded");
    assert_eq!(per[1]["targets"]["codex"]["reason"], "uses the Claude CLI");
    assert_eq!(per[2]["targets"]["codex"]["status"], "built");
}
