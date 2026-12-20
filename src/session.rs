use std::collections::{BTreeMap, HashMap};
use std::fmt;
use std::fs::{self, OpenOptions};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::mpsc::{self, Receiver, Sender};
use std::thread;

use crate::agent::Agent;
use crate::history::{
    ConversationHistory, JsonlSessionStore, SessionMeta, SessionStore, now_millis,
};
use crate::model::Model;
use crate::protocol::{
    AgentSession, Event, Op, PendingApprovals, deny_all_pending, new_pending_approvals,
    run_channel_session,
};
use crate::types::{ApprovalDecision, PermissionMode, ToolSpec};
use crate::workspace::Workspace;

/// Factory creating a fresh `Agent<M>` bound to a given `Workspace`.
pub type AgentFactory<M> = Box<dyn FnMut(&Workspace) -> Agent<M> + Send>;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WorkspaceSnapshot {
    pub id: String,
    pub name: String,
    pub path: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SessionInfo {
    pub id: String,
    pub workspace_id: String,
    pub title: String,
    pub thread_name: String,
    pub locked_by: Option<String>,
    pub observer_count: usize,
    pub permission_mode: PermissionMode,
    pub provider: String,
    pub model: String,
    pub tools: Vec<ToolSpec>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StateSnapshot {
    pub workspaces: Vec<WorkspaceSnapshot>,
    pub sessions: Vec<SessionInfo>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SessionError {
    WorkspaceNotFound(String),
    InvalidWorkspace(String),
    SessionNotFound(String),
    ApprovalNotFound(String),
    Locked {
        session_id: String,
        locked_by: String,
    },
    ChannelClosed(String),
}

impl fmt::Display for SessionError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::WorkspaceNotFound(id) => write!(f, "workspace not found: {id}"),
            Self::InvalidWorkspace(msg) => write!(f, "invalid workspace: {msg}"),
            Self::SessionNotFound(id) => write!(f, "session not found: {id}"),
            Self::ApprovalNotFound(id) => write!(f, "pending approval not found: {id}"),
            Self::Locked {
                session_id,
                locked_by,
            } => write!(f, "session [{session_id}] is locked by {locked_by}"),
            Self::ChannelClosed(id) => write!(f, "session [{id}] worker thread stopped"),
        }
    }
}

impl std::error::Error for SessionError {}

/// Process-level atomic lock file under `<workspace>/.athena/sessions/<session_id>.lock`.
/// Prevents two separate OS processes (e.g. two terminal/web instances) from attaching to the same session.
#[derive(Debug)]
struct SessionFileLock {
    path: PathBuf,
}

impl SessionFileLock {
    fn acquire(workspace_root: &Path, session_id: &str, client_id: &str) -> Result<Self, String> {
        let dir = workspace_root.join(".athena").join("sessions");
        fs::create_dir_all(&dir).map_err(|e| format!("failed to create lock dir: {e}"))?;
        let lock_path = dir.join(format!("{session_id}.lock"));

        for attempt in 0..2 {
            match OpenOptions::new()
                .write(true)
                .create_new(true)
                .open(&lock_path)
            {
                Ok(mut file) => {
                    let pid = std::process::id();
                    let _ = writeln!(file, "pid={pid}\nclient={client_id}");
                    return Ok(Self { path: lock_path });
                }
                Err(err) if err.kind() == std::io::ErrorKind::AlreadyExists => {
                    let owner = fs::read_to_string(&lock_path).unwrap_or_default();
                    let holder_pid =
                        parse_lock_field(&owner, "pid").and_then(|s| s.parse::<u32>().ok());
                    let holder_client =
                        parse_lock_field(&owner, "client").unwrap_or("another process");

                    if attempt == 0
                        && let Some(pid) = holder_pid
                        && pid != std::process::id()
                        && !is_process_alive(pid)
                    {
                        let _ = fs::remove_file(&lock_path);
                        continue;
                    }
                    return Err(format!("pid:{} ({holder_client})", holder_pid.unwrap_or(0)));
                }
                Err(err) => {
                    return Err(format!("failed to create lock file: {err}"));
                }
            }
        }

        Err("lock held by another interface".to_string())
    }
}

impl Drop for SessionFileLock {
    fn drop(&mut self) {
        let _ = fs::remove_file(&self.path);
    }
}

fn parse_lock_field<'a>(content: &'a str, key: &str) -> Option<&'a str> {
    let prefix = format!("{key}=");
    content
        .lines()
        .find_map(|line| line.strip_prefix(&prefix).map(str::trim))
}

