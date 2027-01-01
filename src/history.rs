use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::fs::{self, OpenOptions};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};

use crate::compaction::{
    CompactionConfig, TurnGroup, estimate_message_tokens, estimate_messages_tokens,
    group_turn_entries, prune_tool_outputs,
};
use crate::context::{EnvironmentContext, render_environment_update, render_plan_mode_update};
use crate::fs_atomic::atomic_write_file;
use crate::memory::MemorySnapshot;
use crate::plan::{PlanItem, PlanState};
use crate::sandbox::{NetworkAccess, SandboxMode};
use crate::skills::{SkillRegistry, SkillScope};
use crate::types::{Message, PermissionMode, Role, ToolResult};

/// Optional frozen session-start context layers injected into `Message::system` for cache-aware projection.
#[derive(Debug, Clone, Copy, Default)]
pub struct ProjectionContext<'a> {
    pub project_docs_section: Option<&'a str>,
    pub env_context: Option<&'a EnvironmentContext>,
    pub memory_snapshot: Option<&'a MemorySnapshot>,
}

/// Returns current UNIX timestamp in milliseconds.
pub fn now_millis() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}

/// Persisted session metadata stored alongside the JSONL entry log.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SessionMeta {
    pub id: String,
    pub title: String,
    pub created_at_ms: u64,
    pub updated_at_ms: u64,
    pub permission_mode: PermissionMode,
    pub provider: String,
    pub model: String,
    #[serde(default)]
    pub active_skills: Vec<String>,
    #[serde(default)]
    pub sandbox_mode: SandboxMode,
    #[serde(default)]
    pub network_access: NetworkAccess,
}

/// Discriminated payload of a single `HistoryEntry` in a session log.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum HistoryEntryKind {
    Message {
        message: Message,
    },
    ModelSwitch {
        from_provider: String,
        from_model: String,
        to_provider: String,
        to_model: String,
    },
    PermissionChange {
        mode: PermissionMode,
    },
    PlanModeChange {
        enabled: bool,
    },
    SandboxChange {
        mode: SandboxMode,
        network: NetworkAccess,
    },
    SkillChange {
        name: String,
        active: bool,
        #[serde(default)]
        scope: Option<SkillScope>,
    },
    Compaction {
        summary: String,
        compacted_up_to_seq: u64,
        first_kept_seq: u64,
        tokens_before: usize,
        tokens_after: usize,
        compacted_by_provider: String,
        compacted_by_model: String,
        used_fallback: bool,
    },
    PlanUpdate {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        explanation: Option<String>,
        #[serde(default)]
        items: Vec<PlanItem>,
        #[serde(default)]
        from_tool: bool,
    },
    Reset,
}

/// Immutable log record persisted per session action (message, model switch, permission change, reset).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct HistoryEntry {
    pub seq: u64,
    pub timestamp_ms: u64,
    pub provider: String,
    pub model: String,
    #[serde(flatten)]
    pub kind: HistoryEntryKind,
}

/// Pluggable persistence backend for session metadata and append-only conversation history.
pub trait SessionStore: Send {
    fn load_meta(&self, session_id: &str) -> Result<Option<SessionMeta>, String>;
    fn save_meta(&mut self, meta: &SessionMeta) -> Result<(), String>;
    fn list_sessions(&self) -> Result<Vec<SessionMeta>, String>;
    fn load_entries(&self, session_id: &str) -> Result<Vec<HistoryEntry>, String>;
    fn append_entry(&mut self, session_id: &str, entry: &HistoryEntry) -> Result<(), String>;
    fn delete_session(&mut self, session_id: &str) -> Result<(), String>;
}

/// Ephemeral in-memory `SessionStore` used by embedded `Agent::new` instances and tests.
#[derive(Debug, Default)]
pub struct InMemoryStore {
    metas: HashMap<String, SessionMeta>,
    entries: HashMap<String, Vec<HistoryEntry>>,
}

impl InMemoryStore {
    pub fn new() -> Self {
        Self::default()
    }
}

impl SessionStore for InMemoryStore {
    fn load_meta(&self, session_id: &str) -> Result<Option<SessionMeta>, String> {
        Ok(self.metas.get(session_id).cloned())
    }

    fn save_meta(&mut self, meta: &SessionMeta) -> Result<(), String> {
        self.metas.insert(meta.id.clone(), meta.clone());
        Ok(())
    }

    fn list_sessions(&self) -> Result<Vec<SessionMeta>, String> {
        let mut out: Vec<SessionMeta> = self.metas.values().cloned().collect();
        out.sort_by_key(|m| (m.created_at_ms, m.id.clone()));
        Ok(out)
    }

    fn load_entries(&self, session_id: &str) -> Result<Vec<HistoryEntry>, String> {
        Ok(self.entries.get(session_id).cloned().unwrap_or_default())
    }

    fn append_entry(&mut self, session_id: &str, entry: &HistoryEntry) -> Result<(), String> {
        self.entries
            .entry(session_id.to_string())
            .or_default()
            .push(entry.clone());
        Ok(())
    }

    fn delete_session(&mut self, session_id: &str) -> Result<(), String> {
        self.metas.remove(session_id);
        self.entries.remove(session_id);
        Ok(())
    }
}

/// Filesystem-backed `SessionStore` persisting `<dir>/<id>.meta.json` and `<dir>/<id>.jsonl`.
#[derive(Debug, Clone)]
pub struct JsonlSessionStore {
    dir: PathBuf,
}

impl JsonlSessionStore {
    pub fn new(sessions_dir: impl AsRef<Path>) -> Self {
        Self {
            dir: sessions_dir.as_ref().to_path_buf(),
        }
    }

    /// Returns `<workspace_root>/.athena/sessions`.
    pub fn for_workspace(workspace_root: &Path) -> Self {
        Self::new(workspace_root.join(".athena").join("sessions"))
    }

