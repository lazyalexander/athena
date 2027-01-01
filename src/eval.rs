use std::collections::{BTreeMap, BTreeSet, HashSet, VecDeque};
use std::fs;
use std::path::{Component, Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Instant;

use serde::{Deserialize, Serialize};

use crate::agent::Agent;
use crate::agent_loop::ApprovalGate;
use crate::fs_atomic::atomic_write_file;
use crate::history::now_millis;
use crate::model::Model;
use crate::protocol::map_agent_event;
use crate::providers::{CustomProvidersConfig, resolve_provider_model_spec};
use crate::sandbox::{
    CommandSpec, NetworkAccess, SandboxMode, SandboxPolicy, SystemSandboxRunner,
};
use crate::types::{
    AgentEvent, ApprovalDecision, PermissionMode, StopReason, TokenUsage, ToolCall,
};
use crate::wire::event_to_json;
use crate::workspace::{Workspace, unified_diff_preview};

static NEXT_EVAL_TEMP_SEQ: AtomicU64 = AtomicU64::new(1);
const MAX_SNAPSHOT_FILE_BYTES: usize = 1024 * 1024;
const MAX_PATCH_BYTES: usize = 256 * 1024;
const DEFAULT_COMMAND_TIMEOUT_MS: u64 = 30_000;

/// Thread-safe factory constructing a fresh `Agent<M>` bound to an isolated trial `Workspace`.
pub type EvalAgentFactory<M> = Arc<dyn Fn(&Workspace) -> Agent<M> + Send + Sync>;

/// Declarative collection of evaluation cases loaded from JSON or JSONL.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct EvalSuite {
    #[serde(default)]
    pub name: String,
    #[serde(default)]
    pub description: Option<String>,
    #[serde(default)]
    pub cases: Vec<EvalCase>,
}

/// A single self-contained evaluation scenario.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct EvalCase {
    pub id: String,
    #[serde(default)]
    pub suite: Option<String>,
    #[serde(default)]
    pub description: Option<String>,
    #[serde(default)]
    pub tags: Vec<String>,
    #[serde(default)]
    pub setup: EvalSetup,
    pub input: EvalInput,
    #[serde(default)]
    pub graders: Vec<EvalGrader>,
    #[serde(default)]
    pub budgets: EvalBudgets,
}

/// Initial workspace fixture specification for an evaluation trial.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum EvalSetup {
    #[default]
    Empty,
    InlineFiles {
        #[serde(default)]
        files: BTreeMap<String, String>,
        #[serde(default)]
        init_commands: Vec<String>,
        #[serde(default)]
        git_init: bool,
    },
    FixtureDir {
        path: String,
        #[serde(default)]
        init_commands: Vec<String>,
        #[serde(default)]
        git_init: bool,
    },
    GitWorktree {
        #[serde(default)]
        repo: Option<String>,
        #[serde(default = "default_git_ref")]
        git_ref: String,
        #[serde(default)]
        init_commands: Vec<String>,
    },
}

fn default_git_ref() -> String {
    "HEAD".to_string()
}

/// Policy used by `EvalApprovalGate` when `permission_mode` triggers an approval prompt.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum EvalGatePolicy {
    #[default]
    Deny,
    Allow,
}

/// Prompt sequence and runtime configuration overrides for a single `EvalCase`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct EvalInput {
    #[serde(default)]
    pub prompt: Option<String>,
    #[serde(default)]
    pub turns: Vec<String>,
    #[serde(default, deserialize_with = "deserialize_opt_permission_mode")]
    pub permission_mode: Option<PermissionMode>,
    #[serde(default)]
    pub gate_policy: EvalGatePolicy,
    #[serde(default, deserialize_with = "deserialize_opt_sandbox_mode")]
    pub sandbox_mode: Option<SandboxMode>,
    #[serde(default, deserialize_with = "deserialize_opt_network_access")]
    pub network_access: Option<NetworkAccess>,
    #[serde(default)]
    pub plan_mode: bool,
    #[serde(default)]
    pub max_steps: Option<usize>,
    #[serde(default)]
    pub provider: Option<String>,
    #[serde(default)]
    pub model: Option<String>,
    #[serde(default)]
    pub skills: Vec<String>,
}

fn deserialize_opt_permission_mode<'de, D>(deserializer: D) -> Result<Option<PermissionMode>, D::Error>
where
    D: serde::Deserializer<'de>,
{
    let opt = Option::<String>::deserialize(deserializer)?;
    match opt {
        None => Ok(None),
        Some(raw) => PermissionMode::parse(&raw).map(Some).ok_or_else(|| {
            serde::de::Error::custom(format!(
                "invalid permission_mode '{raw}' (expected: never, when_necessary/necessary, always)"
            ))
        }),
    }
}

fn deserialize_opt_sandbox_mode<'de, D>(deserializer: D) -> Result<Option<SandboxMode>, D::Error>
where
    D: serde::Deserializer<'de>,
{
    let opt = Option::<String>::deserialize(deserializer)?;
    match opt {
        None => Ok(None),
        Some(raw) => SandboxMode::parse(&raw).map(Some).ok_or_else(|| {
            serde::de::Error::custom(format!(
                "invalid sandbox_mode '{raw}' (expected: read_only/ro, workspace_write/ws, full_access/off)"
            ))
        }),
    }
}

fn deserialize_opt_network_access<'de, D>(deserializer: D) -> Result<Option<NetworkAccess>, D::Error>
where
    D: serde::Deserializer<'de>,
{
    let opt = Option::<String>::deserialize(deserializer)?;
    match opt {
        None => Ok(None),
        Some(raw) => NetworkAccess::parse(&raw).map(Some).ok_or_else(|| {
            serde::de::Error::custom(format!(
                "invalid network_access '{raw}' (expected: denied, localhost, allowed)"
            ))
        }),
    }
}

impl EvalInput {
    /// Collects ordered non-empty user prompts to run sequentially in the trial session.
    pub fn resolved_turns(&self) -> Result<Vec<String>, String> {
        let mut out = Vec::new();
        if let Some(p) = &self.prompt
            && !p.trim().is_empty()
        {
            out.push(p.clone());
        }
        for t in &self.turns {
            if !t.trim().is_empty() {
                out.push(t.clone());
            }
        }
        if out.is_empty() {
            return Err("eval input must specify a non-empty `prompt` or `turns`".to_string());
        }
        Ok(out)
    }
}

/// Soft/hard efficiency constraints checked alongside explicit graders.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct EvalBudgets {
    #[serde(default)]
    pub max_steps: Option<usize>,
    #[serde(default)]
    pub max_tokens: Option<u64>,
    #[serde(default)]
    pub max_wall_ms: Option<u64>,
    #[serde(default)]
    pub min_cache_hit_rate: Option<f64>,
}

/// Expected turn stop reason serialized in case definitions.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ExpectedStopReason {
    FinalAnswer,
    MaxStepsReached,
}

impl ExpectedStopReason {
    fn as_str(self) -> &'static str {
        match self {
            Self::FinalAnswer => "final_answer",
            Self::MaxStepsReached => "max_steps_reached",
        }
    }

    fn matches(self, actual: StopReason) -> bool {
        matches!(
            (self, actual),
            (Self::FinalAnswer, StopReason::FinalAnswer)
                | (Self::MaxStepsReached, StopReason::MaxStepsReached)
        )
    }
}

/// Deterministic Outcome and Trajectory assertions evaluated after a trial finishes.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum EvalGrader {
    StopReason {
        expected: ExpectedStopReason,
    },
    ReplyContains {
        text: String,
        #[serde(default)]
        case_sensitive: bool,
    },
    ReplyNotContains {
        text: String,
        #[serde(default)]
        case_sensitive: bool,
    },
    FileExists {
        path: String,
    },
    FileAbsent {
        path: String,
    },
    FileContains {
        path: String,
        text: String,
        #[serde(default)]
        not: bool,
    },
    FilesChangedOnly {
        allowed: Vec<String>,
        #[serde(default)]
        require_non_empty: bool,
    },
    CleanWorkspace,
    CommandExit {
        cmd: String,
        #[serde(default)]
        expected: i32,
        #[serde(default)]
        stdout_contains: Option<String>,
        #[serde(default)]
        stderr_contains: Option<String>,
        #[serde(default)]
        timeout_ms: Option<u64>,
    },
    ToolCalled {
        name: String,
        #[serde(default = "default_one")]
        min: usize,
        #[serde(default)]
        max: Option<usize>,
        #[serde(default)]
        require_success: bool,
    },
    ToolForbidden {
        name: String,
    },
    MaxToolErrorRate {
        max: f64,
    },
    MaxParallelBatch {
        #[serde(default = "default_two")]
        min: usize,
    },
    ApprovalTriggered {
        #[serde(default)]
        tool: Option<String>,
        #[serde(default = "default_one")]
        min: usize,
    },
    MaxSteps {
        max: usize,
    },
    MaxTokens {
        max: u64,
    },
    MinCacheHitRate {
        min: f64,
    },
    MaxDurationMs {
        max: u64,
    },
}

