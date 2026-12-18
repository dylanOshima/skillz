//! End-to-end: drives the real `skillz` binary (`init`, then `publish`)
//! against tempdir git repos only (a local bare repo as `origin`, no network)
//! and asserts the generated distribution branch for an opencode-source
//! plugin under an explicit `warn` policy.

use std::fs;
use std::path::Path;
use std::process::Command;

use sha2::{Digest, Sha256};

fn git(dir: &Path, args: &[&str]) -> String {
    let out = Command::new("git")
        .args(args)
        .current_dir(dir)
        .output()
        .expect("spawn git");
    assert!(
        out.status.success(),
        "git {args:?} failed: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    String::from_utf8(out.stdout).unwrap().trim().to_string()
}

fn skillz(dir: &Path, args: &[&str]) -> String {
    let out = Command::new(env!("CARGO_BIN_EXE_skillz"))
        .args(args)
        .current_dir(dir)
        .env_remove("GITHUB_REF_TYPE")
        .env_remove("GITHUB_SHA")
        .env_remove("GITHUB_ACTION_REF")
        .output()
        .expect("spawn skillz");
    assert!(
        out.status.success(),
        "skillz {args:?} failed: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    String::from_utf8(out.stdout).unwrap()
}

#[test]
fn init_then_publish_opencode_source_under_warn() {
    let tmp = tempfile::tempdir().unwrap();
    let bare = tmp.path().join("remote.git");
    let src = tmp.path().join("plugin");
    fs::create_dir_all(&bare).unwrap();
    fs::create_dir_all(src.join("dist/skills/example")).unwrap();
    git(&bare, &["init", "--bare", "-q"]);
    git(&src, &["init", "-q", "-b", "main"]);
    git(&src, &["config", "user.email", "t@example.com"]);
    git(&src, &["config", "user.name", "t"]);
    fs::write(
        src.join("dist/skills/example/SKILL.md"),
        "---\nname: example\ndescription: test\n---\n",
    )
    .unwrap();
    fs::write(src.join("dist/index.js"), "export {};\n").unwrap();
    fs::write(src.join("package.json"), "{\"name\":\"example\"}").unwrap();

    skillz(
        &src,
        &[
            "init",
            "--source",
            "opencode",
            "--name",
            "example",
            "--description",
            "Example",
        ],
    );

    // init defaults to the fail-closed `error` policy; opt in to `warn`.
    let config_path = src.join("skillz.yaml");
    let config = fs::read_to_string(&config_path).unwrap();
    assert!(config.contains("unsupported: error"), "{config}");
    fs::write(
        &config_path,
        config.replace("unsupported: error", "unsupported: warn"),
    )
    .unwrap();

    git(&src, &["add", "-A"]);
    git(&src, &["commit", "-q", "-m", "onboard"]);
    git(&src, &["remote", "add", "origin", bare.to_str().unwrap()]);
    let source_commit = git(&src, &["rev-parse", "HEAD"]);

    skillz(&src, &["publish"]);

    // Inspect the pushed branch through a fresh clone of the bare repo.
    let check = tmp.path().join("check");
    git(
        tmp.path(),
        &[
            "clone",
            "-q",
            "-b",
            "skillz-build",
            bare.to_str().unwrap(),
            check.to_str().unwrap(),
        ],
    );

    let report: serde_json::Value =
        serde_json::from_str(&fs::read_to_string(check.join("skillz-report.json")).unwrap())
            .unwrap();
    assert_eq!(report["version"], 2);
    assert_eq!(report["source"], "opencode");
    assert_eq!(report["source_commit"], source_commit.as_str());
    assert_eq!(report["action_ref"], "local");
    assert_eq!(report["checksums"], "SHA256SUMS");
    let per_target = report["per_target"].as_array().unwrap();
    assert_eq!(per_target.len(), 3);
    let claude = per_target
        .iter()
        .find(|t| t["harness"] == "claude")
        .unwrap();
    assert_eq!(claude["compatibility"], "degraded");
    assert_eq!(
        claude["degraded_features"],
        serde_json::json!(["runtime", "agents", "commands"])
    );

    let suffix =
        "Example (skills-only build: runtime, agents, commands omitted — see skillz-report.json)";
    for manifest in [
        "claude/.claude-plugin/plugin.json",
        "codex/.codex-plugin/plugin.json",
    ] {
        let doc: serde_json::Value =
            serde_json::from_str(&fs::read_to_string(check.join(manifest)).unwrap()).unwrap();
        assert_eq!(doc["description"], suffix, "{manifest}");
    }
    let marketplace: serde_json::Value = serde_json::from_str(
        &fs::read_to_string(check.join(".claude-plugin/marketplace.json")).unwrap(),
    )
    .unwrap();
    assert_eq!(marketplace["plugins"][0]["description"], suffix);

    // SHA256SUMS covers the whole committed tree, excludes itself, and
    // every listed digest matches the file on the branch.
    let sums = fs::read_to_string(check.join("SHA256SUMS")).unwrap();
    let mut listed = Vec::new();
    for line in sums.lines() {
        let (digest, path) = line.split_once("  ").expect("sha256sum line format");
        let bytes = fs::read(check.join(path)).unwrap();
        assert_eq!(format!("{:x}", Sha256::digest(&bytes)), digest, "{path}");
        listed.push(path.to_string());
    }
    assert!(!listed.iter().any(|p| p == "SHA256SUMS"));
    let tracked: Vec<String> = git(&check, &["ls-files"])
        .lines()
        .filter(|p| *p != "SHA256SUMS")
        .map(String::from)
        .collect();
    let mut sorted = listed.clone();
    sorted.sort();
    let mut tracked_sorted = tracked.clone();
    tracked_sorted.sort();
    assert_eq!(sorted, tracked_sorted);
}