    pub fn dir(&self) -> &Path {
        &self.dir
    }

    fn validate_session_id(session_id: &str) -> Result<(), String> {
        let trimmed = session_id.trim();
        if trimmed.is_empty()
            || trimmed.contains('/')
            || trimmed.contains('\\')
            || trimmed.contains("..")
        {
            return Err(format!("invalid session_id: '{session_id}'"));
        }
        Ok(())
    }

    fn meta_path(&self, session_id: &str) -> PathBuf {
        self.dir.join(format!("{session_id}.meta.json"))
    }

    fn log_path(&self, session_id: &str) -> PathBuf {
        self.dir.join(format!("{session_id}.jsonl"))
    }

    fn lock_path(&self, session_id: &str) -> PathBuf {
        self.dir.join(format!("{session_id}.lock"))
    }
}

impl SessionStore for JsonlSessionStore {
    fn load_meta(&self, session_id: &str) -> Result<Option<SessionMeta>, String> {
        let path = self.meta_path(session_id);
        let (base_meta, parse_err) = if path.exists() {
            let raw = fs::read_to_string(&path)
                .map_err(|e| format!("failed to read {}: {e}", path.display()))?;
            match serde_json::from_str::<SessionMeta>(&raw) {
                Ok(meta) => (Some(meta), None),
                Err(err) => (
                    None,
                    Some(format!("invalid meta JSON {}: {err}", path.display())),
                ),
            }
        } else {
            (None, None)
        };

        let log_path = self.log_path(session_id);
        if log_path.exists()
            && let Ok(entries) = self.load_entries(session_id)
            && let Some(reconciled) =
                reconcile_meta_from_entries(base_meta.clone(), session_id, &entries)
        {
            if base_meta.as_ref() != Some(&reconciled)
                && let Ok(json) = serde_json::to_string_pretty(&reconciled)
            {
                let _ = atomic_write_file(&path, json.as_bytes());
            }
            return Ok(Some(reconciled));
        }

        if let Some(err) = parse_err {
            return Err(err);
        }
        Ok(base_meta)
    }

    fn save_meta(&mut self, meta: &SessionMeta) -> Result<(), String> {
        Self::validate_session_id(&meta.id)?;
        fs::create_dir_all(&self.dir)
            .map_err(|e| format!("failed to create sessions dir {}: {e}", self.dir.display()))?;
        let path = self.meta_path(&meta.id);
        let json = serde_json::to_string_pretty(meta)
            .map_err(|e| format!("failed to encode meta JSON: {e}"))?;
        atomic_write_file(&path, json.as_bytes())
            .map_err(|e| format!("failed to persist {}: {e}", path.display()))?;
        Ok(())
    }

    fn list_sessions(&self) -> Result<Vec<SessionMeta>, String> {
        if !self.dir.exists() {
            return Ok(Vec::new());
        }
        let entries = fs::read_dir(&self.dir)
            .map_err(|e| format!("failed to read {}: {e}", self.dir.display()))?;
        let mut session_ids = BTreeSet::new();
        for item in entries.flatten() {
            let path = item.path();
            let Some(name) = path.file_name().and_then(|n| n.to_str()) else {
                continue;
            };
            if name.starts_with('.') {
                continue;
            }
            if let Some(id) = name.strip_suffix(".meta.json")
                && !id.is_empty()
            {
                session_ids.insert(id.to_string());
            } else if let Some(id) = name.strip_suffix(".jsonl")
                && !id.is_empty()
            {
                session_ids.insert(id.to_string());
            }
        }
        let mut out = Vec::new();
        for id in session_ids {
            if let Ok(Some(meta)) = self.load_meta(&id) {
                out.push(meta);
            }
        }
        out.sort_by_key(|m| (m.created_at_ms, m.id.clone()));
        Ok(out)
    }

    fn load_entries(&self, session_id: &str) -> Result<Vec<HistoryEntry>, String> {
        let path = self.log_path(session_id);
        if !path.exists() {
            return Ok(Vec::new());
        }
        let raw = fs::read_to_string(&path)
            .map_err(|e| format!("failed to read {}: {e}", path.display()))?;
        let lines: Vec<&str> = raw.lines().collect();
        let mut out = Vec::with_capacity(lines.len());
        for (idx, line) in lines.iter().enumerate() {
            let trimmed = line.trim();
            if trimmed.is_empty() {
                continue;
            }
            match serde_json::from_str::<HistoryEntry>(trimmed) {
                Ok(entry) => out.push(entry),
                Err(err) => {
                    // Gracefully tolerate an incomplete trailing line from an abrupt crash
                    // AND truncate those partial bytes on disk so the next append never
                    // concatenates onto a malformed line.
                    if idx + 1 == lines.len() {
                        let valid_prefix_len: usize =
                            raw.split_inclusive('\n').take(idx).map(str::len).sum();
                        if let Ok(file) = OpenOptions::new().write(true).open(&path) {
                            let _ = file.set_len(valid_prefix_len as u64);
                            let _ = file.sync_data();
                        }
                        break;
                    }
                    return Err(format!(
                        "corrupt JSONL entry in {} at line {}: {err}",
                        path.display(),
                        idx + 1
                    ));
                }
            }
        }
        Ok(out)
    }

    fn append_entry(&mut self, session_id: &str, entry: &HistoryEntry) -> Result<(), String> {
        Self::validate_session_id(session_id)?;
        fs::create_dir_all(&self.dir)
            .map_err(|e| format!("failed to create sessions dir {}: {e}", self.dir.display()))?;
        let path = self.log_path(session_id);
        let mut line = serde_json::to_string(entry)
            .map_err(|e| format!("failed to encode history entry: {e}"))?;
        line.push('\n');
        let mut file = OpenOptions::new()
            .create(true)
            .append(true)
            .open(&path)
            .map_err(|e| format!("failed to open {}: {e}", path.display()))?;
        file.write_all(line.as_bytes())
            .map_err(|e| format!("failed to append {}: {e}", path.display()))?;
        file.sync_data()
            .map_err(|e| format!("failed to sync {}: {e}", path.display()))?;
        Ok(())
    }

