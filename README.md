# Skillz

`skillz` turns one native plugin repository into installable Claude Code, Codex,
and OpenCode packages. It does not own a global skill directory, launch an LLM,
or install aliases on a developer machine.

The source harness remains canonical. Generated harnesses contain portable skills
and resources; target-specific runtime behavior must be implemented as an
explicit override rather than silently copied.

## Supported pairs and v1 scope

All six source-to-target pairs (Claude, Codex, OpenCode in each direction) are
**portable-skills best-effort**: `SKILL.md`, `scripts/`, `references/` and
`assets/` carry over; commands, agents, hooks and runtime code do not.

- **Maintained core:** Claude to Codex and Codex to Claude manifest synthesis.
- **Verified workaround:** OpenCode is installed through a manual shallow clone
  plus a `file://` plugin URL, because its Git-package installer currently
  fails for this class of package. The exit path is to switch generated install
  instructions to its native Git-package install once that installer is stable.

v1 is skills portability with loud degradation, not full plugin conversion.
Anything the source uses beyond portable skills is reported as degraded in
`skillz-report.json`. The default `policy.unsupported: error` fails the build
on such features; an explicit `warn` publishes with the degradation surfaced in
the report, in `INSTALL.md`, and as a description suffix. Release-tag builds
refuse `warn`. Claude to Codex builds also convert hooks, agents, commands and
resource directories, and support per-plugin `overrides/codex/` files (see
[Marketplace mode](#marketplace-mode)). Generated release tags are design intent
only and are not implemented.

## Add support to a plugin

Run this in an existing plugin repository:

```bash
cargo run --manifest-path /path/to/skillz/Cargo.toml -- init \
  --source opencode \
  --skills-path dist/skills
```

`init` writes `skillz.yaml`, an `INSTALL.md`, and `.github/workflows/skillz.yml`.
The generated workflow validates every push to `main` and publishes the current
build to the repository's `skillz-build` branch after a successful push build.
`init` pins the action to the floating `v1` tag; run `skillz refresh` to re-pin
the workflow to an immutable release commit SHA.

## Marketplace mode

A marketplace root (a repository whose `.claude-plugin/marketplace.json` lists
several plugins) is built from one `skillz.yaml` with a `marketplace:` block
instead of `plugin:`. `plugin:` and `marketplace:` are mutually exclusive.

```yaml
version: 1
source: claude
targets: [claude, codex]
marketplace:
  name: dylanoshimas-skills
  catalog: .claude-plugin/marketplace.json   # plugins[] with name + source
  plugins:                                   # optional per-plugin settings
    afk:     { exclude_targets: [codex], reason: "resumes the Claude CLI after usage-limit reset" }
    chronos: { exclude_targets: [codex], reason: "schedules claude -p and uses CronCreate" }
publish:
  branch: skillz-build
policy:
  unsupported: error
```

Each catalog entry's `source` directory is built as one plugin. Name, version and
description come from that plugin's `.claude-plugin/plugin.json`. Output contains
`claude/<plugin>/` and `codex/<plugin>/` trees, root `.claude-plugin/marketplace.json`
and `.agents/plugins/marketplace.json` listing only the plugins built for each
target, and root `codex-agents/` collecting every built Codex plugin's agent TOMLs.
Marketplace mode requires `source: claude` and does not support `opencode`.

### Submodules in CI

By default the generated workflow checks out every submodule recursively, since
plugin sources may be submodules. Set `marketplace.submodules` to a list of
paths to check out only those, for example to keep a private submodule out of CI
and out of the published build:

```yaml
marketplace:
  submodules: [pool-party]
```

### Exclusions

`exclude_targets` skips a plugin for the listed targets. `reason` is required
when `exclude_targets` is set, and the listed targets must appear in `targets`.
An excluded plugin is reported as `status: excluded` with its reason and is not
built for that target. `skillz-report.json` carries `per_plugin[]`, where each
entry has `targets.<target>.status` set to `built`, `excluded` or `failed`. Any
`failed` status fails the build under `policy.unsupported: error`.

### Claude to Codex mapping

Applied per plugin when `source: claude` and the target is `codex`. Diagnostics
name the plugin, file and remedy.

| Claude source | Codex output | Diagnostic |
|---|---|---|
| `skills/**` | copied | none |
| `scripts/ assets/ lib/ vendor/ references/ templates/ examples/` | copied to the plugin root | none |
| any other top-level dir referenced as `${CLAUDE_PLUGIN_ROOT}/<dir>/` in skills/**/*.md or hooks/hooks.json | copied to the plugin root (missing dir: Info diagnostic) | none |
| `hooks/hooks.json` | translated into `.codex-plugin/plugin.json` `hooks`; `command` and `mcp_tool` hooks pass through unchanged (`CLAUDE_PLUGIN_ROOT` is honored by Codex) | error for an unsupported hook `type` (for example `prompt`) or an event outside Codex's set |
| `${CLAUDE_PLUGIN_ROOT}` in `.md` files | rewritten to `<plugin-root>`, with a one-line preamble after the frontmatter giving the root relative to the file | none |
| `agents/*.md` | `agents/<plugin>-<agent>.toml` (`name`, `description` with `<example>` blocks stripped, `developer_instructions` from the body); `model`, `tools` and `color` are dropped | info listing dropped fields |
| `subagent_type: "<plugin>:<agent>"` | `agent_type: "<plugin>-<agent>"` | none |
| `commands/<name>.md` | `skills/<name>/SKILL.md` when `skills/<name>` does not already exist | info when dropped as a duplicate |
| Claude-only tokens: `AskUserQuestion`, `CronCreate`, `CronDelete`, `ScheduleWakeup`, `claude -p`, `claude --resume` | not transformed | error per file, line and token, unless the file is overridden |

### Overrides: `overrides/codex/`

A plugin can replace any generated Codex file with `<plugin>/overrides/codex/<path>`.
Overrides are applied after all transforms, so their content is not transformed.

- A file under `overrides/codex/` replaces the generated file at the same path.
- An empty override file deletes the generated file.
- Diagnostics for an overridden file are cleared.
- `overrides/codex/hooks/hooks.json` replaces the translated hooks. It is read as
  a hooks document and used verbatim, and an empty file means no Codex hooks.
- A native `<plugin>/.codex-plugin/plugin.json` is copied byte-for-byte as the
  manifest. Its `skills` and `hooks` paths must resolve in the output, or the
  build fails.

For example, `remember-that` has a Claude `prompt`-type Stop hook with no Codex
equivalent. It ships `overrides/codex/hooks/hooks.json` as an empty file so the
Codex build has no hooks, and the skill still works when invoked.

## Build locally

```bash
cargo run -- build --config skillz.yaml --output .skillz/build
```

The output has the following layout:

```text
.skillz/build/
├── .claude-plugin/marketplace.json
├── .agents/plugins/marketplace.json
├── claude/
├── codex/
├── package.json + dist/       # OpenCode install root
├── skillz-report.json         # report v2: per-target compatibility, provenance
└── SHA256SUMS
```

Use the generated branch as a mutable tracking install, or pin to a full commit
SHA of it for an immutable install (generated release tags are not implemented). The report identifies when a target needs a runtime override.

## GitHub Action

The repository is a composite action. Consumers normally use the workflow
generated by `skillz init`:

```yaml
- uses: dylanOshima/skillz@v1
  with:
    mode: publish
```

`mode: build` only creates an output tree for a CI artifact. `mode: publish`
runs `skillz publish`, which appends a verified generated commit to the
configured distribution branch; it never edits the canonical source branch.

## Verification

```bash
cargo fmt --check
cargo test
```
