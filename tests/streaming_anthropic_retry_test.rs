use std::collections::VecDeque;
use std::io::{BufRead, BufReader, Read, Write};
use std::net::{SocketAddr, TcpListener, TcpStream};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant};

use serde_json::Value;

use athena::providers::anthropic::{
    build_anthropic_request, parse_anthropic_response, parse_anthropic_sse_stream,
};
use athena::providers::http::{is_retryable_status, parse_retry_after};
use athena::providers::ollama::{
    build_ollama_request_with_options, parse_ollama_ndjson_stream, parse_ollama_response,
};
use athena::providers::openai_compat::{build_openai_request_full, parse_openai_sse_stream};
use athena::wire::{event_to_json, event_type};
use athena::{
    Agent, AgentConfig, AgentError, AgentEvent, AnthropicModel, ApprovalDecision, ApprovalGate,
    ConversationHistory, Event, FnTool, InMemoryStore, Message, Model, OllamaModel,
    OpenAICompatModel, PermissionMode, ProviderRegistry, RetryPolicy, Role, StreamDeltaKind,
    SwitchableModel, ToolCall, ToolRegistry, ToolRisk, ToolSpec,
};

struct MockResponse {
    status: u16,
    content_type: &'static str,
    extra_headers: Vec<(&'static str, &'static str)>,
    body: String,
    chunk_delay_ms: u64,
    chunks: Option<Vec<String>>,
}

impl MockResponse {
    fn sse(chunks: Vec<&str>) -> Self {
        Self {
            status: 200,
            content_type: "text/event-stream",
            extra_headers: Vec::new(),
            body: String::new(),
            chunk_delay_ms: 0,
            chunks: Some(chunks.into_iter().map(ToString::to_string).collect()),
        }
    }

    fn sse_slow(chunks: Vec<&str>, delay_ms: u64) -> Self {
        Self {
            status: 200,
            content_type: "text/event-stream",
            extra_headers: Vec::new(),
            body: String::new(),
            chunk_delay_ms: delay_ms,
            chunks: Some(chunks.into_iter().map(ToString::to_string).collect()),
        }
    }

    fn ndjson(chunks: Vec<&str>) -> Self {
        Self {
            status: 200,
            content_type: "application/x-ndjson",
            extra_headers: Vec::new(),
            body: String::new(),
            chunk_delay_ms: 0,
            chunks: Some(chunks.into_iter().map(ToString::to_string).collect()),
        }
    }

    fn error(status: u16, body: &str, extra_headers: Vec<(&'static str, &'static str)>) -> Self {
        Self {
            status,
            content_type: "application/json",
            extra_headers,
            body: body.to_string(),
            chunk_delay_ms: 0,
            chunks: None,
        }
    }
}

#[derive(Debug, Clone)]
struct RecordedHttpRequest {
    path: String,
    headers: Vec<(String, String)>,
    body: String,
}

impl RecordedHttpRequest {
    fn header(&self, name: &str) -> Option<&str> {
        self.headers
            .iter()
            .find(|(k, _)| k.eq_ignore_ascii_case(name))
            .map(|(_, v)| v.as_str())
    }

    fn json(&self) -> Value {
        serde_json::from_str(&self.body).expect("valid JSON request body")
    }
}

fn spawn_mock_server(
    responses: Vec<MockResponse>,
) -> (
    SocketAddr,
    Arc<Mutex<Vec<RecordedHttpRequest>>>,
    thread::JoinHandle<()>,
) {
    let listener = TcpListener::bind("127.0.0.1:0").expect("bind mock server");
    let addr = listener.local_addr().unwrap();
    let expected = responses.len();
    let queue = Arc::new(Mutex::new(VecDeque::from(responses)));
    let recorded = Arc::new(Mutex::new(Vec::new()));
    let recorded_bg = Arc::clone(&recorded);

    let handle = thread::spawn(move || {
        for _ in 0..expected {
            let Ok((stream, _)) = listener.accept() else {
                break;
            };
            let req = read_http_request(&stream);
            recorded_bg.lock().unwrap().push(req);
            if let Some(resp) = queue.lock().unwrap().pop_front() {
                write_mock_response(stream, resp);
            }
        }
    });

    (addr, recorded, handle)
}

