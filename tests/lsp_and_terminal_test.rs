use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};

use athena::{
    LspConfig, LspManager, LspServerConfig, PermissionMode, PermissionPolicy, SandboxMode,
    SandboxPolicy, TerminalManager, ToolCall, ToolRegistry, ToolRisk, Workspace,
    register_lsp_tools, register_terminal_tools,
};
use serde_json::json;

static NEXT_TEMP_ID: AtomicU64 = AtomicU64::new(1);

fn make_temp_dir(label: &str) -> PathBuf {
    let seq = NEXT_TEMP_ID.fetch_add(1, Ordering::Relaxed);
    let dir = std::env::temp_dir().join(format!(
        "athena_lsp_term_{label}_{}_{}",
        std::process::id(),
        seq
    ));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).expect("create temp dir");
    fs::canonicalize(&dir).unwrap_or(dir)
}

fn write_fake_lsp_script(dir: &Path) -> PathBuf {
    let script = dir.join("fake_lsp.py");
    let code = r#"#!/usr/bin/env python3
import json
import sys

docs = {}

def send(obj):
    body = json.dumps(obj).encode("utf-8")
    sys.stdout.buffer.write(f"Content-Length: {len(body)}\r\n\r\n".encode("ascii"))
    sys.stdout.buffer.write(body)
    sys.stdout.buffer.flush()

def recv():
    headers = {}
    while True:
        line = sys.stdin.buffer.readline()
        if not line:
            return None
        if line in (b"\r\n", b"\n"):
            break
        text = line.decode("ascii", errors="ignore").strip()
        if ":" in text:
            k, v = text.split(":", 1)
            headers[k.strip().lower()] = v.strip()
    length = int(headers.get("content-length", "0"))
    if length <= 0:
        return None
    raw = sys.stdin.buffer.read(length)
    return json.loads(raw.decode("utf-8"))

def publish_diags(uri, text):
    diags = []
    for idx, line in enumerate(text.splitlines()):
        if "BROKEN" in line:
            diags.append({
                "range": {"start": {"line": idx, "character": 0}, "end": {"line": idx, "character": 6}},
                "severity": 1,
                "code": "E0001",
                "message": "found BROKEN marker"
            })
    send({"jsonrpc": "2.0", "method": "textDocument/publishDiagnostics", "params": {"uri": uri, "diagnostics": diags}})

while True:
    msg = recv()
    if msg is None:
        break
    method = msg.get("method")
    msg_id = msg.get("id")
    params = msg.get("params") or {}

    if method == "initialize":
        send({
            "jsonrpc": "2.0",
            "id": msg_id,
            "result": {
                "capabilities": {
                    "definitionProvider": True,
                    "referencesProvider": True,
                    "hoverProvider": True,
                    "documentSymbolProvider": True,
                    "workspaceSymbolProvider": True
                }
            }
        })
    elif method == "initialized":
        # Send a server-to-client request to ensure Athena responds instead of stalling.
        send({"jsonrpc": "2.0", "id": 999, "method": "workspace/configuration", "params": {"items": []}})
    elif method == "textDocument/didOpen":
        td = params["textDocument"]
        docs[td["uri"]] = td["text"]
        publish_diags(td["uri"], td["text"])
    elif method == "textDocument/didChange":
        uri = params["textDocument"]["uri"]
        text = params["contentChanges"][0]["text"]
        docs[uri] = text
        publish_diags(uri, text)
    elif method == "textDocument/definition":
        uri = params["textDocument"]["uri"]
        send({
            "jsonrpc": "2.0",
            "id": msg_id,
            "result": [{
                "targetUri": uri,
                "targetRange": {"start": {"line": 0, "character": 0}, "end": {"line": 0, "character": 10}},
                "targetSelectionRange": {"start": {"line": 0, "character": 3}, "end": {"line": 0, "character": 9}}
            }]
        })
    elif method == "textDocument/references":
        uri = params["textDocument"]["uri"]
        send({
            "jsonrpc": "2.0",
            "id": msg_id,
            "result": [
                {"uri": uri, "range": {"start": {"line": 0, "character": 3}, "end": {"line": 0, "character": 9}}},
                {"uri": uri, "range": {"start": {"line": 2, "character": 4}, "end": {"line": 2, "character": 10}}}
            ]
        })
    elif method == "textDocument/hover":
        send({
            "jsonrpc": "2.0",
            "id": msg_id,
            "result": {
                "contents": {"kind": "markdown", "value": "```rust\nfn answer() -> i32\n```"}
            }
        })
    elif method == "textDocument/documentSymbol":
        send({
            "jsonrpc": "2.0",
            "id": msg_id,
            "result": [
                {
                    "name": "answer",
                    "kind": 12,
                    "range": {"start": {"line": 0, "character": 0}, "end": {"line": 0, "character": 20}},
                    "selectionRange": {"start": {"line": 0, "character": 3}, "end": {"line": 0, "character": 9}},
                    "children": []
                }
            ]
        })
    elif method == "workspace/symbol":
        uri = next(iter(docs.keys()), "file:///tmp/lib.rs")
        send({
            "jsonrpc": "2.0",
            "id": msg_id,
            "result": [
                {
                    "name": "answer",
                    "kind": 12,
                    "location": {"uri": uri, "range": {"start": {"line": 0, "character": 3}, "end": {"line": 0, "character": 9}}}
                }
            ]
        })
    elif method == "shutdown":
        send({"jsonrpc": "2.0", "id": msg_id, "result": None})
    elif method == "exit":
        break
"#;
    fs::write(&script, code).expect("write fake lsp");
    script
}

