use std::env;
use std::fs;
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::Arc;
use std::thread;
use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use crate::types::{StopReason, ToolCall, ToolResult};

const MAX_CONFIG_BYTES: usize = 256 * 1024;
const DEFAULT_HOOK_TIMEOUT_MS: u64 = 10_000;
const MIN_HOOK_TIMEOUT_MS: u64 = 100;
const MAX_HOOK_TIMEOUT_MS: u64 = 120_000;
const MAX_HOOK_OUTPUT_BYTES: usize = 16 * 1024;
const MAX_MODEL_FEEDBACK_CHARS: usize = 2_000;

fn default_timeout_ms() -> u64 {
    DEFAULT_HOOK_TIMEOUT_MS
}

fn default_enabled() -> bool {
    true
}

/// Lifecycle points at which user/workspace shell hooks can execute.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
pub enum HookEvent {
    PreToolUse,
    PostToolUse,
    PostEdit,
    TurnEnd,
}

impl HookEvent {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::PreToolUse => "PreToolUse",
            Self::PostToolUse => "PostToolUse",
            Self::PostEdit => "PostEdit",
            Self::TurnEnd => "TurnEnd",
        }
    }

    pub fn parse(raw: &str) -> Option<Self> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "pretooluse" | "pre_tool_use" => Some(Self::PreToolUse),
            "posttooluse" | "post_tool_use" => Some(Self::PostToolUse),
            "postedit" | "post_edit" => Some(Self::PostEdit),
            "turnend" | "turn_end" => Some(Self::TurnEnd),
            _ => None,
        }
    }
}

/// A single configured shell hook triggered on matching events/tools/files.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct HookRule {
    #[serde(default)]
    pub matcher: Option<String>,
    pub command: String,
    #[serde(default = "default_timeout_ms")]
    pub timeout_ms: u64,
    #[serde(default = "default_enabled")]
    pub enabled: bool,
}

/// Merged global + workspace lifecycle hook configuration.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct HooksConfig {
    pub pre_tool_use: Vec<HookRule>,
    pub post_tool_use: Vec<HookRule>,
    pub post_edit: Vec<HookRule>,
    pub turn_end: Vec<HookRule>,
}

impl HooksConfig {
    pub fn is_empty(&self) -> bool {
        self.pre_tool_use.is_empty()
            && self.post_tool_use.is_empty()
            && self.post_edit.is_empty()
            && self.turn_end.is_empty()
    }

    pub fn rules_for(&self, event: HookEvent) -> &[HookRule] {
        match event {
            HookEvent::PreToolUse => &self.pre_tool_use,
            HookEvent::PostToolUse => &self.post_tool_use,
            HookEvent::PostEdit => &self.post_edit,
            HookEvent::TurnEnd => &self.turn_end,
        }
    }

    pub fn all_rules(&self) -> Vec<(HookEvent, &HookRule)> {
        let mut out = Vec::new();
        for ev in [
            HookEvent::PreToolUse,
            HookEvent::PostEdit,
            HookEvent::PostToolUse,
            HookEvent::TurnEnd,
        ] {
            for rule in self.rules_for(ev) {
                out.push((ev, rule));
            }
        }
        out
    }

    /// Loads global (`$ATHENA_HOME/hooks.json` or `~/.athena/hooks.json`) and workspace
    /// (`<workspace>/.athena/hooks.json`) hooks. Workspace rules append after global rules.
    pub fn for_workspace(workspace_root: impl AsRef<Path>) -> Self {
        let global_dir = env::var_os("ATHENA_HOME")
            .filter(|v| !v.is_empty())
            .map(PathBuf::from)
            .or_else(|| env::var_os("HOME").map(|h| PathBuf::from(h).join(".athena")));
        Self::load(workspace_root, global_dir.as_deref())
    }

    pub fn load(workspace_root: impl AsRef<Path>, global_dir: Option<&Path>) -> Self {
        let mut cfg = Self::default();
        if let Some(gdir) = global_dir
            && let Some(layer) = read_hooks_config_file(gdir, "hooks.json")
        {
            cfg.extend_from(layer);
        }
        let ws_athena = workspace_root.as_ref().join(".athena");
        if let Some(layer) = read_hooks_config_file(&ws_athena, "hooks.json") {
            cfg.extend_from(layer);
        }
        cfg
    }

