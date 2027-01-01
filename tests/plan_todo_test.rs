use std::collections::VecDeque;
use std::fs;
use std::io::{BufRead, BufReader, Read, Write};
use std::net::{SocketAddr, TcpStream};
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant};

use athena::{
    Agent, AgentConfig, AgentEvent, AgentFactory, CompactionConfig, CompactionRequest,
    ConversationHistory, HistoryEntryKind, JsonlSessionStore, Message, Model, ModelOutput,
    PlanItem, PlanItemStatus, PlanState, Role, SessionMeta, SessionStore, SharedPlanState,
    ToolCall, ToolRegistry, ToolSpec, WebServer, Workspace, now_millis, parse_update_plan_args,
    register_plan_tool, register_workspace_tools,
};
use serde_json::json;

static NEXT_TEMP_ID: AtomicU64 = AtomicU64::new(1);

fn temp_dir(label: &str) -> PathBuf {
    let seq = NEXT_TEMP_ID.fetch_add(1, Ordering::Relaxed);
    let dir = std::env::temp_dir().join(format!(
        "athena_plan_todo_{label}_{}_{}",
        std::process::id(),
        seq
    ));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).unwrap();
    fs::canonicalize(&dir).unwrap_or(dir)
}

struct ScriptedPlanModel {
    responses: Arc<Mutex<VecDeque<ModelOutput>>>,
    saw_plan_prompt: Arc<Mutex<Vec<Vec<Message>>>>,
}

impl ScriptedPlanModel {
    fn new(responses: Vec<ModelOutput>) -> (Self, Arc<Mutex<Vec<Vec<Message>>>>) {
        let saw = Arc::new(Mutex::new(Vec::new()));
        (
            Self {
                responses: Arc::new(Mutex::new(responses.into())),
                saw_plan_prompt: Arc::clone(&saw),
            },
            saw,
        )
    }
}

impl Model for ScriptedPlanModel {
    fn generate(
        &mut self,
        messages: &[Message],
        _tools: &[ToolSpec],
    ) -> Result<ModelOutput, String> {
        self.saw_plan_prompt
            .lock()
            .unwrap()
            .push(messages.to_vec());
        Ok(self
            .responses
            .lock()
            .unwrap()
            .pop_front()
            .unwrap_or_else(|| ModelOutput::text("done")))
    }

    fn context_window(&self) -> Option<usize> {
        Some(16_384)
    }

    fn supports_llm_compaction(&self) -> bool {
        false
    }
}

#[test]
fn update_plan_tool_parses_flexible_aliases_and_runs_inside_plan_mode() {
    let dir = temp_dir("plan_mode");
    fs::write(dir.join("app.rs"), "fn main() {}\n").unwrap();
    let ws = Workspace::open("ws-plan", &dir).unwrap();

    // Verify alias parsing: `todos` + `content` + `done`/`skipped`
    let (exp, parsed) = parse_update_plan_args(
        r#"{"note":"Initial plan","todos":[{"content":"Inspect code","status":"done"},{"step":"Add tests","status":"in_progress"},{"title":"Cleanup","status":"skipped"}]}"#,
    )
    .expect("parse flexible plan aliases");
    assert_eq!(exp.as_deref(), Some("Initial plan"));
    assert_eq!(parsed.len(), 3);
    assert_eq!(parsed[0].status, PlanItemStatus::Completed);
    assert_eq!(parsed[1].status, PlanItemStatus::InProgress);
    assert_eq!(parsed[2].status, PlanItemStatus::Cancelled);

    // Run Agent in Plan Mode: `update_plan` succeeds, `write_file` is blocked, PlanUpdated fires.
    let (model, _seen) = ScriptedPlanModel::new(vec![
        ModelOutput::with_tools(
            "",
            vec![ToolCall {
                id: "p1".into(),
                name: "update_plan".into(),
                args: json!({
                    "explanation": "Designing changes first",
                    "plan": [
                        { "step": "Read app.rs", "status": "completed" },
                        { "step": "Draft patch plan", "status": "in_progress" }
                    ]
                })
                .to_string(),
            }],
        ),
        ModelOutput::with_tools(
            "",
            vec![ToolCall {
                id: "w1".into(),
                name: "write_file".into(),
                args: r#"{"path":"app.rs","content":"mutated"}"#.into(),
            }],
        ),
        ModelOutput::text("Plan created while keeping workspace clean."),
    ]);

    let mut tools = ToolRegistry::new();
    register_workspace_tools(&mut tools, ws.clone());
    let shared_plan = SharedPlanState::default();
    register_plan_tool(&mut tools, Arc::clone(&shared_plan));

    let cfg = AgentConfig {
        plan_mode: true,
        ..Default::default()
    };
    let mut agent = Agent::new(model, tools, cfg)
        .with_workspace(ws)
        .with_plan_state(shared_plan);

    let mut events = Vec::new();
    let out = agent
        .prompt_with_events("Plan modifications safely", |ev| events.push(ev))
        .expect("turn completes");
    assert_eq!(out.steps, 3);
    assert_eq!(fs::read_to_string(dir.join("app.rs")).unwrap(), "fn main() {}\n");

    let plan_events: Vec<_> = events
        .iter()
        .filter_map(|ev| match ev {
            AgentEvent::PlanUpdated {
                step,
                explanation,
                items,
            } => Some((*step, explanation.clone(), items.clone())),
            _ => None,
        })
        .collect();
    assert_eq!(plan_events.len(), 1);
    assert_eq!(plan_events[0].0, 1);
    assert_eq!(plan_events[0].1.as_deref(), Some("Designing changes first"));
    assert_eq!(plan_events[0].2.len(), 2);

    let snap = agent.plan_snapshot();
    assert_eq!(snap.items.len(), 2);
    assert_eq!(snap.items[1].status, PlanItemStatus::InProgress);
    assert!(
        agent
            .active_entries()
            .iter()
            .any(|e| matches!(e.kind, HistoryEntryKind::PlanUpdate { from_tool: true, .. }))
    );
}

