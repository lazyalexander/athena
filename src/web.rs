use std::collections::HashMap;
use std::env;
use std::fs;
use std::io::{self, Read, Write};
use std::net::{SocketAddr, TcpListener, TcpStream};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::sync::mpsc;
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use crate::model::Model;
use crate::plan::parse_plan_items_value;
use crate::protocol::{Event, Op};
use crate::providers::{
    CustomProvidersConfig, ProviderRegistry, ProviderTestInput, ProviderUpsertInput,
};
use crate::sandbox::{NetworkAccess, SandboxMode};
use crate::session::{
    AgentFactory, SessionError, SessionInfo, SessionManager, StateSnapshot, WorkspaceSnapshot,
};
use crate::skills::SkillSpec;
use crate::thread_manager::ThreadSnapshot;
use crate::types::{ApprovalDecision, PermissionMode};
use crate::wire::{
    format_raw_sse, format_sse, json_escape, provider_descriptor_to_json,
    providers_state_to_json, session_locked_json, session_to_json, skills_to_json, state_to_json,
    threads_to_json, workspace_to_json,
};

const EMBEDDED_HTML: &str = include_str!("../web/index.html");
const EMBEDDED_CSS: &str = include_str!("../web/styles.css");
const EMBEDDED_JS: &str = include_str!("../web/dist/app.js");

const MAX_HEADER_BYTES: usize = 64 * 1024;
const MAX_BODY_BYTES: usize = 1024 * 1024;

trait SessionBackend: Send {
    fn open_workspace(&mut self, path: &str) -> Result<WorkspaceSnapshot, SessionError>;
    fn create_session(
        &mut self,
        workspace_id: &str,
        title: Option<String>,
    ) -> Result<SessionInfo, SessionError>;
    fn acquire_lock(
        &mut self,
        session_id: &str,
        client_id: &str,
    ) -> Result<SessionInfo, SessionError>;
    fn acquire_lock_with_conn(
        &mut self,
        session_id: &str,
        client_id: &str,
        conn_id: u64,
    ) -> Result<SessionInfo, SessionError>;
    fn release_lock(&mut self, session_id: &str, client_id: &str) -> bool;
    fn release_if_conn(&mut self, session_id: &str, client_id: &str, conn_id: u64) -> bool;
    fn force_takeover(
        &mut self,
        session_id: &str,
        new_client_id: &str,
        new_conn_id: Option<u64>,
    ) -> Result<(Option<String>, SessionInfo), SessionError>;
    fn delete_session(&mut self, session_id: &str, client_id: &str) -> Result<(), SessionError>;
    fn interrupt_session(&mut self, session_id: &str, client_id: &str) -> Result<(), SessionError>;
    fn restart_session(
        &mut self,
        session_id: &str,
        client_id: &str,
    ) -> Result<SessionInfo, SessionError>;
    fn park_session(&mut self, session_id: &str) -> Result<bool, SessionError>;
    fn list_threads(&self) -> Vec<ThreadSnapshot>;
    fn list_skills(&self, session_id: Option<&str>) -> (Vec<SkillSpec>, Vec<String>);
    fn sync_active_skills(&mut self, session_id: &str, active_skills: Vec<String>);
    fn sync_sandbox_info(&mut self, session_id: &str, mode: SandboxMode, network: NetworkAccess);
    fn dispatch(&mut self, session_id: &str, client_id: &str, op: Op) -> Result<(), SessionError>;
    fn resolve_approval(
        &mut self,
        session_id: &str,
        client_id: &str,
        approval_id: &str,
        decision: ApprovalDecision,
    ) -> Result<(), SessionError>;
    fn sync_model_info(&mut self, session_id: &str, provider: String, model: String);
    fn snapshot(&self) -> StateSnapshot;
    fn session_info(&self, session_id: &str) -> Option<SessionInfo>;
    fn shutdown_all(&mut self);
}

impl<M: Model + Send + 'static> SessionBackend for SessionManager<M> {
    fn open_workspace(&mut self, path: &str) -> Result<WorkspaceSnapshot, SessionError> {
        SessionManager::open_workspace(self, path)
    }

    fn create_session(
        &mut self,
        workspace_id: &str,
        title: Option<String>,
    ) -> Result<SessionInfo, SessionError> {
        SessionManager::create_session(self, workspace_id, title)
    }

    fn acquire_lock(
        &mut self,
        session_id: &str,
        client_id: &str,
    ) -> Result<SessionInfo, SessionError> {
        SessionManager::acquire_lock(self, session_id, client_id)
    }

    fn acquire_lock_with_conn(
        &mut self,
        session_id: &str,
        client_id: &str,
        conn_id: u64,
    ) -> Result<SessionInfo, SessionError> {
        SessionManager::acquire_lock_with_conn(self, session_id, client_id, conn_id)
    }

    fn release_lock(&mut self, session_id: &str, client_id: &str) -> bool {
        SessionManager::release_lock(self, session_id, client_id)
    }

    fn release_if_conn(&mut self, session_id: &str, client_id: &str, conn_id: u64) -> bool {
        SessionManager::release_if_conn(self, session_id, client_id, conn_id)
    }

    fn force_takeover(
        &mut self,
        session_id: &str,
        new_client_id: &str,
        new_conn_id: Option<u64>,
    ) -> Result<(Option<String>, SessionInfo), SessionError> {
        SessionManager::force_takeover(self, session_id, new_client_id, new_conn_id)
    }

    fn delete_session(&mut self, session_id: &str, client_id: &str) -> Result<(), SessionError> {
        SessionManager::delete_session(self, session_id, client_id)
    }

    fn interrupt_session(&mut self, session_id: &str, client_id: &str) -> Result<(), SessionError> {
        SessionManager::interrupt_session(self, session_id, client_id)
    }

    fn restart_session(
        &mut self,
        session_id: &str,
        client_id: &str,
    ) -> Result<SessionInfo, SessionError> {
        SessionManager::restart_session(self, session_id, client_id)
    }

    fn park_session(&mut self, session_id: &str) -> Result<bool, SessionError> {
        SessionManager::park_session(self, session_id)
    }

    fn list_threads(&self) -> Vec<ThreadSnapshot> {
        SessionManager::list_threads(self)
    }

    fn list_skills(&self, session_id: Option<&str>) -> (Vec<SkillSpec>, Vec<String>) {
        SessionManager::list_skills(self, session_id)
    }

    fn sync_active_skills(&mut self, session_id: &str, active_skills: Vec<String>) {
        SessionManager::sync_active_skills(self, session_id, active_skills);
    }

    fn sync_sandbox_info(&mut self, session_id: &str, mode: SandboxMode, network: NetworkAccess) {
        SessionManager::sync_sandbox_info(self, session_id, mode, network);
    }

    fn dispatch(&mut self, session_id: &str, client_id: &str, op: Op) -> Result<(), SessionError> {
        SessionManager::dispatch(self, session_id, client_id, op)
    }

    fn resolve_approval(
        &mut self,
        session_id: &str,
        client_id: &str,
        approval_id: &str,
        decision: ApprovalDecision,
    ) -> Result<(), SessionError> {
        SessionManager::resolve_approval(self, session_id, client_id, approval_id, decision)
    }

    fn sync_model_info(&mut self, session_id: &str, provider: String, model: String) {
        SessionManager::sync_model_info(self, session_id, provider, model);
    }

    fn snapshot(&self) -> StateSnapshot {
        SessionManager::snapshot(self)
    }

    fn session_info(&self, session_id: &str) -> Option<SessionInfo> {
        SessionManager::session_info(self, session_id)
    }

    fn shutdown_all(&mut self) {
        SessionManager::shutdown_all(self);
    }
}

struct SseSubscriber {
    session_id: String,
    client_id: String,
    conn_id: u64,
    holds_lock: bool,
    stream: TcpStream,
}

struct SharedState {
    manager: Mutex<Box<dyn SessionBackend>>,
    subscribers: Mutex<Vec<SseSubscriber>>,
    next_op_id: AtomicUsize,
    next_client_id: AtomicUsize,
    next_conn_id: AtomicU64,
    shutting_down: AtomicBool,
    auth_token: String,
    bound_port: u16,
    providers_dir_override: Option<PathBuf>,
}

impl SharedState {
    fn next_op_id(&self) -> String {
        let id = self.next_op_id.fetch_add(1, Ordering::Relaxed);
        format!("web_{id}")
    }

    fn next_client_id(&self) -> String {
        let id = self.next_client_id.fetch_add(1, Ordering::Relaxed);
        format!("client_{id}")
    }

    fn next_conn_id(&self) -> u64 {
        self.next_conn_id.fetch_add(1, Ordering::Relaxed)
    }

    fn broadcast_state(&self) {
        let snap = match self.manager.lock() {
            Ok(mgr) => mgr.snapshot(),
            Err(_) => return,
        };
        let frame = format_raw_sse("state_snapshot", &state_to_json(&snap));
        self.write_to_all(&frame);
    }

