# Getting Started (No Rust Background)

This guide assumes you have never used Rust before. It walks through building
`skillz` and onboarding a plugin repository with the four shipped commands:
`init`, `build`, `publish` and `refresh`.

## 1. Install prerequisites

- Install Rust (recommended: `rustup`)
- Confirm installation:

```bash
rustc --version
cargo --version
```

- Install the agent CLI that owns your plugin source (`claude`, `codex` or
  `opencode`) if you want to run its tooling locally.

## 2. Build the project

From the repository root:

```bash
cargo build
```

What this does:

- Downloads dependencies
- Compiles the `skillz` binary

## 3. Verify CLI access

```bash
cargo run -- --help
```

You should see the commands: `init`, `build`, `publish`, `refresh`.

## 4. Initialize your plugin repository

Run this from the root of the plugin repository you want to distribute
(not from the skillz checkout):

```bash
cargo run --manifest-path /path/to/skillz/Cargo.toml -- init --source claude
```

`--source` is required and names the native harness that owns your source
files: `claude`, `codex` or `opencode`. `init` writes:

- `skillz.yaml`
- `.github/workflows/skillz.yml`
- `INSTALL.md`
- `.gitignore` entries

Review the generated `skillz.yaml` and commit these files. Add `--force` only
if you intend to overwrite an existing `skillz.yaml` or workflow.

## 5. Build the harness packages

```bash
cargo run --manifest-path /path/to/skillz/Cargo.toml -- build
```

This renders one package per target into `.skillz/build` by default, along
with `skillz-report.json` (per-target compatibility and diagnostics) and
`SHA256SUMS`. With the default `policy.unsupported: error`, any unsupported
feature fails the build.

## 6. Publish the distribution branch

```bash
cargo run --manifest-path /path/to/skillz/Cargo.toml -- publish --remote origin
```

`publish` builds into a temporary directory, commits the generated tree to the
`skillz-build` branch (configurable via `publish.branch`) and pushes it to the
named remote. If the push is rejected as non-fast-forward, it re-applies the
commit onto the new tip, up to 3 attempts. It never force-pushes.

## 7. Re-pin the workflow (optional)

The generated workflow tracks the floating `v1` tag. To pin it to a specific
skillz release commit and regenerate `INSTALL.md`:

```bash
cargo run --manifest-path /path/to/skillz/Cargo.toml -- refresh
```

`refresh` does not modify `skillz.yaml`. See the command reference for
`--action-ref` when the GitHub API lookup is not available.

## 8. Run tests anytime

```bash
cargo test
```

This validates core behavior like path safety, config parsing, build output and
publish logic.
