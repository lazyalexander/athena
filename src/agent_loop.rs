use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::mpsc::RecvTimeoutError;
use std::time::Duration;

use crate::compaction::{
    estimate_messages_tokens, head_tail_truncate, is_context_overflow_error, prune_tool_outputs,
};
use crate::hooks::{HookRunOutcome, SharedHookRunner, format_post_hook_feedback};
use crate::model::Model;
use crate::permissions::SharedPermissionPolicy;
use crate::plan::{PlanItem, SharedPlanState};
use crate::sandbox::CommandOutputHub;
use crate::subagent::SubagentProgressHub;
use crate::tool::ToolRegistry;
use crate::types::{
    AgentConfig, AgentError, AgentEvent, ApprovalDecision, Message, Role, StopReason,
    StreamDeltaKind, TokenUsage, ToolCall, ToolResult, ToolRisk, TurnOutcome, needs_approval,
};

static NEXT_APPROVAL_SEQ: AtomicU64 = AtomicU64::new(1);

/// Hook invoked by `run_turn_with_gate` whenever `PermissionMode` requires user approval.
pub trait ApprovalGate {
    /// Called immediately before `AgentEvent::ApprovalRequired` is emitted so async
    /// channels can register the pending `approval_id` before any frontend observes it.
    fn prepare(&mut self, _approval_id: &str) {}

    fn request(
        &mut self,
        step: usize,
        approval_id: &str,
        call: &ToolCall,
        reason: &str,
    ) -> ApprovalDecision;

    /// Returns `true` when the caller requested cancelling the active turn.
    fn is_cancelled(&self) -> bool {
        false
    }
}

impl<F> ApprovalGate for F
where
    F: FnMut(usize, &str, &ToolCall, &str) -> ApprovalDecision,
{
    fn request(
        &mut self,
        step: usize,
        approval_id: &str,
        call: &ToolCall,
        reason: &str,
    ) -> ApprovalDecision {
        self(step, approval_id, call, reason)
    }
}

/// Gate that automatically approves every tool call (used by direct non-interactive `run_turn`).
pub struct AllowAllGate;

impl ApprovalGate for AllowAllGate {
    fn request(
        &mut self,
        _step: usize,
        _approval_id: &str,
        _call: &ToolCall,
        _reason: &str,
    ) -> ApprovalDecision {
        ApprovalDecision::Allow
    }
}

/// Runs a single user turn through the model <-> tool ReAct loop without interactive prompting.
pub fn run_turn<M, F>(
    model: &mut M,
    tools: &ToolRegistry,
    config: &AgentConfig,
    history: &mut Vec<Message>,
    input: &str,
    on_event: F,
) -> Result<TurnOutcome, AgentError>
where
    M: Model + ?Sized,
    F: FnMut(AgentEvent),
{
    let mut gate = AllowAllGate;
    run_turn_with_gate(model, tools, config, history, input, on_event, &mut gate)
}

/// Runs a single user turn with a pluggable `ApprovalGate` for permission enforcement.
pub fn run_turn_with_gate<M, F, G>(
    model: &mut M,
    tools: &ToolRegistry,
    config: &AgentConfig,
    history: &mut Vec<Message>,
    input: &str,
    on_event: F,
    gate: &mut G,
) -> Result<TurnOutcome, AgentError>
where
    M: Model + ?Sized,
    F: FnMut(AgentEvent),
    G: ApprovalGate + ?Sized,
{
    run_turn_with_hooks(model, tools, config, history, input, on_event, gate, |_| {})
}

/// Runs a single user turn with both an `ApprovalGate` and a write-ahead `on_message` hook.
/// `on_message` is invoked synchronously as each message is produced (flushing `User` + `Assistant`
/// BEFORE any tool executes, and each `Tool` result immediately after execution) so mid-turn
/// crashes or cancellations never lose persisted history.
#[allow(clippy::too_many_arguments)]
pub fn run_turn_with_hooks<M, F, G, H>(
    model: &mut M,
    tools: &ToolRegistry,
    config: &AgentConfig,
    history: &mut Vec<Message>,
    input: &str,
    on_event: F,
    gate: &mut G,
    on_message: H,
) -> Result<TurnOutcome, AgentError>
where
    M: Model + ?Sized,
    F: FnMut(AgentEvent),
    G: ApprovalGate + ?Sized,
    H: FnMut(&Message),
{
    run_turn_with_policy(
        model,
        tools,
        config,
        history,
        input,
        on_event,
        gate,
        on_message,
        None,
        None,
    )
}

