//! Copies plugin resource directories into the Codex plugin root.

use std::collections::BTreeSet;
use std::fs;
use std::path::Path;

use anyhow::{Context, Result};

use super::{Diagnostic, Severity};

const DEFAULT_DIRS: &[&str] = &[
    "scripts",
    "assets",
    "lib",
    "vendor",
    "references",
    "templates",
    "examples",
];

/// Top-level entries that are converted elsewhere or never belong in output.
const EXCLUDED: &[&str] = &[
    "agents",
    "commands",
    "hooks",
    "skills",
    ".git",
    ".claude-plugin",
    ".codex-plugin",
];

pub fn copy_resources(plugin_src: &Path, out: &Path, diags: &mut Vec<Diagnostic>) -> Result<()> {
    let plugin = plugin_src
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_default();

    let mut dirs: BTreeSet<String> = DEFAULT_DIRS.iter().map(|d| d.to_string()).collect();
    let mut sources = Vec::new();
    collect_md(&plugin_src.join("skills"), &mut sources);
    sources.push(plugin_src.join("hooks").join("hooks.json"));
    for file in sources {
        if let Ok(text) = fs::read_to_string(&file) {
            for dir in referenced_dirs(&text) {
                if EXCLUDED.contains(&dir.as_str()) {
                    continue;
                }
                if plugin_src.join(&dir).is_dir() {
                    dirs.insert(dir);
                } else {
                    diags.push(Diagnostic {
                        plugin: plugin.clone(),
                        file: file.clone(),
                        severity: Severity::Info,
                        message: format!(
                            "references ${{CLAUDE_PLUGIN_ROOT}}/{dir}/ but the directory does not exist"
                        ),
                        remedy: format!("add a `{dir}/` directory or remove the reference"),
                    });
                }
            }
        }
    }

    for dir in dirs {
        let src = plugin_src.join(&dir);
        if src.is_dir() {
            copy_tree(&src, &out.join(&dir))
                .with_context(|| format!("copying resource dir {}", src.display()))?;
        }
    }
    Ok(())
}

fn collect_md(dir: &Path, acc: &mut Vec<std::path::PathBuf>) {
    let Ok(rd) = fs::read_dir(dir) else { return };
    let mut entries: Vec<_> = rd.flatten().collect();
    entries.sort_by_key(|e| e.file_name());
    for e in entries {
        let p = e.path();
        match e.file_type() {
            Ok(t) if t.is_dir() => collect_md(&p, acc),
            Ok(t) if t.is_file() && p.extension().is_some_and(|x| x == "md") => acc.push(p),
            _ => {}
        }
    }
}

/// Top-level directory names used as `${CLAUDE_PLUGIN_ROOT}/<dir>/...`.
fn referenced_dirs(text: &str) -> BTreeSet<String> {
    let mut found = BTreeSet::new();
    for marker in ["${CLAUDE_PLUGIN_ROOT}/", "$CLAUDE_PLUGIN_ROOT/"] {
        let mut rest = text;
        while let Some(i) = rest.find(marker) {
            rest = &rest[i + marker.len()..];
            let end = rest
                .find(|c: char| !(c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-')))
                .unwrap_or(rest.len());
            let name = &rest[..end];
            if rest[end..].starts_with('/')
                && !name.is_empty()
                && !name.starts_with('.')
            {
                found.insert(name.to_string());
            }
        }
    }
    found
}

fn copy_tree(src: &Path, dst: &Path) -> Result<()> {
    fs::create_dir_all(dst)?;
    for entry in fs::read_dir(src)? {
        let entry = entry?;
        let name = entry.file_name();
        if name == ".git" {
            continue;
        }
        let (from, to) = (entry.path(), dst.join(&name));
        let ft = entry.file_type()?;
        if ft.is_dir() {
            copy_tree(&from, &to)?;
        } else if ft.is_file() || (ft.is_symlink() && from.is_file()) {
            fs::copy(&from, &to)?;
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn write(p: &Path, s: &str) {
        fs::create_dir_all(p.parent().unwrap()).unwrap();
        fs::write(p, s).unwrap();
    }

    #[test]
    fn copies_listed_and_referenced_dirs_only() {
        let t = tempfile::tempdir().unwrap();
        let src = t.path().join("plug");
        let out = t.path().join("out");
        write(&src.join("scripts/a.sh"), "a");
        write(&src.join("vendor/v/b.txt"), "b");
        write(&src.join("vendor/.git/config"), "x");
        write(&src.join("tools/x.sh"), "x");
        write(&src.join("agents/a.md"), "a");
        write(&src.join("commands/c.md"), "c");
        write(&src.join("hooks/hooks.json"), "{}");
        write(&src.join(".git/HEAD"), "h");
        write(
            &src.join("skills/s/SKILL.md"),
            "run ${CLAUDE_PLUGIN_ROOT}/tools/x.sh and ${CLAUDE_PLUGIN_ROOT}/agents/a.md and ${CLAUDE_PLUGIN_ROOT}/ghost/y",
        );
        let mut diags = Vec::new();
        copy_resources(&src, &out, &mut diags).unwrap();
        assert!(out.join("scripts/a.sh").is_file());
        assert!(out.join("vendor/v/b.txt").is_file());
        assert!(out.join("tools/x.sh").is_file());
        assert!(!out.join("vendor/.git").exists());
        for d in ["agents", "commands", "hooks", ".git"] {
            assert!(!out.join(d).exists(), "{d} copied");
        }
        assert_eq!(diags.len(), 1);
        assert!(diags[0].message.contains("ghost"));
    }

    #[test]
    fn hooks_json_references_count() {
        let t = tempfile::tempdir().unwrap();
        let src = t.path().join("p");
        let out = t.path().join("o");
        write(&src.join("bin/run"), "r");
        write(
            &src.join("hooks/hooks.json"),
            r#"{"command":"${CLAUDE_PLUGIN_ROOT}/bin/run"}"#,
        );
        copy_resources(&src, &out, &mut Vec::new()).unwrap();
        assert!(out.join("bin/run").is_file());
    }
}