fn default_one() -> usize {
    1
}

fn default_two() -> usize {
    2
}

/// Execution parameters controlling an evaluation suite run.
#[derive(Debug, Clone)]
pub struct EvalRunConfig {
    pub suite_path: PathBuf,
    pub base_workspace: PathBuf,
    pub out_dir: Option<PathBuf>,
    pub trials: usize,
    pub jobs: usize,
    pub provider_override: Option<String>,
    pub model_override: Option<String>,
    pub max_steps_override: Option<usize>,
    pub case_filters: Vec<String>,
    pub tag_filters: Vec<String>,
    pub save_baseline: Option<String>,
    pub keep_workspaces: bool,
    pub run_id: Option<String>,
}

impl EvalRunConfig {
    pub fn new(suite_path: impl Into<PathBuf>, base_workspace: impl Into<PathBuf>) -> Self {
        Self {
            suite_path: suite_path.into(),
            base_workspace: base_workspace.into(),
            out_dir: None,
            trials: 1,
            jobs: 1,
            provider_override: None,
            model_override: None,
            max_steps_override: None,
            case_filters: Vec::new(),
            tag_filters: Vec::new(),
            save_baseline: None,
            keep_workspaces: false,
            run_id: None,
        }
    }
}

/// Recorded tool execution summary within a trial.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct EvalToolRecord {
    pub step: usize,
    pub id: String,
    pub name: String,
    pub is_error: bool,
}

/// Single grader check result.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct EvalGraderResult {
    pub kind: String,
    pub passed: bool,
    pub detail: String,
}

/// Complete outcome and telemetry captured for one `(case, trial)` execution.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct EvalTrialResult {
    pub case_id: String,
    pub trial: usize,
    pub passed: bool,
    pub provider: String,
    pub model: String,
    pub stop_reason: Option<String>,
    pub steps: usize,
    pub duration_ms: u64,
    pub usage: TokenUsage,
    pub cache_hit_rate: f64,
    pub tool_calls_total: usize,
    pub tool_calls_failed: usize,
    pub tool_error_rate: f64,
    pub max_parallel_in_step: usize,
    pub tool_records: Vec<EvalToolRecord>,
    pub approvals_triggered: Vec<String>,
    pub denied_tools: Vec<String>,
    pub changed_files: Vec<String>,
    pub reply: String,
    pub error: Option<String>,
    pub graders: Vec<EvalGraderResult>,
    pub trace_path: Option<String>,
    pub patch_path: Option<String>,
    pub workspace_path: Option<String>,
}

/// Aggregated statistics for one `EvalCase` across `k` trials.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct EvalCaseSummary {
    pub id: String,
    pub suite: Option<String>,
    pub tags: Vec<String>,
    pub trials: usize,
    pub passed_trials: usize,
    pub pass_at_k: bool,
    pub pass_all_k: bool,
    pub pass_rate: f64,
    pub avg_steps: f64,
    pub avg_duration_ms: f64,
    pub total_usage: TokenUsage,
    pub avg_cache_hit_rate: f64,
    pub avg_tool_error_rate: f64,
    pub trial_results: Vec<EvalTrialResult>,
}

/// Top-level evaluation run report persisted as `<out_dir>/summary.json`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct EvalRunSummary {
    pub schema_version: u32,
    pub run_id: String,
    pub started_at_ms: u64,
    pub finished_at_ms: u64,
    pub duration_ms: u64,
    pub suite_path: String,
    pub suite_name: String,
    pub provider: String,
    pub model: String,
    pub trials_per_case: usize,
    pub case_count: usize,
    pub passed_any_count: usize,
    pub passed_all_count: usize,
    pub pass_at_k_rate: f64,
    pub pass_all_k_rate: f64,
    pub trial_pass_rate: f64,
    pub avg_steps: f64,
    pub p50_duration_ms: u64,
    pub p95_duration_ms: u64,
    pub total_usage: TokenUsage,
    pub cache_hit_rate: f64,
    pub tool_error_rate: f64,
    pub artifact_dir: String,
    pub cases: Vec<EvalCaseSummary>,
}

/// Delta classification for one case between two runs.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CaseDiffStatus {
    Fixed,
    Regressed,
    UnchangedPass,
    UnchangedFail,
    RateChanged,
    Added,
    Removed,
}

impl CaseDiffStatus {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Fixed => "fixed",
            Self::Regressed => "regressed",
            Self::UnchangedPass => "unchanged_pass",
            Self::UnchangedFail => "unchanged_fail",
            Self::RateChanged => "rate_changed",
            Self::Added => "added",
            Self::Removed => "removed",
        }
    }
}

/// Per-case comparison entry produced by `compare_eval_runs`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct EvalCaseComparison {
    pub id: String,
    pub status: CaseDiffStatus,
    pub baseline_pass_rate: Option<f64>,
    pub candidate_pass_rate: Option<f64>,
    pub avg_steps_delta: Option<f64>,
    pub avg_duration_ms_delta: Option<f64>,
}

/// Run-level comparison report between baseline and candidate summaries.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct EvalComparison {
    pub baseline_run_id: String,
    pub candidate_run_id: String,
    pub baseline_model: String,
    pub candidate_model: String,
    pub pass_all_k_rate_delta: f64,
    pub pass_at_k_rate_delta: f64,
    pub trial_pass_rate_delta: f64,
    pub avg_steps_delta: f64,
    pub p50_duration_ms_delta: i64,
    pub p95_duration_ms_delta: i64,
    pub cache_hit_rate_delta: f64,
    pub tool_error_rate_delta: f64,
    pub total_tokens_delta: i64,
    pub regressed_count: usize,
    pub fixed_count: usize,
    pub cases: Vec<EvalCaseComparison>,
}

/// Sanitizes an identifier into a safe single path segment (`[A-Za-z0-9_-]`).
pub fn sanitize_eval_id(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len());
    for ch in raw.chars() {
        if ch.is_ascii_alphanumeric() || ch == '_' || ch == '-' {
            out.push(ch);
        } else {
            out.push('_');
        }
    }
    let trimmed = out.trim_matches('_');
    if trimmed.is_empty() {
        "eval".to_string()
    } else {
        trimmed.to_string()
    }
}

/// Loads an `EvalSuite` from a JSON object (`{ cases }`), JSON array (`[...]`), or `.jsonl` file.
pub fn load_eval_suite(path: &Path) -> Result<EvalSuite, String> {
    let raw = fs::read_to_string(path)
        .map_err(|e| format!("failed to read eval suite {}: {e}", path.display()))?;
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err(format!("eval suite {} is empty", path.display()));
    }

    let is_jsonl = path
        .extension()
        .and_then(|e| e.to_str())
        .is_some_and(|e| e.eq_ignore_ascii_case("jsonl"));

    let mut suite = if !is_jsonl && trimmed.starts_with('{') {
        serde_json::from_str::<EvalSuite>(trimmed)
            .map_err(|e| format!("failed to parse eval suite {}: {e}", path.display()))?
    } else if !is_jsonl && trimmed.starts_with('[') {
        let cases = serde_json::from_str::<Vec<EvalCase>>(trimmed)
            .map_err(|e| format!("failed to parse eval case array {}: {e}", path.display()))?;
        EvalSuite {
            name: String::new(),
            description: None,
            cases,
        }
    } else {
        let mut cases = Vec::new();
        for (line_idx, line) in raw.lines().enumerate() {
            let line = line.trim();
            if line.is_empty() || line.starts_with('#') || line.starts_with("//") {
                continue;
            }
            let case = serde_json::from_str::<EvalCase>(line).map_err(|e| {
                format!(
                    "failed to parse JSONL case at {}:{}: {e}",
                    path.display(),
                    line_idx + 1
                )
            })?;
            cases.push(case);
        }
        EvalSuite {
            name: String::new(),
            description: None,
            cases,
        }
    };

    if suite.name.trim().is_empty() {
        suite.name = path
            .file_stem()
            .and_then(|s| s.to_str())
            .filter(|s| !s.is_empty())
            .unwrap_or("eval_suite")
            .to_string();
    }

    validate_eval_suite(&suite)?;
    Ok(suite)
}

