use std::collections::VecDeque;
use std::fs;
use std::path::PathBuf;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

use athena::{
    Agent, AgentConfig, ApprovalDecision, EditHunk, FnTool, Message, Model, ModelOutput,
    PermissionMode, PermissionPolicy, Role, ToolCall, ToolRegistry, ToolRisk, ToolSpec,
    TurnCheckpointManager, Workspace, detect_dangerous_command, extract_command_prefix,
    has_shell_chaining_or_redirect, register_workspace_tools_with_options, unified_diff_preview,
};

fn temp_dir(prefix: &str) -> PathBuf {
    static SEQ: AtomicUsize = AtomicUsize::new(1);
    let n = SEQ.fetch_add(1, Ordering::Relaxed);
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    let dir = std::env::temp_dir().join(format!("{prefix}_{}_{n}_{nanos}", std::process::id()));
    fs::create_dir_all(&dir).unwrap();
    dir
}

struct ScriptedModel {
    responses: VecDeque<ModelOutput>,
}

impl ScriptedModel {
    fn new(responses: Vec<ModelOutput>) -> Self {
        Self {
            responses: responses.into(),
        }
    }
}

impl Model for ScriptedModel {
    fn generate(
        &mut self,
        _messages: &[Message],
        _tools: &[ToolSpec],
    ) -> Result<ModelOutput, String> {
        self.responses
            .pop_front()
            .ok_or_else(|| "no scripted response left".to_string())
    }
}

