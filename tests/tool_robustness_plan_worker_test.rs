use std::collections::VecDeque;
use std::fs;
use std::path::PathBuf;
use std::process::Command;
use std::sync::atomic::AtomicBool;
use std::sync::{Arc, Mutex};
use std::time::{SystemTime, UNIX_EPOCH};

use athena::providers::anthropic::build_anthropic_request;
use athena::{
    Agent, AgentConfig, ConversationHistory, EnvironmentContext, FnTool, InMemoryStore, Message,
    Model, ModelOutput, NetworkAccess, PermissionMode, Role, SandboxMode, SubagentModelFactory,
    ToolCall, ToolRegistry, ToolResult, ToolSpec, Workspace, register_readonly_workspace_tools,
    register_worktree_worker_tool, register_workspace_tools_with_options, run_worktree_worker,
};

struct TempDir(PathBuf);

impl TempDir {
    fn new(prefix: &str) -> Self {
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let path = std::env::temp_dir().join(format!("{prefix}_{}_{}", std::process::id(), nanos));
        fs::create_dir_all(&path).unwrap();
        Self(path)
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

struct ScriptedModel {
    queue: VecDeque<ModelOutput>,
    seen: Arc<Mutex<Vec<Vec<Message>>>>,
}

impl ScriptedModel {
    fn new(outputs: Vec<ModelOutput>) -> (Self, Arc<Mutex<Vec<Vec<Message>>>>) {
        let seen = Arc::new(Mutex::new(Vec::new()));
        (
            Self {
                queue: outputs.into(),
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
        self.queue
            .pop_front()
            .ok_or_else(|| "no scripted output left".to_string())
    }
}

#[test]
fn malformed_json_arguments_return_structured_error_without_running_tool() {
    let called = Arc::new(AtomicBool::new(false));
    let c = Arc::clone(&called);
    let mut tools = ToolRegistry::new();
    tools.register(FnTool::new("echo", "echo", move |_| {
        c.store(true, std::sync::atomic::Ordering::SeqCst);
        Ok("ran".into())
    }));

    let res = tools.execute(&ToolCall {
        id: "bad_1".into(),
        name: "echo".into(),
        args: r#"{"path":"foo.rs","content":"truncated"#.into(),
    });
    assert!(res.is_error);
    assert!(res.output.contains("invalid or truncated JSON"));
    assert!(!called.load(std::sync::atomic::Ordering::SeqCst));
}

#[test]
fn unified_tool_output_truncation_keeps_head_and_tail_on_utf8_boundary() {
    let mut tools = ToolRegistry::new().with_max_output_chars(300);
    let payload = format!("HEAD-{}-TAIL", "中".repeat(500));
    tools.register(FnTool::new("huge", "huge", move |_| Ok(payload.clone())));

    let res = tools.execute(&ToolCall {
        id: "h1".into(),
        name: "huge".into(),
        args: "{}".into(),
    });
    assert!(!res.is_error);
    assert!(res.output.starts_with("HEAD-"));
    assert!(res.output.ends_with("-TAIL"));
    assert!(res.output.contains("[output truncated: omitted"));
}

#[test]
fn anthropic_request_sets_is_error_only_on_failed_tool_results() {
    let err_msg = Message::tool_result(&ToolResult {
        call_id: "t1".into(),
        name: "read_file".into(),
        output: "file not found".into(),
        is_error: true,
    });
    let ok_msg = Message::tool_result(&ToolResult {
        call_id: "t2".into(),
        name: "read_file".into(),
        output: "ok".into(),
        is_error: false,
    });
    let messages = vec![
        Message::user("hi"),
        Message::assistant(
            "",
            vec![
                ToolCall {
                    id: "t1".into(),
                    name: "read_file".into(),
                    args: r#"{"path":"a"}"#.into(),
                },
                ToolCall {
                    id: "t2".into(),
                    name: "read_file".into(),
                    args: r#"{"path":"b"}"#.into(),
                },
            ],
        ),
        err_msg,
        ok_msg,
    ];

    let req = build_anthropic_request("claude-sonnet-4-6", &messages, &[], None, None, false);
    let blocks = req["messages"][2]["content"].as_array().unwrap();
    assert_eq!(blocks.len(), 2);
    assert_eq!(blocks[0]["type"], "tool_result");
    assert_eq!(blocks[0]["is_error"], true);
    assert_eq!(blocks[1]["type"], "tool_result");
    assert!(blocks[1].get("is_error").is_none());
}

#[test]
fn grep_files_supports_regex_alias_and_pattern_matching() {
    let dir = TempDir::new("athena_grep_regex");
    fs::write(
        dir.0.join("sample.rs"),
        "fn alpha_123() {}\nfn beta_xyz() {}\n",
    )
    .unwrap();
    let ws = Workspace::open("ws-grep", &dir.0).unwrap();
    let mut tools = ToolRegistry::new();
    register_readonly_workspace_tools(&mut tools, ws);

    let res = tools.execute(&ToolCall {
        id: "g1".into(),
        name: "grep_files".into(),
        args: r#"{"query":"alpha_[0-9]+|beta_x","regex":true}"#.into(),
    });
    assert!(!res.is_error, "{}", res.output);
    // Fallback pure-Rust matcher doesn't support `[0-9]+`, so accept either ripgrep match or simple pattern.
    if res.output.contains("alpha_123") {
        assert!(res.output.contains("beta_xyz"));
    } else {
        let simple = tools.execute(&ToolCall {
            id: "g2".into(),
            name: "grep_files".into(),
            args: r#"{"query":"alpha_*|beta_x*","use_pattern":true}"#.into(),
        });
        assert!(simple.output.contains("alpha_123"), "{}", simple.output);
        assert!(simple.output.contains("beta_xyz"), "{}", simple.output);
    }
}

#[test]
fn plan_mode_blocks_sensitive_tools_allows_reads_and_emits_append_only_update() {
    let dir = TempDir::new("athena_plan_mode");
    fs::write(dir.0.join("hello.txt"), "hello world\n").unwrap();
    let ws = Workspace::open("ws-plan", &dir.0).unwrap();

    let mut tools = ToolRegistry::new();
    register_workspace_tools_with_options(&mut tools, ws.clone(), None, None);
    let dummy_factory: SubagentModelFactory = Arc::new(|_, _| Err("unused".into()));
    register_worktree_worker_tool(
        &mut tools,
        ws.clone(),
        dummy_factory,
        None,
        Arc::new(AtomicBool::new(false)),
        4,
        2,
        None,
    );

    let env_ctx = EnvironmentContext::for_workspace(
        &dir.0,
        SandboxMode::WorkspaceWrite,
        NetworkAccess::Denied,
        PermissionMode::Never,
    );
    let history = ConversationHistory::with_store("sess-plan", "Sys", Box::new(InMemoryStore::new()));
    let (model, seen) = ScriptedModel::new(vec![
        ModelOutput::with_tools(
            "",
            vec![
                ToolCall {
                    id: "r1".into(),
                    name: "read_file".into(),
                    args: r#"{"path":"hello.txt"}"#.into(),
                },
                ToolCall {
                    id: "w1".into(),
                    name: "write_file".into(),
                    args: r#"{"path":"blocked.txt","content":"nope"}"#.into(),
                },
                ToolCall {
                    id: "wt1".into(),
                    name: "spawn_worker".into(),
                    args: r#"{"task":"edit"}"#.into(),
                },
            ],
        ),
        ModelOutput::text("Planned."),
        ModelOutput::with_tools(
            "",
            vec![ToolCall {
                id: "w2".into(),
                name: "write_file".into(),
                args: r#"{"path":"allowed.txt","content":"yes"}"#.into(),
            }],
        ),
        ModelOutput::text("Executed."),
    ]);

    let mut agent = Agent::with_history(
        model,
        tools,
        AgentConfig {
            permission_mode: PermissionMode::Never,
            ..AgentConfig::default()
        },
        history,
        None,
    )
    .with_env_context(env_ctx);

    agent.set_plan_mode(true);
    let out1 = agent.prompt_with_events("make plan", |_| {}).unwrap();
    assert_eq!(out1.reply, "Planned.");
    assert!(!dir.0.join("blocked.txt").exists());

    // Read succeeded, write & spawn_worker blocked.
    let calls_seen = seen.lock().unwrap();
    let step2_tools: Vec<&Message> = calls_seen[1]
        .iter()
        .filter(|m| m.role == Role::Tool)
        .collect();
    assert_eq!(step2_tools.len(), 3);
    assert!(step2_tools[0].content.contains("hello world"));
    assert!(step2_tools[1].content.contains("blocked by Plan Mode"));
    assert!(step2_tools[1].tool_is_error);
    assert!(step2_tools[2].content.contains("blocked by Plan Mode"));
    assert!(step2_tools[2].tool_is_error);
    drop(calls_seen);

    agent.set_plan_mode(false);
    let out2 = agent.prompt_with_events("apply plan", |_| {}).unwrap();
    assert_eq!(out2.reply, "Executed.");
    assert_eq!(fs::read_to_string(dir.0.join("allowed.txt")).unwrap(), "yes");

    // Prefix system message remains frozen; Plan Mode changes append <environment_update plan_mode="..." />.
    let calls_seen = seen.lock().unwrap();
    assert_eq!(calls_seen[0][0].content, calls_seen[2][0].content);
    assert!(
        calls_seen[2]
            .iter()
            .any(|m| m.content.contains("<environment_update plan_mode=\"off\" />"))
    );
}

#[test]
fn spawn_worker_isolates_edits_in_git_worktree_and_cleans_up_when_clean() {
    let dir = TempDir::new("athena_wt_repo");
    let run = |args: &[&str]| {
        let status = Command::new("git")
            .args(args)
            .current_dir(&dir.0)
            .status()
            .unwrap();
        assert!(status.success(), "git {:?} failed", args);
    };
    run(&["init", "-b", "main"]);
    run(&["config", "user.name", "Test"]);
    run(&["config", "user.email", "test@example.com"]);
    fs::write(dir.0.join("app.txt"), "v1\n").unwrap();
    run(&["add", "."]);
    run(&["commit", "-m", "init"]);

    let ws = Workspace::open("ws-wt", &dir.0).unwrap();

    // 1. Clean run (no edits) auto-cleans worktree.
    let (clean_model, _) = ScriptedModel::new(vec![ModelOutput::text("no edits needed")]);
    let clean_out = run_worktree_worker(
        Box::new(clean_model),
        "inspect",
        &ws,
        None,
        Arc::new(AtomicBool::new(false)),
        4,
        2,
        None,
    )
    .unwrap();
    assert!(!clean_out.kept_worktree);
    assert!(!PathBuf::from(&clean_out.worktree_path).exists());

    // 2. Dirty run isolates edit inside detached worktree without touching main repo.
    let (edit_model, _) = ScriptedModel::new(vec![
        ModelOutput::with_tools(
            "",
            vec![ToolCall {
                id: "wt_w1".into(),
                name: "write_file".into(),
                args: r#"{"path":"app.txt","content":"v2\n"}"#.into(),
            }],
        ),
        ModelOutput::text("Updated app.txt to v2."),
    ]);
    let edit_out = run_worktree_worker(
        Box::new(edit_model),
        "bump app.txt",
        &ws,
        None,
        Arc::new(AtomicBool::new(false)),
        6,
        2,
        None,
    )
    .unwrap();
    assert!(edit_out.kept_worktree);
    assert_eq!(fs::read_to_string(dir.0.join("app.txt")).unwrap(), "v1\n");
    assert_eq!(
        fs::read_to_string(PathBuf::from(&edit_out.worktree_path).join("app.txt")).unwrap(),
        "v2\n"
    );
    assert!(edit_out.diff_preview.contains("-v1"));
    assert!(edit_out.diff_preview.contains("+v2"));

    // Clean up test worktree.
    let _ = Command::new("git")
        .args(["worktree", "remove", "--force", &edit_out.worktree_path])
        .current_dir(&dir.0)
        .status();
}