/// Optional hook returning a diff preview attached to an approval prompt reason.
pub type DiffPreviewFn<'a> = &'a dyn Fn(&ToolCall) -> Option<String>;

/// Runs a turn with session-scoped `PermissionPolicy` (prefix allowlists, `AllowSession` learning,
/// high-risk command guards) and optional diff preview generation for approval prompts.
#[allow(clippy::too_many_arguments)]
pub fn run_turn_with_policy<M, F, G, H>(
    model: &mut M,
    tools: &ToolRegistry,
    config: &AgentConfig,
    history: &mut Vec<Message>,
    input: &str,
    on_event: F,
    gate: &mut G,
    on_message: H,
    policy: Option<&SharedPermissionPolicy>,
    preview_fn: Option<DiffPreviewFn<'_>>,
) -> Result<TurnOutcome, AgentError>
where
    M: Model + ?Sized,
    F: FnMut(AgentEvent),
    G: ApprovalGate + ?Sized,
    H: FnMut(&Message),
{
    run_turn_with_runtime(
        model,
        tools,
        config,
        history,
        input,
        on_event,
        gate,
        on_message,
        policy,
        preview_fn,
        None,
        None,
    )
}

/// Full runtime turn entry point adding live out-of-context subagent progress and command output streaming.
#[allow(clippy::too_many_arguments)]
pub fn run_turn_with_runtime<M, F, G, H>(
    model: &mut M,
    tools: &ToolRegistry,
    config: &AgentConfig,
    history: &mut Vec<Message>,
    input: &str,
    on_event: F,
    gate: &mut G,
    on_message: H,
    policy: Option<&SharedPermissionPolicy>,
    preview_fn: Option<DiffPreviewFn<'_>>,
    progress_hub: Option<&SubagentProgressHub>,
    command_output: Option<&CommandOutputHub>,
) -> Result<TurnOutcome, AgentError>
where
    M: Model + ?Sized,
    F: FnMut(AgentEvent),
    G: ApprovalGate + ?Sized,
    H: FnMut(&Message),
{
    run_turn_full(
        model,
        tools,
        config,
        history,
        input,
        on_event,
        gate,
        on_message,
        policy,
        preview_fn,
        progress_hub,
        command_output,
        None,
    )
}

/// WAL append item emitted synchronously during `run_turn_full_with_plan`.
#[derive(Debug, Clone)]
pub enum TurnWalItem<'a> {
    Message(&'a Message),
    PlanUpdate {
        explanation: Option<String>,
        items: Vec<PlanItem>,
    },
}

/// Complete turn entry point also enabling workspace/global lifecycle hooks (`PreToolUse`,
/// `PostEdit`, `PostToolUse`, `TurnEnd`).
#[allow(clippy::too_many_arguments)]
pub fn run_turn_full<M, F, G, H>(
    model: &mut M,
    tools: &ToolRegistry,
    config: &AgentConfig,
    history: &mut Vec<Message>,
    input: &str,
    on_event: F,
    gate: &mut G,
    mut on_message: H,
    policy: Option<&SharedPermissionPolicy>,
    preview_fn: Option<DiffPreviewFn<'_>>,
    progress_hub: Option<&SubagentProgressHub>,
    command_output: Option<&CommandOutputHub>,
    hooks: Option<&SharedHookRunner>,
) -> Result<TurnOutcome, AgentError>
where
    M: Model + ?Sized,
    F: FnMut(AgentEvent),
    G: ApprovalGate + ?Sized,
    H: FnMut(&Message),
{
    run_turn_full_with_plan(
        model,
        tools,
        config,
        history,
        input,
        on_event,
        gate,
        |wal| {
            if let TurnWalItem::Message(msg) = wal {
                on_message(msg);
            }
        },
        policy,
        preview_fn,
        progress_hub,
        command_output,
        hooks,
        None,
    )
}

