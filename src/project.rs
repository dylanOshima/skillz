use anyhow::{Context, Result, bail};
use clap::ValueEnum;
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};
use std::env;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

use crate::cli::{BuildArgs, InitArgs, RefreshArgs};

mod marketplace;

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
    #[serde(default, skip_serializing_if = "Option::is_none")]
    plugin: Option<Plugin>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    marketplace: Option<Marketplace>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    paths: Option<Paths>,
    #[serde(default)]
    publish: Publish,
    #[serde(default)]
    policy: Policy,
}

impl Config {
    /// Single-plugin section; `validate_config` guarantees it is present
    /// whenever `marketplace:` is absent.
    fn plugin(&self) -> &Plugin {
        self.plugin
            .as_ref()
            .expect("plugin section is validated before use")
    }
    fn paths(&self) -> &Paths {
        self.paths
            .as_ref()
            .expect("paths section is validated before use")
    }
}

/// Marketplace mode (spec 3): every catalog entry is built as one plugin.
#[derive(Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct Marketplace {
    name: String,
    catalog: PathBuf,
    #[serde(default)]
    plugins: BTreeMap<String, PluginOverride>,
    /// Submodule paths CI checks out. Unset: every submodule, recursively.
    /// Set: only these (use it to keep private submodules out of CI and out
    /// of the published build).
    #[serde(default)]
    submodules: Option<Vec<String>>,
}

#[derive(Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct PluginOverride {
    #[serde(default)]
    exclude_targets: Vec<Harness>,
    #[serde(default)]
    reason: Option<String>,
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
#[derive(Debug, Deserialize, Serialize)]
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
// Manual impl: a derived Default would yield an empty branch name when the
// `publish:` key is omitted, bypassing the serde field default.
impl Default for Publish {
    fn default() -> Self {
        Self {
            branch: default_branch(),
        }
    }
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
    #[serde(skip_serializing_if = "Option::is_none")]
    per_plugin: Option<Vec<marketplace::PluginReport>>,
    checksums: &'static str,
}

/// Ambient CI context a build reads: the ref type for the release-tag guard
/// and the provenance sources recorded in the report. Split out so tests can
/// drive builds hermetically, without a live GitHub Actions environment.
pub(crate) struct BuildEnv {
    ref_type: Option<String>,
    github_sha: Option<String>,
    action_ref: Option<String>,
}

impl BuildEnv {
    pub(crate) fn from_env() -> Self {
        Self {
            ref_type: env::var("GITHUB_REF_TYPE").ok(),
            github_sha: env::var("GITHUB_SHA").ok(),
            action_ref: env::var("GITHUB_ACTION_REF").ok(),
        }
    }

