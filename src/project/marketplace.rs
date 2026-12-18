//! Marketplace mode (spec §3): build every catalog entry as one plugin per
//! target, write per-target root catalogs, collect Codex agents and record
//! `per_plugin` report entries.

use super::*;

/// Report v2 `per_plugin[]` entry (spec §3).
#[derive(Serialize)]
pub(super) struct PluginReport {
    name: String,
    targets: BTreeMap<&'static str, PluginTargetReport>,
}

#[derive(Serialize)]
struct PluginTargetReport {
    status: &'static str,
    #[serde(skip_serializing_if = "Option::is_none")]
    reason: Option<String>,
    diagnostics: Vec<String>,
}

pub(super) struct MarketplaceBuild {
    pub(super) per_plugin: Vec<PluginReport>,
    pub(super) per_target: Vec<TargetReport>,
    /// Set when the `error` policy must fail the build; names every failed plugin.
    pub(super) failure: Option<String>,
}

/// One catalog entry resolved against its source plugin manifest.
struct Entry {
    name: String,
    raw: serde_json::Value,
    source: Result<PathBuf, String>,
    description: String,
    version: Option<serde_json::Value>,
}

/// Directory names never copied into a generated Claude plugin.
const CLAUDE_IGNORED: [&str; 4] = [".git", "overrides", ".skillz", "node_modules"];

pub(super) fn build(
    cwd: &Path,
    config: &Config,
    m: &Marketplace,
    output: &Path,
) -> Result<MarketplaceBuild> {
    if config.source != Harness::Claude {
        bail!("marketplace mode requires source: claude");
    }
    if config.targets.contains(&Harness::Opencode) {
        bail!("marketplace mode does not support the opencode target");
    }
    let catalog_path = cwd.join(&m.catalog);
    let catalog: serde_json::Value = serde_json::from_str(
        &fs::read_to_string(&catalog_path)
            .with_context(|| format!("read {}", catalog_path.display()))?,
    )
    .with_context(|| format!("parse {}", catalog_path.display()))?;
    let entries = catalog["plugins"]
        .as_array()
        .with_context(|| format!("{} has no plugins[] array", catalog_path.display()))?
        .iter()
        .map(|raw| resolve_entry(cwd, &catalog, raw))
        .collect::<Result<Vec<_>>>()?;
    let policy = config.policy.unsupported.as_str();
    let mut per_plugin = Vec::new();
    let mut claude_entries = Vec::new();
    let mut codex_entries = Vec::new();
    let mut failures = Vec::new();
    for entry in &entries {
        let over = m.plugins.get(&entry.name);
        let mut targets = BTreeMap::new();
        for &target in &config.targets {
            let excluded = over.is_some_and(|o| o.exclude_targets.contains(&target));
            let result = if excluded {
                PluginTargetReport {
                    status: "excluded",
                    reason: over.and_then(|o| o.reason.clone()),
                    diagnostics: Vec::new(),
                }
            } else {
                let dir = output.join(target.as_str()).join(&entry.name);
                let result = build_plugin(entry, target, policy, &dir);
                let report = match result {
                    Ok(record) if policy == "error" && record.compatibility == "degraded" => {
                        PluginTargetReport {
                            status: "failed",
                            reason: Some(format!(
                                "unsupported features: {}",
                                record.degraded_features.join(", ")
                            )),
                            diagnostics: record.diagnostics,
                        }
                    }
                    Ok(record) => {
                        let catalog_entry = match target {
                            Harness::Claude => claude_entry(entry, &record, policy),
                            _ => codex_entry(entry, &record, policy),
                        };
                        match target {
                            Harness::Claude => claude_entries.push(catalog_entry),
                            _ => codex_entries.push(catalog_entry),
                        }
                        PluginTargetReport {
                            status: "built",
                            reason: None,
                            diagnostics: record.diagnostics,
                        }
                    }
                    Err(e) => PluginTargetReport {
                        status: "failed",
                        reason: Some(format!("{e:#}")),
                        diagnostics: Vec::new(),
                    },
                };
                if report.status == "failed" {
                    if dir.exists() {
                        fs::remove_dir_all(&dir)
                            .with_context(|| format!("clear {}", dir.display()))?;
                    }
                    let errors: Vec<_> = report
                        .diagnostics
                        .iter()
                        .filter(|d| d.starts_with("error:"))
                        .map(String::as_str)
                        .collect();
                    let detail = if errors.is_empty() {
                        report.reason.clone().unwrap_or_default()
                    } else {
                        errors.join("; ")
                    };
                    failures.push(format!("{} ({}): {detail}", entry.name, target.as_str()));
                }
                report
            };
            targets.insert(target.as_str(), result);
        }
        per_plugin.push(PluginReport {
            name: entry.name.clone(),
            targets,
        });
    }
    write_catalogs(config, m, &catalog, output, claude_entries, codex_entries)?;
    if config.targets.contains(&Harness::Codex) {
        collect_codex_agents(output)?;
    }
    let per_target = config
        .targets
        .iter()
        .map(|&t| aggregate_target(t, &per_plugin))
        .collect();
    let failure = (policy == "error" && !failures.is_empty()).then(|| {
        format!(
            "marketplace build failed for {} plugin target(s): {}",
            failures.len(),
            failures.join(" | ")
        )
    });
    Ok(MarketplaceBuild {
        per_plugin,
        per_target,
        failure,
    })
}

