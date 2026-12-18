//! `skillz publish` (spec §5): build once, then commit the generated tree to
//! the distribution branch through an isolated, detached git worktree. The
//! tree is staged with a plain `git add -A`, asserted free of untracked and
//! ignored residue, re-verified against `SHA256SUMS` from the committed tree,
//! and pushed fast-forward only. A non-fast-forward rejection re-applies the
//! same tree onto the new tip, at most `MAX_ATTEMPTS` times. Never force-pushes.

use anyhow::{Context, Result, bail};
use std::cell::RefCell;
use std::collections::BTreeSet;
use std::env;
use std::fs;
use std::path::Path;
use std::process::{Command, Output};

use crate::cli::PublishArgs;
use crate::project::{self, BuildEnv, SHA256SUMS_FILE};

pub(crate) const MAX_ATTEMPTS: u32 = 3;

const BOT_NAME: &str = "github-actions[bot]";
const BOT_EMAIL: &str = "41898282+github-actions[bot]@users.noreply.github.com";

/// Every git invocation `publish` makes goes through here: it is recorded so
/// tests can audit the full argv history, and any force-push spelling is
/// refused before git ever runs.
#[derive(Default)]
pub(crate) struct Git {
    log: RefCell<Vec<Vec<String>>>,
    identity: RefCell<Vec<(&'static str, &'static str)>>,
}

impl Git {
    #[cfg(test)]
    pub(crate) fn invocations(&self) -> Vec<Vec<String>> {
        self.log.borrow().clone()
    }

    fn raw(&self, dir: &Path, args: &[&str]) -> Result<Output> {
        refuse_force_push(args)?;
        self.log
            .borrow_mut()
            .push(args.iter().map(|a| a.to_string()).collect());
        let mut command = Command::new("git");
        command.args(args).current_dir(dir);
        for (key, value) in self.identity.borrow().iter() {
            command.env(key, value);
        }
        command
            .output()
            .with_context(|| format!("spawn git {}", args.join(" ")))
    }

    fn run(&self, dir: &Path, args: &[&str]) -> Result<String> {
        let output = self.raw(dir, args)?;
        if !output.status.success() {
            bail!(
                "git {} failed: {}",
                args.join(" "),
                String::from_utf8_lossy(&output.stderr).trim()
            );
        }
        Ok(String::from_utf8_lossy(&output.stdout).into_owned())
    }
}

/// Fail closed on any force-push spelling: `--force`, `--force-with-lease`,
/// `--force-if-includes`, `-f` (alone or bundled), `--mirror`, or a `+refspec`.
fn refuse_force_push(args: &[&str]) -> Result<()> {
    if args.first() != Some(&"push") {
        return Ok(());
    }
    for arg in &args[1..] {
        let forced = arg.starts_with("--force")
            || *arg == "--mirror"
            || arg.starts_with('+')
            || (arg.starts_with('-') && !arg.starts_with("--") && arg.contains('f'));
        if forced {
            bail!("refusing to force-push (argument {arg:?}); skillz never force-pushes");
        }
    }
    Ok(())
}

pub fn publish(args: &PublishArgs) -> Result<()> {
    let cwd = env::current_dir().context("failed to determine project directory")?;
    let git = Git::default();
    let sha = publish_in(
        &cwd,
        &args.config,
        &args.remote,
        &BuildEnv::from_env(),
        &git,
        &mut |_| Ok(()),
    )?;
    println!("Published {sha}");
    Ok(())
}

enum Attempt {
    Pushed(String),
    Rejected,
}

