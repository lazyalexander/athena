use std::collections::BTreeMap;
use std::env;
use std::fs;
use std::io::{BufRead, BufReader, Write};
use std::path::{Path, PathBuf};
use std::process::{Child, ChildStdin, ChildStdout, Command, Stdio};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use crate::providers::http::read_sse_stream;
use crate::tool::{Tool, ToolRegistry};
use crate::types::ToolRisk;

const MCP_PROTOCOL_VERSION: &str = "2025-03-26";
const MAX_CONFIG_BYTES: usize = 256 * 1024;
const MAX_LIST_PAGES: usize = 10;
const MAX_TOOLS_PER_SERVER: usize = 200;
const MAX_MCP_OUTPUT_BYTES: usize = 64 * 1024;
const MAX_STDIO_SKIP_LINES: usize = 256;

fn default_enabled() -> bool {
    true
}

/// Configuration for a single MCP server (`stdio` via `command`, or Streamable HTTP via `url`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct McpServerConfig {
    #[serde(default)]
    pub command: Option<String>,
    #[serde(default)]
    pub args: Vec<String>,
    #[serde(default)]
    pub env: BTreeMap<String, String>,
    #[serde(default)]
    pub url: Option<String>,
    #[serde(default)]
    pub headers: BTreeMap<String, String>,
    #[serde(default = "default_enabled")]
    pub enabled: bool,
}

impl McpServerConfig {
    pub fn stdio(command: impl Into<String>, args: Vec<String>) -> Self {
        Self {
            command: Some(command.into()),
            args,
            env: BTreeMap::new(),
            url: None,
            headers: BTreeMap::new(),
            enabled: true,
        }
    }

    pub fn http(url: impl Into<String>) -> Self {
        Self {
            command: None,
            args: Vec::new(),
            env: BTreeMap::new(),
            url: Some(url.into()),
            headers: BTreeMap::new(),
            enabled: true,
        }
    }

    pub fn transport_label(&self) -> &'static str {
        if self.command.as_deref().is_some_and(|s| !s.trim().is_empty()) {
            "stdio"
        } else if self.url.as_deref().is_some_and(|s| !s.trim().is_empty()) {
            "http"
        } else {
            "invalid"
        }
    }
}

/// Merged global + workspace MCP configuration (`mcpServers` schema).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct McpConfig {
    #[serde(rename = "mcpServers", default)]
    pub servers: BTreeMap<String, McpServerConfig>,
}

impl McpConfig {
    /// Loads global (`$ATHENA_HOME/mcp.json` or `~/.athena/mcp.json`) and workspace
    /// (`<workspace>/.athena/mcp.json`) configs, with workspace entries overriding global.
    pub fn for_workspace(workspace_root: impl AsRef<Path>) -> Self {
        let global_dir = env::var_os("ATHENA_HOME")
            .filter(|v| !v.is_empty())
            .map(PathBuf::from)
            .or_else(|| env::var_os("HOME").map(|h| PathBuf::from(h).join(".athena")));
        Self::load(workspace_root, global_dir.as_deref())
    }

    pub fn load(workspace_root: impl AsRef<Path>, global_dir: Option<&Path>) -> Self {
        let mut merged: BTreeMap<String, McpServerConfig> = BTreeMap::new();

        if let Some(gdir) = global_dir
            && let Some(cfg) = read_mcp_config_file(gdir, "mcp.json")
        {
            for (name, server) in cfg.servers {
                if server.enabled {
                    merged.insert(name, expand_server_env(server));
                }
            }
        }

        let ws_athena = workspace_root.as_ref().join(".athena");
        if let Some(cfg) = read_mcp_config_file(&ws_athena, "mcp.json") {
            for (name, server) in cfg.servers {
                if server.enabled {
                    merged.insert(name, expand_server_env(server));
                } else {
                    merged.remove(&name);
                }
            }
        }

        Self { servers: merged }
    }
}

fn read_mcp_config_file(base_dir: &Path, filename: &str) -> Option<McpConfig> {
    let canon_dir = fs::canonicalize(base_dir).ok()?;
    let target = base_dir.join(filename);
    let meta = fs::symlink_metadata(&target).ok()?;
    if meta.is_dir() || meta.len() as usize > MAX_CONFIG_BYTES {
        return None;
    }
    let canon_file = fs::canonicalize(&target).ok()?;
    if !canon_file.starts_with(&canon_dir) || !canon_file.is_file() {
        return None;
    }
    let raw = fs::read_to_string(&canon_file).ok()?;
    serde_json::from_str::<McpConfig>(&raw).ok()
}

