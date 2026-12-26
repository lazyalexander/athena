use std::collections::{BTreeMap, HashSet};
use std::env;
use std::fs;
use std::io::Read;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::fs_atomic::atomic_write_file;
use crate::history::{HistoryEntryKind, JsonlSessionStore, SessionStore, now_millis};
use crate::model::{CancelCheck, Model};
use crate::tool::{FnTool, ToolRegistry};
use crate::types::{Message, Role};
use crate::workspace::extract_string_arg;

/// Hard budget for the frozen `MEMORY.md` index injected into `Message::system`.
pub const DEFAULT_MEMORY_INDEX_MAX_BYTES: usize = 4 * 1024;
pub const DEFAULT_MEMORY_INDEX_MAX_LINES: usize = 150;

const MAX_TOPIC_BYTES: usize = 32 * 1024;
const MAX_SLUG_CHARS: usize = 64;
const MAX_SUMMARY_CHARS: usize = 180;
const MAX_TRANSCRIPT_CHARS: usize = 10_000;
const MAX_MSG_PREVIEW_CHARS: usize = 600;
const MAX_RAW_MEMORIES_BYTES: usize = 64 * 1024;

/// Scope separating user-global preferences from workspace-specific knowledge.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum MemoryScope {
    Global,
    Project,
}

impl MemoryScope {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Global => "global",
            Self::Project => "project",
        }
    }

    pub fn parse(raw: &str) -> Option<Self> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "global" | "user" | "home" => Some(Self::Global),
            "project" | "workspace" | "ws" | "local" => Some(Self::Project),
            _ => None,
        }
    }
}

/// Classification tag for cross-session durable memories.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum MemoryKind {
    User,
    Feedback,
    #[default]
    Project,
    Reference,
}

impl MemoryKind {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::User => "user",
            Self::Feedback => "feedback",
            Self::Project => "project",
            Self::Reference => "reference",
        }
    }

    pub fn parse(raw: &str) -> Option<Self> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "user" | "pref" | "preference" => Some(Self::User),
            "feedback" | "correction" | "rule" => Some(Self::Feedback),
            "project" | "arch" | "convention" => Some(Self::Project),
            "reference" | "ref" | "link" => Some(Self::Reference),
            _ => None,
        }
    }
}

/// Single line entry stored in `MEMORY.md`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct MemoryIndexEntry {
    pub scope: MemoryScope,
    pub slug: String,
    pub kind: MemoryKind,
    pub summary: String,
}

/// Full parsed topic document stored in `topics/<slug>.md`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct MemoryTopic {
    pub scope: MemoryScope,
    pub slug: String,
    pub kind: MemoryKind,
    pub summary: String,
    #[serde(default)]
    pub tags: Vec<String>,
    pub updated_at_ms: u64,
    pub source: String,
    pub content: String,
}

/// Distillation watermark persisted per session in `<project_dir>/.state.json`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct SessionWatermark {
    pub distilled_seq: u64,
    pub last_distilled_at_ms: u64,
    #[serde(default)]
    pub failure_count: u32,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct MemoryDistillState {
    #[serde(default)]
    pub sessions: BTreeMap<String, SessionWatermark>,
}

/// Outcome returned by a background distillation pass.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct DistillReport {
    pub sessions_scanned: usize,
    pub sessions_distilled: usize,
    pub memories_extracted: usize,
    pub consolidated_scopes: Vec<MemoryScope>,
    pub skipped_reason: Option<String>,
}

/// Dual-scope Markdown memory store (`~/.athena/memory` + `<workspace>/.athena/memory`).
#[derive(Debug, Clone)]
pub struct MemoryStore {
    project_dir: PathBuf,
    global_dir: Option<PathBuf>,
}

impl MemoryStore {
    pub fn for_workspace(workspace_root: impl AsRef<Path>) -> Self {
        let project_dir = workspace_root.as_ref().join(".athena").join("memory");
        let global_dir = env::var_os("ATHENA_HOME")
            .filter(|v| !v.is_empty())
            .map(|h| PathBuf::from(h).join("memory"))
            .or_else(|| env::var_os("HOME").map(|h| PathBuf::from(h).join(".athena").join("memory")));
        Self {
            project_dir,
            global_dir,
        }
    }

    pub fn with_dirs(project_dir: PathBuf, global_dir: Option<PathBuf>) -> Self {
        Self {
            project_dir,
            global_dir,
        }
    }

    pub fn project_dir(&self) -> &Path {
        &self.project_dir
    }

    pub fn global_dir(&self) -> Option<&Path> {
        self.global_dir.as_deref()
    }

    fn scope_dir(&self, scope: MemoryScope) -> Result<PathBuf, String> {
        match scope {
            MemoryScope::Project => Ok(self.project_dir.clone()),
            MemoryScope::Global => self
                .global_dir
                .clone()
                .ok_or_else(|| "global memory directory is not configured".to_string()),
        }
    }