    fn delete_session(&mut self, session_id: &str) -> Result<(), String> {
        for path in [
            self.meta_path(session_id),
            self.log_path(session_id),
            self.lock_path(session_id),
        ] {
            if path.exists() {
                fs::remove_file(&path)
                    .map_err(|e| format!("failed to remove {}: {e}", path.display()))?;
            }
        }
        Ok(())
    }
}

/// Reconciles `SessionMeta` using the append-only `.jsonl` log as the single source of truth.
/// Rebuilds missing/corrupt metadata from scratch and advances stale metadata fields when
/// persisted log entries are ahead of `.meta.json`.
fn reconcile_meta_from_entries(
    base: Option<SessionMeta>,
    session_id: &str,
    entries: &[HistoryEntry],
) -> Option<SessionMeta> {
    if base.is_none() && entries.is_empty() {
        return None;
    }

    let synthesized = base.is_none();
    let first_ts = entries
        .first()
        .map(|e| e.timestamp_ms)
        .unwrap_or_else(now_millis);
    let last_ts = entries.last().map(|e| e.timestamp_ms).unwrap_or(first_ts);

    let mut meta = base.unwrap_or_else(|| {
        let (provider, model) = entries
            .last()
            .map(|e| (e.provider.clone(), e.model.clone()))
            .unwrap_or_else(|| ("demo".to_string(), "demo".to_string()));
        SessionMeta {
            id: session_id.to_string(),
            title: format!("Recovered {session_id}"),
            created_at_ms: first_ts,
            updated_at_ms: last_ts,
            permission_mode: PermissionMode::WhenNecessary,
            provider,
            model,
            active_skills: Vec::new(),
            sandbox_mode: SandboxMode::default(),
            network_access: NetworkAccess::default(),
        }
    });

    if !entries.is_empty() {
        meta.updated_at_ms = meta.updated_at_ms.max(last_ts);
    }

    let mut saw_skill_change = false;
    let mut replayed_skills: Vec<String> = Vec::new();
    let mut saw_model_switch = false;

    for entry in entries {
        match &entry.kind {
            HistoryEntryKind::ModelSwitch {
                to_provider,
                to_model,
                ..
            } => {
                saw_model_switch = true;
                meta.provider = to_provider.clone();
                meta.model = to_model.clone();
            }
            HistoryEntryKind::PermissionChange { mode } => {
                meta.permission_mode = *mode;
            }
            HistoryEntryKind::SandboxChange { mode, network } => {
                meta.sandbox_mode = *mode;
                meta.network_access = *network;
            }
            HistoryEntryKind::SkillChange { name, active, .. } => {
                saw_skill_change = true;
                let trimmed = name.trim();
                if *active {
                    if !trimmed.is_empty()
                        && !replayed_skills
                            .iter()
                            .any(|s| s.eq_ignore_ascii_case(trimmed))
                    {
                        replayed_skills.push(trimmed.to_string());
                    }
                } else if trimmed == "*" || trimmed.eq_ignore_ascii_case("all") {
                    replayed_skills.clear();
                } else {
                    replayed_skills.retain(|s| !s.eq_ignore_ascii_case(trimmed));
                }
            }
            _ => {}
        }
    }

    if saw_skill_change {
        meta.active_skills = replayed_skills;
    }
    if synthesized
        && !saw_model_switch
        && let Some(last) = entries.last()
    {
        if !last.provider.is_empty() {
            meta.provider = last.provider.clone();
        }
        if !last.model.is_empty() {
            meta.model = last.model.clone();
        }
    }

    Some(meta)
}

/// High-level conversation history manager separating persisted entries from model prompt context.
pub struct ConversationHistory {
    session_id: String,
    system_prompt: String,
    entries: Vec<HistoryEntry>,
    active_messages: Vec<Message>,
    next_seq: u64,
    store: Box<dyn SessionStore>,
}

impl ConversationHistory {
    pub fn in_memory(session_id: impl Into<String>, system_prompt: impl Into<String>) -> Self {
        Self::with_store(session_id, system_prompt, Box::new(InMemoryStore::new()))
    }

    pub fn try_with_store(
        session_id: impl Into<String>,
        system_prompt: impl Into<String>,
        store: Box<dyn SessionStore>,
    ) -> Result<Self, String> {
        let session_id = session_id.into();
        let system_prompt = system_prompt.into();
        let entries = store.load_entries(&session_id)?;
        let next_seq = entries
            .iter()
            .map(|e| e.seq)
            .max()
            .map(|s| s + 1)
            .unwrap_or(1);
        let active_messages = compute_active_messages(&system_prompt, &entries);
        Ok(Self {
            session_id,
            system_prompt,
            entries,
            active_messages,
            next_seq,
            store,
        })
    }

    pub fn with_store(
        session_id: impl Into<String>,
        system_prompt: impl Into<String>,
        store: Box<dyn SessionStore>,
    ) -> Self {
        let session_id = session_id.into();
        let system_prompt = system_prompt.into();
        let entries = match store.load_entries(&session_id) {
            Ok(loaded) => loaded,
            Err(err) => {
                eprintln!("Athena history load warning [{session_id}]: {err}");
                Vec::new()
            }
        };
        let next_seq = entries
            .iter()
            .map(|e| e.seq)
            .max()
            .map(|s| s + 1)
            .unwrap_or(1);
        let active_messages = compute_active_messages(&system_prompt, &entries);
        Self {
            session_id,
            system_prompt,
            entries,
            active_messages,
            next_seq,
            store,
        }
    }