fn expand_server_env(mut server: McpServerConfig) -> McpServerConfig {
    for val in server.env.values_mut() {
        *val = expand_env_vars(val);
    }
    for val in server.headers.values_mut() {
        *val = expand_env_vars(val);
    }
    server
}

/// Expands `${VAR_NAME}` references from the process environment (leaving unknown vars empty).
pub fn expand_env_vars(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len());
    let mut rest = raw;
    while let Some(start) = rest.find("${") {
        out.push_str(&rest[..start]);
        let after_open = &rest[start + 2..];
        if let Some(end) = after_open.find('}') {
            let var_name = after_open[..end].trim();
            if !var_name.is_empty()
                && let Ok(val) = env::var(var_name)
            {
                out.push_str(&val);
            }
            rest = &after_open[end + 1..];
        } else {
            out.push_str(&rest[start..]);
            rest = "";
        }
    }
    out.push_str(rest);
    out
}

/// Connection/discovery status of a single MCP server.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct McpServerStatus {
    pub name: String,
    pub transport: String,
    pub connected: bool,
    pub tool_count: usize,
    pub error: Option<String>,
}

/// Normalized tool descriptor discovered from an MCP server.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct McpToolSpec {
    pub server_name: String,
    pub original_name: String,
    pub qualified_name: String,
    pub description: String,
    pub parameters: String,
    pub risk: ToolRisk,
}

trait McpTransport: Send {
    fn request(&mut self, method: &str, params: Value) -> Result<Value, String>;
    fn notify(&mut self, method: &str, params: Value) -> Result<(), String>;
}

struct StdioTransport {
    child: Child,
    stdin: Option<ChildStdin>,
    stdout: BufReader<ChildStdout>,
    next_id: u64,
}

impl StdioTransport {
    fn spawn(cfg: &McpServerConfig) -> Result<Self, String> {
        let program = cfg
            .command
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .ok_or_else(|| "stdio MCP server missing 'command'".to_string())?;
        let mut cmd = Command::new(program);
        cmd.args(&cfg.args)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null());
        for (k, v) in &cfg.env {
            cmd.env(k, v);
        }
        let mut child = cmd
            .spawn()
            .map_err(|e| format!("failed to spawn MCP server '{program}': {e}"))?;
        let stdin = child
            .stdin
            .take()
            .ok_or_else(|| format!("MCP server '{program}' stdin unavailable"))?;
        let stdout = child
            .stdout
            .take()
            .ok_or_else(|| format!("MCP server '{program}' stdout unavailable"))?;
        Ok(Self {
            child,
            stdin: Some(stdin),
            stdout: BufReader::new(stdout),
            next_id: 1,
        })
    }

    fn write_json_line(&mut self, payload: &Value) -> Result<(), String> {
        let stdin = self
            .stdin
            .as_mut()
            .ok_or_else(|| "MCP stdio transport closed".to_string())?;
        let mut line =
            serde_json::to_string(payload).map_err(|e| format!("JSON encode error: {e}"))?;
        line.push('\n');
        stdin
            .write_all(line.as_bytes())
            .map_err(|e| format!("MCP stdio write error: {e}"))?;
        stdin
            .flush()
            .map_err(|e| format!("MCP stdio flush error: {e}"))
    }
}

impl McpTransport for StdioTransport {
    fn request(&mut self, method: &str, params: Value) -> Result<Value, String> {
        let id = self.next_id;
        self.next_id += 1;
        let payload = json!({
            "jsonrpc": "2.0",
            "id": id,
            "method": method,
            "params": params,
        });
        self.write_json_line(&payload)?;

        let mut line = String::new();
        for _ in 0..MAX_STDIO_SKIP_LINES {
            line.clear();
            let n = self
                .stdout
                .read_line(&mut line)
                .map_err(|e| format!("MCP stdio read error: {e}"))?;
            if n == 0 {
                return Err("MCP server closed stdout unexpectedly".to_string());
            }
            let trimmed = line.trim();
            if trimmed.is_empty() {
                continue;
            }
            let Ok(val) = serde_json::from_str::<Value>(trimmed) else {
                continue;
            };
            if jsonrpc_id_matches(&val, id) {
                return unwrap_jsonrpc_result(val);
            }
        }

        Err(format!(
            "MCP stdio server did not return response for request id {id}"
        ))
    }

