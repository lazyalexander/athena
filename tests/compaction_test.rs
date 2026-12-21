use std::fs;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{SystemTime, UNIX_EPOCH};

use athena::compaction::{CompactionConfig, CompactionRequest, estimate_tokens, run_compaction};
use athena::{
    Agent, AgentConfig, AgentEvent, ConversationHistory, DemoModel, HistoryEntryKind,
    JsonlSessionStore, Message, Model, ModelOutput, NetworkAccess, PermissionMode, Role,
    SandboxMode, SessionMeta, ToolCall, ToolRegistry, ToolResult, ToolSpec,
};

fn temp_dir(prefix: &str) -> PathBuf {
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    let dir = std::env::temp_dir().join(format!("{prefix}_{}_{}", std::process::id(), nanos));
    fs::create_dir_all(&dir).unwrap();
    dir
}

fn tool_msg(call_id: &str, name: &str, output: &str) -> Message {
    Message::tool_result(&ToolResult {
        call_id: call_id.to_string(),
        name: name.to_string(),
        output: output.to_string(),
        is_error: false,
    })
}

fn make_meta(id: &str, provider: &str, model: &str) -> SessionMeta {
    SessionMeta {
        id: id.to_string(),
        title: id.to_string(),
        created_at_ms: 1,
        updated_at_ms: 1,
        permission_mode: PermissionMode::WhenNecessary,
        provider: provider.to_string(),
        model: model.to_string(),
        active_skills: Vec::new(),
        sandbox_mode: SandboxMode::WorkspaceWrite,
        network_access: NetworkAccess::Denied,
    }
}

struct RecordingCompactor {
    window: usize,
    llm_ok: bool,
    fail_over_tokens: Option<usize>,
    calls: Arc<AtomicUsize>,
    seen_prompts: Arc<Mutex<Vec<String>>>,
    canned_reply: Option<String>,
}

impl RecordingCompactor {
    fn new(window: usize) -> Self {
        Self {
            window,
            llm_ok: true,
            fail_over_tokens: None,
            calls: Arc::new(AtomicUsize::new(0)),
            seen_prompts: Arc::new(Mutex::new(Vec::new())),
            canned_reply: None,
        }
    }
}

impl Model for RecordingCompactor {
    fn generate(
        &mut self,
        messages: &[Message],
        tools: &[ToolSpec],
    ) -> Result<ModelOutput, String> {
        self.generate_with_limit(messages, tools, None)
    }

    fn generate_with_limit(
        &mut self,
        messages: &[Message],
        _tools: &[ToolSpec],
        max_output_tokens: Option<usize>,
    ) -> Result<ModelOutput, String> {
        self.calls.fetch_add(1, Ordering::SeqCst);
        let joined: String = messages
            .iter()
            .map(|m| m.content.as_str())
            .collect::<Vec<_>>()
            .join("\n---\n");
        self.seen_prompts.lock().unwrap().push(joined.clone());

        if !self.llm_ok {
            return Err("503 compactor unavailable".to_string());
        }
        if let Some(limit) = self.fail_over_tokens
            && estimate_tokens(&joined) > limit
        {
            return Err(
                "HTTP 400: maximum context length exceeded (context_length_exceeded)".to_string(),
            );
        }

        if let Some(reply) = &self.canned_reply {
            if let Some(max_tok) = max_output_tokens
                && estimate_tokens(reply) > max_tok
                && joined.contains("Current summary:")
            {
                return Ok(ModelOutput::text(
                    "## Goal\nCondensed goal.\n## Key Decisions\n- Condensed.\n## Files & Commands\n- src/lib.rs\n## Next Steps\n- Continue.",
                ));
            }
            return Ok(ModelOutput::text(reply.clone()));
        }

        Ok(ModelOutput::text(
            "## Goal\nKeep Athena compaction safe.\n## Key Decisions\n- Keep recent turns verbatim.\n## Files & Commands\n- src/compaction.rs\n## Next Steps\n- Verify tests.",
        ))
    }

    fn context_window(&self) -> Option<usize> {
        Some(self.window)
    }

    fn supports_llm_compaction(&self) -> bool {
        true
    }

    fn model_label(&self) -> Option<(String, String)> {
        Some(("test-compactor".to_string(), "compact-small".to_string()))
    }
}