    fn extend_from(&mut self, other: HooksConfig) {
        self.pre_tool_use.extend(other.pre_tool_use);
        self.post_tool_use.extend(other.post_tool_use);
        self.post_edit.extend(other.post_edit);
        self.turn_end.extend(other.turn_end);
    }

    fn push_rule(&mut self, event: HookEvent, mut rule: HookRule) {
        if !rule.enabled || rule.command.trim().is_empty() {
            return;
        }
        rule.command = rule.command.trim().to_string();
        rule.timeout_ms = rule
            .timeout_ms
            .clamp(MIN_HOOK_TIMEOUT_MS, MAX_HOOK_TIMEOUT_MS);
        match event {
            HookEvent::PreToolUse => self.pre_tool_use.push(rule),
            HookEvent::PostToolUse => self.post_tool_use.push(rule),
            HookEvent::PostEdit => self.post_edit.push(rule),
            HookEvent::TurnEnd => self.turn_end.push(rule),
        }
    }
}

fn read_hooks_config_file(base_dir: &Path, filename: &str) -> Option<HooksConfig> {
    let canon_dir = fs::canonicalize(base_dir).ok()?;
    let target = base_dir.join(filename);
    let meta = fs::symlink_metadata(&target).ok()?;
    if meta.is_dir() || meta.len() as usize > MAX_CONFIG_BYTES {
        return None;
    }
    let canon_file = fs::canonicalize(&target).ok()?;
    if !canon_file.starts_with(&canon_dir) || !canon_file.is_file() {
        return None;
    }
    let raw = fs::read_to_string(&canon_file).ok()?;
    parse_hooks_json(&raw)
}

fn parse_hooks_json(raw: &str) -> Option<HooksConfig> {
    let root: Value = serde_json::from_str(raw).ok()?;
    let obj = root.as_object()?;
    let hooks_map = obj
        .get("hooks")
        .and_then(Value::as_object)
        .unwrap_or(obj);

    let mut cfg = HooksConfig::default();
    for (key, val) in hooks_map {
        let Some(event) = HookEvent::parse(key) else {
            continue;
        };
        let Some(arr) = val.as_array() else {
            continue;
        };
        for item in arr {
            if let Ok(rule) = serde_json::from_value::<HookRule>(item.clone()) {
                cfg.push_rule(event, rule);
            }
        }
    }
    Some(cfg)
}

/// Outcome recorded for a single executed hook rule.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HookRunOutcome {
    pub event: HookEvent,
    pub command: String,
    pub exit_code: i32,
    pub ok: bool,
    pub blocked: bool,
    pub timed_out: bool,
    pub stdout: String,
    pub stderr: String,
}

impl HookRunOutcome {
    pub fn summary_output(&self) -> String {
        let mut parts = Vec::new();
        if self.timed_out {
            parts.push("timed out".to_string());
        } else {
            parts.push(format!("exit={}", self.exit_code));
        }
        let detail = if !self.stderr.trim().is_empty() {
            self.stderr.trim()
        } else {
            self.stdout.trim()
        };
        if !detail.is_empty() {
            parts.push(truncate_chars(detail, MAX_MODEL_FEEDBACK_CHARS));
        }
        parts.join(": ")
    }
}

/// Aggregated result from evaluating `PreToolUse` hooks for a single tool call.
#[derive(Debug, Clone, Default)]
pub struct PreToolHookVerdict {
    pub blocked_reason: Option<String>,
    pub outcomes: Vec<HookRunOutcome>,
}

pub type SharedHookRunner = Arc<HookRunner>;

/// Executes configured lifecycle hooks in workspace context with stdin JSON payloads and timeouts.
#[derive(Debug, Clone)]
pub struct HookRunner {
    workspace_root: PathBuf,
    config: HooksConfig,
}

impl HookRunner {
    pub fn new(workspace_root: impl Into<PathBuf>, config: HooksConfig) -> Self {
        Self {
            workspace_root: workspace_root.into(),
            config,
        }
    }