#[cfg(unix)]
fn is_process_alive(pid: u32) -> bool {
    Command::new("kill")
        .args(["-0", &pid.to_string()])
        .status()
        .map(|s| s.success())
        .unwrap_or(false)
}

#[cfg(not(unix))]
fn is_process_alive(_pid: u32) -> bool {
    true
}

struct SessionEntry {
    info: SessionInfo,
    workspace_root: PathBuf,
    op_tx: Sender<Op>,
    pending_approvals: PendingApprovals,
    writer_conn_id: Option<u64>,
    observer_conns: HashMap<String, u64>,
    worker: Option<thread::JoinHandle<()>>,
    file_lock: Option<SessionFileLock>,
}

impl Drop for SessionEntry {
    fn drop(&mut self) {
        deny_all_pending(&self.pending_approvals);
        self.file_lock.take();
        let _ = self.op_tx.send(Op::Shutdown {
            id: "session_drop".to_string(),
        });
        if let Some(handle) = self.worker.take() {
            let _ = handle.join();
        }
    }
}

/// Manages workspaces (folders) and sessions (conversations).
/// Guarantees:
/// 1. Each session is owned and executed exclusively by a single dedicated worker thread.
/// 2. Each session can only be locked/controlled by one client/UI at a time.
/// 3. Tracks active observers with per-connection IDs to prevent refresh race conditions.
pub struct SessionManager<M: Model + Send + 'static> {
    workspaces: BTreeMap<String, Workspace>,
    sessions: BTreeMap<String, SessionEntry>,
    factory: AgentFactory<M>,
    event_forwarder: Sender<(String, Event)>,
    next_workspace_seq: usize,
    next_session_seq: usize,
}

