use std::collections::{BTreeMap, HashMap};
use std::fmt;
use std::fs::{self, File, OpenOptions, TryLockError};
use std::io::{Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use std::sync::mpsc::Sender;
use std::time::Duration;

use crate::agent::Agent;
use crate::fs_atomic::cleanup_stale_tmp_files;
use crate::history::{
    ConversationHistory, JsonlSessionStore, SessionMeta, SessionStore, now_millis,
};
use crate::memory::{MemoryStore, distill_workspace_memories};
use crate::model::Model;
use crate::project_doc::{ProjectDocBundle, ProjectDocEntry};
use crate::protocol::{AgentSession, Event, Op, deny_all_pending, new_pending_approvals};
use crate::sandbox::{NetworkAccess, SandboxMode};
use crate::skills::{SkillRegistry, SkillSpec};
use crate::thread_manager::{ThreadManager, ThreadManagerConfig, ThreadSnapshot};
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
    pub active_skills: Vec<String>,
    pub sandbox_mode: SandboxMode,
    pub network_access: NetworkAccess,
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

/// Process-level OS advisory file lock under `<workspace>/.athena/sessions/<session_id>.lock`.
/// Uses `File::try_lock()` so the OS kernel atomically releases the lock on drop or crash,
/// eliminating stale-file TOCTOU races and `kill -0` cross-UID misclassifications.
#[derive(Debug)]
struct SessionFileLock {
    _file: File,
}

impl SessionFileLock {
    fn acquire(workspace_root: &Path, session_id: &str, client_id: &str) -> Result<Self, String> {
        let dir = workspace_root.join(".athena").join("sessions");
        fs::create_dir_all(&dir).map_err(|e| format!("failed to create lock dir: {e}"))?;
        let lock_path = dir.join(format!("{session_id}.lock"));

        let mut file = OpenOptions::new()
            .create(true)
            .read(true)
            .write(true)
            .truncate(false)
            .open(&lock_path)
            .map_err(|e| format!("failed to open lock file: {e}"))?;

        match file.try_lock() {
            Ok(()) => {
                let _ = file.set_len(0);
                let _ = file.seek(SeekFrom::Start(0));
                let pid = std::process::id();
                let _ = writeln!(file, "pid={pid}\nclient={client_id}");
                let _ = file.sync_data();
                Ok(Self { _file: file })
            }
            Err(TryLockError::WouldBlock) => {
                let mut owner = String::new();
                let _ = file.seek(SeekFrom::Start(0));
                let _ = file.read_to_string(&mut owner);
                let holder_pid =
                    parse_lock_field(&owner, "pid").and_then(|s| s.parse::<u32>().ok());
                let holder_client = parse_lock_field(&owner, "client").unwrap_or("another process");
                Err(format!("pid:{} ({holder_client})", holder_pid.unwrap_or(0)))
            }
            Err(TryLockError::Error(err)) => Err(format!("failed to acquire file lock: {err}")),
        }
    }
}

fn parse_lock_field<'a>(content: &'a str, key: &str) -> Option<&'a str> {
    let prefix = format!("{key}=");
    content
        .lines()
        .find_map(|line| line.strip_prefix(&prefix).map(str::trim))
}

struct SessionEntry {
    info: SessionInfo,
    store_session_id: String,
    workspace_id: String,
    workspace_root: PathBuf,
    writer_conn_id: Option<u64>,
    observer_conns: HashMap<String, u64>,
    file_lock: Option<SessionFileLock>,
}

/// Manages workspaces (folders), session metadata/locks, and routes ops into `ThreadManager`.
/// Guarantees:
/// 1. Each active session runs exclusively inside one supervised `Threader` via `ThreadManager`.
/// 2. Restored persisted sessions stay dormant until attached/dispatched (lazy spawn) and can park when idle.
/// 3. Panicked `Threader`s auto-recover cleanly from disk up to `ThreadManagerConfig::max_restarts`.
pub struct SessionManager<M: Model + Send + 'static> {
    // Declared before `sessions` so workers shut down cleanly before releasing `.lock` files.
    thread_manager: ThreadManager,
    workspaces: BTreeMap<String, Workspace>,
    sessions: BTreeMap<String, SessionEntry>,
    factory: AgentFactory<M>,
    next_workspace_seq: usize,
    next_session_seq: usize,
}