    fn index_path(dir: &Path) -> PathBuf {
        dir.join("MEMORY.md")
    }

    fn raw_path(dir: &Path) -> PathBuf {
        dir.join("raw_memories.md")
    }

    fn topics_dir(dir: &Path) -> PathBuf {
        dir.join("topics")
    }

    fn state_path(&self) -> PathBuf {
        self.project_dir.join(".state.json")
    }

    /// Writes or updates `topics/<slug>.md` and atomically upserts its summary line in `MEMORY.md`.
    #[allow(clippy::too_many_arguments)]
    pub fn remember(
        &self,
        scope: MemoryScope,
        kind: MemoryKind,
        slug_override: Option<&str>,
        summary: &str,
        content: &str,
        tags: &[String],
        source: &str,
    ) -> Result<MemoryIndexEntry, String> {
        let dir = self.scope_dir(scope)?;
        let topics_dir = Self::topics_dir(&dir);
        fs::create_dir_all(&topics_dir)
            .map_err(|e| format!("failed to create memory topics dir: {e}"))?;

        let clean_summary = sanitize_one_line(summary, MAX_SUMMARY_CHARS);
        let clean_content = content.replace("\r\n", "\n").trim().to_string();
        if clean_summary.is_empty() && clean_content.is_empty() {
            return Err("memory content cannot be empty".to_string());
        }
        let final_summary = if clean_summary.is_empty() {
            sanitize_one_line(&clean_content, MAX_SUMMARY_CHARS)
        } else {
            clean_summary
        };
        let final_content = if clean_content.is_empty() {
            final_summary.clone()
        } else {
            clean_content
        };

        let slug = sanitize_slug(slug_override.unwrap_or(&final_summary));
        let topic_path = topics_dir.join(format!("{slug}.md"));
        let updated_at_ms = now_millis();

        let topic = MemoryTopic {
            scope,
            slug: slug.clone(),
            kind,
            summary: final_summary.clone(),
            tags: tags
                .iter()
                .map(|t| sanitize_one_line(t, 32))
                .filter(|t| !t.is_empty())
                .collect(),
            updated_at_ms,
            source: sanitize_one_line(source, 80),
            content: final_content,
        };
        let rendered_topic = format_topic_markdown(&topic);
        atomic_write_file(&topic_path, rendered_topic.as_bytes())
            .map_err(|e| format!("failed to write memory topic {}: {e}", topic_path.display()))?;

        // Upsert entry into MEMORY.md keeping strict byte/line budget.
        let mut entries = read_index_file(&Self::index_path(&dir), scope);
        entries.retain(|e| e.slug != slug);
        let entry = MemoryIndexEntry {
            scope,
            slug,
            kind,
            summary: final_summary,
        };
        entries.push(entry.clone());
        let rendered_index =
            render_index_bounded(&entries, DEFAULT_MEMORY_INDEX_MAX_BYTES, DEFAULT_MEMORY_INDEX_MAX_LINES);
        atomic_write_file(&Self::index_path(&dir), rendered_index.as_bytes())
            .map_err(|e| format!("failed to write MEMORY.md: {e}"))?;

        Ok(entry)
    }

    /// Removes a memory topic and its `MEMORY.md` index entry.
    pub fn forget(&self, scope: Option<MemoryScope>, raw_slug: &str) -> Result<bool, String> {
        let slug = raw_slug
            .trim()
            .trim_end_matches(".md")
            .to_ascii_lowercase();
        if slug.is_empty() || slug.contains('/') || slug.contains('\\') || slug.contains("..") {
            return Err(format!("invalid memory slug '{raw_slug}'"));
        }

        let scopes: Vec<MemoryScope> = match scope {
            Some(s) => vec![s],
            None => vec![MemoryScope::Project, MemoryScope::Global],
        };

        let mut removed = false;
        for sc in scopes {
            let Ok(dir) = self.scope_dir(sc) else {
                continue;
            };
            let topic_path = Self::topics_dir(&dir).join(format!("{slug}.md"));
            if let Ok(meta) = fs::symlink_metadata(&topic_path)
                && !meta.file_type().is_symlink()
                && meta.is_file()
            {
                let _ = fs::remove_file(&topic_path);
                removed = true;
            }
            let idx_path = Self::index_path(&dir);
            if idx_path.exists() {
                let mut entries = read_index_file(&idx_path, sc);
                let before = entries.len();
                entries.retain(|e| !e.slug.eq_ignore_ascii_case(&slug));
                if entries.len() != before {
                    let rendered = render_index_bounded(
                        &entries,
                        DEFAULT_MEMORY_INDEX_MAX_BYTES,
                        DEFAULT_MEMORY_INDEX_MAX_LINES,
                    );
                    atomic_write_file(&idx_path, rendered.as_bytes())
                        .map_err(|e| format!("failed to update MEMORY.md: {e}"))?;
                    removed = true;
                }
            }
        }
        Ok(removed)
    }