    fn notify(&mut self, method: &str, params: Value) -> Result<(), String> {
        let payload = json!({
            "jsonrpc": "2.0",
            "method": method,
            "params": params,
        });
        self.write_json_line(&payload)
    }
}

impl Drop for StdioTransport {
    fn drop(&mut self) {
        let _ = self.stdin.take();
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

struct HttpTransport {
    url: String,
    headers: BTreeMap<String, String>,
    session_id: Option<String>,
    http: ureq::Agent,
    next_id: u64,
}

impl HttpTransport {
    fn new(cfg: &McpServerConfig) -> Result<Self, String> {
        let url = cfg
            .url
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .ok_or_else(|| "http MCP server missing 'url'".to_string())?
            .to_string();
        let config = ureq::Agent::config_builder()
            .timeout_global(Some(Duration::from_secs(60)))
            .http_status_as_error(false)
            .build();
        Ok(Self {
            url,
            headers: cfg.headers.clone(),
            session_id: None,
            http: config.into(),
            next_id: 1,
        })
    }

    fn send_post(&mut self, payload: &Value) -> Result<ureq::http::Response<ureq::Body>, String> {
        let body = serde_json::to_string(payload).map_err(|e| format!("JSON encode error: {e}"))?;
        let mut req = self
            .http
            .post(&self.url)
            .header("Content-Type", "application/json")
            .header("Accept", "application/json, text/event-stream");
        if let Some(sid) = &self.session_id {
            req = req.header("Mcp-Session-Id", sid);
        }
        for (k, v) in &self.headers {
            req = req.header(k.as_str(), v.as_str());
        }
        let resp = req
            .send(&body)
            .map_err(|e| format!("MCP HTTP request failed: {e}"))?;
        if let Some(sid) = resp
            .headers()
            .get("mcp-session-id")
            .and_then(|v| v.to_str().ok())
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            self.session_id = Some(sid.to_string());
        }
        Ok(resp)
    }
}

impl McpTransport for HttpTransport {
    fn request(&mut self, method: &str, params: Value) -> Result<Value, String> {
        let id = self.next_id;
        self.next_id += 1;
        let payload = json!({
            "jsonrpc": "2.0",
            "id": id,
            "method": method,
            "params": params,
        });
        let mut resp = self.send_post(&payload)?;
        let status = resp.status().as_u16();
        let content_type = resp
            .headers()
            .get("content-type")
            .and_then(|v| v.to_str().ok())
            .unwrap_or("")
            .to_ascii_lowercase();

        if status >= 400 {
            let err_body = resp.body_mut().read_to_string().unwrap_or_default();
            let preview: String = err_body.chars().take(200).collect();
            return Err(format!("MCP HTTP {status}: {preview}"));
        }

        if content_type.contains("text/event-stream") {
            let mut matched: Option<Value> = None;
            let reader = resp.body_mut().as_reader();
            read_sse_stream(reader, &|| false, |_event, data| {
                let trimmed = data.trim();
                if trimmed.is_empty() {
                    return Ok(true);
                }
                if let Ok(val) = serde_json::from_str::<Value>(trimmed)
                    && jsonrpc_id_matches(&val, id)
                {
                    matched = Some(val);
                    return Ok(false);
                }
                Ok(true)
            })?;
            let val = matched.ok_or_else(|| {
                format!("MCP SSE stream ended without response for request id {id}")
            })?;
            unwrap_jsonrpc_result(val)
        } else {
            let text = resp
                .body_mut()
                .read_to_string()
                .map_err(|e| format!("MCP HTTP read error: {e}"))?;
            let val: Value = serde_json::from_str(&text)
                .map_err(|e| format!("invalid JSON-RPC response from MCP server: {e}"))?;
            unwrap_jsonrpc_result(val)
        }
    }

