use std::path::PathBuf;

pub mod agents;
pub mod claude_only;
pub mod commands;
pub mod hooks;
pub mod overrides;
pub mod plugin_root;
pub mod resources;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Severity {
    Error,
    Info,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Diagnostic {
    pub plugin: String,
    pub file: PathBuf,
    pub severity: Severity,
    pub message: String,
    pub remedy: String,
}
