//! Applies per-plugin `overrides/codex/**` and a native `.codex-plugin/plugin.json`.

use std::fs;
use std::path::{Component, Path, PathBuf};

use anyhow::{Context, Result, bail};
use serde_json::Value;

use super::Diagnostic;

const OVERRIDE_ROOT: &str = "overrides/codex";
const MANIFEST: &str = ".codex-plugin/plugin.json";

/// Copy `<plugin>/overrides/codex/**` over `out` (an empty file deletes the
/// target), drop diagnostics for overridden files, and, when the plugin ships a
/// native `.codex-plugin/plugin.json`, use it verbatim as the manifest after
/// checking that its `skills`/`hooks` paths resolve inside `out`.
pub fn apply(plugin_src: &Path, out: &Path, diags: &mut Vec<Diagnostic>) -> Result<()> {
    let root = plugin_src.join(OVERRIDE_ROOT);
    let mut overridden: Vec<PathBuf> = Vec::new();
    if root.is_dir() {
        let mut files = Vec::new();
        collect_files(&root, &mut files)?;
        files.sort();
        for file in files {
            let rel = file.strip_prefix(&root).expect("under root").to_path_buf();
            if rel.components().any(|c| !matches!(c, Component::Normal(_))) {
                bail!("invalid override path {}", rel.display());
            }
            let target = out.join(&rel);
            let bytes = fs::read(&file).with_context(|| format!("reading {}", file.display()))?;
            if bytes.is_empty() {
                if target.exists() {
                    fs::remove_file(&target)
                        .with_context(|| format!("deleting {}", target.display()))?;
                }
            } else {
                if let Some(parent) = target.parent() {
                    fs::create_dir_all(parent)?;
                }
                fs::write(&target, bytes)
                    .with_context(|| format!("writing {}", target.display()))?;
            }
            overridden.push(rel);
        }
    }

    diags.retain(|d| {
        let f = d.file.strip_prefix(plugin_src).unwrap_or(&d.file);
        !overridden.iter().any(|rel| f == rel)
    });

    let native = plugin_src.join(MANIFEST);
    if native.is_file() {
        let bytes = fs::read(&native).with_context(|| format!("reading {}", native.display()))?;
        let manifest: Value = serde_json::from_slice(&bytes)
            .with_context(|| format!("parsing {}", native.display()))?;
        for key in ["skills", "hooks"] {
            let paths: Vec<&str> = match manifest.get(key) {
                Some(Value::String(s)) => vec![s.as_str()],
                Some(Value::Array(a)) => a.iter().filter_map(Value::as_str).collect(),
                _ => continue,
            };
            for p in paths {
                let rel = p.trim_start_matches("./");
                if Path::new(rel)
                    .components()
                    .any(|c| matches!(c, Component::ParentDir))
                    || !out.join(rel).exists()
                {
                    bail!(
                        "native {MANIFEST} `{key}` path `{p}` does not resolve in the Codex output"
                    );
                }
            }
        }
        let dest = out.join(MANIFEST);
        fs::create_dir_all(dest.parent().expect("has parent"))?;
        fs::write(&dest, bytes).with_context(|| format!("writing {}", dest.display()))?;
    }
    Ok(())
}

fn collect_files(dir: &Path, files: &mut Vec<PathBuf>) -> Result<()> {
    for entry in fs::read_dir(dir).with_context(|| format!("reading {}", dir.display()))? {
        let path = entry?.path();
        if path.is_dir() {
            collect_files(&path, files)?;
        } else {
            files.push(path);
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::adapters::claude_codex::Severity;
    use tempfile::TempDir;

    fn put(root: &Path, rel: &str, body: &str) {
        let p = root.join(rel);
        fs::create_dir_all(p.parent().unwrap()).unwrap();
        fs::write(p, body).unwrap();
    }

    fn setup() -> (TempDir, PathBuf, PathBuf) {
        let t = TempDir::new().unwrap();
        let src = t.path().join("src");
        let out = t.path().join("out");
        fs::create_dir_all(&src).unwrap();
        fs::create_dir_all(&out).unwrap();
        (t, src, out)
    }

    fn diag(file: &str) -> Diagnostic {
        Diagnostic {
            plugin: "p".into(),
            file: PathBuf::from(file),
            severity: Severity::Error,
            message: "m".into(),
            remedy: "r".into(),
        }
    }

    #[test]
    fn override_replaces_file() {
        let (_t, src, out) = setup();
        put(&out, "skills/a/SKILL.md", "generated");
        put(&src, "overrides/codex/skills/a/SKILL.md", "custom");
        apply(&src, &out, &mut Vec::new()).unwrap();
        assert_eq!(
            fs::read_to_string(out.join("skills/a/SKILL.md")).unwrap(),
            "custom"
        );
    }

    #[test]
    fn empty_override_deletes() {
        let (_t, src, out) = setup();
        put(&out, "hooks/hooks.json", "{}");
        put(&src, "overrides/codex/hooks/hooks.json", "");
        apply(&src, &out, &mut Vec::new()).unwrap();
        assert!(!out.join("hooks/hooks.json").exists());
    }

    #[test]
    fn overridden_file_diagnostic_cleared() {
        let (_t, src, out) = setup();
        put(&src, "overrides/codex/hooks/hooks.json", "");
        let mut d = vec![
            diag("hooks/hooks.json"),
            Diagnostic {
                file: src.join("hooks/hooks.json"),
                ..diag("x")
            },
            diag("skills/b/SKILL.md"),
        ];
        apply(&src, &out, &mut d).unwrap();
        assert_eq!(d.len(), 1);
        assert_eq!(d[0].file, PathBuf::from("skills/b/SKILL.md"));
    }

    #[test]
    fn native_manifest_copied_byte_identical() {
        let (_t, src, out) = setup();
        let body = "{\n \"name\":\"mvp\",  \"skills\": \"./skills/\", \"hooks\": {}\n}\n";
        put(&src, ".codex-plugin/plugin.json", body);
        put(&out, "skills/a/SKILL.md", "x");
        apply(&src, &out, &mut Vec::new()).unwrap();
        assert_eq!(
            fs::read(out.join(".codex-plugin/plugin.json")).unwrap(),
            body.as_bytes()
        );
    }

    #[test]
    fn native_manifest_with_missing_path_errors() {
        let (_t, src, out) = setup();
        put(
            &src,
            ".codex-plugin/plugin.json",
            r#"{"skills": "./missing/"}"#,
        );
        let err = apply(&src, &out, &mut Vec::new()).unwrap_err();
        assert!(err.to_string().contains("./missing/"));
    }

    #[test]
    fn no_overrides_or_manifest_is_noop() {
        let (_t, src, out) = setup();
        apply(&src, &out, &mut Vec::new()).unwrap();
    }
}