    fn write_to_session(&self, session_id: &str, frame: &str) {
        let dropped = {
            let Ok(mut subs) = self.subscribers.lock() else {
                return;
            };
            let mut dropped_conns = Vec::new();
            subs.retain_mut(|sub| {
                if sub.session_id != session_id || !sub.holds_lock {
                    return true;
                }
                let ok =
                    sub.stream.write_all(frame.as_bytes()).is_ok() && sub.stream.flush().is_ok();
                if !ok {
                    dropped_conns.push((
                        sub.session_id.clone(),
                        sub.client_id.clone(),
                        sub.conn_id,
                    ));
                }
                ok
            });
            dropped_conns
        };
        self.release_dropped(dropped);
    }

    fn write_to_all(&self, frame: &str) {
        let dropped = {
            let Ok(mut subs) = self.subscribers.lock() else {
                return;
            };
            let mut dropped_conns = Vec::new();
            subs.retain_mut(|sub| {
                let ok =
                    sub.stream.write_all(frame.as_bytes()).is_ok() && sub.stream.flush().is_ok();
                if !ok {
                    dropped_conns.push((
                        sub.session_id.clone(),
                        sub.client_id.clone(),
                        sub.conn_id,
                    ));
                }
                ok
            });
            dropped_conns
        };
        self.release_dropped(dropped);
    }

    fn release_dropped(&self, mut pending_dropped: Vec<(String, String, u64)>) {
        while !pending_dropped.is_empty() {
            let batch = std::mem::take(&mut pending_dropped);
            let mut any_changed = false;
            if let Ok(mut mgr) = self.manager.lock() {
                for (sid, cid, conn_id) in batch {
                    if mgr.release_if_conn(&sid, &cid, conn_id) {
                        any_changed = true;
                    }
                }
            }
            if !any_changed {
                break;
            }
            let snap = match self.manager.lock() {
                Ok(mgr) => mgr.snapshot(),
                Err(_) => return,
            };
            let frame = format_raw_sse("state_snapshot", &state_to_json(&snap));
            if let Ok(mut subs) = self.subscribers.lock() {
                subs.retain_mut(|sub| {
                    let ok = sub.stream.write_all(frame.as_bytes()).is_ok()
                        && sub.stream.flush().is_ok();
                    if !ok {
                        pending_dropped.push((
                            sub.session_id.clone(),
                            sub.client_id.clone(),
                            sub.conn_id,
                        ));
                    }
                    ok
                });
            }
        }
    }
}

/// Minimal HTTP/1.1 + SSE Web server backed by `SessionManager` (1 thread per session + exclusive lock).
pub struct WebServer {
    listener: TcpListener,
    addr: SocketAddr,
    state: Arc<SharedState>,
}

impl WebServer {
    pub fn bind_workspace<M: Model + Send + 'static>(
        initial_workspace: &Path,
        factory: AgentFactory<M>,
        addr: &str,
    ) -> io::Result<Self> {
        Self::bind_workspace_with_providers_dir(initial_workspace, factory, addr, None)
    }

    pub fn bind_workspace_with_providers_dir<M: Model + Send + 'static>(
        initial_workspace: &Path,
        factory: AgentFactory<M>,
        addr: &str,
        providers_dir: Option<PathBuf>,
    ) -> io::Result<Self> {
        let listener = TcpListener::bind(addr)?;
        let bound_addr = listener.local_addr()?;

        let (event_tx, event_rx) = mpsc::channel();

        let mut manager = SessionManager::new(factory, event_tx);
        let ws = manager
            .open_workspace(initial_workspace)
            .map_err(|e| io::Error::new(io::ErrorKind::InvalidInput, e.to_string()))?;
        if !manager
            .snapshot()
            .sessions
            .iter()
            .any(|s| s.workspace_id == ws.id)
        {
            manager
                .create_session(&ws.id, Some("Main Session".to_string()))
                .map_err(|e| io::Error::other(e.to_string()))?;
        }

        let state = Arc::new(SharedState {
            manager: Mutex::new(Box::new(manager)),
            subscribers: Mutex::new(Vec::new()),
            next_op_id: AtomicUsize::new(1),
            next_client_id: AtomicUsize::new(1),
            next_conn_id: AtomicU64::new(1),
            shutting_down: AtomicBool::new(false),
            auth_token: generate_auth_token(),
            bound_port: bound_addr.port(),
            providers_dir_override: providers_dir,
        });

        let broadcaster_state = Arc::clone(&state);
        thread::spawn(move || {
            while let Ok((session_id, event)) = event_rx.recv() {
                match &event {
                    Event::ModelChanged {
                        provider, model, ..
                    } => {
                        if let Ok(mut mgr) = broadcaster_state.manager.lock() {
                            mgr.sync_model_info(&session_id, provider.clone(), model.clone());
                        }
                    }
                    Event::SkillActivated { active_skills, .. }
                    | Event::SkillDeactivated { active_skills, .. } => {
                        if let Ok(mut mgr) = broadcaster_state.manager.lock() {
                            mgr.sync_active_skills(&session_id, active_skills.clone());
                        }
                    }
                    Event::SandboxChanged { mode, network, .. } => {
                        if let Ok(mut mgr) = broadcaster_state.manager.lock() {
                            mgr.sync_sandbox_info(&session_id, *mode, *network);
                        }
                    }
                    _ => {}
                }
                let broadcast_update = matches!(
                    event,
                    Event::ModelChanged { .. }
                        | Event::SkillActivated { .. }
                        | Event::SkillDeactivated { .. }
                        | Event::SandboxChanged { .. }
                );
                let frame = format_sse(&event);
                broadcaster_state.write_to_session(&session_id, &frame);
                if broadcast_update {
                    broadcaster_state.broadcast_state();
                }
            }
        });

        let ping_state = Arc::clone(&state);
        thread::spawn(move || {
            while !ping_state.shutting_down.load(Ordering::Relaxed) {
                thread::sleep(Duration::from_secs(2));
                if ping_state.shutting_down.load(Ordering::Relaxed) {
                    break;
                }
                ping_state.write_to_all(": ping\n\n");
            }
        });

        Ok(Self {
            listener,
            addr: bound_addr,
            state,
        })
    }

    pub fn local_addr(&self) -> SocketAddr {
        self.addr
    }

    /// Returns the per-launch secret token required by API and SSE endpoints.
    pub fn auth_token(&self) -> &str {
        &self.state.auth_token
    }

    pub fn serve(&self) -> io::Result<()> {
        for incoming in self.listener.incoming() {
            if self.state.shutting_down.load(Ordering::Relaxed) {
                break;
            }
            let stream = match incoming {
                Ok(s) => s,
                Err(err) => {
                    if self.state.shutting_down.load(Ordering::Relaxed) {
                        break;
                    }
                    eprintln!("Athena web accept warning: {err}");
                    thread::sleep(Duration::from_millis(25));
                    continue;
                }
            };
            let state = Arc::clone(&self.state);
            thread::spawn(move || {
                let _ = handle_connection(stream, &state);
            });
        }
        // Graceful teardown: close SSE subscribers and drain active session workers before exit.
        if let Ok(mut subs) = self.state.subscribers.lock() {
            subs.clear();
        }
        if let Ok(mut mgr) = self.state.manager.lock() {
            mgr.shutdown_all();
        }
        Ok(())
    }

    pub fn shutdown_handle(&self) -> WebShutdownHandle {
        WebShutdownHandle {
            addr: self.addr,
            state: Arc::clone(&self.state),
        }
    }
}

pub struct WebShutdownHandle {
    addr: SocketAddr,
    state: Arc<SharedState>,
}

impl WebShutdownHandle {
    pub fn shutdown(&self) {
        self.state.shutting_down.store(true, Ordering::Relaxed);
        let _ = TcpStream::connect(self.addr);
    }
}

struct HttpRequest {
    method: String,
    path: String,
    content_type: String,
    host: Option<String>,
    origin: Option<String>,
    sec_fetch_site: Option<String>,
    cookie: Option<String>,
    auth_header: Option<String>,
    body: Vec<u8>,
}

