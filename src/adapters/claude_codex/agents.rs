//! Converts Claude `agents/*.md` into Codex custom-agent TOML files and
//! rewrites `subagent_type` references in skill text.

use std::fs;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result, anyhow};
use serde::Serialize;

use super::{Diagnostic, Severity};

#[derive(Serialize)]
struct CodexAgent<'a> {
    name: &'a str,
    description: &'a str,
    developer_instructions: &'a str,
}

/// One converted agent: output file name (`<codex name>.toml`), its source
/// agent name (the `<agent>` in `subagent_type: "<plugin>:<agent>"`), and contents.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct AgentOutput {
    pub file_name: String,
    pub source_name: String,
    pub toml: String,
}

/// Codex agent name for a Claude agent: `<agent>` when it already starts with
/// `<plugin>-`, otherwise `<plugin>-<agent>`.
pub fn codex_agent_name(plugin: &str, agent: &str) -> String {
    if agent.starts_with(&format!("{plugin}-")) {
        agent.to_string()
    } else {
        format!("{plugin}-{agent}")
    }
}

/// Convert every `*.md` in `agents_dir`. Returns outputs sorted by file name.
pub fn convert_agents(
    plugin: &str,
    agents_dir: &Path,
) -> Result<(Vec<AgentOutput>, Vec<Diagnostic>)> {
    let mut paths: Vec<PathBuf> = fs::read_dir(agents_dir)
        .with_context(|| format!("reading {}", agents_dir.display()))?
        .filter_map(|e| e.ok().map(|e| e.path()))
        .filter(|p| p.extension().is_some_and(|x| x == "md"))
        .collect();
    paths.sort();
    let mut outputs = Vec::new();
    let mut diags = Vec::new();
    for path in paths {
        let src =
            fs::read_to_string(&path).with_context(|| format!("reading {}", path.display()))?;
        let stem = path
            .file_stem()
            .and_then(|s| s.to_str())
            .unwrap_or_default();
        let (out, d) = convert_agent(plugin, &path, stem, &src)?;
        outputs.push(out);
        diags.extend(d);
    }
    Ok((outputs, diags))
}

/// Apply the Codex text transforms (plugin-root rewrite, subagent ref rewrite)
/// to each converted agent's `developer_instructions`.
pub fn apply_text_transforms(
    outputs: &mut [AgentOutput],
    plugin: &str,
    agent_names: &[&str],
) -> Result<()> {
    for out in outputs {
        let table: toml::Table =
            toml::from_str(&out.toml).with_context(|| format!("re-parsing {}", out.file_name))?;
        let field = |k: &str| table.get(k).and_then(|v| v.as_str()).unwrap_or_default();
        let body = rewrite_subagent_refs(
            &super::plugin_root::rewrite_agent(field("developer_instructions")),
            plugin,
            agent_names,
        );
        out.toml = toml::to_string(&CodexAgent {
            name: field("name"),
            description: field("description"),
            developer_instructions: &body,
        })?;
    }
    Ok(())
}

/// Convert one agent markdown source. `file` is used only for diagnostics.
pub fn convert_agent(
    plugin: &str,
    file: &Path,
    stem: &str,
    source: &str,
) -> Result<(AgentOutput, Vec<Diagnostic>)> {
    let (front, body) = split_frontmatter(source)
        .ok_or_else(|| anyhow!("{}: missing YAML frontmatter", file.display()))?;
    let map = parse_frontmatter(front);
    let get = |k: &str| map.get(k).map(String::as_str);
    let agent = get("name").unwrap_or(stem);
    let description = clean_description(get("description").unwrap_or_default());
    let name = codex_agent_name(plugin, agent);

    let dropped: Vec<&str> = ["model", "tools", "color"]
        .into_iter()
        .filter(|k| map.contains_key(*k))
        .collect();
    let mut diags = Vec::new();
    if !dropped.is_empty() {
        diags.push(Diagnostic {
            plugin: plugin.to_string(),
            file: file.to_path_buf(),
            severity: Severity::Info,
            message: format!("dropped Claude-only agent fields: {}", dropped.join(", ")),
            remedy: "none needed; Codex agents do not support these fields".to_string(),
        });
    }

    let toml = toml::to_string(&CodexAgent {
        name: &name,
        description: &description,
        developer_instructions: body,
    })?;
    Ok((
        AgentOutput {
            file_name: format!("{name}.toml"),
            source_name: agent.to_string(),
            toml,
        },
        diags,
    ))
}