/// Complete turn entry point with session-scoped `SharedPlanState` sync and WAL callbacks.
#[allow(clippy::too_many_arguments)]
pub fn run_turn_full_with_plan<M, F, G, H>(
    model: &mut M,
    tools: &ToolRegistry,
    config: &AgentConfig,
    history: &mut Vec<Message>,
    input: &str,
    mut on_event: F,
    gate: &mut G,
    mut on_wal: H,
    policy: Option<&SharedPermissionPolicy>,
    preview_fn: Option<DiffPreviewFn<'_>>,
    progress_hub: Option<&SubagentProgressHub>,
    command_output: Option<&CommandOutputHub>,
    hooks: Option<&SharedHookRunner>,
    plan_state: Option<&SharedPlanState>,
) -> Result<TurnOutcome, AgentError>
where
    M: Model + ?Sized,
    F: FnMut(AgentEvent),
    G: ApprovalGate + ?Sized,
    H: FnMut(TurnWalItem<'_>),
{
    if config.max_steps == 0 {
        return Err(AgentError::InvalidConfig(
            "max_steps must be greater than 0".to_string(),
        ));
    }
    if input.trim().is_empty() {
        return Err(AgentError::EmptyInput);
    }

    let user_msg = Message::user(input);
    let mut pending_user = Some(user_msg.clone());
    history.push(user_msg);
    on_event(AgentEvent::TurnStart);

    let tool_specs = tools.specs();
    let mut turn_usage = TokenUsage::default();
    let mut last_plan_rev = plan_state
        .and_then(|p| p.lock().ok().map(|g| g.revision))
        .unwrap_or(0);

    for step in 1..=config.max_steps {
        if gate.is_cancelled() {
            return Err(AgentError::Interrupted);
        }
        on_event(AgentEvent::StepStart { step });

        if step >= 2
            && let Some(window) = model.context_window()
        {
            let soft_mid_turn_limit = ((window as f64) * 0.88).floor() as usize;
            if estimate_messages_tokens(history) > soft_mid_turn_limit {
                *history = prune_tool_outputs(history, 1, 800);
            }
        }

        let mut emit_delta = |kind: StreamDeltaKind, delta: &str| {
            if !delta.is_empty() {
                on_event(AgentEvent::ModelDelta {
                    step,
                    kind,
                    delta: delta.to_string(),
                });
            }
        };
        let is_cancelled = || gate.is_cancelled();

        let output = match model.generate_stream(
            history,
            &tool_specs,
            None,
            &is_cancelled,
            &mut emit_delta,
        ) {
            Ok(out) => out,
            Err(_) if gate.is_cancelled() => return Err(AgentError::Interrupted),
            Err(err_msg) if step >= 2 && is_context_overflow_error(&err_msg) => {
                // Mid-turn overflow recovery: shrink oversized tool outputs inside the working
                // turn context and retry the pure model call once without re-running tools.
                if shrink_tool_outputs_in_place(history, 250) {
                    match model.generate_stream(
                        history,
                        &tool_specs,
                        None,
                        &is_cancelled,
                        &mut emit_delta,
                    ) {
                        Ok(out) => out,
                        Err(_) if gate.is_cancelled() => return Err(AgentError::Interrupted),
                        Err(retry_err) => return Err(AgentError::ModelFailure(retry_err)),
                    }
                } else {
                    return Err(AgentError::ModelFailure(err_msg));
                }
            }
            Err(err_msg) => return Err(AgentError::ModelFailure(err_msg)),
        };
        if gate.is_cancelled() {
            return Err(AgentError::Interrupted);
        }

        if let Some(u) = output.usage {
            turn_usage.accumulate(u);
        }

        on_event(AgentEvent::ModelResponse {
            step,
            text: output.text.clone(),
            tool_call_count: output.tool_calls.len(),
            usage: output.usage,
            reasoning: output.reasoning.clone(),
        });

        let assistant_msg = Message::assistant(output.text.clone(), output.tool_calls.clone())
            .with_reasoning(output.reasoning.clone(), output.reasoning_signature.clone());
        history.push(assistant_msg.clone());
        // Write-ahead flush: persist User (once) + Assistant BEFORE executing any tools so an
        // abrupt crash inside a tool leaves a traceable unanswered tool_call on disk.
        if let Some(u) = pending_user.take() {
            on_wal(TurnWalItem::Message(&u));
        }
        on_wal(TurnWalItem::Message(&assistant_msg));

        if output.tool_calls.is_empty() {
            if let Some(h) = hooks {
                let outcomes = h.run_turn_end(step, StopReason::FinalAnswer, &output.text);
                emit_hook_outcomes(step, &outcomes, &mut on_event);
            }
            on_event(AgentEvent::TurnEnd {
                steps: step,
                stop_reason: StopReason::FinalAnswer,
            });
            return Ok(TurnOutcome {
                reply: output.text,
                steps: step,
                stop_reason: StopReason::FinalAnswer,
                usage: turn_usage,
            });
        }

        let eval_approval = |call: &ToolCall| -> (bool, String) {
            let risk = tools.risk_of(&call.name);
            if let Some(shared_policy) = policy
                && let Ok(guard) = shared_policy.lock()
            {
                guard.needs_approval(config.permission_mode, risk, call)
            } else {
                let ask = needs_approval(config.permission_mode, risk);
                let msg = match config.permission_mode {
                    crate::types::PermissionMode::Always => "always-ask policy requires approval",
                    crate::types::PermissionMode::WhenNecessary => {
                        "sensitive tool requires approval"
                    }
                    crate::types::PermissionMode::Never => "",
                };
                (ask, msg.to_string())
            }
        };

        let mut idx = 0;
        while idx < output.tool_calls.len() {
            if gate.is_cancelled() {
                return Err(AgentError::Interrupted);
            }
            let call = &output.tool_calls[idx];

            // Kernel-enforced Plan Mode blocks every sensitive/mutating tool regardless of
            // PermissionMode or prefix allowlists.
            if config.plan_mode && tools.risk_of(&call.name) == ToolRisk::Sensitive {
                on_event(AgentEvent::ToolStart {
                    step,
                    call: call.clone(),
                });
                let result = ToolResult {
                    call_id: call.id.clone(),
                    name: call.name.clone(),
                    output: "blocked by Plan Mode (read-only planning active). Present your implementation plan to the user and wait for them to exit Plan Mode (/plan off) before modifying files or running commands.".to_string(),
                    is_error: true,
                };
                on_event(AgentEvent::ToolEnd {
                    step,
                    result: result.clone(),
                });
                let tool_msg = Message::tool_result(&result);
                history.push(tool_msg.clone());
                on_wal(TurnWalItem::Message(&tool_msg));
                idx += 1;
                continue;
            }

            if let Some(h) = hooks
                && h.matches_pre_tool(call)
            {
                let verdict = h.run_pre_tool_use(step, call);
                emit_hook_outcomes(step, &verdict.outcomes, &mut on_event);
                if let Some(reason) = verdict.blocked_reason {
                    on_event(AgentEvent::ToolStart {
                        step,
                        call: call.clone(),
                    });
                    let result = ToolResult {
                        call_id: call.id.clone(),
                        name: call.name.clone(),
                        output: reason,
                        is_error: true,
                    };
                    on_event(AgentEvent::ToolEnd {
                        step,
                        result: result.clone(),
                    });
                    let tool_msg = Message::tool_result(&result);
                    history.push(tool_msg.clone());
                    on_wal(TurnWalItem::Message(&tool_msg));
                    idx += 1;
                    continue;
                }
            }

            let (must_ask, mut reason) = eval_approval(call);

            if config.max_parallel_tools > 1 && !must_ask && tools.is_parallel_safe(&call.name) {
                let mut end = idx + 1;
                while end < output.tool_calls.len() {
                    let next_call = &output.tool_calls[end];
                    let (next_ask, _) = eval_approval(next_call);
                    let next_hooked = hooks.is_some_and(|h| h.matches_pre_tool(next_call));
                    if !next_ask && !next_hooked && tools.is_parallel_safe(&next_call.name) {
                        end += 1;
                    } else {
                        break;
                    }
                }

                if end - idx >= 2 {
                    for chunk in output.tool_calls[idx..end].chunks(config.max_parallel_tools) {
                        if gate.is_cancelled() {
                            return Err(AgentError::Interrupted);
                        }
                        for c in chunk {
                            on_event(AgentEvent::ToolStart {
                                step,
                                call: c.clone(),
                            });
                        }
                        let results = execute_tool_batch_with_progress(
                            tools,
                            chunk,
                            progress_hub,
                            &mut on_event,
                        );
                        for (c, mut result) in chunk.iter().zip(results) {
                            apply_post_hooks(step, c, &mut result, hooks, &mut on_event);
                            on_event(AgentEvent::ToolEnd {
                                step,
                                result: result.clone(),
                            });
                            let tool_msg = Message::tool_result(&result);
                            history.push(tool_msg.clone());
                            on_wal(TurnWalItem::Message(&tool_msg));
                        }
                        emit_plan_change_if_updated(
                            step,
                            plan_state,
                            &mut last_plan_rev,
                            &mut on_event,
                            &mut on_wal,
                        );
                    }
                    idx = end;
                    continue;
                }
            }

            if must_ask {
                let seq = NEXT_APPROVAL_SEQ.fetch_add(1, Ordering::Relaxed);
                let approval_id = format!("appr_{seq}_{step}_{}", idx + 1);
                if let Some(preview) = preview_fn
                    && let Some(diff) = preview(call)
                    && !diff.is_empty()
                {
                    reason.push('\n');
                    reason.push_str(&diff);
                }

                gate.prepare(&approval_id);
                on_event(AgentEvent::ApprovalRequired {
                    step,
                    approval_id: approval_id.clone(),
                    call: call.clone(),
                    reason: reason.clone(),
                });

                let decision = gate.request(step, &approval_id, call, &reason);
                if gate.is_cancelled() {
                    return Err(AgentError::Interrupted);
                }

                if decision == ApprovalDecision::AllowSession
                    && let Some(shared_policy) = policy
                    && let Ok(mut guard) = shared_policy.lock()
                {
                    let _ = guard.record_session_allow(call);
                }

                on_event(AgentEvent::ApprovalResolved {
                    step,
                    approval_id,
                    decision,
                });

                if decision == ApprovalDecision::Deny {
                    let result = ToolResult {
                        call_id: call.id.clone(),
                        name: call.name.clone(),
                        output: format!("permission denied by user for tool: {}", call.name),
                        is_error: true,
                    };
                    on_event(AgentEvent::ToolEnd {
                        step,
                        result: result.clone(),
                    });
                    let tool_msg = Message::tool_result(&result);
                    history.push(tool_msg.clone());
                    on_wal(TurnWalItem::Message(&tool_msg));
                    idx += 1;
                    continue;
                }
            }

            on_event(AgentEvent::ToolStart {
                step,
                call: call.clone(),
            });

            let mut result = execute_single_tool_with_progress(
                step,
                tools,
                call,
                progress_hub,
                command_output,
                &mut on_event,
            );

            apply_post_hooks(step, call, &mut result, hooks, &mut on_event);

            on_event(AgentEvent::ToolEnd {
                step,
                result: result.clone(),
            });

            let tool_msg = Message::tool_result(&result);
            history.push(tool_msg.clone());
            on_wal(TurnWalItem::Message(&tool_msg));
            emit_plan_change_if_updated(
                step,
                plan_state,
                &mut last_plan_rev,
                &mut on_event,
                &mut on_wal,
            );
            idx += 1;
        }
    }

    if let Some(h) = hooks {
        let outcomes = h.run_turn_end(config.max_steps, StopReason::MaxStepsReached, "");
        emit_hook_outcomes(config.max_steps, &outcomes, &mut on_event);
    }

    on_event(AgentEvent::TurnEnd {
        steps: config.max_steps,
        stop_reason: StopReason::MaxStepsReached,
    });

    Ok(TurnOutcome {
        reply: String::new(),
        steps: config.max_steps,
        stop_reason: StopReason::MaxStepsReached,
        usage: turn_usage,
    })
}

fn emit_plan_change_if_updated<F, H>(
    step: usize,
    plan_state: Option<&SharedPlanState>,
    last_plan_rev: &mut u64,
    on_event: &mut F,
    on_wal: &mut H,
) where
    F: FnMut(AgentEvent),
    H: FnMut(TurnWalItem<'_>),
{
    let Some(ps) = plan_state else {
        return;
    };
    let snapshot = {
        let Ok(guard) = ps.lock() else {
            return;
        };
        if guard.revision == *last_plan_rev {
            return;
        }
        *last_plan_rev = guard.revision;
        (guard.explanation.clone(), guard.items.clone())
    };
    on_event(AgentEvent::PlanUpdated {
        step,
        explanation: snapshot.0.clone(),
        items: snapshot.1.clone(),
    });
    on_wal(TurnWalItem::PlanUpdate {
        explanation: snapshot.0,
        items: snapshot.1,
    });
}

fn emit_hook_outcomes<F>(step: usize, outcomes: &[HookRunOutcome], on_event: &mut F)
where
    F: FnMut(AgentEvent),
{
    for out in outcomes {
        on_event(AgentEvent::HookExecuted {
            step,
            event: out.event.as_str().to_string(),
            command: out.command.clone(),
            ok: out.ok,
            blocked: out.blocked,
            output: out.summary_output(),
        });
    }
}

fn apply_post_hooks<F>(
    step: usize,
    call: &ToolCall,
    result: &mut ToolResult,
    hooks: Option<&SharedHookRunner>,
    on_event: &mut F,
) where
    F: FnMut(AgentEvent),
{
    let Some(h) = hooks else {
        return;
    };
    let edit_outcomes = h.run_post_edit(step, call, result);
    emit_hook_outcomes(step, &edit_outcomes, on_event);
    if let Some(note) = format_post_hook_feedback(&edit_outcomes) {
        if !result.output.is_empty() && !result.output.ends_with('\n') {
            result.output.push('\n');
        }
        result.output.push_str(&note);
    }

    let post_outcomes = h.run_post_tool_use(step, call, result);
    emit_hook_outcomes(step, &post_outcomes, on_event);
    if let Some(note) = format_post_hook_feedback(&post_outcomes) {
        if !result.output.is_empty() && !result.output.ends_with('\n') {
            result.output.push('\n');
        }
        result.output.push_str(&note);
    }
}

fn execute_single_tool_with_progress<F>(
    step: usize,
    tools: &ToolRegistry,
    call: &ToolCall,
    progress_hub: Option<&SubagentProgressHub>,
    command_output: Option<&CommandOutputHub>,
    on_event: &mut F,
) -> ToolResult
where
    F: FnMut(AgentEvent),
{
    if let Some(hub) = progress_hub
        && matches!(call.name.as_str(), "spawn_subagent" | "spawn_worker")
    {
        let mut results = execute_tool_batch_with_progress(
            tools,
            std::slice::from_ref(call),
            Some(hub),
            on_event,
        );
        return results.pop().unwrap_or_else(|| ToolResult {
            call_id: call.id.clone(),
            name: call.name.clone(),
            output: "subagent returned no result".to_string(),
            is_error: true,
        });
    }
    if let Some(cmd_hub) = command_output
        && call.name == "run_command"
    {
        let (rx, _guard) = cmd_hub.subscribe();
        return std::thread::scope(|scope| {
            let handle = scope.spawn(move || tools.execute(call));
            loop {
                match rx.recv_timeout(Duration::from_millis(20)) {
                    Ok((stream, chunk)) => on_event(AgentEvent::ToolOutputDelta {
                        step,
                        call_id: call.id.clone(),
                        tool_name: call.name.clone(),
                        stream,
                        chunk,
                    }),
                    Err(RecvTimeoutError::Timeout) => {
                        if handle.is_finished() {
                            break;
                        }
                    }
                    Err(RecvTimeoutError::Disconnected) => break,
                }
            }
            while let Ok((stream, chunk)) = rx.try_recv() {
                on_event(AgentEvent::ToolOutputDelta {
                    step,
                    call_id: call.id.clone(),
                    tool_name: call.name.clone(),
                    stream,
                    chunk,
                });
            }
            handle.join().unwrap_or_else(|_| ToolResult {
                call_id: call.id.clone(),
                name: call.name.clone(),
                output: "command panicked during execution".to_string(),
                is_error: true,
            })
        });
    }
    tools.execute(call)
}

fn execute_tool_batch_with_progress<F>(
    tools: &ToolRegistry,
    chunk: &[ToolCall],
    progress_hub: Option<&SubagentProgressHub>,
    on_event: &mut F,
) -> Vec<ToolResult>
where
    F: FnMut(AgentEvent),
{
    let has_subagent = chunk
        .iter()
        .any(|c| matches!(c.name.as_str(), "spawn_subagent" | "spawn_worker"));
    if let Some(hub) = progress_hub
        && has_subagent
    {
        let (rx, _guard) = hub.subscribe();
        return std::thread::scope(|scope| {
            let handles: Vec<_> = chunk
                .iter()
                .map(|c| scope.spawn(move || tools.execute(c)))
                .collect();

            loop {
                match rx.recv_timeout(Duration::from_millis(20)) {
                    Ok(ev) => on_event(AgentEvent::SubagentProgress {
                        subagent_id: ev.subagent_id,
                        profile: ev.profile,
                        phase: ev.phase,
                        step: ev.step,
                        detail: ev.detail,
                    }),
                    Err(RecvTimeoutError::Timeout) => {
                        if handles.iter().all(|h| h.is_finished()) {
                            break;
                        }
                    }
                    Err(RecvTimeoutError::Disconnected) => break,
                }
            }
            while let Ok(ev) = rx.try_recv() {
                on_event(AgentEvent::SubagentProgress {
                    subagent_id: ev.subagent_id,
                    profile: ev.profile,
                    phase: ev.phase,
                    step: ev.step,
                    detail: ev.detail,
                });
            }

            handles
                .into_iter()
                .zip(chunk.iter())
                .map(|(h, c)| {
                    h.join().unwrap_or_else(|_| ToolResult {
                        call_id: c.id.clone(),
                        name: c.name.clone(),
                        output: "tool panicked during parallel execution".to_string(),
                        is_error: true,
                    })
                })
                .collect()
        });
    }

    if chunk.len() == 1 {
        return vec![tools.execute(&chunk[0])];
    }

    std::thread::scope(|scope| {
        let handles: Vec<_> = chunk
            .iter()
            .map(|c| scope.spawn(move || tools.execute(c)))
            .collect();
        handles
            .into_iter()
            .zip(chunk.iter())
            .map(|(h, c)| {
                h.join().unwrap_or_else(|_| ToolResult {
                    call_id: c.id.clone(),
                    name: c.name.clone(),
                    output: "tool panicked during parallel execution".to_string(),
                    is_error: true,
                })
            })
            .collect()
    })
}

fn shrink_tool_outputs_in_place(history: &mut [Message], max_tokens_per_tool: usize) -> bool {
    let before = estimate_messages_tokens(history);
    let mut changed = false;
    for msg in history.iter_mut() {
        if msg.role == Role::Tool {
            let shrunk = head_tail_truncate(&msg.content, max_tokens_per_tool);
            if shrunk.len() < msg.content.len() {
                msg.content = shrunk;
                changed = true;
            }
        }
    }
    changed && estimate_messages_tokens(history) < before
}
