use std::collections::BTreeMap;
use std::env;
use std::fs;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::mpsc::{self, Receiver, Sender};
use std::sync::{Arc, Mutex};
use std::time::{SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::agent::Agent;
use crate::agent_loop::ApprovalGate;
use crate::history::ConversationHistory;
use crate::memory::{MemoryStore, register_memory_tools};
use crate::model::Model;
use crate::project_doc::ProjectDocBundle;
use crate::sandbox::{SandboxPolicy, register_sandbox_tools};
use crate::skills::{SkillRegistry, register_skill_tool};
use crate::tool::{FnTool, ToolRegistry};
use crate::types::{
    AgentConfig, AgentError, AgentEvent, ApprovalDecision, PermissionMode, StopReason, TokenUsage,
    ToolCall,
};
use crate::workspace::{
    Workspace, register_readonly_workspace_tools, register_workspace_tools_with_options,
};

static NEXT_WORKTREE_SEQ: AtomicU64 = AtomicU64::new(1);

pub const DEFAULT_SUBAGENT_MAX_STEPS: usize = 12;
pub const MAX_SUBAGENT_STEPS: usize = 24;
pub const DEFAULT_SUBAGENT_MAX_OUTPUT_CHARS: usize = 16_000;
const MAX_CUSTOM_AGENT_BYTES: usize = 64 * 1024;
const MAX_RETAINED_SUBAGENT_SESSIONS: usize = 16;

/// Strict read-only tool allowlist enforced across every built-in and custom subagent profile.
/// Mutating workspace tools, sandbox shell execution, MCP, and recursive `spawn_subagent` are
/// unconditionally excluded.
pub const READONLY_TOOL_ALLOWLIST: &[&str] = &[
    "list_files",
    "find_files",
    "grep_files",
    "read_file",
    "memory_search",
    "memory_read",
    "read_skill",
];

const DEFAULT_WORKSPACE_TOOLS: &[&str] = &["list_files", "find_files", "grep_files", "read_file"];

const ANTI_ROT_FOOTER: &str = "\
Output Contract (anti-context-rot):
- Keep your response concise, factual, and self-contained.
- Cite exact relative paths and line numbers (e.g. `src/foo.rs:42`) for key evidence.
- Do not paste whole files or dead-end exploration transcripts.
- State clearly any gaps or uncertainties that remain.";

/// Factory used by `spawn_subagent` to build an isolated model instance for each child run.
pub type SubagentModelFactory = Arc<
    dyn Fn(Option<&str>, Option<&str>) -> Result<Box<dyn Model + Send>, String> + Send + Sync,
>;

/// Origin scope of a subagent profile.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SubagentScope {
    Builtin,
    Global,
    Workspace,
}

impl SubagentScope {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Builtin => "builtin",
            Self::Global => "global",
            Self::Workspace => "workspace",
        }
    }
}

/// Declarative definition of an isolated read-only subagent role.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SubagentProfile {
    pub name: String,
    pub description: String,
    pub scope: SubagentScope,
    pub source_path: Option<String>,
    pub system_prompt: String,
    pub allowed_tools: Vec<String>,
    pub max_steps: usize,
    pub max_output_chars: usize,
    pub provider: Option<String>,
    pub model: Option<String>,
}

/// Configuration for isolated read-only subagent execution (used by direct callers & defaults).
#[derive(Debug, Clone)]
pub struct SubagentConfig {
    pub max_steps: usize,
    pub max_output_chars: usize,
    pub max_parallel_tools: usize,
    pub system_prompt: String,
}

impl Default for SubagentConfig {
    fn default() -> Self {
        Self {
            max_steps: DEFAULT_SUBAGENT_MAX_STEPS,
            max_output_chars: DEFAULT_SUBAGENT_MAX_OUTPUT_CHARS,
            max_parallel_tools: 4,
            system_prompt: builtin_general_profile().system_prompt,
        }
    }
}

/// Discovers built-in and custom Markdown subagent profiles (`.athena/agents/*.md`).
/// Precedence: workspace overrides global overrides built-in (case-insensitive by name).
#[derive(Debug, Clone, Default)]
pub struct SubagentRegistry {
    workspace_roots: Vec<PathBuf>,
    global_roots: Vec<PathBuf>,
}

impl SubagentRegistry {
    pub fn for_workspace(workspace_root: impl AsRef<Path>) -> Self {
        let workspace_roots = vec![workspace_root.as_ref().join(".athena").join("agents")];
        let global_dir = env::var_os("ATHENA_HOME")
            .filter(|v| !v.is_empty())
            .map(PathBuf::from)
            .or_else(|| env::var_os("HOME").map(|h| PathBuf::from(h).join(".athena")));
        let global_roots = global_dir
            .map(|d| vec![d.join("agents")])
            .unwrap_or_default();
        Self {
            workspace_roots,
            global_roots,
        }
    }

    pub fn with_roots(workspace_roots: Vec<PathBuf>, global_roots: Vec<PathBuf>) -> Self {
        Self {
            workspace_roots,
            global_roots,
        }
    }

    /// Lists all available profiles live from disk merged over built-ins.
    pub fn list(&self) -> Vec<SubagentProfile> {
        let mut by_key: BTreeMap<String, SubagentProfile> = BTreeMap::new();
        for profile in builtin_profiles() {
            by_key.insert(profile.name.to_ascii_lowercase(), profile);
        }
        for root in &self.global_roots {
            scan_agent_root(root, SubagentScope::Global, &mut by_key);
        }
        for root in &self.workspace_roots {
            scan_agent_root(root, SubagentScope::Workspace, &mut by_key);
        }
        by_key.into_values().collect()
    }