enum HttpParseError {
    HeadersTooLarge,
    BodyTooLarge,
    BadRequest(&'static str),
    NotImplemented(&'static str),
    Io(io::Error),
}

fn handle_connection(mut stream: TcpStream, state: &SharedState) -> io::Result<()> {
    let req = match read_http_request(&mut stream) {
        Ok(Some(req)) => req,
        Ok(None) => return Ok(()),
        Err(HttpParseError::HeadersTooLarge) => {
            return write_json(
                &mut stream,
                "431 Request Header Fields Too Large",
                r#"{"ok":false,"error":"request_headers_too_large"}"#,
            );
        }
        Err(HttpParseError::BodyTooLarge) => {
            return write_json(
                &mut stream,
                "413 Payload Too Large",
                r#"{"ok":false,"error":"request_body_too_large"}"#,
            );
        }
        Err(HttpParseError::BadRequest(msg)) => {
            return write_json(
                &mut stream,
                "400 Bad Request",
                &format!(r#"{{"ok":false,"error":{}}}"#, json_escape(msg)),
            );
        }
        Err(HttpParseError::NotImplemented(msg)) => {
            return write_json(
                &mut stream,
                "501 Not Implemented",
                &format!(r#"{{"ok":false,"error":{}}}"#, json_escape(msg)),
            );
        }
        Err(HttpParseError::Io(err)) => return Err(err),
    };

    // Block DNS rebinding on every route (including static assets).
    if !is_allowed_host(req.host.as_deref(), state.bound_port) {
        return write_json(
            &mut stream,
            "403 Forbidden",
            r#"{"ok":false,"error":"forbidden_host"}"#,
        );
    }

    let (path, query) = match req.path.split_once('?') {
        Some((p, q)) => (p, parse_query(q)),
        None => (req.path.as_str(), HashMap::new()),
    };

    // Static assets (never loaded from implicit CWD to prevent untrusted-repo JS hijacking).
    match (req.method.as_str(), path) {
        ("GET", "/") | ("GET", "/index.html") => {
            let html = load_asset("index.html", EMBEDDED_HTML);
            let set_cookie = format!(
                "Set-Cookie: athena_token={}; HttpOnly; SameSite=Strict; Path=/\r\n",
                state.auth_token
            );
            return write_response_with_headers(
                &mut stream,
                "200 OK",
                "text/html; charset=utf-8",
                &set_cookie,
                html.as_bytes(),
            );
        }
        ("GET", "/styles.css") => {
            let css = load_asset("styles.css", EMBEDDED_CSS);
            return write_response(
                &mut stream,
                "200 OK",
                "text/css; charset=utf-8",
                css.as_bytes(),
            );
        }
        ("GET", "/app.js") => {
            let js = load_asset("dist/app.js", EMBEDDED_JS);
            return write_response(
                &mut stream,
                "200 OK",
                "application/javascript; charset=utf-8",
                js.as_bytes(),
            );
        }
        _ => {}
    }

    // Cross-origin & CSRF checks for all API and SSE endpoints.
    if !is_allowed_origin(req.origin.as_deref(), state.bound_port) {
        return write_json(
            &mut stream,
            "403 Forbidden",
            r#"{"ok":false,"error":"forbidden_origin"}"#,
        );
    }
    if !is_allowed_fetch_site(req.sec_fetch_site.as_deref()) {
        return write_json(
            &mut stream,
            "403 Forbidden",
            r#"{"ok":false,"error":"forbidden_cross_site"}"#,
        );
    }
    if !is_authorized(&req, &state.auth_token) {
        return write_json(
            &mut stream,
            "401 Unauthorized",
            r#"{"ok":false,"error":"unauthorized"}"#,
        );
    }
    if req.method == "POST" && !is_json_content_type(&req.content_type) {
        return write_json(
            &mut stream,
            "415 Unsupported Media Type",
            r#"{"ok":false,"error":"content_type_must_be_json"}"#,
        );
    }

    match (req.method.as_str(), path) {
        ("GET", "/providers") => {
            let custom = load_custom_providers(state);
            let list = ProviderRegistry::from_env().descriptors_with_custom(&custom);
            write_json(
                &mut stream,
                "200 OK",
                &providers_state_to_json(
                    &list,
                    custom.default_provider.as_deref(),
                    custom.default_model.as_deref(),
                ),
            )
        }
        ("POST", "/providers") => {
            let Ok(input) = serde_json::from_slice::<ProviderUpsertInput>(&req.body) else {
                return write_json(
                    &mut stream,
                    "400 Bad Request",
                    r#"{"ok":false,"error":"invalid JSON provider payload"}"#,
                );
            };
            let target_id = input.id.trim().to_ascii_lowercase();
            let mut custom = load_custom_providers(state);
            if let Err(err) = custom.upsert(input) {
                return write_json(
                    &mut stream,
                    "400 Bad Request",
                    &format!(r#"{{"ok":false,"error":{}}}"#, json_escape(&err)),
                );
            }
            if let Err(err) = save_custom_providers(state, &custom) {
                return write_json(
                    &mut stream,
                    "500 Internal Server Error",
                    &format!(r#"{{"ok":false,"error":{}}}"#, json_escape(&err)),
                );
            }
            let list = ProviderRegistry::from_env().descriptors_with_custom(&custom);
            let saved_desc = list
                .iter()
                .find(|d| d.id == target_id)
                .map(provider_descriptor_to_json)
                .unwrap_or_else(|| "null".to_string());
            let list_json = providers_state_to_json(
                &list,
                custom.default_provider.as_deref(),
                custom.default_model.as_deref(),
            );
            write_json(
                &mut stream,
                "200 OK",
                &format!(r#"{{"ok":true,"provider":{saved_desc},"state":{list_json}}}"#),
            )
        }
        ("POST", "/providers/delete") => {
            let body_str = String::from_utf8_lossy(&req.body);
            let Some(id) =
                parse_json_string_field(&body_str, "id").filter(|s| !s.trim().is_empty())
            else {
                return write_json(
                    &mut stream,
                    "400 Bad Request",
                    r#"{"ok":false,"error":"id is required"}"#,
                );
            };
            let mut custom = load_custom_providers(state);
            let removed = custom.remove(&id);
            if removed && let Err(err) = save_custom_providers(state, &custom) {
                return write_json(
                    &mut stream,
                    "500 Internal Server Error",
                    &format!(r#"{{"ok":false,"error":{}}}"#, json_escape(&err)),
                );
            }
            let list = ProviderRegistry::from_env().descriptors_with_custom(&custom);
            let list_json = providers_state_to_json(
                &list,
                custom.default_provider.as_deref(),
                custom.default_model.as_deref(),
            );
            write_json(
                &mut stream,
                "200 OK",
                &format!(r#"{{"ok":true,"removed":{removed},"state":{list_json}}}"#),
            )
        }
        ("POST", "/providers/test") => {
            let Ok(input) = serde_json::from_slice::<ProviderTestInput>(&req.body) else {
                return write_json(
                    &mut stream,
                    "400 Bad Request",
                    r#"{"ok":false,"error":"invalid JSON test payload"}"#,
                );
            };
            let custom = load_custom_providers(state);
            match ProviderRegistry::from_env().test_connection_with_custom(&input, &custom) {
                Ok(message) => write_json(
                    &mut stream,
                    "200 OK",
                    &format!(r#"{{"ok":true,"message":{}}}"#, json_escape(&message)),
                ),
                Err(err) => write_json(
                    &mut stream,
                    "400 Bad Request",
                    &format!(r#"{{"ok":false,"error":{}}}"#, json_escape(&err)),
                ),
            }
        }
        ("POST", "/model") => {
            let body_str = String::from_utf8_lossy(&req.body);
            let session_id = parse_json_string_field(&body_str, "session_id")
                .unwrap_or_else(|| "sess-1".to_string());
            let client_id = parse_json_string_field(&body_str, "client_id")
                .unwrap_or_else(|| "default_client".to_string());
            let Some(provider) =
                parse_json_string_field(&body_str, "provider").filter(|s| !s.trim().is_empty())
            else {
                return write_json(
                    &mut stream,
                    "400 Bad Request",
                    r#"{"ok":false,"error":"provider is required"}"#,
                );
            };
            let model =
                parse_json_string_field(&body_str, "model").filter(|s| !s.trim().is_empty());
            let op_id = state.next_op_id();
            dispatch_web_op(
                &mut stream,
                state,
                &session_id,
                &client_id,
                Op::SetModel {
                    id: op_id.clone(),
                    provider,
                    model,
                },
                &op_id,
            )
        }
        ("POST", "/sandbox") => {
            let body_str = String::from_utf8_lossy(&req.body);
            let session_id = parse_json_string_field(&body_str, "session_id")
                .unwrap_or_else(|| "sess-1".to_string());
            let client_id = parse_json_string_field(&body_str, "client_id")
                .unwrap_or_else(|| "default_client".to_string());
            let raw_mode =
                parse_json_string_field(&body_str, "mode").filter(|s| !s.trim().is_empty());
            let raw_net =
                parse_json_string_field(&body_str, "network").filter(|s| !s.trim().is_empty());

            let mode = match raw_mode {
                Some(ref raw) => match SandboxMode::parse(raw) {
                    Some(m) => Some(m),
                    None => {
                        return write_json(
                            &mut stream,
                            "400 Bad Request",
                            r#"{"ok":false,"error":"mode must be read_only, workspace_write, or full_access"}"#,
                        );
                    }
                },
                None => None,
            };
            let network = match raw_net {
                Some(ref raw) => match NetworkAccess::parse(raw) {
                    Some(n) => Some(n),
                    None => {
                        return write_json(
                            &mut stream,
                            "400 Bad Request",
                            r#"{"ok":false,"error":"network must be denied, localhost, or allowed"}"#,
                        );
                    }
                },
                None => None,
            };

            if mode.is_none() && network.is_none() {
                return write_json(
                    &mut stream,
                    "400 Bad Request",
                    r#"{"ok":false,"error":"specify at least mode or network"}"#,
                );
            }

            let op_id = state.next_op_id();
            dispatch_web_op(
                &mut stream,
                state,
                &session_id,
                &client_id,
                Op::SetSandbox {
                    id: op_id.clone(),
                    mode,
                    network,
                },
                &op_id,
            )
        }
        ("GET", "/state") => {
            let snap = state.manager.lock().map(|m| m.snapshot()).ok();
            match snap {
                Some(s) => write_json(&mut stream, "200 OK", &state_to_json(&s)),
                None => write_json(
                    &mut stream,
                    "500 Internal Server Error",
                    r#"{"ok":false,"error":"lock_poisoned"}"#,
                ),
            }
        }
        ("GET", "/threads") => {
            let list = state.manager.lock().map(|m| m.list_threads()).ok();
            match list {
                Some(threads) => write_json(&mut stream, "200 OK", &threads_to_json(&threads)),
                None => write_json(
                    &mut stream,
                    "500 Internal Server Error",
                    r#"{"ok":false,"error":"lock_poisoned"}"#,
                ),
            }
        }
        ("GET", "/skills") => {
            let session_id = query.get("session_id").map(String::as_str);
            let res = state.manager.lock().map(|m| m.list_skills(session_id)).ok();
            match res {
                Some((skills, active)) => {
                    write_json(&mut stream, "200 OK", &skills_to_json(&skills, &active))
                }
                None => write_json(
                    &mut stream,
                    "500 Internal Server Error",
                    r#"{"ok":false,"error":"lock_poisoned"}"#,
                ),
            }
        }
        ("POST", "/skills/use") => {
            let body_str = String::from_utf8_lossy(&req.body);
            let session_id = parse_json_string_field(&body_str, "session_id")
                .unwrap_or_else(|| "sess-1".to_string());
            let client_id = parse_json_string_field(&body_str, "client_id")
                .unwrap_or_else(|| "default_client".to_string());
            let Some(name) =
                parse_json_string_field(&body_str, "name").filter(|s| !s.trim().is_empty())
            else {
                return write_json(
                    &mut stream,
                    "400 Bad Request",
                    r#"{"ok":false,"error":"skill name is required"}"#,
                );
            };
            let op_id = state.next_op_id();
            dispatch_web_op(
                &mut stream,
                state,
                &session_id,
                &client_id,
                Op::UseSkill {
                    id: op_id.clone(),
                    name,
                },
                &op_id,
            )
        }
        ("POST", "/skills/drop") => {
            let body_str = String::from_utf8_lossy(&req.body);
            let session_id = parse_json_string_field(&body_str, "session_id")
                .unwrap_or_else(|| "sess-1".to_string());
            let client_id = parse_json_string_field(&body_str, "client_id")
                .unwrap_or_else(|| "default_client".to_string());
            let name = parse_json_string_field(&body_str, "name")
                .filter(|s| !s.trim().is_empty())
                .unwrap_or_else(|| "*".to_string());
            let op_id = state.next_op_id();
            dispatch_web_op(
                &mut stream,
                state,
                &session_id,
                &client_id,
                Op::DropSkill {
                    id: op_id.clone(),
                    name,
                },
                &op_id,
            )
        }
        ("POST", "/workspaces") => {
            let body_str = String::from_utf8_lossy(&req.body);
            let Some(folder) =
                parse_json_string_field(&body_str, "path").filter(|s| !s.trim().is_empty())
            else {
                return write_json(
                    &mut stream,
                    "400 Bad Request",
                    r#"{"ok":false,"error":"workspace path is required"}"#,
                );
            };
            let client_id = parse_json_string_field(&body_str, "client_id")
                .unwrap_or_else(|| state.next_client_id());

            let result = {
                let Ok(mut mgr) = state.manager.lock() else {
                    return write_json(
                        &mut stream,
                        "500 Internal Server Error",
                        r#"{"ok":false,"error":"lock_poisoned"}"#,
                    );
                };
                mgr.open_workspace(&folder).and_then(|ws| {
                    let existing_sess = mgr
                        .snapshot()
                        .sessions
                        .into_iter()
                        .find(|s| s.workspace_id == ws.id);
                    let session = match existing_sess {
                        Some(s) => s,
                        None => mgr.create_session(&ws.id, None)?,
                    };
                    let _ = client_id;
                    Ok((ws, session))
                })
            };

            match result {
                Ok((ws, sess)) => {
                    state.broadcast_state();
                    write_json(
                        &mut stream,
                        "200 OK",
                        &format!(
                            r#"{{"ok":true,"workspace":{},"session":{}}}"#,
                            workspace_to_json(&ws),
                            session_to_json(&sess)
                        ),
                    )
                }
                Err(err) => write_json(
                    &mut stream,
                    "400 Bad Request",
                    &format!(
                        r#"{{"ok":false,"error":{}}}"#,
                        json_escape(&err.to_string())
                    ),
                ),
            }
        }
        ("POST", "/sessions") => {
            let body_str = String::from_utf8_lossy(&req.body);
            let workspace_id = parse_json_string_field(&body_str, "workspace_id")
                .unwrap_or_else(|| "ws-1".to_string());
            let title =
                parse_json_string_field(&body_str, "title").filter(|s| !s.trim().is_empty());

            let created = {
                let Ok(mut mgr) = state.manager.lock() else {
                    return write_json(
                        &mut stream,
                        "500 Internal Server Error",
                        r#"{"ok":false,"error":"lock_poisoned"}"#,
                    );
                };
                mgr.create_session(&workspace_id, title)
            };

            match created {
                Ok(sess) => {
                    state.broadcast_state();
                    write_json(
                        &mut stream,
                        "200 OK",
                        &format!(r#"{{"ok":true,"session":{}}}"#, session_to_json(&sess)),
                    )
                }
                Err(err) => write_json(
                    &mut stream,
                    "400 Bad Request",
                    &format!(
                        r#"{{"ok":false,"error":{}}}"#,
                        json_escape(&err.to_string())
                    ),
                ),
            }
        }
        ("POST", "/sessions/attach") => {
            let body_str = String::from_utf8_lossy(&req.body);
            let session_id = parse_json_string_field(&body_str, "session_id")
                .unwrap_or_else(|| "sess-1".to_string());
            let client_id = parse_json_string_field(&body_str, "client_id")
                .unwrap_or_else(|| state.next_client_id());

            let res = {
                let Ok(mut mgr) = state.manager.lock() else {
                    return write_json(
                        &mut stream,
                        "500 Internal Server Error",
                        r#"{"ok":false,"error":"lock_poisoned"}"#,
                    );
                };
                mgr.acquire_lock(&session_id, &client_id)
            };

            match res {
                Ok(info) => {
                    if let Ok(mut subs) = state.subscribers.lock() {
                        for sub in subs.iter_mut() {
                            if sub.session_id == session_id {
                                sub.holds_lock = sub.client_id == client_id;
                            }
                        }
                    }
                    state.broadcast_state();
                    write_json(
                        &mut stream,
                        "200 OK",
                        &format!(r#"{{"ok":true,"session":{}}}"#, session_to_json(&info)),
                    )
                }
                Err(SessionError::Locked {
                    session_id,
                    locked_by,
                }) => write_json(
                    &mut stream,
                    "423 Locked",
                    &format!(
                        r#"{{"ok":false,"error":"session_locked","session_id":{},"locked_by":{}}}"#,
                        json_escape(&session_id),
                        json_escape(&locked_by)
                    ),
                ),
                Err(err) => write_json(
                    &mut stream,
                    "404 Not Found",
                    &format!(
                        r#"{{"ok":false,"error":{}}}"#,
                        json_escape(&err.to_string())
                    ),
                ),
            }
        }
        ("POST", "/sessions/release") => {
            let body_str = String::from_utf8_lossy(&req.body);
            let session_id = parse_json_string_field(&body_str, "session_id")
                .unwrap_or_else(|| "sess-1".to_string());
            let client_id = parse_json_string_field(&body_str, "client_id").unwrap_or_default();

            let released = if let Ok(mut mgr) = state.manager.lock() {
                mgr.release_lock(&session_id, &client_id)
            } else {
                false
            };

            if released {
                if let Ok(mut subs) = state.subscribers.lock() {
                    subs.retain(|s| !(s.session_id == session_id && s.client_id == client_id));
                }
                state.broadcast_state();
            }

            write_json(
                &mut stream,
                "200 OK",
                &format!(r#"{{"ok":true,"released":{released}}}"#),
            )
        }
        ("POST", "/sessions/takeover") => {
            let body_str = String::from_utf8_lossy(&req.body);
            let session_id = parse_json_string_field(&body_str, "session_id")
                .unwrap_or_else(|| "sess-1".to_string());
            let client_id = parse_json_string_field(&body_str, "client_id")
                .filter(|s| !s.trim().is_empty())
                .unwrap_or_else(|| state.next_client_id());

            let existing_conn_id = state.subscribers.lock().ok().and_then(|subs| {
                subs.iter()
                    .rev()
                    .find(|s| s.session_id == session_id && s.client_id == client_id)
                    .map(|s| s.conn_id)
            });

            let res = {
                let Ok(mut mgr) = state.manager.lock() else {
                    return write_json(
                        &mut stream,
                        "500 Internal Server Error",
                        r#"{"ok":false,"error":"lock_poisoned"}"#,
                    );
                };
                mgr.force_takeover(&session_id, &client_id, existing_conn_id)
            };

            match res {
                Ok((prev_holder, info)) => {
                    let ready = Event::SessionReady {
                        session_id: info.id.clone(),
                        tools: info.tools.clone(),
                        permission_mode: info.permission_mode,
                        provider: info.provider.clone(),
                        model: info.model.clone(),
                    };
                    let ready_frame = format_sse(&ready);
                    let locked_frame = format_raw_sse(
                        "session_locked",
                        &session_locked_json(&session_id, &client_id),
                    );

                    let dropped = {
                        let mut dropped_conns = Vec::new();
                        if let Ok(mut subs) = state.subscribers.lock() {
                            subs.retain_mut(|sub| {
                                if sub.session_id != session_id {
                                    return true;
                                }
                                if sub.client_id == client_id {
                                    sub.holds_lock = true;
                                    let ok = sub.stream.write_all(ready_frame.as_bytes()).is_ok()
                                        && sub.stream.flush().is_ok();
                                    if !ok {
                                        dropped_conns.push((
                                            sub.session_id.clone(),
                                            sub.client_id.clone(),
                                            sub.conn_id,
                                        ));
                                    }
                                    return ok;
                                }
                                if prev_holder.as_deref() == Some(sub.client_id.as_str())
                                    || sub.holds_lock
                                {
                                    sub.holds_lock = false;
                                    let ok = sub.stream.write_all(locked_frame.as_bytes()).is_ok()
                                        && sub.stream.flush().is_ok();
                                    if !ok {
                                        dropped_conns.push((
                                            sub.session_id.clone(),
                                            sub.client_id.clone(),
                                            sub.conn_id,
                                        ));
                                    }
                                    return ok;
                                }
                                true
                            });
                        }
                        dropped_conns
                    };

                    state.release_dropped(dropped);
                    state.broadcast_state();
                    write_json(
                        &mut stream,
                        "200 OK",
                        &format!(r#"{{"ok":true,"session":{}}}"#, session_to_json(&info)),
                    )
                }
                Err(SessionError::Locked {
                    session_id,
                    locked_by,
                }) => write_json(
                    &mut stream,
                    "423 Locked",
                    &format!(
                        r#"{{"ok":false,"error":"session_locked","session_id":{},"locked_by":{}}}"#,
                        json_escape(&session_id),
                        json_escape(&locked_by)
                    ),
                ),
                Err(err) => write_json(
                    &mut stream,
                    "404 Not Found",
                    &format!(
                        r#"{{"ok":false,"error":{}}}"#,
                        json_escape(&err.to_string())
                    ),
                ),
            }
        }
        ("POST", "/sessions/delete") => {
            let body_str = String::from_utf8_lossy(&req.body);
            let Some(session_id) =
                parse_json_string_field(&body_str, "session_id").filter(|s| !s.trim().is_empty())
            else {
                return write_json(
                    &mut stream,
                    "400 Bad Request",
                    r#"{"ok":false,"error":"session_id is required"}"#,
                );
            };
            let client_id = parse_json_string_field(&body_str, "client_id")
                .filter(|s| !s.trim().is_empty())
                .unwrap_or_default();

            let res = {
                let Ok(mut mgr) = state.manager.lock() else {
                    return write_json(
                        &mut stream,
                        "500 Internal Server Error",
                        r#"{"ok":false,"error":"lock_poisoned"}"#,
                    );
                };
                mgr.delete_session(&session_id, &client_id)
            };

            match res {
                Ok(()) => {
                    let deleted_frame = format_raw_sse(
                        "session_deleted",
                        &format!(
                            r#"{{"type":"session_deleted","session_id":{}}}"#,
                            json_escape(&session_id)
                        ),
                    );
                    if let Ok(mut subs) = state.subscribers.lock() {
                        subs.retain_mut(|sub| {
                            if sub.session_id == session_id {
                                let _ = sub.stream.write_all(deleted_frame.as_bytes());
                                let _ = sub.stream.flush();
                                return false;
                            }
                            true
                        });
                    }
                    state.broadcast_state();
                    write_json(
                        &mut stream,
                        "200 OK",
                        &format!(r#"{{"ok":true,"deleted":{}}}"#, json_escape(&session_id)),
                    )
                }
                Err(SessionError::Locked {
                    session_id,
                    locked_by,
                }) => write_json(
                    &mut stream,
                    "423 Locked",
                    &format!(
                        r#"{{"ok":false,"error":"session_locked","session_id":{},"locked_by":{}}}"#,
                        json_escape(&session_id),
                        json_escape(&locked_by)
                    ),
                ),
                Err(err) => write_session_error(&mut stream, err),
            }
        }
        ("POST", "/sessions/interrupt") => {
            let body_str = String::from_utf8_lossy(&req.body);
            let session_id = parse_json_string_field(&body_str, "session_id")
                .unwrap_or_else(|| "sess-1".to_string());
            let client_id = parse_json_string_field(&body_str, "client_id").unwrap_or_default();

            let res = {
                let Ok(mut mgr) = state.manager.lock() else {
                    return write_json(
                        &mut stream,
                        "500 Internal Server Error",
                        r#"{"ok":false,"error":"lock_poisoned"}"#,
                    );
                };
                mgr.interrupt_session(&session_id, &client_id)
            };

            match res {
                Ok(()) => write_json(
                    &mut stream,
                    "200 OK",
                    &format!(
                        r#"{{"ok":true,"interrupted":true,"session_id":{}}}"#,
                        json_escape(&session_id)
                    ),
                ),
                Err(err) => write_session_error(&mut stream, err),
            }
        }
        ("POST", "/sessions/restart") => {
            let body_str = String::from_utf8_lossy(&req.body);
            let session_id = parse_json_string_field(&body_str, "session_id")
                .unwrap_or_else(|| "sess-1".to_string());
            let client_id = parse_json_string_field(&body_str, "client_id").unwrap_or_default();

            let res = {
                let Ok(mut mgr) = state.manager.lock() else {
                    return write_json(
                        &mut stream,
                        "500 Internal Server Error",
                        r#"{"ok":false,"error":"lock_poisoned"}"#,
                    );
                };
                mgr.restart_session(&session_id, &client_id)
            };

            match res {
                Ok(info) => {
                    if let Ok(mut subs) = state.subscribers.lock() {
                        for sub in subs.iter_mut() {
                            if sub.session_id == session_id {
                                sub.holds_lock = sub.client_id == client_id;
                            }
                        }
                    }
                    state.broadcast_state();
                    write_json(
                        &mut stream,
                        "200 OK",
                        &format!(r#"{{"ok":true,"session":{}}}"#, session_to_json(&info)),
                    )
                }
                Err(err) => write_session_error(&mut stream, err),
            }
        }
        ("POST", "/threads/park") => {
            let body_str = String::from_utf8_lossy(&req.body);
            let Some(session_id) =
                parse_json_string_field(&body_str, "session_id").filter(|s| !s.trim().is_empty())
            else {
                return write_json(
                    &mut stream,
                    "400 Bad Request",
                    r#"{"ok":false,"error":"session_id is required"}"#,
                );
            };

            let res = {
                let Ok(mut mgr) = state.manager.lock() else {
                    return write_json(
                        &mut stream,
                        "500 Internal Server Error",
                        r#"{"ok":false,"error":"lock_poisoned"}"#,
                    );
                };
                mgr.park_session(&session_id)
            };

            match res {
                Ok(parked) => write_json(
                    &mut stream,
                    "200 OK",
                    &format!(
                        r#"{{"ok":true,"parked":{parked},"session_id":{}}}"#,
                        json_escape(&session_id)
                    ),
                ),
                Err(err) => write_session_error(&mut stream, err),
            }
        }
        ("POST", "/permissions") => {
            let body_str = String::from_utf8_lossy(&req.body);
            let session_id = parse_json_string_field(&body_str, "session_id")
                .unwrap_or_else(|| "sess-1".to_string());
            let client_id = parse_json_string_field(&body_str, "client_id")
                .unwrap_or_else(|| "default_client".to_string());
            let Some(mode) = parse_json_string_field(&body_str, "mode")
                .and_then(|raw| PermissionMode::parse(&raw))
            else {
                return write_json(
                    &mut stream,
                    "400 Bad Request",
                    r#"{"ok":false,"error":"mode must be never, when_necessary, or always"}"#,
                );
            };
            let op_id = state.next_op_id();
            let res = dispatch_web_op(
                &mut stream,
                state,
                &session_id,
                &client_id,
                Op::SetPermissionMode {
                    id: op_id.clone(),
                    mode,
                },
                &op_id,
            );
            state.broadcast_state();
            res
        }
        ("POST", "/plan") => {
            let body_str = String::from_utf8_lossy(&req.body);
            let session_id = parse_json_string_field(&body_str, "session_id")
                .unwrap_or_else(|| "sess-1".to_string());
            let client_id = parse_json_string_field(&body_str, "client_id")
                .unwrap_or_else(|| "default_client".to_string());
            let enabled = match parse_json_string_field(&body_str, "enabled") {
                Some(raw) => match raw.trim().to_ascii_lowercase().as_str() {
                    "on" | "true" | "1" | "enable" | "enabled" => true,
                    "off" | "false" | "0" | "disable" | "disabled" => false,
                    _ => {
                        return write_json(
                            &mut stream,
                            "400 Bad Request",
                            r#"{"ok":false,"error":"enabled must be on or off"}"#,
                        );
                    }
                },
                None => body_str.contains("\"enabled\":true") || body_str.contains("\"enabled\": true"),
            };
            let op_id = state.next_op_id();
            dispatch_web_op(
                &mut stream,
                state,
                &session_id,
                &client_id,
                Op::SetPlanMode {
                    id: op_id.clone(),
                    enabled,
                },
                &op_id,
            )
        }
        ("GET", "/todos") => {
            let session_id = query
                .get("session_id")
                .cloned()
                .unwrap_or_else(|| "sess-1".to_string());
            let client_id = query
                .get("client_id")
                .cloned()
                .unwrap_or_else(|| "default_client".to_string());
            let op_id = state.next_op_id();
            dispatch_web_op(
                &mut stream,
                state,
                &session_id,
                &client_id,
                Op::GetPlan { id: op_id.clone() },
                &op_id,
            )
        }
        ("POST", "/todos") => {
            let val: serde_json::Value = match serde_json::from_slice(&req.body) {
                Ok(v) => v,
                Err(_) => {
                    return write_json(
                        &mut stream,
                        "400 Bad Request",
                        r#"{"ok":false,"error":"invalid json body"}"#,
                    );
                }
            };
            let session_id = val
                .get("session_id")
                .and_then(|v| v.as_str())
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .unwrap_or("sess-1")
                .to_string();
            let client_id = val
                .get("client_id")
                .and_then(|v| v.as_str())
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .unwrap_or("default_client")
                .to_string();
            let op_id = state.next_op_id();

            let op = if let Some(cmd) = val.get("command").and_then(|v| v.as_str()) {
                Op::TodoCommand {
                    id: op_id.clone(),
                    command: cmd.to_string(),
                }
            } else if let Some(arr) = val
                .get("items")
                .or_else(|| val.get("plan"))
                .or_else(|| val.get("todos"))
                .and_then(|v| v.as_array())
            {
                let items = match parse_plan_items_value(arr) {
                    Ok(v) => v,
                    Err(err) => {
                        return write_json(
                            &mut stream,
                            "400 Bad Request",
                            &format!(r#"{{"ok":false,"error":{}}}"#, json_escape(&err)),
                        );
                    }
                };
                let explanation = val
                    .get("explanation")
                    .and_then(|v| v.as_str())
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(ToString::to_string);
                Op::SetPlan {
                    id: op_id.clone(),
                    explanation,
                    items,
                }
            } else {
                Op::GetPlan { id: op_id.clone() }
            };

            dispatch_web_op(&mut stream, state, &session_id, &client_id, op, &op_id)
        }
        ("POST", "/approvals") => {
            let body_str = String::from_utf8_lossy(&req.body);
            let session_id = parse_json_string_field(&body_str, "session_id")
                .unwrap_or_else(|| "sess-1".to_string());
            let client_id = parse_json_string_field(&body_str, "client_id")
                .unwrap_or_else(|| "default_client".to_string());
            let Some(approval_id) =
                parse_json_string_field(&body_str, "approval_id").filter(|s| !s.trim().is_empty())
            else {
                return write_json(
                    &mut stream,
                    "400 Bad Request",
                    r#"{"ok":false,"error":"approval_id is required"}"#,
                );
            };
            let Some(decision) = parse_json_string_field(&body_str, "decision")
                .and_then(|raw| ApprovalDecision::parse(&raw))
            else {
                return write_json(
                    &mut stream,
                    "400 Bad Request",
                    r#"{"ok":false,"error":"decision must be allow or deny"}"#,
                );
            };

            let res = {
                let Ok(mut mgr) = state.manager.lock() else {
                    return write_json(
                        &mut stream,
                        "500 Internal Server Error",
                        r#"{"ok":false,"error":"lock_poisoned"}"#,
                    );
                };
                mgr.resolve_approval(&session_id, &client_id, &approval_id, decision)
            };

            match res {
                Ok(()) => write_json(
                    &mut stream,
                    "200 OK",
                    &format!(
                        r#"{{"ok":true,"approval_id":{},"decision":"{}"}}"#,
                        json_escape(&approval_id),
                        decision.as_str()
                    ),
                ),
                Err(SessionError::Locked {
                    session_id,
                    locked_by,
                }) => write_json(
                    &mut stream,
                    "423 Locked",
                    &format!(
                        r#"{{"ok":false,"error":"session_locked","session_id":{},"locked_by":{}}}"#,
                        json_escape(&session_id),
                        json_escape(&locked_by)
                    ),
                ),
                Err(SessionError::ApprovalNotFound(_)) | Err(SessionError::SessionNotFound(_)) => {
                    write_json(
                        &mut stream,
                        "404 Not Found",
                        r#"{"ok":false,"error":"approval_not_found"}"#,
                    )
                }
                Err(err) => write_json(
                    &mut stream,
                    "503 Service Unavailable",
                    &format!(
                        r#"{{"ok":false,"error":{}}}"#,
                        json_escape(&err.to_string())
                    ),
                ),
            }
        }
        ("GET", "/events") => {
            let session_id = query
                .get("session_id")
                .cloned()
                .unwrap_or_else(|| "sess-1".to_string());
            let client_id = query
                .get("client_id")
                .cloned()
                .unwrap_or_else(|| state.next_client_id());
            let conn_id = state.next_conn_id();

            let _ = stream.set_write_timeout(Some(Duration::from_secs(2)));

            let (lock_res, snap) = {
                let Ok(mut mgr) = state.manager.lock() else {
                    return write_json(
                        &mut stream,
                        "500 Internal Server Error",
                        r#"{"ok":false,"error":"lock_poisoned"}"#,
                    );
                };
                let lock_res = mgr.acquire_lock_with_conn(&session_id, &client_id, conn_id);
                let snap = mgr.snapshot();
                (lock_res, snap)
            };

            match lock_res {
                Ok(info) => {
                    let handshake: io::Result<()> = (|| {
                        stream.write_all(
                            b"HTTP/1.1 200 OK\r\nContent-Type: text/event-stream; charset=utf-8\r\nCache-Control: no-cache\r\nX-Accel-Buffering: no\r\nConnection: keep-alive\r\n\r\n",
                        )?;
                        let ready = Event::SessionReady {
                            session_id: info.id.clone(),
                            tools: info.tools.clone(),
                            permission_mode: info.permission_mode,
                            provider: info.provider.clone(),
                            model: info.model.clone(),
                        };
                        stream.write_all(format_sse(&ready).as_bytes())?;
                        stream.write_all(
                            format_raw_sse("state_snapshot", &state_to_json(&snap)).as_bytes(),
                        )?;
                        stream.flush()
                    })();
                    if let Err(err) = handshake {
                        if let Ok(mut mgr) = state.manager.lock() {
                            mgr.release_if_conn(&session_id, &client_id, conn_id);
                        }
                        state.broadcast_state();
                        return Err(err);
                    }

                    if let Ok(mut subs) = state.subscribers.lock() {
                        subs.retain(|s| !(s.session_id == session_id && s.client_id == client_id));
                        subs.push(SseSubscriber {
                            session_id,
                            client_id,
                            conn_id,
                            holds_lock: true,
                            stream,
                        });
                    }
                    state.broadcast_state();
                    Ok(())
                }
                Err(SessionError::Locked {
                    session_id: locked_sid,
                    locked_by,
                }) => {
                    stream.write_all(
                        b"HTTP/1.1 200 OK\r\nContent-Type: text/event-stream; charset=utf-8\r\nCache-Control: no-cache\r\nX-Accel-Buffering: no\r\nConnection: keep-alive\r\n\r\n",
                    )?;
                    stream.write_all(
                        format_raw_sse(
                            "session_locked",
                            &session_locked_json(&locked_sid, &locked_by),
                        )
                        .as_bytes(),
                    )?;
                    stream.write_all(
                        format_raw_sse("state_snapshot", &state_to_json(&snap)).as_bytes(),
                    )?;
                    stream.flush()?;

                    if let Ok(mut subs) = state.subscribers.lock() {
                        subs.retain(|s| !(s.session_id == session_id && s.client_id == client_id));
                        subs.push(SseSubscriber {
                            session_id,
                            client_id,
                            conn_id,
                            holds_lock: false,
                            stream,
                        });
                    }
                    state.broadcast_state();
                    Ok(())
                }
                Err(err) => write_json(
                    &mut stream,
                    "404 Not Found",
                    &format!(
                        r#"{{"ok":false,"error":{}}}"#,
                        json_escape(&err.to_string())
                    ),
                ),
            }
        }
        ("POST", "/prompt") => {
            let body_str = String::from_utf8_lossy(&req.body);
            let session_id = parse_json_string_field(&body_str, "session_id")
                .unwrap_or_else(|| "sess-1".to_string());
            let client_id = parse_json_string_field(&body_str, "client_id")
                .unwrap_or_else(|| "default_client".to_string());
            let input = extract_prompt_input(&req.content_type, &body_str);
            let Some(prompt) = input.filter(|s| !s.trim().is_empty()) else {
                return write_json(
                    &mut stream,
                    "400 Bad Request",
                    r#"{"ok":false,"error":"prompt input is required"}"#,
                );
            };
            let op_id = state.next_op_id();
            dispatch_web_op(
                &mut stream,
                state,
                &session_id,
                &client_id,
                Op::Prompt {
                    id: op_id.clone(),
                    input: prompt,
                },
                &op_id,
            )
        }
        ("POST", "/reset") => {
            let body_str = String::from_utf8_lossy(&req.body);
            let session_id = parse_json_string_field(&body_str, "session_id")
                .unwrap_or_else(|| "sess-1".to_string());
            let client_id = parse_json_string_field(&body_str, "client_id")
                .unwrap_or_else(|| "default_client".to_string());
            let op_id = state.next_op_id();
            dispatch_web_op(
                &mut stream,
                state,
                &session_id,
                &client_id,
                Op::Reset { id: op_id.clone() },
                &op_id,
            )
        }
        ("POST", "/sessions/compact") => {
            let body_str = String::from_utf8_lossy(&req.body);
            let session_id = parse_json_string_field(&body_str, "session_id")
                .unwrap_or_else(|| "sess-1".to_string());
            let client_id = parse_json_string_field(&body_str, "client_id")
                .unwrap_or_else(|| "default_client".to_string());
            let keep_recent_turns = parse_json_usize_field(&body_str, "keep_recent_turns");
            let focus = parse_json_string_field(&body_str, "focus")
                .map(|s| s.trim().to_string())
                .filter(|s| !s.is_empty());
            let op_id = state.next_op_id();
            dispatch_web_op(
                &mut stream,
                state,
                &session_id,
                &client_id,
                Op::Compact {
                    id: op_id.clone(),
                    keep_recent_turns,
                    focus,
                },
                &op_id,
            )
        }
        ("GET", "/tools") => {
            let session_id = query
                .get("session_id")
                .cloned()
                .unwrap_or_else(|| "sess-1".to_string());
            let info = state
                .manager
                .lock()
                .ok()
                .and_then(|m| m.session_info(&session_id));
            match info {
                Some(s) => write_json(&mut stream, "200 OK", &session_to_json(&s)),
                None => write_json(
                    &mut stream,
                    "404 Not Found",
                    r#"{"ok":false,"error":"session_not_found"}"#,
                ),
            }
        }
        ("GET", "/history") => {
            let session_id = query
                .get("session_id")
                .cloned()
                .unwrap_or_else(|| "sess-1".to_string());
            let client_id = query
                .get("client_id")
                .cloned()
                .unwrap_or_else(|| "default_client".to_string());
            let op_id = state.next_op_id();
            dispatch_web_op(
                &mut stream,
                state,
                &session_id,
                &client_id,
                Op::GetHistory { id: op_id.clone() },
                &op_id,
            )
        }
        _ => write_json(
            &mut stream,
            "404 Not Found",
            r#"{"ok":false,"error":"not_found"}"#,
        ),
    }
}

fn dispatch_web_op(
    stream: &mut TcpStream,
    state: &SharedState,
    session_id: &str,
    client_id: &str,
    op: Op,
    op_id: &str,
) -> io::Result<()> {
    let res = {
        let Ok(mut mgr) = state.manager.lock() else {
            return write_json(
                stream,
                "500 Internal Server Error",
                r#"{"ok":false,"error":"lock_poisoned"}"#,
            );
        };
        mgr.dispatch(session_id, client_id, op)
    };

    match res {
        Ok(()) => write_json(
            stream,
            "200 OK",
            &format!(r#"{{"ok":true,"op_id":"{op_id}"}}"#),
        ),
        Err(SessionError::Locked {
            session_id,
            locked_by,
        }) => write_json(
            stream,
            "423 Locked",
            &format!(
                r#"{{"ok":false,"error":"session_locked","session_id":{},"locked_by":{}}}"#,
                json_escape(&session_id),
                json_escape(&locked_by)
            ),
        ),
        Err(SessionError::SessionNotFound(_)) => write_json(
            stream,
            "404 Not Found",
            r#"{"ok":false,"error":"session_not_found"}"#,
        ),
        Err(err) => write_json(
            stream,
            "503 Service Unavailable",
            &format!(
                r#"{{"ok":false,"error":{}}}"#,
                json_escape(&err.to_string())
            ),
        ),
    }
}

fn load_asset(rel_path: &str, fallback: &str) -> String {
    if let Ok(dev_dir) = env::var("ATHENA_DEV_ASSETS_DIR") {
        let trimmed = dev_dir.trim();
        if !trimmed.is_empty() {
            let candidate = Path::new(trimmed).join(rel_path);
            if candidate.is_file()
                && let Ok(content) = fs::read_to_string(candidate)
            {
                return content;
            }
        }
    }
    fallback.to_string()
}

fn write_json(stream: &mut TcpStream, status: &str, body: &str) -> io::Result<()> {
    write_response(
        stream,
        status,
        "application/json; charset=utf-8",
        body.as_bytes(),
    )
}

fn write_response(
    stream: &mut TcpStream,
    status: &str,
    content_type: &str,
    body: &[u8],
) -> io::Result<()> {
    write_response_with_headers(stream, status, content_type, "", body)
}

fn write_response_with_headers(
    stream: &mut TcpStream,
    status: &str,
    content_type: &str,
    extra_headers: &str,
    body: &[u8],
) -> io::Result<()> {
    let header = format!(
        "HTTP/1.1 {status}\r\nContent-Type: {content_type}\r\nContent-Length: {}\r\nX-Content-Type-Options: nosniff\r\n{extra_headers}Connection: close\r\n\r\n",
        body.len()
    );
    stream.write_all(header.as_bytes())?;
    stream.write_all(body)?;
    stream.flush()
}

fn read_http_request(stream: &mut TcpStream) -> Result<Option<HttpRequest>, HttpParseError> {
    let _ = stream.set_read_timeout(Some(Duration::from_secs(10)));
    let mut buf = Vec::with_capacity(2048);
    let mut chunk = [0u8; 1024];

    let header_end = loop {
        if let Some(pos) = find_header_end(&buf) {
            break pos;
        }
        if buf.len() >= MAX_HEADER_BYTES {
            return Err(HttpParseError::HeadersTooLarge);
        }
        let n = stream.read(&mut chunk).map_err(HttpParseError::Io)?;
        if n == 0 {
            return Ok(None);
        }
        buf.extend_from_slice(&chunk[..n]);
    };

    let header_bytes = &buf[..header_end];
    let header_str = String::from_utf8_lossy(header_bytes);
    let mut lines = header_str.split("\r\n");

    let request_line = lines.next().unwrap_or_default();
    let mut parts = request_line.split_whitespace();
    let method = parts.next().unwrap_or_default().to_string();
    let path = parts.next().unwrap_or_default().to_string();
    if method.is_empty() || path.is_empty() {
        return Err(HttpParseError::BadRequest("malformed_request_line"));
    }

    let mut content_length: Option<usize> = None;
    let mut content_type = String::new();
    let mut host = None;
    let mut origin = None;
    let mut sec_fetch_site = None;
    let mut cookie = None;
    let mut auth_header = None;
    for line in lines {
        if let Some((k, v)) = line.split_once(':') {
            let val = v.trim();
            if k.eq_ignore_ascii_case("transfer-encoding") {
                if !val.eq_ignore_ascii_case("identity") {
                    return Err(HttpParseError::NotImplemented(
                        "transfer_encoding_not_supported",
                    ));
                }
            } else if k.eq_ignore_ascii_case("content-length") {
                let parsed = val
                    .parse::<usize>()
                    .map_err(|_| HttpParseError::BadRequest("invalid_content_length"))?;
                if let Some(prev) = content_length
                    && prev != parsed
                {
                    return Err(HttpParseError::BadRequest("conflicting_content_length"));
                }
                content_length = Some(parsed);
            } else if k.eq_ignore_ascii_case("content-type") {
                content_type = val.to_string();
            } else if k.eq_ignore_ascii_case("host") {
                host = Some(val.to_string());
            } else if k.eq_ignore_ascii_case("origin") {
                origin = Some(val.to_string());
            } else if k.eq_ignore_ascii_case("sec-fetch-site") {
                sec_fetch_site = Some(val.to_string());
            } else if k.eq_ignore_ascii_case("cookie") {
                cookie = Some(val.to_string());
            } else if k.eq_ignore_ascii_case("x-athena-token") {
                auth_header = Some(val.to_string());
            }
        }
    }

    let content_length = content_length.unwrap_or(0);
    if content_length > MAX_BODY_BYTES {
        return Err(HttpParseError::BodyTooLarge);
    }

    let body_start = header_end + 4;
    let mut body = buf[body_start..].to_vec();
    while body.len() < content_length {
        let remaining = content_length - body.len();
        let to_read = remaining.min(chunk.len());
        let n = stream
            .read(&mut chunk[..to_read])
            .map_err(HttpParseError::Io)?;
        if n == 0 {
            return Err(HttpParseError::BadRequest("truncated_request_body"));
        }
        body.extend_from_slice(&chunk[..n]);
    }
    body.truncate(content_length);

    Ok(Some(HttpRequest {
        method,
        path,
        content_type,
        host,
        origin,
        sec_fetch_site,
        cookie,
        auth_header,
        body,
    }))
}

fn generate_auth_token() -> String {
    let mut bytes = [0u8; 32];
    let filled = fs::File::open("/dev/urandom")
        .and_then(|mut f| f.read_exact(&mut bytes))
        .is_ok();
    if !filled {
        let mut seed = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_nanos() as u64)
            .unwrap_or(0x9e37_79b9_7f4a_7c15)
            ^ (std::process::id() as u64).rotate_left(17);
        for chunk in bytes.chunks_mut(8) {
            seed = seed.wrapping_add(0x9e37_79b9_7f4a_7c15);
            let mut z = seed;
            z = (z ^ (z >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
            z = (z ^ (z >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
            z ^= z >> 31;
            chunk.copy_from_slice(&z.to_le_bytes());
        }
    }
    let mut hex = String::with_capacity(64);
    for b in bytes {
        use std::fmt::Write as _;
        let _ = write!(&mut hex, "{b:02x}");
    }
    hex
}

fn is_allowed_host(host: Option<&str>, bound_port: u16) -> bool {
    let Some(raw) = host.map(str::trim).filter(|s| !s.is_empty()) else {
        return false;
    };
    let lower = raw.to_ascii_lowercase();
    let (name, port) = if let Some(rest) = lower.strip_prefix("[::1]") {
        match rest {
            "" => ("[::1]", None),
            _ if rest.starts_with(':') => ("[::1]", Some(&rest[1..])),
            _ => return false,
        }
    } else if let Some((h, p)) = lower.split_once(':') {
        (h, Some(p))
    } else {
        (lower.as_str(), None)
    };

    if !matches!(name, "127.0.0.1" | "localhost" | "[::1]") {
        return false;
    }
    match port {
        None => true,
        Some(p) => p.parse::<u16>().ok() == Some(bound_port),
    }
}

fn is_allowed_origin(origin: Option<&str>, bound_port: u16) -> bool {
    let Some(raw) = origin.map(str::trim).filter(|s| !s.is_empty()) else {
        return true;
    };
    let lower = raw.to_ascii_lowercase();
    lower == format!("http://127.0.0.1:{bound_port}")
        || lower == format!("http://localhost:{bound_port}")
        || lower == format!("http://[::1]:{bound_port}")
}

fn is_allowed_fetch_site(sec_fetch_site: Option<&str>) -> bool {
    let Some(raw) = sec_fetch_site.map(str::trim).filter(|s| !s.is_empty()) else {
        return true;
    };
    raw.eq_ignore_ascii_case("same-origin") || raw.eq_ignore_ascii_case("none")
}

fn is_json_content_type(content_type: &str) -> bool {
    let media = content_type.split(';').next().unwrap_or("").trim();
    media.eq_ignore_ascii_case("application/json")
}

fn is_authorized(req: &HttpRequest, expected_token: &str) -> bool {
    if let Some(header_tok) = req.auth_header.as_deref()
        && constant_time_eq(header_tok.as_bytes(), expected_token.as_bytes())
    {
        return true;
    }
    if let Some(cookie_hdr) = req.cookie.as_deref() {
        for part in cookie_hdr.split(';') {
            if let Some((k, v)) = part.trim().split_once('=')
                && k.trim() == "athena_token"
                && constant_time_eq(v.trim().as_bytes(), expected_token.as_bytes())
            {
                return true;
            }
        }
    }
    false
}

fn constant_time_eq(a: &[u8], b: &[u8]) -> bool {
    if a.len() != b.len() {
        return false;
    }
    let mut diff = 0u8;
    for (&x, &y) in a.iter().zip(b.iter()) {
        diff |= x ^ y;
    }
    diff == 0
}

fn find_header_end(buf: &[u8]) -> Option<usize> {
    buf.windows(4).position(|w| w == b"\r\n\r\n")
}

fn parse_query(query: &str) -> HashMap<String, String> {
    let mut map = HashMap::new();
    for pair in query.split('&') {
        if pair.is_empty() {
            continue;
        }
        if let Some((k, v)) = pair.split_once('=') {
            map.insert(percent_decode(k), percent_decode(v));
        }
    }
    map
}

fn percent_decode(input: &str) -> String {
    let bytes = input.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%'
            && i + 2 < bytes.len()
            && let Ok(hex) = std::str::from_utf8(&bytes[i + 1..i + 3])
            && let Ok(val) = u8::from_str_radix(hex, 16)
        {
            out.push(val);
            i += 3;
            continue;
        }
        if bytes[i] == b'+' {
            out.push(b' ');
        } else {
            out.push(bytes[i]);
        }
        i += 1;
    }
    String::from_utf8_lossy(&out).to_string()
}

/// Extracts `input` from `{"input":"..."}` or falls back to plain text body.
fn extract_prompt_input(content_type: &str, body: &str) -> Option<String> {
    let trimmed = body.trim();
    if trimmed.is_empty() {
        return None;
    }
    if content_type.contains("application/json") || trimmed.starts_with('{') {
        return parse_json_string_field(trimmed, "input");
    }
    Some(trimmed.to_string())
}

fn parse_json_string_field(json: &str, field: &str) -> Option<String> {
    let val = serde_json::from_str::<serde_json::Value>(json).ok()?;
    val.get(field)
        .and_then(|v| v.as_str())
        .map(ToString::to_string)
}

fn parse_json_usize_field(json: &str, field: &str) -> Option<usize> {
    let val = serde_json::from_str::<serde_json::Value>(json).ok()?;
    val.get(field)
        .and_then(|v| v.as_u64())
        .and_then(|n| usize::try_from(n).ok())
}

fn write_session_error(stream: &mut TcpStream, err: SessionError) -> io::Result<()> {
    match err {
        SessionError::Locked {
            session_id,
            locked_by,
        } => write_json(
            stream,
            "423 Locked",
            &format!(
                r#"{{"ok":false,"error":"session_locked","session_id":{},"locked_by":{}}}"#,
                json_escape(&session_id),
                json_escape(&locked_by)
            ),
        ),
        other => write_json(
            stream,
            "404 Not Found",
            &format!(
                r#"{{"ok":false,"error":{}}}"#,
                json_escape(&other.to_string())
            ),
        ),
    }
}

fn load_custom_providers(state: &SharedState) -> CustomProvidersConfig {
    match &state.providers_dir_override {
        Some(dir) => CustomProvidersConfig::load_from_dir(dir),
        None => CustomProvidersConfig::load_default(),
    }
}

fn save_custom_providers(state: &SharedState, cfg: &CustomProvidersConfig) -> Result<(), String> {
    match &state.providers_dir_override {
        Some(dir) => cfg.save_to_dir(dir),
        None => cfg.save_default(),
    }
}