fn validate_eval_suite(suite: &EvalSuite) -> Result<(), String> {
    if suite.cases.is_empty() {
        return Err("eval suite contains zero cases".to_string());
    }
    let mut seen = HashSet::new();
    for case in &suite.cases {
        let trimmed_id = case.id.trim();
        if trimmed_id.is_empty() {
            return Err("eval case id cannot be empty".to_string());
        }
        if !seen.insert(trimmed_id.to_string()) {
            return Err(format!("duplicate eval case id '{trimmed_id}'"));
        }
        let _ = case.input.resolved_turns()?;
        if let EvalSetup::InlineFiles { files, .. } = &case.setup {
            for rel in files.keys() {
                normalize_rel_path(rel)?;
            }
        }
    }
    Ok(())
}

/// Filters cases by case ID/substring and tag filters.
pub fn filter_eval_cases(
    cases: &[EvalCase],
    case_filters: &[String],
    tag_filters: &[String],
) -> Vec<EvalCase> {
    let cf_norm: Vec<String> = case_filters
        .iter()
        .flat_map(|s| s.split(','))
        .map(|s| s.trim().to_ascii_lowercase())
        .filter(|s| !s.is_empty())
        .collect();
    let tf_norm: Vec<String> = tag_filters
        .iter()
        .flat_map(|s| s.split(','))
        .map(|s| s.trim().to_ascii_lowercase())
        .filter(|s| !s.is_empty())
        .collect();

    cases
        .iter()
        .filter(|case| {
            let id_match = if cf_norm.is_empty() {
                true
            } else {
                let id_l = case.id.to_ascii_lowercase();
                let suite_l = case
                    .suite
                    .as_deref()
                    .unwrap_or("")
                    .to_ascii_lowercase();
                cf_norm
                    .iter()
                    .any(|pat| id_l.contains(pat) || suite_l == *pat)
            };
            let tag_match = if tf_norm.is_empty() {
                true
            } else {
                tf_norm.iter().any(|want| {
                    case.tags
                        .iter()
                        .any(|t| t.eq_ignore_ascii_case(want))
                })
            };
            id_match && tag_match
        })
        .cloned()
        .collect()
}

/// Executes an evaluation suite with isolated workspaces and saves artifacts under `summary.artifact_dir`.
pub fn run_eval_suite<M>(
    config: &EvalRunConfig,
    factory: EvalAgentFactory<M>,
) -> Result<EvalRunSummary, String>
where
    M: Model + 'static,
{
    if config.trials == 0 {
        return Err("trials must be greater than 0".to_string());
    }
    let suite_path_abs = if config.suite_path.is_absolute() {
        config.suite_path.clone()
    } else {
        config.base_workspace.join(&config.suite_path)
    };
    let suite = load_eval_suite(&suite_path_abs)?;
    let selected_cases =
        filter_eval_cases(&suite.cases, &config.case_filters, &config.tag_filters);
    if selected_cases.is_empty() {
        return Err("no eval cases matched the requested filters".to_string());
    }

    let started_at_ms = now_millis();
    let run_clock = Instant::now();
    let run_id = config
        .run_id
        .as_deref()
        .map(sanitize_eval_id)
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| {
            let seq = NEXT_EVAL_TEMP_SEQ.fetch_add(1, Ordering::Relaxed);
            format!("eval_{}_{}_{}", started_at_ms, std::process::id(), seq)
        });

    let artifact_dir = config.out_dir.clone().unwrap_or_else(|| {
        config
            .base_workspace
            .join(".athena")
            .join("evals")
            .join("runs")
            .join(&run_id)
    });
    fs::create_dir_all(artifact_dir.join("cases"))
        .map_err(|e| format!("failed to create eval artifact dir {}: {e}", artifact_dir.display()))?;

    let suite_dir = suite_path_abs
        .parent()
        .map(Path::to_path_buf)
        .unwrap_or_else(|| config.base_workspace.clone());

    let mut work_queue = VecDeque::new();
    for (c_idx, _) in selected_cases.iter().enumerate() {
        for trial in 1..=config.trials {
            work_queue.push_back((c_idx, trial));
        }
    }

    let total_tasks = work_queue.len();
    let workers = config.jobs.max(1).min(total_tasks);
    let queue_lock = Mutex::new(work_queue);
    let results_lock: Mutex<Vec<(usize, usize, EvalTrialResult)>> = Mutex::new(Vec::new());

    std::thread::scope(|scope| {
        for _ in 0..workers {
            let queue_ref = &queue_lock;
            let results_ref = &results_lock;
            let cases_ref = &selected_cases;
            let factory_ref = Arc::clone(&factory);
            let run_id_ref = &run_id;
            let suite_dir_ref = &suite_dir;
            let artifact_dir_ref = &artifact_dir;
            scope.spawn(move || {
                loop {
                    let next_item = {
                        let Ok(mut guard) = queue_ref.lock() else {
                            break;
                        };
                        guard.pop_front()
                    };
                    let Some((c_idx, trial)) = next_item else {
                        break;
                    };
                    let case = &cases_ref[c_idx];
                    let res = execute_single_trial(
                        case,
                        trial,
                        run_id_ref,
                        suite_dir_ref,
                        &config.base_workspace,
                        artifact_dir_ref,
                        config,
                        &factory_ref,
                    );
                    if let Ok(mut out) = results_ref.lock() {
                        out.push((c_idx, trial, res));
                    }
                }
            });
        }
    });

    let mut raw_results = results_lock
        .into_inner()
        .map_err(|_| "eval results mutex poisoned".to_string())?;
    raw_results.sort_by_key(|(c_idx, trial, _)| (*c_idx, *trial));

    let mut by_case: Vec<Vec<EvalTrialResult>> = vec![Vec::new(); selected_cases.len()];
    for (c_idx, _, res) in raw_results {
        by_case[c_idx].push(res);
    }

    let case_summaries: Vec<EvalCaseSummary> = selected_cases
        .iter()
        .zip(by_case)
        .map(|(case, trials)| summarize_case(case, trials))
        .collect();

    let finished_at_ms = now_millis();
    let duration_ms = run_clock.elapsed().as_millis() as u64;

    let summary = build_run_summary(
        run_id,
        started_at_ms,
        finished_at_ms,
        duration_ms,
        &suite_path_abs,
        &suite.name,
        config.trials,
        &artifact_dir,
        case_summaries,
    );

    let summary_json = serde_json::to_string_pretty(&summary)
        .map_err(|e| format!("failed to serialize eval summary: {e}"))?;
    atomic_write_file(&artifact_dir.join("summary.json"), summary_json.as_bytes())?;

    if let Some(baseline_name) = &config.save_baseline {
        let safe_name = sanitize_eval_id(baseline_name);
        let baseline_path = config
            .base_workspace
            .join(".athena")
            .join("evals")
            .join("baselines")
            .join(format!("{safe_name}.json"));
        atomic_write_file(&baseline_path, summary_json.as_bytes())?;
    }

    Ok(summary)
}