    pub fn for_workspace(workspace_root: impl AsRef<Path>) -> Self {
        let root = workspace_root.as_ref().to_path_buf();
        let config = HooksConfig::for_workspace(&root);
        Self::new(root, config)
    }

    pub fn shared(self) -> SharedHookRunner {
        Arc::new(self)
    }

    pub fn config(&self) -> &HooksConfig {
        &self.config
    }

    /// Fast in-memory check whether any `PreToolUse` rule matches `call`.
    /// Lets non-matching parallel read-only tools stay concurrent.
    pub fn matches_pre_tool(&self, call: &ToolCall) -> bool {
        if self.config.pre_tool_use.is_empty() {
            return false;
        }
        let file_path = extract_tool_file_path(call);
        self.config
            .pre_tool_use
            .iter()
            .any(|rule| rule_matches_tool(rule, &call.name, file_path.as_deref()))
    }

    /// Evaluates matching `PreToolUse` hooks sequentially until completion or first block.
    pub fn run_pre_tool_use(&self, step: usize, call: &ToolCall) -> PreToolHookVerdict {
        if self.config.pre_tool_use.is_empty() {
            return PreToolHookVerdict::default();
        }
        let file_path = extract_tool_file_path(call);
        let args_val = parse_args_for_payload(&call.args);
        let payload = json!({
            "event": HookEvent::PreToolUse.as_str(),
            "workspace": self.workspace_root.display().to_string(),
            "step": step,
            "tool_name": call.name,
            "call_id": call.id,
            "args": args_val,
            "file_path": file_path,
        });

        let mut verdict = PreToolHookVerdict::default();
        for rule in &self.config.pre_tool_use {
            if !rule_matches_tool(rule, &call.name, file_path.as_deref()) {
                continue;
            }
            let mut outcome = self.exec_rule(
                HookEvent::PreToolUse,
                rule,
                &payload,
                Some(&call.name),
                file_path.as_deref(),
            );
            let block_reason = evaluate_pre_hook_block(&outcome);
            if let Some(reason) = block_reason {
                outcome.blocked = true;
                outcome.ok = false;
                verdict.blocked_reason = Some(format!(
                    "blocked by PreToolUse hook (`{}`): {}",
                    rule.command, reason
                ));
                verdict.outcomes.push(outcome);
                break;
            }
            verdict.outcomes.push(outcome);
        }
        verdict
    }

    /// Runs matching `PostEdit` hooks after a successful `write_file`/`edit_file`/`edit_file_hunks`.
    pub fn run_post_edit(
        &self,
        step: usize,
        call: &ToolCall,
        result: &ToolResult,
    ) -> Vec<HookRunOutcome> {
        if self.config.post_edit.is_empty()
            || result.is_error
            || !is_edit_write_tool(&call.name)
        {
            return Vec::new();
        }
        let Some(file_path) = extract_tool_file_path(call) else {
            return Vec::new();
        };
        let payload = json!({
            "event": HookEvent::PostEdit.as_str(),
            "workspace": self.workspace_root.display().to_string(),
            "step": step,
            "tool_name": call.name,
            "call_id": call.id,
            "file_path": file_path,
        });

        let mut outcomes = Vec::new();
        for rule in &self.config.post_edit {
            if !rule_matches_edit(rule, &file_path, &call.name) {
                continue;
            }
            outcomes.push(self.exec_rule(
                HookEvent::PostEdit,
                rule,
                &payload,
                Some(&call.name),
                Some(&file_path),
            ));
        }
        outcomes
    }

    /// Runs matching `PostToolUse` hooks after any executed tool completes.
    pub fn run_post_tool_use(
        &self,
        step: usize,
        call: &ToolCall,
        result: &ToolResult,
    ) -> Vec<HookRunOutcome> {
        if self.config.post_tool_use.is_empty() {
            return Vec::new();
        }
        let file_path = extract_tool_file_path(call);
        let payload = json!({
            "event": HookEvent::PostToolUse.as_str(),
            "workspace": self.workspace_root.display().to_string(),
            "step": step,
            "tool_name": call.name,
            "call_id": call.id,
            "args": parse_args_for_payload(&call.args),
            "is_error": result.is_error,
            "output_preview": truncate_chars(&result.output, 4_096),
            "file_path": file_path,
        });

        let mut outcomes = Vec::new();
        for rule in &self.config.post_tool_use {
            if !rule_matches_tool(rule, &call.name, file_path.as_deref()) {
                continue;
            }
            outcomes.push(self.exec_rule(
                HookEvent::PostToolUse,
                rule,
                &payload,
                Some(&call.name),
                file_path.as_deref(),
            ));
        }
        outcomes
    }