    pub fn session_id(&self) -> &str {
        &self.session_id
    }

    pub fn entries(&self) -> &[HistoryEntry] {
        &self.entries
    }

    /// Returns all entries since the most recent `Reset` marker (for UI / timeline display).
    pub fn active_entries(&self) -> &[HistoryEntry] {
        let start = self
            .entries
            .iter()
            .rposition(|e| matches!(e.kind, HistoryEntryKind::Reset))
            .map(|idx| idx + 1)
            .unwrap_or(0);
        &self.entries[start..]
    }

    /// Returns active `Message` slice (`[system?] + active user/assistant/tool messages`).
    pub fn active_messages(&self) -> &[Message] {
        &self.active_messages
    }

    pub fn append_message(
        &mut self,
        message: Message,
        provider: &str,
        model: &str,
    ) -> Result<(), String> {
        let entry = self.make_entry(
            provider,
            model,
            HistoryEntryKind::Message {
                message: message.clone(),
            },
        );
        let persist_res = self.store.append_entry(&self.session_id, &entry);
        self.entries.push(entry);
        if message.role != Role::System {
            self.active_messages.push(message);
        }
        persist_res
    }

    pub fn record_model_switch(
        &mut self,
        from_provider: &str,
        from_model: &str,
        to_provider: &str,
        to_model: &str,
    ) -> Result<(), String> {
        let entry = self.make_entry(
            to_provider,
            to_model,
            HistoryEntryKind::ModelSwitch {
                from_provider: from_provider.to_string(),
                from_model: from_model.to_string(),
                to_provider: to_provider.to_string(),
                to_model: to_model.to_string(),
            },
        );
        self.store.append_entry(&self.session_id, &entry)?;
        self.entries.push(entry);
        Ok(())
    }

    pub fn record_permission_change(
        &mut self,
        mode: PermissionMode,
        provider: &str,
        model: &str,
    ) -> Result<(), String> {
        let entry = self.make_entry(provider, model, HistoryEntryKind::PermissionChange { mode });
        self.store.append_entry(&self.session_id, &entry)?;
        self.entries.push(entry);
        Ok(())
    }

    pub fn record_plan_mode_change(
        &mut self,
        enabled: bool,
        provider: &str,
        model: &str,
    ) -> Result<(), String> {
        let entry = self.make_entry(provider, model, HistoryEntryKind::PlanModeChange { enabled });
        self.store.append_entry(&self.session_id, &entry)?;
        self.entries.push(entry);
        Ok(())
    }

    pub fn latest_plan_mode(&self) -> Option<bool> {
        for entry in self.active_entries().iter().rev() {
            if let HistoryEntryKind::PlanModeChange { enabled } = entry.kind {
                return Some(enabled);
            }
        }
        None
    }

    pub fn record_plan_update(
        &mut self,
        explanation: Option<String>,
        items: Vec<PlanItem>,
        from_tool: bool,
        provider: &str,
        model: &str,
    ) -> Result<(), String> {
        let entry = self.make_entry(
            provider,
            model,
            HistoryEntryKind::PlanUpdate {
                explanation,
                items,
                from_tool,
            },
        );
        self.store.append_entry(&self.session_id, &entry)?;
        self.entries.push(entry);
        Ok(())
    }

    pub fn latest_plan(&self) -> Option<PlanState> {
        for entry in self.active_entries().iter().rev() {
            if let HistoryEntryKind::PlanUpdate {
                explanation, items, ..
            } = &entry.kind
            {
                let mut state = PlanState::default();
                state.apply(explanation.clone(), items.clone(), entry.timestamp_ms);
                return Some(state);
            }
        }
        None
    }

    pub fn record_sandbox_change(
        &mut self,
        mode: SandboxMode,
        network: NetworkAccess,
        provider: &str,
        model: &str,
    ) -> Result<(), String> {
        let entry = self.make_entry(
            provider,
            model,
            HistoryEntryKind::SandboxChange { mode, network },
        );
        self.store.append_entry(&self.session_id, &entry)?;
        self.entries.push(entry);
        Ok(())
    }

    pub fn record_skill_change(
        &mut self,
        name: &str,
        active: bool,
        provider: &str,
        model: &str,
    ) -> Result<(), String> {
        self.record_skill_change_with_scope(name, active, None, provider, model)
    }

    pub fn record_skill_change_with_scope(
        &mut self,
        name: &str,
        active: bool,
        scope: Option<SkillScope>,
        provider: &str,
        model: &str,
    ) -> Result<(), String> {
        let entry = self.make_entry(
            provider,
            model,
            HistoryEntryKind::SkillChange {
                name: name.to_string(),
                active,
                scope,
            },
        );
        self.store.append_entry(&self.session_id, &entry)?;
        self.entries.push(entry);
        Ok(())
    }

    /// Reconstructs pinned skill scopes from active `SkillChange` entries so workspace skills
    /// cannot hijack previously pinned global skills across restarts.
    pub fn active_skill_scopes(&self) -> BTreeMap<String, SkillScope> {
        let mut scopes = BTreeMap::new();
        for entry in self.active_entries() {
            if let HistoryEntryKind::SkillChange {
                name,
                active,
                scope,
            } = &entry.kind
            {
                let key = name.trim().to_ascii_lowercase();
                if *active {
                    if let Some(sc) = scope {
                        scopes.insert(key, *sc);
                    }
                } else if key == "*" || key == "all" {
                    scopes.clear();
                } else {
                    scopes.remove(&key);
                }
            }
        }
        scopes
    }

