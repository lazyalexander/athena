use std::collections::BTreeSet;
use std::sync::{Arc, Mutex};

use serde_json::Value;

use crate::types::{PermissionMode, ToolCall, ToolRisk};

pub type SharedPermissionPolicy = Arc<Mutex<PermissionPolicy>>;

const DEFAULT_SAFE_COMMAND_PREFIXES: &[&str] = &[
    "cargo check",
    "cargo clippy",
    "cargo test",
    "git branch",
    "git diff",
    "git log",
    "git show",
    "git status",
    "ls",
    "pwd",
];

const SUBCOMMAND_CLIS: &[&str] = &[
    "cargo", "git", "npm", "pnpm", "yarn", "bun", "go", "docker", "kubectl", "rustup", "python3",
    "pytest",
];

const DANGEROUS_PATTERNS: &[(&str, &str)] = &[
    ("rm -rf", "recursive forced delete"),
    ("rm -fr", "recursive forced delete"),
    ("git push --force", "forced git push"),
    ("git push -f", "forced git push"),
    ("git reset --hard", "hard git reset"),
    ("git clean -f", "forced git clean"),
    ("git clean -fd", "forced git clean"),
    ("sudo ", "privilege escalation"),
    ("mkfs", "filesystem format"),
    ("dd if=", "raw disk write"),
    ("chmod -r 777", "recursive world-writable chmod"),
    ("| sh", "piped shell execution"),
    ("| bash", "piped shell execution"),
    ("| zsh", "piped shell execution"),
];

/// Session-scoped fine-grained approval policy:
/// - Remembers session-level approval for workspace file edits (`write_file`, `edit_file`, `delete_file`).
/// - Auto-allows safe, non-chained read/check/test command prefixes by default.
/// - Always forces explicit approval for dangerous commands and never auto-learns them.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PermissionPolicy {
    pub allow_workspace_edits: bool,
    pub allowed_tools: BTreeSet<String>,
    pub allowed_command_prefixes: BTreeSet<String>,
}

impl Default for PermissionPolicy {
    fn default() -> Self {
        Self {
            allow_workspace_edits: false,
            allowed_tools: BTreeSet::new(),
            allowed_command_prefixes: DEFAULT_SAFE_COMMAND_PREFIXES
                .iter()
                .map(|s| (*s).to_string())
                .collect(),
        }
    }
}

impl PermissionPolicy {
    pub fn shared(self) -> SharedPermissionPolicy {
        Arc::new(Mutex::new(self))
    }

    /// Evaluates whether `call` requires interactive approval and returns the human-readable reason.
    pub fn needs_approval(
        &self,
        mode: PermissionMode,
        risk: ToolRisk,
        call: &ToolCall,
    ) -> (bool, String) {
        match mode {
            PermissionMode::Never => (false, String::new()),
            PermissionMode::Always => {
                if let Some(reason) = is_sandbox_escalation(call) {
                    return (
                        true,
                        format!("OUT-OF-SANDBOX ESCALATION (full_access + network): {reason}"),
                    );
                }
                (true, "always-ask policy requires approval".to_string())
            }
            PermissionMode::WhenNecessary => {
                if risk == ToolRisk::ReadOnly {
                    return (false, String::new());
                }

                if is_command_tool(&call.name) {
                    if let Some(reason) = is_sandbox_escalation(call) {
                        return (
                            true,
                            format!("OUT-OF-SANDBOX ESCALATION (full_access + network): {reason}"),
                        );
                    }
                    let cmd = extract_command_str(&call.args);
                    if let Some(danger) = detect_dangerous_command(&cmd) {
                        return (
                            true,
                            format!("high-risk command ({danger}) requires explicit approval"),
                        );
                    }
                    if !cmd.is_empty()
                        && !has_shell_chaining_or_redirect(&cmd)
                        && self.matches_allowed_command(&cmd)
                    {
                        return (false, String::new());
                    }
                    return (true, "sensitive tool requires approval".to_string());
                }

                if is_workspace_edit_tool(&call.name) && self.allow_workspace_edits {
                    return (false, String::new());
                }

                if self.allowed_tools.contains(&call.name) {
                    return (false, String::new());
                }

                (true, "sensitive tool requires approval".to_string())
            }
        }
    }

