use anyhow::{Context, Result, bail};
use clap::ValueEnum;
use serde::{Deserialize, Serialize};
use std::collections::BTreeSet;
use std::env;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

use crate::cli::{BuildArgs, InitArgs};

#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize, ValueEnum)]
#[serde(rename_all = "lowercase")]
pub enum Harness {
    Claude,
    Codex,
    Opencode,
}

impl Harness {
    fn as_str(self) -> &'static str {
        match self {
            Self::Claude => "claude",
            Self::Codex => "codex",
            Self::Opencode => "opencode",
        }
    }
}

#[derive(Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct Config {
    version: u32,
    source: Harness,
    targets: Vec<Harness>,
    plugin: Plugin,
    paths: Paths,
    #[serde(default)]
    publish: Publish,
    #[serde(default)]
    policy: Policy,
}

#[derive(Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct Plugin {
    name: String,
    description: String,
    #[serde(default)]
    marketplace: Option<String>,
}
#[derive(Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct Paths {
    source: PathBuf,
    skills: Option<PathBuf>,
}
#[derive(Debug, Default, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct Publish {
    #[serde(default = "default_branch")]
    branch: String,
}
#[derive(Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct Policy {
    #[serde(default = "default_unsupported")]
    unsupported: String,
}

fn default_branch() -> String {
    "skillz-build".into()
}
fn default_unsupported() -> String {
    "error".into()
}
impl Default for Policy {
    fn default() -> Self {
        Self {
            unsupported: default_unsupported(),
        }
    }
}

/// One entry of the report v2 `per_target` array (spec §4): the compatibility
/// verdict for a single target, the features omitted from that target when
/// degraded, and the diagnostics explaining them.
#[derive(Serialize)]
struct TargetReport {
    harness: &'static str,
    compatibility: &'static str,
    degraded_features: Vec<&'static str>,
    diagnostics: Vec<String>,
}

fn portable_target(harness: Harness) -> TargetReport {
    TargetReport {
        harness: harness.as_str(),
        compatibility: "portable",
        degraded_features: Vec::new(),
        diagnostics: Vec::new(),
    }
}

/// Degradation suffix (spec §2): appended to generated Claude/Codex
/// `plugin.json` and marketplace catalog descriptions when an explicit
/// `warn` policy ships a degraded target, naming the features that target
/// omits and the report that records them.
fn degradation_suffix(features: &[&str]) -> String {
    format!(
        " (skills-only build: {} omitted — see skillz-report.json)",
        features.join(", ")
    )
}

/// The suffixed description a degraded target publishes under an explicit
/// `warn` policy (spec §2); `None` for portable targets and `error` builds,
/// which never carry a suffix.
fn suffixed_description(base: &str, record: &TargetReport, policy: &str) -> Option<String> {
    (policy == "warn" && record.compatibility == "degraded")
        .then(|| format!("{base}{}", degradation_suffix(&record.degraded_features)))
}

#[derive(Serialize)]
struct Report<'a> {
    version: u32,
    source: &'a str,
    targets: Vec<&'a str>,
    source_commit: String,
    action_ref: String,
    per_target: Vec<TargetReport>,
    checksums: &'static str,
}

/// Ambient CI context a build reads: the ref type for the release-tag guard
/// and the provenance sources recorded in the report. Split out so tests can
/// drive builds hermetically, without a live GitHub Actions environment.
struct BuildEnv {
    ref_type: Option<String>,
    github_sha: Option<String>,
    action_ref: Option<String>,
}

impl BuildEnv {
    fn from_env() -> Self {
        Self {
            ref_type: env::var("GITHUB_REF_TYPE").ok(),
            github_sha: env::var("GITHUB_SHA").ok(),
            action_ref: env::var("GITHUB_ACTION_REF").ok(),
        }
    }

    /// No CI context: local-build semantics (spec §3 fallbacks).
    #[cfg(test)]
    fn local() -> Self {
        Self {
            ref_type: None,
            github_sha: None,
            action_ref: None,
        }
    }
}

/// Report provenance (spec §3): the commit that produced the build is
/// `GITHUB_SHA` when Actions provides it, else `git rev-parse HEAD` in the
/// project directory, else `"unknown"`.
fn resolve_source_commit(github_sha: Option<&str>, cwd: &Path) -> String {
    if let Some(sha) = github_sha {
        return sha.to_string();
    }
    let output = Command::new("git")
        .args(["rev-parse", "HEAD"])
        .current_dir(cwd)
        .output();
    if let Ok(out) = output {
        if out.status.success() {
            if let Ok(stdout) = String::from_utf8(out.stdout) {
                let sha = stdout.trim();
                if !sha.is_empty() {
                    return sha.to_string();
                }
            }
        }
    }
    "unknown".to_string()
}

/// Report provenance (spec §3): the skillz action ref that built the tree is
/// `GITHUB_ACTION_REF` in action context, else `"local"`.
fn resolve_action_ref(github_action_ref: Option<&str>) -> String {
    github_action_ref.unwrap_or("local").to_string()
}