    /// Reads a topic markdown file strictly within its memory scope directory.
    pub fn read_topic(&self, scope: Option<MemoryScope>, raw_slug: &str) -> Result<MemoryTopic, String> {
        let slug = raw_slug
            .trim()
            .trim_end_matches(".md")
            .to_ascii_lowercase();
        if slug.is_empty() || slug.contains('/') || slug.contains('\\') || slug.contains("..") {
            return Err(format!("invalid memory slug '{raw_slug}'"));
        }

        let scopes: Vec<MemoryScope> = match scope {
            Some(s) => vec![s],
            None => vec![MemoryScope::Project, MemoryScope::Global],
        };

        for sc in scopes {
            let Ok(dir) = self.scope_dir(sc) else {
                continue;
            };
            let topics_dir = Self::topics_dir(&dir);
            let Ok(canon_topics) = fs::canonicalize(&topics_dir) else {
                continue;
            };
            let candidate = topics_dir.join(format!("{slug}.md"));
            let Ok(meta) = fs::symlink_metadata(&candidate) else {
                continue;
            };
            if meta.file_type().is_symlink() || !meta.is_file() {
                continue;
            }
            let Ok(canon_file) = fs::canonicalize(&candidate) else {
                continue;
            };
            if !canon_file.starts_with(&canon_topics) {
                continue;
            }
            if let Some(raw) = read_bounded_utf8(&canon_file, MAX_TOPIC_BYTES) {
                return Ok(parse_topic_markdown(sc, &slug, &raw));
            }
        }

        Err(format!("memory topic '{raw_slug}' not found"))
    }

    pub fn list_index(&self, scope: Option<MemoryScope>) -> Vec<MemoryIndexEntry> {
        let scopes: Vec<MemoryScope> = match scope {
            Some(s) => vec![s],
            None => vec![MemoryScope::Global, MemoryScope::Project],
        };
        let mut out = Vec::new();
        for sc in scopes {
            if let Ok(dir) = self.scope_dir(sc) {
                out.extend(read_index_file(&Self::index_path(&dir), sc));
            }
        }
        out
    }

    /// Lightweight pure-Rust keyword scoring search over `MEMORY.md` and `topics/*.md`.
    pub fn search(
        &self,
        query: &str,
        scope: Option<MemoryScope>,
        limit: usize,
    ) -> Vec<MemoryIndexEntry> {
        let terms: Vec<String> = query
            .split(|c: char| !c.is_alphanumeric() && c != '_' && c != '-')
            .map(|t| t.trim().to_ascii_lowercase())
            .filter(|t| !t.is_empty())
            .collect();
        let all = self.list_index(scope);
        if terms.is_empty() {
            return all.into_iter().take(limit.max(1)).collect();
        }

        let mut scored: Vec<(usize, MemoryIndexEntry)> = Vec::new();
        for entry in all {
            let mut score = 0usize;
            let slug_l = entry.slug.to_ascii_lowercase();
            let sum_l = entry.summary.to_ascii_lowercase();
            let kind_l = entry.kind.as_str();
            for term in &terms {
                if slug_l.contains(term) {
                    score += 4;
                }
                if sum_l.contains(term) {
                    score += 3;
                }
                if kind_l == term.as_str() {
                    score += 2;
                }
            }
            if let Ok(topic) = self.read_topic(Some(entry.scope), &entry.slug) {
                let tags_l = topic.tags.join(" ").to_ascii_lowercase();
                let body_l = topic.content.to_ascii_lowercase();
                for term in &terms {
                    if tags_l.contains(term) {
                        score += 3;
                    }
                    if body_l.contains(term) {
                        score += 1;
                    }
                }
            }
            if score > 0 {
                scored.push((score, entry));
            }
        }

        scored.sort_by(|a, b| b.0.cmp(&a.0).then_with(|| a.1.slug.cmp(&b.1.slug)));
        scored
            .into_iter()
            .take(limit.max(1))
            .map(|(_, e)| e)
            .collect()
    }

    pub fn load_state(&self) -> MemoryDistillState {
        let path = self.state_path();
        let Ok(raw) = fs::read_to_string(&path) else {
            return MemoryDistillState::default();
        };
        serde_json::from_str(&raw).unwrap_or_default()
    }

    pub fn save_state(&self, state: &MemoryDistillState) -> Result<(), String> {
        fs::create_dir_all(&self.project_dir)
            .map_err(|e| format!("failed to create memory dir: {e}"))?;
        let json = serde_json::to_string_pretty(state)
            .map_err(|e| format!("failed to serialize memory state: {e}"))?;
        atomic_write_file(&self.state_path(), json.as_bytes())
            .map_err(|e| format!("failed to write memory state: {e}"))
    }