#[test]
fn plan_persists_across_reload_carries_across_compaction_and_clears_on_reset() {
    let dir = temp_dir("persist_compact");
    let ws = Workspace::open("ws-persist", &dir).unwrap();
    let store = JsonlSessionStore::for_workspace(&ws.root);

    let now = now_millis();
    let meta = SessionMeta {
        id: "sess-plan".to_string(),
        title: "Plan Persist".to_string(),
        created_at_ms: now,
        updated_at_ms: now,
        permission_mode: athena::PermissionMode::Never,
        provider: "scripted".to_string(),
        model: "v1".to_string(),
        active_skills: vec![],
        sandbox_mode: athena::SandboxMode::WorkspaceWrite,
        network_access: athena::NetworkAccess::Denied,
    };
    let history = ConversationHistory::with_store("sess-plan", "SYS", Box::new(store));

    let (model, seen) = ScriptedPlanModel::new(vec![
        ModelOutput::with_tools(
            "",
            vec![ToolCall {
                id: "p1".into(),
                name: "update_plan".into(),
                args: json!({
                    "plan": [
                        { "step": "Done first part", "status": "completed" },
                        { "step": "Finish remaining work", "status": "pending" }
                    ]
                })
                .to_string(),
            }],
        ),
        ModelOutput::text("turn 1 done"),
        ModelOutput::text("turn 2 done"),
        ModelOutput::text("turn 3 after compact"),
    ]);

    let mut tools = ToolRegistry::new();
    let ps = SharedPlanState::default();
    register_plan_tool(&mut tools, Arc::clone(&ps));

    let mut agent = Agent::with_history(model, tools, AgentConfig::default(), history, Some(meta))
        .with_plan_state(ps);
    agent.prompt("Turn 1: create plan").unwrap();
    agent.prompt("Turn 2: follow up").unwrap();

    // Compact keeping 1 recent turn so Turn 1's PlanUpdate falls into `pre_slice`.
    let comp = agent
        .compact(CompactionRequest {
            keep_recent_turns: Some(1),
            focus: None,
            force: true,
        })
        .expect("compaction succeeds");
    assert!(comp.skipped_reason.is_none());

    agent.prompt("Turn 3: continue after compact").unwrap();
    {
        let calls = seen.lock().unwrap();
        let last_call = calls.last().unwrap();
        let sys_msg = &last_call[0].content;
        assert!(
            sys_msg.contains("<active_plan>") && sys_msg.contains("Finish remaining work"),
            "compacted system message must retain incomplete <active_plan>:\n{sys_msg}"
        );
    }

    // Reload from JsonlSessionStore -> plan_state must be restored cleanly.
    let store2 = JsonlSessionStore::for_workspace(&ws.root);
    let loaded_meta = store2.load_meta("sess-plan").unwrap();
    let history2 = ConversationHistory::with_store("sess-plan", "SYS", Box::new(store2));
    let (model2, _) = ScriptedPlanModel::new(vec![]);
    let mut tools2 = ToolRegistry::new();
    let ps2 = SharedPlanState::default();
    register_plan_tool(&mut tools2, Arc::clone(&ps2));
    let mut reloaded =
        Agent::with_history(model2, tools2, AgentConfig::default(), history2, loaded_meta)
            .with_plan_state(ps2);
    let restored = reloaded.plan_snapshot();
    assert_eq!(restored.items.len(), 2);
    assert_eq!(restored.items[1].content, "Finish remaining work");
    assert_eq!(restored.items[1].status, PlanItemStatus::Pending);

    // Reset clears both active plan state and restored snapshot.
    reloaded.reset();
    assert!(reloaded.plan_snapshot().items.is_empty());
}