    /// Resolves a profile by name (defaults to `"general"` when `None` or blank).
    pub fn resolve(&self, name: Option<&str>) -> Result<SubagentProfile, String> {
        let requested = name
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .unwrap_or("general");
        let target = requested.to_ascii_lowercase();
        let profiles = self.list();
        if let Some(found) = profiles
            .iter()
            .find(|p| p.name.to_ascii_lowercase() == target)
        {
            return Ok(found.clone());
        }
        let available: Vec<&str> = profiles.iter().map(|p| p.name.as_str()).collect();
        Err(format!(
            "unknown subagent profile '{requested}'. Available profiles: {}",
            available.join(", ")
        ))
    }
}

fn builtin_profiles() -> Vec<SubagentProfile> {
    vec![
        builtin_explore_profile(),
        builtin_review_profile(),
        builtin_general_profile(),
    ]
}

fn builtin_explore_profile() -> SubagentProfile {
    SubagentProfile {
        name: "explore".to_string(),
        description: "Fast read-only codebase search, symbol tracing, and architecture mapping."
            .to_string(),
        scope: SubagentScope::Builtin,
        source_path: None,
        system_prompt: format!(
            concat!(
                "You are an isolated read-only Athena `explore` subagent. ",
                "Map relevant files, symbols, call paths, and data flows using parallel read-only calls.\n",
                "Structure your reply with concise sections:\n",
                "## Findings\n## Key Files\n## Gaps\n\n{footer}"
            ),
            footer = ANTI_ROT_FOOTER
        ),
        allowed_tools: READONLY_TOOL_ALLOWLIST
            .iter()
            .map(|s| (*s).to_string())
            .collect(),
        max_steps: DEFAULT_SUBAGENT_MAX_STEPS,
        max_output_chars: 12_000,
        provider: None,
        model: None,
    }
}

fn builtin_review_profile() -> SubagentProfile {
    SubagentProfile {
        name: "review".to_string(),
        description:
            "Read-only code review focused on bugs, edge cases, regressions, and security risks."
                .to_string(),
        scope: SubagentScope::Builtin,
        source_path: None,
        system_prompt: format!(
            concat!(
                "You are an isolated read-only Athena `review` subagent. ",
                "Audit target code critically for correctness bugs, edge cases, security issues, and maintainability risks. ",
                "Do not speculate without reading the relevant lines.\n",
                "Structure your reply with concise sections:\n",
                "## Summary\n## Issues (severity + path:line + fix direction)\n## Notes\n\n{footer}"
            ),
            footer = ANTI_ROT_FOOTER
        ),
        allowed_tools: DEFAULT_WORKSPACE_TOOLS
            .iter()
            .map(|s| (*s).to_string())
            .collect(),
        max_steps: DEFAULT_SUBAGENT_MAX_STEPS,
        max_output_chars: 14_000,
        provider: None,
        model: None,
    }
}

fn builtin_general_profile() -> SubagentProfile {
    SubagentProfile {
        name: "general".to_string(),
        description:
            "General isolated read-only research, multi-file analysis, and synthesis subagent."
                .to_string(),
        scope: SubagentScope::Builtin,
        source_path: None,
        system_prompt: format!(
            concat!(
                "You are an isolated read-only Athena subagent focused on codebase research, ",
                "multi-file analysis, and synthesis. You cannot modify files or execute shell commands.\n",
                "Structure your reply with concise sections:\n",
                "## Conclusion\n## Evidence\n## Caveats\n\n{footer}"
            ),
            footer = ANTI_ROT_FOOTER
        ),
        allowed_tools: READONLY_TOOL_ALLOWLIST
            .iter()
            .map(|s| (*s).to_string())
            .collect(),
        max_steps: DEFAULT_SUBAGENT_MAX_STEPS,
        max_output_chars: DEFAULT_SUBAGENT_MAX_OUTPUT_CHARS,
        provider: None,
        model: None,
    }
}

fn scan_agent_root(
    root: &Path,
    scope: SubagentScope,
    out: &mut BTreeMap<String, SubagentProfile>,
) {
    let Ok(rd) = fs::read_dir(root) else {
        return;
    };
    let mut paths: Vec<PathBuf> = rd
        .flatten()
        .map(|entry| entry.path())
        .filter(|p| p.extension().and_then(|e| e.to_str()) == Some("md"))
        .collect();
    paths.sort();

    for path in paths {
        let Ok(meta) = fs::symlink_metadata(&path) else {
            continue;
        };
        if meta.file_type().is_symlink() || !meta.is_file() {
            continue;
        }
        if let Some(profile) = load_agent_markdown(&path, scope) {
            out.insert(profile.name.to_ascii_lowercase(), profile);
        }
    }
}

fn load_agent_markdown(path: &Path, scope: SubagentScope) -> Option<SubagentProfile> {
    let file = fs::File::open(path).ok()?;
    let mut buf = Vec::new();
    file.take((MAX_CUSTOM_AGENT_BYTES as u64) + 1)
        .read_to_end(&mut buf)
        .ok()?;
    if buf.len() > MAX_CUSTOM_AGENT_BYTES {
        buf.truncate(MAX_CUSTOM_AGENT_BYTES);
    }
    let raw = String::from_utf8_lossy(&buf);
    let fallback_name = path.file_stem()?.to_str()?.trim();
    parse_agent_markdown(&raw, fallback_name, scope, Some(path.display().to_string()))
}