/// Build into a scratch directory, then publish the tree to `remote`.
/// `before_push` runs right before each push with the 1-based attempt number
/// (tests use it to inject a competing tip). Returns the pushed commit SHA.
pub(crate) fn publish_in(
    cwd: &Path,
    config: &Path,
    remote: &str,
    env: &BuildEnv,
    git: &Git,
    before_push: &mut dyn FnMut(u32) -> Result<()>,
) -> Result<String> {
    let scratch = tempfile::tempdir().context("create publish scratch directory")?;
    let build_dir = scratch.path().join("build");
    let built = project::build_tree(cwd, config, &build_dir, env)?;
    project::verify_sha256sums(&build_dir).context("built tree failed SHA256SUMS verification")?;
    let message = format!("build(skillz): {}", built.source_commit);
    if !git.raw(cwd, &["config", "user.email"])?.status.success() {
        *git.identity.borrow_mut() = vec![
            ("GIT_AUTHOR_NAME", BOT_NAME),
            ("GIT_AUTHOR_EMAIL", BOT_EMAIL),
            ("GIT_COMMITTER_NAME", BOT_NAME),
            ("GIT_COMMITTER_EMAIL", BOT_EMAIL),
        ];
    }
    for attempt in 1..=MAX_ATTEMPTS {
        let worktree = scratch.path().join(format!("worktree-{attempt}"));
        let verify = scratch.path().join(format!("verify-{attempt}"));
        let result = publish_attempt(
            git,
            cwd,
            remote,
            &built.branch,
            &build_dir,
            &worktree,
            &verify,
            &message,
            &mut || before_push(attempt),
        );
        // Drop the worktree without `--force`: remove the directory, then
        // let git prune its administrative entry.
        if worktree.exists() {
            let _ = fs::remove_dir_all(&worktree);
        }
        let _ = git.raw(cwd, &["worktree", "prune"]);
        match result? {
            Attempt::Pushed(sha) => return Ok(sha),
            Attempt::Rejected => {
                eprintln!(
                    "push of {} rejected as non-fast-forward (attempt {attempt}/{MAX_ATTEMPTS})",
                    built.branch
                );
            }
        }
    }
    let competing =
        remote_tip(git, cwd, remote, &built.branch)?.unwrap_or_else(|| "<branch deleted>".into());
    bail!(
        "publish to {remote}/{} rejected {MAX_ATTEMPTS} times; competing tip {competing}",
        built.branch
    )
}

fn remote_tip(git: &Git, cwd: &Path, remote: &str, branch: &str) -> Result<Option<String>> {
    let refname = format!("refs/heads/{branch}");
    let out = git.run(cwd, &["ls-remote", remote, &refname])?;
    Ok(out
        .lines()
        .find(|line| line.split_whitespace().nth(1) == Some(refname.as_str()))
        .and_then(|line| line.split_whitespace().next())
        .map(str::to_string))
}

#[allow(clippy::too_many_arguments)]
fn publish_attempt(
    git: &Git,
    cwd: &Path,
    remote: &str,
    branch: &str,
    build_dir: &Path,
    worktree: &Path,
    verify: &Path,
    message: &str,
    before_push: &mut dyn FnMut() -> Result<()>,
) -> Result<Attempt> {
    let wt = worktree.to_str().context("non-UTF-8 scratch path")?;
    let refname = format!("refs/heads/{branch}");
    let tip = match remote_tip(git, cwd, remote, branch)? {
        Some(_) => {
            git.run(cwd, &["fetch", "--no-tags", remote, &refname])?;
            let tip = git
                .run(cwd, &["rev-parse", "--verify", "FETCH_HEAD^{commit}"])?
                .trim()
                .to_string();
            git.run(cwd, &["worktree", "add", "--detach", wt, &tip])?;
            Some(tip)
        }
        None => {
            // First publish: an orphan commit. A detached, unchecked-out
            // worktree with an emptied index stands in for `--orphan`
            // without creating any local branch in the source checkout.
            git.run(
                cwd,
                &["worktree", "add", "--detach", "--no-checkout", wt, "HEAD"],
            )?;
            git.run(worktree, &["read-tree", "--empty"])?;
            None
        }
    };

    empty_worktree(worktree)?;
    copy_tree(build_dir, worktree)?;
    git.run(worktree, &["add", "-A"])?;
    let status = git.run(
        worktree,
        &[
            "status",
            "--porcelain",
            "--ignored",
            "--untracked-files=all",
        ],
    )?;
    let residue: Vec<&str> = status
        .lines()
        .filter(|line| line.starts_with("??") || line.starts_with("!!"))
        .collect();
    if !residue.is_empty() {
        bail!(
            "distribution tree contains untracked or ignored files that would not be published: {}",
            residue.join(", ")
        );
    }
    let tree = git.run(worktree, &["write-tree"])?.trim().to_string();
    let mut commit_args = vec!["commit-tree", tree.as_str()];
    if let Some(tip) = &tip {
        commit_args.extend(["-p", tip.as_str()]);
    }
    commit_args.extend(["-m", message]);
    let commit = git.run(worktree, &commit_args)?.trim().to_string();
    git.run(worktree, &["reset", "--soft", &commit])?;
    let status = git.run(
        worktree,
        &[
            "status",
            "--porcelain",
            "--ignored",
            "--untracked-files=all",
        ],
    )?;
    if !status.trim().is_empty() {
        bail!(
            "distribution worktree is not clean after commit: {}",
            status.trim()
        );
    }
    verify_committed_tree(git, worktree, &commit, verify)?;

    before_push()?;
    let push = git.raw(
        cwd,
        &[
            "push",
            "--porcelain",
            remote,
            &format!("{commit}:{refname}"),
        ],
    )?;
    if push.status.success() {
        return Ok(Attempt::Pushed(commit));
    }
    let detail = format!(
        "{}{}",
        String::from_utf8_lossy(&push.stdout),
        String::from_utf8_lossy(&push.stderr)
    );
    if detail.contains("[rejected]")
        || detail.contains("non-fast-forward")
        || detail.contains("fetch first")
    {
        return Ok(Attempt::Rejected);
    }
    bail!("git push failed: {}", detail.trim())
}

