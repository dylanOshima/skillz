# Workstream A — Fail-Closed Distribution: Design Spec

- **Date:** 2026-09-22
- **Status:** approved design, pending spec review
- **Source:** Round-2 adversarial review of `ai-brain/1-projects/skillz/plans/2026-09-10-cross-harness-transpiler.md` (2026-09-16), findings C1–C4, H10, M16
- **Repo:** `~/Documents/code/llms/skillz`
- **Out of scope (later workstreams):** B (tier semantics, source discovery, overrides, validator wiring), C (lockfile, update-flow test, OpenCode docs), D (default-branch discovery, trigger model, multi-plugin), E (hook model)

## Goal

Make skillz's distribution path fail-closed: degradation is impossible to publish silently, the generated-branch publish is race-free and verified, every published build carries provenance, generated workflows pin immutable refs, and the documentation describes only what ships.

## Background

The round-2 adversarial review (verified against this checkout) found the shipped defaults invert the plan's fail-closed rule (`default_unsupported() == "warn"`, `src/project.rs`), the publish path can race and regress the `skillz-build` tip, workflows pin mutable `@v1`/`@stable` refs, the report carries no provenance and `SHA256SUMS` does not exist, the documented config schema does not parse against the shipped structs, and the publish choreography re-parses config with `sed` and stages via a hardcoded force-add allowlist. Additionally: `@v1` is a manually-moved tag with no release workflow, and lockfile preservation was silently regressed in commit `2aa30ac` (recorded for workstream C).

## Decisions (recorded from brainstorming, 2026-09-22)

1. **Action pinning:** generated workflows pin the full commit SHA of the skillz action and the Rust toolchain. Upgrades are explicit via a new `skillz refresh` subcommand that rewrites only the workflow/INSTALL docs, never `skillz.yaml`. The build always records the resolved action ref in the report.
2. **Degradation surfacing:** explicit `warn` publishes with degradation visible in three places — per-target report fields, an INSTALL.md compatibility block, and a suffix on generated plugin/marketplace descriptions. Release-tag builds refuse `warn` entirely (error-only).
3. **Supported pairs (M16):** all six source→target pairs are portable-skills best-effort; Claude↔Codex manifest synthesis is the maintained core; OpenCode is a verified-workaround target (manual clone + `file://`) with a defined exit path when its Git-package installer stabilizes.
4. **Publish ownership:** Rust-owned publish (`skillz publish`), not bash hardening — single config parse, testable verification, no sed, no force-add allowlist.

## Design

### 1. Config and defaults (C1, C4)

- `default_unsupported()` returns `"error"`; `"warn"` remains a valid explicit choice.
- `#[serde(deny_unknown_fields)]` on `Config`, `Plugin`, `Paths`, `Publish`, `Policy` — unknown keys fail with the offending key named in the error. No `flatten` is used, so this is supported.
- Tag guard: when `GITHUB_REF_TYPE == "tag"` and policy is `warn`, build fails with remediation text ("release-tag builds are error-only; fix the diagnostics or provide overrides").
- Schema is otherwise unchanged; the shipped schema (`paths.source`, `paths.skills`, `plugin.*`, `publish.branch`, `policy.unsupported`) becomes the only documented schema.

### 2. Degradation surfacing (C1)

- Report v2 replaces the flat `compatibility` string (schema in §4).
- When `warn`: generated Claude/Codex `plugin.json` descriptions and both marketplace catalog entries gain the suffix `" (skills-only build: <omitted-features> omitted — see skillz-report.json)"`, where omitted-features is the per-target degraded list.
- `INSTALL.md` (written by `init`, preserved by `refresh`) gains a static "Compatibility" block: explains tiers, states that current-build state lives in `skillz-report.json` on the distribution branch, and links the report.
- OpenCode packages for a `warn` build get an appended `## Compatibility` section on the *generated* README copy only (the source README is never modified); workstream C extends the content, A only adds the mechanism.

### 3. Provenance and checksums (C3)

- Add the `sha2` crate. `skillz build` walks the generated tree and writes `SHA256SUMS` covering every file except `SHA256SUMS` itself.
- Report v2 records `source_commit` (env `GITHUB_SHA`, else `git rev-parse HEAD`, else `"unknown"`) and `action_ref` (env `GITHUB_ACTION_REF`, else `"local"`).
- New `.github/workflows/release.yml` in the skillz repo: on tag push `v*` → run tests → move major tag `v1` to the tagged commit only after tests pass. No build-time SHA embedding (the composite action compiles on the runner; no build.rs).
- `skillz refresh`: resolves the latest skillz release commit via the GitHub API (`/repos/dylanOshima/skillz/releases/latest`), falls back to `GITHUB_ACTION_REF` in action context, and accepts `--action-ref <sha>` for manual/offline use; rewrites `.github/workflows/skillz.yml` and `INSTALL.md` without touching `skillz.yaml`. Network failure with no flag → clear error and manual instructions.