fn read_http_request(stream: &TcpStream) -> RecordedHttpRequest {
    let mut reader = BufReader::new(stream);
    let mut request_line = String::new();
    reader.read_line(&mut request_line).unwrap();
    let path = request_line
        .split_whitespace()
        .nth(1)
        .unwrap_or("/")
        .to_string();

    let mut headers = Vec::new();
    let mut content_length = 0usize;
    loop {
        let mut line = String::new();
        reader.read_line(&mut line).unwrap();
        let trimmed = line.trim_end_matches(['\r', '\n']);
        if trimmed.is_empty() {
            break;
        }
        if let Some((k, v)) = trimmed.split_once(':') {
            let key = k.trim().to_string();
            let val = v.trim().to_string();
            if key.eq_ignore_ascii_case("content-length") {
                content_length = val.parse::<usize>().unwrap_or(0);
            }
            headers.push((key, val));
        }
    }

    let mut body_bytes = vec![0u8; content_length];
    if content_length > 0 {
        reader.read_exact(&mut body_bytes).unwrap();
    }
    let body = String::from_utf8_lossy(&body_bytes).to_string();
    RecordedHttpRequest {
        path,
        headers,
        body,
    }
}

fn write_mock_response(mut stream: TcpStream, resp: MockResponse) {
    let reason = match resp.status {
        200 => "OK",
        400 => "Bad Request",
        401 => "Unauthorized",
        429 => "Too Many Requests",
        503 => "Service Unavailable",
        529 => "Overloaded",
        _ => "Status",
    };

    if let Some(chunks) = resp.chunks {
        let mut head = format!(
            "HTTP/1.1 {} {}\r\nContent-Type: {}\r\nConnection: close\r\n",
            resp.status, reason, resp.content_type
        );
        for (k, v) in resp.extra_headers {
            head.push_str(&format!("{k}: {v}\r\n"));
        }
        head.push_str("\r\n");
        let _ = stream.write_all(head.as_bytes());
        let _ = stream.flush();
        for chunk in chunks {
            if resp.chunk_delay_ms > 0 {
                thread::sleep(Duration::from_millis(resp.chunk_delay_ms));
            }
            if stream.write_all(chunk.as_bytes()).is_err() {
                break;
            }
            let _ = stream.flush();
        }
    } else {
        let mut head = format!(
            "HTTP/1.1 {} {}\r\nContent-Type: {}\r\nContent-Length: {}\r\nConnection: close\r\n",
            resp.status,
            reason,
            resp.content_type,
            resp.body.len()
        );
        for (k, v) in resp.extra_headers {
            head.push_str(&format!("{k}: {v}\r\n"));
        }
        head.push_str("\r\n");
        let _ = stream.write_all(head.as_bytes());
        let _ = stream.write_all(resp.body.as_bytes());
        let _ = stream.flush();
    }
}

fn sample_tools() -> Vec<ToolSpec> {
    vec![ToolSpec {
        name: "read_file".into(),
        description: "Reads a file".into(),
        risk: ToolRisk::ReadOnly,
        parameters: r#"{"type":"object","properties":{"path":{"type":"string"}},"required":["path"]}"#.into(),
    }]
}