/// Re-hash the committed tree, not the worktree: export the commit and
/// verify it against its own SHA256SUMS, and require the commit to contain
/// exactly the manifest's files plus the manifest itself.
fn verify_committed_tree(git: &Git, worktree: &Path, commit: &str, verify: &Path) -> Result<()> {
    fs::create_dir_all(verify)?;
    let names = git.run(worktree, &["ls-tree", "-r", "--name-only", "-z", commit])?;
    for path in names.split('\0').filter(|p| !p.is_empty()) {
        let blob = git.raw(worktree, &["cat-file", "blob", &format!("{commit}:{path}")])?;
        if !blob.status.success() {
            bail!("cannot read committed {path}");
        }
        let dest = verify.join(path);
        if let Some(parent) = dest.parent() {
            fs::create_dir_all(parent)?;
        }
        fs::write(&dest, blob.stdout)?;
    }
    let committed: BTreeSet<&str> = names.split('\0').filter(|p| !p.is_empty()).collect();
    let manifest = fs::read_to_string(verify.join(SHA256SUMS_FILE))
        .with_context(|| format!("committed tree has no {SHA256SUMS_FILE}"))?;
    let mut expected: BTreeSet<&str> = manifest
        .lines()
        .filter_map(|line| line.split_once("  ").map(|(_, path)| path))
        .collect();
    expected.insert(SHA256SUMS_FILE);
    if committed != expected {
        let extra: Vec<_> = committed.difference(&expected).collect();
        let missing: Vec<_> = expected.difference(&committed).collect();
        bail!(
            "committed tree does not match {SHA256SUMS_FILE}: extra {extra:?}, missing {missing:?}"
        );
    }
    project::verify_sha256sums(verify).context("committed tree failed SHA256SUMS verification")
}

fn empty_worktree(worktree: &Path) -> Result<()> {
    for entry in fs::read_dir(worktree)? {
        let entry = entry?;
        if entry.file_name() == ".git" {
            continue;
        }
        let path = entry.path();
        if entry.file_type()?.is_dir() {
            fs::remove_dir_all(&path)?;
        } else {
            fs::remove_file(&path)?;
        }
    }
    Ok(())
}

