# Claude→Codex Full-Plugin Builds and Marketplace Onboarding: Design Spec

- **Date:** 2026-12-18
- **Status:** approved design (brainstorming 2026-12-18), pending spec review
- **Repos:** `~/Documents/code/llms/skillz` (branch `codex-marketplace`, based on `fail-closed-distribution`), `dylanOshima/dro-claude-marketplace`, `manabi-org/manabi-claude-marketplace`, `dylanOshima/dotfiles`
- **Prerequisite:** workstream A ([2026-09-22-fail-closed-distribution-design](2026-09-22-fail-closed-distribution-design.md)) finished (T003–T007, T009, T010) and merged to `main` *before* Phase 2 starts. This branch rebases onto that `main`.
- **Covers parts of later workstreams:** B (overrides, source discovery), D (multi-plugin), E (hook model) — limited to the Claude→Codex pair.

## Goal

Every custom Claude plugin and personal skill has a working Codex version, and a fresh machine gets all of them — Claude and Codex — from one `~/dotfiles/install.sh` run.

## Background

The 2026-12-18 audit found Codex had only `ai-brain`, `lan` (hand copies) and `mapper` (skillz). A trial `skillz build` of each dro-marketplace plugin reported `"portable"` with zero diagnostics while the Codex output contained only `skills/`: `agents/`, `commands/`, `hooks/` and `scripts/` were silently dropped, so skills that call `${CLAUDE_PLUGIN_ROOT}/scripts/…` (brandy, mocktail, pool-party, promptly) are broken in Codex. `afk` has no `skills/` and fails to build. `mvp` ships a hand-written `.codex-plugin` still named `superpowers`.

Codex facts this design relies on (verified against codex-cli 0.179.0):

- `.codex-plugin/plugin.json` supports `skills`, `hooks`, `mcpServers`, `apps`, `interface`. No agents, no commands.
- Plugin hooks use Claude's schema (`{hooks: {Event: [{matcher?, hooks: [{type: "command", command, timeout}]}]}}`); hook processes get `PLUGIN_ROOT`/`CLAUDE_PLUGIN_ROOT` and `PLUGIN_DATA`/`CLAUDE_PLUGIN_DATA`. Hook types seen: `command`, `mcp_tool`. No `prompt` type.
- Custom agents are TOML files in `~/.codex/agents/` (fields include `name`, `description`, `developer_instructions`), spawned by `agent_type`.
- Install: `codex plugin marketplace add <owner/repo> --ref <ref>`, then `codex plugin add <plugin>@<marketplace>`.

## Decisions (recorded from brainstorming, 2026-12-18)

1. **Sequencing:** finish and merge workstream A first; this work builds on its report v2 and fail-closed default (`policy.unsupported: error`).
2. **Scope:** dro marketplace (9 plugins), manabi marketplace (1 plugin), personal skills, and Codex agents are all installed by dotfiles.
3. **afk and chronos are Claude-only:** excluded from the Codex target with a recorded reason, not ported.
4. **`AskUserQuestion` and similar Claude-only tools** are handled by small per-plugin `overrides/codex/` files ("ask the user in chat"), not by exclusion.
5. **Commands** become skills when no same-named skill exists; otherwise dropped with an info note.

## Design

### 1. Claude→Codex component mapping (skillz)

New module `src/adapters/claude_codex.rs` (keeps `project.rs` from growing further). Applied per plugin when `source: claude` and target `codex`:

| Source | Codex output | Diagnostic |
|---|---|---|
| `skills/**` | copied | — |
| resource dirs `scripts/ assets/ lib/ vendor/ references/ templates/ examples/` (plus any dir referenced as `${CLAUDE_PLUGIN_ROOT}/<dir>` in skills or hooks) | copied to the plugin root | — |
| `hooks/hooks.json` | written into `.codex-plugin/plugin.json` `hooks`; `command` hooks pass through unchanged (env var is honored) | **error** for unsupported hook `type` (e.g. `prompt`) or event names outside Codex's set |
| `${CLAUDE_PLUGIN_ROOT}` in `SKILL.md`/referenced `.md` | rewritten to `<plugin-root>`; a one-line preamble is inserted after the frontmatter: "`<plugin-root>` is the directory two levels above this SKILL.md." | — |
| `agents/*.md` | `codex/agents/<plugin>-<agent>.toml` with `name`, `description` (frontmatter, `<example>` blocks stripped), `developer_instructions` (body). `model`/`tools`/`color` frontmatter is dropped | info: dropped fields |
| `subagent_type: "<plugin>:<agent>"` / "the `<agent>` agent" in skill text | rewritten to `agent_type: "<plugin>-<agent>"` | — |
| `commands/<name>.md` | `skills/<name>/SKILL.md` (description from frontmatter, body as instructions, `$ARGUMENTS` → "the user's request") when `skills/<name>` does not exist | info when dropped as duplicate |
| Claude-only tool names in text: `AskUserQuestion`, `CronCreate`, `CronDelete`, `ScheduleWakeup`, `claude -p`, `claude --resume` | not transformed | **error** unless the file is overridden |

