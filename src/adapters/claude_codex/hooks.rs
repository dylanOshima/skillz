use std::path::Path;

use anyhow::{Result, bail};
use serde_json::{Map, Value};

use super::{Diagnostic, Severity};

const CODEX_EVENTS: &[&str] = &[
    "SessionStart",
    "UserPromptSubmit",
    "PreToolUse",
    "PostToolUse",
    "Stop",
    "SubagentStop",
    "PreCompact",
    "Interrupt",
];
const CODEX_HOOK_TYPES: &[&str] = &["command", "mcp_tool"];
const OVERRIDE_PATH: &str = "overrides/codex/hooks/hooks.json";

/// Translate a Claude `hooks/hooks.json` document into the Codex plugin `hooks`
/// object. Supported command/mcp_tool hooks pass through unchanged; empty event
/// arrays are dropped; unsupported events or hook types push an Error diagnostic
/// (and are omitted from the output).
pub fn translate(
    hooks_json: &Value,
    plugin: &str,
    file: &Path,
    diags: &mut Vec<Diagnostic>,
) -> Result<Value> {
    let Some(top) = hooks_json.as_object() else {
        bail!("hooks.json must be a JSON object");
    };
    let Some(events) = top.get("hooks").and_then(Value::as_object) else {
        bail!("hooks.json must contain a `hooks` object");
    };

    let mut error = |event: &str, ty: &str| {
        diags.push(Diagnostic {
            plugin: plugin.to_string(),
            file: file.to_path_buf(),
            severity: Severity::Error,
            message: format!("hook event `{event}` with type `{ty}` has no Codex equivalent"),
            remedy: format!("add an override at {OVERRIDE_PATH} (empty file to drop hooks)"),
        });
    };

    let mut out_events = Map::new();
    for (event, groups) in events {
        let Some(groups) = groups.as_array() else {
            bail!("hook event `{event}` must be an array");
        };
        if groups.is_empty() {
            continue;
        }
        let event_ok = CODEX_EVENTS.contains(&event.as_str());
        let mut kept_groups = Vec::new();
        for group in groups {
            let hooks = group.get("hooks").and_then(Value::as_array);
            let mut kept = Vec::new();
            let mut dropped = false;
            for hook in hooks.map(Vec::as_slice).unwrap_or(&[]) {
                let ty = hook.get("type").and_then(Value::as_str).unwrap_or("");
                if event_ok && CODEX_HOOK_TYPES.contains(&ty) {
                    kept.push(hook.clone());
                } else {
                    error(event, ty);
                    dropped = true;
                }
            }
            if dropped && kept.is_empty() {
                continue;
            }
            let mut g = group.clone();
            if dropped {
                g["hooks"] = Value::Array(kept);
            }
            kept_groups.push(g);
        }
        if !kept_groups.is_empty() {
            out_events.insert(event.clone(), Value::Array(kept_groups));
        }
    }

    let mut out = top.clone();
    out.insert("hooks".into(), Value::Object(out_events));
    Ok(Value::Object(out))
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn run(v: &Value) -> (Value, Vec<Diagnostic>) {
        let mut d = Vec::new();
        let out = translate(v, "p", Path::new("hooks/hooks.json"), &mut d).unwrap();
        (out, d)
    }

    #[test]
    fn afk_style_command_hooks_round_trip() {
        let v = json!({
            "description": "afk",
            "hooks": {
                "UserPromptSubmit": [{"hooks": [{"type": "command", "command": "${CLAUDE_PLUGIN_ROOT}/a.sh", "timeout": 10}]}],
                "PostToolUse": [{"matcher": "*", "hooks": [{"type": "command", "command": "${CLAUDE_PLUGIN_ROOT}/c.sh", "timeout": 60}]}],
                "Stop": [{"matcher": "*", "hooks": [{"type": "command", "command": "x"}]}]
            }
        });
        let (out, d) = run(&v);
        assert_eq!(out, v);
        assert!(d.is_empty());
    }

    #[test]
    fn prompt_type_stop_hook_is_one_error() {
        let v = json!({"hooks": {"Stop": [{"matcher": "*", "hooks": [{"type": "prompt", "prompt": "x"}]}], "SessionEnd": []}});
        let (out, d) = run(&v);
        assert_eq!(d.len(), 1);
        assert_eq!(d[0].severity, Severity::Error);
        assert!(d[0].message.contains("Stop") && d[0].message.contains("prompt"));
        assert!(d[0].remedy.contains("overrides/codex/hooks/hooks.json"));
        assert_eq!(out["hooks"], json!({}));
    }

    #[test]
    fn empty_event_array_dropped_without_diagnostic() {
        let (out, d) = run(&json!({"hooks": {"SessionEnd": []}}));
        assert!(d.is_empty());
        assert_eq!(out["hooks"], json!({}));
    }

    #[test]
    fn unknown_event_errors() {
        let v =
            json!({"hooks": {"SessionEnd": [{"hooks": [{"type": "command", "command": "x"}]}]}});
        let (out, d) = run(&v);
        assert_eq!(d.len(), 1);
        assert!(d[0].message.contains("SessionEnd") && d[0].message.contains("command"));
        assert_eq!(out["hooks"], json!({}));
    }

    #[test]
    fn mcp_tool_passes() {
        let v = json!({"hooks": {"Stop": [{"hooks": [{"type": "mcp_tool"}]}]}});
        let (out, d) = run(&v);
        assert_eq!(out, v);
        assert!(d.is_empty());
    }
}