    /// No CI context: local-build semantics (spec §3 fallbacks).
    #[cfg(test)]
    pub(crate) fn local() -> Self {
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

/// Name of the generated checksum manifest (spec §3): `skillz build` writes
/// it at the output root covering every generated file except itself, and
/// report v2's `checksums` field points at it.
pub(crate) const SHA256SUMS_FILE: &str = "SHA256SUMS";

fn hex_sha256(bytes: &[u8]) -> String {
    use sha2::{Digest, Sha256};
    Sha256::digest(bytes)
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect()
}

/// Walk the generated tree and hash every file except a root-level
/// SHA256SUMS manifest, keyed by slash-separated relative path (spec §3).
fn checksum_tree(tree: &Path) -> Result<BTreeMap<String, String>> {
    let mut entries = BTreeMap::new();
    walk_checksums(tree, "", &mut entries)?;
    Ok(entries)
}

fn walk_checksums(dir: &Path, rel: &str, entries: &mut BTreeMap<String, String>) -> Result<()> {
    for entry in fs::read_dir(dir).with_context(|| format!("read {}", dir.display()))? {
        let entry = entry?;
        let name = entry.file_name().to_string_lossy().into_owned();
        if rel.is_empty() && name == SHA256SUMS_FILE {
            continue;
        }
        let rel_path = if rel.is_empty() {
            name.clone()
        } else {
            format!("{rel}/{name}")
        };
        let path = entry.path();
        let ty = entry.file_type()?;
        if ty.is_dir() {
            walk_checksums(&path, &rel_path, entries)?;
        } else if ty.is_file() {
            let bytes = fs::read(&path).with_context(|| format!("read {}", path.display()))?;
            let digest = hex_sha256(&bytes);
            entries.insert(rel_path, digest);
        }
    }
    Ok(())
}

/// Write `SHA256SUMS` at the output root covering every other generated
/// file (spec §3), in `sha256sum -c` compatible `<digest>  <path>` form,
/// path-sorted for deterministic output.
fn write_sha256sums(output: &Path) -> Result<()> {
    let entries = checksum_tree(output)?;
    let mut manifest = String::new();
    for (path, digest) in &entries {
        manifest.push_str(&format!("{digest}  {path}\n"));
    }
    let manifest_path = output.join(SHA256SUMS_FILE);
    fs::write(&manifest_path, manifest)
        .with_context(|| format!("write {}", manifest_path.display()))
}

/// Verify a distribution tree against its `SHA256SUMS` manifest (spec §5
/// step 5): re-hash every file the manifest lists and fail closed, naming
/// the offending path, on a tampered or missing file. Returns `Ok(())`
/// only when every entry matches the tree. `skillz publish` runs this
/// against the committed tree before pushing.
pub fn verify_sha256sums(tree: &Path) -> Result<()> {
    let manifest_path = tree.join(SHA256SUMS_FILE);
    let manifest = fs::read_to_string(&manifest_path)
        .with_context(|| format!("read {}", manifest_path.display()))?;
    let mut expected: BTreeMap<String, String> = BTreeMap::new();
    for (index, line) in manifest.lines().enumerate() {
        let (digest, path) = line
            .split_once("  ")
            .with_context(|| format!("malformed {} line {}", SHA256SUMS_FILE, index + 1))?;
        if digest.is_empty() || path.is_empty() {
            bail!("malformed {} line {}: {}", SHA256SUMS_FILE, index + 1, line);
        }
        if expected
            .insert(path.to_string(), digest.to_string())
            .is_some()
        {
            bail!("duplicate {} entry: {}", SHA256SUMS_FILE, path);
        }
    }
    let actual = checksum_tree(tree)?;
    for (path, digest) in &expected {
        match actual.get(path) {
            None => bail!("missing from tree: {}", path),
            Some(found) if found != digest => {
                bail!(
                    "checksum mismatch: {}: expected {}, found {}",
                    path,
                    digest,
                    found
                )
            }
            Some(_) => {}
        }
    }
    Ok(())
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
        marketplace: None,
        plugin: Some(Plugin {
            name: name.clone(),
            description: args
                .description
                .clone()
                .unwrap_or_else(|| format!("{} cross-harness plugin", name)),
            marketplace: Some(format!("{}-skillz", name)),
        }),
        paths: Some(Paths {
            source: args.source_path.clone(),
            skills,
        }),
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
    fs::write(
        &workflow_path,
        workflow_template(
            DEFAULT_ACTION_REF,
            DEFAULT_TOOLCHAIN_REF,
            &SubmoduleCheckout::None,
        ),
    )?;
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

const SKILLZ_REPO: &str = "dylanOshima/skillz";

fn is_full_sha(s: &str) -> bool {
    s.len() == 40 && s.chars().all(|c| c.is_ascii_hexdigit())
}

fn curl_json(url: &str) -> Result<serde_json::Value> {
    let out = Command::new("curl")
        .args([
            "-fsSL",
            "--max-time",
            "20",
            "-H",
            "Accept: application/vnd.github+json",
            url,
        ])
        .output()
        .context("run curl")?;
    if !out.status.success() {
        bail!(
            "GET {url} failed: {}",
            String::from_utf8_lossy(&out.stderr).trim()
        );
    }
    serde_json::from_slice(&out.stdout).with_context(|| format!("parse response from {url}"))
}

/// Resolve the latest skillz release to a full commit SHA (read-only GET calls).
fn resolve_latest_release_sha() -> Result<String> {
    let release = curl_json(&format!(
        "https://api.github.com/repos/{SKILLZ_REPO}/releases/latest"
    ))?;
    let tag = release["tag_name"]
        .as_str()
        .context("latest release has no tag_name")?;
    let commit = curl_json(&format!(
        "https://api.github.com/repos/{SKILLZ_REPO}/commits/{tag}"
    ))?;
    let sha = commit["sha"].as_str().context("commit has no sha")?;
    Ok(sha.to_string())
}

pub fn refresh(args: &RefreshArgs) -> Result<()> {
    let cwd = env::current_dir().context("failed to determine project directory")?;
    refresh_in(
        &cwd,
        args.action_ref.as_deref(),
        env::var("GITHUB_ACTION_REF").ok().as_deref(),
        resolve_latest_release_sha,
    )
}

/// Pick the ref to pin: `--action-ref`, else the GitHub API, else
/// `GITHUB_ACTION_REF`; fail with manual instructions if none yields a SHA.
fn refresh_in(
    cwd: &Path,
    override_ref: Option<&str>,
    env_ref: Option<&str>,
    resolve: impl FnOnce() -> Result<String>,
) -> Result<()> {
    let action_ref = if let Some(r) = override_ref {
        if !is_full_sha(r) {
            bail!("--action-ref must be a full 40-character commit SHA, got `{r}`")
        }
        r.to_string()
    } else {
        match resolve() {
            Ok(sha) if is_full_sha(&sha) => sha,
            other => match env_ref.filter(|r| is_full_sha(r)) {
                Some(r) => r.to_string(),
                None => {
                    let cause = match other {
                        Ok(sha) => format!("unexpected ref `{sha}`"),
                        Err(e) => format!("{e:#}"),
                    };
                    bail!(
                        "could not resolve the latest skillz release ({cause}).\n\
                         Manual instructions: find the commit SHA of the latest release at \
                         https://github.com/{SKILLZ_REPO}/releases, then run \
                         `skillz refresh --action-ref <40-char-sha>`, or edit \
                         .github/workflows/skillz.yml to use `{SKILLZ_REPO}@<sha>`."
                    )
                }
            },
        }
    };
    let config_path = cwd.join("skillz.yaml");
    let config: Config = serde_yaml::from_str(
        &fs::read_to_string(&config_path)
            .with_context(|| format!("read {}", config_path.display()))?,
    )
    .with_context(|| format!("parse {}", config_path.display()))?;
    let workflow_path = cwd.join(".github/workflows/skillz.yml");
    fs::create_dir_all(workflow_path.parent().expect("workflow parent"))?;
    fs::write(
        &workflow_path,
        workflow_template(
            &action_ref,
            DEFAULT_TOOLCHAIN_REF,
            &SubmoduleCheckout::for_config(&config),
        ),
    )?;
    fs::write(
        cwd.join("INSTALL.md"),
        install_doc(&config, repository_slug(cwd)),
    )?;
    println!("Pinned {SKILLZ_REPO} to {action_ref}");
    Ok(())
}

pub fn build(args: &BuildArgs) -> Result<()> {
    let cwd = env::current_dir().context("failed to determine project directory")?;
    build_in(&cwd, args, &BuildEnv::from_env())
}

fn build_in(cwd: &Path, args: &BuildArgs, env: &BuildEnv) -> Result<()> {
    build_tree(cwd, &args.config, &args.output, env).map(|_| ())
}

/// What `skillz publish` needs from a build: the distribution branch named by
/// the (single) config parse and the provenance commit for the commit message.
pub(crate) struct BuiltTree {
    pub(crate) branch: String,
    pub(crate) source_commit: String,
}

/// Parse and validate the config once, then render every target into
/// `output` (spec §5 steps 1-2). Shared by `build` and `publish`.
pub(crate) fn build_tree(
    cwd: &Path,
    config: &Path,
    output: &Path,
    env: &BuildEnv,
) -> Result<BuiltTree> {
    let config_path = cwd.join(config);
    let config: Config = serde_yaml::from_str(
        &fs::read_to_string(&config_path)
            .with_context(|| format!("read {}", config_path.display()))?,
    )
    .with_context(|| format!("parse {}", config_path.display()))?;
    validate_config(&config, cwd)?;
    enforce_release_tag_policy(&config.policy.unsupported, env.ref_type.as_deref())?;
    let output = absolute(&cwd, output);
    if output == cwd
        || config
            .paths
            .as_ref()
            .is_some_and(|p| output == cwd.join(&p.source))
    {
        bail!("output directory must not overlap the project or source directory")
    }
    if output.exists() {
        fs::remove_dir_all(&output).with_context(|| format!("clear {}", output.display()))?;
    }
    fs::create_dir_all(&output)?;
    let (per_target, per_plugin, failure) = match &config.marketplace {
        Some(m) => {
            let built = marketplace::build(cwd, &config, m, &output)?;
            (built.per_target, Some(built.per_plugin), built.failure)
        }
        None => (build_single_plugin(cwd, &config, &output)?, None, None),
    };
    let degraded = per_target.iter().any(|t| t.compatibility == "degraded");
    let source_commit = resolve_source_commit(env.github_sha.as_deref(), cwd);
    let report = Report {
        version: 2,
        source: config.source.as_str(),
        targets: config.targets.iter().map(|x| x.as_str()).collect(),
        source_commit: source_commit.clone(),
        action_ref: resolve_action_ref(env.action_ref.as_deref()),
        per_target,
        per_plugin,
        checksums: "SHA256SUMS",
    };
    fs::write(
        output.join("skillz-report.json"),
        serde_json::to_string_pretty(&report)?,
    )?;
    // Marketplace failures surface after every plugin was attempted and the
    // report recorded them; the tree carries no SHA256SUMS so it never publishes.
    if let Some(failure) = failure {
        bail!("{failure}");
    }
    write_sha256sums(&output)?;
    println!(
        "Built {} targets in {} ({})",
        config.targets.len(),
        output.display(),
        if degraded { "degraded" } else { "portable" }
    );
    Ok(BuiltTree {
        branch: config.publish.branch.clone(),
        source_commit,
    })
}

/// Single-plugin mode: render every target from `paths`, write the
/// one-plugin catalogs, and enforce the unsupported policy.
fn build_single_plugin(cwd: &Path, config: &Config, output: &Path) -> Result<Vec<TargetReport>> {
    let output = output.to_path_buf();
    let source = cwd.join(&config.paths().source);
    let skills = config.paths().skills.as_ref().map(|p| cwd.join(p));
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
                render_skill_plugin(config, skills.as_deref(), &target_dir, Harness::Claude)?
            }
            Harness::Codex if config.source == Harness::Claude => render_claude_codex(
                &config.plugin().name,
                &config.plugin().description,
                &config.policy.unsupported,
                &source,
                skills.as_deref(),
                &target_dir,
            )?,
            Harness::Codex => {
                render_skill_plugin(config, skills.as_deref(), &target_dir, Harness::Codex)?
            }
            Harness::Opencode => render_opencode_shell(config, skills.as_deref(), &target_dir)?,
        };
        per_target.push(record);
    }
    write_marketplaces(config, &per_target, &output)?;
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
    Ok(per_target)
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
        &config.plugin().description,
        &record,
        &config.policy.unsupported,
    )
    .unwrap_or_else(|| config.plugin().description.clone());
    let manifest = serde_json::json!({ "name": config.plugin().name, "description": description, "skills": "./skills" });
    fs::create_dir_all(target.join(manifest_dir))?;
    fs::write(
        target.join(manifest_dir).join("plugin.json"),
        serde_json::to_string_pretty(&manifest)?,
    )?;
    Ok(record)
}