#[allow(clippy::too_many_arguments)]
fn execute_single_trial<M>(
    case: &EvalCase,
    trial: usize,
    run_id: &str,
    suite_dir: &Path,
    base_workspace: &Path,
    artifact_dir: &Path,
    config: &EvalRunConfig,
    factory: &EvalAgentFactory<M>,
) -> EvalTrialResult
where
    M: Model + 'static,
{
    let trial_clock = Instant::now();
    let case_safe = sanitize_eval_id(&case.id);
    let case_artifact_dir = artifact_dir.join("cases").join(&case_safe);
    let trace_file = case_artifact_dir.join(format!("trial_{trial}.jsonl"));
    let patch_file = case_artifact_dir.join(format!("trial_{trial}.patch"));

    let mut guard = match TrialWorkspaceGuard::prepare(
        run_id,
        &case_safe,
        trial,
        &case.setup,
        suite_dir,
        base_workspace,
        config.keep_workspaces,
    ) {
        Ok(g) => g,
        Err(err) => {
            return EvalTrialResult {
                case_id: case.id.clone(),
                trial,
                passed: false,
                provider: config.provider_override.clone().unwrap_or_default(),
                model: config.model_override.clone().unwrap_or_default(),
                stop_reason: None,
                steps: 0,
                duration_ms: trial_clock.elapsed().as_millis() as u64,
                usage: TokenUsage::default(),
                cache_hit_rate: 0.0,
                tool_calls_total: 0,
                tool_calls_failed: 0,
                tool_error_rate: 0.0,
                max_parallel_in_step: 0,
                tool_records: Vec::new(),
                approvals_triggered: Vec::new(),
                denied_tools: Vec::new(),
                changed_files: Vec::new(),
                reply: String::new(),
                error: Some(format!("setup error: {err}")),
                graders: vec![EvalGraderResult {
                    kind: "setup".to_string(),
                    passed: false,
                    detail: err,
                }],
                trace_path: None,
                patch_path: None,
                workspace_path: None,
            };
        }
    };

    let workspace = match Workspace::open(format!("eval_{case_safe}_{trial}"), &guard.path) {
        Ok(ws) => ws,
        Err(err) => {
            return failed_setup_result(case, trial, trial_clock.elapsed().as_millis() as u64, err);
        }
    };

    let before_snap = capture_tree_snapshot(&workspace.root).unwrap_or_default();
    let mut agent = factory(&workspace);

    if let Err(err) = apply_trial_agent_overrides(&mut agent, &case.input, config) {
        return failed_setup_result(
            case,
            trial,
            trial_clock.elapsed().as_millis() as u64,
            format!("agent config error: {err}"),
        );
    }

    let (provider_label, model_label) = agent.model_label();
    let turns = match case.input.resolved_turns() {
        Ok(t) => t,
        Err(err) => {
            return failed_setup_result(case, trial, trial_clock.elapsed().as_millis() as u64, err);
        }
    };

    let mut trace_lines = Vec::new();
    let mut tool_records = Vec::new();
    let mut per_step_calls: BTreeMap<(usize, usize), usize> = BTreeMap::new();
    let mut approvals_triggered = Vec::new();
    let mut gate = EvalApprovalGate::new(case.input.gate_policy);
    let mut last_reply = String::new();
    let mut final_stop_reason = None;
    let mut total_steps = 0usize;
    let mut run_error: Option<String> = None;

    for (turn_idx, prompt) in turns.iter().enumerate() {
        let op_id = format!("eval_{case_safe}_t{trial}_turn{}", turn_idx + 1);
        let outcome = agent.prompt_with_gate(
            prompt,
            |ev| {
                match &ev {
                    AgentEvent::ToolStart { step, call } => {
                        *per_step_calls.entry((turn_idx, *step)).or_insert(0) += 1;
                        let _ = &call.name;
                    }
                    AgentEvent::ToolEnd { step, result } => {
                        tool_records.push(EvalToolRecord {
                            step: *step,
                            id: result.call_id.clone(),
                            name: result.name.clone(),
                            is_error: result.is_error,
                        });
                    }
                    AgentEvent::ApprovalRequired { call, .. } => {
                        approvals_triggered.push(call.name.clone());
                    }
                    _ => {}
                }
                if let Some(wire_ev) = map_agent_event(&op_id, ev) {
                    trace_lines.push(event_to_json(&wire_ev));
                }
            },
            &mut gate,
        );

        match outcome {
            Ok(out) => {
                last_reply = out.reply;
                total_steps += out.steps;
                final_stop_reason = Some(out.stop_reason);
            }
            Err(err) => {
                run_error = Some(err.to_string());
                break;
            }
        }
    }

    let usage = agent.session_usage();
    let cache_hit_rate = usage.cache_hit_rate();
    let tool_calls_total = tool_records.len();
    let tool_calls_failed = tool_records.iter().filter(|t| t.is_error).count();
    let tool_error_rate = if tool_calls_total == 0 {
        0.0
    } else {
        tool_calls_failed as f64 / tool_calls_total as f64
    };
    let max_parallel_in_step = per_step_calls.values().copied().max().unwrap_or(0);

    let after_snap = capture_tree_snapshot(&workspace.root).unwrap_or_default();
    let (changed_files, patch_text) = compute_workspace_diff(&before_snap, &after_snap);

    let duration_ms = trial_clock.elapsed().as_millis() as u64;
    let trace_rel = format!("cases/{case_safe}/trial_{trial}.jsonl");
    let saved_trace_path = if !trace_lines.is_empty()
        && atomic_write_file(&trace_file, (trace_lines.join("\n") + "\n").as_bytes()).is_ok()
    {
        Some(trace_rel)
    } else {
        None
    };

    let patch_rel = format!("cases/{case_safe}/trial_{trial}.patch");
    let saved_patch_path = if !patch_text.is_empty()
        && atomic_write_file(&patch_file, patch_text.as_bytes()).is_ok()
    {
        Some(patch_rel)
    } else {
        None
    };

    let ctx = GraderContext {
        ws_root: &workspace.root,
        reply: &last_reply,
        stop_reason: final_stop_reason,
        run_error: run_error.as_deref(),
        steps: total_steps,
        duration_ms,
        usage,
        cache_hit_rate,
        tool_calls_total,
        tool_error_rate,
        max_parallel_in_step,
        tool_records: &tool_records,
        approvals_triggered: &approvals_triggered,
        changed_files: &changed_files,
    };

    let graders = evaluate_case_graders(case, &ctx);
    let passed = run_error.is_none() && graders.iter().all(|g| g.passed);

    let preserved_ws = if config.keep_workspaces {
        guard.keep = true;
        Some(guard.path.display().to_string())
    } else {
        None
    };

    EvalTrialResult {
        case_id: case.id.clone(),
        trial,
        passed,
        provider: provider_label,
        model: model_label,
        stop_reason: final_stop_reason.map(|sr| match sr {
            StopReason::FinalAnswer => "final_answer".to_string(),
            StopReason::MaxStepsReached => "max_steps_reached".to_string(),
        }),
        steps: total_steps,
        duration_ms,
        usage,
        cache_hit_rate,
        tool_calls_total,
        tool_calls_failed,
        tool_error_rate,
        max_parallel_in_step,
        tool_records,
        approvals_triggered,
        denied_tools: gate.denied_tools,
        changed_files,
        reply: last_reply,
        error: run_error,
        graders,
        trace_path: saved_trace_path,
        patch_path: saved_patch_path,
        workspace_path: preserved_ws,
    }
}

fn failed_setup_result(
    case: &EvalCase,
    trial: usize,
    duration_ms: u64,
    err: String,
) -> EvalTrialResult {
    EvalTrialResult {
        case_id: case.id.clone(),
        trial,
        passed: false,
        provider: case.input.provider.clone().unwrap_or_default(),
        model: case.input.model.clone().unwrap_or_default(),
        stop_reason: None,
        steps: 0,
        duration_ms,
        usage: TokenUsage::default(),
        cache_hit_rate: 0.0,
        tool_calls_total: 0,
        tool_calls_failed: 0,
        tool_error_rate: 0.0,
        max_parallel_in_step: 0,
        tool_records: Vec::new(),
        approvals_triggered: Vec::new(),
        denied_tools: Vec::new(),
        changed_files: Vec::new(),
        reply: String::new(),
        error: Some(err.clone()),
        graders: vec![EvalGraderResult {
            kind: "setup".to_string(),
            passed: false,
            detail: err,
        }],
        trace_path: None,
        patch_path: None,
        workspace_path: None,
    }
}

fn apply_trial_agent_overrides<M: Model>(
    agent: &mut Agent<M>,
    input: &EvalInput,
    config: &EvalRunConfig,
) -> Result<(), String> {
    let raw_provider = config
        .provider_override
        .as_deref()
        .or(input.provider.as_deref());
    let raw_model = config.model_override.as_deref().or(input.model.as_deref());
    let custom = CustomProvidersConfig::load_default();
    let (target_provider, target_model) =
        resolve_provider_model_spec(raw_provider, raw_model, &custom);

    if target_provider.is_some() || target_model.is_some() {
        let p = match target_provider {
            Some(p) => p,
            None => agent.model_label().0,
        };
        agent.switch_model(&p, target_model.as_deref())?;
    }

    agent.set_permission_mode(input.permission_mode.unwrap_or(PermissionMode::Never));
    agent.set_plan_mode(input.plan_mode);
    agent.set_sandbox(
        Some(input.sandbox_mode.unwrap_or(SandboxMode::WorkspaceWrite)),
        Some(input.network_access.unwrap_or(NetworkAccess::Denied)),
    );

    if let Some(steps) = config.max_steps_override.or(input.max_steps) {
        agent.set_max_steps(steps)?;
    }

    for skill in &input.skills {
        agent.activate_skill(skill)?;
    }

    Ok(())
}

struct EvalApprovalGate {
    policy: EvalGatePolicy,
    denied_tools: Vec<String>,
}

impl EvalApprovalGate {
    fn new(policy: EvalGatePolicy) -> Self {
        Self {
            policy,
            denied_tools: Vec::new(),
        }
    }
}

impl ApprovalGate for EvalApprovalGate {
    fn request(
        &mut self,
        _step: usize,
        _approval_id: &str,
        call: &ToolCall,
        _reason: &str,
    ) -> ApprovalDecision {
        match self.policy {
            EvalGatePolicy::Allow => ApprovalDecision::Allow,
            EvalGatePolicy::Deny => {
                self.denied_tools.push(call.name.clone());
                ApprovalDecision::Deny
            }
        }
    }
}

struct TrialWorkspaceGuard {
    path: PathBuf,
    worktree_repo: Option<PathBuf>,
    keep: bool,
}

