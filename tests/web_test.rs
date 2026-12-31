use std::cell::RefCell;
use std::collections::VecDeque;
use std::fs;
use std::io::{BufRead, BufReader, Read, Write};
use std::net::{SocketAddr, TcpStream};
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use athena::{
    Agent, AgentConfig, AgentFactory, FnTool, Message, Model, ModelOutput, ProviderRegistry, Role,
    SwitchableModel, ToolCall, ToolRegistry, ToolSpec, WebServer, Workspace,
    register_workspace_tools,
};

struct ScriptedWebModel {
    responses: Arc<Mutex<VecDeque<Result<ModelOutput, String>>>>,
}

impl Model for ScriptedWebModel {
    fn generate(
        &mut self,
        messages: &[Message],
        _tools: &[ToolSpec],
    ) -> Result<ModelOutput, String> {
        if let Some(last) = messages.last()
            && last.role == Role::Tool
        {
            return Ok(ModelOutput::text(format!("tool: {}", last.content)));
        }
        self.responses
            .lock()
            .unwrap()
            .pop_front()
            .unwrap_or_else(|| Err("no scripted response left".to_string()))
    }
}

fn temp_dir(prefix: &str) -> PathBuf {
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    let dir = std::env::temp_dir().join(format!("{prefix}_{}_{}", std::process::id(), nanos));
    fs::create_dir_all(&dir).unwrap();
    dir
}

thread_local! {
    static TEST_AUTH_TOKEN: RefCell<String> = const { RefCell::new(String::new()) };
}

fn current_token() -> String {
    TEST_AUTH_TOKEN.with(|t| t.borrow().clone())
}

fn http_request(addr: SocketAddr, raw_req: &str) -> String {
    let mut stream = TcpStream::connect(addr).expect("connect to web server");
    stream
        .set_read_timeout(Some(Duration::from_secs(2)))
        .unwrap();
    stream.write_all(raw_req.as_bytes()).unwrap();
    stream.flush().unwrap();

    let mut response = String::new();
    let _ = stream.read_to_string(&mut response);
    response
}

fn auth_get(addr: SocketAddr, path: &str) -> String {
    let token = current_token();
    let req = format!("GET {path} HTTP/1.1\r\nHost: localhost\r\nX-Athena-Token: {token}\r\n\r\n");
    http_request(addr, &req)
}

fn json_post(addr: SocketAddr, path: &str, body: &str) -> String {
    let token = current_token();
    let req = format!(
        "POST {path} HTTP/1.1\r\nHost: localhost\r\nX-Athena-Token: {token}\r\nContent-Type: application/json\r\nContent-Length: {}\r\n\r\n{body}",
        body.len()
    );
    http_request(addr, &req)
}

