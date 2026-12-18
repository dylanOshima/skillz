# Troubleshooting

## `cargo` or `rustc` not found

Symptom:

- `zsh: command not found: cargo`

Fix:

1. Install Rust via `rustup`.
2. Load cargo env in your shell:

```bash
. "$HOME/.cargo/env"
```

3. Add that line to `~/.zshrc` for persistence.

## `init` refuses to run because files already exist

Symptom:

- `init` stops because `skillz.yaml` or the workflow file already exists.

Cause:

- `init` will not overwrite existing configuration by default.

Fix:

- Compare the existing `skillz.yaml` with the schema in the command reference.
- Re-run with `--force` only if you want the generated files to replace the
  existing ones.

## `skillz.yaml` rejected at parse time

Symptom:

- Parse error naming an unknown key.

Cause:

- Unknown keys are rejected on purpose so typos do not silently change the build.

Fix:

- Check the key against the `skillz.yaml` schema in the command reference and
  correct or remove it.

## `build` fails on an unsupported feature

Symptom:

- The build fails and the report lists a target as unsupported.

Cause:

- `policy.unsupported` is `error` (the default), so any feature a target cannot
  express fails the build.

Fix:

- Remove or change the feature in the source tree, or set
  `policy.unsupported: warn` for non-release builds. Degraded targets then get a
  description suffix and a `## Compatibility` section in the OpenCode README.

## `build` refuses `warn` on a release tag

Symptom:

- Build error saying `warn` is refused when `GITHUB_REF_TYPE` is `tag`.

Cause:

- Release-tag builds are error-only by design.

Fix:

- Resolve the unsupported features so the build passes under `error`, then tag
  the release again.

## `publish` push rejected

Symptom:

- Push fails as non-fast-forward, or `publish` reports it gave up after 3
  attempts.

Cause:

- Another commit landed on the distribution branch while `publish` was running,
  or the remote is not writable.

Fix:

- Re-run `publish`; it re-applies onto the new tip.
- Confirm the remote name with `git remote -v` and that you have push access.
- `publish` never force-pushes. Do not force-push the distribution branch to
  work around this.

## `refresh` cannot resolve a release commit

Symptom:

- `refresh` fails with manual instructions.

Cause:

- The GitHub API lookup failed and `GITHUB_ACTION_REF` is not set to a full
  40-character SHA.

Fix:

- Pass a full 40-character commit SHA explicitly:

```bash
cargo run -- refresh --action-ref <40-character-sha>
```

## Unexpected config path used

`build` and `publish` read `skillz.yaml` from the current directory unless you
pass `--config`. If behavior looks wrong, run from the plugin repository root
or retry with an explicit `--config <path>`.

## Validate code changes after edits

```bash
cargo fmt
cargo test
cargo check
```