/// Claude source → Codex target (spec §1): full-plugin conversion via
/// `claude_codex::render`. Error diagnostics remaining after overrides make the
/// target degraded, so the default `error` policy fails the build.
fn render_claude_codex(
    name: &str,
    description: &str,
    policy: &str,
    source: &Path,
    skills: Option<&Path>,
    target: &Path,
) -> Result<TargetReport> {
    use crate::adapters::claude_codex::{self, Severity};
    if let Some(skills) = skills
        && skills != source.join("skills")
    {
        copy_dir(skills, &target.join("skills"), &BTreeSet::new())?;
    }
    let diags = claude_codex::render(source, target, name)?;
    let mut degraded_features = Vec::new();
    for d in diags.iter().filter(|d| d.severity == Severity::Error) {
        let feature = if d.file == Path::new("hooks/hooks.json") {
            "hooks"
        } else {
            "claude-only tools"
        };
        if !degraded_features.contains(&feature) {
            degraded_features.push(feature);
        }
    }
    let record = TargetReport {
        harness: Harness::Codex.as_str(),
        compatibility: if degraded_features.is_empty() {
            "portable"
        } else {
            "degraded"
        },
        degraded_features,
        diagnostics: diags
            .iter()
            .map(|d| {
                let level = match d.severity {
                    Severity::Error => "error",
                    Severity::Info => "info",
                };
                format!(
                    "{level}: {}: {}: {} (remedy: {})",
                    d.plugin,
                    d.file.display(),
                    d.message,
                    d.remedy
                )
            })
            .collect(),
    };
    // A native .codex-plugin/plugin.json is used verbatim (spec §2).
    if !source.join(".codex-plugin/plugin.json").is_file() {
        let path = target.join(".codex-plugin/plugin.json");
        let mut manifest: serde_json::Value = serde_json::from_str(&fs::read_to_string(&path)?)?;
        let description = suffixed_description(description, &record, policy)
            .unwrap_or_else(|| description.to_string());
        manifest["name"] = serde_json::Value::String(name.to_string());
        manifest["description"] = serde_json::Value::String(description);
        fs::write(&path, serde_json::to_string_pretty(&manifest)?)?;
    }
    Ok(record)
}