fn read_sse_until(reader: &mut BufReader<TcpStream>, needle: &str) -> String {
    let start = std::time::Instant::now();
    let mut buf = String::new();
    loop {
        assert!(
            start.elapsed() < Duration::from_secs(5),
            "timed out waiting for SSE '{needle}'; buffer:\n{buf}"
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

fn extract_json_field(s: &str, field: &str) -> Option<String> {
    let pat = format!("\"{field}\":\"");
    let start = s.find(&pat)? + pat.len();
    let end = s[start..].find('"')?;
    Some(s[start..start + end].to_string())
}

#[test]
fn serves_assets_enforces_locks_and_handles_out_of_band_approvals() {
    let ws_dir = temp_dir("athena_web");
    let responses = Arc::new(Mutex::new(VecDeque::from(vec![
        // Prompt 1 (under when_necessary): read-only echo -> runs without approval
        Ok(ModelOutput::with_tools(
            "",
            vec![ToolCall {
                id: "call_w1".into(),
                name: "echo".into(),
                args: "hello web".into(),
            }],
        )),
        // Prompt 2 (under when_necessary): sensitive write_file -> pauses for approval
        Ok(ModelOutput::with_tools(
            "",
            vec![ToolCall {
                id: "call_w2".into(),
                name: "write_file".into(),
                args: "out.txt\napproved content".into(),
            }],
        )),
        // Prompt 3 (after switching to always): read-only echo -> pauses for approval, then denied
        Ok(ModelOutput::with_tools(
            "",
            vec![ToolCall {
                id: "call_w3".into(),
                name: "echo".into(),
                args: "blocked".into(),
            }],
        )),
    ])));

    let shared_responses = Arc::clone(&responses);
    let factory: AgentFactory<ScriptedWebModel> = Box::new(move |ws: &Workspace| {
        let sk =
            athena::SkillRegistry::with_roots(vec![ws.root.join(".athena/skills")], Vec::new());
        let mut tools = ToolRegistry::new();
        register_workspace_tools(&mut tools, ws.clone());
        tools.register(FnTool::new("echo", "Echo input", |args| {
            Ok(args.to_string())
        }));
        Agent::new(
            ScriptedWebModel {
                responses: Arc::clone(&shared_responses),
            },
            tools,
            AgentConfig::default(),
        )
        .with_skills(sk)
    });

    let server =
        WebServer::bind_workspace(&ws_dir, factory, "127.0.0.1:0").expect("bind ephemeral port");
    let addr = server.local_addr();
    let token = server.auth_token().to_string();
    TEST_AUTH_TOKEN.with(|t| *t.borrow_mut() = token.clone());
    let shutdown = server.shutdown_handle();
    let server_thread = thread::spawn(move || server.serve());

    // 1. Static assets & /state.
    let html_res = http_request(addr, "GET / HTTP/1.1\r\nHost: localhost\r\n\r\n");
    assert!(html_res.starts_with("HTTP/1.1 200 OK"));
    assert!(html_res.contains("<title>Athena"));
    assert!(html_res.contains("Set-Cookie: athena_token="));

    let js_res = http_request(addr, "GET /app.js HTTP/1.1\r\nHost: localhost\r\n\r\n");
    assert!(js_res.starts_with("HTTP/1.1 200 OK"));
    assert!(js_res.contains("EventSource"));

    let state_res = auth_get(addr, "/state");
    assert!(state_res.starts_with("HTTP/1.1 200 OK"));
    assert!(state_res.contains("\"permission_mode\":\"when_necessary\""));

    // 2. Tab 1 opens SSE on sess-1 and acquires exclusive lock.
    let mut sse_tab1 = TcpStream::connect(addr).expect("connect SSE tab 1");
    sse_tab1
        .set_read_timeout(Some(Duration::from_secs(3)))
        .unwrap();
    sse_tab1
        .write_all(
            format!(
                "GET /events?session_id=sess-1&client_id=tab-1 HTTP/1.1\r\nHost: localhost\r\nX-Athena-Token: {token}\r\n\r\n"
            )
            .as_bytes(),
        )
        .unwrap();
    sse_tab1.flush().unwrap();

    let mut reader1 = BufReader::new(sse_tab1);
    let buf1 = read_sse_until(&mut reader1, "\"type\":\"state_snapshot\"");
    assert!(buf1.contains("event: session_ready"));

    // 3. Tab 2 gets locked out on sess-1 (SSE + /prompt + /permissions).
    let mut sse_tab2 = TcpStream::connect(addr).expect("connect SSE tab 2");
    sse_tab2
        .set_read_timeout(Some(Duration::from_secs(3)))
        .unwrap();
    sse_tab2
        .write_all(
            format!(
                "GET /events?session_id=sess-1&client_id=tab-2 HTTP/1.1\r\nHost: localhost\r\nX-Athena-Token: {token}\r\n\r\n"
            )
            .as_bytes(),
        )
        .unwrap();
    sse_tab2.flush().unwrap();

    let mut reader2 = BufReader::new(sse_tab2);
    let buf2 = read_sse_until(&mut reader2, "\"type\":\"session_locked\"");
    assert!(buf2.contains("\"locked_by\":\"tab-1\""));
    let buf2_state = read_sse_until(&mut reader2, "\"type\":\"state_snapshot\"");
    assert!(buf2_state.contains("\"observer_count\":1"));
    let tab1_presence = read_sse_until(&mut reader1, "\"observer_count\":1");
    assert!(tab1_presence.contains("\"observer_count\":1"));

    let locked_perm = json_post(
        addr,
        "/permissions",
        r#"{"session_id":"sess-1","client_id":"tab-2","mode":"never"}"#,
    );
    assert!(locked_perm.starts_with("HTTP/1.1 423 Locked"));

    // 4. Read-only tool under when_necessary runs without approval.
    let ok_res = json_post(
        addr,
        "/prompt",
        r#"{"session_id":"sess-1","client_id":"tab-1","input":"echo"}"#,
    );
    assert!(ok_res.starts_with("HTTP/1.1 200 OK"));
    let prompt1_events = read_sse_until(&mut reader1, "\"type\":\"turn_completed\"");
    assert!(!prompt1_events.contains("approval_required"));
    assert!(prompt1_events.contains("\"reply\":\"tool: hello web\""));

    // 5. Sensitive write_file under when_necessary pauses for approval, then runs when allowed.
    let write_res = json_post(
        addr,
        "/prompt",
        r#"{"session_id":"sess-1","client_id":"tab-1","input":"write"}"#,
    );
    assert!(write_res.starts_with("HTTP/1.1 200 OK"));
    let appr_ev = read_sse_until(&mut reader1, "\"type\":\"approval_required\"");
    let approval_id = extract_json_field(&appr_ev, "approval_id").expect("approval_id");

    // Tab 2 cannot approve Tab 1's request.
    let locked_appr = json_post(
        addr,
        "/approvals",
        &format!(
            r#"{{"session_id":"sess-1","client_id":"tab-2","approval_id":"{approval_id}","decision":"allow"}}"#
        ),
    );
    assert!(locked_appr.starts_with("HTTP/1.1 423 Locked"));

    // Tab 1 approves -> write_file executes and turn completes.
    let allow_res = json_post(
        addr,
        "/approvals",
        &format!(
            r#"{{"session_id":"sess-1","client_id":"tab-1","approval_id":"{approval_id}","decision":"allow"}}"#
        ),
    );
    assert!(allow_res.starts_with("HTTP/1.1 200 OK"));
    let write_done = read_sse_until(&mut reader1, "\"type\":\"turn_completed\"");
    assert!(write_done.contains("event: approval_resolved"));
    assert!(write_done.contains("\"decision\":\"allow\""));
    assert_eq!(
        fs::read_to_string(ws_dir.join("out.txt")).unwrap(),
        "approved content"
    );

    // 6. Switch to `always`, prompt read-only echo, deny it.
    let set_always = json_post(
        addr,
        "/permissions",
        r#"{"session_id":"sess-1","client_id":"tab-1","mode":"always"}"#,
    );
    assert!(set_always.starts_with("HTTP/1.1 200 OK"));

    let _ = json_post(
        addr,
        "/prompt",
        r#"{"session_id":"sess-1","client_id":"tab-1","input":"echo"}"#,
    );
    let appr_ev2 = read_sse_until(&mut reader1, "\"type\":\"approval_required\"");
    let approval_id2 = extract_json_field(&appr_ev2, "approval_id").expect("approval_id 2");

    let deny_res = json_post(
        addr,
        "/approvals",
        &format!(
            r#"{{"session_id":"sess-1","client_id":"tab-1","approval_id":"{approval_id2}","decision":"deny"}}"#
        ),
    );
    assert!(deny_res.starts_with("HTTP/1.1 200 OK"));
    let deny_done = read_sse_until(&mut reader1, "\"type\":\"turn_completed\"");
    assert!(deny_done.contains("permission denied by user"));

    // 7. Tab 2 explicitly takes over sess-1 from Tab 1.
    let takeover_res = json_post(
        addr,
        "/sessions/takeover",
        r#"{"session_id":"sess-1","client_id":"tab-2"}"#,
    );
    assert!(takeover_res.starts_with("HTTP/1.1 200 OK"));
    assert!(takeover_res.contains("\"locked_by\":\"tab-2\""));

    let tab2_ready = read_sse_until(&mut reader2, "\"type\":\"session_ready\"");
    assert!(tab2_ready.contains("event: session_ready"));
    let tab1_locked = read_sse_until(&mut reader1, "\"type\":\"session_locked\"");
    assert!(tab1_locked.contains("\"locked_by\":\"tab-2\""));

    let locked_tab1_prompt = json_post(
        addr,
        "/prompt",
        r#"{"session_id":"sess-1","client_id":"tab-1","input":"echo"}"#,
    );
    assert!(locked_tab1_prompt.starts_with("HTTP/1.1 423 Locked"));
    assert!(locked_tab1_prompt.contains("\"locked_by\":\"tab-2\""));

    // 8. Tab 2 releases sess-1, Tab 1 can now re-attach.
    let rel_res = json_post(
        addr,
        "/sessions/release",
        r#"{"session_id":"sess-1","client_id":"tab-2"}"#,
    );
    assert!(rel_res.contains("\"released\":true"));

    let attach_s1 = json_post(
        addr,
        "/sessions/attach",
        r#"{"session_id":"sess-1","client_id":"tab-1"}"#,
    );
    assert!(attach_s1.starts_with("HTTP/1.1 200 OK"));

    // 9. Create a second session, reject deletion from non-owner when locked, then delete cleanly.
    let create_s2 = json_post(
        addr,
        "/sessions",
        r#"{"workspace_id":"ws-1","title":"Disposable"}"#,
    );
    assert!(create_s2.starts_with("HTTP/1.1 200 OK"));
    let s2_id = extract_json_field(&create_s2, "id").expect("created s2 id");

    let attach_s2 = json_post(
        addr,
        "/sessions/attach",
        &format!(r#"{{"session_id":"{s2_id}","client_id":"tab-1"}}"#),
    );
    assert!(attach_s2.starts_with("HTTP/1.1 200 OK"));

    let del_locked = json_post(
        addr,
        "/sessions/delete",
        &format!(r#"{{"session_id":"{s2_id}","client_id":"tab-2"}}"#),
    );
    assert!(del_locked.starts_with("HTTP/1.1 423 Locked"));

    let del_ok = json_post(
        addr,
        "/sessions/delete",
        &format!(r#"{{"session_id":"{s2_id}","client_id":"tab-1"}}"#),
    );
    assert!(del_ok.starts_with("HTTP/1.1 200 OK"));
    assert!(del_ok.contains(&format!(r#""deleted":"{s2_id}""#)));

    let state_after_del = auth_get(addr, "/state");
    assert!(!state_after_del.contains(&s2_id));

    // 10. Thread manager endpoints: GET /threads, POST /sessions/interrupt, POST /sessions/restart, POST /threads/park.
    let threads_res = auth_get(addr, "/threads");
    assert!(threads_res.starts_with("HTTP/1.1 200 OK"));
    assert!(threads_res.contains("\"name\":\"athena-sess-1\""));
    assert!(threads_res.contains("\"kind\":\"session\""));

    let int_res = json_post(
        addr,
        "/sessions/interrupt",
        r#"{"session_id":"sess-1","client_id":"tab-1"}"#,
    );
    assert!(int_res.starts_with("HTTP/1.1 200 OK"));
    assert!(int_res.contains("\"interrupted\":true"));

    let restart_res = json_post(
        addr,
        "/sessions/restart",
        r#"{"session_id":"sess-1","client_id":"tab-1"}"#,
    );
    assert!(restart_res.starts_with("HTTP/1.1 200 OK"));
    assert!(restart_res.contains("\"id\":\"sess-1\""));

    let park_locked = json_post(addr, "/threads/park", r#"{"session_id":"sess-1"}"#);
    assert!(park_locked.starts_with("HTTP/1.1 423 Locked"));

    // 11. Skills discovery, activation, and deactivation via HTTP.
    fs::create_dir_all(ws_dir.join(".athena/skills/git-tidy")).unwrap();
    fs::write(
        ws_dir.join(".athena/skills/git-tidy/SKILL.md"),
        "---\nname: git-tidy\ndescription: Clean commit helper\n---\nKeep diffs focused.",
    )
    .unwrap();

    let skills_res = auth_get(addr, "/skills?session_id=sess-1");
    assert!(skills_res.starts_with("HTTP/1.1 200 OK"));
    assert!(skills_res.contains("\"name\":\"git-tidy\""));

    let use_sk = json_post(
        addr,
        "/skills/use",
        r#"{"session_id":"sess-1","client_id":"tab-1","name":"git-tidy"}"#,
    );
    assert!(use_sk.starts_with("HTTP/1.1 200 OK"));
    let ev_use = read_sse_until(&mut reader1, "\"type\":\"skill_activated\"");
    assert!(ev_use.contains("\"git-tidy\""));

    let drop_sk = json_post(
        addr,
        "/skills/drop",
        r#"{"session_id":"sess-1","client_id":"tab-1","name":"git-tidy"}"#,
    );
    assert!(drop_sk.starts_with("HTTP/1.1 200 OK"));
    let ev_drop = read_sse_until(&mut reader1, "\"type\":\"skill_deactivated\"");
    assert!(ev_drop.contains("\"active_skills\":[]"));

    // 12. Sandbox policy update via POST /sandbox -> SSE sandbox_changed + /state reflects change.
    let sb_res = json_post(
        addr,
        "/sandbox",
        r#"{"session_id":"sess-1","client_id":"tab-1","mode":"read_only","network":"localhost"}"#,
    );
    assert!(sb_res.starts_with("HTTP/1.1 200 OK"));
    let ev_sb = read_sse_until(&mut reader1, "\"type\":\"sandbox_changed\"");
    assert!(ev_sb.contains("\"mode\":\"read_only\""));
    assert!(ev_sb.contains("\"network\":\"localhost\""));

    let state_after_sb = auth_get(addr, "/state");
    assert!(state_after_sb.contains("\"sandbox_mode\":\"read_only\""));
    assert!(state_after_sb.contains("\"network_access\":\"localhost\""));

    // 13. Manual compaction via POST /sessions/compact -> emits compaction events and records entry in /history.
    let compact_res = json_post(
        addr,
        "/sessions/compact",
        r#"{"session_id":"sess-1","client_id":"tab-1","keep_recent_turns":1,"focus":"keep approved writes"}"#,
    );
    assert!(compact_res.starts_with("HTTP/1.1 200 OK"));
    let ev_comp_start = read_sse_until(&mut reader1, "\"type\":\"compaction_started\"");
    assert!(ev_comp_start.contains("\"manual\":true"));
    let ev_comp_done = read_sse_until(&mut reader1, "\"type\":\"compaction_completed\"");
    assert!(ev_comp_done.contains("\"kept_turns\":1"));
    assert!(ev_comp_done.contains("\"skipped_reason\":null"));

    let hist_res = auth_get(addr, "/history?session_id=sess-1&client_id=tab-1");
    assert!(hist_res.starts_with("HTTP/1.1 200 OK"));
    let ev_hist = read_sse_until(&mut reader1, "\"type\":\"history_snapshot\"");
    assert!(ev_hist.contains("\"kind\":\"compaction\""));

    shutdown.shutdown();
    let _ = server_thread.join();
    let _ = fs::remove_dir_all(&ws_dir);
}

#[test]
fn web_server_enforces_auth_host_origin_and_content_type() {
    let ws_dir = temp_dir("athena_web_sec");
    let factory: AgentFactory<ScriptedWebModel> = Box::new(|_ws: &Workspace| {
        Agent::new(
            ScriptedWebModel {
                responses: Arc::new(Mutex::new(VecDeque::new())),
            },
            ToolRegistry::new(),
            AgentConfig::default(),
        )
    });

    let server =
        WebServer::bind_workspace(&ws_dir, factory, "127.0.0.1:0").expect("bind ephemeral port");
    let addr = server.local_addr();
    let token = server.auth_token().to_string();
    let shutdown = server.shutdown_handle();
    let server_thread = thread::spawn(move || server.serve());

    // 1. DNS rebinding host is rejected with 403 even on GET /.
    let bad_host = http_request(addr, "GET / HTTP/1.1\r\nHost: evil.com\r\n\r\n");
    assert!(bad_host.starts_with("HTTP/1.1 403 Forbidden"));

    // 2. Unauthenticated API call is rejected with 401.
    let no_auth = http_request(addr, "GET /state HTTP/1.1\r\nHost: localhost\r\n\r\n");
    assert!(no_auth.starts_with("HTTP/1.1 401 Unauthorized"));

    // 3. SameSite=Strict cookie from GET / authorizes /state.
    let index = http_request(addr, "GET / HTTP/1.1\r\nHost: localhost\r\n\r\n");
    assert!(index.contains(&format!(
        "Set-Cookie: athena_token={token}; HttpOnly; SameSite=Strict; Path=/"
    )));
    let cookie_auth = http_request(
        addr,
        &format!("GET /state HTTP/1.1\r\nHost: localhost\r\nCookie: athena_token={token}\r\n\r\n"),
    );
    assert!(cookie_auth.starts_with("HTTP/1.1 200 OK"));

    // 4. Cross-origin Origin header is rejected with 403.
    let body = r#"{"session_id":"sess-1","client_id":"evil","input":"hi"}"#;
    let bad_origin = http_request(
        addr,
        &format!(
            "POST /prompt HTTP/1.1\r\nHost: localhost\r\nOrigin: https://evil.com\r\nX-Athena-Token: {token}\r\nContent-Type: application/json\r\nContent-Length: {}\r\n\r\n{body}",
            body.len()
        ),
    );
    assert!(bad_origin.starts_with("HTTP/1.1 403 Forbidden"));

    // 5. Sec-Fetch-Site: cross-site is rejected with 403.
    let cross_site = http_request(
        addr,
        &format!(
            "POST /prompt HTTP/1.1\r\nHost: localhost\r\nSec-Fetch-Site: cross-site\r\nX-Athena-Token: {token}\r\nContent-Type: application/json\r\nContent-Length: {}\r\n\r\n{body}",
            body.len()
        ),
    );
    assert!(cross_site.starts_with("HTTP/1.1 403 Forbidden"));

    // 6. CORS simple request with text/plain is rejected with 415.
    let text_plain = http_request(
        addr,
        &format!(
            "POST /prompt HTTP/1.1\r\nHost: localhost\r\nX-Athena-Token: {token}\r\nContent-Type: text/plain\r\nContent-Length: {}\r\n\r\n{body}",
            body.len()
        ),
    );
    assert!(text_plain.starts_with("HTTP/1.1 415 Unsupported Media Type"));

    shutdown.shutdown();
    let _ = server_thread.join();
    let _ = fs::remove_dir_all(&ws_dir);
}

#[test]
fn web_server_rejects_malformed_http_framing() {
    let ws_dir = temp_dir("athena_web_framing");
    let factory: AgentFactory<ScriptedWebModel> = Box::new(|_ws: &Workspace| {
        Agent::new(
            ScriptedWebModel {
                responses: Arc::new(Mutex::new(VecDeque::new())),
            },
            ToolRegistry::new(),
            AgentConfig::default(),
        )
    });

    let server =
        WebServer::bind_workspace(&ws_dir, factory, "127.0.0.1:0").expect("bind ephemeral port");
    let addr = server.local_addr();
    let token = server.auth_token().to_string();
    let shutdown = server.shutdown_handle();
    let server_thread = thread::spawn(move || server.serve());

    // 1. Invalid Content-Length -> 400 Bad Request.
    let bad_cl = http_request(
        addr,
        &format!(
            "POST /prompt HTTP/1.1\r\nHost: localhost\r\nX-Athena-Token: {token}\r\nContent-Type: application/json\r\nContent-Length: abc\r\n\r\n{{}}"
        ),
    );
    assert!(
        bad_cl.starts_with("HTTP/1.1 400 Bad Request"),
        "got: {bad_cl}"
    );

    // 2. Transfer-Encoding: chunked -> 501 Not Implemented.
    let chunked = http_request(
        addr,
        &format!(
            "POST /prompt HTTP/1.1\r\nHost: localhost\r\nX-Athena-Token: {token}\r\nContent-Type: application/json\r\nTransfer-Encoding: chunked\r\n\r\n0\r\n\r\n"
        ),
    );
    assert!(
        chunked.starts_with("HTTP/1.1 501 Not Implemented"),
        "got: {chunked}"
    );

    // 3. Premature EOF before Content-Length -> 400 Bad Request (when half-closed via shutdown(Write)).
    let mut stream = TcpStream::connect(addr).unwrap();
    stream
        .set_read_timeout(Some(Duration::from_secs(2)))
        .unwrap();
    let req = format!(
        "POST /prompt HTTP/1.1\r\nHost: localhost\r\nX-Athena-Token: {token}\r\nContent-Type: application/json\r\nContent-Length: 100\r\n\r\n{{\"input\":\"cut"
    );
    stream.write_all(req.as_bytes()).unwrap();
    stream.flush().unwrap();
    let _ = stream.shutdown(std::net::Shutdown::Write);
    let mut resp = String::new();
    let _ = stream.read_to_string(&mut resp);
    assert!(resp.starts_with("HTTP/1.1 400 Bad Request"), "got: {resp}");

    shutdown.shutdown();
    let _ = server_thread.join();
    let _ = fs::remove_dir_all(&ws_dir);
}

#[test]
fn web_server_crud_for_custom_providers_masks_secrets_and_switches_live() {
    let ws_dir = temp_dir("athena_web_prov_ws");
    let prov_dir = temp_dir("athena_web_prov_cfg");
    let prov_dir_for_factory = prov_dir.clone();

    let registry = Arc::new(ProviderRegistry {
        ollama_host: "http://127.0.0.1:1".into(),
        preferred_provider: Some("demo".into()),
        ..ProviderRegistry::default()
    });
    let factory: AgentFactory<SwitchableModel> = Box::new(move |_ws: &Workspace| {
        Agent::new(
            SwitchableModel::from_registry_with_dir(
                Arc::clone(&registry),
                prov_dir_for_factory.clone(),
            ),
            ToolRegistry::new(),
            AgentConfig::default(),
        )
    });

    let server = WebServer::bind_workspace_with_providers_dir(
        &ws_dir,
        factory,
        "127.0.0.1:0",
        Some(prov_dir.clone()),
    )
    .expect("bind ephemeral port");
    let addr = server.local_addr();
    let token = server.auth_token().to_string();
    TEST_AUTH_TOKEN.with(|t| *t.borrow_mut() = token);
    let shutdown = server.shutdown_handle();
    let server_thread = thread::spawn(move || server.serve());

    // 1. Add a custom OpenAI-compatible API provider.
    let add_resp = json_post(
        addr,
        "/providers",
        r#"{"id":"openrouter","name":"OpenRouter","protocol":"chat_completions","base_url":"https://openrouter.ai/api/v1","api_key":"sk-or-secret-9999","default_model":"anthropic/claude-sonnet-4","context_window":200000}"#,
    );
    assert!(add_resp.starts_with("HTTP/1.1 200 OK"), "got: {add_resp}");
    assert!(
        !add_resp.contains("sk-or-secret-9999"),
        "raw API key must never leak in HTTP response: {add_resp}"
    );
    assert!(add_resp.contains("sk-or-...9999"), "expected masked key_hint: {add_resp}");

    // 2. GET /providers lists openrouter as ready and keeps raw secret hidden.
    let list_resp = auth_get(addr, "/providers");
    assert!(list_resp.starts_with("HTTP/1.1 200 OK"));
    assert!(list_resp.contains("\"id\":\"openrouter\""));
    assert!(!list_resp.contains("sk-or-secret-9999"));

    // 3. Switch live session onto custom provider via POST /model.
    let switch_resp = json_post(
        addr,
        "/model",
        r#"{"session_id":"sess-1","client_id":"prov-client","provider":"openrouter","model":"anthropic/claude-sonnet-4"}"#,
    );
    assert!(
        switch_resp.starts_with("HTTP/1.1 200 OK"),
        "got: {switch_resp}"
    );

    // Release lock cleanly before shutdown.
    let _ = json_post(
        addr,
        "/sessions/release",
        r#"{"session_id":"sess-1","client_id":"prov-client"}"#,
    );

    // 4. Connection test with unreachable loopback returns structured 400 error JSON.
    let test_resp = json_post(
        addr,
        "/providers/test",
        r#"{"id":"local-vllm","protocol":"chat_completions","base_url":"http://127.0.0.1:1/v1"}"#,
    );
    assert!(
        test_resp.starts_with("HTTP/1.1 400 Bad Request"),
        "got: {test_resp}"
    );
    assert!(test_resp.contains("\"ok\":false"));

    // 5. Delete custom provider and confirm removal.
    let del_resp = json_post(addr, "/providers/delete", r#"{"id":"openrouter"}"#);
    assert!(del_resp.starts_with("HTTP/1.1 200 OK"), "got: {del_resp}");
    assert!(del_resp.contains("\"removed\":true"));

    let after_resp = auth_get(addr, "/providers");
    assert!(!after_resp.contains("\"id\":\"openrouter\""));

    shutdown.shutdown();
    let _ = server_thread.join();
    let _ = fs::remove_dir_all(&ws_dir);
    let _ = fs::remove_dir_all(&prov_dir);
}
