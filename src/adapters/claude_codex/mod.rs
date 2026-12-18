use std::path::PathBuf;

pub mod agents;
pub mod claude_only;
pub mod commands;
pub mod hooks;
pub mod overrides;
pub mod plugin_root;
pub mod resources;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Severity {
    Error,
    Info,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Diagnostic {
    pub plugin: String,
    pub file: PathBuf,
    pub severity: Severity,
    pub message: String,
    pub remedy: String,
}

use std::fs;
use std::path::Path;

use anyhow::{Context, Result};
use serde_json::{Map, Value};

const MANIFEST: &str = ".codex-plugin/plugin.json";
const HOOKS_OVERRIDE: &str = "overrides/codex/hooks/hooks.json";

/// Render one Claude plugin at `plugin_dir` into a Codex plugin at `out`.
///
/// Steps run in spec order: copy skills, copy resources, convert commands,
/// rewrite `${CLAUDE_PLUGIN_ROOT}` and `subagent_type` refs in every `.md`,
/// write agent TOMLs, translate hooks into `.codex-plugin/plugin.json`, scan
/// for Claude-only tools, then apply `overrides/codex/`. Returned diagnostics
/// carry `plugin_name` and a `file` relative to the plugin (or output) root.
pub fn render(plugin_dir: &Path, out: &Path, plugin_name: &str) -> Result<Vec<Diagnostic>> {
    let mut diags = Vec::new();

    let skills_out = out.join("skills");
    let skills_src = plugin_dir.join("skills");
    if skills_src.is_dir() {
        copy_tree(&skills_src, &skills_out)?;
    }
    fs::create_dir_all(&skills_out)?;

    resources::copy_resources(plugin_dir, out, &mut diags)?;
    commands::convert(&plugin_dir.join("commands"), &skills_out, &mut diags)?;

    let agents_dir = plugin_dir.join("agents");
    let mut agent_outputs = if agents_dir.is_dir() {
        let (outputs, d) = agents::convert_agents(plugin_name, &agents_dir)?;
        diags.extend(d);
        outputs
    } else {
        Vec::new()
    };
    let prefix = format!("{plugin_name}-");
    let agent_names: Vec<String> = agent_outputs
        .iter()
        .filter_map(|a| Some(a.file_name.strip_prefix(&prefix)?.strip_suffix(".toml")?.to_string()))
        .collect();
    let agent_names: Vec<&str> = agent_names.iter().map(String::as_str).collect();
    agents::apply_text_transforms(&mut agent_outputs, plugin_name, &agent_names)?;

    let mut md_files = Vec::new();
    collect_md(out, &mut md_files)?;
    for file in md_files {
        let text =
            fs::read_to_string(&file).with_context(|| format!("reading {}", file.display()))?;
        let depth = file
            .strip_prefix(out)
            .map(|r| r.components().count().saturating_sub(1))
            .unwrap_or(0);
        let rewritten = agents::rewrite_subagent_refs(
            &plugin_root::rewrite(&text, depth),
            plugin_name,
            &agent_names,
        );
        if rewritten != text {
            fs::write(&file, rewritten).with_context(|| format!("writing {}", file.display()))?;
        }
    }

    if !agent_outputs.is_empty() {
        let dir = out.join("agents");
        fs::create_dir_all(&dir)?;
        for agent in &agent_outputs {
            fs::write(dir.join(&agent.file_name), &agent.toml)
                .with_context(|| format!("writing agent {}", agent.file_name))?;
        }
    }

    let mut manifest = Map::new();
    manifest.insert("name".into(), Value::String(plugin_name.to_string()));
    let claude_manifest = plugin_dir.join(".claude-plugin/plugin.json");
    if let Ok(text) = fs::read_to_string(&claude_manifest) {
        let claude: Value = serde_json::from_str(&text)
            .with_context(|| format!("parsing {}", claude_manifest.display()))?;
        for key in ["version", "description"] {
            if let Some(v) = claude.get(key) {
                manifest.insert(key.into(), v.clone());
            }
        }
    }
    manifest.insert("skills".into(), Value::String("./skills".into()));
    if let Some(hooks) = codex_hooks(plugin_dir, plugin_name, &mut diags)? {
        manifest.insert("hooks".into(), hooks);
    }
    let manifest_path = out.join(MANIFEST);
    fs::create_dir_all(manifest_path.parent().expect("has parent"))?;
    fs::write(
        &manifest_path,
        serde_json::to_string_pretty(&Value::Object(manifest))?,
    )?;

    claude_only::scan(out, plugin_name, &mut diags)?;

    // Normalize every diagnostic to one plugin name and a root-relative file so
    // overrides::apply can match overridden files.
    for d in &mut diags {
        d.plugin = plugin_name.to_string();
        let rel = d
            .file
            .strip_prefix(out)
            .or_else(|_| d.file.strip_prefix(plugin_dir))
            .map(Path::to_path_buf)
            .ok();
        if let Some(rel) = rel {
            d.file = rel;
        }
    }
    overrides::apply(plugin_dir, out, &mut diags)?;
    Ok(diags)
}

/// The Codex manifest `hooks` value: the override's `hooks` object verbatim
/// when `overrides/codex/hooks/hooks.json` exists (empty file = no hooks),
/// otherwise the translated `hooks/hooks.json`. `None` when there are no hooks.
fn codex_hooks(
    plugin_dir: &Path,
    plugin: &str,
    diags: &mut Vec<Diagnostic>,
) -> Result<Option<Value>> {
    let override_path = plugin_dir.join(HOOKS_OVERRIDE);
    let (path, translate) = if override_path.is_file() {
        (override_path, false)
    } else {
        (plugin_dir.join("hooks/hooks.json"), true)
    };
    let Ok(text) = fs::read_to_string(&path) else {
        return Ok(None);
    };
    if text.trim().is_empty() {
        return Ok(None);
    }
    let parsed: Value =
        serde_json::from_str(&text).with_context(|| format!("parsing {}", path.display()))?;
    let doc = if translate {
        hooks::translate(&parsed, plugin, Path::new("hooks/hooks.json"), diags)
            .with_context(|| format!("translating {}", path.display()))?
    } else {
        parsed
    };
    Ok(doc
        .get("hooks")
        .filter(|h| h.as_object().is_some_and(|m| !m.is_empty()))
        .cloned())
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
        } else if ft.is_file() && p.extension().is_some_and(|x| x == "md") {
            acc.push(p);
        }
    }
    Ok(())
}

fn copy_tree(src: &Path, dst: &Path) -> Result<()> {
    fs::create_dir_all(dst)?;
    for entry in fs::read_dir(src).with_context(|| format!("reading {}", src.display()))? {
        let entry = entry?;
        if entry.file_name() == ".git" {
            continue;
        }
        let (from, to) = (entry.path(), dst.join(entry.file_name()));
        let ft = entry.file_type()?;
        if ft.is_dir() {
            copy_tree(&from, &to)?;
        } else if ft.is_file() {
            fs::copy(&from, &to).with_context(|| format!("copying {}", from.display()))?;
        }
    }
    Ok(())
}