fn render_opencode_shell(
    config: &Config,
    skills: Option<&Path>,
    target: &Path,
) -> Result<TargetReport> {
    let skills = skills.context("paths.skills is required to build an OpenCode output")?;
    copy_dir(skills, &target.join("skills"), &BTreeSet::new())?;
    let package = serde_json::json!({ "name": format!("opencode-{}", config.plugin().name), "version": "0.0.0-skillz", "type": "module", "files": ["skills"], "skillz": { "generated": true } });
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
        .plugin()
        .marketplace
        .clone()
        .unwrap_or_else(|| format!("{}-skillz", config.plugin().name));
    fs::create_dir_all(output.join(".claude-plugin"))?;
    fs::create_dir_all(output.join(".agents/plugins"))?;
    // Each catalog entry describes the target it points at, so it carries
    // that target's omitted features, never another's (spec §2).
    let claude_description = per_target
        .iter()
        .find(|record| record.harness == "claude")
        .and_then(|record| {
            suffixed_description(
                &config.plugin().description,
                record,
                &config.policy.unsupported,
            )
        })
        .unwrap_or_else(|| config.plugin().description.clone());
    let claude = serde_json::json!({"name": marketplace, "owner": {"name": "Skillz"}, "plugins": [{"name": config.plugin().name, "description": claude_description, "source": "./claude"}]});
    let mut codex_plugin = serde_json::json!({"name": config.plugin().name, "source": {"source": "local", "path": "./codex"}});
    if let Some(description) = per_target
        .iter()
        .find(|record| record.harness == "codex")
        .and_then(|record| {
            suffixed_description(
                &config.plugin().description,
                record,
                &config.policy.unsupported,
            )
        })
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
    let old = fs::read_to_string(&readme).with_context(|| format!("read {}", readme.display()))?;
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
    match (&config.plugin, &config.marketplace) {
        (Some(_), Some(_)) => bail!("plugin and marketplace are mutually exclusive; set only one"),
        (None, None) => bail!("one of plugin or marketplace is required"),
        _ => {}
    }
    if let Some(plugin) = &config.plugin {
        validate_name(&plugin.name)?;
        if config.paths.is_none() {
            bail!("paths is required when plugin is set");
        }
    }
    if let Some(m) = &config.marketplace {
        validate_marketplace(m, &config.targets)?;
    }
    if config.targets.is_empty() {
        bail!("targets must not be empty")
    }
    if !matches!(config.policy.unsupported.as_str(), "error" | "warn") {
        bail!(
            "policy.unsupported must be \"error\" or \"warn\", got \"{}\"",
            config.policy.unsupported
        )
    }
    if let Some(paths) = &config.paths
        && !cwd.join(&paths.source).is_dir()
    {
        bail!(
            "source path not found: {}",
            cwd.join(&paths.source).display()
        )
    }
    Ok(())
}