    fn notify(&mut self, method: &str, params: Value) -> Result<(), String> {
        let payload = json!({
            "jsonrpc": "2.0",
            "method": method,
            "params": params,
        });
        let mut resp = self.send_post(&payload)?;
        let status = resp.status().as_u16();
        let _ = resp.body_mut().read_to_string();
        if status >= 400 {
            return Err(format!("MCP notification HTTP {status}"));
        }
        Ok(())
    }
}

fn jsonrpc_id_matches(val: &Value, expected_id: u64) -> bool {
    val.get("id").and_then(Value::as_u64) == Some(expected_id)
}

fn unwrap_jsonrpc_result(val: Value) -> Result<Value, String> {
    if let Some(err) = val.get("error") {
        let code = err.get("code").and_then(Value::as_i64).unwrap_or(-1);
        let msg = err
            .get("message")
            .and_then(Value::as_str)
            .unwrap_or("unknown MCP error");
        return Err(format!("MCP error ({code}): {msg}"));
    }
    Ok(val.get("result").cloned().unwrap_or(Value::Null))
}

struct ConnectedMcpServer {
    transport: Arc<Mutex<Box<dyn McpTransport>>>,
    tools: Vec<McpToolSpec>,
}

/// Manages connected MCP servers, their health statuses, and discovered tool specs.
pub struct McpManager {
    servers: Vec<ConnectedMcpServer>,
    statuses: Vec<McpServerStatus>,
}

impl McpManager {
    pub fn connect(config: &McpConfig) -> Self {
        let mut servers = Vec::new();
        let mut statuses = Vec::new();

        for (name, server_cfg) in &config.servers {
            if !server_cfg.enabled {
                continue;
            }
            let transport_label = server_cfg.transport_label().to_string();
            let conn_res = connect_single_server(name, server_cfg);
            match conn_res {
                Ok(connected) => {
                    statuses.push(McpServerStatus {
                        name: name.clone(),
                        transport: transport_label,
                        connected: true,
                        tool_count: connected.tools.len(),
                        error: None,
                    });
                    servers.push(connected);
                }
                Err(err) => {
                    statuses.push(McpServerStatus {
                        name: name.clone(),
                        transport: transport_label,
                        connected: false,
                        tool_count: 0,
                        error: Some(err),
                    });
                }
            }
        }

        Self { servers, statuses }
    }

    pub fn statuses(&self) -> &[McpServerStatus] {
        &self.statuses
    }

    pub fn tool_specs(&self) -> Vec<McpToolSpec> {
        self.servers
            .iter()
            .flat_map(|s| s.tools.iter().cloned())
            .collect()
    }
}

fn connect_single_server(
    name: &str,
    cfg: &McpServerConfig,
) -> Result<ConnectedMcpServer, String> {
    let mut transport: Box<dyn McpTransport> = match cfg.transport_label() {
        "stdio" => Box::new(StdioTransport::spawn(cfg)?),
        "http" => Box::new(HttpTransport::new(cfg)?),
        _ => {
            return Err(format!(
                "MCP server '{name}' must define either 'command' or 'url'"
            ));
        }
    };

    let init_params = json!({
        "protocolVersion": MCP_PROTOCOL_VERSION,
        "capabilities": {},
        "clientInfo": {
            "name": "athena",
            "version": env!("CARGO_PKG_VERSION"),
        }
    });
    let _ = transport.request("initialize", init_params)?;
    let _ = transport.notify("notifications/initialized", json!({}));

    let mut tools = Vec::new();
    let mut cursor: Option<String> = None;
    let safe_server = sanitize_ident(name);

    for _ in 0..MAX_LIST_PAGES {
        if tools.len() >= MAX_TOOLS_PER_SERVER {
            break;
        }
        let params = match &cursor {
            Some(c) => json!({ "cursor": c }),
            None => json!({}),
        };
        let result = transport.request("tools/list", params)?;
        if let Some(arr) = result.get("tools").and_then(Value::as_array) {
            for item in arr {
                if tools.len() >= MAX_TOOLS_PER_SERVER {
                    break;
                }
                let Some(orig_name) = item.get("name").and_then(Value::as_str) else {
                    continue;
                };
                let desc = item
                    .get("description")
                    .and_then(Value::as_str)
                    .unwrap_or("MCP tool")
                    .to_string();
                let schema = item
                    .get("inputSchema")
                    .filter(|v| v.is_object())
                    .map(|v| serde_json::to_string(v).unwrap_or_else(|_| default_schema()))
                    .unwrap_or_else(default_schema);
                let read_only = item
                    .get("annotations")
                    .and_then(|a| a.get("readOnlyHint"))
                    .and_then(Value::as_bool)
                    .unwrap_or(false);
                let risk = if read_only {
                    ToolRisk::ReadOnly
                } else {
                    ToolRisk::Sensitive
                };
                tools.push(McpToolSpec {
                    server_name: name.to_string(),
                    original_name: orig_name.to_string(),
                    qualified_name: format!("mcp__{safe_server}__{}", sanitize_ident(orig_name)),
                    description: format!("[MCP:{name}] {desc}"),
                    parameters: schema,
                    risk,
                });
            }
        }
        match result
            .get("nextCursor")
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty())
        {
            Some(next) => cursor = Some(next.to_string()),
            None => break,
        }
    }