#[test]
fn permission_policy_allows_safe_prefixes_blocks_chains_and_learns_allow_session() {
    let policy = PermissionPolicy::default();

    // Safe read/test prefixes auto-approved under WhenNecessary.
    let cargo_test = ToolCall {
        id: "c1".into(),
        name: "run_command".into(),
        args: r#"{"command":"cargo test --offline"}"#.into(),
    };
    assert!(
        !policy
            .needs_approval(PermissionMode::WhenNecessary, ToolRisk::Sensitive, &cargo_test)
            .0
    );

    // Chained safe prefix MUST prompt!
    let chained = ToolCall {
        id: "c2".into(),
        name: "run_command".into(),
        args: r#"{"command":"cargo test && rm -rf /tmp/evil"}"#.into(),
    };
    assert!(has_shell_chaining_or_redirect("cargo test && rm -rf /tmp/evil"));
    assert!(detect_dangerous_command("cargo test && rm -rf /tmp/evil").is_some());
    assert!(
        policy
            .needs_approval(PermissionMode::WhenNecessary, ToolRisk::Sensitive, &chained)
            .0
    );

    // Dangerous command never auto-learns into session allowlist.
    let mut mutable = PermissionPolicy::default();
    let force_push = ToolCall {
        id: "c3".into(),
        name: "run_command".into(),
        args: r#"{"command":"git push --force origin main"}"#.into(),
    };
    assert!(mutable.record_session_allow(&force_push).is_none());
    assert!(
        mutable
            .needs_approval(PermissionMode::WhenNecessary, ToolRisk::Sensitive, &force_push)
            .0
    );

    // Safe new command prefix DOES learn cleanly.
    let pytest = ToolCall {
        id: "c4".into(),
        name: "run_command".into(),
        args: r#"{"command":"pytest tests/unit"}"#.into(),
    };
    assert_eq!(
        extract_command_prefix("pytest tests/unit").as_deref(),
        Some("pytest tests/unit")
    );
    assert!(mutable.record_session_allow(&pytest).is_some());
    assert!(
        !mutable
            .needs_approval(PermissionMode::WhenNecessary, ToolRisk::Sensitive, &pytest)
            .0
    );

    // End-to-end Agent test: AllowSession on edit_file includes diff preview and skips prompt #2.
    let dir = temp_dir("athena_perm_diff");
    fs::write(dir.join("hello.txt"), "line1\nold value\nline3\n").unwrap();
    let ws = Workspace::open("ws-1", &dir).unwrap();
    let mut tools = ToolRegistry::new();
    register_workspace_tools_with_options(&mut tools, ws.clone(), None, None);

    let model = ScriptedModel::new(vec![
        ModelOutput::with_tools(
            "",
            vec![ToolCall {
                id: "e1".into(),
                name: "edit_file".into(),
                args: r#"{"path":"hello.txt","old_text":"old value","new_text":"new value"}"#.into(),
            }],
        ),
        ModelOutput::with_tools(
            "",
            vec![ToolCall {
                id: "w1".into(),
                name: "write_file".into(),
                args: r#"{"path":"second.txt","content":"created"}"#.into(),
            }],
        ),
        ModelOutput::text("both done"),
    ]);

    let mut agent = Agent::new(
        model,
        tools,
        AgentConfig {
            permission_mode: PermissionMode::WhenNecessary,
            ..AgentConfig::default()
        },
    )
    .with_workspace(ws);

    let mut reasons = Vec::new();
    let mut gate = |_step: usize, _id: &str, _call: &ToolCall, reason: &str| {
        reasons.push(reason.to_string());
        ApprovalDecision::AllowSession
    };

    let out = agent
        .prompt_with_gate("edit and write", |_| {}, &mut gate)
        .unwrap();
    assert_eq!(out.reply, "both done");
    assert_eq!(reasons.len(), 1, "second write should be auto-approved for session");
    assert!(reasons[0].contains("-old value"));
    assert!(reasons[0].contains("+new value"));
    assert!(dir.join("second.txt").exists());

    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn gitignore_context_grep_pattern_mode_and_atomic_multi_hunk_edit() {
    let dir = temp_dir("athena_ws_upgrade");
    fs::create_dir_all(dir.join("src")).unwrap();
    fs::create_dir_all(dir.join("build_out")).unwrap();
    fs::write(dir.join(".gitignore"), "build_out/\n*.log\n!keep.log\n").unwrap();
    fs::write(dir.join("build_out/ignored.rs"), "pub fn secret() {}\n").unwrap();
    fs::write(dir.join("debug.log"), "needle in ignored log\n").unwrap();
    fs::write(dir.join("keep.log"), "needle in kept log\n").unwrap();
    fs::write(
        dir.join("src/lib.rs"),
        "line 1\nline 2\npub fn alpha() {}\nline 4\nline 5\nfn beta() {}\n",
    )
    .unwrap();

    let ws = Workspace::open("ws-1", &dir).unwrap();

    // 1. find_files respects .gitignore and ! negation.
    let found = ws.find_files(".", None).unwrap();
    assert!(found.iter().any(|p| p == "src/lib.rs"));
    assert!(found.iter().any(|p| p == "keep.log"));
    assert!(!found.iter().any(|p| p.contains("build_out")));
    assert!(!found.iter().any(|p| p == "debug.log"));

    // 2. grep_files respects .gitignore, supports context lines and ^/$| pattern mode.
    let grep_plain = ws.grep_files("needle", ".", None, true).unwrap();
    assert!(grep_plain.contains("keep.log"));
    assert!(!grep_plain.contains("debug.log"));

    let grep_ctx = ws
        .grep_files_with_options("^pub fn|beta", "src", None, true, 1, true, true)
        .unwrap();
    assert!(grep_ctx.contains("src/lib.rs-2- line 2"));
    assert!(grep_ctx.contains("src/lib.rs:3: pub fn alpha() {}"));
    assert!(grep_ctx.contains("src/lib.rs:6: fn beta() {}"));

    // 3. Multi-hunk edit fails atomically if hunk #2 misses.
    let err = ws
        .edit_file_hunks(
            "src/lib.rs",
            &[
                EditHunk {
                    old_text: "alpha".into(),
                    new_text: "gamma".into(),
                    replace_all: false,
                },
                EditHunk {
                    old_text: "DOES_NOT_EXIST".into(),
                    new_text: "nope".into(),
                    replace_all: false,
                },
            ],
        )
        .unwrap_err();
    assert!(err.contains("hunk #2"));
    assert!(fs::read_to_string(dir.join("src/lib.rs")).unwrap().contains("alpha"));

    // 4. Multi-hunk edit succeeds atomically and returns unified diff preview.
    let ok = ws
        .edit_file_hunks(
            "src/lib.rs",
            &[
                EditHunk {
                    old_text: "alpha".into(),
                    new_text: "gamma".into(),
                    replace_all: false,
                },
                EditHunk {
                    old_text: "beta".into(),
                    new_text: "delta".into(),
                    replace_all: false,
                },
            ],
        )
        .unwrap();
    assert!(ok.contains("--- a/src/lib.rs"));
    assert!(ok.contains("+pub fn gamma() {}"));
    assert!(ok.contains("+fn delta() {}"));

    let diff = unified_diff_preview("a.txt", "one\ntwo\n", "one\nTWO\n", 20);
    assert!(diff.contains("-two"));
    assert!(diff.contains("+TWO"));

    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn turn_checkpoints_undo_multiple_edits_and_created_files_in_lifo_order() {
    let dir = temp_dir("athena_checkpoints");
    fs::write(dir.join("a.txt"), "original\n").unwrap();
    let ws = Workspace::open("ws-1", &dir).unwrap();
    let checkpoints = TurnCheckpointManager::new(&dir).shared();

    let mut tools = ToolRegistry::new();
    register_workspace_tools_with_options(
        &mut tools,
        ws.clone(),
        None,
        Some(checkpoints.clone()),
    );
    tools.register(FnTool::new("noop", "noop", |_| Ok("ok".into())));

    let model = ScriptedModel::new(vec![
        // Turn 1: edits a.txt twice AND creates b.txt.
        ModelOutput::with_tools(
            "",
            vec![ToolCall {
                id: "t1_1".into(),
                name: "edit_file".into(),
                args: r#"{"path":"a.txt","old_text":"original","new_text":"mid"}"#.into(),
            }],
        ),
        ModelOutput::with_tools(
            "",
            vec![
                ToolCall {
                    id: "t1_2".into(),
                    name: "edit_file".into(),
                    args: r#"{"path":"a.txt","old_text":"mid","new_text":"final_t1"}"#.into(),
                },
                ToolCall {
                    id: "t1_3".into(),
                    name: "write_file".into(),
                    args: r#"{"path":"b.txt","content":"new file"}"#.into(),
                },
            ],
        ),
        ModelOutput::text("turn 1 done"),
        // Turn 2: edits a.txt again.
        ModelOutput::with_tools(
            "",
            vec![ToolCall {
                id: "t2_1".into(),
                name: "edit_file".into(),
                args: r#"{"path":"a.txt","old_text":"final_t1","new_text":"final_t2"}"#.into(),
            }],
        ),
        ModelOutput::text("turn 2 done"),
    ]);

    let mut agent = Agent::new(
        model,
        tools,
        AgentConfig {
            permission_mode: PermissionMode::Never,
            ..AgentConfig::default()
        },
    )
    .with_workspace(ws)
    .with_checkpoints(checkpoints);

    agent.prompt("turn 1").unwrap();
    agent.prompt("turn 2").unwrap();
    assert_eq!(fs::read_to_string(dir.join("a.txt")).unwrap(), "final_t2\n");
    assert!(dir.join("b.txt").exists());
    assert_eq!(agent.list_checkpoints().len(), 2);

    // Undo Turn 2 -> restores a.txt to final_t1, keeps b.txt.
    let u2 = agent.undo_last_turn().unwrap();
    assert_eq!(u2.restored_files, vec!["a.txt"]);
    assert!(u2.removed_files.is_empty());
    assert_eq!(fs::read_to_string(dir.join("a.txt")).unwrap(), "final_t1\n");
    assert!(dir.join("b.txt").exists());

    // Undo Turn 1 -> restores a.txt to original AND removes b.txt.
    let u1 = agent.undo_last_turn().unwrap();
    assert_eq!(u1.restored_files, vec!["a.txt"]);
    assert_eq!(u1.removed_files, vec!["b.txt"]);
    assert_eq!(fs::read_to_string(dir.join("a.txt")).unwrap(), "original\n");
    assert!(!dir.join("b.txt").exists());

    // Stack empty now.
    assert!(agent.undo_last_turn().is_err());

    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn role_check_helper_compiles() {
    let m = Message::assistant("hi", vec![]);
    assert_eq!(m.role, Role::Assistant);
}