impl<M: Model + Send + 'static> SessionManager<M> {
    pub fn new(factory: AgentFactory<M>, event_forwarder: Sender<(String, Event)>) -> Self {
        Self::with_thread_config(factory, event_forwarder, ThreadManagerConfig::default())
    }

    pub fn with_thread_config(
        factory: AgentFactory<M>,
        event_forwarder: Sender<(String, Event)>,
        config: ThreadManagerConfig,
    ) -> Self {
        Self {
            thread_manager: ThreadManager::with_config(event_forwarder, config),
            workspaces: BTreeMap::new(),
            sessions: BTreeMap::new(),
            factory,
            next_workspace_seq: 1,
            next_session_seq: 1,
        }
    }

    pub fn set_thread_config(&mut self, config: ThreadManagerConfig) {
        self.thread_manager.set_config(config);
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

        // Clean up stale orphaned temp files from prior hard crashes, then restore persisted
        // session metadata lazily (0 threads spawned until attached/dispatched).
        let store = JsonlSessionStore::for_workspace(&ws.root);
        let _ = cleanup_stale_tmp_files(store.dir(), Duration::from_secs(60));
        if let Ok(metas) = store.list_sessions()
            && !metas.is_empty()
        {
            let probe = (self.factory)(&ws);
            let default_tools = probe.tool_specs();
            for meta in metas {
                let runtime_id = if self.sessions.contains_key(&meta.id) {
                    format!("{}:{}", ws.id, meta.id)
                } else {
                    meta.id.clone()
                };
                if self.sessions.contains_key(&runtime_id) {
                    continue;
                }
                if let Some(num) = meta
                    .id
                    .strip_prefix("sess-")
                    .and_then(|s| s.parse::<usize>().ok())
                {
                    self.next_session_seq = self.next_session_seq.max(num + 1);
                }
                let thread_name = format!("athena-{runtime_id}");
                let info = SessionInfo {
                    id: runtime_id.clone(),
                    workspace_id: ws.id.clone(),
                    title: meta.title,
                    thread_name,
                    locked_by: None,
                    observer_count: 0,
                    permission_mode: meta.permission_mode,
                    provider: meta.provider,
                    model: meta.model,
                    tools: default_tools.clone(),
                    active_skills: meta.active_skills,
                    sandbox_mode: meta.sandbox_mode,
                    network_access: meta.network_access,
                };
                self.sessions.insert(
                    runtime_id,
                    SessionEntry {
                        info,
                        store_session_id: meta.id,
                        workspace_id: ws.id.clone(),
                        workspace_root: ws.root.clone(),
                        writer_conn_id: None,
                        observer_conns: HashMap::new(),
                        file_lock: None,
                    },
                );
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

        self.enforce_thread_cap(Some(&session_id));

        let title = title.unwrap_or_else(|| format!("Session {}", self.next_session_seq - 1));
        let now = now_millis();
        let mut store = JsonlSessionStore::for_workspace(&ws.root);

        // Probe factory defaults once to record initial metadata cleanly.
        let base = (self.factory)(&ws);
        let (sandbox_mode, network_access) = base.sandbox_settings();
        let (provider, model) = base.model_label();
        let meta = SessionMeta {
            id: session_id,
            title,
            created_at_ms: now,
            updated_at_ms: now,
            permission_mode: base.permission_mode(),
            provider,
            model,
            active_skills: Vec::new(),
            sandbox_mode,
            network_access,
        };
        let _ = store.save_meta(&meta);

        let history = ConversationHistory::with_store(
            &meta.id,
            &base.config().system_prompt,
            Box::new(store),
        );
        let agent = rebuild_agent_with_history(base, history, meta.clone());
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

        // Stop the worker first and verify it is no longer draining before removing files on disk
        // so an in-flight worker cannot race and recreate `.jsonl` / `.meta.json`.
        self.thread_manager.remove_thread(session_id);
        if self
            .thread_manager
            .wait_if_draining(session_id, Duration::from_millis(200))
        {
            return Err(SessionError::ChannelClosed(format!(
                "session '{session_id}' worker is still shutting down; retry delete shortly"
            )));
        }

        let removed = self
            .sessions
            .remove(session_id)
            .ok_or_else(|| SessionError::SessionNotFound(session_id.to_string()))?;
        let ws_root = removed.workspace_root.clone();
        let store_sid = removed.store_session_id.clone();
        drop(removed);

        let mut store = JsonlSessionStore::for_workspace(&ws_root);
        let _ = store.delete_session(&store_sid);
        Ok(())
    }

    /// Ensures `session_id` has an active supervised `Threader` (lazy-waking dormant sessions
    /// and auto-recovering crashed/panicked sessions up to `max_restarts`).
    pub fn ensure_session_thread(&mut self, session_id: &str) -> Result<(), SessionError> {
        if self.thread_manager.is_alive(session_id) {
            return Ok(());
        }
        if !self.thread_manager.can_auto_restart(session_id) {
            return Err(SessionError::ChannelClosed(format!(
                "session [{session_id}] exceeded max restarts"
            )));
        }

        let (ws_id, ws_root, store_sid, fallback_info) = {
            let entry = self
                .sessions
                .get(session_id)
                .ok_or_else(|| SessionError::SessionNotFound(session_id.to_string()))?;
            (
                entry.workspace_id.clone(),
                entry.workspace_root.clone(),
                entry.store_session_id.clone(),
                entry.info.clone(),
            )
        };
        let ws = self
            .workspaces
            .get(&ws_id)
            .cloned()
            .unwrap_or_else(|| Workspace {
                id: ws_id,
                name: ws_root
                    .file_name()
                    .and_then(|n| n.to_str())
                    .unwrap_or("workspace")
                    .to_string(),
                root: ws_root.clone(),
            });

        self.enforce_thread_cap(Some(session_id));

        let store = JsonlSessionStore::for_workspace(&ws.root);
        let meta = store
            .load_meta(&store_sid)
            .ok()
            .flatten()
            .unwrap_or_else(|| {
                let now = now_millis();
                SessionMeta {
                    id: store_sid.clone(),
                    title: fallback_info.title.clone(),
                    created_at_ms: now,
                    updated_at_ms: now,
                    permission_mode: fallback_info.permission_mode,
                    provider: fallback_info.provider.clone(),
                    model: fallback_info.model.clone(),
                    active_skills: fallback_info.active_skills.clone(),
                    sandbox_mode: fallback_info.sandbox_mode,
                    network_access: fallback_info.network_access,
                }
            });

        let base = (self.factory)(&ws);
        let history = ConversationHistory::with_store(
            &meta.id,
            &base.config().system_prompt,
            Box::new(store),
        );
        let agent = rebuild_agent_with_history(base, history, meta);
        let restored_tools = agent.tool_specs();
        let restored_perm = agent.permission_mode();
        let (restored_provider, restored_model) = agent.model_label();
        let restored_skills = agent.active_skills().to_vec();
        let (restored_sb_mode, restored_net) = agent.sandbox_settings();

        let pending_approvals = new_pending_approvals();
        let agent_session = AgentSession::with_approvals(
            session_id.to_string(),
            agent,
            std::sync::Arc::clone(&pending_approvals),
        );
        let thread_name = fallback_info.thread_name;
        self.thread_manager
            .spawn_session_worker(session_id, &thread_name, agent_session)
            .map_err(SessionError::ChannelClosed)?;

        if let Some(entry) = self.sessions.get_mut(session_id) {
            entry.info.tools = restored_tools;
            entry.info.permission_mode = restored_perm;
            entry.info.provider = restored_provider;
            entry.info.model = restored_model;
            entry.info.active_skills = restored_skills;
            entry.info.sandbox_mode = restored_sb_mode;
            entry.info.network_access = restored_net;
        }
        Ok(())
    }

    fn enforce_thread_cap(&mut self, protected_id: Option<&str>) {
        let Some(max_threads) = self.thread_manager.config().max_active_threads else {
            return;
        };
        let target = max_threads.saturating_sub(1);
        let locked_ids: std::collections::HashSet<String> = self
            .sessions
            .iter()
            .filter_map(|(id, e)| e.info.locked_by.as_ref().map(|_| id.clone()))
            .collect();
        self.thread_manager
            .evict_lru_until(target, protected_id, |id| locked_ids.contains(id));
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
        let active_skills = agent.active_skills().to_vec();
        let (sandbox_mode, network_access) = agent.sandbox_settings();
        let pending_approvals = new_pending_approvals();
        let agent_session = AgentSession::with_approvals(
            session_id.clone(),
            agent,
            std::sync::Arc::clone(&pending_approvals),
        );

        self.thread_manager
            .spawn_session_worker(&session_id, &thread_name, agent_session)
            .map_err(SessionError::ChannelClosed)?;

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
            active_skills,
            sandbox_mode,
            network_access,
        };

        self.sessions.insert(
            session_id.clone(),
            SessionEntry {
                info: info.clone(),
                store_session_id: session_id,
                workspace_id: ws.id.clone(),
                workspace_root: ws.root.clone(),
                writer_conn_id: None,
                observer_conns: HashMap::new(),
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
                self.ensure_session_thread(session_id)?;
                return Ok(self.sessions.get(session_id).unwrap().info.clone());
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

        let had_file_lock = entry.file_lock.is_some();
        let prev_locked_by = entry.info.locked_by.clone();
        let prev_writer_conn = entry.writer_conn_id;
        let prev_observer = entry.observer_conns.get(client_id).copied();

        if !had_file_lock {
            match SessionFileLock::acquire(
                &entry.workspace_root,
                &entry.store_session_id,
                client_id,
            ) {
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

        if let Err(err) = self.ensure_session_thread(session_id) {
            // Roll back lock state so a spawn failure never leaks an exclusive lock.
            if let Some(e) = self.sessions.get_mut(session_id) {
                e.info.locked_by = prev_locked_by;
                e.writer_conn_id = prev_writer_conn;
                if let Some(obs_conn) = prev_observer {
                    e.observer_conns.insert(client_id.to_string(), obs_conn);
                }
                e.info.observer_count = e.observer_conns.len();
                if !had_file_lock {
                    e.file_lock.take();
                }
            }
            return Err(err);
        }
        Ok(self.sessions.get(session_id).unwrap().info.clone())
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

        // Acquire the on-disk lock BEFORE mutating in-memory lock/observer state (if this process
        // already owns the file lock, keep it without dropping to avoid a cross-process race).
        let had_file_lock = entry.file_lock.is_some();
        if !had_file_lock {
            match SessionFileLock::acquire(
                &entry.workspace_root,
                &entry.store_session_id,
                new_client_id,
            ) {
                Ok(lock) => entry.file_lock = Some(lock),
                Err(holder) => {
                    return Err(SessionError::Locked {
                        session_id: session_id.to_string(),
                        locked_by: holder,
                    });
                }
            }
        }

        if let Some(pending) = self.thread_manager.pending_approvals(session_id) {
            deny_all_pending(&pending);
        }

        if let Some(old_client) = &prev_holder
            && let Some(old_conn) = entry.writer_conn_id.take()
        {
            entry.observer_conns.insert(old_client.clone(), old_conn);
        }

        let preserved_conn = new_conn_id.or_else(|| entry.observer_conns.remove(new_client_id));
        entry.observer_conns.remove(new_client_id);
        entry.info.locked_by = Some(new_client_id.to_string());
        entry.writer_conn_id = preserved_conn;
        entry.info.observer_count = entry.observer_conns.len();

        let _ = self.ensure_session_thread(session_id);
        Ok((
            prev_holder,
            self.sessions.get(session_id).unwrap().info.clone(),
        ))
    }

    /// Unconditionally releases the exclusive lock if `client_id` currently owns it.
    pub fn release_lock(&mut self, session_id: &str, client_id: &str) -> bool {
        let Some(entry) = self.sessions.get_mut(session_id) else {
            return false;
        };
        let mut changed = false;
        if entry.info.locked_by.as_deref() == Some(client_id) {
            release_writer_lock(entry, session_id, &self.thread_manager);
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
            release_writer_lock(entry, session_id, &self.thread_manager);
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
                release_writer_lock(entry, sid, &self.thread_manager);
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

    /// Dispatches an `Op` to a session's supervised `Threader`, enforcing exclusive client lock
    /// and auto-waking/auto-recovering the session worker if dormant or previously panicked.
    pub fn dispatch(
        &mut self,
        session_id: &str,
        client_id: &str,
        op: Op,
    ) -> Result<(), SessionError> {
        self.acquire_lock(session_id, client_id)?;
        self.ensure_session_thread(session_id)?;

        let entry = self
            .sessions
            .get_mut(session_id)
            .ok_or_else(|| SessionError::SessionNotFound(session_id.to_string()))?;

        if let Op::SetPermissionMode { mode, .. } = &op {
            entry.info.permission_mode = *mode;
        }

        self.thread_manager
            .send_op(session_id, op)
            .map_err(|_| SessionError::ChannelClosed(session_id.to_string()))
    }

    fn verify_lock_owner(&self, session_id: &str, client_id: &str) -> Result<(), SessionError> {
        let entry = self
            .sessions
            .get(session_id)
            .ok_or_else(|| SessionError::SessionNotFound(session_id.to_string()))?;
        match entry.info.locked_by.as_deref() {
            Some(holder) if holder == client_id => Ok(()),
            Some(holder) => Err(SessionError::Locked {
                session_id: session_id.to_string(),
                locked_by: holder.to_string(),
            }),
            None => Err(SessionError::Locked {
                session_id: session_id.to_string(),
                locked_by: "unlocked".to_string(),
            }),
        }
    }

    /// Requests interruption of the active turn running inside `session_id` (requires active lock ownership).
    pub fn interrupt_session(
        &mut self,
        session_id: &str,
        client_id: &str,
    ) -> Result<(), SessionError> {
        self.verify_lock_owner(session_id, client_id)?;
        self.thread_manager
            .interrupt(session_id)
            .map_err(|_| SessionError::SessionNotFound(session_id.to_string()))
    }

    /// Explicitly restarts `session_id`'s worker thread from disk history (requires lock).
    pub fn restart_session(
        &mut self,
        session_id: &str,
        client_id: &str,
    ) -> Result<SessionInfo, SessionError> {
        self.acquire_lock(session_id, client_id)?;
        self.thread_manager.remove_thread(session_id);
        self.ensure_session_thread(session_id)?;
        self.session_info(session_id)
            .ok_or_else(|| SessionError::SessionNotFound(session_id.to_string()))
    }

    /// Parks an unlocked idle session by stopping its worker thread while preserving disk state.
    pub fn park_session(&mut self, session_id: &str) -> Result<bool, SessionError> {
        let entry = self
            .sessions
            .get(session_id)
            .ok_or_else(|| SessionError::SessionNotFound(session_id.to_string()))?;
        if let Some(holder) = &entry.info.locked_by {
            return Err(SessionError::Locked {
                session_id: session_id.to_string(),
                locked_by: holder.clone(),
            });
        }
        Ok(self.thread_manager.remove_thread(session_id))
    }

    /// Parks unlocked idle sessions inactive for at least `idle_ttl`.
    pub fn evict_idle_threads(&mut self, idle_ttl: Duration) -> Vec<String> {
        let locked_ids: std::collections::HashSet<String> = self
            .sessions
            .iter()
            .filter_map(|(id, e)| e.info.locked_by.as_ref().map(|_| id.clone()))
            .collect();
        self.thread_manager
            .evict_idle(idle_ttl, |id| locked_ids.contains(id))
    }

    /// Resolves a pending out-of-band tool approval request without blocking on the session's op queue.
    pub fn resolve_approval(
        &mut self,
        session_id: &str,
        client_id: &str,
        approval_id: &str,
        decision: ApprovalDecision,
    ) -> Result<(), SessionError> {
        self.verify_lock_owner(session_id, client_id)?;

        let pending = self
            .thread_manager
            .pending_approvals(session_id)
            .ok_or_else(|| SessionError::SessionNotFound(session_id.to_string()))?;

        let tx = pending
            .lock()
            .ok()
            .and_then(|mut map| map.remove(approval_id))
            .ok_or_else(|| SessionError::ApprovalNotFound(approval_id.to_string()))?;

        tx.send(decision)
            .map_err(|_| SessionError::ChannelClosed(session_id.to_string()))
    }

    pub fn list_threads(&self) -> Vec<ThreadSnapshot> {
        self.thread_manager.list_threads()
    }

    pub fn thread_snapshot(&self, session_id: &str) -> Option<ThreadSnapshot> {
        self.thread_manager.snapshot(session_id)
    }

    pub fn sync_model_info(&mut self, session_id: &str, provider: String, model: String) {
        if let Some(entry) = self.sessions.get_mut(session_id) {
            entry.info.provider = provider;
            entry.info.model = model;
        }
    }

    pub fn sync_active_skills(&mut self, session_id: &str, active_skills: Vec<String>) {
        if let Some(entry) = self.sessions.get_mut(session_id) {
            entry.info.active_skills = active_skills;
        }
    }

    pub fn sync_sandbox_info(
        &mut self,
        session_id: &str,
        mode: SandboxMode,
        network: NetworkAccess,
    ) {
        if let Some(entry) = self.sessions.get_mut(session_id) {
            entry.info.sandbox_mode = mode;
            entry.info.network_access = network;
        }
    }

    /// Discovers skills available for `session_id` (or first workspace), returning `(specs, active_names)`.
    pub fn list_skills(&self, session_id: Option<&str>) -> (Vec<SkillSpec>, Vec<String>) {
        let session = session_id.and_then(|sid| self.sessions.get(sid));
        let root = session
            .map(|s| &s.workspace_root)
            .or_else(|| self.workspaces.values().next().map(|w| &w.root));
        let Some(ws_root) = root else {
            return (Vec::new(), Vec::new());
        };
        let specs = SkillRegistry::for_workspace(ws_root).specs();
        let active = session
            .map(|s| s.info.active_skills.clone())
            .unwrap_or_default();
        (specs, active)
    }

    /// Loads `AGENTS.override.md` / `AGENTS.md` instruction entries for the session's workspace.
    pub fn list_project_docs(&self, session_id: Option<&str>) -> Vec<ProjectDocEntry> {
        let session = session_id.and_then(|sid| self.sessions.get(sid));
        let root = session
            .map(|s| &s.workspace_root)
            .or_else(|| self.workspaces.values().next().map(|w| &w.root));
        let Some(ws_root) = root else {
            return Vec::new();
        };
        ProjectDocBundle::for_workspace(ws_root).entries().to_vec()
    }

    /// Returns the canonical root directory for `workspace_id` (if registered).
    pub fn workspace_root(&self, workspace_id: &str) -> Option<PathBuf> {
        self.workspaces.get(workspace_id).map(|w| w.root.clone())
    }

    /// Returns unlocked sessions in `workspace_id` that have undistilled JSONL entries.
    pub fn pending_memory_sessions(&self, workspace_id: &str) -> Vec<(String, u64, u64)> {
        let Some(ws) = self.workspaces.get(workspace_id) else {
            return Vec::new();
        };
        let locked_ids: std::collections::HashSet<String> = self
            .sessions
            .values()
            .filter(|e| e.workspace_id == workspace_id && e.info.locked_by.is_some())
            .map(|e| e.store_session_id.clone())
            .collect();
        let store = MemoryStore::for_workspace(&ws.root);
        let sessions_dir = ws.root.join(".athena").join("sessions");
        store.pending_sessions(&sessions_dir, &locked_ids)
    }

    /// Spawns a single-flight Codex-style background memory distillation task for `workspace_id`.
    /// Returns `Ok(true)` if spawned, or `Ok(false)` if a distillation task is already running.
    pub fn trigger_memory_distillation(
        &mut self,
        workspace_id: &str,
        model: Box<dyn Model + Send>,
    ) -> Result<bool, SessionError> {
        let ws = self
            .workspaces
            .get(workspace_id)
            .ok_or_else(|| SessionError::WorkspaceNotFound(workspace_id.to_string()))?;
        let store = MemoryStore::for_workspace(&ws.root);
        self.trigger_memory_distillation_with_store(workspace_id, store, model)
    }

    /// Spawns background memory distillation using an explicit `MemoryStore` (ideal for tests).
    pub fn trigger_memory_distillation_with_store(
        &mut self,
        workspace_id: &str,
        store: MemoryStore,
        mut model: Box<dyn Model + Send>,
    ) -> Result<bool, SessionError> {
        let ws = self
            .workspaces
            .get(workspace_id)
            .ok_or_else(|| SessionError::WorkspaceNotFound(workspace_id.to_string()))?;
        let task_id = format!("memory-distill-{workspace_id}");
        if let Some(snap) = self.thread_manager.snapshot(&task_id)
            && snap.alive
            && !snap.state.is_terminal()
        {
            return Ok(false);
        }

        let sessions_dir = ws.root.join(".athena").join("sessions");
        let locked_ids: std::collections::HashSet<String> = self
            .sessions
            .values()
            .filter(|e| e.workspace_id == workspace_id && e.info.locked_by.is_some())
            .map(|e| e.store_session_id.clone())
            .collect();

        let thread_name = format!("athena-{task_id}");
        self.thread_manager
            .spawn_task(task_id.clone(), thread_name, move |ctx| {
                ctx.set_step("distill", 1);
                let res = distill_workspace_memories(
                    &store,
                    &sessions_dir,
                    &locked_ids,
                    &mut model,
                    &|| ctx.is_cancelled(),
                    4,
                );
                let summary = match res {
                    Ok(report) => {
                        if let Some(reason) = report.skipped_reason {
                            format!("memory distillation skipped: {reason}")
                        } else {
                            format!(
                                "distilled {} session(s), extracted {} memory item(s)",
                                report.sessions_distilled, report.memories_extracted
                            )
                        }
                    }
                    Err(err) => format!("memory distillation error: {err}"),
                };
                ctx.emit(Event::TurnCompleted {
                    op_id: "distill".to_string(),
                    reply: summary,
                    steps: 1,
                    stop_reason: crate::types::StopReason::FinalAnswer,
                });
            })
            .map_err(|_| SessionError::ChannelClosed(task_id))?;

        Ok(true)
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

    /// Gracefully stops all active session worker threads (cancelling in-flight turns and waiting
    /// boundedly for active disk writes to finish) and releases all OS session file locks.
    pub fn shutdown_all(&mut self) {
        self.thread_manager.shutdown_all();
        for entry in self.sessions.values_mut() {
            entry.info.locked_by = None;
            entry.writer_conn_id = None;
            entry.file_lock.take();
        }
    }
}

fn release_writer_lock(entry: &mut SessionEntry, session_id: &str, threads: &ThreadManager) {
    if let Some(pending) = threads.pending_approvals(session_id) {
        deny_all_pending(&pending);
    }
    entry.info.locked_by = None;
    entry.writer_conn_id = None;
    entry.file_lock.take();
}

fn rebuild_agent_with_history<M: Model>(
    mut base: Agent<M>,
    history: ConversationHistory,
    meta: SessionMeta,
) -> Agent<M> {
    let project_docs = base.project_docs().cloned();
    let env_context = base.env_context().cloned();
    let memory_snapshot = base.memory_snapshot().cloned();
    let skills = base.skills_registry().cloned();
    let sandbox_policy = base.sandbox_policy_shared();
    let permission_policy = base.permission_policy_shared();
    let workspace = base.workspace().cloned();
    let checkpoints = base.checkpoints_shared();
    let plan_state = base.plan_state_shared();
    let hook_runner = base.hooks().cloned();
    let cancel_signal = base.cancel_signal();
    let compactor = base.take_compactor();
    let compaction_config = base.compaction_config().clone();
    let (model_backend, tools, config) = base.into_parts();
    let mut agent = Agent::with_history(model_backend, tools, config, history, Some(meta))
        .with_sandbox_policy(sandbox_policy)
        .with_permission_policy(permission_policy)
        .with_plan_state(plan_state)
        .with_cancel_signal(cancel_signal)
        .with_compaction_config(compaction_config)
        .with_boxed_compactor(compactor);
    if let Some(ws) = workspace {
        agent = agent.with_workspace(ws);
    }
    if let Some(cp) = checkpoints {
        agent = agent.with_checkpoints(cp);
    }
    if let Some(hr) = hook_runner {
        agent = agent.with_hooks(hr);
    }
    if let Some(docs) = project_docs {
        agent = agent.with_project_docs(docs);
    }
    if let Some(ctx) = env_context {
        agent = agent.with_env_context(ctx);
    }
    if let Some(snap) = memory_snapshot {
        agent = agent.with_memory_snapshot(snap);
    }
    if let Some(sk) = skills {
        agent = agent.with_skills(sk);
    }
    agent
}