    /// Lists unlocked persisted JSONL sessions with entries newer than `distilled_seq`.
    pub fn pending_sessions(
        &self,
        sessions_dir: &Path,
        locked_ids: &HashSet<String>,
    ) -> Vec<(String, u64, u64)> {
        if !sessions_dir.exists() {
            return Vec::new();
        }
        let state = self.load_state();
        let store = JsonlSessionStore::new(sessions_dir);
        let Ok(metas) = store.list_sessions() else {
            return Vec::new();
        };
        let mut pending = Vec::new();
        for meta in metas {
            if locked_ids.contains(&meta.id) {
                continue;
            }
            let Ok(entries) = store.load_entries(&meta.id) else {
                continue;
            };
            let latest_seq = entries.last().map(|e| e.seq).unwrap_or(0);
            let distilled_seq = state
                .sessions
                .get(&meta.id)
                .map(|w| w.distilled_seq)
                .unwrap_or(0);
            if latest_seq > distilled_seq {
                pending.push((meta.id, distilled_seq, latest_seq));
            }
        }
        pending
    }

    fn append_raw_memory(
        &self,
        scope: MemoryScope,
        session_id: &str,
        kind: MemoryKind,
        slug: &str,
        summary: &str,
    ) -> Result<(), String> {
        let dir = self.scope_dir(scope)?;
        fs::create_dir_all(&dir).map_err(|e| format!("failed to create memory dir: {e}"))?;
        let path = Self::raw_path(&dir);
        let mut existing = fs::read_to_string(&path).unwrap_or_default();
        let line = format!(
            "- [ts={} session={} kind={} slug={}] {}\n",
            now_millis(),
            session_id,
            kind.as_str(),
            slug,
            sanitize_one_line(summary, MAX_SUMMARY_CHARS)
        );
        existing.push_str(&line);
        if existing.len() > MAX_RAW_MEMORIES_BYTES {
            let trim_from = existing.len() - MAX_RAW_MEMORIES_BYTES;
            let mut cut = trim_from;
            while cut < existing.len() && !existing.is_char_boundary(cut) {
                cut += 1;
            }
            if let Some(nl) = existing[cut..].find('\n') {
                existing = existing[cut + nl + 1..].to_string();
            }
        }
        atomic_write_file(&path, existing.as_bytes())
            .map_err(|e| format!("failed to write raw_memories.md: {e}"))
    }

    fn rewrite_index(&self, scope: MemoryScope, entries: &[MemoryIndexEntry]) -> Result<(), String> {
        let dir = self.scope_dir(scope)?;
        fs::create_dir_all(&dir).map_err(|e| format!("failed to create memory dir: {e}"))?;
        let rendered = render_index_bounded(
            entries,
            DEFAULT_MEMORY_INDEX_MAX_BYTES,
            DEFAULT_MEMORY_INDEX_MAX_LINES,
        );
        atomic_write_file(&Self::index_path(&dir), rendered.as_bytes())
            .map_err(|e| format!("failed to rewrite MEMORY.md: {e}"))
    }
}

/// Frozen `MEMORY.md` index snapshot loaded once at session startup so `Message::system`
/// remains byte-for-byte stable across turns even if `/remember` or background distillation
/// updates memory files on disk.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MemorySnapshot {
    entries: Vec<MemoryIndexEntry>,
    rendered: Option<String>,
}

impl MemorySnapshot {
    pub fn empty() -> Self {
        Self {
            entries: Vec::new(),
            rendered: None,
        }
    }

    pub fn load(store: &MemoryStore) -> Self {
        let entries = store.list_index(None);
        let mut sections = Vec::new();
        let mut remaining = DEFAULT_MEMORY_INDEX_MAX_BYTES;

        for (scope, label) in [
            (MemoryScope::Global, "global"),
            (MemoryScope::Project, "project"),
        ] {
            let scoped: Vec<&MemoryIndexEntry> =
                entries.iter().filter(|e| e.scope == scope).collect();
            if scoped.is_empty() || remaining == 0 {
                continue;
            }
            let mut lines = Vec::new();
            for entry in scoped {
                let line = format!(
                    "- [{}.md] ({}) {}",
                    entry.slug,
                    entry.kind.as_str(),
                    neutralize_memory_close_tag(&entry.summary)
                );
                if line.len() + 1 > remaining {
                    break;
                }
                remaining = remaining.saturating_sub(line.len() + 1);
                lines.push(line);
            }
            if !lines.is_empty() {
                sections.push(format!("[{label}]\n{}", lines.join("\n")));
            }
        }

        let rendered = if sections.is_empty() {
            None
        } else {
            Some(format!(
                "Cross-session memory index (read-only snapshot; call `memory_read` or `memory_search` for details; user manages updates via /remember and /forget):\n<memory_index>\n{}\n</memory_index>",
                sections.join("\n\n")
            ))
        };

        Self { entries, rendered }
    }

    pub fn entries(&self) -> &[MemoryIndexEntry] {
        &self.entries
    }