/// Parse frontmatter into key -> string. Real-world agent files often hold
/// description text that is not valid YAML (unquoted `: ` inside), so fall
/// back to a lenient top-level `key:` line scan.
fn parse_frontmatter(front: &str) -> std::collections::BTreeMap<String, String> {
    use std::collections::BTreeMap;
    if let Ok(m) = serde_yaml::from_str::<BTreeMap<String, serde_yaml::Value>>(front) {
        return m
            .into_iter()
            .map(|(k, v)| {
                let s = match v {
                    serde_yaml::Value::String(s) => s,
                    other => serde_yaml::to_string(&other).unwrap_or_default(),
                };
                (k, s)
            })
            .collect();
    }
    let mut map: BTreeMap<String, String> = BTreeMap::new();
    let mut cur: Option<String> = None;
    for line in front.lines() {
        let key = line.split_once(':').and_then(|(k, v)| {
            let ok = !k.is_empty()
                && k.chars()
                    .all(|c| c.is_alphanumeric() || c == '_' || c == '-')
                && (v.is_empty() || v.starts_with(' '));
            ok.then(|| (k.to_string(), v.trim().to_string()))
        });
        match key {
            Some((k, v)) => {
                map.insert(k.clone(), v);
                cur = Some(k);
            }
            None => {
                if let Some(v) = cur.as_ref().and_then(|k| map.get_mut(k)) {
                    v.push('\n');
                    v.push_str(line);
                }
            }
        }
    }
    map
}

fn split_frontmatter(source: &str) -> Option<(&str, &str)> {
    let rest = source.strip_prefix("---\n")?;
    let end = rest.find("\n---")?;
    let front = &rest[..end];
    let after = &rest[end + 4..];
    let body = after.strip_prefix('\n').unwrap_or(after);
    let body = body.strip_prefix('\n').unwrap_or(body);
    Some((front, body))
}

/// Strip `<example>...</example>` blocks (which contain `<commentary>`), drop
/// a dangling `Examples:` label, and collapse whitespace.
fn clean_description(desc: &str) -> String {
    let mut out = String::new();
    let mut rest = desc;
    while let Some(start) = rest.find("<example>") {
        out.push_str(&rest[..start]);
        match rest[start..].find("</example>") {
            Some(end) => rest = &rest[start + end + "</example>".len()..],
            None => {
                rest = "";
                break;
            }
        }
    }
    out.push_str(rest);
    let collapsed = out.split_whitespace().collect::<Vec<_>>().join(" ");
    collapsed
        .strip_suffix("Examples:")
        .map(|s| s.trim_end().to_string())
        .unwrap_or(collapsed)
}

/// Rewrite `subagent_type: "<plugin>:<agent>"` (double-, single-quoted or
/// unquoted) to `agent_type: "<codex agent name>"` for known agents.
/// `agent_names` are source agent names.
pub fn rewrite_subagent_refs(markdown: &str, plugin: &str, agent_names: &[&str]) -> String {
    const KEY: &str = "subagent_type";
    let mut out = String::with_capacity(markdown.len());
    let mut rest = markdown;
    while let Some(i) = rest.find(KEY) {
        out.push_str(&rest[..i]);
        let after = &rest[i + KEY.len()..];
        match match_value(after, plugin, agent_names) {
            Some((agent, consumed)) => {
                out.push_str(&format!(
                    "agent_type: \"{}\"",
                    codex_agent_name(plugin, agent)
                ));
                rest = &after[consumed..];
            }
            None => {
                out.push_str(KEY);
                rest = after;
            }
        }
    }
    out.push_str(rest);
    out
}

/// After the key: `\s*:\s*` then optional quote, `plugin:agent`, matching quote.
fn match_value<'a>(s: &str, plugin: &str, names: &[&'a str]) -> Option<(&'a str, usize)> {
    let t = s.trim_start_matches([' ', '\t']);
    let t = t.strip_prefix(':')?;
    let t = t.trim_start_matches([' ', '\t']);
    let mut consumed = s.len() - t.len();
    let (quote, t) = match t.chars().next()? {
        q @ ('"' | '\'') => (Some(q), &t[1..]),
        _ => (None, t),
    };
    if quote.is_some() {
        consumed += 1;
    }
    let t = t.strip_prefix(plugin)?.strip_prefix(':')?;
    consumed += plugin.len() + 1;
    // Longest matching agent name wins.
    let agent = names
        .iter()
        .copied()
        .filter(|n| t.starts_with(n))
        .max_by_key(|n| n.len())?;
    let tail = &t[agent.len()..];
    consumed += agent.len();
    match quote {
        Some(q) => {
            tail.strip_prefix(q)?;
            consumed += 1;
        }
        None => {
            if tail
                .chars()
                .next()
                .is_some_and(|c| c.is_alphanumeric() || c == '-' || c == '_')
            {
                return None;
            }
        }
    }
    Some((agent, consumed))
}

