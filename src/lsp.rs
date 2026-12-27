use std::collections::{BTreeMap, BTreeSet};
use std::env;
use std::fs;
use std::io::{BufRead, BufReader, Write};
use std::path::{Path, PathBuf};
use std::process::{Child, ChildStdin, Command, Stdio};
use std::sync::mpsc::{self, Receiver, RecvTimeoutError};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use crate::tool::{FnTool, ToolRegistry};
use crate::workspace::Workspace;

const MAX_CONFIG_BYTES: usize = 256 * 1024;
const MAX_REQUEST_TIMEOUT: Duration = Duration::from_secs(15);
const INIT_TIMEOUT: Duration = Duration::from_secs(20);
const MAX_REFERENCES: usize = 100;
const MAX_SYMBOLS: usize = 120;
const MAX_DIAGNOSTICS: usize = 100;
const MAX_HOVER_CHARS: usize = 8_000;
const MAX_SNIPPET_CHARS: usize = 200;

fn default_enabled() -> bool {
    true
}

/// Configuration for a single stdio Language Server Protocol (LSP) server.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LspServerConfig {
    pub command: String,
    #[serde(default)]
    pub args: Vec<String>,
    #[serde(default)]
    pub extensions: Vec<String>,
    #[serde(rename = "languageId", default)]
    pub language_id: String,
    #[serde(default)]
    pub env: BTreeMap<String, String>,
    #[serde(default = "default_enabled")]
    pub enabled: bool,
}

impl LspServerConfig {
    pub fn matches_extension(&self, ext: &str) -> bool {
        let lower = ext.trim_start_matches('.').to_ascii_lowercase();
        self.extensions
            .iter()
            .any(|e| e.trim_start_matches('.').eq_ignore_ascii_case(&lower))
    }

    fn language_id_for_path(&self, path: &Path) -> String {
        if let Some(ext) = path.extension().and_then(|e| e.to_str()) {
            match ext.to_ascii_lowercase().as_str() {
                "js" | "mjs" | "cjs" => return "javascript".to_string(),
                "jsx" => return "javascriptreact".to_string(),
                "tsx" => return "typescriptreact".to_string(),
                "c" | "h" => return "c".to_string(),
                "cc" | "cpp" | "cxx" | "hpp" | "hh" | "hxx" => return "cpp".to_string(),
                _ => {}
            }
        }
        if !self.language_id.trim().is_empty() {
            self.language_id.trim().to_string()
        } else {
            "plaintext".to_string()
        }
    }
}

/// Merged built-in + global + workspace LSP server configuration (`lspServers` schema).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct LspConfig {
    #[serde(rename = "lspServers", default)]
    pub servers: BTreeMap<String, LspServerConfig>,
}

impl LspConfig {
    pub fn built_in_defaults() -> Self {
        let mut servers = BTreeMap::new();
        servers.insert(
            "rust".to_string(),
            LspServerConfig {
                command: "rust-analyzer".to_string(),
                args: Vec::new(),
                extensions: vec!["rs".to_string()],
                language_id: "rust".to_string(),
                env: BTreeMap::new(),
                enabled: true,
            },
        );
        servers.insert(
            "typescript".to_string(),
            LspServerConfig {
                command: "typescript-language-server".to_string(),
                args: vec!["--stdio".to_string()],
                extensions: vec![
                    "ts".to_string(),
                    "tsx".to_string(),
                    "js".to_string(),
                    "jsx".to_string(),
                    "mts".to_string(),
                    "cts".to_string(),
                ],
                language_id: "typescript".to_string(),
                env: BTreeMap::new(),
                enabled: true,
            },
        );
        servers.insert(
            "python".to_string(),
            LspServerConfig {
                command: "pyright-langserver".to_string(),
                args: vec!["--stdio".to_string()],
                extensions: vec!["py".to_string()],
                language_id: "python".to_string(),
                env: BTreeMap::new(),
                enabled: true,
            },
        );
        servers.insert(
            "go".to_string(),
            LspServerConfig {
                command: "gopls".to_string(),
                args: Vec::new(),
                extensions: vec!["go".to_string()],
                language_id: "go".to_string(),
                env: BTreeMap::new(),
                enabled: true,
            },
        );
        servers.insert(
            "c_cpp".to_string(),
            LspServerConfig {
                command: "clangd".to_string(),
                args: Vec::new(),
                extensions: vec![
                    "c".to_string(),
                    "h".to_string(),
                    "cc".to_string(),
                    "cpp".to_string(),
                    "hpp".to_string(),
                ],
                language_id: "cpp".to_string(),
                env: BTreeMap::new(),
                enabled: true,
            },
        );
        Self { servers }
    }

    /// Loads built-in defaults merged with global (`$ATHENA_HOME/lsp.json` or `~/.athena/lsp.json`)
    /// and workspace (`<workspace>/.athena/lsp.json`), where later layers override earlier ones
    /// and `enabled: false` disables/removes that server.
    pub fn for_workspace(workspace_root: impl AsRef<Path>) -> Self {
        let global_dir = env::var_os("ATHENA_HOME")
            .filter(|v| !v.is_empty())
            .map(PathBuf::from)
            .or_else(|| env::var_os("HOME").map(|h| PathBuf::from(h).join(".athena")));
        Self::load(workspace_root, global_dir.as_deref())
    }

    pub fn load(workspace_root: impl AsRef<Path>, global_dir: Option<&Path>) -> Self {
        let mut merged = Self::built_in_defaults().servers;

        if let Some(gdir) = global_dir
            && let Some(cfg) = read_lsp_config_file(gdir, "lsp.json")
        {
            apply_lsp_layer(&mut merged, cfg.servers);
        }

        let ws_athena = workspace_root.as_ref().join(".athena");
        if let Some(cfg) = read_lsp_config_file(&ws_athena, "lsp.json") {
            apply_lsp_layer(&mut merged, cfg.servers);
        }

        Self { servers: merged }
    }