#[test]
fn openai_deepseek_streams_reasoning_echoes_active_turn_and_strips_prior_turn() {
    let step1 = MockResponse::sse(vec![
        "data: {\"choices\":[{\"delta\":{\"reasoning_content\":\"Need to \"}}]}\n\n",
        "data: {\"choices\":[{\"delta\":{\"reasoning_content\":\"inspect Cargo.toml.\"}}]}\n\n",
        "data: {\"choices\":[{\"delta\":{\"tool_calls\":[{\"index\":0,\"id\":\"call_ds_1\",\"type\":\"function\",\"function\":{\"name\":\"read_file\",\"arguments\":\"{\\\"path\\\":\"}}]}}]}\n\n",
        "data: {\"choices\":[{\"delta\":{\"tool_calls\":[{\"index\":0,\"function\":{\"arguments\":\"\\\"Cargo.toml\\\"}\"}}]}}]}\n\n",
        "data: {\"choices\":[],\"usage\":{\"prompt_tokens\":1000,\"completion_tokens\":25,\"prompt_cache_hit_tokens\":800}}\n\n",
        "data: [DONE]\n\n",
    ]);
    let step2 = MockResponse::sse(vec![
        "data: {\"choices\":[{\"delta\":{\"reasoning_content\":\"Got file.\"}}]}\n\n",
        "data: {\"choices\":[{\"delta\":{\"content\":\"Athena \"}}]}\n\n",
        "data: {\"choices\":[{\"delta\":{\"content\":\"v0.1\"}}]}\n\n",
        "data: {\"choices\":[],\"usage\":{\"prompt_tokens\":1200,\"completion_tokens\":10,\"prompt_cache_hit_tokens\":1000}}\n\n",
        "data: [DONE]\n\n",
    ]);
    let turn2 = MockResponse::sse(vec![
        "data: {\"choices\":[{\"delta\":{\"content\":\"Sure!\"}}]}\n\n",
        "data: {\"choices\":[],\"usage\":{\"prompt_tokens\":1250,\"completion_tokens\":3,\"prompt_cache_hit_tokens\":1000}}\n\n",
        "data: [DONE]\n\n",
    ]);

    let (addr, recorded, handle) = spawn_mock_server(vec![step1, step2, turn2]);
    let model = OpenAICompatModel::new(
        "deepseek",
        format!("http://{addr}/v1"),
        "sk-test",
        "deepseek-reasoner",
    )
    .unwrap()
    .with_retry_policy(RetryPolicy::new(1, 5, 50));

    let mut tools = ToolRegistry::new();
    tools.register(FnTool::new("read_file", "Reads file", |_| {
        Ok("[package]\nname = \"athena\"".into())
    }));

    let history = ConversationHistory::with_store("sess-ds", "Sys", Box::new(InMemoryStore::new()));
    let mut agent = Agent::with_history(
        model,
        tools,
        AgentConfig {
            system_prompt: "Sys".into(),
            max_steps: 4,
            permission_mode: PermissionMode::Never,
            ..AgentConfig::default()
        },
        history,
        None,
    );

    let mut events = Vec::new();
    let out1 = agent
        .prompt_with_events("read Cargo.toml", |ev| events.push(ev))
        .unwrap();
    assert_eq!(out1.reply, "Athena v0.1");
    assert_eq!(out1.steps, 2);
    assert_eq!(out1.usage.prompt_tokens, 2200);
    assert_eq!(out1.usage.cached_tokens, 1800);

    let deltas: Vec<(StreamDeltaKind, String)> = events
        .iter()
        .filter_map(|e| match e {
            AgentEvent::ModelDelta { kind, delta, .. } => Some((*kind, delta.clone())),
            _ => None,
        })
        .collect();
    assert_eq!(
        deltas,
        vec![
            (StreamDeltaKind::Reasoning, "Need to ".into()),
            (StreamDeltaKind::Reasoning, "inspect Cargo.toml.".into()),
            (StreamDeltaKind::Reasoning, "Got file.".into()),
            (StreamDeltaKind::Text, "Athena ".into()),
            (StreamDeltaKind::Text, "v0.1".into()),
        ]
    );

    // Persisted assistant messages carry reasoning.
    assert!(
        agent
            .history()
            .iter()
            .any(|m| m.role == Role::Assistant && m.reasoning.as_deref() == Some("Need to inspect Cargo.toml."))
    );

    // Turn 2 must strip historical `reasoning_content` from Turn 1's completed assistant messages.
    let out2 = agent.prompt("follow up").unwrap();
    assert_eq!(out2.reply, "Sure!");

    handle.join().unwrap();
    let reqs = recorded.lock().unwrap();
    assert_eq!(reqs.len(), 3);
    assert_eq!(reqs[0].path, "/v1/chat/completions");
    assert_eq!(reqs[0].json()["stream"], true);
    assert_eq!(reqs[0].json()["stream_options"]["include_usage"], true);

    // Step 2 (within Turn 1) MUST echo reasoning_content on the active-turn tool-call assistant message.
    let step2_msgs = reqs[1].json()["messages"].as_array().unwrap().clone();
    let asst_tool = step2_msgs
        .iter()
        .find(|m| m["role"] == "assistant" && m["tool_calls"].is_array())
        .expect("assistant tool call message");
    assert_eq!(
        asst_tool["reasoning_content"].as_str(),
        Some("Need to inspect Cargo.toml.")
    );

    // Turn 2 MUST omit reasoning_content from Turn 1's completed assistant messages.
    let turn2_msgs = reqs[2].json()["messages"].as_array().unwrap().clone();
    for msg in turn2_msgs.iter().filter(|m| m["role"] == "assistant") {
        assert!(
            msg.get("reasoning_content").is_none(),
            "prior-turn reasoning_content should be stripped on Turn 2: {msg}"
        );
    }

    // Wire JSON serialization check for Event::ModelDelta & Event::ModelOutput with reasoning.
    let delta_ev = Event::ModelDelta {
        op_id: "op_1".into(),
        step: 1,
        kind: StreamDeltaKind::Reasoning,
        delta: "thinking...".into(),
    };
    assert_eq!(event_type(&delta_ev), "model_delta");
    let json = event_to_json(&delta_ev);
    assert!(json.contains("\"kind\":\"reasoning\""));
    assert!(json.contains("\"delta\":\"thinking...\""));

    // Sanity check helper function omits prior-turn reasoning.
    let req = build_openai_request_full(
        "deepseek-reasoner",
        &[
            Message::user("t1"),
            Message::assistant("r1", vec![]).with_reasoning(Some("old thought".into()), None),
            Message::user("t2"),
        ],
        &[],
        None,
        None,
        false,
        false,
        true,
    );
    assert!(req["messages"][1].get("reasoning_content").is_none());

    // Direct stream parser unit check.
    let mut seq = 1;
    let mut seen = Vec::new();
    let raw = "data: {\"choices\":[{\"delta\":{\"content\":\"hi\"}}]}\n\ndata: [DONE]\n\n";
    let parsed = parse_openai_sse_stream(raw.as_bytes(), &|| false, &mut |k, d| seen.push((k, d.to_string())), &mut seq).unwrap();
    assert_eq!(parsed.text, "hi");
    assert_eq!(seen.len(), 1);
}

