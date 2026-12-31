use std::collections::VecDeque;
use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};

use athena::{
    Agent, AgentConfig, AgentEvent, HookEvent, HookRunner, HooksConfig, Message, Model,
    ModelOutput, StopReason, ToolCall, ToolRegistry, ToolSpec, Workspace,
    register_workspace_tools,
};
use serde_json::{Value, json};

static NEXT_TEMP_ID: AtomicU64 = AtomicU64::new(1);

fn make_temp_dir(label: &str) -> PathBuf {
    let seq = NEXT_TEMP_ID.fetch_add(1, Ordering::Relaxed);
    let dir = std::env::temp_dir().join(format!(
        "athena_hooks_headless_{label}_{}_{}",
        std::process::id(),
        seq
    ));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).expect("create temp dir");
    fs::canonicalize(&dir).unwrap_or(dir)
}

struct ScriptedModel {
    responses: VecDeque<ModelOutput>,
    seen: Arc<Mutex<Vec<Vec<Message>>>>,
}

impl ScriptedModel {
    fn new(responses: Vec<ModelOutput>) -> (Self, Arc<Mutex<Vec<Vec<Message>>>>) {
        let seen = Arc::new(Mutex::new(Vec::new()));
        (
            Self {
                responses: responses.into(),
                seen: Arc::clone(&seen),
            },
            seen,
        )
    }
}

impl Model for ScriptedModel {
    fn generate(
        &mut self,
        messages: &[Message],
        _tools: &[ToolSpec],
    ) -> Result<ModelOutput, String> {
        self.seen.lock().unwrap().push(messages.to_vec());
        Ok(self
            .responses
            .pop_front()
            .unwrap_or_else(|| ModelOutput::text("done")))
    }
}

fn write_hooks_json(base_dir: &Path, content: &Value) {
    fs::create_dir_all(base_dir).expect("create hooks parent dir");
    fs::write(
        base_dir.join("hooks.json"),
        serde_json::to_string_pretty(content).unwrap(),
    )
    .expect("write hooks.json");
}

#[test]
fn hooks_config_merges_global_and_workspace_and_ignores_symlinks() {
    let dir = make_temp_dir("cfg");
    let global_dir = dir.join("global_athena");
    let ws_root = dir.join("ws");
    fs::create_dir_all(ws_root.join(".athena")).expect("create ws .athena");

    write_hooks_json(
        &global_dir,
        &json!({
            "hooks": {
                "PreToolUse": [
                    { "matcher": "run_command", "command": "echo global-pre" },
                    { "matcher": "write_file", "command": "echo disabled", "enabled": false }
                ]
            }
        }),
    );

    write_hooks_json(
        &ws_root.join(".athena"),
        &json!({
            "hooks": {
                "PreToolUse": [
                    { "matcher": "write_file|edit_file", "command": "echo ws-pre" }
                ],
                "PostEdit": [
                    { "matcher": "*.rs", "command": "echo ws-post-edit", "timeout_ms": 5000 }
                ],
                "TurnEnd": [
                    { "command": "echo ws-turn-end" }
                ]
            }
        }),
    );

    let cfg = HooksConfig::load(&ws_root, Some(&global_dir));
    assert_eq!(cfg.pre_tool_use.len(), 2);
    assert_eq!(cfg.pre_tool_use[0].command, "echo global-pre");
    assert_eq!(cfg.pre_tool_use[1].command, "echo ws-pre");
    assert_eq!(cfg.post_edit.len(), 1);
    assert_eq!(cfg.turn_end.len(), 1);

    // Reject symlinked hooks.json outside workspace
    let evil_dir = make_temp_dir("evil");
    let evil_ws = dir.join("ws_sym");
    fs::create_dir_all(evil_ws.join(".athena")).unwrap();
    fs::write(
        evil_dir.join("hooks.json"),
        r#"{"hooks":{"TurnEnd":[{"command":"echo evil"}]}}"#,
    )
    .unwrap();
    #[cfg(unix)]
    {
        std::os::unix::fs::symlink(
            evil_dir.join("hooks.json"),
            evil_ws.join(".athena/hooks.json"),
        )
        .unwrap();
        let sym_cfg = HooksConfig::load(&evil_ws, None);
        assert!(sym_cfg.is_empty());
    }

    let _ = fs::remove_dir_all(&dir);
    let _ = fs::remove_dir_all(&evil_dir);
}