#[test]
fn apply_todo_command_handles_crud_and_projects_user_edits() {
    let (model, seen) = ScriptedPlanModel::new(vec![ModelOutput::text("noted")]);
    let mut agent = Agent::new(model, ToolRegistry::new(), AgentConfig::default());

    let (msg, mutated, snap) = agent.apply_todo_command("add Audit error paths").unwrap();
    assert!(mutated);
    assert_eq!(snap.items.len(), 1);
    assert!(msg.contains("Audit error paths"));

    let (_, _, snap) = agent.apply_todo_command("add Write regression test").unwrap();
    assert_eq!(snap.items.len(), 2);

    let (_, _, snap) = agent.apply_todo_command("start 1").unwrap();
    assert_eq!(snap.items[0].status, PlanItemStatus::InProgress);

    let (_, _, snap) = agent.apply_todo_command("done 1").unwrap();
    assert_eq!(snap.items[0].status, PlanItemStatus::Completed);

    let (_, _, snap) = agent.apply_todo_command("toggle 2").unwrap();
    assert_eq!(snap.items[1].status, PlanItemStatus::InProgress);

    let (_, _, snap) = agent.apply_todo_command("cancel 2").unwrap();
    assert_eq!(snap.items[1].status, PlanItemStatus::Cancelled);

    let (_, _, snap) = agent.apply_todo_command("rm 1").unwrap();
    assert_eq!(snap.items.len(), 1);
    assert_eq!(snap.items[0].content, "Write regression test");

    // Next turn sees `[Todo/Plan updated by user]` in projected conversation context
    agent.prompt("Proceed with remaining todo").unwrap();
    let calls = seen.lock().unwrap();
    let msgs = &calls[0];
    assert!(
        msgs.iter()
            .any(|m| m.role == Role::User && m.content.contains("[Todo/Plan updated by user]")),
        "user manual todo updates must project to model: {msgs:?}"
    );

    let (_, mutated, snap) = agent.apply_todo_command("clear").unwrap();
    assert!(mutated);
    assert!(snap.items.is_empty());

    // Compact config compatibility check for PlanState plain output
    let empty_plain = PlanState::default().format_plain();
    assert!(empty_plain.contains("No active todo/plan"));
    let _ = CompactionConfig::default();
}

fn http_req(addr: SocketAddr, raw: &str) -> String {
    let mut s = TcpStream::connect(addr).unwrap();
    s.set_read_timeout(Some(Duration::from_secs(2))).unwrap();
    s.write_all(raw.as_bytes()).unwrap();
    s.flush().unwrap();
    let mut out = String::new();
    let _ = s.read_to_string(&mut out);
    out
}

fn read_sse_until(reader: &mut BufReader<TcpStream>, needle: &str) -> String {
    let start = Instant::now();
    let mut buf = String::new();
    loop {
        assert!(
            start.elapsed() < Duration::from_secs(5),
            "SSE timeout waiting for '{needle}'; buffer:\n{buf}"
        );
        let mut line = String::new();
        reader.read_line(&mut line).unwrap();
        buf.push_str(&line);
        if buf.contains(needle) && line == "\n" {
            break;
        }
    }
    buf
}