#[test]
fn anthropic_native_streams_thinking_coalesces_tool_results_and_caches() {
    let step1 = MockResponse::sse(vec![
        "event: message_start\ndata: {\"type\":\"message_start\",\"message\":{\"usage\":{\"input_tokens\":100,\"cache_creation_input_tokens\":200,\"cache_read_input_tokens\":700,\"output_tokens\":1}}}\n\n",
        "event: content_block_start\ndata: {\"type\":\"content_block_start\",\"index\":0,\"content_block\":{\"type\":\"thinking\",\"thinking\":\"\"}}\n\n",
        "event: content_block_delta\ndata: {\"type\":\"content_block_delta\",\"index\":0,\"delta\":{\"type\":\"thinking_delta\",\"thinking\":\"Check both \"}}\n\n",
        "event: content_block_delta\ndata: {\"type\":\"content_block_delta\",\"index\":0,\"delta\":{\"type\":\"thinking_delta\",\"thinking\":\"files.\"}}\n\n",
        "event: content_block_delta\ndata: {\"type\":\"content_block_delta\",\"index\":0,\"delta\":{\"type\":\"signature_delta\",\"signature\":\"sig_abc_123\"}}\n\n",
        "event: content_block_start\ndata: {\"type\":\"content_block_start\",\"index\":1,\"content_block\":{\"type\":\"tool_use\",\"id\":\"toolu_1\",\"name\":\"read_a\",\"input\":{}}}\n\n",
        "event: content_block_delta\ndata: {\"type\":\"content_block_delta\",\"index\":1,\"delta\":{\"type\":\"input_json_delta\",\"partial_json\":\"{\\\"p\\\":\\\"a\\\"}\"}}\n\n",
        "event: content_block_start\ndata: {\"type\":\"content_block_start\",\"index\":2,\"content_block\":{\"type\":\"tool_use\",\"id\":\"toolu_2\",\"name\":\"read_b\",\"input\":{}}}\n\n",
        "event: content_block_delta\ndata: {\"type\":\"content_block_delta\",\"index\":2,\"delta\":{\"type\":\"input_json_delta\",\"partial_json\":\"{\\\"p\\\":\\\"b\\\"}\"}}\n\n",
        "event: message_delta\ndata: {\"type\":\"message_delta\",\"usage\":{\"output_tokens\":42}}\n\n",
        "event: message_stop\ndata: {\"type\":\"message_stop\"}\n\n",
    ]);

    let step2 = MockResponse::sse(vec![
        "event: message_start\ndata: {\"type\":\"message_start\",\"message\":{\"usage\":{\"input_tokens\":50,\"cache_creation_input_tokens\":0,\"cache_read_input_tokens\":950,\"output_tokens\":0}}}\n\n",
        "event: content_block_start\ndata: {\"type\":\"content_block_start\",\"index\":0,\"content_block\":{\"type\":\"text\",\"text\":\"\"}}\n\n",
        "event: content_block_delta\ndata: {\"type\":\"content_block_delta\",\"index\":0,\"delta\":{\"type\":\"text_delta\",\"text\":\"Both \"}}\n\n",
        "event: content_block_delta\ndata: {\"type\":\"content_block_delta\",\"index\":0,\"delta\":{\"type\":\"text_delta\",\"text\":\"done\"}}\n\n",
        "event: message_delta\ndata: {\"type\":\"message_delta\",\"usage\":{\"output_tokens\":8}}\n\n",
        "event: message_stop\ndata: {\"type\":\"message_stop\"}\n\n",
    ]);

    let (addr, recorded, handle) = spawn_mock_server(vec![step1, step2]);
    // Pass base URL WITH trailing `/v1` to confirm normalization avoids `/v1/v1/messages`.
    let model = AnthropicModel::new(
        format!("http://{addr}/v1"),
        "sk-ant-test",
        "claude-sonnet-4-6",
    )
    .unwrap()
    .with_thinking_budget(Some(2048))
    .with_retry_policy(RetryPolicy::new(1, 5, 50));

    let mut tools = ToolRegistry::new();
    tools.register(FnTool::new("read_a", "Reads A", |_| Ok("AAA".into())));
    tools.register(FnTool::new("read_b", "Reads B", |_| Ok("BBB".into())));

    let mut agent = Agent::new(
        model,
        tools,
        AgentConfig {
            system_prompt: "You are Athena.".into(),
            max_steps: 4,
            permission_mode: PermissionMode::Never,
            ..AgentConfig::default()
        },
    );

    let mut deltas = Vec::new();
    let out = agent
        .prompt_with_events("read both", |ev| {
            if let AgentEvent::ModelDelta { kind, delta, .. } = ev {
                deltas.push((kind, delta));
            }
        })
        .unwrap();

    assert_eq!(out.reply, "Both done");
    assert_eq!(out.steps, 2);
    // step1 prompt = 100+200+700 = 1000 (cached 700), step2 prompt = 50+0+950 = 1000 (cached 950)
    assert_eq!(out.usage.prompt_tokens, 2000);
    assert_eq!(out.usage.cached_tokens, 1650);
    assert_eq!(out.usage.completion_tokens, 50);
    assert_eq!(
        deltas,
        vec![
            (StreamDeltaKind::Reasoning, "Check both ".into()),
            (StreamDeltaKind::Reasoning, "files.".into()),
            (StreamDeltaKind::Text, "Both ".into()),
            (StreamDeltaKind::Text, "done".into()),
        ]
    );

    handle.join().unwrap();
    let reqs = recorded.lock().unwrap();
    assert_eq!(reqs.len(), 2);
    assert_eq!(reqs[0].path, "/v1/messages");
    assert_eq!(reqs[0].header("x-api-key"), Some("sk-ant-test"));
    assert_eq!(reqs[0].header("anthropic-version"), Some("2023-06-01"));

    let r0 = reqs[0].json();
    assert_eq!(r0["system"][0]["cache_control"]["type"], "ephemeral");
    assert_eq!(r0["tools"][1]["cache_control"]["type"], "ephemeral");
    assert_eq!(r0["messages"][0]["content"][0]["cache_control"]["type"], "ephemeral");
    assert_eq!(r0["thinking"]["type"], "enabled");
    assert_eq!(r0["thinking"]["budget_tokens"], 2048);
    assert!(r0["max_tokens"].as_u64().unwrap() >= 2048 + 4096);

    // Step 2 MUST echo the signed thinking block AND coalesce both tool_results into one user message.
    let r1 = reqs[1].json();
    let msgs = r1["messages"].as_array().unwrap();
    assert_eq!(msgs.len(), 3); // [user, assistant(thinking+2 tool_use), user(2 tool_result)]
    assert_eq!(msgs[1]["role"], "assistant");
    assert_eq!(msgs[1]["content"][0]["type"], "thinking");
    assert_eq!(msgs[1]["content"][0]["signature"], "sig_abc_123");
    assert_eq!(msgs[1]["content"][0]["thinking"], "Check both files.");
    assert_eq!(msgs[2]["role"], "user");
    let trs = msgs[2]["content"].as_array().unwrap();
    assert_eq!(trs.len(), 2);
    assert_eq!(trs[0]["type"], "tool_result");
    assert_eq!(trs[0]["tool_use_id"], "toolu_1");
    assert_eq!(trs[1]["type"], "tool_result");
    assert_eq!(trs[1]["tool_use_id"], "toolu_2");
    assert_eq!(trs[1]["cache_control"]["type"], "ephemeral");

    // Verify redacted_thinking round-trip and non-streaming parser.
    let mut seq = 1;
    let redacted_raw = r#"{
        "content": [
            {"type": "redacted_thinking", "data": "opaque_blob_xyz"},
            {"type": "text", "text": "answer"}
        ],
        "usage": {"input_tokens": 20, "cache_creation_input_tokens": 10, "cache_read_input_tokens": 70, "output_tokens": 5}
    }"#;
    let parsed = parse_anthropic_response(redacted_raw, &mut seq).unwrap();
    assert_eq!(parsed.reasoning_signature.as_deref(), Some("redacted:opaque_blob_xyz"));
    assert_eq!(parsed.usage.unwrap().prompt_tokens, 100);
    assert_eq!(parsed.usage.unwrap().cached_tokens, 70);

    let rebuilt = build_anthropic_request(
        "claude-sonnet-4-6",
        &[
            Message::user("hi"),
            Message::assistant("answer", vec![])
                .with_reasoning(None, parsed.reasoning_signature.clone()),
            Message::user("next"),
        ],
        &sample_tools(),
        None,
        Some(2048),
        false,
    );
    assert_eq!(rebuilt["messages"][1]["content"][0]["type"], "redacted_thinking");
    assert_eq!(rebuilt["messages"][1]["content"][0]["data"], "opaque_blob_xyz");

    // ProviderRegistry switches via both "anthropic" and "claude" alias.
    let reg = Arc::new(ProviderRegistry {
        anthropic_base_url: format!("http://{addr}"),
        anthropic_api_key: Some("sk-ant-test".into()),
        preferred_provider: Some("demo".into()),
        ..ProviderRegistry::default()
    });
    let mut switchable = SwitchableModel::from_registry(Arc::clone(&reg));
    let (p, m) = switchable.switch_model("claude", Some("claude-opus-4-6")).unwrap();
    assert_eq!(p, "anthropic");
    assert_eq!(m, "claude-opus-4-6");
    let descriptors = reg.descriptors();
    assert!(descriptors.iter().any(|d| d.id == "anthropic" && d.configured));

    // Direct Anthropic SSE parser sanity check.
    let mut s_seq = 1;
    let sse_raw = "event: message_start\ndata: {\"type\":\"message_start\",\"message\":{\"usage\":{\"input_tokens\":10,\"output_tokens\":0}}}\n\nevent: content_block_start\ndata: {\"type\":\"content_block_start\",\"index\":0,\"content_block\":{\"type\":\"text\",\"text\":\"ok\"}}\n\nevent: message_delta\ndata: {\"type\":\"message_delta\",\"usage\":{\"output_tokens\":2}}\n\nevent: message_stop\ndata: {\"type\":\"message_stop\"}\n\n";
    let parsed_sse = parse_anthropic_sse_stream(sse_raw.as_bytes(), &|| false, &mut |_, _| {}, &mut s_seq).unwrap();
    assert_eq!(parsed_sse.text, "ok");
    assert_eq!(parsed_sse.usage.unwrap().completion_tokens, 2);
}