#[cfg(test)]
mod tests {
    use super::*;

    const ORCH: &str =
        include_str!("../../../tests/fixtures/claude_codex/pool-party-orchestrator.md");

    #[test]
    fn converts_orchestrator_fixture() {
        let (out, diags) = convert_agent(
            "pool-party",
            Path::new("agents/orchestrator.md"),
            "orchestrator",
            ORCH,
        )
        .unwrap();
        assert_eq!(out.file_name, "pool-party-orchestrator.toml");
        let v: toml::Table = toml::from_str(&out.toml).unwrap();
        assert_eq!(v["name"].as_str().unwrap(), "pool-party-orchestrator");
        let d = v["description"].as_str().unwrap();
        assert!(!d.contains("<example>") && !d.contains("<commentary>"));
        assert!(d.starts_with("Use this agent when pool-party needs"));
        assert!(!d.contains('\n') && !d.ends_with("Examples:"));
        let (_, body) = split_frontmatter(ORCH).unwrap();
        assert_eq!(v["developer_instructions"].as_str().unwrap(), body);
        assert!(body.starts_with("You are the Pool Party Orchestrator"));
        assert_eq!(diags.len(), 1);
        assert_eq!(diags[0].severity, Severity::Info);
        assert!(diags[0].message.contains("model, tools, color"));
    }

    #[test]
    fn transforms_apply_to_agent_instructions() {
        let src = "---\nname: a\ndescription: d\n---\nRun ${CLAUDE_PLUGIN_ROOT}/scripts/x.sh\nsubagent_type: \"p:worker\"\n";
        let (out, _) = convert_agent("p", Path::new("a.md"), "a", src).unwrap();
        let mut outs = vec![out];
        apply_text_transforms(&mut outs, "p", &["worker"]).unwrap();
        let v: toml::Table = toml::from_str(&outs[0].toml).unwrap();
        let di = v["developer_instructions"].as_str().unwrap();
        assert!(di.contains("<plugin-root>/scripts/x.sh"));
        assert!(di.contains("agent_type: \"p-worker\""));
        assert!(!di.contains("CLAUDE_PLUGIN_ROOT") && !di.contains("subagent_type"));
        assert!(di.contains("contains the agents/ folder"));
        assert_eq!(v["name"].as_str().unwrap(), "p-a");
    }

    #[test]
    fn does_not_double_prefix_agent_names() {
        let src = "---\nname: brandy-architect\ndescription: d\n---\nbody\n";
        let (out, _) = convert_agent("brandy", Path::new("a.md"), "brandy-architect", src).unwrap();
        assert_eq!(out.file_name, "brandy-architect.toml");
        let v: toml::Table = toml::from_str(&out.toml).unwrap();
        assert_eq!(v["name"].as_str().unwrap(), "brandy-architect");
    }

    #[test]
    fn prefixes_agent_names_without_plugin_prefix() {
        let src = "---\nname: worker\ndescription: d\n---\nbody\n";
        let (out, _) = convert_agent("p", Path::new("a.md"), "worker", src).unwrap();
        assert_eq!(out.file_name, "p-worker.toml");
        let v: toml::Table = toml::from_str(&out.toml).unwrap();
        assert_eq!(v["name"].as_str().unwrap(), "p-worker");
    }

    #[test]
    fn rewrites_refs_to_undoubled_agent_names() {
        let md = "subagent_type: \"brandy:brandy-architect\"";
        let out = rewrite_subagent_refs(md, "brandy", &["brandy-architect"]);
        assert_eq!(out, "agent_type: \"brandy-architect\"");
    }

    #[test]
    fn no_diagnostic_when_nothing_dropped() {
        let src = "---\nname: a\ndescription: d\n---\nbody\n";
        let (_, diags) = convert_agent("p", Path::new("a.md"), "a", src).unwrap();
        assert!(diags.is_empty());
    }

    #[test]
    fn rewrites_three_quoting_forms() {
        let md = "a subagent_type: \"pp:task-executor\"\nb subagent_type: 'pp:task-executor'\nc subagent_type: pp:task-executor\n";
        let out = rewrite_subagent_refs(md, "pp", &["task-executor"]);
        assert_eq!(out.matches("agent_type: \"pp-task-executor\"").count(), 3);
        assert!(!out.contains("subagent_type"));
    }

    #[test]
    fn leaves_unknown_refs_alone() {
        let md = "subagent_type: \"other:x\" subagent_type: \"pp:nope\"";
        assert_eq!(rewrite_subagent_refs(md, "pp", &["task-executor"]), md);
    }
}
