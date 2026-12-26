use std::collections::VecDeque;
use std::fs;
use std::path::PathBuf;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, mpsc};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use athena::{
    Agent, AgentConfig, CompactionRequest, ConversationHistory, DemoModel, EnvironmentContext,
    Event, InMemoryStore, JsonlSessionStore, MemoryKind, MemoryScope, MemorySnapshot, MemoryStore,
    Message, Model, ModelOutput, NetworkAccess, PermissionMode, Role, SandboxMode, SessionManager,
    ToolRegistry, ToolRisk, ToolSpec, Workspace, register_memory_tools,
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

struct RecordingModel {
    seen: Arc<Mutex<Vec<Vec<Message>>>>,
    responses: VecDeque<String>,
}

impl RecordingModel {
    fn new(seen: Arc<Mutex<Vec<Vec<Message>>>>) -> Self {
        Self {
            seen,
            responses: VecDeque::new(),
        }
    }

    fn with_responses(responses: Vec<&str>) -> Self {
        Self {
            seen: Arc::new(Mutex::new(Vec::new())),
            responses: responses.into_iter().map(ToString::to_string).collect(),
        }
    }
}

impl Model for RecordingModel {
    fn generate(
        &mut self,
        messages: &[Message],
        _tools: &[ToolSpec],
    ) -> Result<ModelOutput, String> {
        self.seen.lock().unwrap().push(messages.to_vec());
        let text = self
            .responses
            .pop_front()
            .unwrap_or_else(|| "ok".to_string());
        Ok(ModelOutput::text(text))
    }

    fn context_window(&self) -> Option<usize> {
        Some(64_000)
    }

    fn supports_llm_compaction(&self) -> bool {
        true
    }
}

#[test]
fn environment_context_stays_frozen_while_sandbox_and_perm_append_updates_and_carry_after_compact() {
    let dir = temp_dir("athena_env_ctx");
    fs::write(dir.join("Cargo.toml"), "[package]\nname = \"demo\"\n").unwrap();
    fs::create_dir_all(dir.join("src")).unwrap();

    let env_ctx = EnvironmentContext::for_workspace(
        &dir,
        SandboxMode::WorkspaceWrite,
        NetworkAccess::Denied,
        PermissionMode::WhenNecessary,
    );
    let rendered = env_ctx.render_xml();
    assert!(rendered.contains("<environment_context>"));
    assert!(rendered.contains("<sandbox_mode>workspace_write</sandbox_mode>"));
    assert!(rendered.contains("<network_access>denied</network_access>"));
    assert!(rendered.contains("<permission_mode>when_necessary</permission_mode>"));
    assert!(rendered.contains("Cargo.toml"));
    assert!(rendered.contains("src/"));

    let seen = Arc::new(Mutex::new(Vec::new()));
    let history = ConversationHistory::with_store("sess-env", "You are Athena.", Box::new(InMemoryStore::new()));
    let mut agent = Agent::with_history(
        RecordingModel::new(Arc::clone(&seen)),
        ToolRegistry::new(),
        AgentConfig::default(),
        history,
        None,
    )
    .with_env_context(env_ctx);

    agent.prompt("turn 1").unwrap();
    agent.set_sandbox(Some(SandboxMode::ReadOnly), Some(NetworkAccess::LocalhostOnly));
    agent.set_permission_mode(PermissionMode::Always);
    agent.prompt("turn 2").unwrap();

    {
        let reqs = seen.lock().unwrap();
        assert_eq!(reqs.len(), 2);
        // System prompt MUST stay 100% byte-identical across sandbox & permission changes!
        assert_eq!(reqs[0][0], reqs[1][0]);
        assert!(reqs[0][0].content.contains("<sandbox_mode>workspace_write</sandbox_mode>"));
        // Runtime updates appear as append-only messages after Turn 1.
        assert!(reqs[1].iter().skip(1).any(|m| {
            m.role == Role::User
                && m.content
                    .contains("sandbox_mode=\"read_only\" network_access=\"localhost\"")
        }));
        assert!(reqs[1].iter().skip(1).any(|m| {
            m.role == Role::User && m.content.contains("permission_mode=\"always\"")
        }));
    }

    // Compact Turn 1 -> post-compaction <environment_context> carries forward updated modes.
    let outcome = agent
        .compact(CompactionRequest {
            keep_recent_turns: Some(1),
            focus: None,
            force: true,
        })
        .unwrap();
    assert!(outcome.skipped_reason.is_none());

    agent.prompt("turn 3").unwrap();
    let reqs = seen.lock().unwrap();
    let t3_sys = &reqs.last().unwrap()[0].content;
    assert!(t3_sys.contains("<sandbox_mode>read_only</sandbox_mode>"));
    assert!(t3_sys.contains("<network_access>localhost</network_access>"));
    assert!(t3_sys.contains("<permission_mode>always</permission_mode>"));

    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn memory_tools_are_read_only_remember_respects_cache_and_workspace_protects_memory_dir() {
    let dir = temp_dir("athena_mem_store");
    let store = MemoryStore::with_dirs(dir.join(".athena/memory"), Some(dir.join("global_memory")));

    // 1. Registered tools on main loop MUST be strictly read-only (`memory_search`, `memory_read`).
    let mut tools = ToolRegistry::new();
    register_memory_tools(&mut tools, store.clone());
    let specs = tools.specs();
    let names: Vec<&str> = specs.iter().map(|s| s.name.as_str()).collect();
    assert_eq!(names, vec!["memory_read", "memory_search"]);
    assert!(specs.iter().all(|s| s.risk == ToolRisk::ReadOnly));

    // 2. Explicit remember + search + read + forget.
    let entry = store
        .remember(
            MemoryScope::Project,
            MemoryKind::Project,
            Some("test-runner"),
            "Run cargo test offline with --test-threads=2",
            "Use `cargo test --offline -- --test-threads=2` in this repo.",
            &["cargo".into(), "testing".into()],
            "user:/remember",
        )
        .unwrap();
    assert_eq!(entry.slug, "test-runner");

    let hits = store.search("offline cargo", None, 5);
    assert_eq!(hits.len(), 1);
    assert_eq!(hits[0].slug, "test-runner");

    let topic = store.read_topic(None, "test-runner").unwrap();
    assert!(topic.content.contains("--test-threads=2"));

    // 3. Frozen MemorySnapshot does NOT change when new memories are added mid-session.
    let snap = MemorySnapshot::load(&store);
    let seen = Arc::new(Mutex::new(Vec::new()));
    let mut agent = Agent::new(
        RecordingModel::new(Arc::clone(&seen)),
        tools,
        AgentConfig::default(),
    )
    .with_memory_snapshot(snap);

    agent.prompt("turn 1").unwrap();
    store
        .remember(
            MemoryScope::Global,
            MemoryKind::User,
            Some("lang-pref"),
            "Always answer concisely in Chinese",
            "User prefers concise Chinese explanations.",
            &[],
            "user:/remember",
        )
        .unwrap();
    agent.prompt("turn 2").unwrap();

    {
        let reqs = seen.lock().unwrap();
        assert_eq!(reqs[0][0], reqs[1][0]);
        assert!(reqs[0][0].content.contains("test-runner.md"));
        assert!(!reqs[1][0].content.contains("lang-pref.md"));
    }

    // 4. Next session snapshot sees both entries.
    let snap2 = MemorySnapshot::load(&store);
    let sys2 = snap2.render_system_section().unwrap();
    assert!(sys2.contains("test-runner.md"));
    assert!(sys2.contains("lang-pref.md"));

    // 5. Forget removes both topic and index entry.
    assert!(store.forget(Some(MemoryScope::Project), "test-runner").unwrap());
    assert!(store.read_topic(Some(MemoryScope::Project), "test-runner").is_err());
    assert!(store.list_index(Some(MemoryScope::Project)).is_empty());

    // 6. Workspace write guard blocks direct writes to `.athena/memory/...`.
    let ws = Workspace::open("ws-1", &dir).unwrap();
    let err = ws.write_file(".athena/memory/MEMORY.md", "tampered").unwrap_err();
    assert!(err.contains("protected"));

    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn background_async_distillation_processes_unlocked_sessions_and_skips_locked_and_demo() {
    let dir = temp_dir("athena_mem_distill");
    let sessions_dir = dir.join(".athena/sessions");
    let mem_store = MemoryStore::with_dirs(dir.join(".athena/memory"), Some(dir.join("global_mem")));

    // Seed an unlocked session with persisted messages.
    let mut hist1 = ConversationHistory::with_store(
        "sess-1",
        "Sys",
        Box::new(JsonlSessionStore::new(&sessions_dir)),
    );
    hist1
        .append_message(
            Message::user("Remember that our CI uses clippy -D warnings."),
            "anthropic",
            "claude-sonnet-4-6",
        )
        .unwrap();
    hist1
        .append_message(
            Message::assistant("Understood, I will keep clippy clean with -D warnings.", vec![]),
            "anthropic",
            "claude-sonnet-4-6",
        )
        .unwrap();

    // Seed a second session that will be locked when distillation runs.
    let mut hist2 = ConversationHistory::with_store(
        "sess-2",
        "Sys",
        Box::new(JsonlSessionStore::new(&sessions_dir)),
    );
    hist2
        .append_message(Message::user("Active session message"), "anthropic", "claude-sonnet-4-6")
        .unwrap();

    // DemoModel skips distillation without advancing watermark.
    let demo_report = athena::distill_workspace_memories(
        &mem_store,
        &sessions_dir,
        &std::collections::HashSet::new(),
        &mut DemoModel::new(),
        &|| false,
        4,
    )
    .unwrap();
    assert!(demo_report.skipped_reason.is_some());
    assert!(mem_store.load_state().sessions.is_empty());

    // Run async distillation via SessionManager while sess-2 is locked.
    let (ev_tx, ev_rx) = mpsc::channel();
    let factory = Box::new(|_ws: &Workspace| {
        Agent::new(DemoModel::new(), ToolRegistry::new(), AgentConfig::default())
    });
    let mut mgr = SessionManager::new(factory, ev_tx);
    let ws = mgr.open_workspace(&dir).unwrap();
    mgr.acquire_lock("sess-2", "tab-active").unwrap();

    // Scripted extractor returns 2 memories (one project, one global).
    let extract_json = r#"{"memories":[
        {"scope":"project","kind":"project","slug":"ci-clippy","summary":"CI enforces clippy -D warnings","content":"Always pass cargo clippy --all-targets -- -D warnings before push.","tags":["ci","clippy"]},
        {"scope":"global","kind":"user","slug":"concise-style","summary":"User prefers concise technical answers","content":"Keep replies concise and concrete.","tags":["style"]}
    ]}"#;
    let distill_model = Box::new(RecordingModel::with_responses(vec![extract_json]));

    assert!(
        mgr.trigger_memory_distillation_with_store(&ws.id, mem_store.clone(), distill_model)
            .unwrap()
    );

    let mut distill_done = String::new();
    while let Ok((tid, ev)) = ev_rx.recv_timeout(Duration::from_secs(3)) {
        if tid.starts_with("memory-distill-")
            && let Event::TurnCompleted { reply, .. } = ev
        {
            distill_done = reply;
            break;
        }
    }
    assert!(
        distill_done.contains("distilled 1 session(s), extracted 2 memory item(s)"),
        "unexpected distill summary: {distill_done}"
    );

    // sess-1 watermark advanced; locked sess-2 was NOT touched.
    let state = mem_store.load_state();
    assert_eq!(state.sessions.get("sess-1").map(|w| w.distilled_seq), Some(2));
    assert!(!state.sessions.contains_key("sess-2"));

    // raw_memories.md + topics + MEMORY.md updated in both scopes.
    assert!(mem_store.project_dir().join("raw_memories.md").exists());
    assert!(mem_store.global_dir().unwrap().join("raw_memories.md").exists());
    let snap = MemorySnapshot::load(&mem_store);
    let sys = snap.render_system_section().unwrap();
    assert!(sys.contains("ci-clippy.md"));
    assert!(sys.contains("concise-style.md"));

    mgr.shutdown_all();
    let _ = fs::remove_dir_all(&dir);
}