#[test]
fn ollama_streams_ndjson_thinking_and_falls_back_when_think_unsupported() {
    let unsupported = MockResponse::error(
        400,
        r#"{"error":"registry.ollama.ai/library/llama3:latest does not support thinking"}"#,
        vec![],
    );
    let ok_stream = MockResponse::ndjson(vec![
        "{\"message\":{\"role\":\"assistant\",\"thinking\":\"Let me \"},\"done\":false}\n",
        "{\"message\":{\"role\":\"assistant\",\"thinking\":\"check.\"},\"done\":false}\n",
        "{\"message\":{\"role\":\"assistant\",\"content\":\"Hello \"},\"done\":false}\n",
        "{\"message\":{\"role\":\"assistant\",\"content\":\"world\"},\"done\":false}\n",
        "{\"message\":{\"role\":\"assistant\",\"content\":\"\"},\"done\":true,\"prompt_eval_count\":33,\"eval_count\":9}\n",
    ]);

    let (addr, recorded, handle) = spawn_mock_server(vec![unsupported, ok_stream]);
    let mut model = OllamaModel::new(format!("http://{addr}"), "qwen3:8b")
        .with_think(Some(true))
        .with_retry_policy(RetryPolicy::new(1, 5, 50));

    let mut deltas = Vec::new();
    let out = model
        .generate_stream(
            &[Message::user("hi")],
            &[],
            None,
            &|| false,
            &mut |k, d| deltas.push((k, d.to_string())),
        )
        .unwrap();

    assert_eq!(out.text, "Hello world");
    assert_eq!(out.reasoning.as_deref(), Some("Let me check."));
    assert_eq!(out.usage.unwrap().prompt_tokens, 33);
    assert_eq!(out.usage.unwrap().completion_tokens, 9);
    assert_eq!(
        deltas,
        vec![
            (StreamDeltaKind::Reasoning, "Let me ".into()),
            (StreamDeltaKind::Reasoning, "check.".into()),
            (StreamDeltaKind::Text, "Hello ".into()),
            (StreamDeltaKind::Text, "world".into()),
        ]
    );

    handle.join().unwrap();
    let reqs = recorded.lock().unwrap();
    assert_eq!(reqs.len(), 2);
    assert_eq!(reqs[0].json()["think"], true);
    assert_eq!(reqs[0].json()["stream"], true);
    assert!(reqs[1].json().get("think").is_none());

    // Direct NDJSON/non-stream helper checks.
    let built = build_ollama_request_with_options("qwen3:8b", &[Message::user("hi")], &[], None, true, Some(true));
    assert_eq!(built["stream"], true);
    assert_eq!(built["think"], true);

    let mut seq = 1;
    let parsed_single = parse_ollama_response(
        r#"{"message":{"role":"assistant","thinking":"deep","content":"ans"},"prompt_eval_count":5,"eval_count":2}"#,
        &mut seq,
    )
    .unwrap();
    assert_eq!(parsed_single.reasoning.as_deref(), Some("deep"));
    assert_eq!(parsed_single.text, "ans");

    let mut nd_seq = 1;
    let nd = "{\"message\":{\"content\":\"yo\"},\"done\":true}\n";
    let parsed_nd = parse_ollama_ndjson_stream(nd.as_bytes(), &|| false, &mut |_, _| {}, &mut nd_seq).unwrap();
    assert_eq!(parsed_nd.text, "yo");
}