fn parse_agent_markdown(
    raw: &str,
    fallback_name: &str,
    scope: SubagentScope,
    source_path: Option<String>,
) -> Option<SubagentProfile> {
    let (frontmatter, body) = split_frontmatter(raw);
    let mut name = fallback_name.to_string();
    let mut description = String::new();
    let mut requested_tools: Option<Vec<String>> = None;
    let mut max_steps = DEFAULT_SUBAGENT_MAX_STEPS;
    let mut max_output_chars = DEFAULT_SUBAGENT_MAX_OUTPUT_CHARS;
    let mut provider = None;
    let mut model = None;

    if let Some(fm) = frontmatter {
        for line in fm.lines() {
            let trimmed = line.trim();
            if trimmed.is_empty() || trimmed.starts_with('#') {
                continue;
            }
            let Some((key, val_raw)) = trimmed.split_once(':') else {
                continue;
            };
            let key = key.trim().to_ascii_lowercase();
            let val = unquote_yaml(val_raw.trim());
            match key.as_str() {
                "name" if !val.is_empty() => name = val,
                "description" => description = val,
                "tools" | "allowed_tools" => {
                    requested_tools = Some(parse_tool_list(&val));
                }
                "max_steps" => {
                    if let Ok(n) = val.parse::<usize>() {
                        max_steps = n.clamp(1, MAX_SUBAGENT_STEPS);
                    }
                }
                "max_output_chars" => {
                    if let Ok(n) = val.parse::<usize>() {
                        max_output_chars = n.clamp(512, 64_000);
                    }
                }
                "provider" if !val.is_empty() => provider = Some(val),
                "model" if !val.is_empty() => model = Some(val),
                _ => {}
            }
        }
    }

    let clean_name = name.trim().to_string();
    if clean_name.is_empty() {
        return None;
    }

    // Strictly filter any declared tool list through READONLY_TOOL_ALLOWLIST so custom Markdown
    // agents can never escalate privileges into write/shell/MCP/recursive-subagent tools.
    let allowed_tools: Vec<String> = match requested_tools {
        Some(list) => {
            let filtered: Vec<String> = list
                .into_iter()
                .map(|t| t.trim().to_ascii_lowercase())
                .filter(|t| READONLY_TOOL_ALLOWLIST.contains(&t.as_str()))
                .collect();
            if filtered.is_empty() {
                READONLY_TOOL_ALLOWLIST
                    .iter()
                    .map(|s| (*s).to_string())
                    .collect()
            } else {
                dedup_preserve_order(filtered)
            }
        }
        None => READONLY_TOOL_ALLOWLIST
            .iter()
            .map(|s| (*s).to_string())
            .collect(),
    };

    let body_trimmed = body.trim();
    let system_prompt = if body_trimmed.is_empty() {
        builtin_general_profile().system_prompt
    } else {
        format!("{body_trimmed}\n\n{ANTI_ROT_FOOTER}")
    };
    if description.is_empty() {
        description = format!("Custom read-only subagent ({clean_name}).");
    }

    Some(SubagentProfile {
        name: clean_name,
        description,
        scope,
        source_path,
        system_prompt,
        allowed_tools,
        max_steps,
        max_output_chars,
        provider,
        model,
    })
}

fn split_frontmatter(raw: &str) -> (Option<&str>, &str) {
    let normalized = raw.strip_prefix('\u{feff}').unwrap_or(raw);
    let Some(after_open) = normalized
        .strip_prefix("---\n")
        .or_else(|| normalized.strip_prefix("---\r\n"))
    else {
        return (None, normalized);
    };
    if let Some(pos) = after_open.find("\n---\n") {
        (Some(&after_open[..pos]), &after_open[pos + 5..])
    } else if let Some(pos) = after_open.find("\n---\r\n") {
        (Some(&after_open[..pos]), &after_open[pos + 6..])
    } else if let Some(pos) = after_open.find("\n---") {
        let rest = &after_open[pos + 4..];
        if rest.trim().is_empty() {
            (Some(&after_open[..pos]), "")
        } else {
            (None, normalized)
        }
    } else {
        (None, normalized)
    }
}

fn unquote_yaml(raw: &str) -> String {
    if raw.len() >= 2
        && ((raw.starts_with('"') && raw.ends_with('"'))
            || (raw.starts_with('\'') && raw.ends_with('\'')))
    {
        raw[1..raw.len() - 1].to_string()
    } else {
        raw.to_string()
    }
}

fn parse_tool_list(raw: &str) -> Vec<String> {
    let inner = raw
        .trim()
        .strip_prefix('[')
        .and_then(|s| s.strip_suffix(']'))
        .unwrap_or(raw);
    inner
        .split(',')
        .map(|item| unquote_yaml(item.trim()))
        .filter(|s| !s.is_empty())
        .collect()
}

fn dedup_preserve_order(items: Vec<String>) -> Vec<String> {
    let mut out = Vec::new();
    for item in items {
        if !out.contains(&item) {
            out.push(item);
        }
    }
    out
}

/// Real-time progress snapshot emitted by a running subagent for UI observability only.
/// These snapshots are NEVER persisted into the parent agent's conversation history.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SubagentProgress {
    pub subagent_id: String,
    pub profile: String,
    pub phase: String,
    pub step: usize,
    pub detail: String,
}

/// Lightweight single-subscriber progress channel connecting parallel `spawn_subagent` worker
/// threads back to the active parent turn loop.
#[derive(Clone, Default)]
pub struct SubagentProgressHub {
    sender: Arc<Mutex<Option<Sender<SubagentProgress>>>>,
}

impl SubagentProgressHub {
    pub fn emit(&self, event: SubagentProgress) {
        if let Ok(guard) = self.sender.lock()
            && let Some(tx) = guard.as_ref()
        {
            let _ = tx.send(event);
        }
    }