    pub fn is_empty(&self) -> bool {
        self.rendered.is_none()
    }

    pub fn render_system_section(&self) -> Option<&str> {
        self.rendered.as_deref()
    }
}

/// Registers ONLY read-only memory tools (`memory_search`, `memory_read`) on the main agent loop.
/// Writing is intentionally kept out of the hot conversation loop (explicit `/remember` + async distillation).
pub fn register_memory_tools(registry: &mut ToolRegistry, store: MemoryStore) {
    let search_store = store.clone();
    registry.register(
        FnTool::new(
            "memory_search",
            "Searches cross-session memory index and topic notes by keywords.",
            move |args| {
                let (query, scope) = extract_search_args(args);
                let hits = search_store.search(&query, scope, 12);
                if hits.is_empty() {
                    Ok("(no matching memories)".to_string())
                } else {
                    let lines: Vec<String> = hits
                        .into_iter()
                        .map(|e| {
                            format!(
                                "- [{}] {}.md ({}): {}",
                                e.scope.as_str(),
                                e.slug,
                                e.kind.as_str(),
                                e.summary
                            )
                        })
                        .collect();
                    Ok(lines.join("\n"))
                }
            },
        )
        .parallel_safe()
        .with_parameters(
            r#"{"type":"object","properties":{"query":{"type":"string","description":"Search keywords"},"scope":{"type":"string","enum":["global","project"],"description":"Optional scope filter"}},"required":["query"]}"#,
        ),
    );

    registry.register(
        FnTool::new(
            "memory_read",
            "Reads full details of a cross-session memory topic by slug.",
            move |args| {
                let (slug, scope) = extract_read_args(args)?;
                let topic = store.read_topic(scope, &slug)?;
                let tags = if topic.tags.is_empty() {
                    String::new()
                } else {
                    format!(" tags=\"{}\"", topic.tags.join(","))
                };
                Ok(format!(
                    "<memory_topic scope=\"{}\" slug=\"{}\" kind=\"{}\"{}>\n{}\n</memory_topic>",
                    topic.scope.as_str(),
                    topic.slug,
                    topic.kind.as_str(),
                    tags,
                    neutralize_memory_close_tag(&topic.content)
                ))
            },
        )
        .parallel_safe()
        .with_parameters(
            r#"{"type":"object","properties":{"slug":{"type":"string","description":"Topic slug (with or without .md)"},"scope":{"type":"string","enum":["global","project"],"description":"Optional scope filter"}},"required":["slug"]}"#,
        ),
    );
}

#[derive(Debug, Deserialize)]
struct ExtractedMemoriesPayload {
    #[serde(default)]
    memories: Vec<ExtractedMemoryItem>,
}

#[derive(Debug, Deserialize)]
struct ExtractedMemoryItem {
    #[serde(default)]
    scope: Option<String>,
    #[serde(default)]
    kind: Option<String>,
    #[serde(default)]
    slug: Option<String>,
    summary: String,
    #[serde(default)]
    content: String,
    #[serde(default)]
    tags: Vec<String>,
}