    /// Runs matching `TurnEnd` hooks when an agent turn reaches `FinalAnswer` or `MaxStepsReached`.
    pub fn run_turn_end(
        &self,
        steps: usize,
        stop_reason: StopReason,
        reply: &str,
    ) -> Vec<HookRunOutcome> {
        if self.config.turn_end.is_empty() {
            return Vec::new();
        }
        let reason_str = match stop_reason {
            StopReason::FinalAnswer => "final_answer",
            StopReason::MaxStepsReached => "max_steps_reached",
        };
        let payload = json!({
            "event": HookEvent::TurnEnd.as_str(),
            "workspace": self.workspace_root.display().to_string(),
            "steps": steps,
            "stop_reason": reason_str,
            "reply_preview": truncate_chars(reply, 4_096),
        });

        let mut outcomes = Vec::new();
        for rule in &self.config.turn_end {
            if !rule_matches_token(rule, reason_str) {
                continue;
            }
            outcomes.push(self.exec_rule(HookEvent::TurnEnd, rule, &payload, None, None));
        }
        outcomes
    }

    fn exec_rule(
        &self,
        event: HookEvent,
        rule: &HookRule,
        payload: &Value,
        tool_name: Option<&str>,
        file_path: Option<&str>,
    ) -> HookRunOutcome {
        let mut cmd = Command::new("/bin/sh");
        cmd.arg("-c")
            .arg(&rule.command)
            .current_dir(&self.workspace_root)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .env("ATHENA_HOOK_EVENT", event.as_str())
            .env("ATHENA_WORKSPACE", &self.workspace_root);
        if let Some(t) = tool_name {
            cmd.env("ATHENA_TOOL_NAME", t);
        }
        if let Some(f) = file_path {
            cmd.env("ATHENA_HOOK_FILE", f);
        }
        #[cfg(unix)]
        {
            use std::os::unix::process::CommandExt;
            cmd.process_group(0);
        }

        let mut child = match cmd.spawn() {
            Ok(c) => c,
            Err(err) => {
                return HookRunOutcome {
                    event,
                    command: rule.command.clone(),
                    exit_code: -1,
                    ok: false,
                    blocked: false,
                    timed_out: false,
                    stdout: String::new(),
                    stderr: format!("failed to spawn hook: {err}"),
                };
            }
        };

        if let Some(mut stdin) = child.stdin.take() {
            let serialized = serde_json::to_string(payload).unwrap_or_else(|_| "{}".to_string());
            let _ = stdin.write_all(serialized.as_bytes());
            let _ = stdin.write_all(b"\n");
            let _ = stdin.flush();
        }

        let stdout_handle = child.stdout.take().map(spawn_bounded_reader);
        let stderr_handle = child.stderr.take().map(spawn_bounded_reader);

        let timeout = Duration::from_millis(
            rule.timeout_ms
                .clamp(MIN_HOOK_TIMEOUT_MS, MAX_HOOK_TIMEOUT_MS),
        );
        let deadline = Instant::now() + timeout;
        let mut timed_out = false;
        let exit_code = loop {
            match child.try_wait() {
                Ok(Some(st)) => break st.code().unwrap_or(-1),
                Ok(None) => {
                    if Instant::now() >= deadline {
                        timed_out = true;
                        kill_process_group(&mut child);
                        let _ = child.wait();
                        break -1;
                    }
                    thread::sleep(Duration::from_millis(10));
                }
                Err(_) => {
                    kill_process_group(&mut child);
                    let _ = child.wait();
                    break -1;
                }
            }
        };

        let stdout = stdout_handle
            .and_then(|h| h.join().ok())
            .unwrap_or_default();
        let stderr = stderr_handle
            .and_then(|h| h.join().ok())
            .unwrap_or_default();
        let ok = !timed_out && exit_code == 0;

        HookRunOutcome {
            event,
            command: rule.command.clone(),
            exit_code,
            ok,
            blocked: false,
            timed_out,
            stdout,
            stderr,
        }
    }
}

