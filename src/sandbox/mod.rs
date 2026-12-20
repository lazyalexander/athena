pub mod macos_seatbelt;
pub mod policy;
pub mod runner;

pub use macos_seatbelt::build_seatbelt_profile;
pub use policy::{NetworkAccess, SandboxMode, SandboxPolicy, SharedSandboxPolicy};
pub use runner::{CommandResult, CommandSpec, SandboxBackend, SandboxRunner, SystemSandboxRunner};

use std::sync::Arc;
use std::sync::atomic::AtomicBool;

use serde_json::Value;

use crate::tool::{FnTool, ToolRegistry};

/// Registers the sandboxed `run_command` tool bound to `policy` and session `cancel_flag`.
/// Commands inherit no host secrets, execute inside an isolated process group with timeout
/// enforcement, and on macOS run inside `/usr/bin/sandbox-exec` according to `SandboxPolicy`.
pub fn register_sandbox_tools(
    tools: &mut ToolRegistry,
    policy: SharedSandboxPolicy,
    cancel_flag: Arc<AtomicBool>,
) {
    let runner = SystemSandboxRunner::new();
    tools.register(
        FnTool::sensitive(
            "run_command",
            "Executes a command inside the workspace sandbox (macOS Seatbelt) with sanitized environment and timeout.",
            move |args| {
                let (command, timeout_ms) = extract_command_args(args)?;
                let current_policy = policy
                    .lock()
                    .map_err(|_| "sandbox policy lock poisoned".to_string())?
                    .clone();

                let spec = CommandSpec::shell(&command, current_policy.workspace_root.clone(), timeout_ms);
                let res = runner.run(&spec, &current_policy, &cancel_flag)?;
                Ok(format_command_result(&res))
            },
        )
        .with_parameters(
            r#"{"type":"object","properties":{"command":{"type":"string","description":"Shell command to run inside the workspace"},"timeout_ms":{"type":"integer","description":"Optional timeout in milliseconds"}},"required":["command"]}"#,
        ),
    );
}

fn extract_command_args(raw: &str) -> Result<(String, Option<u64>), String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err("command cannot be empty".to_string());
    }
    if trimmed.starts_with('{')
        && let Ok(Value::Object(map)) = serde_json::from_str::<Value>(trimmed)
    {
        let cmd = ["command", "cmd", "input"]
            .iter()
            .find_map(|k| map.get(*k).and_then(Value::as_str))
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .ok_or_else(|| "missing 'command' field in JSON arguments".to_string())?;
        let timeout_ms = map.get("timeout_ms").and_then(Value::as_u64);
        return Ok((cmd.to_string(), timeout_ms));
    }
    Ok((trimmed.to_string(), None))
}

fn format_command_result(res: &CommandResult) -> String {
    let mut lines = Vec::new();
    let status_tag = if res.cancelled {
        "cancelled"
    } else if res.timed_out {
        "timed_out"
    } else {
        "completed"
    };
    lines.push(format!(
        "[sandbox: {} | status: {} | exit_code: {}]",
        res.sandbox_used, status_tag, res.exit_code
    ));
    if res.sandbox_blocked {
        lines.push(
            "[blocked by sandbox policy: requested operation is not permitted under the active sandbox/network policy]"
                .to_string(),
        );
    }
    if !res.stdout.trim().is_empty() {
        lines.push(format!("stdout:\n{}", res.stdout.trim_end()));
    }
    if !res.stderr.trim().is_empty() {
        lines.push(format!("stderr:\n{}", res.stderr.trim_end()));
    }
    lines.join("\n")
}
