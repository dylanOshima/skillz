//! Converts Claude plugin `commands/<name>.md` files into Codex skills.

use std::fs;
use std::path::Path;

use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};

use super::{Diagnostic, Severity};

#[derive(Deserialize, Default)]
struct CommandFrontmatter {
    description: Option<String>,
}

#[derive(Serialize)]
struct SkillFrontmatter<'a> {
    name: &'a str,
    description: &'a str,
}

/// Converts each `commands/<name>.md` into `skills_out/<name>/SKILL.md`.
///
/// A command whose `skills_out/<name>` already exists is dropped with an Info
/// diagnostic, since the existing skill takes precedence.
pub fn convert(commands_dir: &Path, skills_out: &Path, diags: &mut Vec<Diagnostic>) -> Result<()> {
    let plugin = commands_dir
        .parent()
        .and_then(|p| p.file_name())
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_default();

    let Ok(rd) = fs::read_dir(commands_dir) else {
        return Ok(());
    };
    let mut entries: Vec<_> = rd.flatten().collect();
    entries.sort_by_key(|e| e.file_name());

    for entry in entries {
        let path = entry.path();
        let is_md_file = entry.file_type().is_ok_and(|t| t.is_file())
            && path.extension().is_some_and(|x| x == "md");
        if !is_md_file {
            continue;
        }
        let Some(name) = path.file_stem().map(|s| s.to_string_lossy().into_owned()) else {
            continue;
        };

        let skill_dir = skills_out.join(&name);
        if skill_dir.exists() {
            diags.push(Diagnostic {
                plugin: plugin.clone(),
                file: path.clone(),
                severity: Severity::Info,
                message: format!("dropped command {name}: skill of same name exists"),
                remedy: format!("rename the command or remove skills/{name}/ to keep the command"),
            });
            continue;
        }

        let text = fs::read_to_string(&path)
            .with_context(|| format!("reading command {}", path.display()))?;
        let (fm_text, body) = split_frontmatter(&text);
        let fm: CommandFrontmatter = serde_yaml::from_str(fm_text)
            .with_context(|| format!("parsing frontmatter of {}", path.display()))?;
        let description = fm
            .description
            .filter(|d| !d.trim().is_empty())
            .unwrap_or_else(|| name.clone());

        let skill = render_skill(&name, &description, body);
        fs::create_dir_all(&skill_dir)
            .with_context(|| format!("creating {}", skill_dir.display()))?;
        fs::write(skill_dir.join("SKILL.md"), skill)
            .with_context(|| format!("writing skill for command {name}"))?;
    }
    Ok(())
}

fn render_skill(name: &str, description: &str, body: &str) -> String {
    let fm = serde_yaml::to_string(&SkillFrontmatter { name, description })
        .expect("string-only frontmatter always serializes");
    let body = body
        .trim_start()
        .replace("$ARGUMENTS", "the user's request");
    format!("---\n{fm}---\n\n{body}")
}

/// Returns `(frontmatter, body)`. Text without a closed `---` fence has empty
/// frontmatter and is treated entirely as body.
fn split_frontmatter(text: &str) -> (&str, &str) {
    let Some(rest) = text
        .strip_prefix("---\n")
        .or_else(|| text.strip_prefix("---\r\n"))
    else {
        return ("", text);
    };
    let mut offset = 0;
    for line in rest.split_inclusive('\n') {
        if line.trim_end() == "---" {
            return (&rest[..offset], &rest[offset + line.len()..]);
        }
        offset += line.len();
    }
    ("", text)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::adapters::claude_codex::Severity;
    use std::fs;

    fn write(p: &Path, s: &str) {
        fs::create_dir_all(p.parent().unwrap()).unwrap();
        fs::write(p, s).unwrap();
    }

    /// Splits a generated SKILL.md into its parsed frontmatter and body.
    fn parse_skill(text: &str) -> (serde_yaml::Value, String) {
        let rest = text
            .strip_prefix("---\n")
            .expect("SKILL.md must open with a frontmatter fence");
        let end = rest
            .find("\n---")
            .expect("SKILL.md frontmatter must be closed");
        let fm: serde_yaml::Value = serde_yaml::from_str(&rest[..end]).expect("valid YAML");
        (fm, rest[end + 4..].to_string())
    }

    #[test]
    fn command_without_matching_skill_becomes_skill() {
        let t = tempfile::tempdir().unwrap();
        let commands = t.path().join("plug/commands");
        let skills = t.path().join("out/skills");
        write(
            &commands.join("chronos.md"),
            "---\ndescription: Schedule cron jobs\nargument-hint: \"<job>\"\n---\n\nSchedule $ARGUMENTS now.\n",
        );
        let mut diags = Vec::new();
        convert(&commands, &skills, &mut diags).unwrap();

        assert!(diags.is_empty(), "unexpected diagnostics: {diags:?}");
        let text = fs::read_to_string(skills.join("chronos/SKILL.md")).unwrap();
        let (fm, body) = parse_skill(&text);
        assert_eq!(fm["name"].as_str(), Some("chronos"));
        assert_eq!(fm["description"].as_str(), Some("Schedule cron jobs"));
        assert!(
            !body.contains("$ARGUMENTS"),
            "placeholder left in body: {body}"
        );
        assert!(
            body.contains("Schedule the user's request now."),
            "body: {body}"
        );
        assert!(
            !body.contains("argument-hint"),
            "command frontmatter leaked: {body}"
        );
    }

    #[test]
    fn command_shadowed_by_existing_skill_is_skipped_with_info() {
        let t = tempfile::tempdir().unwrap();
        let commands = t.path().join("plug/commands");
        let skills = t.path().join("out/skills");
        write(
            &commands.join("dup.md"),
            "---\ndescription: from command\n---\nbody\n",
        );
        write(&skills.join("dup/SKILL.md"), "existing skill");
        let mut diags = Vec::new();
        convert(&commands, &skills, &mut diags).unwrap();

        assert_eq!(
            fs::read_to_string(skills.join("dup/SKILL.md")).unwrap(),
            "existing skill",
            "existing skill must not be overwritten"
        );
        assert_eq!(diags.len(), 1, "diagnostics: {diags:?}");
        assert_eq!(diags[0].severity, Severity::Info);
        assert_eq!(
            diags[0].message,
            "dropped command dup: skill of same name exists"
        );
    }
}
