use std::sync::atomic::{AtomicU64, Ordering};

use crate::compaction::{
    estimate_messages_tokens, head_tail_truncate, is_context_overflow_error, prune_tool_outputs,
};
use crate::model::Model;
use crate::tool::ToolRegistry;
use crate::types::{
    AgentConfig, AgentError, AgentEvent, ApprovalDecision, Message, PermissionMode, Role,
    StopReason, ToolCall, ToolResult, TurnOutcome, needs_approval,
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
    mut on_event: F,
    gate: &mut G,
) -> Result<TurnOutcome, AgentError>
where
    M: Model + ?Sized,
    F: FnMut(AgentEvent),
    G: ApprovalGate + ?Sized,
{
    if config.max_steps == 0 {
        return Err(AgentError::InvalidConfig(
            "max_steps must be greater than 0".to_string(),
        ));
    }
    if input.trim().is_empty() {
        return Err(AgentError::EmptyInput);
    }

    history.push(Message::user(input));
    on_event(AgentEvent::TurnStart);

    let tool_specs = tools.specs();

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

        let output = match model.generate(history, &tool_specs) {
            Ok(out) => out,
            Err(err_msg) if step >= 2 && is_context_overflow_error(&err_msg) => {
                // Mid-turn overflow recovery: shrink oversized tool outputs inside the working
                // turn context and retry the pure model call once without re-running tools.
                if shrink_tool_outputs_in_place(history, 250) {
                    model
                        .generate(history, &tool_specs)
                        .map_err(AgentError::ModelFailure)?
                } else {
                    return Err(AgentError::ModelFailure(err_msg));
                }
            }
            Err(err_msg) => return Err(AgentError::ModelFailure(err_msg)),
        };
        if gate.is_cancelled() {
            return Err(AgentError::Interrupted);
        }

        on_event(AgentEvent::ModelResponse {
            step,
            text: output.text.clone(),
            tool_call_count: output.tool_calls.len(),
        });

        history.push(Message::assistant(
            output.text.clone(),
            output.tool_calls.clone(),
        ));

        if output.tool_calls.is_empty() {
            on_event(AgentEvent::TurnEnd {
                steps: step,
                stop_reason: StopReason::FinalAnswer,
            });
            return Ok(TurnOutcome {
                reply: output.text,
                steps: step,
                stop_reason: StopReason::FinalAnswer,
            });
        }

        for (idx, call) in output.tool_calls.iter().enumerate() {
            if gate.is_cancelled() {
                return Err(AgentError::Interrupted);
            }
            let risk = tools.risk_of(&call.name);
            if needs_approval(config.permission_mode, risk) {
                let seq = NEXT_APPROVAL_SEQ.fetch_add(1, Ordering::Relaxed);
                let approval_id = format!("appr_{seq}_{step}_{}", idx + 1);
                let reason = match config.permission_mode {
                    PermissionMode::Always => "always-ask policy requires approval",
                    PermissionMode::WhenNecessary => "sensitive tool requires approval",
                    PermissionMode::Never => unreachable!(),
                };

                gate.prepare(&approval_id);
                on_event(AgentEvent::ApprovalRequired {
                    step,
                    approval_id: approval_id.clone(),
                    call: call.clone(),
                    reason: reason.to_string(),
                });

                let decision = gate.request(step, &approval_id, call, reason);
                if gate.is_cancelled() {
                    return Err(AgentError::Interrupted);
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
                    history.push(Message::tool_result(&result));
                    continue;
                }
            }

            on_event(AgentEvent::ToolStart {
                step,
                call: call.clone(),
            });

            let result = tools.execute(call);

            on_event(AgentEvent::ToolEnd {
                step,
                result: result.clone(),
            });

            history.push(Message::tool_result(&result));
        }
    }

    on_event(AgentEvent::TurnEnd {
        steps: config.max_steps,
        stop_reason: StopReason::MaxStepsReached,
    });

    Ok(TurnOutcome {
        reply: String::new(),
        steps: config.max_steps,
        stop_reason: StopReason::MaxStepsReached,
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