    /// Records a session-level allow decision (`ApprovalDecision::AllowSession`).
    /// Dangerous or shell-chained commands are intentionally NOT learned into the prefix allowlist.
    pub fn record_session_allow(&mut self, call: &ToolCall) -> Option<String> {
        if is_sandbox_escalation(call).is_some() {
            return None;
        }
        if is_workspace_edit_tool(&call.name) {
            self.allow_workspace_edits = true;
            return Some("workspace file edits".to_string());
        }
        if is_command_tool(&call.name) {
            let cmd = extract_command_str(&call.args);
            let prefix = extract_command_prefix(&cmd)?;
            self.allowed_command_prefixes.insert(prefix.clone());
            return Some(format!("command prefix '{prefix}'"));
        }
        self.allowed_tools.insert(call.name.clone());
        Some(call.name.clone())
    }

    fn matches_allowed_command(&self, cmd: &str) -> bool {
        let normalized = normalize_ws(cmd);
        self.allowed_command_prefixes.iter().any(|prefix| {
            let p = prefix.trim();
            !p.is_empty()
                && (normalized == p || normalized.starts_with(&format!("{p} ")))
        })
    }
}

pub fn is_workspace_edit_tool(name: &str) -> bool {
    matches!(name, "write_file" | "edit_file" | "delete_file")
}

pub fn is_command_tool(name: &str) -> bool {
    matches!(name, "run_command" | "start_terminal")
}

/// Returns `Some(reason)` when `call` is a `run_command` or `start_terminal` requesting
/// single-command out-of-sandbox escalation (`bypass_sandbox: true`).
pub fn is_sandbox_escalation(call: &ToolCall) -> Option<String> {
    if !is_command_tool(&call.name) {
        return None;
    }
    let trimmed = call.args.trim();
    if !trimmed.starts_with('{') {
        return None;
    }
    let Value::Object(map) = serde_json::from_str::<Value>(trimmed).ok()? else {
        return None;
    };
    if !map
        .get("bypass_sandbox")
        .and_then(Value::as_bool)
        .unwrap_or(false)
    {
        return None;
    }
    let reason = map
        .get("escalation_reason")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or("command requested host filesystem and network access");
    Some(reason.to_string())
}

/// Flags commands that pose irreversible or elevated risk regardless of prefix allowlist.
pub fn detect_dangerous_command(cmd: &str) -> Option<&'static str> {
    let lower = normalize_ws(cmd).to_ascii_lowercase();
    for (pat, reason) in DANGEROUS_PATTERNS {
        if lower.contains(pat) {
            return Some(reason);
        }
    }
    None
}

/// Returns `true` if `cmd` uses shell chaining, piping, redirection, or command substitution
/// so safe prefixes like `cargo test` cannot piggyback arbitrary commands (`cargo test && rm -rf /`).
pub fn has_shell_chaining_or_redirect(cmd: &str) -> bool {
    cmd.contains(';')
        || cmd.contains("&&")
        || cmd.contains("||")
        || cmd.contains('|')
        || cmd.contains('`')
        || cmd.contains("$(")
        || cmd.contains('>')
        || cmd.contains('<')
        || cmd.contains('\n')
        || cmd.contains('\r')
}

/// Extracts a safe prefix for session command allowlisting (`"cargo test"`, `"git status"`, `"pytest"`).
/// Returns `None` for empty, dangerous, or chained/redirected shell commands.
pub fn extract_command_prefix(cmd: &str) -> Option<String> {
    let normalized = normalize_ws(cmd);
    if normalized.is_empty()
        || detect_dangerous_command(&normalized).is_some()
        || has_shell_chaining_or_redirect(&normalized)
    {
        return None;
    }
    let parts: Vec<&str> = normalized.split(' ').collect();
    let first = parts.first()?;
    let first_lower = first.to_ascii_lowercase();
    if SUBCOMMAND_CLIS.iter().any(|cli| *cli == first_lower)
        && let Some(second) = parts.get(1)
        && !second.starts_with('-')
    {
        return Some(format!("{first} {second}"));
    }
    Some((*first).to_string())
}

fn extract_command_str(raw: &str) -> String {
    let trimmed = raw.trim();
    if trimmed.starts_with('{')
        && let Ok(Value::Object(map)) = serde_json::from_str::<Value>(trimmed)
    {
        return ["command", "cmd", "input"]
            .iter()
            .find_map(|k| map.get(*k).and_then(Value::as_str))
            .unwrap_or("")
            .trim()
            .to_string();
    }
    trimmed.to_string()
}

fn normalize_ws(raw: &str) -> String {
    raw.split_whitespace().collect::<Vec<_>>().join(" ")
}