fn evaluate_pre_hook_block(outcome: &HookRunOutcome) -> Option<String> {
    if outcome.timed_out {
        return Some("hook timed out".to_string());
    }
    if outcome.exit_code != 0 {
        let detail = if !outcome.stderr.trim().is_empty() {
            outcome.stderr.trim().to_string()
        } else if !outcome.stdout.trim().is_empty() {
            outcome.stdout.trim().to_string()
        } else {
            format!("exited with status {}", outcome.exit_code)
        };
        return Some(truncate_chars(&detail, MAX_MODEL_FEEDBACK_CHARS));
    }
    let trimmed = outcome.stdout.trim();
    if trimmed.starts_with('{')
        && let Ok(Value::Object(map)) = serde_json::from_str::<Value>(trimmed)
    {
        let explicit_block = map
            .get("block")
            .and_then(Value::as_bool)
            .unwrap_or(false)
            || matches!(
                map.get("decision")
                    .and_then(Value::as_str)
                    .map(|s| s.to_ascii_lowercase())
                    .as_deref(),
                Some("deny" | "block")
            );
        if explicit_block {
            let reason = map
                .get("reason")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .unwrap_or("denied by hook JSON response");
            return Some(truncate_chars(reason, MAX_MODEL_FEEDBACK_CHARS));
        }
    }
    None
}

/// Formats non-empty `PostEdit` or failing `PostToolUse` hook output appended to tool results.
pub fn format_post_hook_feedback(outcomes: &[HookRunOutcome]) -> Option<String> {
    let mut lines = Vec::new();
    for out in outcomes {
        if out.timed_out || !out.ok {
            lines.push(format!(
                "[hook {} error ({}): {}]",
                out.event.as_str(),
                out.command,
                out.summary_output()
            ));
        } else if out.event == HookEvent::PostEdit {
            let detail = if !out.stderr.trim().is_empty() {
                out.stderr.trim()
            } else {
                out.stdout.trim()
            };
            if !detail.is_empty() {
                lines.push(format!(
                    "[hook {} ({}): {}]",
                    out.event.as_str(),
                    out.command,
                    truncate_chars(detail, MAX_MODEL_FEEDBACK_CHARS)
                ));
            }
        }
    }
    if lines.is_empty() {
        None
    } else {
        Some(lines.join("\n"))
    }
}

pub fn is_edit_write_tool(name: &str) -> bool {
    matches!(name, "write_file" | "edit_file" | "edit_file_hunks")
}

/// Extracts a workspace-relative file path from file-targeting tool arguments if present.
pub fn extract_tool_file_path(call: &ToolCall) -> Option<String> {
    if !matches!(
        call.name.as_str(),
        "read_file"
            | "write_file"
            | "edit_file"
            | "edit_file_hunks"
            | "delete_file"
            | "lsp_definition"
            | "lsp_references"
            | "lsp_hover"
            | "lsp_symbols"
            | "lsp_diagnostics"
    ) {
        return None;
    }
    let trimmed = call.args.trim();
    if trimmed.is_empty() {
        return None;
    }
    if trimmed.starts_with('{') {
        let Value::Object(map) = serde_json::from_str::<Value>(trimmed).ok()? else {
            return None;
        };
        return ["path", "file_path", "target_file"]
            .iter()
            .find_map(|k| map.get(*k).and_then(Value::as_str))
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(ToString::to_string);
    }
    // Support line-based fallback args (e.g. DemoModel `write_file` = "path\ncontent" or `read_file` = "path").
    let first_line = trimmed.lines().next()?.trim();
    let candidate = match call.name.as_str() {
        "read_file" => first_line.split_whitespace().next().unwrap_or(""),
        _ => first_line,
    };
    if candidate.is_empty() {
        None
    } else {
        Some(candidate.to_string())
    }
}

