use std::collections::VecDeque;
use std::fs;
use std::path::PathBuf;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use athena::{
    Agent, AgentConfig, AgentError, ConversationHistory, FileFingerprint, FnTool, HistoryEntryKind,
    JsonlSessionStore, Message, Model, ModelOutput, NetworkAccess, PermissionMode, Role,
    SandboxMode, SessionMeta, SessionStore, SkillScope, ToolCall, ToolRegistry, ToolSpec,
    Workspace, atomic_write_file_checked, cleanup_stale_tmp_files, now_millis,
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
    outputs: VecDeque<Result<ModelOutput, String>>,
}

impl ScriptedModel {
    fn new(outputs: Vec<Result<ModelOutput, String>>) -> Self {
        Self {
            outputs: outputs.into(),
        }
    }
}

impl Model for ScriptedModel {
    fn generate(
        &mut self,
        _messages: &[Message],
        _tools: &[ToolSpec],
    ) -> Result<ModelOutput, String> {
        self.outputs
            .pop_front()
            .unwrap_or_else(|| Ok(ModelOutput::text("done")))
    }

    fn model_label(&self) -> Option<(String, String)> {
        Some(("test".to_string(), "wal-model".to_string()))
    }
}

#[test]
fn atomic_write_preserves_permissions_rejects_concurrent_edit_and_cleans_tmp() {
    let dir = temp_dir("athena_atomic_ws");
    let ws = Workspace::open("ws-1", &dir).unwrap();

    ws.write_file("run.sh", "#!/bin/sh\necho old\n").unwrap();
    let script_path = dir.join("run.sh");

    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(&script_path, fs::Permissions::from_mode(0o755)).unwrap();
    }

    // Atomic edit must preserve executable permissions and leave zero `.athena-tmp-*` files.
    ws.edit_file("run.sh", "echo old", "echo new", false)
        .unwrap();
    assert_eq!(
        fs::read_to_string(&script_path).unwrap(),
        "#!/bin/sh\necho new\n"
    );

    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mode = fs::metadata(&script_path).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode, 0o755, "atomic replace should preserve file mode");
    }

    // Concurrent external modification must be detected and rejected without clobbering.
    let fp = FileFingerprint::capture(&script_path).unwrap();
    fs::write(&script_path, "#!/bin/sh\necho external edit from IDE\n").unwrap();
    let err = atomic_write_file_checked(
        &script_path,
        b"#!/bin/sh\necho stale overwrite\n",
        Some(&fp),
    )
    .expect_err("stale fingerprint must reject concurrent overwrite");
    assert!(err.contains("modified externally"));
    assert_eq!(
        fs::read_to_string(&script_path).unwrap(),
        "#!/bin/sh\necho external edit from IDE\n"
    );

    // No temp files leaked from either succeeded or rejected writes.
    let leftover_tmps: Vec<_> = fs::read_dir(&dir)
        .unwrap()
        .flatten()
        .filter(|e| e.file_name().to_string_lossy().starts_with(".athena-tmp-"))
        .collect();
    assert!(
        leftover_tmps.is_empty(),
        "leftover tmp files: {leftover_tmps:?}"
    );

    // Stale temp cleanup sweeps orphaned Athena temp files but preserves regular files.
    fs::write(dir.join(".athena-tmp-99999-1.tmp"), "partial").unwrap();
    fs::write(dir.join(".sess-1.99999.1234.meta.json.tmp"), "partial").unwrap();
    fs::write(dir.join("keep.txt"), "user file").unwrap();

    let removed = cleanup_stale_tmp_files(&dir, Duration::ZERO);
    assert_eq!(removed, 2);
    assert!(!dir.join(".athena-tmp-99999-1.tmp").exists());
    assert!(!dir.join(".sess-1.99999.1234.meta.json.tmp").exists());
    assert!(dir.join("keep.txt").exists());

    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn step_level_wal_flushes_before_tool_execution_and_survives_mid_turn_panic() {
    let dir = temp_dir("athena_wal_panic");
    let store = JsonlSessionStore::new(&dir);

    let model = ScriptedModel::new(vec![Ok(ModelOutput::with_tools(
        "I will write the config now.",
        vec![ToolCall {
            id: "call_crash_1".into(),
            name: "crash_tool".into(),
            args: r#"{"path":"cfg.toml"}"#.into(),
        }],
    ))]);

    let mut tools = ToolRegistry::new();
    tools.register(FnTool::new("crash_tool", "simulates process crash", |_| {
        panic!("simulated abrupt crash inside tool execution");
    }));

    let history =
        ConversationHistory::with_store("sess-crash", "You are Athena.", Box::new(store.clone()));
    let mut agent = Agent::with_history(
        model,
        tools,
        AgentConfig {
            permission_mode: PermissionMode::Never,
            ..AgentConfig::default()
        },
        history,
        None,
    );

    let panicked = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        let _ = agent.prompt("update cfg.toml");
    }));
    assert!(panicked.is_err(), "tool should have panicked");

    // Reopen strictly from disk: User + Assistant(tool_call) were ALREADY flushed via WAL
    // before the tool panicked!
    let recovered =
        ConversationHistory::try_with_store("sess-crash", "You are Athena.", Box::new(store))
            .expect("reopen after crash");
    let msgs: Vec<&Message> = recovered
        .entries()
        .iter()
        .filter_map(|e| match &e.kind {
            HistoryEntryKind::Message { message } => Some(message),
            _ => None,
        })
        .collect();
    assert_eq!(msgs.len(), 2);
    assert_eq!(msgs[0].role, Role::User);
    assert_eq!(msgs[0].content, "update cfg.toml");
    assert_eq!(msgs[1].role, Role::Assistant);
    assert_eq!(msgs[1].tool_calls.len(), 1);
    assert_eq!(msgs[1].tool_calls[0].id, "call_crash_1");

    // Projected context for the next turn closes the unanswered tool call explicitly.
    let projected = recovered.project_for_model("test", "wal-model");
    let synthetic_tool = projected
        .iter()
        .find(|m| m.role == Role::Tool && m.tool_call_id.as_deref() == Some("call_crash_1"))
        .expect("synthetic interrupted tool result must be injected");
    assert!(
        synthetic_tool
            .content
            .contains("did not complete before interruption")
    );
    assert!(synthetic_tool.content.contains("inspect files on disk"));

    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn step_level_wal_persists_completed_step1_tool_before_step2_failure() {
    let dir = temp_dir("athena_wal_step2_err");
    let store = JsonlSessionStore::new(&dir);

    let model = ScriptedModel::new(vec![
        Ok(ModelOutput::with_tools(
            "",
            vec![ToolCall {
                id: "call_w1".into(),
                name: "apply_patch".into(),
                args: "a.txt".into(),
            }],
        )),
        Err("upstream connection reset mid-turn".into()),
    ]);

    let mut tools = ToolRegistry::new();
    tools.register(FnTool::new("apply_patch", "writes file", |_| {
        Ok("wrote 42 bytes to a.txt".to_string())
    }));

    let history = ConversationHistory::with_store("sess-step2", "Sys", Box::new(store.clone()));
    let mut agent = Agent::with_history(
        model,
        tools,
        AgentConfig {
            permission_mode: PermissionMode::Never,
            ..AgentConfig::default()
        },
        history,
        None,
    );

    let err = agent
        .prompt("edit a.txt")
        .expect_err("step 2 model error must surface");
    assert_eq!(
        err,
        AgentError::ModelFailure("upstream connection reset mid-turn".into())
    );

    // Disk log has User, Assistant(tool_call), and ToolResult from step 1 intact.
    let entries = store.load_entries("sess-step2").unwrap();
    assert_eq!(entries.len(), 3);
    assert!(matches!(
        &entries[2].kind,
        HistoryEntryKind::Message { message }
            if message.role == Role::Tool && message.content.contains("wrote 42 bytes to a.txt")
    ));

    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn meta_json_rebuilds_from_jsonl_when_missing_corrupt_or_stale() {
    let dir = temp_dir("athena_meta_heal");
    let mut store = JsonlSessionStore::new(&dir);

    let initial_meta = SessionMeta {
        id: "sess-heal".into(),
        title: "Heal Session".into(),
        created_at_ms: 1_000,
        updated_at_ms: 1_000,
        permission_mode: PermissionMode::WhenNecessary,
        provider: "ollama".into(),
        model: "qwen3:8b".into(),
        active_skills: Vec::new(),
        sandbox_mode: SandboxMode::WorkspaceWrite,
        network_access: NetworkAccess::Denied,
    };
    store.save_meta(&initial_meta).unwrap();

    let mut hist = ConversationHistory::with_store("sess-heal", "Sys", Box::new(store.clone()));
    hist.append_message(Message::user("hi"), "ollama", "qwen3:8b")
        .unwrap();
    hist.record_model_switch("ollama", "qwen3:8b", "deepseek", "deepseek-chat")
        .unwrap();
    hist.record_permission_change(PermissionMode::Always, "deepseek", "deepseek-chat")
        .unwrap();
    hist.record_sandbox_change(
        SandboxMode::ReadOnly,
        NetworkAccess::Allowed,
        "deepseek",
        "deepseek-chat",
    )
    .unwrap();
    hist.record_skill_change_with_scope(
        "rust-review",
        true,
        Some(SkillScope::Global),
        "deepseek",
        "deepseek-chat",
    )
    .unwrap();

    // Case 1: Stale `.meta.json` (never touched after JSONL writes) self-heals on load_meta.
    let healed_stale = store.load_meta("sess-heal").unwrap().expect("healed meta");
    assert_eq!(healed_stale.title, "Heal Session");
    assert_eq!(healed_stale.provider, "deepseek");
    assert_eq!(healed_stale.model, "deepseek-chat");
    assert_eq!(healed_stale.permission_mode, PermissionMode::Always);
    assert_eq!(healed_stale.sandbox_mode, SandboxMode::ReadOnly);
    assert_eq!(healed_stale.network_access, NetworkAccess::Allowed);
    assert_eq!(healed_stale.active_skills, vec!["rust-review".to_string()]);
    assert!(healed_stale.updated_at_ms >= now_millis().saturating_sub(60_000));

    // Case 2: Corrupt truncated `.meta.json` self-heals from `.jsonl`.
    let meta_path = dir.join("sess-heal.meta.json");
    fs::write(&meta_path, r#"{"id":"sess-heal","title":"trun"#).unwrap();
    let healed_corrupt = store
        .load_meta("sess-heal")
        .unwrap()
        .expect("rebuilt from jsonl");
    assert_eq!(healed_corrupt.provider, "deepseek");
    assert_eq!(healed_corrupt.permission_mode, PermissionMode::Always);
    assert_eq!(healed_corrupt.sandbox_mode, SandboxMode::ReadOnly);
    assert_eq!(
        healed_corrupt.active_skills,
        vec!["rust-review".to_string()]
    );
    // Repaired file on disk must now parse as valid JSON.
    let reparsed: SessionMeta =
        serde_json::from_str(&fs::read_to_string(&meta_path).unwrap()).unwrap();
    assert_eq!(reparsed.model, "deepseek-chat");

    // Case 3: Deleted `.meta.json` is discovered and rebuilt by `list_sessions()` from `.jsonl`.
    fs::remove_file(&meta_path).unwrap();
    let sessions = store.list_sessions().unwrap();
    assert_eq!(sessions.len(), 1);
    assert_eq!(sessions[0].id, "sess-heal");
    assert_eq!(sessions[0].provider, "deepseek");
    assert_eq!(sessions[0].active_skills, vec!["rust-review".to_string()]);
    assert!(
        meta_path.exists(),
        "list_sessions should persist rebuilt .meta.json"
    );

    let _ = fs::remove_dir_all(&dir);
}