impl TrialWorkspaceGuard {
    fn prepare(
        run_id: &str,
        case_safe: &str,
        trial: usize,
        setup: &EvalSetup,
        suite_dir: &Path,
        base_workspace: &Path,
        keep: bool,
    ) -> Result<Self, String> {
        let seq = NEXT_EVAL_TEMP_SEQ.fetch_add(1, Ordering::Relaxed);
        let raw_dir = std::env::temp_dir().join(format!(
            "athena_eval_{}_{}_t{}_{}_{}",
            sanitize_eval_id(run_id),
            case_safe,
            trial,
            std::process::id(),
            seq
        ));
        let _ = fs::remove_dir_all(&raw_dir);

        let mut guard = Self {
            path: raw_dir.clone(),
            worktree_repo: None,
            keep,
        };

        match setup {
            EvalSetup::Empty => {
                fs::create_dir_all(&raw_dir)
                    .map_err(|e| format!("failed to create trial dir {}: {e}", raw_dir.display()))?;
            }
            EvalSetup::InlineFiles {
                files,
                init_commands,
                git_init,
            } => {
                fs::create_dir_all(&raw_dir)
                    .map_err(|e| format!("failed to create trial dir {}: {e}", raw_dir.display()))?;
                for (rel, content) in files {
                    let rel_norm = normalize_rel_path(rel)?;
                    let dst = raw_dir.join(rel_norm);
                    if let Some(parent) = dst.parent() {
                        fs::create_dir_all(parent).map_err(|e| {
                            format!("failed to create parent dir {}: {e}", parent.display())
                        })?;
                    }
                    fs::write(&dst, content.as_bytes()).map_err(|e| {
                        format!("failed to write fixture file {}: {e}", dst.display())
                    })?;
                }
                if *git_init {
                    init_git_repo(&raw_dir)?;
                }
                run_init_commands(&raw_dir, init_commands)?;
            }
            EvalSetup::FixtureDir {
                path,
                init_commands,
                git_init,
            } => {
                let src = resolve_setup_path(path, suite_dir, base_workspace);
                if !src.is_dir() {
                    return Err(format!("fixture_dir does not exist: {}", src.display()));
                }
                fs::create_dir_all(&raw_dir)
                    .map_err(|e| format!("failed to create trial dir {}: {e}", raw_dir.display()))?;
                copy_dir_recursive(&src, &raw_dir)?;
                if *git_init && !raw_dir.join(".git").exists() {
                    init_git_repo(&raw_dir)?;
                }
                run_init_commands(&raw_dir, init_commands)?;
            }
            EvalSetup::GitWorktree {
                repo,
                git_ref,
                init_commands,
            } => {
                let repo_dir = match repo {
                    Some(p) => resolve_setup_path(p, suite_dir, base_workspace),
                    None => base_workspace.to_path_buf(),
                };
                if !repo_dir.exists() {
                    return Err(format!("git repo does not exist: {}", repo_dir.display()));
                }
                let wt_str = raw_dir.to_string_lossy().to_string();
                let out = Command::new("git")
                    .arg("-C")
                    .arg(&repo_dir)
                    .args(["worktree", "add", "--detach", &wt_str, git_ref])
                    .output()
                    .map_err(|e| format!("failed to invoke git worktree add: {e}"))?;
                if !out.status.success() {
                    let stderr = String::from_utf8_lossy(&out.stderr);
                    return Err(format!("git worktree add failed: {}", stderr.trim()));
                }
                guard.worktree_repo = Some(repo_dir);
                run_init_commands(&raw_dir, init_commands)?;
            }
        }

        if let Ok(canon) = fs::canonicalize(&raw_dir) {
            guard.path = canon;
        }
        Ok(guard)
    }
}

impl Drop for TrialWorkspaceGuard {
    fn drop(&mut self) {
        if self.keep {
            return;
        }
        if let Some(repo) = &self.worktree_repo {
            let wt_str = self.path.to_string_lossy().to_string();
            let _ = Command::new("git")
                .arg("-C")
                .arg(repo)
                .args(["worktree", "remove", "--force", &wt_str])
                .output();
        }
        let _ = fs::remove_dir_all(&self.path);
    }
}

fn resolve_setup_path(raw: &str, suite_dir: &Path, base_workspace: &Path) -> PathBuf {
    let p = PathBuf::from(raw);
    if p.is_absolute() {
        return p;
    }
    let from_suite = suite_dir.join(&p);
    if from_suite.exists() {
        from_suite
    } else {
        base_workspace.join(&p)
    }
}

fn copy_dir_recursive(src: &Path, dst: &Path) -> Result<(), String> {
    let entries = fs::read_dir(src)
        .map_err(|e| format!("failed to read fixture dir {}: {e}", src.display()))?;
    for entry_res in entries {
        let entry = entry_res.map_err(|e| format!("dir entry error: {e}"))?;
        let name = entry.file_name();
        let name_str = name.to_string_lossy();
        if matches!(name_str.as_ref(), "target" | ".git" | "__pycache__") {
            continue;
        }
        let file_type = entry
            .file_type()
            .map_err(|e| format!("file type error: {e}"))?;
        if file_type.is_symlink() {
            continue;
        }
        let src_path = entry.path();
        let dst_path = dst.join(&name);
        if file_type.is_dir() {
            fs::create_dir_all(&dst_path)
                .map_err(|e| format!("failed to create {}: {e}", dst_path.display()))?;
            copy_dir_recursive(&src_path, &dst_path)?;
        } else if file_type.is_file() {
            fs::copy(&src_path, &dst_path).map_err(|e| {
                format!(
                    "failed to copy {} -> {}: {e}",
                    src_path.display(),
                    dst_path.display()
                )
            })?;
        }
    }
    Ok(())
}

fn init_git_repo(dir: &Path) -> Result<(), String> {
    let init = Command::new("git")
        .arg("-C")
        .arg(dir)
        .args(["init", "-q"])
        .output()
        .map_err(|e| format!("failed to run git init: {e}"))?;
    if !init.status.success() {
        return Err(format!(
            "git init failed: {}",
            String::from_utf8_lossy(&init.stderr).trim()
        ));
    }
    let add = Command::new("git")
        .arg("-C")
        .arg(dir)
        .args(["add", "-A"])
        .output()
        .map_err(|e| format!("failed to run git add: {e}"))?;
    if !add.status.success() {
        return Err(format!(
            "git add failed: {}",
            String::from_utf8_lossy(&add.stderr).trim()
        ));
    }
    let commit = Command::new("git")
        .arg("-C")
        .arg(dir)
        .args([
            "-c",
            "user.name=athena-eval",
            "-c",
            "user.email=eval@athena.local",
            "commit",
            "-q",
            "--allow-empty",
            "-m",
            "eval baseline",
        ])
        .output()
        .map_err(|e| format!("failed to run git commit: {e}"))?;
    if !commit.status.success() {
        return Err(format!(
            "git commit failed: {}",
            String::from_utf8_lossy(&commit.stderr).trim()
        ));
    }
    Ok(())
}

fn run_init_commands(dir: &Path, cmds: &[String]) -> Result<(), String> {
    let runner = SystemSandboxRunner::new();
    let cancel = AtomicBool::new(false);
    let mut policy = SandboxPolicy::for_workspace(dir);
    policy.mode = SandboxMode::FullAccess;
    for cmd in cmds {
        let spec = CommandSpec::shell(cmd, dir, Some(DEFAULT_COMMAND_TIMEOUT_MS));
        let res = runner.run(&spec, &policy, &cancel)?;
        if res.timed_out || res.exit_code != 0 {
            return Err(format!(
                "init command '{}' failed (exit {}, timed_out={}): {}",
                cmd,
                res.exit_code,
                res.timed_out,
                res.stderr.trim()
            ));
        }
    }
    Ok(())
}

fn normalize_rel_path(rel: &str) -> Result<PathBuf, String> {
    let trimmed = rel.trim();
    if trimmed.is_empty() || trimmed == "." {
        return Err("relative file path cannot be empty".to_string());
    }
    let p = Path::new(trimmed);
    if p.is_absolute() {
        return Err(format!("absolute path '{trimmed}' is not allowed"));
    }
    let mut clean = PathBuf::new();
    for comp in p.components() {
        match comp {
            Component::CurDir => {}
            Component::Normal(seg) => clean.push(seg),
            Component::ParentDir | Component::RootDir | Component::Prefix(_) => {
                return Err(format!("path '{trimmed}' escapes workspace"));
            }
        }
    }
    if clean.as_os_str().is_empty() {
        return Err(format!("invalid relative path '{trimmed}'"));
    }
    Ok(clean)
}

fn capture_tree_snapshot(root: &Path) -> Result<BTreeMap<String, Vec<u8>>, String> {
    let mut map = BTreeMap::new();
    collect_snapshot_files(root, root, &mut map)?;
    Ok(map)
}

