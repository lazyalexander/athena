use std::collections::VecDeque;
use std::fs;
use std::io::{BufRead, BufReader, Read, Write};
use std::net::{SocketAddr, TcpStream};
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use athena::{
    Agent, AgentConfig, AgentFactory, FnTool, Message, Model, ModelOutput, ToolCall, ToolRegistry,
    ToolSpec, WebServer, Workspace, register_workspace_tools,
};

struct ScriptedWebModel {
    responses: Arc<Mutex<VecDeque<Result<ModelOutput, String>>>>,
}

impl Model for ScriptedWebModel {
    fn generate(
        &mut self,
        _messages: &[Message],
        _tools: &[ToolSpec],
    ) -> Result<ModelOutput, String> {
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

fn json_post(addr: SocketAddr, path: &str, body: &str) -> String {
    let req = format!(
        "POST {path} HTTP/1.1\r\nHost: localhost\r\nContent-Type: application/json\r\nContent-Length: {}\r\n\r\n{body}",
        body.len()
    );
    http_request(addr, &req)
}

#[test]
fn serves_assets_and_enforces_single_client_lock_across_tabs() {
    let ws_dir = temp_dir("athena_web");
    let responses = Arc::new(Mutex::new(VecDeque::from(vec![
        Ok(ModelOutput::with_tools(
            "",
            vec![ToolCall {
                id: "call_w1".into(),
                name: "echo".into(),
                args: "hello web".into(),
            }],
        )),
        Ok(ModelOutput::text("final: hello web")),
    ])));

    let shared_responses = Arc::clone(&responses);
    let factory: AgentFactory<ScriptedWebModel> = Box::new(move |ws: &Workspace| {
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
    });

    let server =
        WebServer::bind_workspace(&ws_dir, factory, "127.0.0.1:0").expect("bind ephemeral port");
    let addr = server.local_addr();
    let shutdown = server.shutdown_handle();
    let server_thread = thread::spawn(move || server.serve());

    // 1. Static assets & /state.
    let html_res = http_request(addr, "GET / HTTP/1.1\r\nHost: localhost\r\n\r\n");
    assert!(html_res.starts_with("HTTP/1.1 200 OK"));
    assert!(html_res.contains("<title>Athena"));

    let js_res = http_request(addr, "GET /app.js HTTP/1.1\r\nHost: localhost\r\n\r\n");
    assert!(js_res.starts_with("HTTP/1.1 200 OK"));
    assert!(js_res.contains("EventSource"));

    let state_res = http_request(addr, "GET /state HTTP/1.1\r\nHost: localhost\r\n\r\n");
    assert!(state_res.starts_with("HTTP/1.1 200 OK"));
    assert!(state_res.contains("\"sess-1\""));

    // 2. Tab 1 opens SSE on sess-1 and acquires exclusive lock.
    let mut sse_tab1 = TcpStream::connect(addr).expect("connect SSE tab 1");
    sse_tab1
        .set_read_timeout(Some(Duration::from_secs(3)))
        .unwrap();
    sse_tab1
        .write_all(
            b"GET /events?session_id=sess-1&client_id=tab-1 HTTP/1.1\r\nHost: localhost\r\n\r\n",
        )
        .unwrap();
    sse_tab1.flush().unwrap();

    let mut reader1 = BufReader::new(sse_tab1);
    let mut buf1 = String::new();
    loop {
        let mut line = String::new();
        reader1.read_line(&mut line).unwrap();
        buf1.push_str(&line);
        if buf1.contains("\"type\":\"state_snapshot\"") && line == "\n" {
            break;
        }
    }
    assert!(buf1.contains("event: session_ready"));

    // 3. Tab 2 tries to open SSE on sess-1 -> receives session_locked, and POST /prompt returns 423.
    let mut sse_tab2 = TcpStream::connect(addr).expect("connect SSE tab 2");
    sse_tab2
        .set_read_timeout(Some(Duration::from_secs(3)))
        .unwrap();
    sse_tab2
        .write_all(
            b"GET /events?session_id=sess-1&client_id=tab-2 HTTP/1.1\r\nHost: localhost\r\n\r\n",
        )
        .unwrap();
    sse_tab2.flush().unwrap();

    let mut reader2 = BufReader::new(sse_tab2);
    let mut buf2 = String::new();
    loop {
        let mut line = String::new();
        reader2.read_line(&mut line).unwrap();
        buf2.push_str(&line);
        if buf2.contains("\"type\":\"session_locked\"") && line == "\n" {
            break;
        }
    }
    assert!(buf2.contains("\"locked_by\":\"tab-1\""));

    let locked_prompt = json_post(
        addr,
        "/prompt",
        r#"{"session_id":"sess-1","client_id":"tab-2","input":"hi"}"#,
    );
    assert!(locked_prompt.starts_with("HTTP/1.1 423 Locked"));

    // 4. Tab 1 sends a valid prompt on sess-1 and receives streamed events.
    let ok_res = json_post(
        addr,
        "/prompt",
        r#"{"session_id":"sess-1","client_id":"tab-1","input":"echo \"hello\""}"#,
    );
    assert!(ok_res.starts_with("HTTP/1.1 200 OK"));

    let mut prompt_events = String::new();
    loop {
        let mut line = String::new();
        reader1.read_line(&mut line).unwrap();
        prompt_events.push_str(&line);
        if prompt_events.contains("\"type\":\"turn_completed\"") && line == "\n" {
            break;
        }
    }
    assert!(prompt_events.contains("event: tool_started"));
    assert!(prompt_events.contains("\"reply\":\"final: hello web\""));

    // 5. Tab 2 creates a new session (sess-2) and attaches cleanly.
    let new_sess_res = json_post(addr, "/sessions", r#"{"workspace_id":"ws-1"}"#);
    assert!(new_sess_res.starts_with("HTTP/1.1 200 OK"));
    assert!(new_sess_res.contains("\"sess-2\""));

    let attach_s2 = json_post(
        addr,
        "/sessions/attach",
        r#"{"session_id":"sess-2","client_id":"tab-2"}"#,
    );
    assert!(attach_s2.starts_with("HTTP/1.1 200 OK"));

    // 6. Tab 1 releases sess-1, then Tab 2 can attach to sess-1.
    let rel_res = json_post(
        addr,
        "/sessions/release",
        r#"{"session_id":"sess-1","client_id":"tab-1"}"#,
    );
    assert!(rel_res.contains("\"released\":true"));

    let attach_s1 = json_post(
        addr,
        "/sessions/attach",
        r#"{"session_id":"sess-1","client_id":"tab-2"}"#,
    );
    assert!(attach_s1.starts_with("HTTP/1.1 200 OK"));

    shutdown.shutdown();
    let _ = server_thread.join();
    let _ = fs::remove_dir_all(&ws_dir);
}