fn extract_next_offset(output: &str) -> usize {
    let marker = "next_offset: ";
    let idx = output.find(marker).expect("next_offset present");
    let rest = &output[idx + marker.len()..];
    let digits: String = rest.chars().take_while(|c| c.is_ascii_digit()).collect();
    digits.parse::<usize>().expect("parse next_offset")
}

fn extract_terminal_id(output: &str) -> String {
    let marker = "[terminal: ";
    let idx = output.find(marker).expect("terminal header present");
    let rest = &output[idx + marker.len()..];
    rest.split(' ').next().expect("terminal id").to_string()
}

#[test]
fn lsp_tools_navigation_symbols_diagnostics_and_traversal_guard() {
    let dir = make_temp_dir("lsp");
    let src_dir = dir.join("src");
    fs::create_dir_all(&src_dir).expect("create src");
    let file_path = src_dir.join("lib.rs");
    fs::write(
        &file_path,
        "fn answer() -> i32 {\n    // BROKEN\n    answer()\n}\n",
    )
    .expect("write lib.rs");

    let script = write_fake_lsp_script(&dir);
    let mut servers = BTreeMap::new();
    servers.insert(
        "fake_rust".to_string(),
        LspServerConfig {
            command: "python3".to_string(),
            args: vec![script.display().to_string()],
            extensions: vec!["rs".to_string()],
            language_id: "rust".to_string(),
            env: BTreeMap::new(),
            enabled: true,
        },
    );
    let manager = Arc::new(LspManager::new(&dir, LspConfig { servers }));
    let ws = Workspace::open("lsp_test", &dir).expect("open ws");
    let mut tools = ToolRegistry::new();
    register_lsp_tools(&mut tools, ws, manager);

    // Definition via LocationLink
    let def_res = tools.execute(&ToolCall {
        id: "1".into(),
        name: "lsp_definition".into(),
        args: json!({"path": "src/lib.rs", "line": 3, "character": 5}).to_string(),
    });
    assert!(!def_res.is_error, "def err: {}", def_res.output);
    assert!(def_res.output.contains("src/lib.rs:1:4"), "got: {}", def_res.output);
    assert!(def_res.output.contains("fn answer() -> i32"), "got: {}", def_res.output);

    // References
    let ref_res = tools.execute(&ToolCall {
        id: "2".into(),
        name: "lsp_references".into(),
        args: json!({"path": "src/lib.rs", "line": 1, "character": 4}).to_string(),
    });
    assert!(!ref_res.is_error, "ref err: {}", ref_res.output);
    assert!(ref_res.output.contains("src/lib.rs:1:4"));
    assert!(ref_res.output.contains("src/lib.rs:3:5"));

    // Hover
    let hov_res = tools.execute(&ToolCall {
        id: "3".into(),
        name: "lsp_hover".into(),
        args: json!({"path": "src/lib.rs", "line": 1, "character": 4}).to_string(),
    });
    assert!(!hov_res.is_error, "hov err: {}", hov_res.output);
    assert!(hov_res.output.contains("fn answer() -> i32"));

    // Document symbols
    let doc_sym = tools.execute(&ToolCall {
        id: "4".into(),
        name: "lsp_symbols".into(),
        args: json!({"path": "src/lib.rs"}).to_string(),
    });
    assert!(!doc_sym.is_error, "doc sym err: {}", doc_sym.output);
    assert!(doc_sym.output.contains("[function] answer"));

    // Workspace symbols
    let ws_sym = tools.execute(&ToolCall {
        id: "5".into(),
        name: "lsp_symbols".into(),
        args: json!({"query": "answer"}).to_string(),
    });
    assert!(!ws_sym.is_error, "ws sym err: {}", ws_sym.output);
    assert!(ws_sym.output.contains("[function] answer (src/lib.rs:1:4)"));

    // Diagnostics before fix (didOpen publishDiagnostics)
    let diag1 = tools.execute(&ToolCall {
        id: "6".into(),
        name: "lsp_diagnostics".into(),
        args: json!({"path": "src/lib.rs", "wait_ms": 1000}).to_string(),
    });
    assert!(!diag1.is_error, "diag1 err: {}", diag1.output);
    assert!(diag1.output.contains("error [E0001] at L2:1: found BROKEN marker"), "got: {}", diag1.output);

    // Edit file -> didChange clears diagnostics
    fs::write(&file_path, "fn answer() -> i32 {\n    42\n}\n").expect("update lib.rs");
    let diag2 = tools.execute(&ToolCall {
        id: "7".into(),
        name: "lsp_diagnostics".into(),
        args: json!({"path": "src/lib.rs", "wait_ms": 1000}).to_string(),
    });
    assert!(!diag2.is_error, "diag2 err: {}", diag2.output);
    assert!(diag2.output.contains("No diagnostics"), "got: {}", diag2.output);

    // Path traversal blocked
    let bad = tools.execute(&ToolCall {
        id: "8".into(),
        name: "lsp_definition".into(),
        args: json!({"path": "../outside.rs", "line": 1, "character": 1}).to_string(),
    });
    assert!(bad.is_error);

    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn pty_interactive_session_and_sigint() {
    let dir = make_temp_dir("pty");
    let policy = SandboxPolicy::for_workspace(&dir);
    let mut full_policy = policy;
    full_policy.mode = SandboxMode::FullAccess;
    let shared_policy = full_policy.shared();
    let mgr = Arc::new(TerminalManager::new());
    let mut tools = ToolRegistry::new();
    register_terminal_tools(&mut tools, shared_policy, mgr);

    // Interactive prompt/reply over real PTY
    let start = tools.execute(&ToolCall {
        id: "1".into(),
        name: "start_terminal".into(),
        args: json!({
            "command": "printf 'PROMPT> '; read ans; echo \"REPLY:$ans\"",
            "pty": true,
            "wait_ms": 800
        })
        .to_string(),
    });
    assert!(!start.is_error, "start err: {}", start.output);
    assert!(start.output.contains("PROMPT>"), "got: {}", start.output);
    let tid = extract_terminal_id(&start.output);

    let write = tools.execute(&ToolCall {
        id: "2".into(),
        name: "write_terminal".into(),
        args: json!({
            "terminal_id": tid,
            "input": "athena\n",
            "wait_ms": 1000
        })
        .to_string(),
    });
    assert!(!write.is_error, "write err: {}", write.output);
    assert!(write.output.contains("REPLY:athena"), "got: {}", write.output);
    assert!(write.output.contains("status: exited | exit_code: 0"), "got: {}", write.output);

    // SIGINT stops a sleeping PTY command
    let sleep_start = tools.execute(&ToolCall {
        id: "3".into(),
        name: "start_terminal".into(),
        args: json!({
            "command": "sleep 30",
            "pty": true,
            "wait_ms": 200
        })
        .to_string(),
    });
    assert!(!sleep_start.is_error, "sleep start err: {}", sleep_start.output);
    assert!(sleep_start.output.contains("status: running"), "got: {}", sleep_start.output);
    let sleep_id = extract_terminal_id(&sleep_start.output);

    let sig = tools.execute(&ToolCall {
        id: "4".into(),
        name: "write_terminal".into(),
        args: json!({
            "terminal_id": sleep_id,
            "signal": "SIGINT",
            "wait_ms": 1000
        })
        .to_string(),
    });
    assert!(!sig.is_error, "sig err: {}", sig.output);
    assert!(!sig.output.contains("status: running"), "expected exited after SIGINT, got: {}", sig.output);

    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn background_process_lifecycle_incremental_read_and_stop() {
    let dir = make_temp_dir("bg");
    let mut policy = SandboxPolicy::for_workspace(&dir);
    policy.mode = SandboxMode::FullAccess;
    let shared_policy = policy.shared();
    let mgr = Arc::new(TerminalManager::new());
    let mut tools = ToolRegistry::new();
    register_terminal_tools(&mut tools, shared_policy, mgr);

    let start = tools.execute(&ToolCall {
        id: "1".into(),
        name: "start_terminal".into(),
        args: json!({
            "command": "i=1; while true; do echo \"TICK:$i\"; i=$((i+1)); sleep 0.1; done",
            "pty": false,
            "wait_ms": 400
        })
        .to_string(),
    });
    assert!(!start.is_error, "start err: {}", start.output);
    assert!(start.output.contains("TICK:1"), "got: {}", start.output);
    assert!(start.output.contains("status: running"), "got: {}", start.output);
    let tid = extract_terminal_id(&start.output);
    let offset1 = extract_next_offset(&start.output);

    let list = tools.execute(&ToolCall {
        id: "2".into(),
        name: "list_terminals".into(),
        args: "{}".into(),
    });
    assert!(!list.is_error);
    assert!(list.output.contains(&tid));
    assert!(list.output.contains("running pipe"));

    let read2 = tools.execute(&ToolCall {
        id: "3".into(),
        name: "read_terminal".into(),
        args: json!({
            "terminal_id": tid,
            "offset": offset1,
            "wait_ms": 600
        })
        .to_string(),
    });
    assert!(!read2.is_error, "read2 err: {}", read2.output);
    assert!(read2.output.contains("TICK:"), "expected more ticks, got: {}", read2.output);
    let offset2 = extract_next_offset(&read2.output);
    assert!(offset2 > offset1, "offset should advance: {offset1} -> {offset2}");

    let stop = tools.execute(&ToolCall {
        id: "4".into(),
        name: "stop_terminal".into(),
        args: json!({"terminal_id": tid}).to_string(),
    });
    assert!(!stop.is_error, "stop err: {}", stop.output);
    assert!(stop.output.contains("status: stopped"), "got: {}", stop.output);

    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn permission_policy_governs_start_terminal_like_run_command() {
    let mut policy = PermissionPolicy::default();

    let esc_call = ToolCall {
        id: "1".into(),
        name: "start_terminal".into(),
        args: json!({
            "command": "npm run dev",
            "bypass_sandbox": true,
            "escalation_reason": "need host network port"
        })
        .to_string(),
    };
    let (needs, reason) = policy.needs_approval(PermissionMode::WhenNecessary, ToolRisk::Sensitive, &esc_call);
    assert!(needs);
    assert!(reason.contains("OUT-OF-SANDBOX ESCALATION"), "got: {reason}");
    assert!(policy.record_session_allow(&esc_call).is_none());

    let dangerous_call = ToolCall {
        id: "2".into(),
        name: "start_terminal".into(),
        args: json!({"command": "rm -rf /tmp/foo"}).to_string(),
    };
    let (needs_d, reason_d) =
        policy.needs_approval(PermissionMode::WhenNecessary, ToolRisk::Sensitive, &dangerous_call);
    assert!(needs_d);
    assert!(reason_d.contains("high-risk command"), "got: {reason_d}");
    assert!(policy.record_session_allow(&dangerous_call).is_none());

    // Safe command prefix recorded for `run_command`/`start_terminal`, NOT wholesale `allowed_tools`.
    let safe_call = ToolCall {
        id: "3".into(),
        name: "start_terminal".into(),
        args: json!({"command": "cargo check --lib"}).to_string(),
    };
    let (needs_safe, _) =
        policy.needs_approval(PermissionMode::WhenNecessary, ToolRisk::Sensitive, &safe_call);
    assert!(!needs_safe);

    let other_call = ToolCall {
        id: "4".into(),
        name: "start_terminal".into(),
        args: json!({"command": "python3 server.py"}).to_string(),
    };
    let (needs_other, _) =
        policy.needs_approval(PermissionMode::WhenNecessary, ToolRisk::Sensitive, &other_call);
    assert!(needs_other);
    assert!(!policy.allowed_tools.contains("start_terminal"));
}