struct ChatAndOverflowModel {
    window: usize,
    max_ok_tokens: usize,
    reply_prefix: String,
    seen_message_counts: Arc<Mutex<Vec<usize>>>,
    call_counter: Arc<AtomicUsize>,
}

impl Model for ChatAndOverflowModel {
    fn generate(
        &mut self,
        messages: &[Message],
        _tools: &[ToolSpec],
    ) -> Result<ModelOutput, String> {
        self.call_counter.fetch_add(1, Ordering::SeqCst);
        self.seen_message_counts
            .lock()
            .unwrap()
            .push(messages.len());
        let total_tokens: usize = messages.iter().map(|m| estimate_tokens(&m.content)).sum();
        if total_tokens > self.max_ok_tokens {
            return Err("API error: prompt too long (context_length_exceeded)".to_string());
        }
        let user_msg = messages
            .iter()
            .rev()
            .find(|m| m.role == Role::User)
            .map(|m| m.content.as_str())
            .unwrap_or("");
        Ok(ModelOutput::text(format!(
            "{}: {user_msg}",
            self.reply_prefix
        )))
    }

    fn context_window(&self) -> Option<usize> {
        Some(self.window)
    }

    fn model_label(&self) -> Option<(String, String)> {
        Some(("custom-chat".to_string(), "chat-mini".to_string()))
    }
}