/// Runs Codex-style two-phase background distillation over unlocked workspace session logs:
/// - Phase 1 (Rollout Extraction): extracts durable cross-session facts per session delta.
/// - Phase 2 (Consolidation): deduplicates and compacts each updated scope's `MEMORY.md` index.
pub fn distill_workspace_memories<M: Model + ?Sized>(
    store: &MemoryStore,
    sessions_dir: &Path,
    locked_session_ids: &HashSet<String>,
    model: &mut M,
    is_cancelled: CancelCheck<'_>,
    max_sessions: usize,
) -> Result<DistillReport, String> {
    let mut report = DistillReport::default();
    if !model.supports_llm_compaction() {
        report.skipped_reason = Some("model does not support LLM distillation".to_string());
        return Ok(report);
    }

    let pending = store.pending_sessions(sessions_dir, locked_session_ids);
    if pending.is_empty() {
        report.skipped_reason = Some("no pending sessions to distill".to_string());
        return Ok(report);
    }

    let jsonl = JsonlSessionStore::new(sessions_dir);
    let mut state = store.load_state();
    let mut dirty_scopes: HashSet<MemoryScope> = HashSet::new();

    // Phase 1: Rollout Extraction.
    for (session_id, distilled_seq, latest_seq) in pending.into_iter().take(max_sessions.max(1)) {
        if is_cancelled() {
            return Err("distillation cancelled".to_string());
        }
        report.sessions_scanned += 1;

        let Ok(entries) = jsonl.load_entries(&session_id) else {
            continue;
        };
        let transcript = build_distillation_transcript(&entries, distilled_seq);
        if transcript.is_empty() {
            state.sessions.insert(
                session_id,
                SessionWatermark {
                    distilled_seq: latest_seq,
                    last_distilled_at_ms: now_millis(),
                    failure_count: 0,
                },
            );
            let _ = store.save_state(&state);
            continue;
        }

        let extract_msgs = vec![
            Message::system(
                "Extract ONLY durable cross-session memories worth remembering in future conversations (user preferences, behavioral feedback/corrections, project conventions, external references). Skip transient errors, raw file dumps, and facts easily read from source code. Respond with strict JSON: {\"memories\":[{\"scope\":\"project\"|\"global\",\"kind\":\"user\"|\"feedback\"|\"project\"|\"reference\",\"slug\":\"kebab-case\",\"summary\":\"<=120 chars\",\"content\":\"concise detail\",\"tags\":[]}]} (return {\"memories\":[]} if nothing durable).",
            ),
            Message::user(format!("Session: {session_id}\n\n{transcript}")),
        ];

        let out = match model.generate_with_limit(&extract_msgs, &[], Some(1200)) {
            Ok(o) => o,
            Err(_) => {
                let entry = state.sessions.entry(session_id).or_default();
                entry.failure_count = entry.failure_count.saturating_add(1);
                let _ = store.save_state(&state);
                continue;
            }
        };

        let Some(items) = parse_extracted_memories(&out.text) else {
            let entry = state.sessions.entry(session_id).or_default();
            entry.failure_count = entry.failure_count.saturating_add(1);
            let _ = store.save_state(&state);
            continue;
        };

        for item in items {
            let scope = item
                .scope
                .as_deref()
                .and_then(MemoryScope::parse)
                .unwrap_or(MemoryScope::Project);
            let kind = item
                .kind
                .as_deref()
                .and_then(MemoryKind::parse)
                .unwrap_or(MemoryKind::Project);
            let content = if item.content.trim().is_empty() {
                item.summary.as_str()
            } else {
                item.content.as_str()
            };
            if let Ok(idx_entry) = store.remember(
                scope,
                kind,
                item.slug.as_deref(),
                &item.summary,
                content,
                &item.tags,
                &format!("session:{session_id}"),
            ) {
                let _ = store.append_raw_memory(
                    scope,
                    &session_id,
                    kind,
                    &idx_entry.slug,
                    &idx_entry.summary,
                );
                dirty_scopes.insert(scope);
                report.memories_extracted += 1;
            }
        }

        state.sessions.insert(
            session_id,
            SessionWatermark {
                distilled_seq: latest_seq,
                last_distilled_at_ms: now_millis(),
                failure_count: 0,
            },
        );
        store.save_state(&state)?;
        report.sessions_distilled += 1;
    }

    // Phase 2: Consolidation (deduplicate/compact each modified scope's MEMORY.md index).
    for scope in [MemoryScope::Global, MemoryScope::Project] {
        if !dirty_scopes.contains(&scope) || is_cancelled() {
            continue;
        }
        let current = store.list_index(Some(scope));
        if current.len() > 1 {
            let index_lines: Vec<String> = current
                .iter()
                .map(|e| format!("- [{}.md] ({}) {}", e.slug, e.kind.as_str(), e.summary))
                .collect();
            let consolidate_msgs = vec![
                Message::system(
                    "Consolidate this MEMORY.md index by removing duplicates and keeping only the latest conflicting fact while preserving exact slugs. Return strict JSON: {\"entries\":[{\"slug\":\"...\",\"kind\":\"user\"|\"feedback\"|\"project\"|\"reference\",\"summary\":\"...\"}]}.",
                ),
                Message::user(index_lines.join("\n")),
            ];
            if let Ok(out) = model.generate_with_limit(&consolidate_msgs, &[], Some(1200))
                && let Some(consolidated) = parse_consolidated_index(&out.text, scope)
                && !consolidated.is_empty()
            {
                let _ = store.rewrite_index(scope, &consolidated);
            }
        }
        report.consolidated_scopes.push(scope);
    }

    Ok(report)
}

#[derive(Debug, Deserialize)]
struct ConsolidatedPayload {
    #[serde(default)]
    entries: Vec<ConsolidatedEntry>,
}

#[derive(Debug, Deserialize)]
struct ConsolidatedEntry {
    slug: String,
    #[serde(default)]
    kind: Option<String>,
    summary: String,
}

fn parse_extracted_memories(raw: &str) -> Option<Vec<ExtractedMemoryItem>> {
    let json_str = extract_json_object(raw)?;
    let parsed: ExtractedMemoriesPayload = serde_json::from_str(json_str).ok()?;
    Some(
        parsed
            .memories
            .into_iter()
            .filter(|m| !m.summary.trim().is_empty())
            .take(8)
            .collect(),
    )
}