    pub fn server_for_path(&self, path: &Path) -> Option<(&str, &LspServerConfig)> {
        let ext = path.extension().and_then(|e| e.to_str())?;
        self.servers
            .iter()
            .find(|(_, cfg)| cfg.enabled && cfg.matches_extension(ext))
            .map(|(name, cfg)| (name.as_str(), cfg))
    }
}

fn apply_lsp_layer(
    target: &mut BTreeMap<String, LspServerConfig>,
    layer: BTreeMap<String, LspServerConfig>,
) {
    for (name, server) in layer {
        if server.enabled && !server.command.trim().is_empty() {
            target.insert(name, expand_server_env(server));
        } else {
            target.remove(&name);
        }
    }
}

fn read_lsp_config_file(base_dir: &Path, filename: &str) -> Option<LspConfig> {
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
    serde_json::from_str::<LspConfig>(&raw).ok()
}

fn expand_server_env(mut server: LspServerConfig) -> LspServerConfig {
    for val in server.env.values_mut() {
        *val = crate::mcp::expand_env_vars(val);
    }
    server
}

/// Converts a filesystem path into a percent-encoded `file://` URI.
pub fn path_to_file_uri(path: &Path) -> String {
    let abs = if path.is_absolute() {
        path.to_path_buf()
    } else {
        env::current_dir().unwrap_or_default().join(path)
    };
    let raw = abs.to_string_lossy();
    let mut encoded = String::with_capacity(raw.len() + 16);
    encoded.push_str("file://");
    if !raw.starts_with('/') {
        encoded.push('/');
    }
    for byte in raw.as_bytes() {
        match *byte {
            b'A'..=b'Z'
            | b'a'..=b'z'
            | b'0'..=b'9'
            | b'/'
            | b'-'
            | b'.'
            | b'_'
            | b'~'
            | b':' => encoded.push(*byte as char),
            _ => encoded.push_str(&format!("%{byte:02X}")),
        }
    }
    encoded
}

/// Converts a `file://` URI back into a local filesystem `PathBuf`.
pub fn file_uri_to_path(uri: &str) -> Option<PathBuf> {
    let rest = uri
        .strip_prefix("file://localhost")
        .or_else(|| uri.strip_prefix("file://"))?;
    let mut out = Vec::with_capacity(rest.len());
    let bytes = rest.as_bytes();
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%'
            && i + 2 < bytes.len()
            && let (Some(hi), Some(lo)) = (hex_val(bytes[i + 1]), hex_val(bytes[i + 2]))
        {
            out.push((hi << 4) | lo);
            i += 3;
            continue;
        }
        out.push(bytes[i]);
        i += 1;
    }
    let decoded = String::from_utf8(out).ok()?;
    Some(PathBuf::from(decoded))
}

fn hex_val(b: u8) -> Option<u8> {
    match b {
        b'0'..=b'9' => Some(b - b'0'),
        b'a'..=b'f' => Some(b - b'a' + 10),
        b'A'..=b'F' => Some(b - b'A' + 10),
        _ => None,
    }
}

fn write_lsp_message(stdin: &mut ChildStdin, payload: &Value) -> Result<(), String> {
    let body = serde_json::to_vec(payload).map_err(|e| format!("LSP JSON encode error: {e}"))?;
    write!(stdin, "Content-Length: {}\r\n\r\n", body.len())
        .map_err(|e| format!("LSP header write error: {e}"))?;
    stdin
        .write_all(&body)
        .map_err(|e| format!("LSP body write error: {e}"))?;
    stdin
        .flush()
        .map_err(|e| format!("LSP flush error: {e}"))
}

fn read_lsp_message<R: BufRead>(reader: &mut R) -> Option<Value> {
    let mut content_length: Option<usize> = None;
    let mut line = String::new();
    loop {
        line.clear();
        let n = reader.read_line(&mut line).ok()?;
        if n == 0 {
            return None;
        }
        let trimmed = line.trim_end_matches(['\r', '\n']);
        if trimmed.is_empty() {
            break;
        }
        if let Some((key, val)) = trimmed.split_once(':')
            && key.trim().eq_ignore_ascii_case("content-length")
        {
            content_length = val.trim().parse::<usize>().ok();
        }
    }
    let len = content_length?;
    if len == 0 || len > 32 * 1024 * 1024 {
        return None;
    }
    let mut buf = vec![0u8; len];
    reader.read_exact(&mut buf).ok()?;
    serde_json::from_slice::<Value>(&buf).ok()
}

struct LspClient {
    name: String,
    child: Child,
    stdin: Option<ChildStdin>,
    rx: Receiver<Value>,
    next_id: u64,
    opened_docs: BTreeMap<PathBuf, (i32, String)>,
    diagnostics: BTreeMap<String, Vec<Value>>,
    supports_pull_diagnostics: bool,
    initialized: bool,
}

impl LspClient {
    fn spawn(name: &str, cfg: &LspServerConfig, workspace_root: &Path) -> Result<Self, String> {
        let program = cfg.command.trim();
        if program.is_empty() {
            return Err(format!("LSP server '{name}' has empty command"));
        }
        let mut cmd = Command::new(program);
        cmd.args(&cfg.args)
            .current_dir(workspace_root)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null());
        for (k, v) in &cfg.env {
            cmd.env(k, v);
        }
        let mut child = cmd.spawn().map_err(|e| {
            format!(
                "LSP server '{name}' ('{program}') failed to start: {e}. Install '{program}' or configure .athena/lsp.json."
            )
        })?;
        let stdin = child
            .stdin
            .take()
            .ok_or_else(|| format!("LSP server '{name}' stdin unavailable"))?;
        let stdout = child
            .stdout
            .take()
            .ok_or_else(|| format!("LSP server '{name}' stdout unavailable"))?;