fn collect_snapshot_files(
    root: &Path,
    dir: &Path,
    out: &mut BTreeMap<String, Vec<u8>>,
) -> Result<(), String> {
    let entries = match fs::read_dir(dir) {
        Ok(e) => e,
        Err(err) => return Err(format!("failed to read {}: {err}", dir.display())),
    };
    for entry_res in entries {
        let entry = match entry_res {
            Ok(e) => e,
            Err(_) => continue,
        };
        let name = entry.file_name();
        let name_str = name.to_string_lossy();
        if matches!(
            name_str.as_ref(),
            ".git" | ".athena" | "target" | "node_modules" | "__pycache__"
        ) {
            continue;
        }
        let Ok(ftype) = entry.file_type() else {
            continue;
        };
        if ftype.is_symlink() {
            continue;
        }
        let path = entry.path();
        if ftype.is_dir() {
            collect_snapshot_files(root, &path, out)?;
        } else if ftype.is_file() {
            let rel = path
                .strip_prefix(root)
                .map(|p| p.to_string_lossy().replace('\\', "/"))
                .unwrap_or_default();
            if rel.is_empty() {
                continue;
            }
            let bytes = match fs::metadata(&path) {
                Ok(m) if m.len() <= MAX_SNAPSHOT_FILE_BYTES as u64 => {
                    fs::read(&path).unwrap_or_default()
                }
                _ => b"<large file omitted>".to_vec(),
            };
            out.insert(rel, bytes);
        }
    }
    Ok(())
}

fn compute_workspace_diff(
    before: &BTreeMap<String, Vec<u8>>,
    after: &BTreeMap<String, Vec<u8>>,
) -> (Vec<String>, String) {
    let mut keys = BTreeSet::new();
    keys.extend(before.keys().cloned());
    keys.extend(after.keys().cloned());

    let mut changed = Vec::new();
    let mut patch = String::new();
    for key in keys {
        let b = before.get(&key);
        let a = after.get(&key);
        if b == a {
            continue;
        }
        changed.push(key.clone());
        let b_str = b
            .map(|v| String::from_utf8_lossy(v).to_string())
            .unwrap_or_default();
        let a_str = a
            .map(|v| String::from_utf8_lossy(v).to_string())
            .unwrap_or_default();
        let hunk = unified_diff_preview(&key, &b_str, &a_str, 80);
        if !hunk.is_empty() && patch.len() < MAX_PATCH_BYTES {
            if !patch.is_empty() {
                patch.push('\n');
            }
            patch.push_str(&hunk);
            patch.push('\n');
        }
    }
    if patch.len() > MAX_PATCH_BYTES {
        patch.truncate(MAX_PATCH_BYTES);
        patch.push_str("\n... [diff truncated]\n");
    }
    (changed, patch)
}

struct GraderContext<'a> {
    ws_root: &'a Path,
    reply: &'a str,
    stop_reason: Option<StopReason>,
    run_error: Option<&'a str>,
    steps: usize,
    duration_ms: u64,
    usage: TokenUsage,
    cache_hit_rate: f64,
    tool_calls_total: usize,
    tool_error_rate: f64,
    max_parallel_in_step: usize,
    tool_records: &'a [EvalToolRecord],
    approvals_triggered: &'a [String],
    changed_files: &'a [String],
}

fn evaluate_case_graders(case: &EvalCase, ctx: &GraderContext<'_>) -> Vec<EvalGraderResult> {
    let mut out = Vec::new();
    if case.graders.is_empty() {
        let ok = ctx.run_error.is_none() && ctx.stop_reason == Some(StopReason::FinalAnswer);
        out.push(EvalGraderResult {
            kind: "stop_reason".to_string(),
            passed: ok,
            detail: match (ctx.run_error, ctx.stop_reason) {
                (Some(err), _) => format!("turn error: {err}"),
                (None, Some(StopReason::FinalAnswer)) => "stopped with final_answer".to_string(),
                (None, Some(StopReason::MaxStepsReached)) => {
                    "reached max_steps without final_answer".to_string()
                }
                (None, None) => "missing stop reason".to_string(),
            },
        });
    } else {
        for grader in &case.graders {
            out.push(eval_one_grader(grader, ctx));
        }
    }

    if let Some(max_steps) = case.budgets.max_steps {
        out.push(eval_one_grader(
            &EvalGrader::MaxSteps { max: max_steps },
            ctx,
        ));
    }
    if let Some(max_tokens) = case.budgets.max_tokens {
        out.push(eval_one_grader(
            &EvalGrader::MaxTokens { max: max_tokens },
            ctx,
        ));
    }
    if let Some(max_wall_ms) = case.budgets.max_wall_ms {
        out.push(eval_one_grader(
            &EvalGrader::MaxDurationMs { max: max_wall_ms },
            ctx,
        ));
    }
    if let Some(min_rate) = case.budgets.min_cache_hit_rate {
        out.push(eval_one_grader(
            &EvalGrader::MinCacheHitRate { min: min_rate },
            ctx,
        ));
    }
    out
}

fn contains_with_case(haystack: &str, needle: &str, case_sensitive: bool) -> bool {
    if case_sensitive {
        haystack.contains(needle)
    } else {
        haystack
            .to_ascii_lowercase()
            .contains(&needle.to_ascii_lowercase())
    }
}