fn rule_matches_tool(rule: &HookRule, tool_name: &str, file_path: Option<&str>) -> bool {
    matcher_tokens(rule.matcher.as_deref()).is_none_or(|tokens| {
        tokens.into_iter().any(|tok| {
            glob_match(tok, tool_name)
                || file_path.is_some_and(|fp| match_path_token(tok, fp))
        })
    })
}

fn rule_matches_edit(rule: &HookRule, file_path: &str, tool_name: &str) -> bool {
    matcher_tokens(rule.matcher.as_deref()).is_none_or(|tokens| {
        tokens
            .into_iter()
            .any(|tok| match_path_token(tok, file_path) || glob_match(tok, tool_name))
    })
}

fn rule_matches_token(rule: &HookRule, value: &str) -> bool {
    matcher_tokens(rule.matcher.as_deref())
        .is_none_or(|tokens| tokens.into_iter().any(|tok| glob_match(tok, value)))
}

fn matcher_tokens(matcher: Option<&str>) -> Option<Vec<&str>> {
    let raw = matcher.map(str::trim).unwrap_or("");
    if raw.is_empty() || raw == "*" {
        return None;
    }
    let tokens: Vec<&str> = raw
        .split('|')
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .collect();
    if tokens.is_empty() || tokens.contains(&"*") {
        None
    } else {
        Some(tokens)
    }
}

fn match_path_token(pattern: &str, rel_path: &str) -> bool {
    if glob_match(pattern, rel_path) {
        return true;
    }
    if !pattern.contains('/')
        && let Some(base) = Path::new(rel_path).file_name().and_then(|n| n.to_str())
    {
        return glob_match(pattern, base);
    }
    false
}

fn glob_match(pattern: &str, text: &str) -> bool {
    let p: Vec<char> = pattern.chars().collect();
    let t: Vec<char> = text.chars().collect();
    let mut dp = vec![vec![false; t.len() + 1]; p.len() + 1];
    dp[0][0] = true;
    for i in 1..=p.len() {
        if p[i - 1] == '*' {
            dp[i][0] = dp[i - 1][0];
        }
    }
    for i in 1..=p.len() {
        for j in 1..=t.len() {
            dp[i][j] = match p[i - 1] {
                '*' => dp[i - 1][j] || dp[i][j - 1],
                '?' => dp[i - 1][j - 1],
                ch => dp[i - 1][j - 1] && ch.eq_ignore_ascii_case(&t[j - 1]),
            };
        }
    }
    dp[p.len()][t.len()]
}

fn parse_args_for_payload(raw: &str) -> Value {
    serde_json::from_str::<Value>(raw.trim()).unwrap_or_else(|_| Value::String(raw.to_string()))
}

fn spawn_bounded_reader<R: Read + Send + 'static>(mut reader: R) -> thread::JoinHandle<String> {
    thread::spawn(move || {
        let mut buf = Vec::new();
        let mut chunk = [0u8; 4096];
        while let Ok(n) = reader.read(&mut chunk) {
            if n == 0 {
                break;
            }
            if buf.len() < MAX_HOOK_OUTPUT_BYTES {
                let take = (MAX_HOOK_OUTPUT_BYTES - buf.len()).min(n);
                buf.extend_from_slice(&chunk[..take]);
            }
        }
        String::from_utf8_lossy(&buf).to_string()
    })
}

fn kill_process_group(child: &mut Child) {
    #[cfg(unix)]
    {
        unsafe extern "C" {
            fn kill(pid: i32, sig: i32) -> i32;
        }
        let pid = child.id() as i32;
        if pid > 0 {
            unsafe {
                let _ = kill(-pid, 15);
                thread::sleep(Duration::from_millis(20));
                let _ = kill(-pid, 9);
            }
        }
    }
    let _ = child.kill();
}

fn truncate_chars(text: &str, max_chars: usize) -> String {
    let count = text.chars().count();
    if count <= max_chars {
        return text.to_string();
    }
    let prefix: String = text.chars().take(max_chars).collect();
    format!("{prefix}...")
}