        let (tx, rx) = mpsc::channel();
        thread::spawn(move || {
            let mut reader = BufReader::new(stdout);
            while let Some(msg) = read_lsp_message(&mut reader) {
                if tx.send(msg).is_err() {
                    break;
                }
            }
        });

        let mut client = Self {
            name: name.to_string(),
            child,
            stdin: Some(stdin),
            rx,
            next_id: 1,
            opened_docs: BTreeMap::new(),
            diagnostics: BTreeMap::new(),
            supports_pull_diagnostics: false,
            initialized: false,
        };
        client.initialize(workspace_root)?;
        Ok(client)
    }

    fn initialize(&mut self, workspace_root: &Path) -> Result<(), String> {
        let root_uri = path_to_file_uri(workspace_root);
        let ws_name = workspace_root
            .file_name()
            .map(|n| n.to_string_lossy().to_string())
            .unwrap_or_else(|| "workspace".to_string());
        let params = json!({
            "processId": std::process::id(),
            "rootUri": root_uri,
            "workspaceFolders": [{ "uri": root_uri, "name": ws_name }],
            "capabilities": {
                "textDocument": {
                    "definition": { "linkSupport": true },
                    "references": {},
                    "hover": { "contentFormat": ["markdown", "plaintext"] },
                    "documentSymbol": { "hierarchicalDocumentSymbolSupport": true },
                    "publishDiagnostics": { "relatedInformation": false },
                    "diagnostic": {}
                },
                "workspace": {
                    "symbol": {}
                }
            }
        });
        let result = self.request_with_timeout("initialize", params, INIT_TIMEOUT)?;
        self.supports_pull_diagnostics = result
            .get("capabilities")
            .and_then(|c| c.get("diagnosticProvider"))
            .is_some_and(|v| !v.is_null() && v.as_bool() != Some(false));
        self.notify("initialized", json!({}))?;
        self.initialized = true;
        Ok(())
    }

    fn notify(&mut self, method: &str, params: Value) -> Result<(), String> {
        let payload = json!({
            "jsonrpc": "2.0",
            "method": method,
            "params": params,
        });
        let stdin = self
            .stdin
            .as_mut()
            .ok_or_else(|| format!("LSP server '{}' stdin closed", self.name))?;
        write_lsp_message(stdin, &payload)
    }

    fn send_response(&mut self, id: Value, result: Value) -> Result<(), String> {
        let payload = json!({
            "jsonrpc": "2.0",
            "id": id,
            "result": result,
        });
        let stdin = self
            .stdin
            .as_mut()
            .ok_or_else(|| format!("LSP server '{}' stdin closed", self.name))?;
        write_lsp_message(stdin, &payload)
    }

    fn request(&mut self, method: &str, params: Value) -> Result<Value, String> {
        self.request_with_timeout(method, params, MAX_REQUEST_TIMEOUT)
    }

    fn request_with_timeout(
        &mut self,
        method: &str,
        params: Value,
        timeout: Duration,
    ) -> Result<Value, String> {
        let id = self.next_id;
        self.next_id += 1;
        let payload = json!({
            "jsonrpc": "2.0",
            "id": id,
            "method": method,
            "params": params,
        });
        let stdin = self
            .stdin
            .as_mut()
            .ok_or_else(|| format!("LSP server '{}' stdin closed", self.name))?;
        write_lsp_message(stdin, &payload)?;

        let deadline = Instant::now() + timeout;
        loop {
            let now = Instant::now();
            if now >= deadline {
                return Err(format!(
                    "LSP server '{}' timed out waiting for '{method}'",
                    self.name
                ));
            }
            let remaining = deadline - now;
            match self.rx.recv_timeout(remaining) {
                Ok(msg) => {
                    if let Some(res) = self.handle_incoming(msg, Some(id))? {
                        return res;
                    }
                }
                Err(RecvTimeoutError::Timeout) => {
                    return Err(format!(
                        "LSP server '{}' timed out waiting for '{method}'",
                        self.name
                    ));
                }
                Err(RecvTimeoutError::Disconnected) => {
                    return Err(format!("LSP server '{}' closed stdout", self.name));
                }
            }
        }
    }

    fn handle_incoming(
        &mut self,
        msg: Value,
        expected_id: Option<u64>,
    ) -> Result<Option<Result<Value, String>>, String> {
        let method = msg.get("method").and_then(Value::as_str);
        let id = msg.get("id");

        // Server-to-client request: reply immediately with null so the server never stalls.
        if let (Some(req_id), Some(_)) = (id, method) {
            let _ = self.send_response(req_id.clone(), Value::Null);
            return Ok(None);
        }

        // Notification from server.
        if let Some(m) = method {
            if m == "textDocument/publishDiagnostics"
                && let Some(params) = msg.get("params")
                && let Some(uri) = params.get("uri").and_then(Value::as_str)
            {
                let items = params
                    .get("diagnostics")
                    .and_then(Value::as_array)
                    .cloned()
                    .unwrap_or_default();
                self.diagnostics.insert(uri.to_string(), items);
            }
            return Ok(None);
        }

        // Response matching our pending request id.
        if let (Some(target), Some(resp_id)) = (expected_id, id)
            && jsonrpc_id_matches(resp_id, target)
        {
            if let Some(err) = msg.get("error") {
                let text = err
                    .get("message")
                    .and_then(Value::as_str)
                    .unwrap_or("unknown LSP error");
                return Ok(Some(Err(format!("LSP error from '{}': {text}", self.name))));
            }
            let result = msg.get("result").cloned().unwrap_or(Value::Null);
            return Ok(Some(Ok(result)));
        }

        Ok(None)
    }

    fn drain_notifications_for_uri(&mut self, uri: &str, wait_ms: u64) {
        let deadline = Instant::now() + Duration::from_millis(wait_ms);
        loop {
            let now = Instant::now();
            if now >= deadline {
                break;
            }
            let remaining = (deadline - now).min(Duration::from_millis(100));
            match self.rx.recv_timeout(remaining) {
                Ok(msg) => {
                    let is_target_diag = msg.get("method").and_then(Value::as_str)
                        == Some("textDocument/publishDiagnostics")
                        && msg
                            .get("params")
                            .and_then(|p| p.get("uri"))
                            .and_then(Value::as_str)
                            == Some(uri);
                    let _ = self.handle_incoming(msg, None);
                    if is_target_diag {
                        // Briefly drain any trailing notifications without blocking long.
                        while let Ok(extra) = self.rx.try_recv() {
                            let _ = self.handle_incoming(extra, None);
                        }
                        break;
                    }
                }
                Err(RecvTimeoutError::Timeout) => {}
                Err(RecvTimeoutError::Disconnected) => break,
            }
        }
    }

    fn sync_document(&mut self, abs_path: &Path, lang_id: &str) -> Result<(String, bool), String> {
        let content = fs::read_to_string(abs_path)
            .map_err(|e| format!("failed to read {}: {e}", abs_path.display()))?;
        let uri = path_to_file_uri(abs_path);
        match self.opened_docs.get(abs_path).cloned() {
            None => {
                self.notify(
                    "textDocument/didOpen",
                    json!({
                        "textDocument": {
                            "uri": uri,
                            "languageId": lang_id,
                            "version": 1,
                            "text": content,
                        }
                    }),
                )?;
                self.opened_docs.insert(abs_path.to_path_buf(), (1, content));
                Ok((uri, true))
            }
            Some((ver, prev)) if prev != content => {
                let next_ver = ver + 1;
                self.notify(
                    "textDocument/didChange",
                    json!({
                        "textDocument": {
                            "uri": uri,
                            "version": next_ver,
                        },
                        "contentChanges": [{ "text": content }],
                    }),
                )?;
                self.opened_docs
                    .insert(abs_path.to_path_buf(), (next_ver, content));
                Ok((uri, true))
            }
            Some(_) => Ok((uri, false)),
        }
    }
}

