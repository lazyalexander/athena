use std::collections::VecDeque;
use std::fs;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::{SystemTime, UNIX_EPOCH};

use athena::{
    Agent, AgentConfig, AgentError, ConversationHistory, FnTool, HistoryEntryKind,
    JsonlSessionStore, Message, Model, ModelOutput, NetworkAccess, PermissionMode, Role,
    SandboxMode, SessionMeta, SessionStore, ToolCall, ToolRegistry, ToolResult, ToolSpec,
    normalize_messages_for_model, now_millis,
};

fn temp_dir(prefix: &str) -> PathBuf {
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    let dir = std::env::temp_dir().join(format!("{prefix}_{nanos}"));
    fs::create_dir_all(&dir).unwrap();
    dir
}

type SeenContexts = Arc<Mutex<Vec<(String, Vec<Message>)>>>;

struct SwitchableTestModel {
    provider: String,
    model: String,
    responses: VecDeque<Result<ModelOutput, String>>,
    seen_contexts: SeenContexts,
}

impl SwitchableTestModel {
    fn new(
        provider: &str,
        model: &str,
        responses: Vec<Result<ModelOutput, String>>,
        seen_contexts: SeenContexts,
    ) -> Self {
        Self {
            provider: provider.to_string(),
            model: model.to_string(),
            responses: responses.into(),
            seen_contexts,
        }
    }
}

impl Model for SwitchableTestModel {
    fn generate(
        &mut self,
        messages: &[Message],
        _tools: &[ToolSpec],
    ) -> Result<ModelOutput, String> {
        self.seen_contexts.lock().unwrap().push((
            format!("{}:{}", self.provider, self.model),
            messages.to_vec(),
        ));
        self.responses
            .pop_front()
            .unwrap_or_else(|| Err("no scripted response left".into()))
    }

    fn model_label(&self) -> Option<(String, String)> {
        Some((self.provider.clone(), self.model.clone()))
    }

    fn switch_model(
        &mut self,
        provider: &str,
        model: Option<&str>,
    ) -> Result<(String, String), String> {
        self.provider = provider.to_string();
        self.model = model.unwrap_or("default").to_string();
        Ok((self.provider.clone(), self.model.clone()))
    }
}