    pub fn subscribe(&self) -> (Receiver<SubagentProgress>, SubagentProgressGuard) {
        let (tx, rx) = mpsc::channel();
        if let Ok(mut guard) = self.sender.lock() {
            *guard = Some(tx);
        }
        (
            rx,
            SubagentProgressGuard {
                sender: Arc::clone(&self.sender),
            },
        )
    }
}

pub struct SubagentProgressGuard {
    sender: Arc<Mutex<Option<Sender<SubagentProgress>>>>,
}

impl Drop for SubagentProgressGuard {
    fn drop(&mut self) {
        if let Ok(mut guard) = self.sender.lock() {
            *guard = None;
        }
    }
}

struct StoredSubagent {
    profile_name: String,
    history: Option<ConversationHistory>,
    busy: bool,
    last_used_seq: u64,
}

/// In-memory store keeping isolated subagent conversation histories resumable by `subagent_id`.
#[derive(Default)]
pub struct SubagentStore {
    next_id: u64,
    next_seq: u64,
    sessions: BTreeMap<String, StoredSubagent>,
}

pub type SharedSubagentStore = Arc<Mutex<SubagentStore>>;

impl SubagentStore {
    pub fn shared(self) -> SharedSubagentStore {
        Arc::new(Mutex::new(self))
    }

    pub fn session_count(&self) -> usize {
        self.sessions.len()
    }

    fn next_use_seq(&mut self) -> u64 {
        self.next_seq += 1;
        self.next_seq
    }

    fn evict_if_needed(&mut self) {
        while self.sessions.len() >= MAX_RETAINED_SUBAGENT_SESSIONS {
            let victim = self
                .sessions
                .iter()
                .filter(|(_, s)| !s.busy)
                .min_by_key(|(_, s)| s.last_used_seq)
                .map(|(k, _)| k.clone());
            let Some(id) = victim else {
                break;
            };
            self.sessions.remove(&id);
        }
    }

    pub fn create_and_checkout(&mut self, profile: &SubagentProfile) -> (String, ConversationHistory) {
        self.evict_if_needed();
        self.next_id += 1;
        let id = format!("sub_{}", self.next_id);
        let seq = self.next_use_seq();
        let history = ConversationHistory::in_memory(id.clone(), profile.system_prompt.clone());
        self.sessions.insert(
            id.clone(),
            StoredSubagent {
                profile_name: profile.name.clone(),
                history: None,
                busy: true,
                last_used_seq: seq,
            },
        );
        (id, history)
    }

    pub fn checkout(&mut self, resume_id: &str) -> Result<(String, String, ConversationHistory), String> {
        let key = resume_id.trim();
        let seq = self.next_use_seq();
        let entry = self
            .sessions
            .get_mut(key)
            .ok_or_else(|| format!("unknown subagent resume_id '{key}'"))?;
        if entry.busy {
            return Err(format!("subagent '{key}' is currently running"));
        }
        let history = entry
            .history
            .take()
            .ok_or_else(|| format!("subagent '{key}' history is unavailable"))?;
        entry.busy = true;
        entry.last_used_seq = seq;
        Ok((key.to_string(), entry.profile_name.clone(), history))
    }

    pub fn checkin(&mut self, id: &str, history: ConversationHistory) {
        let seq = self.next_use_seq();
        if let Some(entry) = self.sessions.get_mut(id) {
            entry.history = Some(history);
            entry.busy = false;
            entry.last_used_seq = seq;
        }
    }
}

/// Summary outcome returned from a completed read-only subagent run.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SubagentOutcome {
    pub subagent_id: String,
    pub profile: String,
    pub reply: String,
    pub steps: usize,
    pub stop_reason: StopReason,
    pub usage: TokenUsage,
}

struct SubagentCancelGate(Arc<AtomicBool>);