#[test]
fn http_retry_recovers_from_429_and_529_and_fast_fails_on_401() {
    assert!(is_retryable_status(429));
    assert!(is_retryable_status(529));
    assert!(is_retryable_status(503));
    assert!(!is_retryable_status(401));
    assert!(!is_retryable_status(400));

    let mut hm = ureq::http::HeaderMap::new();
    hm.insert("retry-after-ms", "15".parse().unwrap());
    assert_eq!(parse_retry_after(&hm), Some(Duration::from_millis(15)));
    hm.clear();
    hm.insert("Retry-After", "2".parse().unwrap());
    assert_eq!(parse_retry_after(&hm), Some(Duration::from_secs(2)));

    // 429 -> 529 -> 200 SSE succeeds.
    let (addr, recorded, handle) = spawn_mock_server(vec![
        MockResponse::error(
            429,
            r#"{"error":{"message":"rate limited"}}"#,
            vec![("retry-after-ms", "5")],
        ),
        MockResponse::error(
            529,
            r#"{"error":{"message":"overloaded"}}"#,
            vec![("retry-after-ms", "5")],
        ),
        MockResponse::sse(vec![
            "data: {\"choices\":[{\"delta\":{\"content\":\"recovered\"}}]}\n\n",
            "data: [DONE]\n\n",
        ]),
    ]);

    let mut model = OpenAICompatModel::new(
        "openai",
        format!("http://{addr}/v1"),
        "sk-test",
        "gpt-4o-mini",
    )
    .unwrap()
    .with_retry_policy(RetryPolicy::new(3, 5, 50));
    let out = model
        .generate_stream(&[Message::user("hi")], &[], None, &|| false, &mut |_, _| {})
        .unwrap();
    assert_eq!(out.text, "recovered");
    handle.join().unwrap();
    assert_eq!(recorded.lock().unwrap().len(), 3);

    // 401 fails immediately without retrying.
    let (addr2, recorded2, handle2) = spawn_mock_server(vec![MockResponse::error(
        401,
        r#"{"error":{"message":"invalid key"}}"#,
        vec![],
    )]);
    let mut bad_model = OpenAICompatModel::new(
        "openai",
        format!("http://{addr2}/v1"),
        "sk-bad",
        "gpt-4o-mini",
    )
    .unwrap()
    .with_retry_policy(RetryPolicy::new(3, 5, 50));
    let err = bad_model
        .generate_stream(&[Message::user("hi")], &[], None, &|| false, &mut |_, _| {})
        .unwrap_err();
    assert!(err.contains("HTTP 401"));
    handle2.join().unwrap();
    assert_eq!(recorded2.lock().unwrap().len(), 1);
}