fn resolve_entry(
    cwd: &Path,
    catalog: &serde_json::Value,
    raw: &serde_json::Value,
) -> Result<Entry> {
    let name = raw["name"]
        .as_str()
        .context("marketplace catalog entry is missing a name")?
        .to_string();
    validate_name(&name).with_context(|| format!("catalog plugin `{name}`"))?;
    let source = match raw["source"].as_str() {
        Some(s) => {
            // Claude resolves bare names against metadata.pluginRoot.
            let root = catalog["metadata"]["pluginRoot"]
                .as_str()
                .filter(|_| !(s.starts_with("./") || s.starts_with("../") || s.starts_with('/')));
            let rel = root.map_or_else(|| PathBuf::from(s), |r| Path::new(r).join(s));
            let dir = cwd.join(rel);
            if dir.is_dir() {
                Ok(dir)
            } else {
                Err(format!("plugin source not found: {}", dir.display()))
            }
        }
        None => Err(format!(
            "unsupported plugin source {}; only local path sources can be built",
            raw["source"]
        )),
    };
    let manifest = source
        .as_ref()
        .ok()
        .and_then(|dir| fs::read_to_string(dir.join(".claude-plugin/plugin.json")).ok())
        .map(|text| serde_json::from_str::<serde_json::Value>(&text))
        .transpose()
        .with_context(|| format!("parse {name}/.claude-plugin/plugin.json"))?
        .unwrap_or(serde_json::Value::Null);
    let description = manifest["description"]
        .as_str()
        .or_else(|| raw["description"].as_str())
        .unwrap_or_default()
        .to_string();
    let version = manifest
        .get("version")
        .or_else(|| raw.get("version"))
        .cloned();
    Ok(Entry {
        name,
        raw: raw.clone(),
        source,
        description,
        version,
    })
}

fn build_plugin(entry: &Entry, target: Harness, policy: &str, dir: &Path) -> Result<TargetReport> {
    let source = entry.source.as_ref().map_err(|e| anyhow::anyhow!("{e}"))?;
    match target {
        Harness::Claude => {
            let ignored = CLAUDE_IGNORED.iter().map(|s| s.to_string()).collect();
            copy_dir(source, dir, &ignored)?;
            Ok(portable_target(Harness::Claude))
        }
        Harness::Codex => {
            render_claude_codex(&entry.name, &entry.description, policy, source, None, dir)
        }
        Harness::Opencode => bail!("opencode is not supported in marketplace mode"),
    }
}

fn description_for(entry: &Entry, record: &TargetReport, policy: &str) -> Option<String> {
    suffixed_description(&entry.description, record, policy)
}

fn claude_entry(entry: &Entry, record: &TargetReport, policy: &str) -> serde_json::Value {
    let mut value = entry.raw.clone();
    value["source"] = serde_json::json!(format!("./claude/{}", entry.name));
    let description =
        description_for(entry, record, policy).unwrap_or_else(|| entry.description.clone());
    if !description.is_empty() {
        value["description"] = serde_json::json!(description);
    }
    if let Some(version) = &entry.version {
        value["version"] = version.clone();
    }
    value
}

fn codex_entry(entry: &Entry, record: &TargetReport, policy: &str) -> serde_json::Value {
    let mut value = serde_json::json!({
        "name": entry.name,
        "source": {"source": "local", "path": format!("./codex/{}", entry.name)},
    });
    if let Some(description) = description_for(entry, record, policy) {
        value["description"] = serde_json::json!(description);
    }
    value
}