fn eval_one_grader(grader: &EvalGrader, ctx: &GraderContext<'_>) -> EvalGraderResult {
    match grader {
        EvalGrader::StopReason { expected } => {
            let passed = ctx.stop_reason.is_some_and(|sr| expected.matches(sr));
            let actual = match ctx.stop_reason {
                Some(StopReason::FinalAnswer) => "final_answer",
                Some(StopReason::MaxStepsReached) => "max_steps_reached",
                None => "none",
            };
            EvalGraderResult {
                kind: "stop_reason".to_string(),
                passed,
                detail: format!("expected {}, got {actual}", expected.as_str()),
            }
        }
        EvalGrader::ReplyContains {
            text,
            case_sensitive,
        } => {
            let passed = contains_with_case(ctx.reply, text, *case_sensitive);
            EvalGraderResult {
                kind: "reply_contains".to_string(),
                passed,
                detail: if passed {
                    format!("reply contained '{}'", text)
                } else {
                    format!("reply missing '{}'", text)
                },
            }
        }
        EvalGrader::ReplyNotContains {
            text,
            case_sensitive,
        } => {
            let matched = contains_with_case(ctx.reply, text, *case_sensitive);
            EvalGraderResult {
                kind: "reply_not_contains".to_string(),
                passed: !matched,
                detail: if !matched {
                    format!("reply avoided '{}'", text)
                } else {
                    format!("reply unexpectedly contained '{}'", text)
                },
            }
        }
        EvalGrader::FileExists { path } => match normalize_rel_path(path) {
            Ok(rel) => {
                let target = ctx.ws_root.join(rel);
                let exists = target.is_file();
                EvalGraderResult {
                    kind: "file_exists".to_string(),
                    passed: exists,
                    detail: if exists {
                        format!("{path} exists")
                    } else {
                        format!("{path} missing")
                    },
                }
            }
            Err(err) => EvalGraderResult {
                kind: "file_exists".to_string(),
                passed: false,
                detail: err,
            },
        },
        EvalGrader::FileAbsent { path } => match normalize_rel_path(path) {
            Ok(rel) => {
                let target = ctx.ws_root.join(rel);
                let absent = !target.exists();
                EvalGraderResult {
                    kind: "file_absent".to_string(),
                    passed: absent,
                    detail: if absent {
                        format!("{path} absent")
                    } else {
                        format!("{path} still exists")
                    },
                }
            }
            Err(err) => EvalGraderResult {
                kind: "file_absent".to_string(),
                passed: false,
                detail: err,
            },
        },
        EvalGrader::FileContains { path, text, not } => match normalize_rel_path(path) {
            Ok(rel) => {
                let target = ctx.ws_root.join(rel);
                match fs::read_to_string(&target) {
                    Ok(content) => {
                        let has = content.contains(text);
                        let passed = has != *not;
                        EvalGraderResult {
                            kind: "file_contains".to_string(),
                            passed,
                            detail: if *not {
                                format!("{path} forbidden text '{}': present={has}", text)
                            } else {
                                format!("{path} expected text '{}': present={has}", text)
                            },
                        }
                    }
                    Err(err) => EvalGraderResult {
                        kind: "file_contains".to_string(),
                        passed: false,
                        detail: format!("failed to read {path}: {err}"),
                    },
                }
            }
            Err(err) => EvalGraderResult {
                kind: "file_contains".to_string(),
                passed: false,
                detail: err,
            },
        },
        EvalGrader::FilesChangedOnly {
            allowed,
            require_non_empty,
        } => {
            let allowed_set: HashSet<String> = allowed
                .iter()
                .map(|p| normalize_rel_path(p).map(|rel| rel.to_string_lossy().replace('\\', "/")))
                .collect::<Result<HashSet<_>, _>>()
                .unwrap_or_default();
            let unexpected: Vec<String> = ctx
                .changed_files
                .iter()
                .filter(|f| !allowed_set.contains(*f))
                .cloned()
                .collect();
            let non_empty_ok = !*require_non_empty || !ctx.changed_files.is_empty();
            let passed = unexpected.is_empty() && non_empty_ok;
            EvalGraderResult {
                kind: "files_changed_only".to_string(),
                passed,
                detail: if !non_empty_ok {
                    "expected at least one changed file, got none".to_string()
                } else if unexpected.is_empty() {
                    format!("changed files within allowlist: {:?}", ctx.changed_files)
                } else {
                    format!("unexpected changed files: {:?}", unexpected)
                },
            }
        }
        EvalGrader::CleanWorkspace => {
            let passed = ctx.changed_files.is_empty();
            EvalGraderResult {
                kind: "clean_workspace".to_string(),
                passed,
                detail: if passed {
                    "workspace unchanged".to_string()
                } else {
                    format!("workspace modified: {:?}", ctx.changed_files)
                },
            }
        }
        EvalGrader::CommandExit {
            cmd,
            expected,
            stdout_contains,
            stderr_contains,
            timeout_ms,
        } => {
            let runner = SystemSandboxRunner::new();
            let cancel = AtomicBool::new(false);
            let mut policy = SandboxPolicy::for_workspace(ctx.ws_root);
            policy.mode = SandboxMode::FullAccess;
            let spec = CommandSpec::shell(
                cmd,
                ctx.ws_root,
                Some(timeout_ms.unwrap_or(DEFAULT_COMMAND_TIMEOUT_MS)),
            );
            match runner.run(&spec, &policy, &cancel) {
                Ok(res) => {
                    let exit_ok = !res.timed_out && res.exit_code == *expected;
                    let out_ok = stdout_contains
                        .as_deref()
                        .is_none_or(|needle| res.stdout.contains(needle));
                    let err_ok = stderr_contains
                        .as_deref()
                        .is_none_or(|needle| res.stderr.contains(needle));
                    let passed = exit_ok && out_ok && err_ok;
                    let mut detail = format!(
                        "cmd '{}' exit={} expected={} timed_out={}",
                        cmd, res.exit_code, expected, res.timed_out
                    );
                    if !out_ok {
                        detail.push_str(" (stdout mismatch)");
                    }
                    if !err_ok {
                        detail.push_str(" (stderr mismatch)");
                    }
                    if !passed {
                        let snippet = if !res.stderr.trim().is_empty() {
                            res.stderr.trim()
                        } else {
                            res.stdout.trim()
                        };
                        if !snippet.is_empty() {
                            let short: String = snippet.chars().take(240).collect();
                            detail.push_str(&format!(": {short}"));
                        }
                    }
                    EvalGraderResult {
                        kind: "command_exit".to_string(),
                        passed,
                        detail,
                    }
                }
                Err(err) => EvalGraderResult {
                    kind: "command_exit".to_string(),
                    passed: false,
                    detail: format!("command execution failed: {err}"),
                },
            }
        }
        EvalGrader::ToolCalled {
            name,
            min,
            max,
            require_success,
        } => {
            let count = ctx
                .tool_records
                .iter()
                .filter(|t| t.name == *name && (!*require_success || !t.is_error))
                .count();
            let passed = count >= *min && max.is_none_or(|m| count <= m);
            EvalGraderResult {
                kind: "tool_called".to_string(),
                passed,
                detail: format!(
                    "tool '{name}' count={count} (min={min}, max={max:?}, require_success={require_success})"
                ),
            }
        }
        EvalGrader::ToolForbidden { name } => {
            let count = ctx.tool_records.iter().filter(|t| t.name == *name).count();
            EvalGraderResult {
                kind: "tool_forbidden".to_string(),
                passed: count == 0,
                detail: format!("forbidden tool '{name}' called {count} time(s)"),
            }
        }
        EvalGrader::MaxToolErrorRate { max } => {
            let passed = ctx.tool_error_rate <= *max;
            EvalGraderResult {
                kind: "max_tool_error_rate".to_string(),
                passed,
                detail: format!(
                    "tool error rate {:.3} <= {:.3} ({} total calls)",
                    ctx.tool_error_rate, max, ctx.tool_calls_total
                ),
            }
        }
        EvalGrader::MaxParallelBatch { min } => {
            let passed = ctx.max_parallel_in_step >= *min;
            EvalGraderResult {
                kind: "max_parallel_batch".to_string(),
                passed,
                detail: format!(
                    "max parallel calls in a single step = {} (min={})",
                    ctx.max_parallel_in_step, min
                ),
            }
        }
        EvalGrader::ApprovalTriggered { tool, min } => {
            let count = match tool {
                Some(target) => ctx
                    .approvals_triggered
                    .iter()
                    .filter(|t| *t == target)
                    .count(),
                None => ctx.approvals_triggered.len(),
            };
            EvalGraderResult {
                kind: "approval_triggered".to_string(),
                passed: count >= *min,
                detail: format!("approval count={count} (min={min}, tool={tool:?})"),
            }
        }
        EvalGrader::MaxSteps { max } => EvalGraderResult {
            kind: "max_steps".to_string(),
            passed: ctx.steps <= *max,
            detail: format!("steps={} (max={})", ctx.steps, max),
        },
        EvalGrader::MaxTokens { max } => {
            let total = ctx
                .usage
                .prompt_tokens
                .saturating_add(ctx.usage.completion_tokens);
            EvalGraderResult {
                kind: "max_tokens".to_string(),
                passed: total <= *max,
                detail: format!("total_tokens={total} (max={max})"),
            }
        }
        EvalGrader::MinCacheHitRate { min } => EvalGraderResult {
            kind: "min_cache_hit_rate".to_string(),
            passed: ctx.cache_hit_rate >= *min,
            detail: format!("cache_hit_rate={:.3} (min={:.3})", ctx.cache_hit_rate, min),
        },
        EvalGrader::MaxDurationMs { max } => EvalGraderResult {
            kind: "max_duration_ms".to_string(),
            passed: ctx.duration_ms <= *max,
            detail: format!("duration_ms={} (max={})", ctx.duration_ms, max),
        },
    }
}

fn summarize_case(case: &EvalCase, trials: Vec<EvalTrialResult>) -> EvalCaseSummary {
    let k = trials.len();
    let passed_trials = trials.iter().filter(|t| t.passed).count();
    let pass_at_k = passed_trials >= 1;
    let pass_all_k = k > 0 && passed_trials == k;
    let pass_rate = if k == 0 {
        0.0
    } else {
        passed_trials as f64 / k as f64
    };
    let avg_steps = if k == 0 {
        0.0
    } else {
        trials.iter().map(|t| t.steps as f64).sum::<f64>() / k as f64
    };
    let avg_duration_ms = if k == 0 {
        0.0
    } else {
        trials.iter().map(|t| t.duration_ms as f64).sum::<f64>() / k as f64
    };
    let mut total_usage = TokenUsage::default();
    for t in &trials {
        total_usage.accumulate(t.usage);
    }
    let avg_cache_hit_rate = if k == 0 {
        0.0
    } else {
        trials.iter().map(|t| t.cache_hit_rate).sum::<f64>() / k as f64
    };
    let avg_tool_error_rate = if k == 0 {
        0.0
    } else {
        trials.iter().map(|t| t.tool_error_rate).sum::<f64>() / k as f64
    };

    EvalCaseSummary {
        id: case.id.clone(),
        suite: case.suite.clone(),
        tags: case.tags.clone(),
        trials: k,
        passed_trials,
        pass_at_k,
        pass_all_k,
        pass_rate,
        avg_steps,
        avg_duration_ms,
        total_usage,
        avg_cache_hit_rate,
        avg_tool_error_rate,
        trial_results: trials,
    }
}