pub fn init(args: &InitArgs) -> Result<()> {
    let cwd = env::current_dir().context("failed to determine project directory")?;
    let name = args.name.clone().unwrap_or_else(|| {
        cwd.file_name()
            .and_then(|x| x.to_str())
            .unwrap_or("plugin")
            .to_string()
    });
    validate_name(&name)?;
    let config_path = cwd.join("skillz.yaml");
    let workflow_path = cwd.join(".github/workflows/skillz.yml");
    if (!args.force && config_path.exists()) || (!args.force && workflow_path.exists()) {
        bail!(
            "skillz.yaml or .github/workflows/skillz.yml already exists; use --force to replace it"
        )
    }
    let skills = args
        .skills_path
        .clone()
        .or_else(|| default_skills_path(&cwd, args.source));
    let config = Config {
        version: 1,
        source: args.source,
        targets: vec![Harness::Claude, Harness::Codex, Harness::Opencode],
        plugin: Plugin {
            name: name.clone(),
            description: args
                .description
                .clone()
                .unwrap_or_else(|| format!("{} cross-harness plugin", name)),
            marketplace: Some(format!("{}-skillz", name)),
        },
        paths: Paths {
            source: args.source_path.clone(),
            skills,
        },
        publish: Publish {
            branch: default_branch(),
        },
        policy: Policy {
            unsupported: default_unsupported(),
        },
    };
    fs::write(
        &config_path,
        serde_yaml::to_string(&config).context("serialize skillz.yaml")?,
    )
    .with_context(|| format!("write {}", config_path.display()))?;
    fs::create_dir_all(workflow_path.parent().expect("workflow parent"))?;
    fs::write(&workflow_path, workflow_template())?;
    append_gitignore(&cwd.join(".gitignore"))?;
    fs::write(
        cwd.join("INSTALL.md"),
        install_doc(&config, repository_slug(&cwd)),
    )?;
    println!("Added Skillz support to {}", cwd.display());
    println!("  source: {}", args.source.as_str());
    println!("  config: {}", config_path.display());
    println!("  workflow: {}", workflow_path.display());
    Ok(())
}

pub fn build(args: &BuildArgs) -> Result<()> {
    let cwd = env::current_dir().context("failed to determine project directory")?;
    build_in(&cwd, args, &BuildEnv::from_env())
}

fn build_in(cwd: &Path, args: &BuildArgs, env: &BuildEnv) -> Result<()> {
    let config_path = cwd.join(&args.config);
    let config: Config = serde_yaml::from_str(
        &fs::read_to_string(&config_path)
            .with_context(|| format!("read {}", config_path.display()))?,
    )
    .with_context(|| format!("parse {}", config_path.display()))?;
    validate_config(&config, cwd)?;
    enforce_release_tag_policy(&config.policy.unsupported, env.ref_type.as_deref())?;
    let output = absolute(&cwd, &args.output);
    if output == cwd || output == cwd.join(&config.paths.source) {
        bail!("output directory must not overlap the project or source directory")
    }
    if output.exists() {
        fs::remove_dir_all(&output).with_context(|| format!("clear {}", output.display()))?;
    }
    fs::create_dir_all(&output)?;
    let source = cwd.join(&config.paths.source);
    let skills = config.paths.skills.as_ref().map(|p| cwd.join(p));
    let mut per_target = Vec::new();
    for target in &config.targets {
        // OpenCode V1 installs Git packages from the repository root. Keeping the
        // package there also lets Claude/Codex marketplace catalogs reference
        // their own subdirectories without a second distribution repository.
        let target_dir = if *target == Harness::Opencode {
            output.clone()
        } else {
            output.join(target.as_str())
        };
        let record = match target {
            Harness::Opencode if config.source == Harness::Opencode => {
                copy_opencode(&source, &target_dir)?;
                portable_target(Harness::Opencode)
            }
            Harness::Claude => {
                render_skill_plugin(&config, skills.as_deref(), &target_dir, Harness::Claude)?
            }
            Harness::Codex => {
                render_skill_plugin(&config, skills.as_deref(), &target_dir, Harness::Codex)?
            }
            Harness::Opencode => render_opencode_shell(&config, skills.as_deref(), &target_dir)?,
        };
        per_target.push(record);
    }
    write_marketplaces(&config, &per_target, &output)?;
    let degraded = per_target.iter().any(|t| t.compatibility == "degraded");
    if config.policy.unsupported == "error" && degraded {
        let detail = per_target
            .iter()
            .filter(|t| t.compatibility == "degraded")
            .map(|t| format!("{}: {}", t.harness, t.diagnostics.join("; ")))
            .collect::<Vec<_>>()
            .join("; ");
        bail!("target overrides are required: {detail}");
    }
    if config.policy.unsupported == "warn" && degraded {
        append_readme_compatibility(&output)?;
    }
    let report = Report {
        version: 2,
        source: config.source.as_str(),
        targets: config.targets.iter().map(|x| x.as_str()).collect(),
        source_commit: resolve_source_commit(env.github_sha.as_deref(), cwd),
        action_ref: resolve_action_ref(env.action_ref.as_deref()),
        per_target,
        checksums: "SHA256SUMS",
    };
    fs::write(
        output.join("skillz-report.json"),
        serde_json::to_string_pretty(&report)?,
    )?;
    println!(
        "Built {} targets in {} ({})",
        config.targets.len(),
        output.display(),
        if degraded { "degraded" } else { "portable" }
    );
    Ok(())
}