#[test]
fn mid_stream_cancellation_interrupts_turn_promptly() {
    let slow = MockResponse::sse_slow(
        vec![
            "data: {\"choices\":[{\"delta\":{\"content\":\"chunk1 \"}}]}\n\n",
            "data: {\"choices\":[{\"delta\":{\"content\":\"chunk2 \"}}]}\n\n",
            "data: {\"choices\":[{\"delta\":{\"content\":\"chunk3\"}}]}\n\n",
            "data: [DONE]\n\n",
        ],
        120,
    );
    let (addr, _recorded, handle) = spawn_mock_server(vec![slow]);
    let model = OpenAICompatModel::new(
        "openai",
        format!("http://{addr}/v1"),
        "sk-test",
        "gpt-4o-mini",
    )
    .unwrap()
    .with_retry_policy(RetryPolicy::new(0, 5, 10));

    let cancel = Arc::new(AtomicBool::new(false));
    struct FlagGate(Arc<AtomicBool>);
    impl ApprovalGate for FlagGate {
        fn request(
            &mut self,
            _step: usize,
            _approval_id: &str,
            _call: &ToolCall,
            _reason: &str,
        ) -> ApprovalDecision {
            ApprovalDecision::Allow
        }
        fn is_cancelled(&self) -> bool {
            self.0.load(Ordering::SeqCst)
        }
    }

    let mut agent = Agent::new(model, ToolRegistry::new(), AgentConfig::default());
    let mut gate = FlagGate(Arc::clone(&cancel));
    let cancel_on_delta = Arc::clone(&cancel);
    let mut seen_deltas = 0usize;
    let started = Instant::now();

    let res = agent.prompt_with_gate(
        "stream slowly",
        |ev| {
            if let AgentEvent::ModelDelta { .. } = ev {
                seen_deltas += 1;
                cancel_on_delta.store(true, Ordering::SeqCst);
            }
        },
        &mut gate,
    );

    assert_eq!(res, Err(AgentError::Interrupted));
    assert_eq!(seen_deltas, 1);
    assert!(started.elapsed() < Duration::from_secs(2));
    let _ = handle.join();
}