#[test]
fn jsonl_store_persists_entries_tolerates_partial_tail_and_resets_softly() {
    let dir = temp_dir("athena_hist_store");
    let mut store = JsonlSessionStore::new(&dir);
    let meta = SessionMeta {
        id: "sess-1".into(),
        title: "Persisted".into(),
        created_at_ms: now_millis(),
        updated_at_ms: now_millis(),
        permission_mode: PermissionMode::WhenNecessary,
        provider: "ollama".into(),
        model: "qwen3:8b".into(),
        active_skills: Vec::new(),
        sandbox_mode: SandboxMode::WorkspaceWrite,
        network_access: NetworkAccess::Denied,
    };
    store.save_meta(&meta).unwrap();

    let mut history =
        ConversationHistory::with_store("sess-1", "system prompt", Box::new(store.clone()));
    history
        .append_message(Message::user("turn 1"), "ollama", "qwen3:8b")
        .unwrap();
    history
        .append_message(Message::assistant("reply 1", vec![]), "ollama", "qwen3:8b")
        .unwrap();
    history
        .record_model_switch("ollama", "qwen3:8b", "deepseek", "deepseek-chat")
        .unwrap();
    history.record_reset("deepseek", "deepseek-chat").unwrap();
    history
        .append_message(Message::user("after reset"), "deepseek", "deepseek-chat")
        .unwrap();

    // Simulate a crash leaving an incomplete JSON line at EOF.
    let log_path = dir.join("sess-1.jsonl");
    let mut raw = fs::read_to_string(&log_path).unwrap();
    raw.push_str("{\"seq\":999,\"truncated\":");
    fs::write(&log_path, raw).unwrap();

    // Reloading ignores the partial trailing line and keeps Reset auditability intact.
    let reloaded = ConversationHistory::with_store("sess-1", "system prompt", Box::new(store));
    assert_eq!(reloaded.entries().len(), 5);
    assert_eq!(reloaded.active_entries().len(), 1);
    assert_eq!(reloaded.active_messages().len(), 2); // [system, "after reset"]
    assert_eq!(reloaded.active_messages()[1].content, "after reset");

    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn mid_session_model_switch_normalizes_tool_ids_and_recovers_failed_turns() {
    let dir = temp_dir("athena_hist_switch");
    let seen = Arc::new(Mutex::new(Vec::new()));
    let model = SwitchableTestModel::new(
        "ollama",
        "qwen3:8b",
        vec![
            // Turn 1: returns a tool call with an empty id (common across non-OpenAI providers)
            Ok(ModelOutput::with_tools(
                "",
                vec![ToolCall {
                    id: String::new(),
                    name: "echo".into(),
                    args: r#"{"text":"hi"}"#.into(),
                }],
            )),
            Ok(ModelOutput::text("turn 1 done")),
            // Turn 2: fails before producing a response -> rolled back cleanly
            Err("provider rate limit".into()),
            // Turn 3 after switching model: succeeds
            Ok(ModelOutput::text("turn 3 from deepseek")),
        ],
        Arc::clone(&seen),
    );

    let mut tools = ToolRegistry::new();
    tools.register(FnTool::new("echo", "echo", |a| Ok(a.to_string())));

    let store = JsonlSessionStore::new(&dir);
    let meta = SessionMeta {
        id: "sess-switch".into(),
        title: "Switch".into(),
        created_at_ms: now_millis(),
        updated_at_ms: now_millis(),
        permission_mode: PermissionMode::Never,
        provider: "ollama".into(),
        model: "qwen3:8b".into(),
        active_skills: Vec::new(),
        sandbox_mode: SandboxMode::WorkspaceWrite,
        network_access: NetworkAccess::Denied,
    };
    let history =
        ConversationHistory::with_store("sess-switch", "You are Athena.", Box::new(store));
    let mut agent = Agent::with_history(model, tools, AgentConfig::default(), history, Some(meta));

    // Turn 1 on ollama
    let out1 = agent.prompt("run echo").unwrap();
    assert_eq!(out1.reply, "turn 1 done");

    // Turn 2 fails on step 1 -> must NOT leave an unpaired user prompt in persisted history
    assert_eq!(
        agent.prompt("failed prompt"),
        Err(AgentError::ModelFailure("provider rate limit".into()))
    );
    assert!(!agent.history().iter().any(|m| m.content == "failed prompt"));

    // Switch model mid-session
    let (next_p, next_m) = agent
        .switch_model("deepseek", Some("deepseek-chat"))
        .unwrap();
    assert_eq!(
        (next_p.as_str(), next_m.as_str()),
        ("deepseek", "deepseek-chat")
    );

    // Turn 3 on deepseek sees normalized tool_call_id + handoff note + clean history
    let out3 = agent.prompt("continue after switch").unwrap();
    assert_eq!(out3.reply, "turn 3 from deepseek");

    let recorded = seen.lock().unwrap();
    let (label, ctx) = recorded.last().unwrap();
    assert_eq!(label, "deepseek:deepseek-chat");
    assert_eq!(ctx[0].role, Role::System);
    assert!(
        ctx[0]
            .content
            .contains("Session handoff: continuing conversation under deepseek:deepseek-chat")
    );

    // Find assistant(tool_calls) and paired tool message from Turn 1 -> repaired IDs match!
    let assistant_idx = ctx
        .iter()
        .position(|m| m.role == Role::Assistant && !m.tool_calls.is_empty())
        .unwrap();
    let repaired_id = &ctx[assistant_idx].tool_calls[0].id;
    assert!(!repaired_id.is_empty());
    assert_eq!(ctx[assistant_idx + 1].role, Role::Tool);
    assert_eq!(
        ctx[assistant_idx + 1].tool_call_id.as_deref(),
        Some(repaired_id.as_str())
    );

    // Active entries contain ModelSwitch between Turn 1 and Turn 3
    assert!(agent.active_entries().iter().any(|e| matches!(
        &e.kind,
        HistoryEntryKind::ModelSwitch {
            from_provider,
            to_provider,
            ..
        } if from_provider == "ollama" && to_provider == "deepseek"
    )));

    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn normalize_messages_closes_unanswered_tool_calls_and_drops_orphan_tools() {
    let raw = vec![
        Message::tool_result(&ToolResult {
            call_id: "orphan".into(),
            name: "echo".into(),
            output: "orphan".into(),
            is_error: false,
        }),
        Message::user("hello"),
        Message::assistant(
            "",
            vec![ToolCall {
                id: "dup".into(),
                name: "read_file".into(),
                args: "Cargo.toml".into(),
            }],
        ),
        // Missing tool result before next user message!
        Message::user("next question"),
    ];

    let normalized = normalize_messages_for_model(&raw);
    assert_eq!(normalized[0].role, Role::User);
    assert_eq!(normalized[1].role, Role::Assistant);
    assert_eq!(normalized[2].role, Role::Tool);
    assert_eq!(normalized[2].tool_call_id.as_deref(), Some("dup"));
    assert_eq!(normalized[3].role, Role::User);
}

#[test]
fn jsonl_partial_tail_is_truncated_so_subsequent_appends_never_corrupt() {
    use std::io::Write;

    let dir = temp_dir("athena_hist_trunc");
    let store = JsonlSessionStore::new(&dir);
    let mut hist = ConversationHistory::try_with_store("sess-t", "Sys", Box::new(store.clone()))
        .expect("init empty");
    hist.append_message(Message::user("first"), "p", "m")
        .unwrap();
    hist.append_message(Message::assistant("reply 1", vec![]), "p", "m")
        .unwrap();

    // Simulate abrupt crash leaving a partial trailing JSON line without newline.
    let log_path = dir.join("sess-t.jsonl");
    let mut f = fs::OpenOptions::new().append(true).open(&log_path).unwrap();
    f.write_all(br#"{"seq":3,"kind":"message","truncated"#)
        .unwrap();
    f.sync_all().unwrap();
    drop(f);

    // Reload recovers the 2 valid entries AND truncates the partial tail on disk.
    let mut recovered =
        ConversationHistory::try_with_store("sess-t", "Sys", Box::new(store.clone()))
            .expect("recover partial tail");
    assert_eq!(recovered.entries().len(), 2);

    // Subsequent appends must NOT concatenate onto the truncated tail.
    recovered
        .append_message(Message::user("second"), "p", "m")
        .unwrap();
    recovered
        .append_message(Message::assistant("reply 2", vec![]), "p", "m")
        .unwrap();

    let reloaded = ConversationHistory::try_with_store("sess-t", "Sys", Box::new(store.clone()))
        .expect("reload cleanly after appends");
    assert_eq!(reloaded.entries().len(), 4);
    assert_eq!(
        reloaded.entries().iter().map(|e| e.seq).collect::<Vec<_>>(),
        vec![1, 2, 3, 4]
    );

    // Path traversal session_id is rejected.
    let mut bad_store = store;
    assert!(
        bad_store
            .append_entry("../escape", &reloaded.entries()[0])
            .is_err()
    );

    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn normalize_messages_pairs_reordered_results_with_original_rewritten_ids() {
    let raw = vec![
        // Turn 1 uses call_1
        Message::user("t1"),
        Message::assistant(
            "",
            vec![ToolCall {
                id: "call_1".into(),
                name: "echo".into(),
                args: "a".into(),
            }],
        ),
        Message::tool_result(&ToolResult {
            call_id: "call_1".into(),
            name: "echo".into(),
            output: "a".into(),
            is_error: false,
        }),
        // Turn 2 reuses call_1 and call_2, and ONLY call_2's result arrived.
        Message::user("t2"),
        Message::assistant(
            "",
            vec![
                ToolCall {
                    id: "call_1".into(),
                    name: "echo".into(),
                    args: "b1".into(),
                },
                ToolCall {
                    id: "call_2".into(),
                    name: "echo".into(),
                    args: "b2".into(),
                },
            ],
        ),
        Message::tool_result(&ToolResult {
            call_id: "call_2".into(),
            name: "echo".into(),
            output: "result_for_2".into(),
            is_error: false,
        }),
    ];

    let norm = normalize_messages_for_model(&raw);
    let t2_asst = &norm[4];
    assert_eq!(t2_asst.tool_calls.len(), 2);
    let id_for_call1 = &t2_asst.tool_calls[0].id;
    let id_for_call2 = &t2_asst.tool_calls[1].id;
    assert_eq!(norm[5].tool_call_id.as_deref(), Some(id_for_call1.as_str()));
    assert!(
        norm[5]
            .content
            .contains("tool execution did not complete before interruption")
    );
    assert_eq!(norm[6].tool_call_id.as_deref(), Some(id_for_call2.as_str()));
    assert_eq!(norm[6].content, "result_for_2");
}
