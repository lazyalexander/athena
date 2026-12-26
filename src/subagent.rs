use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use serde_json::Value;

use crate::agent::Agent;
use crate::agent_loop::ApprovalGate;
use crate::memory::{MemoryStore, register_memory_tools};
use crate::model::Model;
use crate::project_doc::ProjectDocBundle;
use crate::skills::{SkillRegistry, register_skill_tool};
use crate::tool::{FnTool, ToolRegistry};
use crate::types::{
    AgentConfig, AgentError, ApprovalDecision, PermissionMode, StopReason, TokenUsage, ToolCall,
};
use crate::workspace::{Workspace, register_readonly_workspace_tools};

pub const DEFAULT_SUBAGENT_MAX_STEPS: usize = 12;
pub const MAX_SUBAGENT_STEPS: usize = 24;
pub const DEFAULT_SUBAGENT_MAX_OUTPUT_CHARS: usize = 16_000;

/// Factory used by `spawn_subagent` to build an isolated model instance for each child run.
pub type SubagentModelFactory = Arc<
    dyn Fn(Option<&str>, Option<&str>) -> Result<Box<dyn Model + Send>, String> + Send + Sync,
>;

/// Configuration for isolated read-only subagent execution.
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
            system_prompt: concat!(
                "You are an isolated read-only Athena subagent focused on codebase research, ",
                "multi-file analysis, and code review. ",
                "You only have read-only tools and cannot modify files or run shell commands. ",
                "Return a concise, accurate summary citing exact file paths and line numbers when helpful."
            )
            .to_string(),
        }
    }
}

/// Summary outcome returned from a completed read-only subagent run.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SubagentOutcome {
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
/// Exposes ONLY read-only workspace tools and optional read-only memory/skill tools —
/// never write/edit/delete, sandbox execution, MCP, or nested `spawn_subagent` tools.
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
    let mut tools = ToolRegistry::new();
    register_readonly_workspace_tools(&mut tools, workspace);
    if let Some(store) = memory_store {
        register_memory_tools(&mut tools, store);
    }
    if let Some(sk) = skills {
        register_skill_tool(&mut tools, sk);
    }

    let agent_cfg = AgentConfig {
        system_prompt: cfg.system_prompt.clone(),
        max_steps: cfg.max_steps.clamp(1, MAX_SUBAGENT_STEPS),
        permission_mode: PermissionMode::Never,
        max_parallel_tools: cfg.max_parallel_tools.max(1),
    };

    let mut agent = Agent::new(model, tools, agent_cfg).with_cancel_signal(Arc::clone(&cancel_flag));
    if let Some(docs) = project_docs {
        agent = agent.with_project_docs(docs);
    }

    let mut gate = SubagentCancelGate(cancel_flag);
    let outcome = agent.prompt_with_gate(task, |_| {}, &mut gate)?;
    let reply = truncate_chars(&outcome.reply, cfg.max_output_chars);

    Ok(SubagentOutcome {
        reply,
        steps: outcome.steps,
        stop_reason: outcome.stop_reason,
        usage: outcome.usage,
    })
}

/// Registers the parallel-safe read-only `spawn_subagent` tool on a parent `ToolRegistry`.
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
    tools.register(
        FnTool::new(
            "spawn_subagent",
            "Spawns an isolated read-only subagent with its own context window for codebase search, multi-file analysis, or code review. Returns only its final summary (no write/shell/MCP/recursive subagent access).",
            move |args| {
                let req = parse_subagent_args(args)?;
                let mut cfg = default_cfg.clone();
                if let Some(steps) = req.max_steps {
                    cfg.max_steps = steps.clamp(1, MAX_SUBAGENT_STEPS);
                }

                let prompt = match req.context {
                    Some(ctx) if !ctx.is_empty() => format!("{}\n\nContext:\n{ctx}", req.task),
                    _ => req.task,
                };

                let model = model_factory(req.provider.as_deref(), req.model.as_deref())?;
                match run_readonly_subagent(
                    model,
                    &prompt,
                    workspace.clone(),
                    memory_store.clone(),
                    skills.clone(),
                    project_docs.clone(),
                    Arc::clone(&cancel_flag),
                    &cfg,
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
                            "{body}\n\n[subagent: steps={}, stop={stop}, tokens=in:{}/out:{}]",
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
            r#"{"type":"object","properties":{"task":{"type":"string","description":"Self-contained research, analysis, or review task for the read-only subagent"},"context":{"type":"string","description":"Optional extra context or constraints to pass to the subagent"},"max_steps":{"type":"integer","description":"Optional step budget (1-24, default: 12)"},"provider":{"type":"string","description":"Optional provider override for the subagent"},"model":{"type":"string","description":"Optional model override for the subagent"}},"required":["task"]}"#,
        ),
    );
}

struct SubagentRequest {
    task: String,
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
            context,
            max_steps,
            provider,
            model,
        });
    }

    Ok(SubagentRequest {
        task: trimmed.to_string(),
        context: None,
        max_steps: None,
        provider: None,
        model: None,
    })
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