#[test]
fn manual_compaction_keeps_recent_turns_and_preserves_tool_pairs() {
    let dir = temp_dir("athena_compact_turns");
    let store = JsonlSessionStore::new(&dir);
    let mut history =
        ConversationHistory::with_store("sess-c1", "You are Athena.", Box::new(store.clone()));

    // Turn 1: plain text
    history
        .append_message(
            Message::user("Turn 1 question about architecture"),
            "p",
            "m",
        )
        .unwrap();
    history
        .append_message(
            Message::assistant("Turn 1 answer explaining layers", vec![]),
            "p",
            "m",
        )
        .unwrap();

    // Turn 2: includes a tool call + result
    history
        .append_message(Message::user("Turn 2 inspect cargo"), "p", "m")
        .unwrap();
    history
        .append_message(
            Message::assistant(
                "",
                vec![ToolCall {
                    id: "call_t2".into(),
                    name: "read_file".into(),
                    args: "Cargo.toml".into(),
                }],
            ),
            "p",
            "m",
        )
        .unwrap();
    history
        .append_message(
            tool_msg("call_t2", "read_file", "[package]\nname = \"athena\""),
            "p",
            "m",
        )
        .unwrap();
    history
        .append_message(
            Message::assistant("Turn 2 finished reading Cargo.toml", vec![]),
            "p",
            "m",
        )
        .unwrap();

    // Turn 3: also has a tool pair that must stay intact in kept turns
    history
        .append_message(Message::user("Turn 3 run check"), "p", "m")
        .unwrap();
    history
        .append_message(
            Message::assistant(
                "",
                vec![ToolCall {
                    id: "call_t3".into(),
                    name: "echo".into(),
                    args: "ping".into(),
                }],
            ),
            "p",
            "m",
        )
        .unwrap();
    history
        .append_message(tool_msg("call_t3", "echo", "pong"), "p", "m")
        .unwrap();
    history
        .append_message(Message::assistant("Turn 3 done", vec![]), "p", "m")
        .unwrap();

    // Turn 4: newest plain turn
    history
        .append_message(Message::user("Turn 4 latest prompt"), "p", "m")
        .unwrap();
    history
        .append_message(Message::assistant("Turn 4 reply", vec![]), "p", "m")
        .unwrap();

    let comp = RecordingCompactor::new(32_768);
    let seen = Arc::clone(&comp.seen_prompts);
    let mut agent = Agent::with_history(
        ChatAndOverflowModel {
            window: 32_768,
            max_ok_tokens: 30_000,
            reply_prefix: "ok".into(),
            seen_message_counts: Arc::new(Mutex::new(Vec::new())),
            call_counter: Arc::new(AtomicUsize::new(0)),
        },
        ToolRegistry::new(),
        AgentConfig::default(),
        history,
        Some(make_meta("sess-c1", "custom-chat", "chat-mini")),
    )
    .with_compactor(comp);

    let outcome = agent
        .compact(CompactionRequest {
            keep_recent_turns: Some(2),
            focus: Some("focus on architecture decisions".into()),
            force: true,
        })
        .expect("compaction succeeds");

    assert_eq!(outcome.compacted_turns, 2);
    assert_eq!(outcome.kept_turns, 2);
    assert!(!outcome.used_fallback);
    assert!(outcome.skipped_reason.is_none());
    assert!(seen.lock().unwrap()[0].contains("focus on architecture decisions"));

    // UI timeline retains all turns (`Turn 1`..`Turn 4`).
    assert!(
        agent
            .history()
            .iter()
            .any(|m| m.content.contains("Turn 1 question"))
    );
    assert!(
        agent
            .active_entries()
            .iter()
            .any(|e| matches!(e.kind, HistoryEntryKind::Compaction { .. }))
    );

    // Reopening from disk projects [System, CompactionSummary, Turn 3..., Turn 4...].
    let reopened = ConversationHistory::with_store("sess-c1", "You are Athena.", Box::new(store));
    let projected = reopened.project_for_model("custom-chat", "chat-mini");
    assert_eq!(projected[0].role, Role::System);
    assert!(projected[0].content.contains("<compacted_history"));
    assert!(
        !projected
            .iter()
            .any(|m| m.content.contains("Turn 1 question"))
    );
    assert!(
        !projected
            .iter()
            .any(|m| m.content.contains("Turn 2 inspect cargo"))
    );
    assert!(projected.iter().any(|m| m.content == "Turn 3 run check"));
    assert!(
        projected
            .iter()
            .any(|m| m.role == Role::Tool && m.content == "pong")
    );
    assert!(projected.iter().any(|m| m.content == "Turn 4 reply"));

    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn stage1_micro_pruning_and_incremental_roll_forward_across_compactions() {
    let dir = temp_dir("athena_compact_stage1");
    let store = JsonlSessionStore::new(&dir);
    let mut history = ConversationHistory::with_store("sess-s1", "System prompt.", Box::new(store));

    let huge_tool_output = "X".repeat(3000);
    // Turn 1 (old huge tool output)
    history
        .append_message(Message::user("Old turn 1"), "p", "m")
        .unwrap();
    history
        .append_message(
            Message::assistant(
                "",
                vec![ToolCall {
                    id: "c1".into(),
                    name: "read_file".into(),
                    args: "big.log".into(),
                }],
            ),
            "p",
            "m",
        )
        .unwrap();
    history
        .append_message(tool_msg("c1", "read_file", &huge_tool_output), "p", "m")
        .unwrap();
    history
        .append_message(Message::assistant("Done 1", vec![]), "p", "m")
        .unwrap();

    // Turns 2 & 3 (recent 2 turns should keep unpruned output)
    for i in 2..=3 {
        let cid = format!("c{i}");
        history
            .append_message(Message::user(format!("Turn {i}")), "p", "m")
            .unwrap();
        history
            .append_message(
                Message::assistant(
                    "",
                    vec![ToolCall {
                        id: cid.clone(),
                        name: "read_file".into(),
                        args: "small.log".into(),
                    }],
                ),
                "p",
                "m",
            )
            .unwrap();
        history
            .append_message(tool_msg(&cid, "read_file", &"Y".repeat(1600)), "p", "m")
            .unwrap();
        history
            .append_message(Message::assistant(format!("Done {i}"), vec![]), "p", "m")
            .unwrap();
    }

    let cfg = CompactionConfig::default();
    let pruned = history.project_for_model_with_options("p", "m", None, Some(&cfg));
    let tool_msgs: Vec<&Message> = pruned.iter().filter(|m| m.role == Role::Tool).collect();
    assert_eq!(tool_msgs.len(), 3);
    assert!(tool_msgs[0].content.contains("[pruned output of read_file"));
    assert!(tool_msgs[0].content.len() < huge_tool_output.len());
    assert_eq!(tool_msgs[1].content.len(), 1600);
    assert_eq!(tool_msgs[2].content.len(), 1600);

    // Compact Turn 1 (keep 2: Turn 2, Turn 3).
    let mut comp1 = RecordingCompactor {
        canned_reply: Some("Summary v1: read big.log".to_string()),
        ..RecordingCompactor::new(32_768)
    };
    let flag = AtomicBool::new(false);
    let out1 = {
        let (prev, turns) = history.compaction_window();
        assert!(prev.is_none());
        run_compaction(
            &mut comp1,
            prev,
            &turns,
            32_768,
            &CompactionRequest {
                keep_recent_turns: Some(2),
                focus: None,
                force: true,
            },
            &cfg,
            &flag,
        )
        .unwrap()
    };
    history
        .record_compaction(
            out1.summary,
            out1.compacted_up_to_seq,
            out1.first_kept_seq,
            out1.tokens_before,
            out1.tokens_after,
            "test-compactor",
            "compact-small",
            out1.used_fallback,
        )
        .unwrap();

    // Append Turn 4 and run second compaction -> should fold Summary v1 into Summary v2.
    history
        .append_message(Message::user("Turn 4"), "p", "m")
        .unwrap();
    history
        .append_message(Message::assistant("Done 4", vec![]), "p", "m")
        .unwrap();

    let mut comp2 = RecordingCompactor {
        canned_reply: Some("Summary v2: folded big.log + Turn 2".to_string()),
        ..RecordingCompactor::new(32_768)
    };
    let seen2 = Arc::clone(&comp2.seen_prompts);
    let out2 = {
        let (prev, turns) = history.compaction_window();
        assert_eq!(prev, Some("Summary v1: read big.log"));
        assert_eq!(turns.len(), 3); // Turn 2, Turn 3, Turn 4
        run_compaction(
            &mut comp2,
            prev,
            &turns,
            32_768,
            &CompactionRequest {
                keep_recent_turns: Some(2),
                focus: None,
                force: true,
            },
            &cfg,
            &flag,
        )
        .unwrap()
    };
    assert!(seen2.lock().unwrap()[0].contains("Existing Summary to Fold In"));
    assert!(seen2.lock().unwrap()[0].contains("Summary v1: read big.log"));
    assert_eq!(out2.compacted_turns, 1); // Only Turn 2 needed new summarization!
    assert_eq!(out2.kept_turns, 2); // Turn 3 & Turn 4

    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn enforces_output_size_budget_and_skips_when_gain_below_threshold() {
    let dir = temp_dir("athena_compact_budget");
    let store = JsonlSessionStore::new(&dir);
    let mut history = ConversationHistory::with_store("sess-b", "Sys", Box::new(store));

    for i in 1..=4 {
        history
            .append_message(
                Message::user(format!("Turn {i} details: {}", "alpha ".repeat(120))),
                "p",
                "m",
            )
            .unwrap();
        history
            .append_message(
                Message::assistant(format!("Answer {i}: {}", "beta ".repeat(120)), vec![]),
                "p",
                "m",
            )
            .unwrap();
    }

    let bloated_summary = "Bloated sentence explaining every detail in full. ".repeat(160);
    let mut comp = RecordingCompactor {
        canned_reply: Some(bloated_summary),
        ..RecordingCompactor::new(8_000)
    };
    let calls = Arc::clone(&comp.calls);
    let cfg = CompactionConfig::default();
    let flag = AtomicBool::new(false);

    let outcome = {
        let (prev, turns) = history.compaction_window();
        run_compaction(
            &mut comp,
            prev,
            &turns,
            8_000,
            &CompactionRequest {
                keep_recent_turns: Some(1),
                focus: None,
                force: true,
            },
            &cfg,
            &flag,
        )
        .unwrap()
    };

    // Enforcer must call condensation pass and keep summary within budget (~1200 tokens * 1.2).
    assert!(calls.load(Ordering::SeqCst) >= 2);
    assert!(estimate_tokens(&outcome.summary) <= 1_440);

    // Test `min_reduction_ratio` guard with `force: false` on short turns where summary isn't smaller.
    let dir2 = temp_dir("athena_compact_skip");
    let store2 = JsonlSessionStore::new(&dir2);
    let mut short_hist = ConversationHistory::with_store("sess-sk", "Sys", Box::new(store2));
    for i in 1..=3 {
        short_hist
            .append_message(Message::user(format!("hi {i}")), "p", "m")
            .unwrap();
        short_hist
            .append_message(Message::assistant(format!("ok {i}"), vec![]), "p", "m")
            .unwrap();
    }
    let mut same_size_comp = RecordingCompactor::new(32_768);
    let skipped = {
        let (prev, turns) = short_hist.compaction_window();
        run_compaction(
            &mut same_size_comp,
            prev,
            &turns,
            32_768,
            &CompactionRequest {
                keep_recent_turns: Some(1),
                focus: None,
                force: false,
            },
            &cfg,
            &flag,
        )
        .unwrap()
    };
    assert!(
        skipped
            .skipped_reason
            .as_deref()
            .is_some_and(|r| r.contains("insufficient gain"))
    );

    let _ = fs::remove_dir_all(&dir);
    let _ = fs::remove_dir_all(&dir2);
}

#[test]
fn rolling_chunk_compaction_adapts_to_narrow_compactor_overflow() {
    let dir = temp_dir("athena_compact_rolling");
    let store = JsonlSessionStore::new(&dir);
    let mut history = ConversationHistory::with_store("sess-r", "Sys", Box::new(store));

    for i in 1..=6 {
        history
            .append_message(
                Message::user(format!("Turn {i} spec: {}", "requirement ".repeat(180))),
                "p",
                "m",
            )
            .unwrap();
        history
            .append_message(
                Message::assistant(
                    format!("Implemented module_{i}.rs {}", "detail ".repeat(160)),
                    vec![],
                ),
                "p",
                "m",
            )
            .unwrap();
    }

    // Narrow compactor (window 2400) rejects any single prompt exceeding 700 tokens,
    // forcing `compact_via_rolling_chunks` to halve its chunk budget & fold rolling summaries.
    let mut narrow_comp = RecordingCompactor {
        fail_over_tokens: Some(700),
        ..RecordingCompactor::new(2_400)
    };
    let calls = Arc::clone(&narrow_comp.calls);
    let flag = AtomicBool::new(false);
    let cfg = CompactionConfig::default();

    let outcome = {
        let (prev, turns) = history.compaction_window();
        run_compaction(
            &mut narrow_comp,
            prev,
            &turns,
            32_768,
            &CompactionRequest {
                keep_recent_turns: Some(1),
                focus: None,
                force: true,
            },
            &cfg,
            &flag,
        )
        .unwrap()
    };

    assert!(!outcome.used_fallback);
    assert!(calls.load(Ordering::SeqCst) >= 3);
    assert!(outcome.compacted_turns >= 4);

    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn falls_back_deterministically_on_demo_or_compactor_failure() {
    let dir = temp_dir("athena_compact_fallback");
    let store = JsonlSessionStore::new(&dir);
    let mut history = ConversationHistory::with_store("sess-fb", "Sys", Box::new(store));
    for i in 1..=3 {
        history
            .append_message(Message::user(format!("Check src/file_{i}.rs")), "p", "m")
            .unwrap();
        history
            .append_message(
                Message::assistant(format!("Inspected src/file_{i}.rs"), vec![]),
                "p",
                "m",
            )
            .unwrap();
    }

    let flag = AtomicBool::new(false);
    let cfg = CompactionConfig::default();

    // 1. DemoModel reports supports_llm_compaction() == false.
    let mut demo = DemoModel::new();
    let out_demo = {
        let (prev, turns) = history.compaction_window();
        run_compaction(
            &mut demo,
            prev,
            &turns,
            16_384,
            &CompactionRequest {
                keep_recent_turns: Some(1),
                focus: Some("keep file list".into()),
                force: true,
            },
            &cfg,
            &flag,
        )
        .unwrap()
    };
    assert!(out_demo.used_fallback);
    assert!(out_demo.summary.contains("## User Requests Compacted"));
    assert!(out_demo.summary.contains("src/file_1.rs"));

    // 2. Real compactor failing with HTTP 503 also falls back cleanly instead of aborting.
    let mut broken = RecordingCompactor {
        llm_ok: false,
        ..RecordingCompactor::new(16_384)
    };
    let out_broken = {
        let (prev, turns) = history.compaction_window();
        run_compaction(
            &mut broken,
            prev,
            &turns,
            16_384,
            &CompactionRequest {
                keep_recent_turns: Some(1),
                focus: None,
                force: true,
            },
            &cfg,
            &flag,
        )
        .unwrap()
    };
    assert!(out_broken.used_fallback);
    assert!(out_broken.summary.contains("## Goal"));

    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn agent_auto_compacts_pre_turn_and_recovers_on_overflow_error() {
    // Part A: pre-turn soft auto-compaction fires before exceeding window.
    let dir = temp_dir("athena_agent_auto");
    let store = JsonlSessionStore::new(&dir);
    let mut history = ConversationHistory::with_store("sess-auto", "Sys", Box::new(store));
    for i in 1..=4 {
        history
            .append_message(
                Message::user(format!("Req {i} {}", "context ".repeat(90))),
                "custom-chat",
                "chat-mini",
            )
            .unwrap();
        history
            .append_message(
                Message::assistant(format!("Resp {i} {}", "output ".repeat(90)), vec![]),
                "custom-chat",
                "chat-mini",
            )
            .unwrap();
    }

    let comp_calls = Arc::new(AtomicUsize::new(0));
    let mut comp = RecordingCompactor::new(8_000);
    comp.calls = Arc::clone(&comp_calls);

    let seen_counts = Arc::new(Mutex::new(Vec::new()));
    let mut agent = Agent::with_history(
        ChatAndOverflowModel {
            window: 900,
            max_ok_tokens: 900,
            reply_prefix: "ok".into(),
            seen_message_counts: Arc::clone(&seen_counts),
            call_counter: Arc::new(AtomicUsize::new(0)),
        },
        ToolRegistry::new(),
        AgentConfig::default(),
        history,
        Some(make_meta("sess-auto", "custom-chat", "chat-mini")),
    )
    .with_compactor(comp)
    .with_compaction_config(CompactionConfig {
        default_keep_recent_turns: 1,
        keep_recent_budget_ratio: 0.35,
        soft_trigger_ratio: 0.70,
        ..CompactionConfig::default()
    });

    let mut events = Vec::new();
    let res = agent
        .prompt_with_events("Next short question", |ev| events.push(ev))
        .expect("auto compaction keeps turn under budget");
    assert_eq!(res.reply, "ok: Next short question");
    assert!(comp_calls.load(Ordering::SeqCst) >= 1);
    assert!(
        events
            .iter()
            .any(|e| matches!(e, AgentEvent::CompactionStarted { manual: false }))
    );
    assert!(events.iter().any(|e| matches!(
        e,
        AgentEvent::CompactionCompleted {
            skipped_reason: None,
            ..
        }
    )));
    // Model saw compacted context (fewer than original 9 messages).
    assert!(*seen_counts.lock().unwrap().last().unwrap() <= 5);

    // Part B: soft threshold disabled (`0.99`), chat backend fails with overflow -> emergency compact & retry.
    let dir2 = temp_dir("athena_agent_retry");
    let store2 = JsonlSessionStore::new(&dir2);
    let mut h2 = ConversationHistory::with_store("sess-ret", "Sys", Box::new(store2));
    for i in 1..=3 {
        h2.append_message(
            Message::user(format!("Turn {i} {}", "payload ".repeat(45))),
            "custom-chat",
            "chat-mini",
        )
        .unwrap();
        h2.append_message(
            Message::assistant(format!("Done {i} {}", "detail ".repeat(45)), vec![]),
            "custom-chat",
            "chat-mini",
        )
        .unwrap();
    }

    let chat_calls = Arc::new(AtomicUsize::new(0));
    let mut agent2 = Agent::with_history(
        ChatAndOverflowModel {
            window: 5_000,
            max_ok_tokens: 450,
            reply_prefix: "recovered".into(),
            seen_message_counts: Arc::new(Mutex::new(Vec::new())),
            call_counter: Arc::clone(&chat_calls),
        },
        ToolRegistry::new(),
        AgentConfig::default(),
        h2,
        Some(make_meta("sess-ret", "custom-chat", "chat-mini")),
    )
    .with_compactor(RecordingCompactor::new(8_000))
    .with_compaction_config(CompactionConfig {
        soft_trigger_ratio: 0.99,
        ..CompactionConfig::default()
    });

    let retried = agent2
        .prompt("Final step after overflow")
        .expect("overflow retry compacts and succeeds");
    assert_eq!(retried.reply, "recovered: Final step after overflow");
    // 1st failed attempt + 2nd retried attempt = 2 chat model calls.
    assert_eq!(chat_calls.load(Ordering::SeqCst), 2);

    let _ = fs::remove_dir_all(&dir);
    let _ = fs::remove_dir_all(&dir2);
}

#[test]
fn cjk_head_tail_truncation_respects_token_budget() {
    use athena::compaction::head_tail_truncate;

    let cjk_text = "雅典娜上下文压缩系统测试内容。".repeat(80); // ~1200 CJK chars -> ~800 tokens
    let truncated = head_tail_truncate(&cjk_text, 200);
    assert!(truncated.contains("[omitted"));
    assert!(
        estimate_tokens(&truncated) <= 200,
        "truncated CJK exceeded budget: {} tokens",
        estimate_tokens(&truncated)
    );
}

#[test]
fn mid_turn_step2_overflow_shrinks_tool_output_without_rerunning_tool_and_pairs_compaction_cancel()
{
    use athena::FnTool;

    struct MidTurnOverflowModel {
        step_calls: Arc<AtomicUsize>,
    }

    impl Model for MidTurnOverflowModel {
        fn generate(
            &mut self,
            messages: &[Message],
            _tools: &[ToolSpec],
        ) -> Result<ModelOutput, String> {
            self.step_calls.fetch_add(1, Ordering::SeqCst);
            if let Some(last_tool) = messages.iter().rev().find(|m| m.role == Role::Tool) {
                if estimate_tokens(&last_tool.content) > 400 {
                    return Err("context_length_exceeded: tool output too large".to_string());
                }
                return Ok(ModelOutput::text("recovered mid-turn"));
            }
            Ok(ModelOutput::with_tools(
                "",
                vec![ToolCall {
                    id: "big_1".into(),
                    name: "big_tool".into(),
                    args: "{}".into(),
                }],
            ))
        }
    }

    let tool_runs = Arc::new(AtomicUsize::new(0));
    let tool_runs_clone = Arc::clone(&tool_runs);
    let mut tools = ToolRegistry::new();
    tools.register(FnTool::new("big_tool", "returns huge output", move |_| {
        tool_runs_clone.fetch_add(1, Ordering::SeqCst);
        Ok("massive_log_line ".repeat(600))
    }));

    let model_calls = Arc::new(AtomicUsize::new(0));
    let mut agent = Agent::new(
        MidTurnOverflowModel {
            step_calls: Arc::clone(&model_calls),
        },
        tools,
        AgentConfig {
            permission_mode: PermissionMode::Never,
            ..AgentConfig::default()
        },
    );

    let out = agent
        .prompt("inspect big log")
        .expect("mid-turn recovery succeeds");
    assert_eq!(out.reply, "recovered mid-turn");
    // Tool must execute strictly ONCE (no side-effect replay); model called 3 times (step1, step2 fail, step2 retry).
    assert_eq!(tool_runs.load(Ordering::SeqCst), 1);
    assert_eq!(model_calls.load(Ordering::SeqCst), 3);

    // Cancelled compaction still emits paired CompactionCompleted after CompactionStarted.
    let cancel = Arc::new(AtomicBool::new(true));
    let mut cancel_agent = Agent::new(
        RecordingCompactor::new(8_000),
        ToolRegistry::new(),
        AgentConfig::default(),
    )
    .with_cancel_signal(cancel);
    // Populate 3 turns via history helper by running with cancel=false first.
    cancel_agent.cancel_signal().store(false, Ordering::SeqCst);
    for i in 1..=3 {
        let _ = cancel_agent.prompt(&format!("turn {i}"));
    }
    cancel_agent.cancel_signal().store(true, Ordering::SeqCst);

    let mut comp_events = Vec::new();
    let err = cancel_agent
        .compact_with_events(
            CompactionRequest {
                keep_recent_turns: Some(1),
                focus: None,
                force: true,
            },
            true,
            |ev| comp_events.push(ev),
        )
        .unwrap_err();
    assert!(err.contains("cancelled"));
    assert!(matches!(
        comp_events.first(),
        Some(AgentEvent::CompactionStarted { manual: true })
    ));
    assert!(matches!(
        comp_events.last(),
        Some(AgentEvent::CompactionCompleted {
            skipped_reason: Some(_),
            ..
        })
    ));
}