impl Drop for LspClient {
    fn drop(&mut self) {
        if self.initialized {
            let _ = self.request_with_timeout("shutdown", Value::Null, Duration::from_millis(300));
            let _ = self.notify("exit", Value::Null);
        }
        self.stdin.take();
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

fn jsonrpc_id_matches(val: &Value, expected: u64) -> bool {
    match val {
        Value::Number(n) => n.as_u64() == Some(expected),
        Value::String(s) => s.parse::<u64>().ok() == Some(expected),
        _ => false,
    }
}

/// Manages lazily spawned, cached LSP clients scoped to a single workspace.
pub struct LspManager {
    workspace_root: PathBuf,
    config: LspConfig,
    clients: Mutex<BTreeMap<String, Arc<Mutex<LspClient>>>>,
}

impl LspManager {
    pub fn new(workspace_root: impl Into<PathBuf>, config: LspConfig) -> Self {
        Self {
            workspace_root: workspace_root.into(),
            config,
            clients: Mutex::new(BTreeMap::new()),
        }
    }

    pub fn for_workspace(workspace_root: impl AsRef<Path>) -> Self {
        let root = workspace_root.as_ref().to_path_buf();
        let config = LspConfig::for_workspace(&root);
        Self::new(root, config)
    }

    pub fn config(&self) -> &LspConfig {
        &self.config
    }

    fn get_or_spawn_for_path(
        &self,
        abs_path: &Path,
    ) -> Result<(Arc<Mutex<LspClient>>, String), String> {
        let (server_name, cfg) = self.config.server_for_path(abs_path).ok_or_else(|| {
            let ext = abs_path
                .extension()
                .and_then(|e| e.to_str())
                .unwrap_or("(none)");
            format!("no LSP server configured for file extension '.{ext}'")
        })?;
        let lang_id = cfg.language_id_for_path(abs_path);
        let client = self.get_or_spawn_by_name(server_name, cfg)?;
        Ok((client, lang_id))
    }

    fn get_or_spawn_by_name(
        &self,
        name: &str,
        cfg: &LspServerConfig,
    ) -> Result<Arc<Mutex<LspClient>>, String> {
        let mut guard = self
            .clients
            .lock()
            .map_err(|_| "LSP manager lock poisoned".to_string())?;
        if let Some(existing) = guard.get(name) {
            return Ok(Arc::clone(existing));
        }
        let client = LspClient::spawn(name, cfg, &self.workspace_root)?;
        let arc = Arc::new(Mutex::new(client));
        guard.insert(name.to_string(), Arc::clone(&arc));
        Ok(arc)
    }

    fn active_clients(&self) -> Vec<(String, Arc<Mutex<LspClient>>)> {
        let Ok(guard) = self.clients.lock() else {
            return Vec::new();
        };
        guard
            .iter()
            .map(|(k, v)| (k.clone(), Arc::clone(v)))
            .collect()
    }

    fn ensure_clients_for_workspace_query(&self) -> Vec<(String, Arc<Mutex<LspClient>>)> {
        let active = self.active_clients();
        if !active.is_empty() {
            return active;
        }
        // Try spawning configured servers whose matching files exist at top level or first few dirs.
        let mut spawned = Vec::new();
        let exts = collect_sample_extensions(&self.workspace_root);
        for (name, cfg) in &self.config.servers {
            if !cfg.enabled {
                continue;
            }
            let relevant = cfg
                .extensions
                .iter()
                .any(|e| exts.contains(&e.trim_start_matches('.').to_ascii_lowercase()));
            if relevant && let Ok(client) = self.get_or_spawn_by_name(name, cfg) {
                spawned.push((name.clone(), client));
            }
        }
        spawned
    }

    fn call_definition(
        &self,
        ws: &Workspace,
        rel_path: &str,
        line: u64,
        character: u64,
    ) -> Result<String, String> {
        let abs = resolve_existing_file(ws, rel_path)?;
        let (client_arc, lang_id) = self.get_or_spawn_for_path(&abs)?;
        let mut client = client_arc
            .lock()
            .map_err(|_| "LSP client lock poisoned".to_string())?;
        let (uri, _) = client.sync_document(&abs, &lang_id)?;
        let params = text_doc_position_params(&uri, line, character);
        let result = client.request("textDocument/definition", params)?;
        let locations = extract_locations(&result);
        if locations.is_empty() {
            return Ok(format!("No definition found at {rel_path}:{line}:{character}."));
        }
        Ok(format_locations(ws, &locations, "Definition(s)"))
    }

    fn call_references(
        &self,
        ws: &Workspace,
        rel_path: &str,
        line: u64,
        character: u64,
        include_declaration: bool,
    ) -> Result<String, String> {
        let abs = resolve_existing_file(ws, rel_path)?;
        let (client_arc, lang_id) = self.get_or_spawn_for_path(&abs)?;
        let mut client = client_arc
            .lock()
            .map_err(|_| "LSP client lock poisoned".to_string())?;
        let (uri, _) = client.sync_document(&abs, &lang_id)?;
        let params = json!({
            "textDocument": { "uri": uri },
            "position": {
                "line": line.saturating_sub(1),
                "character": character.saturating_sub(1),
            },
            "context": { "includeDeclaration": include_declaration }
        });
        let result = client.request("textDocument/references", params)?;
        let locations = extract_locations(&result);
        if locations.is_empty() {
            return Ok(format!("No references found at {rel_path}:{line}:{character}."));
        }
        Ok(format_locations(ws, &locations, "Reference(s)"))
    }

    fn call_hover(
        &self,
        ws: &Workspace,
        rel_path: &str,
        line: u64,
        character: u64,
    ) -> Result<String, String> {
        let abs = resolve_existing_file(ws, rel_path)?;
        let (client_arc, lang_id) = self.get_or_spawn_for_path(&abs)?;
        let mut client = client_arc
            .lock()
            .map_err(|_| "LSP client lock poisoned".to_string())?;
        let (uri, _) = client.sync_document(&abs, &lang_id)?;
        let params = text_doc_position_params(&uri, line, character);
        let result = client.request("textDocument/hover", params)?;
        let text = format_hover_result(&result);
        if text.is_empty() {
            return Ok(format!("No hover information at {rel_path}:{line}:{character}."));
        }
        Ok(truncate_chars(&text, MAX_HOVER_CHARS))
    }

    fn call_document_symbols(&self, ws: &Workspace, rel_path: &str) -> Result<String, String> {
        let abs = resolve_existing_file(ws, rel_path)?;
        let (client_arc, lang_id) = self.get_or_spawn_for_path(&abs)?;
        let mut client = client_arc
            .lock()
            .map_err(|_| "LSP client lock poisoned".to_string())?;
        let (uri, _) = client.sync_document(&abs, &lang_id)?;
        let result = client.request(
            "textDocument/documentSymbol",
            json!({ "textDocument": { "uri": uri } }),
        )?;
        let mut lines = Vec::new();
        if let Some(arr) = result.as_array() {
            for item in arr {
                if lines.len() >= MAX_SYMBOLS {
                    break;
                }
                collect_symbol_lines(ws, item, 0, &mut lines);
            }
        }
        if lines.is_empty() {
            return Ok(format!("No symbols found in {rel_path}."));
        }
        let truncated = if lines.len() >= MAX_SYMBOLS {
            format!("\n... [truncated at {MAX_SYMBOLS} symbols]")
        } else {
            String::new()
        };
        Ok(format!(
            "Symbols in {rel_path} ({}):\n{}{truncated}",
            lines.len(),
            lines.join("\n")
        ))
    }

    fn call_workspace_symbols(&self, ws: &Workspace, query: &str) -> Result<String, String> {
        let clients = self.ensure_clients_for_workspace_query();
        if clients.is_empty() {
            return Err(
                "no active LSP server available for workspace symbol search; pass 'path' first or install a language server"
                    .to_string(),
            );
        }
        let mut lines = Vec::new();
        let mut errors = Vec::new();
        for (name, client_arc) in clients {
            let Ok(mut client) = client_arc.lock() else {
                continue;
            };
            match client.request("workspace/symbol", json!({ "query": query })) {
                Ok(val) => {
                    if let Some(arr) = val.as_array() {
                        for item in arr {
                            if lines.len() >= MAX_SYMBOLS {
                                break;
                            }
                            collect_symbol_lines(ws, item, 0, &mut lines);
                        }
                    }
                }
                Err(err) => errors.push(format!("{name}: {err}")),
            }
        }
        if lines.is_empty() {
            if !errors.is_empty() {
                return Err(errors.join("; "));
            }
            return Ok(format!("No workspace symbols matching '{query}'."));
        }
        Ok(format!(
            "Workspace symbols matching '{query}' ({}):\n{}",
            lines.len(),
            lines.join("\n")
        ))
    }

    fn call_diagnostics(
        &self,
        ws: &Workspace,
        rel_path: &str,
        wait_ms: u64,
    ) -> Result<String, String> {
        let abs = resolve_existing_file(ws, rel_path)?;
        let (client_arc, lang_id) = self.get_or_spawn_for_path(&abs)?;
        let mut client = client_arc
            .lock()
            .map_err(|_| "LSP client lock poisoned".to_string())?;
        let (uri, changed) = client.sync_document(&abs, &lang_id)?;
        let items = if client.supports_pull_diagnostics {
            let res = client.request(
                "textDocument/diagnostic",
                json!({ "textDocument": { "uri": uri } }),
            )?;
            res.get("items")
                .and_then(Value::as_array)
                .cloned()
                .unwrap_or_default()
        } else {
            if changed || !client.diagnostics.contains_key(&uri) {
                client.drain_notifications_for_uri(&uri, wait_ms.clamp(50, 5_000));
            } else {
                // Drain any immediately queued updates without waiting full duration.
                client.drain_notifications_for_uri(&uri, 50);
            }
            client.diagnostics.get(&uri).cloned().unwrap_or_default()
        };
        if items.is_empty() {
            return Ok(format!("No diagnostics for {rel_path}."));
        }
        let mut lines = Vec::new();
        for item in items.iter().take(MAX_DIAGNOSTICS) {
            lines.push(format_diagnostic(item));
        }
        let suffix = if items.len() > MAX_DIAGNOSTICS {
            format!("\n... [{} more diagnostics omitted]", items.len() - MAX_DIAGNOSTICS)
        } else {
            String::new()
        };
        Ok(format!(
            "Diagnostics for {rel_path} ({}):\n{}{suffix}",
            items.len(),
            lines.join("\n")
        ))
    }
}

/// Registers the 5 read-only, parallel-safe LSP tools bound to `workspace` and `manager`.
pub fn register_lsp_tools(tools: &mut ToolRegistry, workspace: Workspace, manager: Arc<LspManager>) {
    let ws_def = workspace.clone();
    let mgr_def = Arc::clone(&manager);
    tools.register(
        FnTool::new(
            "lsp_definition",
            "Jumps to the symbol definition at a 1-based line and character position using the workspace LSP server.",
            move |args| {
                let (path, line, character) = extract_position_args(args)?;
                mgr_def.call_definition(&ws_def, &path, line, character)
            },
        )
        .parallel_safe()
        .with_parameters(
            r#"{"type":"object","properties":{"path":{"type":"string","description":"Workspace-relative file path"},"line":{"type":"integer","description":"1-based line number"},"character":{"type":"integer","description":"1-based character/column number"}},"required":["path","line","character"]}"#,
        ),
    );

    let ws_ref = workspace.clone();
    let mgr_ref = Arc::clone(&manager);
    tools.register(
        FnTool::new(
            "lsp_references",
            "Finds all semantic references to the symbol at a 1-based line and character position via LSP.",
            move |args| {
                let (path, line, character) = extract_position_args(args)?;
                let include_decl = extract_bool_arg(args, "include_declaration").unwrap_or(true);
                mgr_ref.call_references(&ws_ref, &path, line, character, include_decl)
            },
        )
        .parallel_safe()
        .with_parameters(
            r#"{"type":"object","properties":{"path":{"type":"string","description":"Workspace-relative file path"},"line":{"type":"integer","description":"1-based line number"},"character":{"type":"integer","description":"1-based character/column number"},"include_declaration":{"type":"boolean","description":"Include the symbol declaration in results (default: true)"}},"required":["path","line","character"]}"#,
        ),
    );

    let ws_hov = workspace.clone();
    let mgr_hov = Arc::clone(&manager);
    tools.register(
        FnTool::new(
            "lsp_hover",
            "Returns type signature and documentation hover info for the symbol at a 1-based line and character position via LSP.",
            move |args| {
                let (path, line, character) = extract_position_args(args)?;
                mgr_hov.call_hover(&ws_hov, &path, line, character)
            },
        )
        .parallel_safe()
        .with_parameters(
            r#"{"type":"object","properties":{"path":{"type":"string","description":"Workspace-relative file path"},"line":{"type":"integer","description":"1-based line number"},"character":{"type":"integer","description":"1-based character/column number"}},"required":["path","line","character"]}"#,
        ),
    );

    let ws_sym = workspace.clone();
    let mgr_sym = Arc::clone(&manager);
    tools.register(
        FnTool::new(
            "lsp_symbols",
            "Lists symbols in a file (pass 'path') or searches symbols across the workspace (pass 'query') via LSP.",
            move |args| {
                let path = extract_opt_str_arg(args, "path");
                let query = extract_opt_str_arg(args, "query");
                if let Some(p) = path {
                    mgr_sym.call_document_symbols(&ws_sym, &p)
                } else if let Some(q) = query {
                    mgr_sym.call_workspace_symbols(&ws_sym, &q)
                } else {
                    Err("either 'path' (for document symbols) or 'query' (for workspace symbols) is required".to_string())
                }
            },
        )
        .parallel_safe()
        .with_parameters(
            r#"{"type":"object","properties":{"path":{"type":"string","description":"Workspace-relative file path for document symbols"},"query":{"type":"string","description":"Search query for workspace symbols"}}}"#,
        ),
    );

    let ws_diag = workspace;
    let mgr_diag = manager;
    tools.register(
        FnTool::new(
            "lsp_diagnostics",
            "Fetches compiler/linter diagnostics (errors, warnings, hints) for a file via LSP pull or publishDiagnostics.",
            move |args| {
                let path = extract_opt_str_arg(args, "path")
                    .ok_or_else(|| "missing required 'path' field".to_string())?;
                let wait_ms = extract_u64_arg(args, "wait_ms").unwrap_or(800);
                mgr_diag.call_diagnostics(&ws_diag, &path, wait_ms)
            },
        )
        .parallel_safe()
        .with_parameters(
            r#"{"type":"object","properties":{"path":{"type":"string","description":"Workspace-relative file path"},"wait_ms":{"type":"integer","description":"Max milliseconds to wait for publishDiagnostics (default: 800, range: 50-5000)"}},"required":["path"]}"#,
        ),
    );
}

fn resolve_existing_file(ws: &Workspace, rel_path: &str) -> Result<PathBuf, String> {
    if rel_path.trim().is_empty() {
        return Err("path cannot be empty".to_string());
    }
    let abs = ws.resolve_inside(rel_path)?;
    if !abs.is_file() {
        return Err(format!("not a file: {rel_path}"));
    }
    Ok(abs)
}

fn text_doc_position_params(uri: &str, line: u64, character: u64) -> Value {
    json!({
        "textDocument": { "uri": uri },
        "position": {
            "line": line.saturating_sub(1),
            "character": character.saturating_sub(1),
        }
    })
}

fn extract_position_args(raw: &str) -> Result<(String, u64, u64), String> {
    let val: Value = serde_json::from_str(raw.trim())
        .map_err(|e| format!("invalid JSON arguments: {e}"))?;
    let obj = val
        .as_object()
        .ok_or_else(|| "arguments must be a JSON object".to_string())?;
    let path = obj
        .get("path")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .ok_or_else(|| "missing required 'path' field".to_string())?
        .to_string();
    let line = obj
        .get("line")
        .and_then(Value::as_u64)
        .filter(|l| *l >= 1)
        .ok_or_else(|| "'line' must be a 1-based positive integer".to_string())?;
    let character = obj
        .get("character")
        .or_else(|| obj.get("column"))
        .and_then(Value::as_u64)
        .filter(|c| *c >= 1)
        .ok_or_else(|| "'character' must be a 1-based positive integer".to_string())?;
    Ok((path, line, character))
}

fn extract_opt_str_arg(raw: &str, key: &str) -> Option<String> {
    let Value::Object(map) = serde_json::from_str::<Value>(raw.trim()).ok()? else {
        return None;
    };
    map.get(key)
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(ToString::to_string)
}

fn extract_bool_arg(raw: &str, key: &str) -> Option<bool> {
    let Value::Object(map) = serde_json::from_str::<Value>(raw.trim()).ok()? else {
        return None;
    };
    map.get(key).and_then(Value::as_bool)
}

fn extract_u64_arg(raw: &str, key: &str) -> Option<u64> {
    let Value::Object(map) = serde_json::from_str::<Value>(raw.trim()).ok()? else {
        return None;
    };
    map.get(key).and_then(Value::as_u64)
}

struct LspLoc {
    uri: String,
    line: u64,
    character: u64,
}

fn extract_locations(val: &Value) -> Vec<LspLoc> {
    let mut out = Vec::new();
    match val {
        Value::Null => {}
        Value::Object(_) => {
            if let Some(loc) = parse_location_obj(val) {
                out.push(loc);
            }
        }
        Value::Array(items) => {
            for item in items {
                if let Some(loc) = parse_location_obj(item) {
                    out.push(loc);
                }
            }
        }
        _ => {}
    }
    out
}

fn parse_location_obj(obj: &Value) -> Option<LspLoc> {
    if let (Some(uri), Some(range)) = (
        obj.get("uri").and_then(Value::as_str),
        obj.get("range"),
    ) {
        let start = range.get("start")?;
        let line = start.get("line").and_then(Value::as_u64)?;
        let character = start.get("character").and_then(Value::as_u64)?;
        return Some(LspLoc {
            uri: uri.to_string(),
            line: line + 1,
            character: character + 1,
        });
    }
    // LocationLink support (commonly returned by rust-analyzer & tsserver).
    if let Some(uri) = obj.get("targetUri").and_then(Value::as_str) {
        let range = obj
            .get("targetSelectionRange")
            .or_else(|| obj.get("targetRange"))?;
        let start = range.get("start")?;
        let line = start.get("line").and_then(Value::as_u64)?;
        let character = start.get("character").and_then(Value::as_u64)?;
        return Some(LspLoc {
            uri: uri.to_string(),
            line: line + 1,
            character: character + 1,
        });
    }
    None
}

fn format_locations(ws: &Workspace, locations: &[LspLoc], heading: &str) -> String {
    let mut lines = Vec::new();
    for loc in locations.iter().take(MAX_REFERENCES) {
        let display_path = display_uri_path(ws, &loc.uri);
        let snippet = read_line_snippet(&loc.uri, loc.line)
            .map(|s| format!("  {s}"))
            .unwrap_or_default();
        lines.push(format!(
            "- {display_path}:{}:{}{snippet}",
            loc.line, loc.character
        ));
    }
    let suffix = if locations.len() > MAX_REFERENCES {
        format!("\n... [{} more locations omitted]", locations.len() - MAX_REFERENCES)
    } else {
        String::new()
    };
    format!("{heading} ({}):\n{}{suffix}", locations.len(), lines.join("\n"))
}

fn display_uri_path(ws: &Workspace, uri: &str) -> String {
    if let Some(abs) = file_uri_to_path(uri) {
        if let Ok(rel) = abs.strip_prefix(&ws.root) {
            return rel.to_string_lossy().to_string();
        }
        return abs.display().to_string();
    }
    uri.to_string()
}

fn read_line_snippet(uri: &str, line_1based: u64) -> Option<String> {
    let path = file_uri_to_path(uri)?;
    let content = fs::read_to_string(path).ok()?;
    let target = line_1based.checked_sub(1)? as usize;
    let line = content.lines().nth(target)?.trim();
    if line.is_empty() {
        return None;
    }
    Some(truncate_chars(line, MAX_SNIPPET_CHARS))
}

fn format_hover_result(val: &Value) -> String {
    let Some(contents) = val.get("contents") else {
        return String::new();
    };
    format_hover_contents(contents).trim().to_string()
}

fn format_hover_contents(val: &Value) -> String {
    match val {
        Value::String(s) => s.clone(),
        Value::Object(map) => {
            if let Some(text) = map.get("value").and_then(Value::as_str) {
                if let Some(lang) = map
                    .get("language")
                    .and_then(Value::as_str)
                    .filter(|s| !s.is_empty())
                {
                    return format!("```{lang}\n{text}\n```");
                }
                return text.to_string();
            }
            String::new()
        }
        Value::Array(items) => items
            .iter()
            .map(format_hover_contents)
            .filter(|s| !s.trim().is_empty())
            .collect::<Vec<_>>()
            .join("\n\n"),
        _ => String::new(),
    }
}

fn collect_symbol_lines(ws: &Workspace, item: &Value, depth: usize, out: &mut Vec<String>) {
    if out.len() >= MAX_SYMBOLS {
        return;
    }
    let name = item.get("name").and_then(Value::as_str).unwrap_or("?");
    let kind = item
        .get("kind")
        .and_then(Value::as_u64)
        .map(symbol_kind_label)
        .unwrap_or("symbol");
    let indent = "  ".repeat(depth.min(4));
    // DocumentSymbol has selectionRange/range; SymbolInformation has location.
    if let Some(loc) = item.get("location").and_then(parse_location_obj) {
        let display = display_uri_path(ws, &loc.uri);
        out.push(format!(
            "{indent}- [{kind}] {name} ({display}:{}:{})",
            loc.line, loc.character
        ));
    } else if let Some(start) = item
        .get("selectionRange")
        .or_else(|| item.get("range"))
        .and_then(|r| r.get("start"))
    {
        let line = start.get("line").and_then(Value::as_u64).unwrap_or(0) + 1;
        let ch = start.get("character").and_then(Value::as_u64).unwrap_or(0) + 1;
        out.push(format!("{indent}- [{kind}] {name} (L{line}:{ch})"));
    } else {
        out.push(format!("{indent}- [{kind}] {name}"));
    }
    if let Some(children) = item.get("children").and_then(Value::as_array) {
        for child in children {
            if out.len() >= MAX_SYMBOLS {
                break;
            }
            collect_symbol_lines(ws, child, depth + 1, out);
        }
    }
}

fn symbol_kind_label(kind: u64) -> &'static str {
    match kind {
        1 => "file",
        2 => "module",
        3 => "namespace",
        4 => "package",
        5 => "class",
        6 => "method",
        7 => "property",
        8 => "field",
        9 => "constructor",
        10 => "enum",
        11 => "interface",
        12 => "function",
        13 => "variable",
        14 => "constant",
        15 => "string",
        16 => "number",
        17 => "boolean",
        18 => "array",
        19 => "object",
        20 => "key",
        21 => "null",
        22 => "enum_member",
        23 => "struct",
        24 => "event",
        25 => "operator",
        26 => "type_param",
        _ => "symbol",
    }
}

fn format_diagnostic(item: &Value) -> String {
    let sev = match item.get("severity").and_then(Value::as_u64) {
        Some(1) => "error",
        Some(2) => "warning",
        Some(3) => "info",
        Some(4) => "hint",
        _ => "diagnostic",
    };
    let start = item.get("range").and_then(|r| r.get("start"));
    let line = start
        .and_then(|s| s.get("line"))
        .and_then(Value::as_u64)
        .unwrap_or(0)
        + 1;
    let col = start
        .and_then(|s| s.get("character"))
        .and_then(Value::as_u64)
        .unwrap_or(0)
        + 1;
    let code = item
        .get("code")
        .map(|c| match c {
            Value::String(s) => format!(" [{s}]"),
            Value::Number(n) => format!(" [{n}]"),
            _ => String::new(),
        })
        .unwrap_or_default();
    let msg = item
        .get("message")
        .and_then(Value::as_str)
        .unwrap_or("")
        .trim();
    format!("- {sev}{code} at L{line}:{col}: {msg}")
}

fn collect_sample_extensions(root: &Path) -> BTreeSet<String> {
    let mut exts = BTreeSet::new();
    let mut stack = vec![(root.to_path_buf(), 0usize)];
    while let Some((dir, depth)) = stack.pop() {
        let Ok(rd) = fs::read_dir(&dir) else {
            continue;
        };
        for entry in rd.flatten() {
            let name = entry.file_name().to_string_lossy().to_string();
            if matches!(name.as_str(), ".git" | "target" | "node_modules" | ".athena") {
                continue;
            }
            let path = entry.path();
            if path.is_dir() {
                if depth < 2 {
                    stack.push((path, depth + 1));
                }
            } else if let Some(ext) = path.extension().and_then(|e| e.to_str()) {
                exts.insert(ext.to_ascii_lowercase());
            }
        }
    }
    exts
}

fn truncate_chars(text: &str, max_chars: usize) -> String {
    let count = text.chars().count();
    if count <= max_chars {
        return text.to_string();
    }
    let prefix: String = text.chars().take(max_chars).collect();
    format!("{prefix}...")
}
