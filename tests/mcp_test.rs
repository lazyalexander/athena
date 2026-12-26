use std::collections::{BTreeMap, VecDeque};
use std::env;
use std::fs;
use std::io::{BufRead, BufReader, Read, Write};
use std::net::TcpListener;
use std::path::PathBuf;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{SystemTime, UNIX_EPOCH};

use serde_json::Value;

use athena::{
    Agent, AgentConfig, ApprovalDecision, McpConfig, McpManager, McpServerConfig, Message, Model,
    ModelOutput, PermissionMode, ToolCall, ToolRegistry, ToolRisk, ToolSpec, Workspace,
    register_mcp_tools,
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
fn stdio_mcp_server_discovers_tools_maps_risk_and_executes_in_agent() {
    let py_server = r#"
import sys, json

for line in sys.stdin:
    line = line.strip()
    if not line:
        continue
    msg = json.loads(line)
    method = msg.get("method")
    mid = msg.get("id")
    if method == "initialize":
        resp = {"jsonrpc": "2.0", "id": mid, "result": {"protocolVersion": "2025-03-26", "capabilities": {"tools": {}}, "serverInfo": {"name": "py-mock", "version": "0.1.0"}}}
    elif method == "notifications/initialized":
        continue
    elif method == "tools/list":
        # Emit an async notification before replying to verify skipping.
        sys.stdout.write(json.dumps({"jsonrpc": "2.0", "method": "notifications/progress", "params": {}}) + "\n")
        sys.stdout.flush()
        resp = {"jsonrpc": "2.0", "id": mid, "result": {"tools": [
            {"name": "echo_ro", "description": "Read-only echo", "inputSchema": {"type": "object", "properties": {"text": {"type": "string"}}}, "annotations": {"readOnlyHint": True}},
            {"name": "write_op", "description": "Mutating op", "inputSchema": {"type": "object", "properties": {"val": {"type": "string"}}}}
        ]}}
    elif method == "tools/call":
        name = msg["params"]["name"]
        args = msg["params"].get("arguments", {})
        if name == "echo_ro":
            resp = {"jsonrpc": "2.0", "id": mid, "result": {"content": [{"type": "text", "text": "echo:" + str(args.get("text", ""))}]}}
        elif name == "write_op":
            if args.get("val") == "fail":
                resp = {"jsonrpc": "2.0", "id": mid, "result": {"isError": True, "content": [{"type": "text", "text": "boom"}]}}
            else:
                resp = {"jsonrpc": "2.0", "id": mid, "result": {"content": [{"type": "text", "text": "wrote:" + str(args.get("val", ""))}]}}
        else:
            resp = {"jsonrpc": "2.0", "id": mid, "error": {"code": -32601, "message": "unknown tool"}}
    else:
        continue
    sys.stdout.write(json.dumps(resp) + "\n")
    sys.stdout.flush()
"#;

    let mut cfg = McpConfig::default();
    cfg.servers.insert(
        "demo".to_string(),
        McpServerConfig::stdio("python3", vec!["-u".into(), "-c".into(), py_server.into()]),
    );

    let mgr = McpManager::connect(&cfg);
    assert_eq!(mgr.statuses().len(), 1);
    assert!(mgr.statuses()[0].connected, "status: {:?}", mgr.statuses()[0]);
    assert_eq!(mgr.statuses()[0].tool_count, 2);

    let mut tools = ToolRegistry::new();
    let registered = register_mcp_tools(&mut tools, &mgr);
    assert_eq!(registered, 2);
    assert_eq!(tools.risk_of("mcp__demo__echo_ro"), ToolRisk::ReadOnly);
    assert_eq!(tools.risk_of("mcp__demo__write_op"), ToolRisk::Sensitive);

    let model = ScriptedModel {
        responses: VecDeque::from(vec![
            ModelOutput::with_tools(
                "",
                vec![
                    ToolCall {
                        id: "m1".into(),
                        name: "mcp__demo__echo_ro".into(),
                        args: r#"{"text":"hi"}"#.into(),
                    },
                    ToolCall {
                        id: "m2".into(),
                        name: "mcp__demo__write_op".into(),
                        args: r#"{"val":"ok"}"#.into(),
                    },
                ],
            ),
            ModelOutput::text("done"),
        ]),
    };

    let mut agent = Agent::new(
        model,
        tools,
        AgentConfig {
            permission_mode: PermissionMode::WhenNecessary,
            ..AgentConfig::default()
        },
    );

    let mut prompted = Vec::new();
    let mut gate = |_step: usize, _id: &str, call: &ToolCall, _reason: &str| {
        prompted.push(call.name.clone());
        ApprovalDecision::Allow
    };
    let out = agent
        .prompt_with_gate("run mcp tools", |_| {}, &mut gate)
        .unwrap();
    assert_eq!(out.reply, "done");
    // Only the sensitive MCP tool prompted; readOnlyHint=true ran automatically.
    assert_eq!(prompted, vec!["mcp__demo__write_op"]);
    assert_eq!(agent.history()[3].content, "echo:hi");
    assert_eq!(agent.history()[4].content, "wrote:ok");

    // Verify isError=true surfaces as ToolResult error.
    let err_res = agent.tools().execute(&ToolCall {
        id: "m3".into(),
        name: "mcp__demo__write_op".into(),
        args: r#"{"val":"fail"}"#.into(),
    });
    assert!(err_res.is_error);
    assert!(err_res.output.contains("boom"));
}

#[test]
fn streamable_http_mcp_handles_session_id_headers_json_and_sse() {
    let listener = TcpListener::bind("127.0.0.1:0").expect("bind mock MCP HTTP server");
    let addr = listener.local_addr().unwrap();
    let seen_headers = Arc::new(Mutex::new(Vec::<(String, String)>::new()));
    let seen_bg = Arc::clone(&seen_headers);

    let server_thread = thread::spawn(move || {
        // Expect 4 POSTs: initialize, notifications/initialized, tools/list (SSE), tools/call (JSON).
        for step in 0..4 {
            let (mut stream, _) = listener.accept().unwrap();
            let mut reader = BufReader::new(&stream);
            let mut req_line = String::new();
            reader.read_line(&mut req_line).unwrap();
            let mut content_len = 0usize;
            loop {
                let mut line = String::new();
                reader.read_line(&mut line).unwrap();
                let t = line.trim_end_matches(['\r', '\n']);
                if t.is_empty() {
                    break;
                }
                if let Some((k, v)) = t.split_once(':') {
                    let key = k.trim().to_string();
                    let val = v.trim().to_string();
                    if key.eq_ignore_ascii_case("content-length") {
                        content_len = val.parse().unwrap_or(0);
                    }
                    seen_bg.lock().unwrap().push((key, val));
                }
            }
            let mut body_buf = vec![0u8; content_len];
            if content_len > 0 {
                reader.read_exact(&mut body_buf).unwrap();
            }
            let msg: Value = serde_json::from_slice(&body_buf).unwrap();
            let id = msg.get("id").and_then(Value::as_u64).unwrap_or(0);

            let (status, ctype, extra, body) = match step {
                0 => (
                    "200 OK",
                    "application/json",
                    "Mcp-Session-Id: sess-mcp-42\r\n",
                    format!(
                        r#"{{"jsonrpc":"2.0","id":{id},"result":{{"protocolVersion":"2025-03-26","capabilities":{{}}}}}}"#
                    ),
                ),
                1 => ("202 Accepted", "application/json", "", String::new()),
                2 => (
                    "200 OK",
                    "text/event-stream",
                    "",
                    format!(
                        "event: message\ndata: {{\"jsonrpc\":\"2.0\",\"id\":{id},\"result\":{{\"tools\":[{{\"name\":\"remote_ping\",\"description\":\"Ping\",\"inputSchema\":{{\"type\":\"object\",\"properties\":{{}}}},\"annotations\":{{\"readOnlyHint\":true}}}}]}}}}\n\n"
                    ),
                ),
                _ => (
                    "200 OK",
                    "application/json",
                    "",
                    format!(
                        r#"{{"jsonrpc":"2.0","id":{id},"result":{{"content":[{{"type":"text","text":"pong-http"}}]}}}}"#
                    ),
                ),
            };
            let resp = format!(
                "HTTP/1.1 {status}\r\nContent-Type: {ctype}\r\n{extra}Content-Length: {}\r\nConnection: close\r\n\r\n{body}",
                body.len()
            );
            stream.write_all(resp.as_bytes()).unwrap();
            stream.flush().unwrap();
        }
    });

    // Safe single-test env var for ${ATHENA_MCP_TEST_TOKEN} expansion.
    unsafe {
        env::set_var("ATHENA_MCP_TEST_TOKEN", "secret-xyz");
    }
    let dir = temp_dir("athena_mcp_http");
    fs::create_dir_all(dir.join(".athena")).unwrap();
    fs::write(
        dir.join(".athena/mcp.json"),
        format!(
            r#"{{
                "mcpServers": {{
                    "remote": {{
                        "url": "http://{addr}/mcp",
                        "headers": {{
                            "Authorization": "Bearer ${{ATHENA_MCP_TEST_TOKEN}}"
                        }}
                    }}
                }}
            }}"#
        ),
    )
    .unwrap();

    let cfg = McpConfig::load(&dir, None);
    let mgr = McpManager::connect(&cfg);
    assert!(mgr.statuses()[0].connected, "status: {:?}", mgr.statuses()[0]);
    assert_eq!(mgr.statuses()[0].transport, "http");

    let mut tools = ToolRegistry::new();
    register_mcp_tools(&mut tools, &mgr);
    let res = tools.execute(&ToolCall {
        id: "h1".into(),
        name: "mcp__remote__remote_ping".into(),
        args: "{}".into(),
    });
    assert!(!res.is_error);
    assert_eq!(res.output, "pong-http");

    server_thread.join().unwrap();
    let hdrs = seen_headers.lock().unwrap();
    assert!(
        hdrs.iter()
            .any(|(k, v)| k.eq_ignore_ascii_case("authorization") && v == "Bearer secret-xyz")
    );
    assert!(
        hdrs.iter()
            .any(|(k, v)| k.eq_ignore_ascii_case("mcp-session-id") && v == "sess-mcp-42")
    );

    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn config_merges_scopes_isolates_failures_and_protects_mcp_json() {
    let root = temp_dir("athena_mcp_merge");
    let global_dir = root.join("global");
    let ws_dir = root.join("ws");
    fs::create_dir_all(&global_dir).unwrap();
    fs::create_dir_all(ws_dir.join(".athena")).unwrap();

    fs::write(
        global_dir.join("mcp.json"),
        r#"{
            "mcpServers": {
                "keep": { "command": "nonexistent_athena_mcp_bin_1" },
                "disabled_in_ws": { "command": "nonexistent_athena_mcp_bin_2" }
            }
        }"#,
    )
    .unwrap();
    fs::write(
        ws_dir.join(".athena/mcp.json"),
        r#"{
            "mcpServers": {
                "disabled_in_ws": { "command": "ignored", "enabled": false },
                "healthy": { "command": "python3", "args": ["-u", "-c", "import sys,json\nfor l in sys.stdin:\n m=json.loads(l)\n if m.get('method')=='initialize': print(json.dumps({'jsonrpc':'2.0','id':m['id'],'result':{}}),flush=True)\n elif m.get('method')=='tools/list': print(json.dumps({'jsonrpc':'2.0','id':m['id'],'result':{'tools':[]}}),flush=True)"] }
            }
        }"#,
    )
    .unwrap();

    let cfg = McpConfig::load(&ws_dir, Some(&global_dir));
    assert_eq!(cfg.servers.len(), 2);
    assert!(cfg.servers.contains_key("keep"));
    assert!(cfg.servers.contains_key("healthy"));
    assert!(!cfg.servers.contains_key("disabled_in_ws"));

    let mgr = McpManager::connect(&cfg);
    let statuses: BTreeMap<_, _> = mgr.statuses().iter().map(|s| (s.name.as_str(), s)).collect();
    assert!(!statuses["keep"].connected);
    assert!(statuses["keep"].error.is_some());
    assert!(statuses["healthy"].connected);

    // Workspace write guard blocks direct edits to `.athena/mcp.json`.
    let ws = Workspace::open("ws-1", &ws_dir).unwrap();
    let err = ws.write_file(".athena/mcp.json", "{}").unwrap_err();
    assert!(err.contains("protected"));

    let _ = fs::remove_dir_all(&root);
}