fn copy_tree(from: &Path, to: &Path) -> Result<()> {
    fs::create_dir_all(to)?;
    for entry in fs::read_dir(from)? {
        let entry = entry?;
        let dst = to.join(entry.file_name());
        let ty = entry.file_type()?;
        if ty.is_dir() {
            copy_tree(&entry.path(), &dst)?;
        } else if ty.is_file() {
            fs::copy(entry.path(), &dst)
                .with_context(|| format!("copy {}", entry.path().display()))?;
        } else {
            bail!(
                "unsupported file type in build output: {}",
                entry.path().display()
            );
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::TempDir;

    const CONFIG: &str = "version: 1\nsource: claude\ntargets: [claude, codex]\nplugin:\n  name: example\n  description: Example\npaths:\n  source: .\n  skills: skills\n";
    const BRANCH: &str = "skillz-build";

    fn sh(dir: &Path, args: &[&str]) -> String {
        let output = Command::new("git")
            .args([
                "-c",
                "user.email=t@example.com",
                "-c",
                "user.name=t",
                "-c",
                "init.defaultBranch=main",
            ])
            .args(args)
            .current_dir(dir)
            .output()
            .unwrap();
        assert!(
            output.status.success(),
            "git {:?} failed: {}",
            args,
            String::from_utf8_lossy(&output.stderr)
        );
        String::from_utf8(output.stdout).unwrap().trim().to_string()
    }

    struct Fixture {
        tmp: TempDir,
    }

    impl Fixture {
        fn new() -> Self {
            let tmp = tempfile::tempdir().unwrap();
            let bare = tmp.path().join("remote.git");
            let src = tmp.path().join("src");
            fs::create_dir_all(&bare).unwrap();
            fs::create_dir_all(src.join("skills/example")).unwrap();
            sh(&bare, &["init", "--bare", "-q"]);
            sh(&src, &["init", "-q"]);
            fs::write(
                src.join("skills/example/SKILL.md"),
                "---\nname: example\ndescription: test\n---\n",
            )
            .unwrap();
            fs::write(src.join("skillz.yaml"), CONFIG).unwrap();
            // Plugin repos commonly ignore harness dot-dirs; that must not
            // leak into the distribution tree.
            fs::write(src.join(".gitignore"), ".claude-plugin/\n.agents/\n").unwrap();
            sh(&src, &["add", "-A"]);
            sh(&src, &["commit", "-q", "-m", "init"]);
            sh(&src, &["remote", "add", "origin", bare.to_str().unwrap()]);
            Fixture { tmp }
        }
        fn src(&self) -> std::path::PathBuf {
            self.tmp.path().join("src")
        }
        fn bare(&self) -> std::path::PathBuf {
            self.tmp.path().join("remote.git")
        }
        fn publish(&self, git: &Git, hook: &mut dyn FnMut(u32) -> Result<()>) -> Result<String> {
            publish_in(
                &self.src(),
                Path::new("skillz.yaml"),
                "origin",
                &BuildEnv::local(),
                git,
                hook,
            )
        }
        fn remote(&self, args: &[&str]) -> String {
            sh(&self.bare(), args)
        }
        fn commit_source_change(&self, n: u32) {
            fs::write(
                self.src().join("skills/example/SKILL.md"),
                format!("---\nname: example\ndescription: test {n}\n---\n"),
            )
            .unwrap();
            sh(&self.src(), &["commit", "-q", "-am", "change"]);
        }
        /// Push a competing commit onto the remote distribution branch from
        /// an independent clone, as a concurrent publisher would.
        fn push_competitor(&self, n: u32) -> String {
            let other = self.tmp.path().join(format!("competitor-{n}"));
            sh(
                self.tmp.path(),
                &[
                    "clone",
                    "-q",
                    "-b",
                    BRANCH,
                    self.bare().to_str().unwrap(),
                    other.to_str().unwrap(),
                ],
            );
            fs::write(other.join("competitor.txt"), format!("{n}\n")).unwrap();
            sh(&other, &["add", "-A"]);
            sh(&other, &["commit", "-q", "-m", "competitor"]);
            sh(&other, &["push", "-q", "origin", BRANCH]);
            sh(&other, &["rev-parse", "HEAD"])
        }
    }

    fn assert_never_forced(git: &Git) {
        for args in git.invocations() {
            assert!(refuse_force_push(&refs(&args)).is_ok(), "forced: {args:?}");
            assert!(
                !args.iter().any(|a| a.starts_with("--force") || a == "-f"),
                "force flag passed: {args:?}"
            );
        }
        assert!(
            git.invocations().iter().any(|a| a[0] == "push"),
            "expected at least one push"
        );
    }

    fn refs(args: &[String]) -> Vec<&str> {
        args.iter().map(String::as_str).collect()
    }

    #[test]
    fn first_publish_creates_the_branch_with_the_built_tree() {
        let fx = Fixture::new();
        let git = Git::default();
        let sha = fx.publish(&git, &mut |_| Ok(())).unwrap();

        assert_eq!(fx.remote(&["rev-parse", BRANCH]), sha);
        assert_eq!(fx.remote(&["rev-list", "--count", BRANCH]), "1");
        let head = sh(&fx.src(), &["rev-parse", "HEAD"]);
        assert_eq!(
            fx.remote(&["log", "-1", "--format=%s", BRANCH]),
            format!("build(skillz): {head}")
        );
        let files = fx.remote(&["ls-tree", "-r", "--name-only", BRANCH]);
        for expected in [
            "SHA256SUMS",
            "skillz-report.json",
            ".claude-plugin/marketplace.json",
            "claude/.claude-plugin/plugin.json",
        ] {
            assert!(
                files.lines().any(|l| l == expected),
                "missing {expected}: {files}"
            );
        }
        assert!(
            !files
                .lines()
                .any(|l| l == "skillz.yaml" || l == ".gitignore")
        );
        // No local branch or lingering worktree in the source checkout.
        assert_eq!(sh(&fx.src(), &["branch", "--list", BRANCH]), "");
        assert_eq!(sh(&fx.src(), &["worktree", "list"]).lines().count(), 1);
        assert_never_forced(&git);
    }

    #[test]
    fn second_publish_appends_one_commit() {
        let fx = Fixture::new();
        let first = fx.publish(&Git::default(), &mut |_| Ok(())).unwrap();
        fx.commit_source_change(1);
        let git = Git::default();
        let second = fx.publish(&git, &mut |_| Ok(())).unwrap();

        assert_eq!(fx.remote(&["rev-list", "--count", BRANCH]), "2");
        assert_eq!(fx.remote(&["rev-parse", BRANCH]), second);
        assert_eq!(fx.remote(&["rev-parse", &format!("{second}^")]), first);
        let skill = fx.remote(&["show", &format!("{BRANCH}:claude/skills/example/SKILL.md")]);
        assert!(skill.contains("test 1"), "{skill}");
        assert_never_forced(&git);
    }

    #[test]
    fn ignored_file_in_the_distribution_tree_fails_publish() {
        let fx = Fixture::new();
        // Worktrees share the source repo's info/exclude: a pattern there
        // makes a generated file silently unstageable unless detected.
        fs::write(fx.src().join(".git/info/exclude"), "skillz-report.json\n").unwrap();
        let git = Git::default();
        let err = fx.publish(&git, &mut |_| Ok(())).unwrap_err();
        let msg = format!("{err:#}");
        assert!(
            msg.contains("ignored") && msg.contains("skillz-report.json"),
            "{msg}"
        );
        assert_eq!(fx.remote(&["branch", "--list", BRANCH]), "");
        assert!(!git.invocations().iter().any(|a| a[0] == "push"));
    }

    #[test]
    fn competing_tip_resolves_via_retry_within_three_attempts() {
        let fx = Fixture::new();
        fx.publish(&Git::default(), &mut |_| Ok(())).unwrap();
        fx.commit_source_change(2);
        let git = Git::default();
        let mut competitor = None;
        let mut attempts = 0;
        let sha = fx
            .publish(&git, &mut |attempt| {
                attempts = attempt;
                if attempt == 1 {
                    competitor = Some(fx.push_competitor(attempt));
                }
                Ok(())
            })
            .unwrap();

        assert_eq!(attempts, 2);
        assert!(attempts <= MAX_ATTEMPTS);
        assert_eq!(fx.remote(&["rev-parse", BRANCH]), sha);
        assert_eq!(
            fx.remote(&["rev-parse", &format!("{sha}^")]),
            competitor.unwrap(),
            "retry must build on the competing tip, not replace it"
        );
        let files = fx.remote(&["ls-tree", "-r", "--name-only", BRANCH]);
        assert!(!files.lines().any(|l| l == "competitor.txt"), "{files}");
        let skill = fx.remote(&["show", &format!("{BRANCH}:claude/skills/example/SKILL.md")]);
        assert!(skill.contains("test 2"), "{skill}");
        assert_never_forced(&git);
    }

    #[test]
    fn persistent_competition_fails_after_three_attempts_naming_the_competing_tip() {
        let fx = Fixture::new();
        fx.publish(&Git::default(), &mut |_| Ok(())).unwrap();
        let git = Git::default();
        let mut last = String::new();
        let mut calls = 0;
        let err = fx
            .publish(&git, &mut |attempt| {
                calls += 1;
                last = fx.push_competitor(attempt);
                Ok(())
            })
            .unwrap_err();
        assert_eq!(calls, MAX_ATTEMPTS);
        let msg = format!("{err:#}");
        assert!(msg.contains(&last), "competing sha {last} not named: {msg}");
        assert_eq!(fx.remote(&["rev-parse", BRANCH]), last);
        assert_never_forced(&git);
    }

    #[test]
    fn force_push_spellings_are_refused() {
        for args in [
            vec!["push", "--force", "origin", "x"],
            vec!["push", "-f", "origin", "x"],
            vec!["push", "-qf", "origin", "x"],
            vec!["push", "--force-with-lease", "origin", "x"],
            vec!["push", "--mirror", "origin"],
            vec!["push", "origin", "+abc:refs/heads/x"],
        ] {
            assert!(refuse_force_push(&args).is_err(), "{args:?}");
        }
        assert!(refuse_force_push(&["push", "--porcelain", "origin", "a:refs/heads/b"]).is_ok());
        assert!(refuse_force_push(&["fetch", "+refs/heads/x:refs/remotes/o/x"]).is_ok());
    }
}
