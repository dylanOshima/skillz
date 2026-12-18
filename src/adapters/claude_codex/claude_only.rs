//! Flags Claude-only tool names and commands left in converted Codex markdown.

use std::fs;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result};

use super::{Diagnostic, Severity};

/// Claude-only tokens with no Codex equivalent. Matched on word boundaries.
const TOKENS: &[&str] = &[
    "AskUserQuestion",
    "CronCreate",
    "CronDelete",
    "ScheduleWakeup",
    "claude -p",
    "claude --resume",
];

/// Scan every `.md` file under `out_dir` for Claude-only tokens, emitting one
/// Error diagnostic per (file, line, token) unless the file is overridden.
pub fn scan(out_dir: &Path, plugin: &str, diags: &mut Vec<Diagnostic>) -> Result<()> {
    let mut files = Vec::new();
    collect_md(out_dir, &mut files)?;
    for file in files {
        let raw =
            fs::read_to_string(&file).with_context(|| format!("reading {}", file.display()))?;
        // Agent TOMLs escape newlines; scan the decoded instructions instead.
        let text = if file.extension().is_some_and(|x| x == "toml") {
            toml::from_str::<toml::Table>(&raw)
                .ok()
                .and_then(|t| {
                    t.get("developer_instructions")?
                        .as_str()
                        .map(str::to_string)
                })
                .unwrap_or(raw)
        } else {
            raw
        };
        let rel = file.strip_prefix(out_dir).unwrap_or(&file);
        for (idx, line) in text.lines().enumerate() {
            for token in TOKENS {
                if contains_word(line, token) {
                    diags.push(Diagnostic {
                        plugin: plugin.to_string(),
                        file: file.clone(),
                        severity: Severity::Error,
                        message: format!(
                            "Claude-only `{token}` on line {} has no Codex equivalent",
                            idx + 1
                        ),
                        remedy: format!("create overrides/codex/{}", rel.display()),
                    });
                }
            }
        }
    }
    Ok(())
}

fn collect_md(dir: &Path, acc: &mut Vec<PathBuf>) -> Result<()> {
    let mut entries: Vec<_> = fs::read_dir(dir)
        .with_context(|| format!("reading dir {}", dir.display()))?
        .collect::<std::io::Result<_>>()?;
    entries.sort_by_key(|e| e.file_name());
    for e in entries {
        let p = e.path();
        let ft = e.file_type()?;
        if ft.is_dir() {
            collect_md(&p, acc)?;
        } else if ft.is_file()
            && p.extension().is_some_and(|x| {
                x == "md" || (x == "toml" && p.parent().is_some_and(|d| d.ends_with("agents")))
            })
        {
            acc.push(p);
        }
    }
    Ok(())
}

fn is_ident(c: char) -> bool {
    c.is_ascii_alphanumeric() || c == '_'
}

/// True if `token` occurs in `line` with no identifier character on either side.
fn contains_word(line: &str, token: &str) -> bool {
    let mut from = 0;
    while let Some(i) = line[from..].find(token) {
        let start = from + i;
        let end = start + token.len();
        let before_ok = line[..start]
            .chars()
            .next_back()
            .is_none_or(|c| !is_ident(c));
        let after_ok = line[end..].chars().next().is_none_or(|c| !is_ident(c));
        if before_ok && after_ok {
            return true;
        }
        from = end;
    }
    false
}

#[cfg(test)]
mod tests {
    use super::*;

    fn write(p: &Path, s: &str) {
        fs::create_dir_all(p.parent().unwrap()).unwrap();
        fs::write(p, s).unwrap();
    }

    #[test]
    fn flags_tokens_with_line_numbers_and_ignores_substrings() {
        let t = tempfile::tempdir().unwrap();
        let out = t.path().join("out");
        write(
            &out.join("skills/s/SKILL.md"),
            "# Skill\n\
             \n\
             Call AskUserQuestion to pick one.\n\
             Use MyAskUserQuestionHelper here.\n\
             See claude-plugin docs.\n\
             Also AskUserQuestion twice: AskUserQuestion.\n\
             Run `claude -p` in CI.\n\
             claude -pretty is fine.\n",
        );
        let mut diags = Vec::new();
        scan(&out, "demo", &mut diags).unwrap();
        let lines: Vec<(usize, &str)> = diags
            .iter()
            .map(|d| {
                let n: usize = d
                    .message
                    .split("line ")
                    .nth(1)
                    .unwrap()
                    .split(' ')
                    .next()
                    .unwrap()
                    .parse()
                    .unwrap();
                (n, d.remedy.as_str())
            })
            .collect();
        assert_eq!(lines.len(), 3, "{diags:?}");
        assert_eq!(lines[0].0, 3);
        assert_eq!(lines[1].0, 6);
        assert_eq!(lines[2].0, 7);
        assert!(diags.iter().all(|d| d.severity == Severity::Error));
        assert_eq!(lines[0].1, "create overrides/codex/skills/s/SKILL.md");
    }

    #[test]
    fn scans_agent_toml_instructions() {
        let t = tempfile::tempdir().unwrap();
        let out = t.path().join("out");
        let body = toml::to_string(&toml::toml! {
            developer_instructions = "plain\nCall AskUserQuestion now\n"
        })
        .unwrap();
        write(&out.join("agents/p-a.toml"), &body);
        let mut diags = Vec::new();
        scan(&out, "p", &mut diags).unwrap();
        assert_eq!(diags.len(), 1, "{diags:?}");
        assert_eq!(diags[0].severity, Severity::Error);
        assert!(diags[0].message.contains("line 2"));
    }

    #[test]
    fn fixture_with_two_tokens_yields_two_errors() {
        let t = tempfile::tempdir().unwrap();
        let out = t.path().join("out");
        let mut body = String::new();
        for i in 1..=8 {
            match i {
                3 => body.push_str("AskUserQuestion\n"),
                7 => body.push_str("claude -p 'x'\n"),
                _ => body.push_str("plain\n"),
            }
        }
        write(&out.join("a.md"), &body);
        write(
            &out.join("b.md"),
            "MyAskUserQuestionHelper\nclaude-plugin\n",
        );
        let mut diags = Vec::new();
        scan(&out, "demo", &mut diags).unwrap();
        assert_eq!(diags.len(), 2);
        assert!(diags[0].message.contains("line 3"));
        assert!(diags[1].message.contains("line 7"));
    }
}