fn render_skill_plugin(
    config: &Config,
    skills: Option<&Path>,
    target: &Path,
    harness: Harness,
) -> Result<TargetReport> {
    let skills = skills.context("paths.skills is required to build Claude or Codex outputs")?;
    copy_dir(skills, &target.join("skills"), &BTreeSet::new())?;
    let manifest_dir = match harness {
        Harness::Claude => ".claude-plugin",
        Harness::Codex => ".codex-plugin",
        Harness::Opencode => unreachable!(),
    };
    let record = if config.source == Harness::Opencode {
        TargetReport {
            harness: harness.as_str(),
            compatibility: "degraded",
            degraded_features: vec!["runtime", "agents", "commands"],
            diagnostics: vec![format!(
                "{} runtime, agents and commands require a {} override",
                config.source.as_str(),
                harness.as_str()
            )],
        }
    } else {
        portable_target(harness)
    };
    let description = suffixed_description(
        &config.plugin.description,
        &record,
        &config.policy.unsupported,
    )
    .unwrap_or_else(|| config.plugin.description.clone());
    let manifest = serde_json::json!({ "name": config.plugin.name, "description": description, "skills": "./skills" });
    fs::create_dir_all(target.join(manifest_dir))?;
    fs::write(
        target.join(manifest_dir).join("plugin.json"),
        serde_json::to_string_pretty(&manifest)?,
    )?;
    Ok(record)
}

fn render_opencode_shell(
    config: &Config,
    skills: Option<&Path>,
    target: &Path,
) -> Result<TargetReport> {
    let skills = skills.context("paths.skills is required to build an OpenCode output")?;
    copy_dir(skills, &target.join("skills"), &BTreeSet::new())?;
    let package = serde_json::json!({ "name": format!("opencode-{}", config.plugin.name), "version": "0.0.0-skillz", "type": "module", "files": ["skills"], "skillz": { "generated": true } });
    fs::write(
        target.join("package.json"),
        serde_json::to_string_pretty(&package)?,
    )?;
    Ok(TargetReport {
        harness: Harness::Opencode.as_str(),
        compatibility: "degraded",
        degraded_features: vec!["runtime"],
        diagnostics: vec![format!(
            "{} source needs an OpenCode runtime override",
            config.source.as_str()
        )],
    })
}

fn copy_opencode(source: &Path, target: &Path) -> Result<()> {
    fs::create_dir_all(target)?;
    for name in ["README.md", "LICENSE", "opencode.json"] {
        let from = source.join(name);
        if from.is_file() {
            fs::copy(&from, target.join(name))?;
        }
    }
    let package_path = source.join("package.json");
    let mut package: serde_json::Value = serde_json::from_str(
        &fs::read_to_string(&package_path)
            .with_context(|| format!("reading {}", package_path.display()))?,
    )?;
    let object = package
        .as_object_mut()
        .context("OpenCode package.json must be a JSON object")?;
    // A generated distribution contains compiled runtime files. Development
    // dependencies and lifecycle scripts would make npm prepare a source tree
    // that is intentionally absent from the generated branch.
    object.remove("devDependencies");
    object.remove("scripts");
    object.remove("packageManager");
    fs::write(
        target.join("package.json"),
        serde_json::to_string_pretty(&package)?,
    )?;
    let ignored = BTreeSet::from([
        "node_modules".to_string(),
        ".git".to_string(),
        ".github".to_string(),
        ".skillz".to_string(),
    ]);
    for name in ["dist", "skills", "agents", "commands", "scripts", "tools"] {
        let from = source.join(name);
        if from.is_dir() {
            copy_dir(&from, &target.join(name), &ignored)?;
        }
    }
    Ok(())
}

fn write_marketplaces(config: &Config, per_target: &[TargetReport], output: &Path) -> Result<()> {
    let marketplace = config
        .plugin
        .marketplace
        .clone()
        .unwrap_or_else(|| format!("{}-skillz", config.plugin.name));
    fs::create_dir_all(output.join(".claude-plugin"))?;
    fs::create_dir_all(output.join(".agents/plugins"))?;
    // Each catalog entry describes the target it points at, so it carries
    // that target's omitted features, never another's (spec §2).
    let claude_description = per_target
        .iter()
        .find(|record| record.harness == "claude")
        .and_then(|record| suffixed_description(&config.plugin.description, record, &config.policy.unsupported))
        .unwrap_or_else(|| config.plugin.description.clone());
    let claude = serde_json::json!({"name": marketplace, "owner": {"name": "Skillz"}, "plugins": [{"name": config.plugin.name, "description": claude_description, "source": "./claude"}]});
    let mut codex_plugin = serde_json::json!({"name": config.plugin.name, "source": {"source": "local", "path": "./codex"}});
    if let Some(description) = per_target
        .iter()
        .find(|record| record.harness == "codex")
        .and_then(|record| suffixed_description(&config.plugin.description, record, &config.policy.unsupported))
    {
        codex_plugin["description"] = serde_json::Value::String(description);
    }
    let codex = serde_json::json!({"name": marketplace, "plugins": [codex_plugin]});
    fs::write(
        output.join(".claude-plugin/marketplace.json"),
        serde_json::to_string_pretty(&claude)?,
    )?;
    fs::write(
        output.join(".agents/plugins/marketplace.json"),
        serde_json::to_string_pretty(&codex)?,
    )?;
    Ok(())
}

/// Spec §2: an explicit `warn` build appends a `## Compatibility` section
/// to the generated OpenCode README copy only, pointing readers at the
/// report that records the degradation; the source README is never
/// modified. Nothing is appended when no README copy exists (no OpenCode
/// package was generated from a source README) — workstream C extends the
/// content, this only adds the mechanism.
fn append_readme_compatibility(output: &Path) -> Result<()> {
    let readme = output.join("README.md");
    if !readme.is_file() {
        return Ok(());
    }
    let old = fs::read_to_string(&readme)
        .with_context(|| format!("read {}", readme.display()))?;
    let section = "## Compatibility\n\nThis generated build records each target's compatibility (portable or degraded), the features it omits, and the diagnostics explaining them in [skillz-report.json](skillz-report.json) at the root of this branch.";
    let separator = if old.is_empty() || old.ends_with("\n\n") {
        ""
    } else if old.ends_with('\n') {
        "\n"
    } else {
        "\n\n"
    };
    fs::write(&readme, format!("{old}{separator}{section}\n"))
        .with_context(|| format!("write {}", readme.display()))?;
    Ok(())
}