fn validate_marketplace(m: &Marketplace, targets: &[Harness]) -> Result<()> {
    if m.name.is_empty() {
        bail!("marketplace.name must not be empty");
    }
    if m.catalog.as_os_str().is_empty() {
        bail!("marketplace.catalog is required");
    }
    for (name, over) in &m.plugins {
        if over.exclude_targets.is_empty() {
            continue;
        }
        for t in &over.exclude_targets {
            if !targets.contains(t) {
                bail!(
                    "marketplace.plugins.{name}.exclude_targets names \"{}\", which is not in targets",
                    t.as_str()
                );
            }
        }
        if over.reason.as_deref().is_none_or(|r| r.trim().is_empty()) {
            bail!("marketplace.plugins.{name}.reason is required when exclude_targets is set");
        }
    }
    if let Some(paths) = &m.submodules {
        for p in paths {
            let ok = !p.is_empty()
                && !p.starts_with('/')
                && !p.starts_with('-')
                && !p.split('/').any(|c| c.is_empty() || c == "..")
                && p.chars()
                    .all(|c| c.is_ascii_alphanumeric() || "._-/".contains(c));
            if !ok {
                bail!("marketplace.submodules entry \"{p}\" must be a plain relative path");
            }
        }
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
    if let Some(m) = &config.marketplace {
        let branch = &config.publish.branch;
        let name = &m.name;
        return format!(
            "# Install {name}\n\nAfter the first push, install the generated build from the `{branch}` branch. `skillz-report.json` at the root of that branch lists every plugin and whether it was built or excluded for each target.\n\n- Claude: `claude plugin marketplace add {repository}@{branch}` then `claude plugin install <plugin>@{name}`\n- Codex: `codex plugin marketplace add {repository} --ref {branch}` then `codex plugin add <plugin>@{name}`. Custom agents for Codex are collected in `codex-agents/`; link them into `~/.codex/agents/`.\n"
        );
    }
    let install = format!(
        "# Install {}\n\nAfter the first push, install the generated build from the `{}` branch.\n\n- Claude: `claude plugin marketplace add {}@{}` then `claude plugin install {}@{}`\n- Codex: `codex plugin marketplace add {} --ref {}` then `codex plugin add {}@{}`.\n- OpenCode: run `mkdir -p \"$HOME/.config/opencode/plugins\" && git clone --depth 1 --branch {} https://github.com/{}.git \"$HOME/.config/opencode/plugins/{}\"`, then `opencode plugin \"file://$HOME/.config/opencode/plugins/{}\" --global`. OpenCode's Git-package installer currently fails for this class of dependency; the checked-out generated branch is its supported file-plugin input.\n",
        config.plugin().name,
        config.publish.branch,
        repository,
        config.publish.branch,
        config.plugin().name,
        config.plugin().marketplace.clone().unwrap_or_default(),
        repository,
        config.publish.branch,
        config.plugin().name,
        config.plugin().marketplace.clone().unwrap_or_default(),
        config.publish.branch,
        repository,
        config.plugin().name,
        config.plugin().name,
    );
    // Static Compatibility block (spec §2): explains the tiers and links the
    // report that carries the current build's per-target state.
    let compatibility = format!(
        "\n## Compatibility\n\nEach generated target is either `portable` (the source's features carry over unchanged) or `degraded` (some features are omitted from that target and require a per-target override). The current build's per-target compatibility, omitted features, and diagnostics are recorded in [`skillz-report.json`](https://github.com/{}/blob/{}/skillz-report.json) at the root of the `{}` branch.\n",
        repository, config.publish.branch, config.publish.branch
    );
    format!("{install}{compatibility}")
}
const DEFAULT_ACTION_REF: &str = "v1";
/// Full commit SHA of dtolnay/rust-toolchain (v1 tag); never a moving ref.
const DEFAULT_TOOLCHAIN_REF: &str = "d915a31d3cb64096b97269d1c7dd6373c82e7d31";

/// How the generated workflow checks out git submodules.
enum SubmoduleCheckout {
    /// Single-plugin repos: no submodules.
    None,
    /// Marketplace default: plugin sources may be submodules.
    Recursive,
    /// Marketplace with `marketplace.submodules`: only these paths.
    Only(Vec<String>),
}

impl SubmoduleCheckout {
    fn for_config(config: &Config) -> Self {
        match &config.marketplace {
            None => Self::None,
            Some(m) => match &m.submodules {
                None => Self::Recursive,
                Some(paths) => Self::Only(paths.clone()),
            },
        }
    }

    /// The checkout step (and, for `Only`, the step that inits the listed paths).
    fn steps(&self) -> String {
        match self {
            Self::None => "      - uses: actions/checkout@v4".to_string(),
            Self::Recursive => {
                "      - uses: actions/checkout@v4\n        with:\n          submodules: recursive"
                    .to_string()
            }
            Self::Only(paths) => format!(
                "      - uses: actions/checkout@v4\n      - run: \"git -c url.https://github.com/.insteadOf=git@github.com: submodule update --init -- {}\"",
                paths.join(" ")
            ),
        }
    }
}

fn workflow_template(
    action_ref: &str,
    toolchain_ref: &str,
    submodules: &SubmoduleCheckout,
) -> String {
    let checkout = submodules.steps();
    format!(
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
{checkout}
      - uses: dtolnay/rust-toolchain@{toolchain_ref}
        with:
          toolchain: stable
      - uses: dylanOshima/skillz@{action_ref}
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
    concurrency:
      group: skillz-publish
      cancel-in-progress: true
    permissions:
      contents: write
    runs-on: ubuntu-latest
    steps:
{checkout}
      - uses: dtolnay/rust-toolchain@{toolchain_ref}
        with:
          toolchain: stable
      - uses: dylanOshima/skillz@{action_ref}
        with:
          mode: publish
"#
    )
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
    fn omitted_publish_defaults_to_skillz_build_branch() {
        let yaml = "version: 1\nsource: opencode\ntargets: [opencode]\nplugin:\n  name: example\n  description: Example\npaths:\n  source: .\n";
        let config: Config = serde_yaml::from_str(yaml).unwrap();
        assert_eq!(config.publish.branch, "skillz-build");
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
            let yaml = format!(
                "version: 1\nsource: opencode\ntargets: [claude, codex, opencode]\nplugin:\n  name: example\n  description: Example\npaths:\n  source: .\n  skills: dist/skills\npolicy:\n  unsupported: {value}\n"
            );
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

    /// Independent tree walk for the SHA256SUMS coverage test: every file
    /// under `dir` except a root-level SHA256SUMS, as slash-separated
    /// relative paths.
    fn collect_tree_files(dir: &Path, rel: &str, files: &mut Vec<String>) {
        for entry in fs::read_dir(dir).unwrap() {
            let entry = entry.unwrap();
            let name = entry.file_name().to_string_lossy().into_owned();
            if rel.is_empty() && name == "SHA256SUMS" {
                continue;
            }
            let rel_path = if rel.is_empty() {
                name.clone()
            } else {
                format!("{rel}/{name}")
            };
            if entry.file_type().unwrap().is_dir() {
                collect_tree_files(&entry.path(), &rel_path, files);
            } else {
                files.push(rel_path);
            }
        }
    }

    fn read_manifest(root: &Path) -> Vec<(String, String)> {
        let manifest_path = root.join("out/SHA256SUMS");
        let manifest = fs::read_to_string(&manifest_path)
            .unwrap_or_else(|_| panic!("SHA256SUMS must exist at {}", manifest_path.display()));
        assert!(manifest.ends_with('\n'), "manifest must end with a newline");
        manifest
            .lines()
            .enumerate()
            .map(|(i, line)| {
                let (digest, path) = line
                    .split_once("  ")
                    .unwrap_or_else(|| panic!("malformed SHA256SUMS line {}: {line}", i + 1));
                (digest.to_string(), path.to_string())
            })
            .collect()
    }

    #[test]
    fn sha256sums_lists_every_generated_file_except_itself() {
        let tmp = tempdir().unwrap();
        let root = tmp.path();
        scaffold_opencode_source(root);
        write_config(root, OPENCODE_WARN_CONFIG);
        build_local(root).unwrap();
        let entries = read_manifest(root);
        assert!(!entries.is_empty(), "manifest must not be empty");
        let mut manifest_paths = Vec::new();
        for (digest, path) in &entries {
            assert_eq!(digest.len(), 64, "digest for {path} must be sha256 hex");
            assert!(
                digest
                    .chars()
                    .all(|c| c.is_ascii_hexdigit() && !c.is_ascii_uppercase()),
                "digest for {path} must be lowercase hex: {digest}"
            );
            assert_ne!(path, "SHA256SUMS", "manifest must not list itself");
            manifest_paths.push(path.clone());
        }
        let mut sorted = manifest_paths.clone();
        sorted.sort();
        assert_eq!(
            manifest_paths, sorted,
            "manifest entries must be path-sorted"
        );
        let mut tree_files = Vec::new();
        collect_tree_files(&root.join("out"), "", &mut tree_files);
        tree_files.sort();
        assert_eq!(
            manifest_paths, tree_files,
            "SHA256SUMS must cover exactly the generated tree"
        );
        for spot_check in ["skillz-report.json", "claude/skills/example/SKILL.md"] {
            let digest = entries
                .iter()
                .find(|(_, path)| path == spot_check)
                .map(|(digest, _)| digest.clone())
                .unwrap_or_else(|| panic!("manifest must list {spot_check}"));
            let bytes = fs::read(root.join("out").join(spot_check)).unwrap();
            assert_eq!(
                digest,
                hex_sha256(&bytes),
                "digest mismatch for {spot_check}"
            );
        }
    }

    #[test]
    fn verify_sha256sums_passes_on_an_untouched_build() {
        let tmp = tempdir().unwrap();
        let root = tmp.path();
        scaffold_opencode_source(root);
        write_config(root, OPENCODE_WARN_CONFIG);
        build_local(root).unwrap();
        verify_sha256sums(&root.join("out")).unwrap();
    }

    #[test]
    fn verify_sha256sums_detects_a_tampered_file() {
        let tmp = tempdir().unwrap();
        let root = tmp.path();
        scaffold_opencode_source(root);
        write_config(root, OPENCODE_WARN_CONFIG);
        build_local(root).unwrap();
        fs::write(
            root.join("out/claude/skills/example/SKILL.md"),
            "---\nname: example\ndescription: tampered\n---\n",
        )
        .unwrap();
        let err = verify_sha256sums(&root.join("out"))
            .unwrap_err()
            .to_string();
        assert!(err.contains("checksum mismatch"), "{err}");
        assert!(
            err.contains("claude/skills/example/SKILL.md"),
            "error must name the tampered file: {err}"
        );
    }

    #[test]
    fn verify_sha256sums_detects_a_missing_file() {
        let tmp = tempdir().unwrap();
        let root = tmp.path();
        scaffold_opencode_source(root);
        write_config(root, OPENCODE_WARN_CONFIG);
        build_local(root).unwrap();
        fs::remove_file(root.join("out/package.json")).unwrap();
        let err = verify_sha256sums(&root.join("out"))
            .unwrap_err()
            .to_string();
        assert!(err.contains("missing"), "{err}");
        assert!(
            err.contains("package.json"),
            "error must name the missing file: {err}"
        );
    }

    #[test]
    fn verify_sha256sums_fails_when_the_manifest_is_absent() {
        let tmp = tempdir().unwrap();
        let root = tmp.path();
        scaffold_opencode_source(root);
        write_config(root, OPENCODE_WARN_CONFIG);
        build_local(root).unwrap();
        fs::remove_file(root.join("out/SHA256SUMS")).unwrap();
        let err = verify_sha256sums(&root.join("out"))
            .unwrap_err()
            .to_string();
        assert!(err.contains("SHA256SUMS"), "{err}");
    }

    #[test]
    fn workflow_template_has_concurrency_and_pinned_refs() {
        let sha_a = "a".repeat(40);
        let sha_t = "b".repeat(40);
        let w = workflow_template(&sha_a, &sha_t, &SubmoduleCheckout::None);
        assert!(w.contains("group: skillz-publish"));
        assert!(w.contains("cancel-in-progress: true"));
        assert!(w.contains(&format!("dylanOshima/skillz@{sha_a}")));
        assert!(w.contains(&format!("dtolnay/rust-toolchain@{sha_t}")));
        serde_yaml::from_str::<serde_yaml::Value>(&w).unwrap();
    }

    #[test]
    fn action_yml_uses_cargo_publish_without_sed() {
        let a = fs::read_to_string(concat!(env!("CARGO_MANIFEST_DIR"), "/action.yml")).unwrap();
        assert!(a.contains("-- publish"));
        assert!(!a.contains("sed "));
        assert!(!a.contains("--force"));
        assert!(!a.contains("rust-toolchain@stable"));
        serde_yaml::from_str::<serde_yaml::Value>(&a).unwrap();
    }

    #[test]
    fn refresh_pins_injected_sha_and_leaves_config_untouched() {
        let dir = tempfile::tempdir().unwrap();
        let cfg = "version: 1\nsource: claude\ntargets: [claude]\nplugin:\n  name: demo\n  description: d\npaths:\n  source: .\npublish:\n  branch: dist\npolicy:\n  unsupported: warn\n";
        fs::write(dir.path().join("skillz.yaml"), cfg).unwrap();
        let sha = "0123456789abcdef0123456789abcdef01234567";
        refresh_in(dir.path(), None, None, || Ok(sha.to_string())).unwrap();
        let wf = fs::read_to_string(dir.path().join(".github/workflows/skillz.yml")).unwrap();
        assert!(wf.contains(&format!("dylanOshima/skillz@{sha}")));
        assert!(!wf.contains("skillz@v1"));
        assert_eq!(
            fs::read_to_string(dir.path().join("skillz.yaml")).unwrap(),
            cfg
        );
        assert!(dir.path().join("INSTALL.md").exists());
    }

    #[test]
    fn refresh_override_skips_resolver() {
        let dir = tempfile::tempdir().unwrap();
        let cfg = "version: 1\nsource: claude\ntargets: [claude]\nplugin:\n  name: demo\n  description: d\npaths:\n  source: .\npublish:\n  branch: dist\npolicy:\n  unsupported: warn\n";
        fs::write(dir.path().join("skillz.yaml"), cfg).unwrap();
        let sha = "fedcba9876543210fedcba9876543210fedcba98";
        refresh_in(dir.path(), Some(sha), None, || bail!("no network")).unwrap();
        let wf = fs::read_to_string(dir.path().join(".github/workflows/skillz.yml")).unwrap();
        assert!(wf.contains(sha));
    }

    #[test]
    fn refresh_network_failure_without_override_gives_manual_instructions() {
        let dir = tempfile::tempdir().unwrap();
        let err = refresh_in(dir.path(), None, None, || bail!("network down")).unwrap_err();
        let msg = format!("{err:#}");
        assert!(msg.contains("Manual instructions"), "{msg}");
        assert!(msg.contains("--action-ref"), "{msg}");
        assert!(!dir.path().join(".github").exists());
    }

    #[test]
    fn refresh_falls_back_to_env_ref() {
        let dir = tempfile::tempdir().unwrap();
        let cfg = "version: 1\nsource: claude\ntargets: [claude]\nplugin:\n  name: demo\n  description: d\npaths:\n  source: .\npublish:\n  branch: dist\npolicy:\n  unsupported: warn\n";
        fs::write(dir.path().join("skillz.yaml"), cfg).unwrap();
        let sha = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";
        refresh_in(dir.path(), None, Some(sha), || bail!("down")).unwrap();
        let wf = fs::read_to_string(dir.path().join(".github/workflows/skillz.yml")).unwrap();
        assert!(wf.contains(sha));
    }
    #[test]
    fn marketplace_submodules_allowlist_checks_out_only_listed_paths() {
        let dir = tempdir().unwrap();
        let cfg = DRO_MARKETPLACE_CONFIG.replace(
            "  catalog: .claude-plugin/marketplace.json\n",
            "  catalog: .claude-plugin/marketplace.json\n  submodules: [pool-party]\n",
        );
        fs::write(dir.path().join("skillz.yaml"), cfg).unwrap();
        let sha = "d".repeat(40);
        refresh_in(dir.path(), Some(&sha), None, || bail!("unused")).unwrap();
        let wf = fs::read_to_string(dir.path().join(".github/workflows/skillz.yml")).unwrap();
        assert!(!wf.contains("submodules: recursive"), "{wf}");
        assert_eq!(
            wf.matches("      - run: \"git -c url.https://github.com/.insteadOf=git@github.com: submodule update --init -- pool-party\"\n")
                .count(),
            2,
            "{wf}"
        );
        let parsed: serde_yaml::Value = serde_yaml::from_str(&wf).unwrap();
        assert!(parsed.get("jobs").is_some());
    }
    #[test]
    fn marketplace_submodules_rejects_unsafe_paths() {
        for bad in ["../x", "/abs", "-x", "a b", "a//b", ""] {
            let cfg = DRO_MARKETPLACE_CONFIG.replace(
                "  catalog: .claude-plugin/marketplace.json\n",
                &format!("  catalog: .claude-plugin/marketplace.json\n  submodules: [\"{bad}\"]\n"),
            );
            let config: Config = serde_yaml::from_str(&cfg).unwrap();
            let err = validate_marketplace(config.marketplace.as_ref().unwrap(), &config.targets)
                .unwrap_err()
                .to_string();
            assert!(err.contains("marketplace.submodules"), "{bad}: {err}");
        }
    }
    #[test]
    fn refresh_in_marketplace_mode_writes_install_doc_and_recursive_checkout() {
        let dir = tempdir().unwrap();
        fs::write(dir.path().join("skillz.yaml"), DRO_MARKETPLACE_CONFIG).unwrap();
        let sha = "c".repeat(40);
        refresh_in(dir.path(), Some(&sha), None, || bail!("unused")).unwrap();
        let wf = fs::read_to_string(dir.path().join(".github/workflows/skillz.yml")).unwrap();
        assert_eq!(wf.matches("submodules: recursive").count(), 2, "{wf}");
        let doc = fs::read_to_string(dir.path().join("INSTALL.md")).unwrap();
        assert!(doc.contains("# Install dylanoshimas-skills"), "{doc}");
        assert!(
            doc.contains("codex plugin add <plugin>@dylanoshimas-skills"),
            "{doc}"
        );
        assert!(doc.contains("codex-agents/"), "{doc}");
    }

    const DRO_MARKETPLACE_CONFIG: &str = "version: 1\nsource: claude\ntargets: [claude, codex]\nmarketplace:\n  name: dylanoshimas-skills\n  catalog: .claude-plugin/marketplace.json\n  plugins:\n    afk:     { exclude_targets: [codex], reason: \"resumes the Claude CLI after usage-limit reset\" }\n    chronos: { exclude_targets: [codex], reason: \"schedules claude -p and uses CronCreate\" }\npublish:\n  branch: skillz-build\npolicy:\n  unsupported: error\n";

    fn marketplace_err(yaml: &str) -> String {
        let tmp = tempdir().unwrap();
        match serde_yaml::from_str::<Config>(yaml) {
            Err(e) => e.to_string(),
            Ok(c) => validate_config(&c, tmp.path()).unwrap_err().to_string(),
        }
    }

    #[test]
    fn spec_marketplace_config_parses_and_validates_without_paths() {
        let tmp = tempdir().unwrap();
        let config: Config = serde_yaml::from_str(DRO_MARKETPLACE_CONFIG).unwrap();
        validate_config(&config, tmp.path()).unwrap();
        let m = config.marketplace.unwrap();
        assert_eq!(m.name, "dylanoshimas-skills");
        assert_eq!(m.plugins["afk"].exclude_targets, vec![Harness::Codex]);
    }

    #[test]
    fn plugin_and_marketplace_together_fail_validation() {
        let yaml = format!(
            "{DRO_MARKETPLACE_CONFIG}plugin:\n  name: example\n  description: Example\npaths:\n  source: .\n"
        );
        let err = marketplace_err(&yaml);
        assert!(
            err.contains("plugin")
                && err.contains("marketplace")
                && err.contains("mutually exclusive"),
            "{err}"
        );
    }

    #[test]
    fn neither_plugin_nor_marketplace_fails_validation() {
        let err = marketplace_err("version: 1\nsource: claude\ntargets: [claude]\n");
        assert!(
            err.contains("plugin") && err.contains("marketplace"),
            "{err}"
        );
    }

    #[test]
    fn plugin_without_paths_fails_validation_naming_paths() {
        let err = marketplace_err(
            "version: 1\nsource: claude\ntargets: [claude]\nplugin:\n  name: example\n  description: Example\n",
        );
        assert!(err.contains("paths"), "{err}");
    }

    #[test]
    fn marketplace_without_catalog_fails_naming_catalog() {
        let err = marketplace_err(
            "version: 1\nsource: claude\ntargets: [claude]\nmarketplace:\n  name: m\n",
        );
        assert!(err.contains("catalog"), "{err}");
    }

    #[test]
    fn marketplace_unknown_key_fails_naming_the_key() {
        let err = marketplace_err(
            "version: 1\nsource: claude\ntargets: [claude]\nmarketplace:\n  name: m\n  catalog: c.json\n  bogus: 1\n",
        );
        assert!(err.contains("bogus"), "{err}");
        let err = marketplace_err(
            "version: 1\nsource: claude\ntargets: [claude]\nmarketplace:\n  name: m\n  catalog: c.json\n  plugins:\n    a: { bogus: 1 }\n",
        );
        assert!(err.contains("bogus"), "{err}");
    }

    #[test]
    fn exclude_targets_without_reason_fails_naming_the_field() {
        let err = marketplace_err(
            "version: 1\nsource: claude\ntargets: [claude, codex]\nmarketplace:\n  name: m\n  catalog: c.json\n  plugins:\n    afk: { exclude_targets: [codex] }\n",
        );
        assert!(err.contains("marketplace.plugins.afk.reason"), "{err}");
    }

    #[test]
    fn exclude_targets_naming_target_not_in_targets_fails() {
        let err = marketplace_err(
            "version: 1\nsource: claude\ntargets: [claude]\nmarketplace:\n  name: m\n  catalog: c.json\n  plugins:\n    afk: { exclude_targets: [codex], reason: r }\n",
        );
        assert!(
            err.contains("marketplace.plugins.afk.exclude_targets") && err.contains("codex"),
            "{err}"
        );
    }

    const CLAUDE_CODEX_CONFIG: &str = "version: 1\nsource: claude\ntargets: [claude, codex]\nplugin:\n  name: example\n  description: Example\npaths:\n  source: .\n  skills: skills\n";

    fn write_file(root: &Path, rel: &str, text: &str) {
        let path = root.join(rel);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, text).unwrap();
    }

    fn scaffold_full_claude_plugin(root: &Path) {
        write_file(
            root,
            "skills/runner/SKILL.md",
            "---\nname: runner\ndescription: Runs\n---\nRun `${CLAUDE_PLUGIN_ROOT}/scripts/run.sh`.\nUse subagent_type: \"example:helper\".\n",
        );
        write_file(root, "scripts/run.sh", "#!/bin/sh\necho hi\n");
        write_file(
            root,
            "agents/helper.md",
            "---\nname: helper\ndescription: Helps out\nmodel: sonnet\n---\nYou help.\n",
        );
        write_file(
            root,
            "commands/go.md",
            "---\ndescription: Go somewhere\n---\nGo to $ARGUMENTS.\n",
        );
        write_file(
            root,
            "hooks/hooks.json",
            r#"{"hooks":{"Stop":[{"hooks":[{"type":"command","command":"${CLAUDE_PLUGIN_ROOT}/scripts/run.sh"}]}]}}"#,
        );
    }

    #[test]
    fn claude_source_codex_target_converts_full_plugin() {
        let tmp = tempdir().unwrap();
        let root = tmp.path();
        scaffold_full_claude_plugin(root);
        write_config(root, CLAUDE_CODEX_CONFIG);
        build_local(root).unwrap();
        let codex = root.join("out/codex");
        assert!(codex.join("scripts/run.sh").is_file());
        let skill = fs::read_to_string(codex.join("skills/runner/SKILL.md")).unwrap();
        assert!(skill.contains("<plugin-root>/scripts/run.sh"), "{skill}");
        assert!(!skill.contains("${CLAUDE_PLUGIN_ROOT}"));
        assert!(skill.contains("agent_type: \"example-helper\""), "{skill}");
        let agent: toml::Value =
            toml::from_str(&fs::read_to_string(codex.join("agents/example-helper.toml")).unwrap())
                .unwrap();
        assert_eq!(agent["name"].as_str(), Some("example-helper"));
        let command = fs::read_to_string(codex.join("skills/go/SKILL.md")).unwrap();
        assert!(command.contains("description: Go somewhere") && !command.contains("$ARGUMENTS"));
        let manifest = read_json(&codex.join(".codex-plugin/plugin.json"));
        assert_eq!(manifest["name"], "example");
        assert_eq!(manifest["description"], "Example");
        assert_eq!(manifest["skills"], "./skills");
        assert_eq!(
            manifest["hooks"]["Stop"][0]["hooks"][0]["command"],
            "${CLAUDE_PLUGIN_ROOT}/scripts/run.sh"
        );
        assert!(!codex.join("commands").exists() && !codex.join("hooks").exists());
        let report = read_report(root);
        let codex_report = &report["per_target"][1];
        assert_eq!(codex_report["harness"], "codex");
        assert_eq!(codex_report["compatibility"], "portable");
    }

    #[test]
    fn claude_only_tool_fails_error_policy_until_overridden() {
        let tmp = tempdir().unwrap();
        let root = tmp.path();
        write_file(
            root,
            "skills/ask/SKILL.md",
            "---\nname: ask\ndescription: Asks\n---\nUse AskUserQuestion to confirm.\n",
        );
        write_config(root, CLAUDE_CODEX_CONFIG);
        let err = build_local(root).unwrap_err().to_string();
        assert!(
            err.contains("codex")
                && err.contains("AskUserQuestion")
                && err.contains("skills/ask/SKILL.md"),
            "{err}"
        );
        assert!(err.contains("overrides/codex/skills/ask/SKILL.md"), "{err}");

        write_file(
            root,
            "overrides/codex/skills/ask/SKILL.md",
            "---\nname: ask\ndescription: Asks\n---\nAsk the user in chat to confirm.\n",
        );
        build_local(root).unwrap();
        let skill = fs::read_to_string(root.join("out/codex/skills/ask/SKILL.md")).unwrap();
        assert!(skill.contains("Ask the user in chat"));
        let report = read_report(root);
        assert_eq!(report["per_target"][1]["compatibility"], "portable");
    }

    #[test]
    fn unsupported_hook_degrades_codex_under_warn() {
        let tmp = tempdir().unwrap();
        let root = tmp.path();
        scaffold_claude_source(root);
        write_file(
            root,
            "hooks/hooks.json",
            r#"{"hooks":{"Stop":[{"hooks":[{"type":"prompt","prompt":"x"}]}]}}"#,
        );
        write_config(root, CLAUDE_WARN_CONFIG);
        build_local(root).unwrap();
        let report = read_report(root);
        let codex = &report["per_target"][1];
        assert_eq!(codex["compatibility"], "degraded");
        assert_eq!(codex["degraded_features"][0], "hooks");
        assert!(
            codex["diagnostics"][0]
                .as_str()
                .unwrap()
                .contains("hooks/hooks.json")
        );
        let manifest = read_json(&root.join("out/codex/.codex-plugin/plugin.json"));
        assert!(manifest.get("hooks").is_none());
    }
}