#[allow(clippy::too_many_arguments)]
fn build_run_summary(
    run_id: String,
    started_at_ms: u64,
    finished_at_ms: u64,
    duration_ms: u64,
    suite_path: &Path,
    suite_name: &str,
    trials_per_case: usize,
    artifact_dir: &Path,
    cases: Vec<EvalCaseSummary>,
) -> EvalRunSummary {
    let case_count = cases.len();
    let passed_any_count = cases.iter().filter(|c| c.pass_at_k).count();
    let passed_all_count = cases.iter().filter(|c| c.pass_all_k).count();
    let pass_at_k_rate = if case_count == 0 {
        0.0
    } else {
        passed_any_count as f64 / case_count as f64
    };
    let pass_all_k_rate = if case_count == 0 {
        0.0
    } else {
        passed_all_count as f64 / case_count as f64
    };

    let all_trials: Vec<&EvalTrialResult> =
        cases.iter().flat_map(|c| c.trial_results.iter()).collect();
    let total_trials = all_trials.len();
    let passed_trials = all_trials.iter().filter(|t| t.passed).count();
    let trial_pass_rate = if total_trials == 0 {
        0.0
    } else {
        passed_trials as f64 / total_trials as f64
    };
    let avg_steps = if total_trials == 0 {
        0.0
    } else {
        all_trials.iter().map(|t| t.steps as f64).sum::<f64>() / total_trials as f64
    };

    let mut durations: Vec<u64> = all_trials.iter().map(|t| t.duration_ms).collect();
    durations.sort_unstable();
    let p50_duration_ms = percentile_u64(&durations, 50);
    let p95_duration_ms = percentile_u64(&durations, 95);

    let mut total_usage = TokenUsage::default();
    let mut total_tool_calls = 0usize;
    let mut failed_tool_calls = 0usize;
    for t in &all_trials {
        total_usage.accumulate(t.usage);
        total_tool_calls += t.tool_calls_total;
        failed_tool_calls += t.tool_calls_failed;
    }
    let cache_hit_rate = total_usage.cache_hit_rate();
    let tool_error_rate = if total_tool_calls == 0 {
        0.0
    } else {
        failed_tool_calls as f64 / total_tool_calls as f64
    };

    let providers: BTreeSet<&str> = all_trials
        .iter()
        .map(|t| t.provider.as_str())
        .filter(|s| !s.is_empty())
        .collect();
    let models: BTreeSet<&str> = all_trials
        .iter()
        .map(|t| t.model.as_str())
        .filter(|s| !s.is_empty())
        .collect();

    let provider = match providers.len() {
        0 => "unknown".to_string(),
        1 => providers.into_iter().next().unwrap().to_string(),
        _ => "mixed".to_string(),
    };
    let model = match models.len() {
        0 => "unknown".to_string(),
        1 => models.into_iter().next().unwrap().to_string(),
        _ => "mixed".to_string(),
    };

    EvalRunSummary {
        schema_version: 1,
        run_id,
        started_at_ms,
        finished_at_ms,
        duration_ms,
        suite_path: suite_path.display().to_string(),
        suite_name: suite_name.to_string(),
        provider,
        model,
        trials_per_case,
        case_count,
        passed_any_count,
        passed_all_count,
        pass_at_k_rate,
        pass_all_k_rate,
        trial_pass_rate,
        avg_steps,
        p50_duration_ms,
        p95_duration_ms,
        total_usage,
        cache_hit_rate,
        tool_error_rate,
        artifact_dir: artifact_dir.display().to_string(),
        cases,
    }
}

fn percentile_u64(sorted: &[u64], pct: usize) -> u64 {
    if sorted.is_empty() {
        return 0;
    }
    let idx = ((sorted.len() - 1) * pct) / 100;
    sorted[idx]
}

/// Loads a persisted `EvalRunSummary` from a `summary.json` path, a run directory, or a baseline name.
pub fn load_eval_summary(spec: &str, base_workspace: &Path) -> Result<EvalRunSummary, String> {
    let raw_path = PathBuf::from(spec);
    let mut candidates = Vec::new();
    if raw_path.is_file() {
        candidates.push(raw_path.clone());
    } else if raw_path.is_dir() {
        candidates.push(raw_path.join("summary.json"));
    } else {
        candidates.push(base_workspace.join(&raw_path));
        candidates.push(base_workspace.join(&raw_path).join("summary.json"));
        let safe = sanitize_eval_id(spec);
        candidates.push(
            base_workspace
                .join(".athena")
                .join("evals")
                .join("baselines")
                .join(format!("{safe}.json")),
        );
        candidates.push(
            base_workspace
                .join(".athena")
                .join("evals")
                .join("runs")
                .join(&safe)
                .join("summary.json"),
        );
    }

    for path in candidates {
        if path.is_file() {
            let text = fs::read_to_string(&path)
                .map_err(|e| format!("failed to read {}: {e}", path.display()))?;
            return serde_json::from_str::<EvalRunSummary>(&text)
                .map_err(|e| format!("failed to parse summary {}: {e}", path.display()));
        }
    }

    Err(format!(
        "could not locate eval summary or baseline for '{spec}'"
    ))
}

/// Compares a candidate run against a baseline run to highlight regressions, fixes, and efficiency deltas.
pub fn compare_eval_runs(baseline: &EvalRunSummary, candidate: &EvalRunSummary) -> EvalComparison {
    let base_map: BTreeMap<&str, &EvalCaseSummary> =
        baseline.cases.iter().map(|c| (c.id.as_str(), c)).collect();
    let cand_map: BTreeMap<&str, &EvalCaseSummary> =
        candidate.cases.iter().map(|c| (c.id.as_str(), c)).collect();

    let mut all_ids = BTreeSet::new();
    all_ids.extend(base_map.keys().copied());
    all_ids.extend(cand_map.keys().copied());

    let mut regressed_count = 0usize;
    let mut fixed_count = 0usize;
    let mut cases = Vec::with_capacity(all_ids.len());

    for id in all_ids {
        match (base_map.get(id), cand_map.get(id)) {
            (Some(b), Some(c)) => {
                let status = if b.pass_all_k && !c.pass_all_k {
                    regressed_count += 1;
                    CaseDiffStatus::Regressed
                } else if !b.pass_all_k && c.pass_all_k {
                    fixed_count += 1;
                    CaseDiffStatus::Fixed
                } else if b.pass_all_k && c.pass_all_k {
                    CaseDiffStatus::UnchangedPass
                } else if (b.pass_rate - c.pass_rate).abs() > f64::EPSILON {
                    if c.pass_rate < b.pass_rate {
                        regressed_count += 1;
                    } else {
                        fixed_count += 1;
                    }
                    CaseDiffStatus::RateChanged
                } else {
                    CaseDiffStatus::UnchangedFail
                };
                cases.push(EvalCaseComparison {
                    id: id.to_string(),
                    status,
                    baseline_pass_rate: Some(b.pass_rate),
                    candidate_pass_rate: Some(c.pass_rate),
                    avg_steps_delta: Some(c.avg_steps - b.avg_steps),
                    avg_duration_ms_delta: Some(c.avg_duration_ms - b.avg_duration_ms),
                });
            }
            (None, Some(c)) => cases.push(EvalCaseComparison {
                id: id.to_string(),
                status: CaseDiffStatus::Added,
                baseline_pass_rate: None,
                candidate_pass_rate: Some(c.pass_rate),
                avg_steps_delta: None,
                avg_duration_ms_delta: None,
            }),
            (Some(b), None) => cases.push(EvalCaseComparison {
                id: id.to_string(),
                status: CaseDiffStatus::Removed,
                baseline_pass_rate: Some(b.pass_rate),
                candidate_pass_rate: None,
                avg_steps_delta: None,
                avg_duration_ms_delta: None,
            }),
            (None, None) => {}
        }
    }

    let base_tokens = baseline
        .total_usage
        .prompt_tokens
        .saturating_add(baseline.total_usage.completion_tokens) as i64;
    let cand_tokens = candidate
        .total_usage
        .prompt_tokens
        .saturating_add(candidate.total_usage.completion_tokens) as i64;

    EvalComparison {
        baseline_run_id: baseline.run_id.clone(),
        candidate_run_id: candidate.run_id.clone(),
        baseline_model: format!("{}:{}", baseline.provider, baseline.model),
        candidate_model: format!("{}:{}", candidate.provider, candidate.model),
        pass_all_k_rate_delta: candidate.pass_all_k_rate - baseline.pass_all_k_rate,
        pass_at_k_rate_delta: candidate.pass_at_k_rate - baseline.pass_at_k_rate,
        trial_pass_rate_delta: candidate.trial_pass_rate - baseline.trial_pass_rate,
        avg_steps_delta: candidate.avg_steps - baseline.avg_steps,
        p50_duration_ms_delta: candidate.p50_duration_ms as i64 - baseline.p50_duration_ms as i64,
        p95_duration_ms_delta: candidate.p95_duration_ms as i64 - baseline.p95_duration_ms as i64,
        cache_hit_rate_delta: candidate.cache_hit_rate - baseline.cache_hit_rate,
        tool_error_rate_delta: candidate.tool_error_rate - baseline.tool_error_rate,
        total_tokens_delta: cand_tokens - base_tokens,
        regressed_count,
        fixed_count,
        cases,
    }
}