fn copy_dir(from: &Path, to: &Path, ignored: &BTreeSet<String>) -> Result<()> {
    if !from.is_dir() {
        bail!("source directory not found: {}", from.display())
    }
    fs::create_dir_all(to)?;
    for entry in fs::read_dir(from)? {
        let entry = entry?;
        let name = entry.file_name();
        let name_s = name.to_string_lossy();
        if ignored.contains(name_s.as_ref()) {
            continue;
        }
        let dst = to.join(&name);
        let ty = entry.file_type()?;
        if ty.is_dir() {
            copy_dir(&entry.path(), &dst, ignored)?;
        } else if ty.is_file() {
            fs::copy(entry.path(), dst)?;
        }
    }
    Ok(())
}

fn validate_config(config: &Config, cwd: &Path) -> Result<()> {
    if config.version != 1 {
        bail!("unsupported skillz config version: {}", config.version)
    }
    validate_name(&config.plugin.name)?;
    if config.targets.is_empty() {
        bail!("targets must not be empty")
    }
    if !matches!(config.policy.unsupported.as_str(), "error" | "warn") {
        bail!(
            "policy.unsupported must be \"error\" or \"warn\", got \"{}\"",
            config.policy.unsupported
        )
    }
    if !cwd.join(&config.paths.source).is_dir() {
        bail!(
            "source path not found: {}",
            cwd.join(&config.paths.source).display()
        )
    }
    Ok(())
}

/// Release-tag builds are error-only (spec §1): an explicit `warn` policy
/// must refuse to build when GitHub reports a tag ref, so degradation can
/// never ride a release silently. `ref_type` is `GITHUB_REF_TYPE`
/// ("branch" or "tag" in Actions), or `None` for local builds.
fn enforce_release_tag_policy(policy: &str, ref_type: Option<&str>) -> Result<()> {
    if policy == "warn" && ref_type == Some("tag") {
        bail!("release-tag builds are error-only; fix the diagnostics or provide overrides");
    }
    Ok(())
}

fn validate_name(value: &str) -> Result<()> {
    if value.is_empty()
        || !value
            .chars()
            .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-')
    {
        bail!("plugin name must be lowercase hyphen-case")
    }
    Ok(())
}

fn absolute(cwd: &Path, path: &Path) -> PathBuf {
    if path.is_absolute() {
        path.to_path_buf()
    } else {
        cwd.join(path)
    }
}
fn default_skills_path(cwd: &Path, source: Harness) -> Option<PathBuf> {
    let candidates: &[&str] = if source == Harness::Opencode {
        &["dist/skills", "skills"]
    } else {
        &["skills"]
    };
    candidates
        .iter()
        .find(|p| cwd.join(p).is_dir())
        .map(PathBuf::from)
}
fn append_gitignore(path: &Path) -> Result<()> {
    let rule = ".skillz/\n";
    let old = fs::read_to_string(path).unwrap_or_default();
    if !old.lines().any(|x| x.trim() == ".skillz/") {
        fs::write(
            path,
            format!(
                "{}{}",
                old,
                if old.ends_with('\n') || old.is_empty() {
                    rule.to_string()
                } else {
                    format!("\n{}", rule)
                }
            ),
        )?;
    }
    Ok(())
}
fn repository_slug(cwd: &Path) -> Option<String> {
    let output = Command::new("git")
        .args(["config", "--get", "remote.origin.url"])
        .current_dir(cwd)
        .output()
        .ok()?;
    if !output.status.success() {
        return None;
    }
    let url = String::from_utf8(output.stdout).ok()?;
    let normalized = url.trim().trim_end_matches(".git");
    normalized
        .rsplit_once("github.com/")
        .or_else(|| normalized.rsplit_once("github.com:"))
        .map(|(_, slug)| slug.to_string())
}

fn install_doc(config: &Config, repository: Option<String>) -> String {
    let repository = repository.unwrap_or_else(|| "OWNER/REPO".to_string());
    let install = format!(
        "# Install {}\n\nAfter the first push, install the generated build from the `{}` branch.\n\n- Claude: `claude plugin marketplace add {}@{}` then `claude plugin install {}@{}`\n- Codex: `codex plugin marketplace add {} --ref {}` then `codex plugin add {}@{}`.\n- OpenCode: run `mkdir -p \"$HOME/.config/opencode/plugins\" && git clone --depth 1 --branch {} https://github.com/{}.git \"$HOME/.config/opencode/plugins/{}\"`, then `opencode plugin \"file://$HOME/.config/opencode/plugins/{}\" --global`. OpenCode's Git-package installer currently fails for this class of dependency; the checked-out generated branch is its supported file-plugin input.\n",
        config.plugin.name,
        config.publish.branch,
        repository,
        config.publish.branch,
        config.plugin.name,
        config.plugin.marketplace.clone().unwrap_or_default(),
        repository,
        config.publish.branch,
        config.plugin.name,
        config.plugin.marketplace.clone().unwrap_or_default(),
        config.publish.branch,
        repository,
        config.plugin.name,
        config.plugin.name,
    );
    // Static Compatibility block (spec §2): explains the tiers and links the
    // report that carries the current build's per-target state.
    let compatibility = format!(
        "\n## Compatibility\n\nEach generated target is either `portable` (the source's features carry over unchanged) or `degraded` (some features are omitted from that target and require a per-target override). The current build's per-target compatibility, omitted features, and diagnostics are recorded in [`skillz-report.json`](https://github.com/{}/blob/{}/skillz-report.json) at the root of the `{}` branch.\n",
        repository,
        config.publish.branch,
        config.publish.branch
    );
    format!("{install}{compatibility}")
}
fn workflow_template() -> &'static str {
    r#"name: Skillz builds
