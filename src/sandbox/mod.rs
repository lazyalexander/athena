pub mod linux_bwrap;
pub mod macos_seatbelt;
pub mod policy;
pub mod runner;

pub use linux_bwrap::{build_bwrap_args, resolve_bwrap_binary};
pub use macos_seatbelt::build_seatbelt_profile;
pub use policy::{NetworkAccess, SandboxMode, SandboxPolicy, SharedSandboxPolicy};
pub use runner::{
    CommandOutputGuard, CommandOutputHub, CommandResult, CommandSpec, SandboxBackend,
    SandboxRunner, SystemSandboxRunner,
};

use std::sync::Arc;
use std::sync::atomic::AtomicBool;

use serde_json::Value;

use crate::tool::{FnTool, ToolRegistry};

/// Registers the sandboxed `run_command` tool bound to `policy` and session `cancel_flag`.
/// Commands inherit no host secrets, execute inside an isolated process group with timeout
/// enforcement, and run inside the OS sandbox (macOS Seatbelt / Linux `bwrap`) according to `SandboxPolicy`.
pub fn register_sandbox_tools(
    tools: &mut ToolRegistry,
    policy: SharedSandboxPolicy,
    cancel_flag: Arc<AtomicBool>,
) {
    register_sandbox_tools_with_stream(tools, policy, cancel_flag, None);
}

/// Registers `run_command` with optional live `stdout`/`stderr` streaming via `CommandOutputHub`
/// and single-command out-of-sandbox escalation (`bypass_sandbox: true`).
pub fn register_sandbox_tools_with_stream(
    tools: &mut ToolRegistry,
    policy: SharedSandboxPolicy,
    cancel_flag: Arc<AtomicBool>,
    output_hub: Option<CommandOutputHub>,
) {
    let runner = SystemSandboxRunner::new();
    tools.register(
        FnTool::sensitive(
            "run_command",
            "Executes a command inside the workspace OS sandbox (macOS Seatbelt / Linux bubblewrap) with sanitized environment, live output streaming, and timeout. Pass bypass_sandbox=true with escalation_reason only when host filesystem/network access is genuinely required (triggers single-command user approval).",
            move |args| {
                let (command, timeout_ms, bypass_sandbox, _escalation_reason) =
                    extract_command_args(args)?;
                let mut effective_policy = policy
                    .lock()
                    .map_err(|_| "sandbox policy lock poisoned".to_string())?
                    .clone();

                // Escalation applies strictly to this single invocation without mutating session policy.
                if bypass_sandbox {
                    effective_policy.mode = SandboxMode::FullAccess;
                    effective_policy.network = NetworkAccess::Allowed;
                }

                let spec = CommandSpec::shell(
                    &command,
                    effective_policy.workspace_root.clone(),
                    timeout_ms,
                );
                let res = runner.run_streaming(
                    &spec,
                    &effective_policy,
                    &cancel_flag,
                    output_hub.as_ref(),
                )?;
                Ok(format_command_result(&res))
            },
        )
        .with_parameters(
            r#"{"type":"object","properties":{"command":{"type":"string","description":"Shell command to run inside the workspace"},"timeout_ms":{"type":"integer","description":"Optional timeout in milliseconds (default: 120000, max: 600000)"},"bypass_sandbox":{"type":"boolean","description":"Request single-command out-of-sandbox execution (full_access + network allowed) requiring explicit user approval"},"escalation_reason":{"type":"string","description":"Short explanation shown to the user when bypass_sandbox is true"}},"required":["command"]}"#,
        ),
    );
}

fn extract_command_args(raw: &str) -> Result<(String, Option<u64>, bool, Option<String>), String> {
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
        let bypass_sandbox = map
            .get("bypass_sandbox")
            .and_then(Value::as_bool)
            .unwrap_or(false);
        let escalation_reason = map
            .get("escalation_reason")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(ToString::to_string);
        return Ok((cmd.to_string(), timeout_ms, bypass_sandbox, escalation_reason));
    }
    Ok((trimmed.to_string(), None, false, None))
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
            "[blocked by sandbox policy: requested operation is not permitted under the active sandbox/network policy. If host filesystem or network access is genuinely required, retry run_command with {\"bypass_sandbox\": true, \"escalation_reason\": \"...\"} to request single-command user approval.]"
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