fn parse_consolidated_index(raw: &str, scope: MemoryScope) -> Option<Vec<MemoryIndexEntry>> {
    let json_str = extract_json_object(raw)?;
    let parsed: ConsolidatedPayload = serde_json::from_str(json_str).ok()?;
    let mut out = Vec::new();
    let mut seen = HashSet::new();
    for item in parsed.entries {
        let slug = sanitize_slug(&item.slug);
        if seen.insert(slug.clone()) && !item.summary.trim().is_empty() {
            out.push(MemoryIndexEntry {
                scope,
                slug,
                kind: item
                    .kind
                    .as_deref()
                    .and_then(MemoryKind::parse)
                    .unwrap_or(MemoryKind::Project),
                summary: sanitize_one_line(&item.summary, MAX_SUMMARY_CHARS),
            });
        }
    }
    Some(out)
}

fn extract_json_object(raw: &str) -> Option<&str> {
    let trimmed = raw.trim();
    if trimmed.starts_with('{') && trimmed.ends_with('}') {
        return Some(trimmed);
    }
    let start = trimmed.find('{')?;
    let end = trimmed.rfind('}')?;
    if end > start {
        Some(&trimmed[start..=end])
    } else {
        None
    }
}

fn build_distillation_transcript(
    entries: &[crate::history::HistoryEntry],
    after_seq: u64,
) -> String {
    let mut lines = Vec::new();
    let mut total_chars = 0usize;
    for entry in entries {
        if entry.seq <= after_seq {
            continue;
        }
        let HistoryEntryKind::Message { message } = &entry.kind else {
            continue;
        };
        let line = match message.role {
            Role::User => format!("USER: {}", truncate_chars(message.content.trim(), MAX_MSG_PREVIEW_CHARS)),
            Role::Assistant if !message.content.trim().is_empty() => {
                format!("ASSISTANT: {}", truncate_chars(message.content.trim(), MAX_MSG_PREVIEW_CHARS))
            }
            _ => continue,
        };
        if total_chars + line.len() > MAX_TRANSCRIPT_CHARS {
            break;
        }
        total_chars += line.len() + 1;
        lines.push(line);
    }
    lines.join("\n")
}

pub fn sanitize_slug(raw: &str) -> String {
    let trimmed = raw.trim().trim_end_matches(".md");
    let mut out = String::new();
    let mut prev_dash = false;
    for ch in trimmed.chars() {
        let lower = ch.to_ascii_lowercase();
        if lower.is_ascii_alphanumeric() || lower == '_' {
            out.push(lower);
            prev_dash = false;
        } else if (lower.is_whitespace() || lower == '-' || lower == '/')
            && !out.is_empty()
            && !prev_dash
        {
            out.push('-');
            prev_dash = true;
        }
        if out.len() >= MAX_SLUG_CHARS {
            break;
        }
    }
    let cleaned = out.trim_matches('-').to_string();
    if cleaned.is_empty() {
        format!("note-{}", now_millis())
    } else {
        cleaned
    }
}

fn sanitize_one_line(raw: &str, max_chars: usize) -> String {
    let flat = raw.split_whitespace().collect::<Vec<_>>().join(" ");
    truncate_chars(&flat, max_chars)
}

fn truncate_chars(raw: &str, max_chars: usize) -> String {
    let mut chars = raw.chars();
    let head: String = chars.by_ref().take(max_chars).collect();
    if chars.next().is_some() {
        format!("{head}...")
    } else {
        head
    }
}

fn read_bounded_utf8(path: &Path, max_bytes: usize) -> Option<String> {
    let file = fs::File::open(path).ok()?;
    let mut buf = Vec::new();
    file.take(max_bytes as u64).read_to_end(&mut buf).ok()?;
    String::from_utf8(buf).ok()
}

fn format_topic_markdown(topic: &MemoryTopic) -> String {
    let tags = topic.tags.join(", ");
    format!(
        "---\nkind: {}\nsummary: \"{}\"\ntags: [{}]\nupdated_at_ms: {}\nsource: \"{}\"\n---\n\n{}\n",
        topic.kind.as_str(),
        topic.summary.replace('"', "\\\""),
        tags,
        topic.updated_at_ms,
        topic.source.replace('"', "\\\""),
        topic.content
    )
}

fn parse_topic_markdown(scope: MemoryScope, slug: &str, raw: &str) -> MemoryTopic {
    let cleaned = raw.trim_start_matches('\u{feff}').replace("\r\n", "\n");
    let mut kind = MemoryKind::Project;
    let mut summary = String::new();
    let mut tags = Vec::new();
    let mut updated_at_ms = 0u64;
    let mut source = String::new();
    let mut body = cleaned.as_str();

    if let Some(after) = cleaned.strip_prefix("---\n")
        && let Some(end_idx) = after.find("\n---\n")
    {
        let fm = &after[..end_idx];
        body = &after[end_idx + 5..];
        for line in fm.lines() {
            if let Some((k, v)) = line.split_once(':') {
                let val = v.trim().trim_matches('"').trim_matches('\'');
                match k.trim().to_ascii_lowercase().as_str() {
                    "kind" => kind = MemoryKind::parse(val).unwrap_or(MemoryKind::Project),
                    "summary" => summary = val.to_string(),
                    "updated_at_ms" => updated_at_ms = val.parse::<u64>().unwrap_or(0),
                    "source" => source = val.to_string(),
                    "tags" => {
                        let inner = val.trim_start_matches('[').trim_end_matches(']');
                        tags = inner
                            .split(',')
                            .map(|t| t.trim().trim_matches('"').to_string())
                            .filter(|t| !t.is_empty())
                            .collect();
                    }
                    _ => {}
                }
            }
        }
    }

    let content = body.trim().to_string();
    if summary.is_empty() {
        summary = sanitize_one_line(&content, MAX_SUMMARY_CHARS);
    }

    MemoryTopic {
        scope,
        slug: slug.to_string(),
        kind,
        summary,
        tags,
        updated_at_ms,
        source,
        content,
    }
}