impl<M: Model + Send + 'static> SessionManager<M> {
    pub fn new(factory: AgentFactory<M>, event_forwarder: Sender<(String, Event)>) -> Self {
        Self {
            workspaces: BTreeMap::new(),
            sessions: BTreeMap::new(),
            factory,
            event_forwarder,
            next_workspace_seq: 1,
            next_session_seq: 1,
        }
    }

    /// Registers an existing directory as a workspace (reuses existing workspace if canonical path matches).
    pub fn open_workspace(
        &mut self,
        path: impl AsRef<Path>,
    ) -> Result<WorkspaceSnapshot, SessionError> {
        let candidate = Workspace::open("tmp", path).map_err(SessionError::InvalidWorkspace)?;
        if let Some(existing) = self.workspaces.values().find(|w| w.root == candidate.root) {
            return Ok(WorkspaceSnapshot {
                id: existing.id.clone(),
                name: existing.name.clone(),
                path: existing.root.display().to_string(),
            });
        }

        let id = format!("ws-{}", self.next_workspace_seq);
        self.next_workspace_seq += 1;
        let ws = Workspace {
            id: id.clone(),
            name: candidate.name,
            root: candidate.root,
        };
        let snap = WorkspaceSnapshot {
            id: ws.id.clone(),
            name: ws.name.clone(),
            path: ws.root.display().to_string(),
        };
        self.workspaces.insert(id, ws.clone());

        // Restore any previously persisted sessions inside `<workspace>/.athena/sessions/`.
        let store = JsonlSessionStore::for_workspace(&ws.root);
        if let Ok(metas) = store.list_sessions() {
            for meta in metas {
                if self.sessions.contains_key(&meta.id) {
                    continue;
                }
                if let Some(num) = meta
                    .id
                    .strip_prefix("sess-")
                    .and_then(|s| s.parse::<usize>().ok())
                {
                    self.next_session_seq = self.next_session_seq.max(num + 1);
                }
                let _ = self.spawn_session(&ws, meta, store.clone());
            }
        }

        Ok(snap)
    }

    /// Creates a new session inside `workspace_id`, persists metadata, and spawns its dedicated worker thread.
    pub fn create_session(
        &mut self,
        workspace_id: &str,
        title: Option<String>,
    ) -> Result<SessionInfo, SessionError> {
        let ws = self
            .workspaces
            .get(workspace_id)
            .cloned()
            .ok_or_else(|| SessionError::WorkspaceNotFound(workspace_id.to_string()))?;

        let session_id = format!("sess-{}", self.next_session_seq);
        self.next_session_seq += 1;

        let title = title.unwrap_or_else(|| format!("Session {}", self.next_session_seq - 1));
        let now = now_millis();
        let mut store = JsonlSessionStore::for_workspace(&ws.root);

        // Probe factory defaults once to record initial model/provider/permission metadata cleanly.
        let base = (self.factory)(&ws);
        let (model_backend, tools, config) = base.into_parts();
        let (provider, model) = model_backend
            .model_label()
            .unwrap_or_else(|| ("custom".to_string(), "scripted".to_string()));
        let meta = SessionMeta {
            id: session_id,
            title,
            created_at_ms: now,
            updated_at_ms: now,
            permission_mode: config.permission_mode,
            provider,
            model,
        };
        let _ = store.save_meta(&meta);

        let history =
            ConversationHistory::with_store(&meta.id, &config.system_prompt, Box::new(store));
        let agent = Agent::with_history(model_backend, tools, config, history, Some(meta.clone()));
        self.register_agent_session(&ws, meta, agent)
    }

    /// Permanently deletes `session_id` (stops its worker thread and removes `.meta.json` / `.jsonl` / `.lock`).
    /// Rejects deletion with `SessionError::Locked` if another client currently holds the session lock.
    pub fn delete_session(
        &mut self,
        session_id: &str,
        client_id: &str,
    ) -> Result<(), SessionError> {
        let entry = self
            .sessions
            .get(session_id)
            .ok_or_else(|| SessionError::SessionNotFound(session_id.to_string()))?;

        if let Some(holder) = &entry.info.locked_by
            && holder != client_id
        {
            return Err(SessionError::Locked {
                session_id: session_id.to_string(),
                locked_by: holder.clone(),
            });
        }

        let removed = self
            .sessions
            .remove(session_id)
            .ok_or_else(|| SessionError::SessionNotFound(session_id.to_string()))?;
        let ws_root = removed.workspace_root.clone();
        drop(removed);

        let mut store = JsonlSessionStore::for_workspace(&ws_root);
        let _ = store.delete_session(session_id);
        Ok(())
    }

    fn spawn_session(
        &mut self,
        ws: &Workspace,
        meta: SessionMeta,
        store: JsonlSessionStore,
    ) -> Result<SessionInfo, SessionError> {
        let base = (self.factory)(ws);
        let (model_backend, tools, config) = base.into_parts();
        let history =
            ConversationHistory::with_store(&meta.id, &config.system_prompt, Box::new(store));
        let agent = Agent::with_history(model_backend, tools, config, history, Some(meta.clone()));
        self.register_agent_session(ws, meta, agent)
    }

    fn register_agent_session(
        &mut self,
        ws: &Workspace,
        meta: SessionMeta,
        agent: Agent<M>,
    ) -> Result<SessionInfo, SessionError> {
        let session_id = meta.id;
        let thread_name = format!("athena-{session_id}");
        let tools = agent.tool_specs();
        let permission_mode = agent.permission_mode();
        let (provider, model) = agent.model_label();
        let pending_approvals = new_pending_approvals();
        let agent_session = AgentSession::with_approvals(
            session_id.clone(),
            agent,
            std::sync::Arc::clone(&pending_approvals),
        );

        let (op_tx, op_rx) = mpsc::channel();
        let (local_ev_tx, local_ev_rx): (Sender<Event>, Receiver<Event>) = mpsc::channel();

        let forwarder = self.event_forwarder.clone();
        let sid_for_fwd = session_id.clone();
        thread::spawn(move || {
            while let Ok(ev) = local_ev_rx.recv() {
                if forwarder.send((sid_for_fwd.clone(), ev)).is_err() {
                    break;
                }
            }
        });

        let worker = thread::Builder::new()
            .name(thread_name.clone())
            .spawn(move || run_channel_session(agent_session, op_rx, local_ev_tx))
            .map_err(|e| SessionError::ChannelClosed(format!("{session_id}: {e}")))?;

        let info = SessionInfo {
            id: session_id.clone(),
            workspace_id: ws.id.clone(),
            title: meta.title,
            thread_name,
            locked_by: None,
            observer_count: 0,
            permission_mode,
            provider,
            model,
            tools,
        };

        self.sessions.insert(
            session_id,
            SessionEntry {
                info: info.clone(),
                workspace_root: ws.root.clone(),
                op_tx,
                pending_approvals,
                writer_conn_id: None,
                observer_conns: HashMap::new(),
                worker: Some(worker),
                file_lock: None,
            },
        );

        Ok(info)
    }

    /// Acquires exclusive control of `session_id` for `client_id` without a specific connection ID.
    pub fn acquire_lock(
        &mut self,
        session_id: &str,
        client_id: &str,
    ) -> Result<SessionInfo, SessionError> {
        self.acquire_lock_internal(session_id, client_id, None)
    }

    /// Acquires exclusive control for a specific connection (`conn_id`).
    /// If already locked by another client, registers `client_id` as a deduplicated passive observer
    /// and returns `SessionError::Locked`.
    pub fn acquire_lock_with_conn(
        &mut self,
        session_id: &str,
        client_id: &str,
        conn_id: u64,
    ) -> Result<SessionInfo, SessionError> {
        self.acquire_lock_internal(session_id, client_id, Some(conn_id))
    }

    fn acquire_lock_internal(
        &mut self,
        session_id: &str,
        client_id: &str,
        conn_id: Option<u64>,
    ) -> Result<SessionInfo, SessionError> {
        let entry = self
            .sessions
            .get_mut(session_id)
            .ok_or_else(|| SessionError::SessionNotFound(session_id.to_string()))?;

        if let Some(holder) = &entry.info.locked_by {
            if holder == client_id {
                if let Some(cid) = conn_id {
                    entry.writer_conn_id = Some(cid);
                }
                entry.observer_conns.remove(client_id);
                entry.info.observer_count = entry.observer_conns.len();
                return Ok(entry.info.clone());
            }

            if let Some(cid) = conn_id {
                entry.observer_conns.insert(client_id.to_string(), cid);
                entry.info.observer_count = entry.observer_conns.len();
            }

            return Err(SessionError::Locked {
                session_id: session_id.to_string(),
                locked_by: holder.clone(),
            });
        }

        if entry.file_lock.is_none() {
            match SessionFileLock::acquire(&entry.workspace_root, session_id, client_id) {
                Ok(lock) => entry.file_lock = Some(lock),
                Err(holder) => {
                    if let Some(cid) = conn_id {
                        entry.observer_conns.insert(client_id.to_string(), cid);
                        entry.info.observer_count = entry.observer_conns.len();
                    }
                    return Err(SessionError::Locked {
                        session_id: session_id.to_string(),
                        locked_by: holder,
                    });
                }
            }
        }

        entry.info.locked_by = Some(client_id.to_string());
        if let Some(cid) = conn_id {
            entry.writer_conn_id = Some(cid);
        }
        entry.observer_conns.remove(client_id);
        entry.info.observer_count = entry.observer_conns.len();
        Ok(entry.info.clone())
    }

    /// Transfers exclusive control of `session_id` to `new_client_id`, demoting any
    /// previous in-process lock holder to an observer and denying pending approvals.
    pub fn force_takeover(
        &mut self,
        session_id: &str,
        new_client_id: &str,
        new_conn_id: Option<u64>,
    ) -> Result<(Option<String>, SessionInfo), SessionError> {
        let entry = self
            .sessions
            .get_mut(session_id)
            .ok_or_else(|| SessionError::SessionNotFound(session_id.to_string()))?;

        let prev_holder = entry.info.locked_by.clone();
        if prev_holder.as_deref() == Some(new_client_id) {
            if let Some(cid) = new_conn_id {
                entry.writer_conn_id = Some(cid);
            }
            entry.observer_conns.remove(new_client_id);
            entry.info.observer_count = entry.observer_conns.len();
            return Ok((None, entry.info.clone()));
        }

        deny_all_pending(&entry.pending_approvals);

        if let Some(old_client) = &prev_holder
            && let Some(old_conn) = entry.writer_conn_id.take()
        {
            entry.observer_conns.insert(old_client.clone(), old_conn);
        }

        entry.file_lock.take();
        match SessionFileLock::acquire(&entry.workspace_root, session_id, new_client_id) {
            Ok(lock) => entry.file_lock = Some(lock),
            Err(holder) => {
                return Err(SessionError::Locked {
                    session_id: session_id.to_string(),
                    locked_by: holder,
                });
            }
        }

        let preserved_conn = new_conn_id.or_else(|| entry.observer_conns.remove(new_client_id));
        entry.observer_conns.remove(new_client_id);
        entry.info.locked_by = Some(new_client_id.to_string());
        entry.writer_conn_id = preserved_conn;
        entry.info.observer_count = entry.observer_conns.len();

        Ok((prev_holder, entry.info.clone()))
    }

    /// Unconditionally releases the exclusive lock if `client_id` currently owns it.
    pub fn release_lock(&mut self, session_id: &str, client_id: &str) -> bool {
        let Some(entry) = self.sessions.get_mut(session_id) else {
            return false;
        };
        let mut changed = false;
        if entry.info.locked_by.as_deref() == Some(client_id) {
            deny_all_pending(&entry.pending_approvals);
            entry.info.locked_by = None;
            entry.writer_conn_id = None;
            entry.file_lock.take();
            changed = true;
        }
        if entry.observer_conns.remove(client_id).is_some() {
            entry.info.observer_count = entry.observer_conns.len();
            changed = true;
        }
        changed
    }

    /// Releases a writer lock or observer entry ONLY if its stored `conn_id` matches.
    /// Prevents a stale disconnect from an older page refresh from dropping a newer connection's lock.
    pub fn release_if_conn(&mut self, session_id: &str, client_id: &str, conn_id: u64) -> bool {
        let Some(entry) = self.sessions.get_mut(session_id) else {
            return false;
        };
        let mut changed = false;

        if entry.info.locked_by.as_deref() == Some(client_id)
            && entry.writer_conn_id == Some(conn_id)
        {
            deny_all_pending(&entry.pending_approvals);
            entry.info.locked_by = None;
            entry.writer_conn_id = None;
            entry.file_lock.take();
            changed = true;
        }

        if entry.observer_conns.get(client_id) == Some(&conn_id) {
            entry.observer_conns.remove(client_id);
            entry.info.observer_count = entry.observer_conns.len();
            changed = true;
        }

        changed
    }

    /// Releases every session lock and observer record held by `client_id`.
    pub fn release_all_for_client(&mut self, client_id: &str) -> Vec<String> {
        let mut released = Vec::new();
        for (sid, entry) in &mut self.sessions {
            let mut changed = false;
            if entry.info.locked_by.as_deref() == Some(client_id) {
                deny_all_pending(&entry.pending_approvals);
                entry.info.locked_by = None;
                entry.writer_conn_id = None;
                entry.file_lock.take();
                changed = true;
            }
            if entry.observer_conns.remove(client_id).is_some() {
                entry.info.observer_count = entry.observer_conns.len();
                changed = true;
            }
            if changed {
                released.push(sid.clone());
            }
        }
        released
    }

    /// Dispatches an `Op` to a session's dedicated thread, enforcing exclusive client lock.
    pub fn dispatch(
        &mut self,
        session_id: &str,
        client_id: &str,
        op: Op,
    ) -> Result<(), SessionError> {
        self.acquire_lock(session_id, client_id)?;

        let entry = self
            .sessions
            .get_mut(session_id)
            .ok_or_else(|| SessionError::SessionNotFound(session_id.to_string()))?;

        if let Op::SetPermissionMode { mode, .. } = &op {
            entry.info.permission_mode = *mode;
        }

        entry
            .op_tx
            .send(op)
            .map_err(|_| SessionError::ChannelClosed(session_id.to_string()))
    }

    /// Resolves a pending out-of-band tool approval request without blocking on the session's op queue.
    pub fn resolve_approval(
        &mut self,
        session_id: &str,
        client_id: &str,
        approval_id: &str,
        decision: ApprovalDecision,
    ) -> Result<(), SessionError> {
        self.acquire_lock(session_id, client_id)?;

        let entry = self
            .sessions
            .get(session_id)
            .ok_or_else(|| SessionError::SessionNotFound(session_id.to_string()))?;

        let tx = entry
            .pending_approvals
            .lock()
            .ok()
            .and_then(|mut map| map.remove(approval_id))
            .ok_or_else(|| SessionError::ApprovalNotFound(approval_id.to_string()))?;

        tx.send(decision)
            .map_err(|_| SessionError::ChannelClosed(session_id.to_string()))
    }

    pub fn sync_model_info(&mut self, session_id: &str, provider: String, model: String) {
        if let Some(entry) = self.sessions.get_mut(session_id) {
            entry.info.provider = provider;
            entry.info.model = model;
        }
    }

    pub fn snapshot(&self) -> StateSnapshot {
        let workspaces = self
            .workspaces
            .values()
            .map(|w| WorkspaceSnapshot {
                id: w.id.clone(),
                name: w.name.clone(),
                path: w.root.display().to_string(),
            })
            .collect();
        let sessions = self.sessions.values().map(|s| s.info.clone()).collect();
        StateSnapshot {
            workspaces,
            sessions,
        }
    }

    pub fn session_info(&self, session_id: &str) -> Option<SessionInfo> {
        self.sessions.get(session_id).map(|s| s.info.clone())
    }
}