fn write_catalogs(
    config: &Config,
    m: &Marketplace,
    source: &serde_json::Value,
    output: &Path,
    claude: Vec<serde_json::Value>,
    codex: Vec<serde_json::Value>,
) -> Result<()> {
    if config.targets.contains(&Harness::Claude) {
        let mut catalog = serde_json::json!({
            "name": m.name,
            "owner": source.get("owner").cloned().unwrap_or(serde_json::json!({"name": "Skillz"})),
        });
        if let Some(description) = source.get("description") {
            catalog["description"] = description.clone();
        }
        catalog["plugins"] = serde_json::Value::Array(claude);
        fs::create_dir_all(output.join(".claude-plugin"))?;
        fs::write(
            output.join(".claude-plugin/marketplace.json"),
            serde_json::to_string_pretty(&catalog)?,
        )?;
    }
    if config.targets.contains(&Harness::Codex) {
        let catalog = serde_json::json!({"name": m.name, "plugins": codex});
        fs::create_dir_all(output.join(".agents/plugins"))?;
        fs::write(
            output.join(".agents/plugins/marketplace.json"),
            serde_json::to_string_pretty(&catalog)?,
        )?;
    }
    Ok(())
}

/// Copy every built Codex plugin's `agents/*.toml` into root `codex-agents/`
/// for the installer (spec §3).
fn collect_codex_agents(output: &Path) -> Result<()> {
    let codex = output.join("codex");
    if !codex.is_dir() {
        return Ok(());
    }
    let mut plugins: Vec<_> = fs::read_dir(&codex)?
        .collect::<std::io::Result<Vec<_>>>()?
        .into_iter()
        .map(|e| e.path())
        .collect();
    plugins.sort();
    for plugin in plugins {
        let agents = plugin.join("agents");
        if !agents.is_dir() {
            continue;
        }
        for file in fs::read_dir(&agents)? {
            let path = file?.path();
            if path.is_file() && path.extension().is_some_and(|x| x == "toml") {
                let dest = output.join("codex-agents");
                fs::create_dir_all(&dest)?;
                fs::copy(&path, dest.join(path.file_name().expect("file name")))?;
            }
        }
    }
    Ok(())
}

/// Report v2 `per_target` for a marketplace: degraded when any plugin failed
/// or shipped degraded on that target.
fn aggregate_target(target: Harness, per_plugin: &[PluginReport]) -> TargetReport {
    let mut record = portable_target(target);
    for plugin in per_plugin {
        let Some(t) = plugin.targets.get(target.as_str()) else {
            continue;
        };
        if t.status == "failed" || t.diagnostics.iter().any(|d| d.starts_with("error:")) {
            record.compatibility = "degraded";
            let detail = if t.diagnostics.is_empty() {
                t.reason.clone().unwrap_or_default()
            } else {
                t.diagnostics.join("; ")
            };
            record
                .diagnostics
                .push(format!("{} {}: {detail}", plugin.name, t.status));
        }
    }
    record
}

#[cfg(test)]
mod tests {
    use super::super::BuildEnv;
    use super::*;
    use tempfile::tempdir;

    const CONFIG: &str = "version: 1\nsource: claude\ntargets: [claude, codex]\nmarketplace:\n  name: fixture-market\n  catalog: .claude-plugin/marketplace.json\n  plugins:\n    b: { exclude_targets: [codex], reason: \"uses the Claude CLI\" }\npublish:\n  branch: skillz-build\npolicy:\n  unsupported: error\n";

