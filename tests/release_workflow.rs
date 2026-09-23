//! Verifies `.github/workflows/release.yml` keeps distribution fail-closed:
//! the suite must pass before the GitHub Release is published and the v1
//! major tag moves. Assertions run through python3 + PyYAML so the workflow
//! is parsed as real YAML, not matched as text.

use std::path::PathBuf;
use std::process::Command;

const ASSERTIONS: &str = r#"
import json
import sys

import yaml

path = sys.argv[1]
with open(path) as fh:
    doc = yaml.safe_load(fh)

# PyYAML implements YAML 1.1, where the bare `on` key parses as boolean True.
triggers = doc.get(True)
if triggers is None:
    triggers = doc.get("on")
assert triggers is not None, "workflow has no trigger block"
push = triggers.get("push")
assert isinstance(push, dict), "workflow does not trigger on push"
tags = push.get("tags") or []
assert "v*" in tags, f"push triggers must include tags matching v*, got {tags!r}"


def text(step):
    return json.dumps(step, default=str)


def runs_tests(step):
    return "cargo test" in text(step)


def moves_v1_tag(step):
    t = text(step)
    return "v1" in t and "git tag" in t


def creates_release(step):
    t = text(step)
    return "gh release create" in t or "action-gh-release" in t


def releases_pushed_tag(step):
    # The release must attach to the pushed v* tag ($GITHUB_REF_NAME or
    # github.ref_name), not a hardcoded tag, so /releases/latest tracks the
    # newest version release.
    t = text(step).lower()
    return "github.ref_name" in t or "github_ref_name" in t


jobs = doc.get("jobs")
assert isinstance(jobs, dict) and jobs, "workflow declares no jobs"

saw_tag_move = False
saw_release = False
for name, job in jobs.items():
    steps = job.get("steps") or []
    test_positions = [i for i, s in enumerate(steps) if runs_tests(s)]
    release_positions = [i for i, s in enumerate(steps) if creates_release(s)]
    tag_positions = [i for i, s in enumerate(steps) if moves_v1_tag(s)]
    if release_positions:
        saw_release = True
        assert test_positions, (
            f"job {name!r} creates a GitHub Release but never runs cargo test"
        )
        assert min(test_positions) < min(release_positions), (
            f"job {name!r} must run cargo test before creating a GitHub Release"
        )
        for i in release_positions:
            assert releases_pushed_tag(steps[i]), (
                f"job {name!r} release step must target the pushed tag"
                " ($GITHUB_REF_NAME / github.ref_name), not a hardcoded tag"
            )
    if not tag_positions:
        continue
    saw_tag_move = True
    assert test_positions, f"job {name!r} moves the v1 tag but never runs cargo test"
    assert min(test_positions) < tag_positions[0], (
        f"job {name!r} must run cargo test before moving the v1 tag"
    )
    assert tag_positions[-1] == len(steps) - 1, (
        f"job {name!r} must move the v1 tag in its final step"
    )

assert saw_tag_move, "no job moves the v1 major tag"
assert saw_release, "no job creates a GitHub Release for the pushed v* tag"
print(
    "release.yml: v* tag trigger; cargo test before release and tag move;"
    " GitHub Release for the pushed tag; v1 tag move is final"
)
"#;

#[test]
fn release_workflow_creates_release_and_moves_v1_tag_only_after_tests_pass() {
    let workflow = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join(".github/workflows/release.yml");
    assert!(
        workflow.is_file(),
        "expected .github/workflows/release.yml to exist"
    );

    let output = Command::new("python3")
        .arg("-c")
        .arg(ASSERTIONS)
        .arg(&workflow)
        .output()
        .expect("python3 is required to verify release.yml");

    let stdout = String::from_utf8_lossy(&output.stdout);
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        output.status.success(),
        "release.yml verification failed\n--- stdout ---\n{stdout}\n--- stderr ---\n{stderr}"
    );
}