### 4. Report v2 (C1, C3)

```json
{
  "version": 2,
  "source": "opencode",
  "targets": ["claude", "codex", "opencode"],
  "source_commit": "<40-char sha>",
  "action_ref": "<40-char sha | 'local'>",
  "per_target": [
    {
      "harness": "claude",
      "compatibility": "portable | degraded",
      "degraded_features": ["commands", "agents", "hooks"],
      "diagnostics": ["opencode runtime, agents and commands require a claude override"]
    }
  ],
  "checksums": "SHA256SUMS"
}
```

### 5. Rust-owned publish (C2, H10)

New subcommand `skillz publish` (wraps build; action `mode: publish` maps to it):

1. Load and validate config once (same parser as `init`/`build`).
2. Run the build into a temp directory.
3. Isolated worktree: `git worktree add --detach <tmp> <branch>` for subsequent publishes; for first publish `git worktree add --orphan <tmp> <branch>` (git ≥ 2.42; verify CI runner version, fall back to an empty-tree commit if older). The source checkout's untracked/ignored residue cannot enter the staging area; no source-repo `.gitignore` is present.
4. Empty the worktree, copy build output in, `git add -A` (deterministic — no allowlist, no `--force`).
5. Assert `git status --porcelain` is empty (nothing untracked or ignored inside the distribution tree) and verify every file against `SHA256SUMS` (re-hash committed tree).
6. Commit `build(skillz): <source_commit>`, then push.
7. Non-fast-forward rejection → re-fetch, re-apply the same tree onto the new tip, re-verify, re-push; at most 3 attempts, then fail with the competing SHA named. Never force-push.
8. Workflow template gains `concurrency: { group: skillz-publish, cancel-in-progress: true }` — latest-wins for a derived branch (pattern already used in skillz's own `cli-rebuild.yml`). The loop guard remains the `push.branches: [main]` filter; generated-branch pushes never match it.
9. `action.yml`: toolchain pinned to a full SHA; publish step replaced by `cargo run -- publish`; the sed branch-parse and force-add loop are deleted.

### 6. Documentation and declaration (C4, M16)

- Vault plan (`2026-09-10-cross-harness-transpiler.md`): Repository contract, Installation contract, and Workflow sections rewritten to the shipped schema and verified commands; OpenCode `file://` documented as *the* install path with `github:` syntax marked blocked-by-installer; design-intent sections (six-pair adapter table, hook extension) carry explicit "design intent — not implemented" labels; answered open questions retired (fixture = orchestra; branch = skillz-build).
- `README.md` + plan gain the supported-pairs declaration from Decision 3, including the exit path for OpenCode workaround status.
- `deny_unknown_fields` makes future doc drift fail at build time.

## Testing

- Unit: config rejection of unknown fields (per struct, with key names in errors); `warn`-on-tag refusal via injected env; report v2 serialization; description suffix present only under `warn`; `SHA256SUMS` covers full tree and excludes itself; checksum verification catches a tampered file.
- Publish integration (tempdir bare repos, no network): first publish creates orphan branch; second appends; injected ignored file in the tree → publish fails; simulated competing tip → retry succeeds within 3 attempts and the final tip contains the latest tree.
- Template: generated workflow contains pinned SHAs and the concurrency block; `refresh` rewrites workflow/INSTALL but not `skillz.yaml`.
- Acceptance (real): re-onboard orchestra via `skillz refresh`; push; the live workflow publishes; `skillz-build` carries report v2 with `source_commit`/`action_ref`/per-target degraded lists, `SHA256SUMS` verifies clean, and the marketplace description shows the degradation suffix.

## Acceptance criteria

1. `cargo test` green with the new suites.
2. A `warn` build cannot publish without the three-surface surfacing; a tag-triggered `warn` build cannot publish at all.
3. Two competing publishes cannot corrupt or regress `skillz-build`; the pushed tree always equals the built tree (verified by checksum).
4. Generated workflows reference immutable SHAs only; the report identifies exactly what built it.
5. Documentation contains no unimplemented config keys or unverified commands; the pairs declaration is present in README and plan.

## Open questions

- None blocking. (Workstream C will decide whether orchestra's explicit `warn` flips to `error` once B's override path exists; A deliberately does not change orchestra's policy.)