    #[allow(clippy::too_many_arguments)]
    pub fn record_compaction(
        &mut self,
        summary: String,
        compacted_up_to_seq: u64,
        first_kept_seq: u64,
        tokens_before: usize,
        tokens_after: usize,
        provider: &str,
        model: &str,
        used_fallback: bool,
    ) -> Result<(), String> {
        let entry = self.make_entry(
            provider,
            model,
            HistoryEntryKind::Compaction {
                summary,
                compacted_up_to_seq,
                first_kept_seq,
                tokens_before,
                tokens_after,
                compacted_by_provider: provider.to_string(),
                compacted_by_model: model.to_string(),
                used_fallback,
            },
        );
        self.store.append_entry(&self.session_id, &entry)?;
        self.entries.push(entry);
        Ok(())
    }

    /// Returns `(latest_compaction_summary, uncompacted_turns)` within the current non-Reset window.
    pub fn compaction_window(&self) -> (Option<&str>, Vec<TurnGroup<'_>>) {
        let active = self.active_entries();
        let latest_comp_pos = active
            .iter()
            .rposition(|e| matches!(e.kind, HistoryEntryKind::Compaction { .. }));

        match latest_comp_pos {
            Some(pos) => {
                if let HistoryEntryKind::Compaction {
                    summary,
                    first_kept_seq,
                    ..
                } = &active[pos].kind
                {
                    // Collect all turns starting at or after `first_kept_seq` (note: those messages
                    // were recorded BEFORE the Compaction entry in seq order, plus any newer ones AFTER!).
                    let tail_start = active
                        .iter()
                        .position(|e| e.seq >= *first_kept_seq)
                        .unwrap_or(pos + 1);
                    let turns = group_turn_entries(&active[tail_start..]);
                    (Some(summary.as_str()), turns)
                } else {
                    (None, group_turn_entries(active))
                }
            }
            None => (None, group_turn_entries(active)),
        }
    }

    pub fn record_reset(&mut self, provider: &str, model: &str) -> Result<(), String> {
        let entry = self.make_entry(provider, model, HistoryEntryKind::Reset);
        let persist_res = self.store.append_entry(&self.session_id, &entry);
        self.entries.push(entry);
        self.active_messages = compute_active_messages(&self.system_prompt, &self.entries);
        persist_res
    }

    /// Projects active history into a provider-compatible `Vec<Message>` for the next model turn.
    pub fn project_for_model(&self, target_provider: &str, target_model: &str) -> Vec<Message> {
        self.project_for_model_with_skills(target_provider, target_model, None)
    }

    /// Projects active history into a provider-compatible `Vec<Message>`, optionally appending
    /// discovered skill catalog / pinned skill instructions into the system prompt and applying
    /// active `Compaction` summary + Stage 1 tool-output micro-pruning when requested.
    pub fn project_for_model_with_skills(
        &self,
        target_provider: &str,
        target_model: &str,
        skill_section: Option<&str>,
    ) -> Vec<Message> {
        self.project_for_model_with_options(target_provider, target_model, skill_section, None)
    }

    pub fn project_for_model_with_options(
        &self,
        target_provider: &str,
        target_model: &str,
        skill_section: Option<&str>,
        prune_cfg: Option<&CompactionConfig>,
    ) -> Vec<Message> {
        self.project_for_model_cached(
            target_provider,
            target_model,
            skill_section,
            None,
            &[],
            &BTreeMap::new(),
            prune_cfg,
            None,
        )
    }

    /// Cache-aware projection for real agent turns:
    /// 1. Keeps `Message::system` byte-for-byte invariant when skills are pinned/unpinned mid-session
    ///    by placing only the static skill catalog in `Message::system` and emitting `SkillChange`
    ///    activations/deactivations chronologically as append-only message pairs.
    /// 2. Avoids per-turn sliding-window `prune_tool_outputs` mutations while projected tokens are
    ///    below `context_window * micro_prune_trigger_ratio`, preserving KV cache prefixes across turns.
    #[allow(clippy::too_many_arguments)]
    pub fn project_for_model_cached(
        &self,
        target_provider: &str,
        target_model: &str,
        skill_section_override: Option<&str>,
        skills: Option<&SkillRegistry>,
        active_skills: &[String],
        pinned_scopes: &BTreeMap<String, SkillScope>,
        prune_cfg: Option<&CompactionConfig>,
        context_window: Option<usize>,
    ) -> Vec<Message> {
        self.project_for_model_with_docs(
            target_provider,
            target_model,
            None,
            skill_section_override,
            skills,
            active_skills,
            pinned_scopes,
            prune_cfg,
            context_window,
        )
    }

    /// Cache-aware projection including session-frozen `AGENTS.md` / `AGENTS.override.md` docs.
    #[allow(clippy::too_many_arguments)]
    pub fn project_for_model_with_docs(
        &self,
        target_provider: &str,
        target_model: &str,
        project_docs_section: Option<&str>,
        skill_section_override: Option<&str>,
        skills: Option<&SkillRegistry>,
        active_skills: &[String],
        pinned_scopes: &BTreeMap<String, SkillScope>,
        prune_cfg: Option<&CompactionConfig>,
        context_window: Option<usize>,
    ) -> Vec<Message> {
        let ctx = ProjectionContext {
            project_docs_section,
            env_context: None,
            memory_snapshot: None,
        };
        self.project_for_model_with_context(
            target_provider,
            target_model,
            ctx,
            skill_section_override,
            skills,
            active_skills,
            pinned_scopes,
            prune_cfg,
            context_window,
        )
    }