    Ok(ConnectedMcpServer {
        transport: Arc::new(Mutex::new(transport)),
        tools,
    })
}

struct McpTool {
    spec: McpToolSpec,
    transport: Arc<Mutex<Box<dyn McpTransport>>>,
}

impl Tool for McpTool {
    fn name(&self) -> &str {
        &self.spec.qualified_name
    }

    fn description(&self) -> &str {
        &self.spec.description
    }

    fn risk(&self) -> ToolRisk {
        self.spec.risk
    }

    fn parameters(&self) -> &str {
        &self.spec.parameters
    }

    fn execute(&self, args: &str) -> Result<String, String> {
        let trimmed = args.trim();
        let arguments = if trimmed.is_empty() {
            json!({})
        } else {
            match serde_json::from_str::<Value>(trimmed) {
                Ok(Value::Object(map)) => Value::Object(map),
                Ok(Value::Null) => json!({}),
                Ok(other) => json!({ "input": other }),
                Err(_) => json!({ "input": args }),
            }
        };

        let params = json!({
            "name": self.spec.original_name,
            "arguments": arguments,
        });
        let result = {
            let mut guard = self
                .transport
                .lock()
                .map_err(|_| "MCP transport lock poisoned".to_string())?;
            guard.request("tools/call", params)?
        };

        format_mcp_tool_result(&result)
    }
}

/// Registers every discovered MCP tool into `registry` and returns the count registered.
pub fn register_mcp_tools(registry: &mut ToolRegistry, manager: &McpManager) -> usize {
    let mut count = 0usize;
    for server in &manager.servers {
        for spec in &server.tools {
            registry.register(McpTool {
                spec: spec.clone(),
                transport: Arc::clone(&server.transport),
            });
            count += 1;
        }
    }
    count
}

fn format_mcp_tool_result(result: &Value) -> Result<String, String> {
    let is_error = result
        .get("isError")
        .and_then(Value::as_bool)
        .unwrap_or(false);
    let mut parts = Vec::new();
    if let Some(content) = result.get("content").and_then(Value::as_array) {
        for item in content {
            match item.get("type").and_then(Value::as_str).unwrap_or("") {
                "text" => {
                    if let Some(t) = item.get("text").and_then(Value::as_str) {
                        parts.push(t.to_string());
                    }
                }
                "resource" => {
                    if let Some(res) = item.get("resource") {
                        if let Some(t) = res.get("text").and_then(Value::as_str) {
                            parts.push(t.to_string());
                        } else if let Some(uri) = res.get("uri").and_then(Value::as_str) {
                            parts.push(format!("[resource: {uri}]"));
                        }
                    }
                }
                "image" => {
                    let mime = item
                        .get("mimeType")
                        .and_then(Value::as_str)
                        .unwrap_or("image/*");
                    parts.push(format!("[image: {mime}]"));
                }
                other => {
                    if let Ok(s) = serde_json::to_string(item) {
                        parts.push(format!("[{other}] {s}"));
                    }
                }
            }
        }
    }

    let mut text = if parts.is_empty() {
        serde_json::to_string(result).unwrap_or_default()
    } else {
        parts.join("\n")
    };

    if text.len() > MAX_MCP_OUTPUT_BYTES {
        let mut end = MAX_MCP_OUTPUT_BYTES;
        while end > 0 && !text.is_char_boundary(end) {
            end -= 1;
        }
        let total = text.len();
        text.truncate(end);
        text.push_str(&format!(
            "\n... [truncated after {MAX_MCP_OUTPUT_BYTES} bytes, total {total} bytes]"
        ));
    }

    if is_error {
        Err(text)
    } else {
        Ok(text)
    }
}

fn sanitize_ident(raw: &str) -> String {
    let mut out = String::new();
    for ch in raw.chars() {
        if ch.is_ascii_alphanumeric() || ch == '_' || ch == '-' {
            out.push(ch.to_ascii_lowercase());
        } else {
            out.push('_');
        }
    }
    if out.is_empty() {
        "tool".to_string()
    } else {
        out
    }
}

fn default_schema() -> String {
    r#"{"type":"object","properties":{}}"#.to_string()
}