impl ApprovalGate for SubagentCancelGate {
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

/// Executes an isolated read-only child `Agent` with its own fresh conversation history.
#[allow(clippy::too_many_arguments)]
pub fn run_readonly_subagent(
    model: Box<dyn Model + Send>,
    task: &str,
    workspace: Workspace,
    memory_store: Option<MemoryStore>,
    skills: Option<SkillRegistry>,
    project_docs: Option<ProjectDocBundle>,
    cancel_flag: Arc<AtomicBool>,
    cfg: &SubagentConfig,
) -> Result<SubagentOutcome, AgentError> {
    let mut profile = builtin_general_profile();
    profile.system_prompt = cfg.system_prompt.clone();
    profile.max_steps = cfg.max_steps.clamp(1, MAX_SUBAGENT_STEPS);
    profile.max_output_chars = cfg.max_output_chars;

    let store = SubagentStore::default().shared();
    run_subagent_with_profile(
        model,
        task,
        &profile,
        None,
        workspace,
        memory_store,
        skills,
        project_docs,
        cancel_flag,
        cfg.max_parallel_tools,
        &store,
        None,
    )
}

/// Executes a profile-scoped, optionally resumable, progress-reporting read-only subagent.
#[allow(clippy::too_many_arguments)]
pub fn run_subagent_with_profile(
    model: Box<dyn Model + Send>,
    task: &str,
    profile: &SubagentProfile,
    resumed: Option<(String, ConversationHistory)>,
    workspace: Workspace,
    memory_store: Option<MemoryStore>,
    skills: Option<SkillRegistry>,
    project_docs: Option<ProjectDocBundle>,
    cancel_flag: Arc<AtomicBool>,
    max_parallel_tools: usize,
    store: &SharedSubagentStore,
    progress_hub: Option<&SubagentProgressHub>,
) -> Result<SubagentOutcome, AgentError> {
    let (subagent_id, history) = match resumed {
        Some((id, hist)) => (id, hist),
        None => {
            let Ok(mut guard) = store.lock() else {
                return Err(AgentError::InvalidConfig(
                    "subagent store lock poisoned".to_string(),
                ));
            };
            guard.create_and_checkout(profile)
        }
    };

    let tools = build_whitelisted_subagent_tools(profile, workspace, memory_store, skills);

    let agent_cfg = AgentConfig {
        system_prompt: profile.system_prompt.clone(),
        max_steps: profile.max_steps.clamp(1, MAX_SUBAGENT_STEPS),
        permission_mode: PermissionMode::Never,
        max_parallel_tools: max_parallel_tools.max(1),
        plan_mode: false,
    };

    let mut agent =
        Agent::with_history(model, tools, agent_cfg, history, None)
            .with_cancel_signal(Arc::clone(&cancel_flag));
    if let Some(docs) = project_docs {
        agent = agent.with_project_docs(docs);
    }

    if let Some(hub) = progress_hub {
        hub.emit(SubagentProgress {
            subagent_id: subagent_id.clone(),
            profile: profile.name.clone(),
            phase: "started".to_string(),
            step: 0,
            detail: compact_detail(task, 100),
        });
    }

    let mut gate = SubagentCancelGate(cancel_flag);
    let res = agent.prompt_with_gate(
        task,
        |ev| {
            let Some(hub) = progress_hub else {
                return;
            };
            match ev {
                AgentEvent::StepStart { step } => hub.emit(SubagentProgress {
                    subagent_id: subagent_id.clone(),
                    profile: profile.name.clone(),
                    phase: "step".to_string(),
                    step,
                    detail: format!("step {step}"),
                }),
                AgentEvent::ToolStart { step, call } => hub.emit(SubagentProgress {
                    subagent_id: subagent_id.clone(),
                    profile: profile.name.clone(),
                    phase: "tool_start".to_string(),
                    step,
                    detail: format!("{}({})", call.name, compact_detail(&call.args, 80)),
                }),
                AgentEvent::ToolEnd { step, result } => hub.emit(SubagentProgress {
                    subagent_id: subagent_id.clone(),
                    profile: profile.name.clone(),
                    phase: if result.is_error {
                        "tool_error".to_string()
                    } else {
                        "tool_done".to_string()
                    },
                    step,
                    detail: result.name,
                }),
                _ => {}
            }
        },
        &mut gate,
    );

    let updated_history = agent.into_history();
    if let Ok(mut guard) = store.lock() {
        guard.checkin(&subagent_id, updated_history);
    }

    match res {
        Ok(outcome) => {
            if let Some(hub) = progress_hub {
                hub.emit(SubagentProgress {
                    subagent_id: subagent_id.clone(),
                    profile: profile.name.clone(),
                    phase: "completed".to_string(),
                    step: outcome.steps,
                    detail: format!(
                        "in:{}/out:{} tokens",
                        outcome.usage.prompt_tokens, outcome.usage.completion_tokens
                    ),
                });
            }
            Ok(SubagentOutcome {
                subagent_id,
                profile: profile.name.clone(),
                reply: truncate_chars(&outcome.reply, profile.max_output_chars),
                steps: outcome.steps,
                stop_reason: outcome.stop_reason,
                usage: outcome.usage,
            })
        }
        Err(err) => {
            if let Some(hub) = progress_hub {
                hub.emit(SubagentProgress {
                    subagent_id: subagent_id.clone(),
                    profile: profile.name.clone(),
                    phase: "error".to_string(),
                    step: 0,
                    detail: compact_detail(&err.to_string(), 100),
                });
            }
            Err(err)
        }
    }
}

fn build_whitelisted_subagent_tools(
    profile: &SubagentProfile,
    workspace: Workspace,
    memory_store: Option<MemoryStore>,
    skills: Option<SkillRegistry>,
) -> ToolRegistry {
    let allows = |name: &str| {
        READONLY_TOOL_ALLOWLIST
            .iter()
            .any(|t| t.eq_ignore_ascii_case(name))
            && profile
                .allowed_tools
                .iter()
                .any(|t| t.eq_ignore_ascii_case(name))
    };

    let mut tools = ToolRegistry::new();
    let wants_any_ws = DEFAULT_WORKSPACE_TOOLS.iter().any(|n| allows(n));
    if wants_any_ws {
        let mut ws_tools = ToolRegistry::new();
        register_readonly_workspace_tools(&mut ws_tools, workspace);
        for name in DEFAULT_WORKSPACE_TOOLS {
            if allows(name) {
                ws_tools.move_tool_into(name, &mut tools);
            }
        }
    }
    if let Some(store) = memory_store {
        let mut mem_tools = ToolRegistry::new();
        register_memory_tools(&mut mem_tools, store);
        for name in ["memory_search", "memory_read"] {
            if allows(name) {
                mem_tools.move_tool_into(name, &mut tools);
            }
        }
    }
    if let Some(sk) = skills
        && allows("read_skill")
    {
        let mut sk_tools = ToolRegistry::new();
        register_skill_tool(&mut sk_tools, sk);
        sk_tools.move_tool_into("read_skill", &mut tools);
    }
    tools
}

/// Backwards-compatible registration helper using built-in profiles and an internal session store.
#[allow(clippy::too_many_arguments)]
pub fn register_subagent_tool(
    tools: &mut ToolRegistry,
    workspace: Workspace,
    model_factory: SubagentModelFactory,
    memory_store: Option<MemoryStore>,
    skills: Option<SkillRegistry>,
    project_docs: Option<ProjectDocBundle>,
    cancel_flag: Arc<AtomicBool>,
    default_cfg: SubagentConfig,
) {
    register_subagent_tool_with_options(
        tools,
        workspace,
        model_factory,
        memory_store,
        skills,
        project_docs,
        cancel_flag,
        default_cfg,
        SubagentRegistry::default(),
        SubagentStore::default().shared(),
        None,
    );
}

/// Full registration helper enabling custom `.athena/agents/*.md` profiles, resumable `resume_id`
/// sessions, and live out-of-context progress reporting.
#[allow(clippy::too_many_arguments)]
pub fn register_subagent_tool_with_options(
    tools: &mut ToolRegistry,
    workspace: Workspace,
    model_factory: SubagentModelFactory,
    memory_store: Option<MemoryStore>,
    skills: Option<SkillRegistry>,
    project_docs: Option<ProjectDocBundle>,
    cancel_flag: Arc<AtomicBool>,
    default_cfg: SubagentConfig,
    registry: SubagentRegistry,
    store: SharedSubagentStore,
    progress_hub: Option<SubagentProgressHub>,
) {
    tools.register(
        FnTool::new(
            "spawn_subagent",
            "Spawns or resumes an isolated read-only subagent with its own context window (prevents context rot). Profiles: explore, review, general, or custom .athena/agents/*.md. Pass resume_id to ask follow-up questions without polluting main history.",
            move |args| {
                let req = parse_subagent_args(args)?;

                let (resumed, mut profile) = if let Some(ref rid) = req.resume_id {
                    let (id, stored_profile, history) = {
                        let mut guard = store
                            .lock()
                            .map_err(|_| "subagent store lock poisoned".to_string())?;
                        guard.checkout(rid)?
                    };
                    let prof = registry
                        .resolve(req.profile.as_deref().or(Some(stored_profile.as_str())))
                        .unwrap_or_else(|_| builtin_general_profile());
                    (Some((id, history)), prof)
                } else {
                    let prof = registry.resolve(req.profile.as_deref())?;
                    (None, prof)
                };

                if let Some(steps) = req.max_steps {
                    profile.max_steps = steps.clamp(1, MAX_SUBAGENT_STEPS);
                }

                let prompt = match req.context {
                    Some(ctx) if !ctx.is_empty() => format!("{}\n\nContext:\n{ctx}", req.task),
                    _ => req.task,
                };

                let chosen_provider = req.provider.as_deref().or(profile.provider.as_deref());
                let chosen_model = req.model.as_deref().or(profile.model.as_deref());
                let model = match model_factory(chosen_provider, chosen_model) {
                    Ok(m) => m,
                    Err(err) => {
                        if let Some((id, history)) = resumed
                            && let Ok(mut guard) = store.lock()
                        {
                            guard.checkin(&id, history);
                        }
                        return Err(err);
                    }
                };

                match run_subagent_with_profile(
                    model,
                    &prompt,
                    &profile,
                    resumed,
                    workspace.clone(),
                    memory_store.clone(),
                    skills.clone(),
                    project_docs.clone(),
                    Arc::clone(&cancel_flag),
                    default_cfg.max_parallel_tools,
                    &store,
                    progress_hub.as_ref(),
                ) {
                    Ok(outcome) => {
                        let stop = match outcome.stop_reason {
                            StopReason::FinalAnswer => "final_answer",
                            StopReason::MaxStepsReached => "max_steps_reached",
                        };
                        let body = if outcome.reply.trim().is_empty() {
                            "(subagent produced an empty reply)".to_string()
                        } else {
                            outcome.reply
                        };
                        Ok(format!(
                            "{body}\n\n[subagent: id={}, profile={}, steps={}, stop={stop}, tokens=in:{}/out:{}]",
                            outcome.subagent_id,
                            outcome.profile,
                            outcome.steps,
                            outcome.usage.prompt_tokens,
                            outcome.usage.completion_tokens
                        ))
                    }
                    Err(AgentError::Interrupted) => Err("subagent interrupted".to_string()),
                    Err(err) => Err(err.to_string()),
                }
            },
        )
        .parallel_safe()
        .with_parameters(
            r#"{"type":"object","properties":{"task":{"type":"string","description":"Self-contained research, exploration, analysis, or review task for the read-only subagent"},"profile":{"type":"string","description":"Optional profile name: 'explore', 'review', 'general', or a custom profile from .athena/agents/*.md"},"resume_id":{"type":"string","description":"Optional subagent_id returned by an earlier call (e.g. 'sub_1') to continue its isolated conversation"},"context":{"type":"string","description":"Optional extra context or constraints to pass to the subagent"},"max_steps":{"type":"integer","description":"Optional step budget (1-24, default: 12)"},"provider":{"type":"string","description":"Optional provider override for the subagent"},"model":{"type":"string","description":"Optional model override for the subagent"}},"required":["task"]}"#,
        ),
    );
}

struct SubagentRequest {
    task: String,
    profile: Option<String>,
    resume_id: Option<String>,
    context: Option<String>,
    max_steps: Option<usize>,
    provider: Option<String>,
    model: Option<String>,
}

fn parse_subagent_args(args: &str) -> Result<SubagentRequest, String> {
    let trimmed = args.trim();
    if trimmed.is_empty() {
        return Err("missing required argument 'task'".to_string());
    }

    if let Ok(Value::Object(map)) = serde_json::from_str::<Value>(trimmed) {
        let task = map
            .get("task")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .ok_or_else(|| "missing required argument 'task'".to_string())?
            .to_string();
        let profile = map
            .get("profile")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(ToString::to_string);
        let resume_id = map
            .get("resume_id")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(ToString::to_string);
        let context = map
            .get("context")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(ToString::to_string);
        let max_steps = map
            .get("max_steps")
            .and_then(Value::as_u64)
            .map(|n| n as usize);
        let provider = map
            .get("provider")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(ToString::to_string);
        let model = map
            .get("model")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(ToString::to_string);

        return Ok(SubagentRequest {
            task,
            profile,
            resume_id,
            context,
            max_steps,
            provider,
            model,
        });
    }

    Ok(SubagentRequest {
        task: trimmed.to_string(),
        profile: None,
        resume_id: None,
        context: None,
        max_steps: None,
        provider: None,
        model: None,
    })
}

fn compact_detail(raw: &str, max_chars: usize) -> String {
    let one_line = raw.split_whitespace().collect::<Vec<_>>().join(" ");
    if one_line.chars().count() <= max_chars {
        one_line
    } else {
        let cut = one_line
            .char_indices()
            .nth(max_chars)
            .map(|(i, _)| i)
            .unwrap_or(one_line.len());
        format!("{}...", &one_line[..cut])
    }
}

fn truncate_chars(text: &str, max_chars: usize) -> String {
    if max_chars == 0 {
        return String::new();
    }
    if text.chars().count() <= max_chars {
        return text.to_string();
    }
    let cut = text
        .char_indices()
        .nth(max_chars)
        .map(|(i, _)| i)
        .unwrap_or(text.len());
    format!("{}\n\n[truncated to {max_chars} chars]", &text[..cut])
}

/// Summary outcome returned from a writable subagent executed inside an isolated Git worktree.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WorktreeWorkerOutcome {
    pub reply: String,
    pub worktree_path: String,
    pub diff_stat: String,
    pub diff_preview: String,
    pub steps: usize,
    pub stop_reason: StopReason,
    pub usage: TokenUsage,
    pub kept_worktree: bool,
}