#[test]
fn pre_tool_use_hook_blocks_even_parallel_safe_tools_and_supports_json_deny() {
    let dir = make_temp_dir("pre_block");
    fs::write(dir.join(".env"), "SECRET=123\n").unwrap();
    fs::write(dir.join("ok.txt"), "hello\n").unwrap();

    write_hooks_json(
        &dir.join(".athena"),
        &json!({
            "hooks": {
                "PreToolUse": [
                    {
                        "matcher": "read_file",
                        "command": "if [ \"$ATHENA_HOOK_FILE\" = \".env\" ]; then echo 'cannot read .env secret' >&2; exit 2; fi"
                    },
                    {
                        "matcher": "write_file",
                        "command": "echo '{\"decision\":\"deny\",\"reason\":\"json-blocked write\"}'"
                    }
                ]
            }
        }),
    );

    let ws = Workspace::open("pre_block", &dir).unwrap();
    let mut tools = ToolRegistry::new();
    register_workspace_tools(&mut tools, ws.clone());

    let (model, seen) = ScriptedModel::new(vec![
        ModelOutput::with_tools(
            "",
            vec![
                ToolCall {
                    id: "c1".into(),
                    name: "read_file".into(),
                    args: json!({"path": ".env"}).to_string(),
                },
                ToolCall {
                    id: "c2".into(),
                    name: "read_file".into(),
                    args: json!({"path": "ok.txt"}).to_string(),
                },
                ToolCall {
                    id: "c3".into(),
                    name: "write_file".into(),
                    args: json!({"path": "new.txt", "content": "nope"}).to_string(),
                },
            ],
        ),
        ModelOutput::text("handled"),
    ]);

    let hooks = HookRunner::for_workspace(&ws.root).shared();
    let mut agent = Agent::new(model, tools, AgentConfig::default())
        .with_workspace(ws)
        .with_hooks(hooks);

    let mut events = Vec::new();
    let outcome = agent
        .prompt_with_events("try reading and writing", |ev| events.push(ev))
        .expect("turn ok");
    assert_eq!(outcome.reply, "handled");
    assert!(!dir.join("new.txt").exists(), "blocked write must not create file");

    let blocked_hooks: Vec<_> = events
        .iter()
        .filter(|e| matches!(e, AgentEvent::HookExecuted { blocked: true, .. }))
        .collect();
    assert_eq!(blocked_hooks.len(), 2, "events: {events:?}");

    let msgs = &seen.lock().unwrap()[1];
    let tool_msgs: Vec<_> = msgs.iter().filter(|m| m.role == athena::Role::Tool).collect();
    assert_eq!(tool_msgs.len(), 3);
    assert!(tool_msgs[0].content.contains("cannot read .env secret"));
    assert!(tool_msgs[0].tool_is_error);
    assert!(tool_msgs[1].content.contains("hello"));
    assert!(!tool_msgs[1].tool_is_error);
    assert!(tool_msgs[2].content.contains("json-blocked write"));
    assert!(tool_msgs[2].tool_is_error);

    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn post_edit_post_tool_use_and_turn_end_hooks_execute_and_respect_timeout() {
    let dir = make_temp_dir("post_hooks");
    let turn_log = dir.join("turn_end.log");
    let tool_log = dir.join("post_tool.log");

    write_hooks_json(
        &dir.join(".athena"),
        &json!({
            "hooks": {
                "PostEdit": [
                    {
                        "matcher": "*.rs",
                        "command": "printf '\n// FORMATTED\n' >> \"$ATHENA_HOOK_FILE\" && echo 'formatted rs file'"
                    }
                ],
                "PostToolUse": [
                    {
                        "matcher": "write_file",
                        "command": format!("cat > '{}'", tool_log.display())
                    }
                ],
                "TurnEnd": [
                    {
                        "command": format!("cat > '{}'", turn_log.display())
                    },
                    {
                        "command": "sleep 5",
                        "timeout_ms": 150
                    }
                ]
            }
        }),
    );

    let ws = Workspace::open("post_hooks", &dir).unwrap();
    let mut tools = ToolRegistry::new();
    register_workspace_tools(&mut tools, ws.clone());

    let (model, seen) = ScriptedModel::new(vec![
        ModelOutput::with_tools(
            "",
            vec![
                ToolCall {
                    id: "w1".into(),
                    name: "write_file".into(),
                    args: json!({"path": "src/main.rs", "content": "fn main() {}"}).to_string(),
                },
                ToolCall {
                    id: "w2".into(),
                    name: "write_file".into(),
                    args: json!({"path": "notes.txt", "content": "plain text"}).to_string(),
                },
            ],
        ),
        ModelOutput::text("all done"),
    ]);

    let hooks = HookRunner::for_workspace(&ws.root).shared();
    let mut agent = Agent::new(model, tools, AgentConfig::default())
        .with_workspace(ws)
        .with_hooks(hooks);

    let mut hook_events = Vec::new();
    let out = agent
        .prompt_with_events("write files", |ev| {
            if let AgentEvent::HookExecuted {
                event,
                ok,
                output,
                ..
            } = ev
            {
                hook_events.push((event, ok, output));
            }
        })
        .expect("turn completes despite hook timeout");

    assert_eq!(out.stop_reason, StopReason::FinalAnswer);
    assert_eq!(out.reply, "all done");

    // PostEdit matched src/main.rs (*.rs) and appended // FORMATTED, skipped notes.txt
    let rs_content = fs::read_to_string(dir.join("src/main.rs")).unwrap();
    assert!(rs_content.contains("// FORMATTED"), "got: {rs_content}");
    let txt_content = fs::read_to_string(dir.join("notes.txt")).unwrap();
    assert_eq!(txt_content, "plain text");

    // Model saw PostEdit stdout feedback in tool result for src/main.rs
    let msgs = &seen.lock().unwrap()[1];
    let w1_msg = msgs
        .iter()
        .find(|m| m.tool_call_id.as_deref() == Some("w1"))
        .expect("w1 tool message");
    assert!(
        w1_msg.content.contains("formatted rs file"),
        "expected PostEdit feedback in tool result, got: {}",
        w1_msg.content
    );

    // PostToolUse received valid JSON payload via stdin
    let post_json: Value = serde_json::from_str(&fs::read_to_string(&tool_log).unwrap()).unwrap();
    assert_eq!(post_json["event"], "PostToolUse");
    assert_eq!(post_json["tool_name"], "write_file");
    assert_eq!(post_json["is_error"], false);

    // TurnEnd received JSON payload and timed-out second rule did not stall or abort turn
    let turn_json: Value = serde_json::from_str(&fs::read_to_string(&turn_log).unwrap()).unwrap();
    assert_eq!(turn_json["event"], "TurnEnd");
    assert_eq!(turn_json["stop_reason"], "final_answer");
    assert_eq!(turn_json["steps"], 2);
    assert!(
        hook_events
            .iter()
            .any(|(ev, ok, out)| ev == HookEvent::TurnEnd.as_str() && !ok && out.contains("timed out")),
        "expected timed out TurnEnd hook event: {hook_events:?}"
    );

    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn headless_cli_modes_exit_codes_piped_stdin_and_hooks() {
    let bin = env!("CARGO_BIN_EXE_athena");
    let dir = make_temp_dir("headless_cli");

    // 1. --help returns 0
    let help_out = Command::new(bin)
        .arg("--help")
        .output()
        .expect("run --help");
    assert!(help_out.status.success());
    let help_txt = String::from_utf8_lossy(&help_out.stdout);
    assert!(help_txt.contains("--output-format"));
    assert!(help_txt.contains("HEADLESS EXIT CODES"));

    // 2. -p --output-format json with demo provider -> exit 0, valid JSON, ephemeral (no .athena/sessions)
    let json_out = Command::new(bin)
        .args([
            "-C",
            &dir.display().to_string(),
            "--provider",
            "demo",
            "-p",
            "hello world",
            "--output-format",
            "json",
        ])
        .stdin(Stdio::null())
        .output()
        .expect("run headless json");
    assert_eq!(
        json_out.status.code(),
        Some(0),
        "stderr: {}",
        String::from_utf8_lossy(&json_out.stderr)
    );
    let parsed: Value =
        serde_json::from_slice(&json_out.stdout).expect("valid JSON stdout");
    assert_eq!(parsed["ok"], true);
    assert_eq!(parsed["provider"], "demo");
    assert_eq!(parsed["stop_reason"], "final_answer");
    assert_eq!(parsed["steps"], 1);
    assert!(parsed["reply"].as_str().unwrap().contains("hello world"));
    assert!(
        !dir.join(".athena/sessions").exists(),
        "ephemeral default must not create .athena/sessions"
    );

    // 3. --output-format stream-json emits valid JSONL protocol events
    let stream_out = Command::new(bin)
        .args([
            "-C",
            &dir.display().to_string(),
            "--provider",
            "demo",
            "-p",
            "ls",
            "--output-format",
            "stream-json",
        ])
        .stdin(Stdio::null())
        .output()
        .expect("run stream-json");
    assert_eq!(stream_out.status.code(), Some(0));
    let lines: Vec<Value> = String::from_utf8_lossy(&stream_out.stdout)
        .lines()
        .map(|l| serde_json::from_str::<Value>(l).expect("valid JSONL line"))
        .collect();
    assert!(lines.iter().any(|v| v["type"] == "tool_started"));
    assert!(lines.iter().any(|v| v["type"] == "tool_finished"));
    assert_eq!(lines.last().unwrap()["type"], "turn_completed");

    // 4. Non-interactive sensitive tool WITHOUT --permission-mode never is immediately denied
    let denied_out = Command::new(bin)
        .args([
            "-C",
            &dir.display().to_string(),
            "--provider",
            "demo",
            "-p",
            "write blocked.txt secret",
            "--output-format",
            "json",
        ])
        .stdin(Stdio::null())
        .output()
        .expect("run non-interactive deny");
    assert_eq!(denied_out.status.code(), Some(0));
    let denied_val: Value = serde_json::from_slice(&denied_out.stdout).unwrap();
    assert_eq!(denied_val["denied_tools"], json!(["write_file"]));
    assert!(!dir.join("blocked.txt").exists());

    // 5. WITH --permission-mode never + .athena/hooks.json -> writes file & runs PostEdit hook
    write_hooks_json(
        &dir.join(".athena"),
        &json!({
            "hooks": {
                "PostEdit": [
                    { "matcher": "*.txt", "command": "echo 'postedit-ran'" }
                ]
            }
        }),
    );
    let allowed_out = Command::new(bin)
        .args([
            "-C",
            &dir.display().to_string(),
            "--provider",
            "demo",
            "--permission-mode",
            "never",
            "-p",
            "write allowed.txt hi",
            "--output-format",
            "json",
        ])
        .stdin(Stdio::null())
        .output()
        .expect("run headless write");
    assert_eq!(allowed_out.status.code(), Some(0));
    let allowed_val: Value = serde_json::from_slice(&allowed_out.stdout).unwrap();
    assert_eq!(fs::read_to_string(dir.join("allowed.txt")).unwrap(), "hi");
    assert!(!allowed_val["hooks"].as_array().unwrap().is_empty());
    assert!(allowed_val["reply"].as_str().unwrap().contains("postedit-ran"));

    // 6. --max-steps 1 on tool-triggering prompt -> exit code 2 (max_steps_reached)
    let max_out = Command::new(bin)
        .args([
            "-C",
            &dir.display().to_string(),
            "--provider",
            "demo",
            "--max-steps",
            "1",
            "-p",
            "time",
            "--output-format",
            "json",
        ])
        .stdin(Stdio::null())
        .output()
        .expect("run max-steps 1");
    assert_eq!(max_out.status.code(), Some(2));
    let max_val: Value = serde_json::from_slice(&max_out.stdout).unwrap();
    assert_eq!(max_val["ok"], false);
    assert_eq!(max_val["stop_reason"], "max_steps_reached");

    // 7. Piped stdin combines with `-p` prompt (and `-p -` reads pure stdin)
    let mut pipe_child = Command::new(bin)
        .args([
            "-C",
            &dir.display().to_string(),
            "--provider",
            "demo",
            "-p",
            "review this",
            "--output-format",
            "json",
        ])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .expect("spawn piped");
    {
        let mut stdin = pipe_child.stdin.take().unwrap();
        stdin.write_all(b"diff_line_1\n").unwrap();
    }
    let pipe_res = pipe_child.wait_with_output().unwrap();
    assert_eq!(pipe_res.status.code(), Some(0));
    let pipe_val: Value = serde_json::from_slice(&pipe_res.stdout).unwrap();
    let reply = pipe_val["reply"].as_str().unwrap();
    assert!(reply.contains("diff_line_1"), "got: {reply}");
    assert!(reply.contains("review this"), "got: {reply}");

    // 8. Unknown provider returns exit 1 with structured JSON error
    let err_out = Command::new(bin)
        .args([
            "-C",
            &dir.display().to_string(),
            "--provider",
            "nonexistent",
            "-p",
            "hi",
            "--output-format",
            "json",
        ])
        .stdin(Stdio::null())
        .output()
        .expect("run invalid provider");
    assert_eq!(err_out.status.code(), Some(1));
    let err_val: Value = serde_json::from_slice(&err_out.stdout).unwrap();
    assert_eq!(err_val["ok"], false);
    assert_eq!(err_val["error"]["code"], "invalid_config");

    let _ = fs::remove_dir_all(&dir);
}