    /// Full cache-aware projection supporting frozen `AGENTS.md` docs, `<environment_context>`
    /// (with append-only `<environment_update>` messages on runtime changes), and frozen `MEMORY.md` snapshot.
    #[allow(clippy::too_many_arguments)]
    pub fn project_for_model_with_context(
        &self,
        target_provider: &str,
        target_model: &str,
        proj_ctx: ProjectionContext<'_>,
        skill_section_override: Option<&str>,
        skills: Option<&SkillRegistry>,
        active_skills: &[String],
        pinned_scopes: &BTreeMap<String, SkillScope>,
        prune_cfg: Option<&CompactionConfig>,
        context_window: Option<usize>,
    ) -> Vec<Message> {
        let active = self.active_entries();
        let latest_comp = active.iter().rev().find_map(|e| match &e.kind {
            HistoryEntryKind::Compaction {
                summary,
                first_kept_seq,
                compacted_up_to_seq,
                ..
            } => Some((summary.as_str(), *first_kept_seq, *compacted_up_to_seq)),
            _ => None,
        });

        let slice_start = match latest_comp {
            Some((_, first_kept_seq, _)) => active
                .iter()
                .position(|e| e.seq >= first_kept_seq)
                .unwrap_or(active.len()),
            None => 0,
        };
        let pre_slice = &active[..slice_start];
        let msg_slice = &active[slice_start..];

        let has_model_switch = active.iter().any(|entry| match &entry.kind {
            HistoryEntryKind::ModelSwitch { .. } => true,
            HistoryEntryKind::Message { .. } => {
                !entry.provider.is_empty()
                    && entry.provider != "custom"
                    && (entry.provider != target_provider || entry.model != target_model)
            }
            _ => false,
        });

        let mut projected = Vec::new();
        let mut sys_parts: Vec<String> = Vec::new();
        if !self.system_prompt.trim().is_empty() {
            sys_parts.push(self.system_prompt.clone());
        }
        if let Some(docs_txt) = proj_ctx
            .project_docs_section
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            sys_parts.push(docs_txt.to_string());
        }
        if let Some(env_ctx) = proj_ctx.env_context {
            let mut sb_override: Option<(SandboxMode, NetworkAccess)> = None;
            let mut perm_override: Option<PermissionMode> = None;
            let mut plan_override: Option<bool> = None;
            for entry in pre_slice {
                match entry.kind {
                    HistoryEntryKind::SandboxChange { mode, network } => {
                        sb_override = Some((mode, network));
                    }
                    HistoryEntryKind::PermissionChange { mode } => {
                        perm_override = Some(mode);
                    }
                    HistoryEntryKind::PlanModeChange { enabled } => {
                        plan_override = Some(enabled);
                    }
                    _ => {}
                }
            }
            sys_parts.push(env_ctx.render_with_state(sb_override, perm_override, plan_override));
        }
        if let Some(reg) = skills {
            if let Some(catalog) = reg.render_static_catalog() {
                sys_parts.push(catalog);
            }
            // Carry forward skills that were already pinned BEFORE a compaction cut-point (or
            // present in legacy metadata without SkillChange log entries).
            let mut carry_skills: Vec<(String, Option<SkillScope>)> = Vec::new();
            for entry in pre_slice {
                if let HistoryEntryKind::SkillChange {
                    name,
                    active: is_active,
                    scope,
                } = &entry.kind
                {
                    let trimmed = name.trim();
                    if *is_active {
                        if !trimmed.is_empty()
                            && !carry_skills
                                .iter()
                                .any(|(n, _)| n.eq_ignore_ascii_case(trimmed))
                        {
                            carry_skills.push((trimmed.to_string(), *scope));
                        }
                    } else if trimmed == "*" || trimmed.eq_ignore_ascii_case("all") {
                        carry_skills.clear();
                    } else {
                        carry_skills.retain(|(n, _)| !n.eq_ignore_ascii_case(trimmed));
                    }
                }
            }
            let has_any_skill_log = active
                .iter()
                .any(|e| matches!(e.kind, HistoryEntryKind::SkillChange { .. }));
            if !has_any_skill_log {
                for name in active_skills {
                    let key = name.to_ascii_lowercase();
                    carry_skills.push((name.clone(), pinned_scopes.get(&key).copied()));
                }
            }
            for (name, scope) in carry_skills {
                let effective_scope =
                    scope.or_else(|| pinned_scopes.get(&name.to_ascii_lowercase()).copied());
                if let Some(block) = reg.render_pinned_skill(&name, effective_scope) {
                    sys_parts.push(block);
                }
            }
        } else if let Some(skills_txt) = skill_section_override
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            sys_parts.push(skills_txt.to_string());
        }
        if let Some(mem_snap) = proj_ctx.memory_snapshot
            && let Some(mem_txt) = mem_snap.render_system_section()
        {
            sys_parts.push(mem_txt.to_string());
        }
        if let Some((summary, _, up_to_seq)) = latest_comp {
            sys_parts.push(format!(
                "<compacted_history up_to_seq=\"{up_to_seq}\">\n{summary}\n</compacted_history>"
            ));
            let has_post_compact_plan = msg_slice
                .iter()
                .any(|e| matches!(e.kind, HistoryEntryKind::PlanUpdate { .. }));
            if !has_post_compact_plan {
                for entry in pre_slice.iter().rev() {
                    if let HistoryEntryKind::PlanUpdate {
                        explanation, items, ..
                    } = &entry.kind
                    {
                        let mut snap = PlanState::default();
                        snap.apply(explanation.clone(), items.clone(), entry.timestamp_ms);
                        if snap.has_incomplete()
                            && let Some(rendered) = snap.render_for_context()
                        {
                            sys_parts.push(rendered);
                        }
                        break;
                    }
                }
            }
        }
        if has_model_switch {
            sys_parts.push(format!(
                "[Session handoff: continuing conversation under {target_provider}:{target_model}. Prior turns may have been generated by another model; preserve prior tool outputs and follow the active tool definitions.]"
            ));
        }
        if !sys_parts.is_empty() {
            projected.push(Message::system(sys_parts.join("\n\n")));
        }

        let mut raw_msgs: Vec<Message> = Vec::new();
        for entry in msg_slice {
            match &entry.kind {
                HistoryEntryKind::Message { message } if message.role != Role::System => {
                    raw_msgs.push(message.clone());
                }
                HistoryEntryKind::SkillChange {
                    name,
                    active: is_active,
                    scope,
                } => {
                    if let Some(reg) = skills {
                        if *is_active {
                            let effective_scope = (*scope)
                                .or_else(|| pinned_scopes.get(&name.to_ascii_lowercase()).copied());
                            if let Some(block) = reg.render_pinned_skill(name, effective_scope) {
                                raw_msgs.push(Message::user(format!(
                                    "[Skill activated: {name}]\n{block}"
                                )));
                                raw_msgs.push(Message::assistant(
                                    format!("Acknowledged skill '{name}'."),
                                    Vec::new(),
                                ));
                            }
                        } else {
                            raw_msgs.push(Message::user(format!(
                                "[Skill deactivated: {name}. Stop following its pinned instructions for subsequent turns.]"
                            )));
                            raw_msgs.push(Message::assistant(
                                format!("Acknowledged deactivation of skill '{name}'."),
                                Vec::new(),
                            ));
                        }
                    }
                }
                HistoryEntryKind::SandboxChange { mode, network }
                    if proj_ctx.env_context.is_some() =>
                {
                    raw_msgs.push(Message::user(render_environment_update(
                        Some((*mode, *network)),
                        None,
                    )));
                    raw_msgs.push(Message::assistant(
                        "Acknowledged environment sandbox update.".to_string(),
                        Vec::new(),
                    ));
                }
                HistoryEntryKind::PermissionChange { mode }
                    if proj_ctx.env_context.is_some() =>
                {
                    raw_msgs.push(Message::user(render_environment_update(
                        None,
                        Some(*mode),
                    )));
                    raw_msgs.push(Message::assistant(
                        "Acknowledged permission mode update.".to_string(),
                        Vec::new(),
                    ));
                }
                HistoryEntryKind::PlanModeChange { enabled }
                    if proj_ctx.env_context.is_some() =>
                {
                    raw_msgs.push(Message::user(render_plan_mode_update(*enabled)));
                    raw_msgs.push(Message::assistant(
                        if *enabled {
                            "Acknowledged Plan Mode enabled (read-only planning active)."
                        } else {
                            "Acknowledged Plan Mode disabled (normal execution resumed)."
                        }
                        .to_string(),
                        Vec::new(),
                    ));
                }
                HistoryEntryKind::PlanUpdate {
                    explanation,
                    items,
                    from_tool: false,
                } => {
                    let mut snap = PlanState::default();
                    snap.apply(explanation.clone(), items.clone(), entry.timestamp_ms);
                    raw_msgs.push(Message::user(format!(
                        "[Todo/Plan updated by user]\n{}",
                        snap.format_plain()
                    )));
                    raw_msgs.push(Message::assistant(
                        if items.is_empty() {
                            "Acknowledged cleared todo/plan list."
                        } else {
                            "Acknowledged updated todo/plan list."
                        }
                        .to_string(),
                        Vec::new(),
                    ));
                }
                _ => {}
            }
        }

        let should_micro_prune = match (prune_cfg, context_window) {
            (Some(cfg), Some(window)) => {
                let threshold = ((window as f64) * cfg.micro_prune_trigger_ratio).floor() as usize;
                let total_est =
                    estimate_messages_tokens(&projected) + estimate_messages_tokens(&raw_msgs);
                total_est >= threshold
            }
            (Some(_), None) => true,
            (None, _) => false,
        };

        let final_msgs = if should_micro_prune && let Some(cfg) = prune_cfg {
            prune_tool_outputs(
                &raw_msgs,
                cfg.micro_prune_keep_turns,
                cfg.micro_prune_tool_chars,
            )
        } else {
            raw_msgs
        };

        projected.extend(normalize_messages_for_model(&final_msgs));
        projected
    }

    pub fn estimate_projected_tokens(
        &self,
        target_provider: &str,
        target_model: &str,
        skill_section: Option<&str>,
        prune_cfg: Option<&CompactionConfig>,
    ) -> usize {
        self.project_for_model_with_options(target_provider, target_model, skill_section, prune_cfg)
            .iter()
            .map(estimate_message_tokens)
            .sum()
    }

    #[allow(clippy::too_many_arguments)]
    pub fn estimate_projected_tokens_cached(
        &self,
        target_provider: &str,
        target_model: &str,
        skills: Option<&SkillRegistry>,
        active_skills: &[String],
        pinned_scopes: &BTreeMap<String, SkillScope>,
        prune_cfg: Option<&CompactionConfig>,
        context_window: Option<usize>,
    ) -> usize {
        self.estimate_projected_tokens_with_docs(
            target_provider,
            target_model,
            None,
            skills,
            active_skills,
            pinned_scopes,
            prune_cfg,
            context_window,
        )
    }

    #[allow(clippy::too_many_arguments)]
    pub fn estimate_projected_tokens_with_docs(
        &self,
        target_provider: &str,
        target_model: &str,
        project_docs_section: Option<&str>,
        skills: Option<&SkillRegistry>,
        active_skills: &[String],
        pinned_scopes: &BTreeMap<String, SkillScope>,
        prune_cfg: Option<&CompactionConfig>,
        context_window: Option<usize>,
    ) -> usize {
        self.estimate_projected_tokens_with_context(
            target_provider,
            target_model,
            ProjectionContext {
                project_docs_section,
                env_context: None,
                memory_snapshot: None,
            },
            skills,
            active_skills,
            pinned_scopes,
            prune_cfg,
            context_window,
        )
    }

    #[allow(clippy::too_many_arguments)]
    pub fn estimate_projected_tokens_with_context(
        &self,
        target_provider: &str,
        target_model: &str,
        proj_ctx: ProjectionContext<'_>,
        skills: Option<&SkillRegistry>,
        active_skills: &[String],
        pinned_scopes: &BTreeMap<String, SkillScope>,
        prune_cfg: Option<&CompactionConfig>,
        context_window: Option<usize>,
    ) -> usize {
        self.project_for_model_with_context(
            target_provider,
            target_model,
            proj_ctx,
            None,
            skills,
            active_skills,
            pinned_scopes,
            prune_cfg,
            context_window,
        )
        .iter()
        .map(estimate_message_tokens)
        .sum()
    }

    pub fn save_meta(&mut self, meta: &SessionMeta) -> Result<(), String> {
        self.store.save_meta(meta)
    }

    fn make_entry(&mut self, provider: &str, model: &str, kind: HistoryEntryKind) -> HistoryEntry {
        let seq = self.next_seq;
        self.next_seq += 1;
        HistoryEntry {
            seq,
            timestamp_ms: now_millis(),
            provider: provider.to_string(),
            model: model.to_string(),
            kind,
        }
    }
}