fn read_index_file(path: &Path, scope: MemoryScope) -> Vec<MemoryIndexEntry> {
    let Ok(raw) = fs::read_to_string(path) else {
        return Vec::new();
    };
    let mut entries = Vec::new();
    for line in raw.lines() {
        let trimmed = line.trim();
        let Some(rest) = trimmed.strip_prefix("- [") else {
            continue;
        };
        let Some((file_part, after_bracket)) = rest.split_once("] (") else {
            continue;
        };
        let Some((kind_part, summary_part)) = after_bracket.split_once(") ") else {
            continue;
        };
        let slug = file_part.trim().trim_end_matches(".md").to_string();
        if slug.is_empty() {
            continue;
        }
        entries.push(MemoryIndexEntry {
            scope,
            slug,
            kind: MemoryKind::parse(kind_part).unwrap_or(MemoryKind::Project),
            summary: summary_part.trim().to_string(),
        });
    }
    entries
}

fn render_index_bounded(
    entries: &[MemoryIndexEntry],
    max_bytes: usize,
    max_lines: usize,
) -> String {
    let mut lines: Vec<String> = entries
        .iter()
        .map(|e| format!("- [{}.md] ({}) {}", e.slug, e.kind.as_str(), e.summary))
        .collect();
    // Keep most recently appended entries when trimming to budget.
    if lines.len() > max_lines {
        let drop = lines.len() - max_lines;
        lines.drain(0..drop);
    }
    let mut total_bytes: usize = lines.iter().map(|l| l.len() + 1).sum();
    while total_bytes > max_bytes && !lines.is_empty() {
        let removed = lines.remove(0);
        total_bytes = total_bytes.saturating_sub(removed.len() + 1);
    }
    if lines.is_empty() {
        String::new()
    } else {
        format!("{}\n", lines.join("\n"))
    }
}

fn extract_search_args(raw: &str) -> (String, Option<MemoryScope>) {
    let trimmed = raw.trim();
    if trimmed.starts_with('{')
        && let Ok(Value::Object(map)) = serde_json::from_str::<Value>(trimmed)
    {
        let query = ["query", "q", "input"]
            .iter()
            .find_map(|k| map.get(*k).and_then(Value::as_str))
            .unwrap_or("")
            .to_string();
        let scope = map
            .get("scope")
            .and_then(Value::as_str)
            .and_then(MemoryScope::parse);
        return (query, scope);
    }
    (raw.to_string(), None)
}

fn extract_read_args(raw: &str) -> Result<(String, Option<MemoryScope>), String> {
    let trimmed = raw.trim();
    if trimmed.starts_with('{')
        && let Ok(Value::Object(map)) = serde_json::from_str::<Value>(trimmed)
    {
        let slug = ["slug", "name", "topic", "input"]
            .iter()
            .find_map(|k| map.get(*k).and_then(Value::as_str))
            .filter(|s| !s.trim().is_empty())
            .ok_or_else(|| "missing 'slug' field in JSON arguments".to_string())?
            .to_string();
        let scope = map
            .get("scope")
            .and_then(Value::as_str)
            .and_then(MemoryScope::parse);
        return Ok((slug, scope));
    }
    let fallback = extract_string_arg(raw, &["slug", "name"]);
    if fallback.trim().is_empty() {
        return Err("memory slug is required".to_string());
    }
    Ok((fallback, None))
}

fn neutralize_memory_close_tag(body: &str) -> String {
    let mut out = body.to_string();
    for tag in ["</memory_index>", "</memory_topic>"] {
        let lower = out.to_ascii_lowercase();
        if lower.contains(tag) {
            let escaped = tag.replace('<', "&lt;").replace('>', "&gt;");
            let mut next = String::with_capacity(out.len() + 16);
            let mut cursor = 0usize;
            while let Some(rel) = lower[cursor..].find(tag) {
                let idx = cursor + rel;
                next.push_str(&out[cursor..idx]);
                next.push_str(&escaped);
                cursor = idx + tag.len();
            }
            next.push_str(&out[cursor..]);
            out = next;
        }
    }
    out
}