fn run_git(cwd: &Path, args: &[&str]) -> Result<String, String> {
    let out = std::process::Command::new("git")
        .args(args)
        .current_dir(cwd)
        .output()
        .map_err(|e| format!("failed to run git {}: {e}", args.join(" ")))?;
    if !out.status.success() {
        let stderr = String::from_utf8_lossy(&out.stderr);
        return Err(format!("git {} failed: {}", args.join(" "), stderr.trim()));
    }
    Ok(String::from_utf8_lossy(&out.stdout).to_string())
}

/// Executes a writable worker subagent inside a detached temporary Git worktree so changes
/// never touch the main working tree until explicitly inspected and applied.
#[allow(clippy::too_many_arguments)]
pub fn run_worktree_worker(
    model: Box<dyn Model + Send>,
    task: &str,
    workspace: &Workspace,
    project_docs: Option<ProjectDocBundle>,
    cancel_flag: Arc<AtomicBool>,
    max_steps: usize,
    max_parallel_tools: usize,
    progress_hub: Option<&SubagentProgressHub>,
) -> Result<WorktreeWorkerOutcome, AgentError> {
    let repo_root_raw = run_git(&workspace.root, &["rev-parse", "--show-toplevel"])
        .map_err(|e| AgentError::InvalidConfig(format!("spawn_worker requires a git repository: {e}")))?;
    let repo_root = PathBuf::from(repo_root_raw.trim());

    let seq = NEXT_WORKTREE_SEQ.fetch_add(1, Ordering::Relaxed);
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    let wt_path = std::env::temp_dir().join(format!(
        "athena_wt_{}_{}_{}",
        std::process::id(),
        seq,
        nanos
    ));
    let wt_str = wt_path.display().to_string();
    let worker_id = format!("wt_{seq}");

    run_git(
        &repo_root,
        &["worktree", "add", "--detach", &wt_str, "HEAD"],
    )
    .map_err(|e| AgentError::InvalidConfig(format!("failed to create git worktree: {e}")))?;

    let wt_ws = Workspace::open(&worker_id, &wt_path).map_err(|e| {
        let _ = run_git(&repo_root, &["worktree", "remove", "--force", &wt_str]);
        AgentError::InvalidConfig(e)
    })?;
    let sb_policy = SandboxPolicy::for_workspace(&wt_ws.root).shared();
    let mut tools = ToolRegistry::new();
    register_workspace_tools_with_options(&mut tools, wt_ws.clone(), Some(sb_policy.clone()), None);
    register_sandbox_tools(&mut tools, sb_policy, Arc::clone(&cancel_flag));

    let agent_cfg = AgentConfig {
        system_prompt: concat!(
            "You are an isolated Athena writable `worker` subagent operating inside a detached Git worktree. ",
            "Make only the minimal changes required by the task and verify when practical. ",
            "Return a concise summary of what you changed and any remaining issues."
        )
        .to_string(),
        max_steps: max_steps.clamp(1, MAX_SUBAGENT_STEPS),
        permission_mode: PermissionMode::Never,
        max_parallel_tools: max_parallel_tools.max(1),
        plan_mode: false,
    };

    let mut agent = Agent::new(model, tools, agent_cfg)
        .with_workspace(wt_ws)
        .with_cancel_signal(Arc::clone(&cancel_flag));
    if let Some(docs) = project_docs {
        agent = agent.with_project_docs(docs);
    }

    if let Some(hub) = progress_hub {
        hub.emit(SubagentProgress {
            subagent_id: worker_id.clone(),
            profile: "worker".to_string(),
            phase: "started".to_string(),
            step: 0,
            detail: compact_detail(task, 100),
        });
    }

    let mut gate = SubagentCancelGate(cancel_flag);
    let res = agent.prompt_with_gate(
        task,
        |ev| {
            let Some(hub) = progress_hub else {
                return;
            };
            match ev {
                AgentEvent::ToolStart { step, call } => hub.emit(SubagentProgress {
                    subagent_id: worker_id.clone(),
                    profile: "worker".to_string(),
                    phase: "tool_start".to_string(),
                    step,
                    detail: format!("{}({})", call.name, compact_detail(&call.args, 80)),
                }),
                AgentEvent::ToolEnd { step, result } => hub.emit(SubagentProgress {
                    subagent_id: worker_id.clone(),
                    profile: "worker".to_string(),
                    phase: if result.is_error {
                        "tool_error".to_string()
                    } else {
                        "tool_done".to_string()
                    },
                    step,
                    detail: result.name,
                }),
                _ => {}
            }
        },
        &mut gate,
    );

    let status_out = run_git(&wt_path, &["status", "--short"]).unwrap_or_default();
    let has_changes = !status_out.trim().is_empty();
    let diff_stat = if has_changes {
        let mut s = run_git(&wt_path, &["diff", "--stat"]).unwrap_or_default();
        if !status_out.trim().is_empty() {
            if !s.trim().is_empty() {
                s.push('\n');
            }
            s.push_str(status_out.trim_end());
        }
        s.trim().to_string()
    } else {
        String::new()
    };
    let diff_preview = if has_changes {
        let raw_diff = run_git(&wt_path, &["diff"]).unwrap_or_default();
        truncate_chars(&raw_diff, 8_000)
    } else {
        String::new()
    };

    let kept_worktree = has_changes;
    if !kept_worktree {
        let _ = run_git(&repo_root, &["worktree", "remove", "--force", &wt_str]);
    }

    match res {
        Ok(outcome) => {
            if let Some(hub) = progress_hub {
                hub.emit(SubagentProgress {
                    subagent_id: worker_id,
                    profile: "worker".to_string(),
                    phase: "completed".to_string(),
                    step: outcome.steps,
                    detail: if kept_worktree {
                        format!("changes saved in {wt_str}")
                    } else {
                        "no changes (worktree cleaned)".to_string()
                    },
                });
            }
            Ok(WorktreeWorkerOutcome {
                reply: truncate_chars(&outcome.reply, DEFAULT_SUBAGENT_MAX_OUTPUT_CHARS),
                worktree_path: wt_str,
                diff_stat,
                diff_preview,
                steps: outcome.steps,
                stop_reason: outcome.stop_reason,
                usage: outcome.usage,
                kept_worktree,
            })
        }
        Err(err) => {
            if let Some(hub) = progress_hub {
                hub.emit(SubagentProgress {
                    subagent_id: worker_id,
                    profile: "worker".to_string(),
                    phase: "error".to_string(),
                    step: 0,
                    detail: compact_detail(&err.to_string(), 100),
                });
            }
            Err(err)
        }
    }
}

