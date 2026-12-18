# Command Reference

`skillz` is an onboarding and build tool for plugin repositories. It has four
commands: `init`, `build`, `publish` and `refresh`. The earlier
create/update/delete/list skill-authoring commands no longer exist.

## `skillz init`

Add Skillz configuration and a GitHub workflow to the current plugin repository.

```bash
skillz init --source opencode --skills-path dist/skills
```

Flags:

- `--source <claude|codex|opencode>` (required): the native harness that owns the source files.
- `--name <name>`: plugin name. Defaults to the current directory name.
- `--description <text>`: description used in generated manifests.
- `--source-path <path>`: native source root relative to the project. Default `.`.
- `--skills-path <path>`: portable skills directory relative to the project.
- `--force`: overwrite an existing `skillz.yaml` or workflow.

Writes `skillz.yaml`, `.github/workflows/skillz.yml`, `INSTALL.md` and
`.gitignore` entries. The generated config targets all three harnesses with
`publish.branch: skillz-build` and `policy.unsupported: error`. The workflow is
pinned to the floating `v1` tag; run `skillz refresh` to pin a commit SHA.

### `skillz.yaml` schema

Unknown keys are rejected at parse time, naming the offending key.

```yaml
version: 1
source: opencode              # claude | codex | opencode
targets: [claude, codex, opencode]
plugin:
  name: my-plugin
  description: Short description
  marketplace: my-plugin-skillz   # optional
paths:
  source: .
  skills: dist/skills             # optional
publish:
  branch: skillz-build            # default
policy:
  unsupported: error              # error (default) | warn
```

## `skillz build`

Render all enabled harness packages from the configured source tree.

```bash
skillz build --config skillz.yaml --output .skillz/build
```

- `--config <path>`: config file. Default `skillz.yaml`.
- `--output <dir>`: generated output directory. Default `.skillz/build`.

Writes the target trees, `skillz-report.json` (report v2: per-target
`compatibility`, `degraded_features`, `diagnostics`, plus `source_commit` and
`action_ref`) and `SHA256SUMS` covering every other generated file. With
`policy.unsupported: error`, unsupported features fail the build. Under
`warn`, degraded targets get a description suffix and a `## Compatibility`
section in the generated OpenCode README. When `GITHUB_REF_TYPE` is `tag`,
`warn` is refused: release-tag builds are error-only.

## `skillz publish`

Build, then commit the generated tree to the distribution branch and push.

```bash
skillz publish --config skillz.yaml --remote origin
```

- `--config <path>`: config file. Default `skillz.yaml`.
- `--remote <name>`: Git remote receiving the branch. Default `origin`.

Builds into a temporary directory, stages the tree in an isolated worktree,
checks it against `SHA256SUMS`, commits `build(skillz): <source_commit>` and
pushes. A non-fast-forward rejection is re-applied onto the new tip, up to 3
attempts; it never force-pushes.

## `skillz refresh`

Re-pin the workflow to a skillz release commit and regenerate `INSTALL.md`.
`skillz.yaml` is not modified.

```bash
skillz refresh
skillz refresh --action-ref 0123456789abcdef0123456789abcdef01234567
```

- `--action-ref <sha>`: full 40-character commit SHA to pin, skipping the GitHub API lookup. Anything else is rejected.

Without the flag, refresh resolves the latest release commit from the GitHub
API, then falls back to `GITHUB_ACTION_REF` (also required to be a full
40-character SHA). If neither yields a SHA it fails with manual instructions.