Detection of Claude-only tools is a word-boundary scan of every copied `.md` file; the error names file, line and token.

### 2. Overrides

- `<plugin>/overrides/codex/<path>` replaces the generated file at `<path>` in the Codex output after all transforms (no transform runs on override content). An empty-file override deletes the generated file.
- A native `<plugin>/.codex-plugin/plugin.json` is used verbatim as the manifest (its `skills`/`hooks` paths must resolve in the output, else error). mvp takes this path.
- Diagnostics whose file is overridden are cleared.

### 3. Marketplace mode

`skillz.yaml` at a marketplace root:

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

- `plugin:` and `marketplace:` are mutually exclusive (`deny_unknown_fields` stays).
- Each catalog entry's `source` dir is built as one plugin; `plugin.json` name/description/version are read from its `.claude-plugin/plugin.json`.
- Output: `claude/<plugin>/`, `codex/<plugin>/`, root `.claude-plugin/marketplace.json` and `.agents/plugins/marketplace.json` listing only plugins built for that target.
- Report v2 gains `per_plugin[]`: `{name, targets: {codex: {status: built|excluded|failed, reason?, diagnostics[]}}}`. Any `failed` fails the build under `error`.
- `codex/agents/` from every plugin is also collected into root `codex-agents/` for the installer.

### 4. Marketplace onboarding

**dro-claude-marketplace** (branch `codex-build` via worktree):
- `skillz.yaml` (above), generated workflow with `submodules: recursive` checkout (pool-party, mocktail/vendor/lan-ui).
- Overrides:
  - brandy, mocktail, pool-party, promptly: replace `AskUserQuestion` usages with "ask the user directly in chat and wait for the answer".
  - remember-that: `overrides/codex/hooks/hooks.json` empty (its `prompt`-type Stop hook has no Codex equivalent; the skill still works when invoked).
  - mvp: fix `.codex-plugin/plugin.json` name → `mvp`, version from Claude manifest.
- Acceptance: `skillz build` exits 0; report shows afk and chronos `excluded`, all others `built`.

**manabi-claude-marketplace**: same, catalog of one; overrides only if the build reports errors.

### 5. Dotfiles one-click install

New `codex/` dir in dotfiles and a `# --- Codex (personal + meta) ---` block in `install.sh`, skipped with a log line if `codex` is not on PATH. Idempotent:

1. `codex/marketplaces.txt` (`<name> <owner/repo> <ref>`): `codex plugin marketplace add <repo> --ref <ref>` unless `codex plugin marketplace list` already shows it; otherwise `codex plugin marketplace upgrade <name>`.
2. `codex/plugins.txt` (`<plugin>@<marketplace>` per line): `codex plugin add` for each not already installed.
3. Agents: for each installed plugin cache dir containing `agents/*.toml`, symlink into `~/.codex/agents/` (same `backup_and_link` helper).
4. Personal skills: refactor the existing Claude-side skill list into one `PERSONAL_SKILL_SOURCES` loop and link each into both `~/.claude/skills/` and `~/.agents/skills/`. Remove the stale copies in `~/.codex/skills/{ai-brain,lan}` (backed up outside the skills dir, like Claude).
5. `uninstall.sh` reverses 3 and 4; plugins/marketplaces are removed with `codex plugin remove`.
6. `test-dotfiles.sh` gains a case with a stub `codex` on PATH that records invocations; asserts expected commands and links, and a second run is a no-op.

## Error handling

- Build: fail-closed per workstream A; every diagnostic names plugin, file and remedy (override path to create).
- Installer: each Codex step logs and continues on failure (`|| log "WARNING: …"`), matching the existing vault-install pattern; a network failure must not abort the rest of dotfiles.

## Testing

- skillz unit tests per mapping row with tempdir fixtures (agent→TOML, hooks translation + unsupported type error, command→skill, plugin-root rewrite, Claude-only token error, override replace/delete, native manifest passthrough, exclusion).
- skillz integration test: a 3-plugin fixture marketplace builds both catalogs and the report.
- Real-data check: build dro-claude-marketplace locally → 0 errors; install from the local build dir with `codex plugin marketplace add <path>` into a throwaway `CODEX_HOME`, `codex plugin list` shows 7 dro plugins.
- Dotfiles: stubbed `test-dotfiles.sh` case; then a real run on this Mac and `codex plugin list` / `ls ~/.codex/agents ~/.agents/skills`.

## Out of scope

- Porting afk and chronos to Codex.
- OpenCode changes; Codex→Claude direction.
- Claude-side install changes (already one-click via `claude/settings.json`).