/// Registers the `spawn_worker` tool as `ToolRisk::Sensitive` so it automatically obeys
/// Plan Mode blocking and interactive user approval.
#[allow(clippy::too_many_arguments)]
pub fn register_worktree_worker_tool(
    tools: &mut ToolRegistry,
    workspace: Workspace,
    model_factory: SubagentModelFactory,
    project_docs: Option<ProjectDocBundle>,
    cancel_flag: Arc<AtomicBool>,
    default_max_steps: usize,
    max_parallel_tools: usize,
    progress_hub: Option<SubagentProgressHub>,
) {
    tools.register(
        FnTool::sensitive(
            "spawn_worker",
            "Runs an isolated writable worker subagent inside a detached temporary Git worktree so main working tree files remain untouched until inspected/applied. Requires approval and is blocked in Plan Mode.",
            move |args| {
                let req = parse_subagent_args(args)?;
                let steps = req.max_steps.unwrap_or(default_max_steps);
                let prompt = match req.context {
                    Some(ctx) if !ctx.is_empty() => format!("{}\n\nContext:\n{ctx}", req.task),
                    _ => req.task,
                };
                let model = model_factory(req.provider.as_deref(), req.model.as_deref())?;
                match run_worktree_worker(
                    model,
                    &prompt,
                    &workspace,
                    project_docs.clone(),
                    Arc::clone(&cancel_flag),
                    steps,
                    max_parallel_tools,
                    progress_hub.as_ref(),
                ) {
                    Ok(out) => {
                        let stop = match out.stop_reason {
                            StopReason::FinalAnswer => "final_answer",
                            StopReason::MaxStepsReached => "max_steps_reached",
                        };
                        let mut parts = vec![if out.reply.trim().is_empty() {
                            "(worker produced an empty reply)".to_string()
                        } else {
                            out.reply
                        }];
                        if out.kept_worktree {
                            parts.push(format!("Worktree: {}", out.worktree_path));
                            if !out.diff_stat.is_empty() {
                                parts.push(format!("Status/Stat:\n{}", out.diff_stat));
                            }
                            if !out.diff_preview.trim().is_empty() {
                                parts.push(format!("Diff:\n{}", out.diff_preview.trim_end()));
                            }
                        } else {
                            parts.push("Worktree: (no changes; cleaned up automatically)".to_string());
                        }
                        parts.push(format!(
                            "[worker: steps={}, stop={stop}, tokens=in:{}/out:{}]",
                            out.steps, out.usage.prompt_tokens, out.usage.completion_tokens
                        ));
                        Ok(parts.join("\n\n"))
                    }
                    Err(AgentError::Interrupted) => Err("worker interrupted".to_string()),
                    Err(err) => Err(err.to_string()),
                }
            },
        )
        .with_parameters(
            r#"{"type":"object","properties":{"task":{"type":"string","description":"Self-contained implementation task for the isolated Git worktree worker"},"context":{"type":"string","description":"Optional extra context or constraints"},"max_steps":{"type":"integer","description":"Optional step budget (1-24, default: 12)"},"provider":{"type":"string","description":"Optional provider override"},"model":{"type":"string","description":"Optional model override"}},"required":["task"]}"#,
        ),
    );
}