    fn put(root: &Path, rel: &str, body: &str) {
        let path = root.join(rel);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, body).unwrap();
    }

    fn plugin(root: &Path, name: &str, skill_body: &str) {
        put(
            root,
            &format!("plugins/{name}/.claude-plugin/plugin.json"),
            &format!(
                "{{\"name\":\"{name}\",\"description\":\"Plugin {name}\",\"version\":\"1.2.3\"}}"
            ),
        );
        put(
            root,
            &format!("plugins/{name}/skills/{name}-skill/SKILL.md"),
            &format!("---\nname: {name}-skill\ndescription: test\n---\n{skill_body}\n"),
        );
    }

    fn fixture(names: &[&str]) -> tempfile::TempDir {
        let tmp = tempdir().unwrap();
        let root = tmp.path();
        put(root, "skillz.yaml", CONFIG);
        let plugins: Vec<_> = names
            .iter()
            .map(|n| serde_json::json!({"name": n, "source": format!("./plugins/{n}"), "author": {"name": "me"}}))
            .collect();
        put(
            root,
            ".claude-plugin/marketplace.json",
            &serde_json::to_string(&serde_json::json!({"name": "fixture-market", "owner": {"name": "me"}, "plugins": plugins})).unwrap(),
        );
        for n in ["a", "b", "c"] {
            plugin(root, n, "Do the thing.");
        }
        put(
            root,
            "plugins/c/agents/helper.md",
            "---\nname: helper\ndescription: Helps\n---\nYou help.\n",
        );
        plugin(root, "d", "Use AskUserQuestion to ask.");
        tmp
    }

    fn build(root: &Path) -> Result<BuiltTree> {
        build_tree(
            root,
            Path::new("skillz.yaml"),
            Path::new("out"),
            &BuildEnv::local(),
        )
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

    #[test]
    fn three_plugin_marketplace_builds_both_catalogs_and_report() {
        let tmp = fixture(&["a", "b", "c"]);
        let root = tmp.path();
        build(root).unwrap();
        let out = root.join("out");
        let claude = json(&out.join(".claude-plugin/marketplace.json"));
        assert_eq!(names(&claude), ["a", "b", "c"]);
        assert_eq!(claude["name"], "fixture-market");
        assert_eq!(claude["plugins"][0]["source"], "./claude/a");
        assert_eq!(claude["plugins"][0]["description"], "Plugin a");
        assert_eq!(claude["plugins"][0]["version"], "1.2.3");
        let codex = json(&out.join(".agents/plugins/marketplace.json"));
        assert_eq!(names(&codex), ["a", "c"]);
        assert_eq!(codex["plugins"][1]["source"]["path"], "./codex/c");

        for n in ["a", "b", "c"] {
            assert!(
                out.join(format!("claude/{n}/.claude-plugin/plugin.json"))
                    .is_file()
            );
            assert!(
                out.join(format!("claude/{n}/skills/{n}-skill/SKILL.md"))
                    .is_file()
            );
        }
        assert!(out.join("codex/a/.codex-plugin/plugin.json").is_file());
        assert!(!out.join("codex/b").exists());
        let manifest = json(&out.join("codex/c/.codex-plugin/plugin.json"));
        assert_eq!(manifest["name"], "c");
        assert_eq!(manifest["description"], "Plugin c");
        assert_eq!(manifest["version"], "1.2.3");
        assert!(out.join("codex-agents/c-helper.toml").is_file());

        let report = json(&out.join("skillz-report.json"));
        let per_plugin = report["per_plugin"].as_array().unwrap();
        assert_eq!(per_plugin.len(), 3);
        let b = &per_plugin[1];
        assert_eq!(b["name"], "b");
        assert_eq!(b["targets"]["codex"]["status"], "excluded");
        assert_eq!(b["targets"]["codex"]["reason"], "uses the Claude CLI");
        assert_eq!(b["targets"]["claude"]["status"], "built");
        assert_eq!(per_plugin[2]["targets"]["codex"]["status"], "built");
        crate::project::verify_sha256sums(&out).unwrap();
        let sums = fs::read_to_string(out.join("SHA256SUMS")).unwrap();
        assert!(sums.contains("codex-agents/c-helper.toml"), "{sums}");
    }

    #[test]
    fn claude_only_tool_fails_build_naming_plugin_after_all_attempted() {
        let tmp = fixture(&["a", "d", "b", "c"]);
        let root = tmp.path();
        let err = format!("{:#}", build(root).err().expect("build fails"));
        assert!(err.contains("d (codex)"), "{err}");
        assert!(err.contains("AskUserQuestion"), "{err}");
        let out = root.join("out");
        // Plugins after the failing one were still attempted.
        assert!(out.join("codex/c/.codex-plugin/plugin.json").is_file());
        assert!(!out.join("codex/d").exists());
        let report = json(&out.join("skillz-report.json"));
        let d = &report["per_plugin"][1];
        assert_eq!(d["name"], "d");
        assert_eq!(d["targets"]["codex"]["status"], "failed");
        assert!(
            d["targets"]["codex"]["diagnostics"][0]
                .as_str()
                .unwrap()
                .contains("AskUserQuestion")
        );
        assert_eq!(
            names(&json(&out.join(".agents/plugins/marketplace.json"))),
            ["a", "c"]
        );
    }

    #[test]
    fn missing_source_dir_is_a_failed_plugin() {
        let tmp = fixture(&["a", "zz"]);
        let err = format!("{:#}", build(tmp.path()).err().expect("build fails"));
        assert!(
            err.contains("zz (claude)") && err.contains("plugin source not found"),
            "{err}"
        );
    }
}