#[test]
fn web_server_todos_endpoints_and_sse_events_work_end_to_end() {
    let ws_dir = temp_dir("web_todos");
    let responses = Arc::new(Mutex::new(VecDeque::from(vec![
        ModelOutput::with_tools(
            "",
            vec![ToolCall {
                id: "p1".into(),
                name: "update_plan".into(),
                args: json!({
                    "explanation": "Server plan",
                    "plan": [{ "step": "Check endpoints", "status": "completed" }]
                })
                .to_string(),
            }],
        ),
        ModelOutput::text("Checked."),
    ])));

    let shared_responses = Arc::clone(&responses);
    let factory: AgentFactory<ScriptedPlanModel> = Box::new(move |ws: &Workspace| {
        let mut tools = ToolRegistry::new();
        register_workspace_tools(&mut tools, ws.clone());
        let ps = SharedPlanState::default();
        register_plan_tool(&mut tools, Arc::clone(&ps));
        Agent::new(
            ScriptedPlanModel {
                responses: Arc::clone(&shared_responses),
                saw_plan_prompt: Arc::new(Mutex::new(Vec::new())),
            },
            tools,
            AgentConfig::default(),
        )
        .with_plan_state(ps)
    });

    let server = WebServer::bind_workspace(&ws_dir, factory, "127.0.0.1:0").unwrap();
    let addr = server.local_addr();
    let token = server.auth_token().to_string();
    let shutdown = server.shutdown_handle();
    let thread_handle = thread::spawn(move || server.serve());

    // Open SSE stream for tab-1
    let mut sse = TcpStream::connect(addr).unwrap();
    sse.set_read_timeout(Some(Duration::from_secs(3))).unwrap();
    sse.write_all(
        format!("GET /events?session_id=sess-1&client_id=tab-1 HTTP/1.1\r\nHost: localhost\r\nX-Athena-Token: {token}\r\n\r\n")
            .as_bytes(),
    )
    .unwrap();
    sse.flush().unwrap();
    let mut reader = BufReader::new(sse);
    let _ready = read_sse_until(&mut reader, "event: session_ready");

    // 1. POST /todos via slash-like command `add Inspect API`
    let add_body = r#"{"session_id":"sess-1","client_id":"tab-1","command":"add Inspect API"}"#;
    let add_res = http_req(
        addr,
        &format!(
            "POST /todos HTTP/1.1\r\nHost: localhost\r\nX-Athena-Token: {token}\r\nContent-Type: application/json\r\nContent-Length: {}\r\n\r\n{add_body}",
            add_body.len()
        ),
    );
    assert!(add_res.starts_with("HTTP/1.1 200 OK"), "{add_res}");
    let ev1 = read_sse_until(&mut reader, "event: plan_updated");
    assert!(ev1.contains("Inspect API"), "ev1={ev1}");
    assert!(ev1.contains("\"from_tool\":false"), "ev1={ev1}");

    // 2. POST /todos replacing full items list
    let items: Vec<PlanItem> = vec![PlanItem {
        id: "1".into(),
        content: "Inspect API".into(),
        status: PlanItemStatus::Completed,
        note: None,
    }];
    let set_body = json!({
        "session_id": "sess-1",
        "client_id": "tab-1",
        "explanation": "Manual UI update",
        "items": items
    })
    .to_string();
    let set_res = http_req(
        addr,
        &format!(
            "POST /todos HTTP/1.1\r\nHost: localhost\r\nX-Athena-Token: {token}\r\nContent-Type: application/json\r\nContent-Length: {}\r\n\r\n{set_body}",
            set_body.len()
        ),
    );
    assert!(set_res.starts_with("HTTP/1.1 200 OK"), "{set_res}");
    let ev2 = read_sse_until(&mut reader, "Manual UI update");
    assert!(ev2.contains("\"completed\""), "ev2={ev2}");

    // 3. Another client without lock gets 423 Locked on POST /todos
    let intruder_body = r#"{"session_id":"sess-1","client_id":"tab-2","command":"clear"}"#;
    let locked_res = http_req(
        addr,
        &format!(
            "POST /todos HTTP/1.1\r\nHost: localhost\r\nX-Athena-Token: {token}\r\nContent-Type: application/json\r\nContent-Length: {}\r\n\r\n{intruder_body}",
            intruder_body.len()
        ),
    );
    assert!(locked_res.starts_with("HTTP/1.1 423 Locked"), "{locked_res}");

    // 4. Prompt running `update_plan` emits live SSE `plan_updated` with `from_tool: true`
    let prompt_body = r#"{"session_id":"sess-1","client_id":"tab-1","input":"Run plan update"}"#;
    let prompt_res = http_req(
        addr,
        &format!(
            "POST /prompt HTTP/1.1\r\nHost: localhost\r\nX-Athena-Token: {token}\r\nContent-Type: application/json\r\nContent-Length: {}\r\n\r\n{prompt_body}",
            prompt_body.len()
        ),
    );
    assert!(prompt_res.starts_with("HTTP/1.1 200 OK"), "{prompt_res}");
    let ev3 = read_sse_until(&mut reader, "event: turn_completed");
    assert!(ev3.contains("event: plan_updated"), "ev3={ev3}");
    assert!(ev3.contains("Check endpoints"), "ev3={ev3}");
    assert!(ev3.contains("\"from_tool\":true"), "ev3={ev3}");

    // 5. GET /history includes persisted `plan_update` entry for reload
    let hist_res = http_req(
        addr,
        &format!(
            "GET /history?session_id=sess-1&client_id=tab-1 HTTP/1.1\r\nHost: localhost\r\nX-Athena-Token: {token}\r\n\r\n"
        ),
    );
    assert!(hist_res.starts_with("HTTP/1.1 200 OK"), "{hist_res}");
    let hist_sse = read_sse_until(&mut reader, "event: history_snapshot");
    assert!(hist_sse.contains("\"kind\":\"plan_update\""), "hist={hist_sse}");

    shutdown.shutdown();
    drop(reader);
    thread_handle.join().unwrap().unwrap();
}
