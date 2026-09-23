//! Verifies `.github/workflows/release.yml` keeps the v1 major tag fail-closed:
//! the suite must pass before the tag moves. Assertions run through python3 +
//! PyYAML so the workflow is parsed as real YAML, not matched as text.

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


jobs = doc.get("jobs")
assert isinstance(jobs, dict) and jobs, "workflow declares no jobs"

saw_tag_move = False
for name, job in jobs.items():
    steps = job.get("steps") or []
    test_positions = [i for i, s in enumerate(steps) if runs_tests(s)]
    tag_positions = [i for i, s in enumerate(steps) if moves_v1_tag(s)]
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
print("release.yml: v* tag trigger; cargo test before tag move; v1 tag move is final")
"#;

#[test]
fn release_workflow_moves_v1_tag_only_after_tests_pass() {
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