fn compute_active_messages(system_prompt: &str, entries: &[HistoryEntry]) -> Vec<Message> {
    let mut out = Vec::new();
    if !system_prompt.trim().is_empty() {
        out.push(Message::system(system_prompt));
    }
    let start = entries
        .iter()
        .rposition(|e| matches!(e.kind, HistoryEntryKind::Reset))
        .map(|idx| idx + 1)
        .unwrap_or(0);
    for entry in &entries[start..] {
        if let HistoryEntryKind::Message { message } = &entry.kind
            && message.role != Role::System
        {
            out.push(message.clone());
        }
    }
    out
}

/// Sanitizes tool call / tool result pairing so cross-provider history (e.g. Ollama -> OpenAI/DeepSeek)
/// never sends empty `tool_call_id`, duplicate call IDs, orphan `tool` messages, or unanswered `tool_calls`.
pub fn normalize_messages_for_model(messages: &[Message]) -> Vec<Message> {
    let mut out: Vec<Message> = Vec::with_capacity(messages.len());
    let mut seen_ids: HashSet<String> = HashSet::new();
    let mut synth_seq = 1usize;
    let mut i = 0usize;

    while i < messages.len() {
        let msg = &messages[i];
        match msg.role {
            Role::System | Role::User => {
                out.push(msg.clone());
                i += 1;
            }
            Role::Tool => {
                // Drop orphan tool result with no preceding matching Assistant(tool_calls).
                i += 1;
            }
            Role::Assistant => {
                if msg.tool_calls.is_empty() {
                    out.push(msg.clone());
                    i += 1;
                    continue;
                }

                let mut normalized_calls = Vec::with_capacity(msg.tool_calls.len());
                let mut original_ids = Vec::with_capacity(msg.tool_calls.len());
                for call in &msg.tool_calls {
                    let orig_id = call.id.trim().to_string();
                    let mut id = orig_id.clone();
                    if id.is_empty() || seen_ids.contains(&id) {
                        loop {
                            let candidate = format!("call_norm_{synth_seq}");
                            synth_seq += 1;
                            if !seen_ids.contains(&candidate) {
                                id = candidate;
                                break;
                            }
                        }
                    }
                    seen_ids.insert(id.clone());
                    let mut fixed = call.clone();
                    fixed.id = id;
                    normalized_calls.push(fixed);
                    original_ids.push(orig_id);
                }

                // Pair consecutive Role::Tool messages with `normalized_calls`, matching original IDs first.
                let mut matched_tools: Vec<Option<Message>> = vec![None; normalized_calls.len()];
                let mut j = i + 1;
                while j < messages.len() && messages[j].role == Role::Tool {
                    let tool_msg = &messages[j];
                    let slot_idx = tool_msg
                        .tool_call_id
                        .as_deref()
                        .map(str::trim)
                        .filter(|id| !id.is_empty())
                        .and_then(|id| {
                            normalized_calls
                                .iter()
                                .enumerate()
                                .find(|(idx, c)| {
                                    matched_tools[*idx].is_none()
                                        && (original_ids[*idx] == id || c.id == id)
                                })
                                .map(|(idx, _)| idx)
                        })
                        .or_else(|| matched_tools.iter().position(Option::is_none));

                    if let Some(idx) = slot_idx {
                        let mut fixed_tool = tool_msg.clone();
                        fixed_tool.tool_call_id = Some(normalized_calls[idx].id.clone());
                        if fixed_tool.tool_name.is_none() {
                            fixed_tool.tool_name = Some(normalized_calls[idx].name.clone());
                        }
                        matched_tools[idx] = Some(fixed_tool);
                    }
                    j += 1;
                }

                out.push(
                    Message::assistant(msg.content.clone(), normalized_calls.clone())
                        .with_reasoning(msg.reasoning.clone(), msg.reasoning_signature.clone()),
                );

                for (idx, call) in normalized_calls.iter().enumerate() {
                    if let Some(tool_msg) = matched_tools[idx].take() {
                        out.push(tool_msg);
                    } else {
                        // Close unanswered tool call cleanly so strict Chat Completions APIs do not fail
                        // and the model knows disk/workspace state must be inspected before retrying.
                        out.push(Message::tool_result(&ToolResult {
                            call_id: call.id.clone(),
                            name: call.name.clone(),
                            output: "tool execution did not complete before interruption (crash or cancel); inspect files on disk before retrying any side-effecting action"
                                .to_string(),
                            is_error: true,
                        }));
                    }
                }

                i = j;
            }
        }
    }

    out
}