on:
  push:
    branches: [main]
  pull_request:
    branches: [main]
  workflow_dispatch:
permissions:
  contents: read
jobs:
  build:
    runs-on: ubuntu-latest
    steps:
      - uses: actions/checkout@v4
      - uses: dylanOshima/skillz@v1
        with:
          mode: build
          output: .skillz/build
      - uses: actions/upload-artifact@v4
        with:
          name: skillz-build
          path: .skillz/build
  publish:
    if: github.event_name == 'push'
    needs: build
    permissions:
      contents: write
    runs-on: ubuntu-latest
    steps:
      - uses: actions/checkout@v4
      - uses: dylanOshima/skillz@v1
        with:
          mode: publish
          output: .skillz/build
"#
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::tempdir;

    const OPENCODE_WARN_CONFIG: &str = "version: 1\nsource: opencode\ntargets: [claude, codex, opencode]\nplugin:\n  name: example\n  description: Example\npaths:\n  source: .\n  skills: dist/skills\npolicy:\n  unsupported: warn\n";
    const OPENCODE_DEFAULT_POLICY_CONFIG: &str = "version: 1\nsource: opencode\ntargets: [claude, codex, opencode]\nplugin:\n  name: example\n  description: Example\npaths:\n  source: .\n  skills: dist/skills\n";
    const CLAUDE_WARN_CONFIG: &str = "version: 1\nsource: claude\ntargets: [claude, codex, opencode]\nplugin:\n  name: example\n  description: Example\npaths:\n  source: .\n  skills: skills\npolicy:\n  unsupported: warn\n";
    const CLAUDE_ERROR_PORTABLE_CONFIG: &str = "version: 1\nsource: claude\ntargets: [claude, codex]\nplugin:\n  name: example\n  description: Example\npaths:\n  source: .\n  skills: skills\n";
    const OPENCODE_WARN_PORTABLE_ONLY_CONFIG: &str = "version: 1\nsource: opencode\ntargets: [opencode]\nplugin:\n  name: example\n  description: Example\npaths:\n  source: .\n  skills: dist/skills\npolicy:\n  unsupported: warn\n";

    fn scaffold_opencode_source(root: &Path) {
        fs::create_dir_all(root.join("dist/skills/example")).unwrap();
        fs::write(
            root.join("dist/skills/example/SKILL.md"),
            "---\nname: example\ndescription: test\n---\n",
        )
        .unwrap();
        fs::write(root.join("dist/index.js"), "export {};\n").unwrap();
        fs::write(root.join("package.json"), "{\"name\":\"example\"}").unwrap();
    }

    fn scaffold_claude_source(root: &Path) {
        fs::create_dir_all(root.join("skills/example")).unwrap();
        fs::write(
            root.join("skills/example/SKILL.md"),
            "---\nname: example\ndescription: test\n---\n",
        )
        .unwrap();
    }

    fn write_source_readme(root: &Path) -> String {
        let readme = "# Example\n\nSource readme.\n";
        fs::write(root.join("README.md"), readme).unwrap();
        readme.to_string()
    }

    fn write_config(root: &Path, yaml: &str) {
        fs::write(root.join("skillz.yaml"), yaml).unwrap();
    }

    fn build_local(root: &Path) -> Result<()> {
        build_in(
            root,
            &BuildArgs {
                config: "skillz.yaml".into(),
                output: "out".into(),
            },
            &BuildEnv::local(),
        )
    }

    fn read_report(root: &Path) -> serde_json::Value {
        serde_json::from_str(&fs::read_to_string(root.join("out/skillz-report.json")).unwrap())
            .unwrap()
    }

    fn read_json(path: &Path) -> serde_json::Value {
        serde_json::from_str(&fs::read_to_string(path).unwrap()).unwrap()
    }

    fn git(root: &Path, args: &[&str]) -> String {
        let output = Command::new("git")
            .args(args)
            .current_dir(root)
            .output()
            .unwrap();
        assert!(
            output.status.success(),
            "git {:?} failed: {}",
            args,
            String::from_utf8_lossy(&output.stderr)
        );
        String::from_utf8(output.stdout).unwrap()
    }

    fn commit_all(root: &Path) {
        git(root, &["add", "-A"]);
        git(
            root,
            &[
                "-c",
                "user.email=skillz@example.com",
                "-c",
                "user.name=skillz",
                "commit",
                "-m",
                "init",
            ],
        );
    }

    #[test]
    fn opencode_build_produces_three_install_roots() {
        let tmp = tempdir().unwrap();
        let root = tmp.path();
        scaffold_opencode_source(root);
        write_config(root, OPENCODE_WARN_CONFIG);
        build_local(root).unwrap();
        assert!(root.join("out/claude/.claude-plugin/plugin.json").exists());
        assert!(root.join("out/codex/.codex-plugin/plugin.json").exists());
        assert!(root.join("out/package.json").exists());
        let package: serde_json::Value =
            serde_json::from_str(&fs::read_to_string(root.join("out/package.json")).unwrap())
                .unwrap();
        assert!(package.get("devDependencies").is_none());
    }

    #[test]
    fn warn_build_suffixes_manifest_and_marketplace_descriptions_with_omitted_features() {
        let tmp = tempdir().unwrap();
        let root = tmp.path();
        scaffold_opencode_source(root);
        write_config(root, OPENCODE_WARN_CONFIG);
        build_local(root).unwrap();
        let expected = "Example (skills-only build: runtime, agents, commands omitted — see skillz-report.json)";
        let claude = read_json(&root.join("out/claude/.claude-plugin/plugin.json"));
        assert_eq!(claude["description"].as_str().unwrap(), expected);
        let codex = read_json(&root.join("out/codex/.codex-plugin/plugin.json"));
        assert_eq!(codex["description"].as_str().unwrap(), expected);
        let claude_marketplace = read_json(&root.join("out/.claude-plugin/marketplace.json"));
        assert_eq!(
            claude_marketplace["plugins"][0]["description"]
                .as_str()
                .unwrap(),
            expected
        );
        let codex_marketplace = read_json(&root.join("out/.agents/plugins/marketplace.json"));
        assert_eq!(
            codex_marketplace["plugins"][0]["description"]
                .as_str()
                .unwrap(),
            expected
        );
    }

    #[test]
    fn portable_warn_targets_carry_no_description_suffix() {
        let tmp = tempdir().unwrap();
        let root = tmp.path();
        scaffold_claude_source(root);
        write_config(root, CLAUDE_WARN_CONFIG);
        build_local(root).unwrap();
        let claude = read_json(&root.join("out/claude/.claude-plugin/plugin.json"));
        assert_eq!(claude["description"].as_str().unwrap(), "Example");
        let codex = read_json(&root.join("out/codex/.codex-plugin/plugin.json"));
        assert_eq!(codex["description"].as_str().unwrap(), "Example");
        let claude_marketplace = read_json(&root.join("out/.claude-plugin/marketplace.json"));
        assert_eq!(
            claude_marketplace["plugins"][0]["description"]
                .as_str()
                .unwrap(),
            "Example"
        );
        let codex_marketplace = read_json(&root.join("out/.agents/plugins/marketplace.json"));
        assert!(codex_marketplace["plugins"][0].get("description").is_none());
    }

    #[test]
    fn error_policy_portable_build_carries_no_description_suffix() {
        let tmp = tempdir().unwrap();
        let root = tmp.path();
        scaffold_claude_source(root);
        write_config(root, CLAUDE_ERROR_PORTABLE_CONFIG);
        build_local(root).unwrap();
        let claude = read_json(&root.join("out/claude/.claude-plugin/plugin.json"));
        assert_eq!(claude["description"].as_str().unwrap(), "Example");
        let claude_marketplace = read_json(&root.join("out/.claude-plugin/marketplace.json"));
        assert_eq!(
            claude_marketplace["plugins"][0]["description"]
                .as_str()
                .unwrap(),
            "Example"
        );
        let codex_marketplace = read_json(&root.join("out/.agents/plugins/marketplace.json"));
        assert!(codex_marketplace["plugins"][0].get("description").is_none());
    }

    #[test]
    fn install_doc_contains_compatibility_block_linking_the_report() {
        let yaml = "version: 1\nsource: opencode\ntargets: [claude, codex, opencode]\nplugin:\n  name: example\n  description: Example\npaths:\n  source: .\n  skills: dist/skills\npublish:\n  branch: skillz-build\npolicy:\n  unsupported: warn\n";
        let config: Config = serde_yaml::from_str(yaml).unwrap();
        let doc = install_doc(&config, Some("owner/repo".into()));
        assert!(doc.contains("## Compatibility"), "{doc}");
        assert!(doc.contains("portable"), "{doc}");
        assert!(doc.contains("degraded"), "{doc}");
        assert!(
            doc.contains("https://github.com/owner/repo/blob/skillz-build/skillz-report.json"),
            "{doc}"
        );
    }

    #[test]
    fn warn_build_appends_compatibility_section_to_generated_readme_only() {
        let tmp = tempdir().unwrap();
        let root = tmp.path();
        scaffold_opencode_source(root);
        let source_readme = write_source_readme(root);
        write_config(root, OPENCODE_WARN_CONFIG);
        build_local(root).unwrap();
        let generated = fs::read_to_string(root.join("out/README.md")).unwrap();
        assert!(generated.starts_with(&source_readme), "{generated}");
        assert!(generated.contains("## Compatibility"), "{generated}");
        assert!(generated.contains("skillz-report.json"), "{generated}");
        assert_eq!(
            fs::read_to_string(root.join("README.md")).unwrap(),
            source_readme,
            "the source README must never be modified"
        );
    }

    #[test]
    fn portable_warn_build_appends_no_readme_section() {
        let tmp = tempdir().unwrap();
        let root = tmp.path();
        scaffold_opencode_source(root);
        let source_readme = write_source_readme(root);
        write_config(root, OPENCODE_WARN_PORTABLE_ONLY_CONFIG);
        build_local(root).unwrap();
        let generated = fs::read_to_string(root.join("out/README.md")).unwrap();
        assert_eq!(generated, source_readme);
    }

    #[test]
    fn report_v2_matches_spec_schema() {
        let tmp = tempdir().unwrap();
        let root = tmp.path();
        scaffold_opencode_source(root);
        write_config(root, OPENCODE_WARN_CONFIG);
        build_local(root).unwrap();
        let report = read_report(root);
        let keys: BTreeSet<&str> = report
            .as_object()
            .unwrap()
            .keys()
            .map(String::as_str)
            .collect();
        assert_eq!(
            keys,
            BTreeSet::from([
                "version",
                "source",
                "targets",
                "source_commit",
                "action_ref",
                "per_target",
                "checksums",
            ])
        );
        assert_eq!(report["version"], 2);
        assert_eq!(report["source"], "opencode");
        assert_eq!(
            report["targets"],
            serde_json::json!(["claude", "codex", "opencode"])
        );
        assert_eq!(report["source_commit"], "unknown");
        assert_eq!(report["action_ref"], "local");
        assert_eq!(report["checksums"], "SHA256SUMS");
        let per_target = report["per_target"].as_array().unwrap();
        assert_eq!(per_target.len(), 3);
        let claude = &per_target[0];
        let record_keys: BTreeSet<&str> = claude
            .as_object()
            .unwrap()
            .keys()
            .map(String::as_str)
            .collect();
        assert_eq!(
            record_keys,
            BTreeSet::from([
                "harness",
                "compatibility",
                "degraded_features",
                "diagnostics"
            ])
        );
        assert_eq!(claude["harness"], "claude");
        assert_eq!(claude["compatibility"], "degraded");
        assert_eq!(
            claude["degraded_features"],
            serde_json::json!(["runtime", "agents", "commands"])
        );
        assert_eq!(
            claude["diagnostics"],
            serde_json::json!(["opencode runtime, agents and commands require a claude override"])
        );
        let codex = &per_target[1];
        assert_eq!(codex["harness"], "codex");
        assert_eq!(codex["compatibility"], "degraded");
        assert_eq!(
            codex["degraded_features"],
            serde_json::json!(["runtime", "agents", "commands"])
        );
        assert_eq!(
            codex["diagnostics"],
            serde_json::json!(["opencode runtime, agents and commands require a codex override"])
        );
        let opencode = &per_target[2];
        assert_eq!(opencode["harness"], "opencode");
        assert_eq!(opencode["compatibility"], "portable");
        assert_eq!(opencode["degraded_features"], serde_json::json!([]));
        assert_eq!(opencode["diagnostics"], serde_json::json!([]));
    }

    #[test]
    fn per_target_compatibility_reflects_each_target_pairing() {
        let tmp = tempdir().unwrap();
        let root = tmp.path();
        fs::create_dir_all(root.join("skills/example")).unwrap();
        fs::write(
            root.join("skills/example/SKILL.md"),
            "---\nname: example\ndescription: test\n---\n",
        )
        .unwrap();
        write_config(root, CLAUDE_WARN_CONFIG);
        build_local(root).unwrap();
        let per_target = read_report(root)["per_target"].as_array().unwrap().clone();
        assert_eq!(per_target[0]["harness"], "claude");
        assert_eq!(per_target[0]["compatibility"], "portable");
        assert_eq!(per_target[0]["degraded_features"], serde_json::json!([]));
        assert_eq!(per_target[1]["harness"], "codex");
        assert_eq!(per_target[1]["compatibility"], "portable");
        assert_eq!(per_target[1]["degraded_features"], serde_json::json!([]));
        assert_eq!(per_target[2]["harness"], "opencode");
        assert_eq!(per_target[2]["compatibility"], "degraded");
        assert_eq!(
            per_target[2]["degraded_features"],
            serde_json::json!(["runtime"])
        );
        assert_eq!(
            per_target[2]["diagnostics"],
            serde_json::json!(["claude source needs an OpenCode runtime override"])
        );
    }

    #[test]
    fn report_records_resolved_provenance() {
        let tmp = tempdir().unwrap();
        let root = tmp.path();
        scaffold_opencode_source(root);
        write_config(root, OPENCODE_WARN_CONFIG);
        let sha = "a".repeat(40);
        let action_ref = "b".repeat(40);
        build_in(
            root,
            &BuildArgs {
                config: "skillz.yaml".into(),
                output: "out".into(),
            },
            &BuildEnv {
                ref_type: None,
                github_sha: Some(sha.clone()),
                action_ref: Some(action_ref.clone()),
            },
        )
        .unwrap();
        let report = read_report(root);
        assert_eq!(report["source_commit"].as_str().unwrap(), sha);
        assert_eq!(report["action_ref"].as_str().unwrap(), action_ref);
    }

    #[test]
    fn report_source_commit_falls_back_to_git_head() {
        let tmp = tempdir().unwrap();
        let root = tmp.path();
        scaffold_opencode_source(root);
        write_config(root, OPENCODE_WARN_CONFIG);
        git(root, &["init"]);
        commit_all(root);
        build_local(root).unwrap();
        let report = read_report(root);
        let head = git(root, &["rev-parse", "HEAD"]).trim().to_string();
        assert!(!head.is_empty());
        assert_eq!(report["source_commit"].as_str().unwrap(), head);
    }

    #[test]
    fn resolve_source_commit_prefers_github_sha_over_repo_head() {
        let tmp = tempdir().unwrap();
        let root = tmp.path();
        fs::write(root.join("file.txt"), "x").unwrap();
        git(root, &["init"]);
        commit_all(root);
        let sha = "c".repeat(40);
        assert_eq!(resolve_source_commit(Some(&sha), root), sha);
    }

    #[test]
    fn error_policy_build_fails_naming_each_degraded_target() {
        let tmp = tempdir().unwrap();
        let root = tmp.path();
        scaffold_opencode_source(root);
        write_config(root, OPENCODE_DEFAULT_POLICY_CONFIG);
        let err = build_local(root).unwrap_err().to_string();
        assert!(err.contains("target overrides are required"), "{err}");
        assert!(err.contains("claude:"), "{err}");
        assert!(err.contains("codex:"), "{err}");
        assert!(
            err.contains("opencode runtime, agents and commands require a claude override"),
            "{err}"
        );
        assert!(!root.join("out/skillz-report.json").exists());
    }

    #[test]
    fn omitted_policy_defaults_to_error() {
        let yaml = "version: 1\nsource: opencode\ntargets: [claude, codex, opencode]\nplugin:\n  name: example\n  description: Example\npaths:\n  source: .\n  skills: dist/skills\n";
        let config: Config = serde_yaml::from_str(yaml).unwrap();
        assert_eq!(config.policy.unsupported, "error");
    }

    #[test]
    fn invalid_unsupported_policy_fails_validation_naming_the_value() {
        let tmp = tempdir().unwrap();
        let yaml = "version: 1\nsource: opencode\ntargets: [claude, codex, opencode]\nplugin:\n  name: example\n  description: Example\npaths:\n  source: .\n  skills: dist/skills\npolicy:\n  unsupported: eror\n";
        let config: Config = serde_yaml::from_str(yaml).unwrap();
        let err = validate_config(&config, tmp.path())
            .unwrap_err()
            .to_string();
        assert!(err.contains("policy.unsupported"), "{err}");
        assert!(err.contains("eror"), "{err}");
    }

    #[test]
    fn error_and_warn_unsupported_policies_pass_validation() {
        let tmp = tempdir().unwrap();
        for value in ["error", "warn"] {
            let yaml = format!("version: 1\nsource: opencode\ntargets: [claude, codex, opencode]\nplugin:\n  name: example\n  description: Example\npaths:\n  source: .\n  skills: dist/skills\npolicy:\n  unsupported: {value}\n");
            let config: Config = serde_yaml::from_str(&yaml).unwrap();
            validate_config(&config, tmp.path())
                .unwrap_or_else(|err| panic!("{value} must stay accepted: {err}"));
        }
    }

    #[test]
    fn unknown_config_key_fails_naming_the_key() {
        let yaml = "version: 1\nsource: opencode\ntargets: [claude, codex, opencode]\nplugin:\n  name: example\n  description: Example\npaths:\n  source: .\n  skills: dist/skills\nbogus_config: nope\n";
        let err = serde_yaml::from_str::<Config>(yaml)
            .unwrap_err()
            .to_string();
        assert!(err.contains("unknown field"), "{err}");
        assert!(err.contains("bogus_config"), "{err}");
    }

    #[test]
    fn unknown_plugin_key_fails_naming_the_key() {
        let yaml = "version: 1\nsource: opencode\ntargets: [claude, codex, opencode]\nplugin:\n  name: example\n  description: Example\n  bogus_plugin: nope\npaths:\n  source: .\n  skills: dist/skills\n";
        let err = serde_yaml::from_str::<Config>(yaml)
            .unwrap_err()
            .to_string();
        assert!(err.contains("unknown field"), "{err}");
        assert!(err.contains("bogus_plugin"), "{err}");
    }

    #[test]
    fn unknown_paths_key_fails_naming_the_key() {
        let yaml = "version: 1\nsource: opencode\ntargets: [claude, codex, opencode]\nplugin:\n  name: example\n  description: Example\npaths:\n  source: .\n  skills: dist/skills\n  bogus_paths: nope\n";
        let err = serde_yaml::from_str::<Config>(yaml)
            .unwrap_err()
            .to_string();
        assert!(err.contains("unknown field"), "{err}");
        assert!(err.contains("bogus_paths"), "{err}");
    }

    #[test]
    fn unknown_publish_key_fails_naming_the_key() {
        let yaml = "version: 1\nsource: opencode\ntargets: [claude, codex, opencode]\nplugin:\n  name: example\n  description: Example\npaths:\n  source: .\n  skills: dist/skills\npublish:\n  branch: skillz-build\n  bogus_publish: nope\n";
        let err = serde_yaml::from_str::<Config>(yaml)
            .unwrap_err()
            .to_string();
        assert!(err.contains("unknown field"), "{err}");
        assert!(err.contains("bogus_publish"), "{err}");
    }

    #[test]
    fn unknown_policy_key_fails_naming_the_key() {
        let yaml = "version: 1\nsource: opencode\ntargets: [claude, codex, opencode]\nplugin:\n  name: example\n  description: Example\npaths:\n  source: .\n  skills: dist/skills\npolicy:\n  unsupported: warn\n  bogus_policy: nope\n";
        let err = serde_yaml::from_str::<Config>(yaml)
            .unwrap_err()
            .to_string();
        assert!(err.contains("unknown field"), "{err}");
        assert!(err.contains("bogus_policy"), "{err}");
    }

    #[test]
    fn release_tag_guard_rejects_warn_on_tag() {
        let err = enforce_release_tag_policy("warn", Some("tag"))
            .unwrap_err()
            .to_string();
        assert!(err.contains("release-tag builds are error-only"), "{err}");
        assert!(err.contains("provide overrides"), "{err}");
    }

    #[test]
    fn release_tag_guard_allows_warn_on_branch() {
        enforce_release_tag_policy("warn", Some("branch")).unwrap();
    }

    #[test]
    fn release_tag_guard_allows_error_on_tag() {
        enforce_release_tag_policy("error", Some("tag")).unwrap();
    }

    #[test]
    fn release_tag_guard_allows_warn_when_ref_type_unset() {
        enforce_release_tag_policy("warn", None).unwrap();
    }
}
