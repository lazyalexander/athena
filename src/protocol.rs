use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, Receiver, Sender};
use std::sync::{Arc, Mutex};

use crate::agent::Agent;
use crate::agent_loop::ApprovalGate;
use crate::history::HistoryEntry;
use crate::model::Model;
use crate::plan::PlanItem;
use crate::sandbox::{NetworkAccess, SandboxMode};
use crate::skills::SkillSpec;
use crate::types::{
    AgentError, AgentEvent, ApprovalDecision, Message, PermissionMode, StopReason,
    StreamDeltaKind, ToolCall, ToolResult, ToolSpec,
};

/// Shared out-of-band approval registry so frontends can unblock a paused session thread.
pub type PendingApprovals = Arc<Mutex<HashMap<String, Sender<ApprovalDecision>>>>;

pub fn new_pending_approvals() -> PendingApprovals {
    Arc::new(Mutex::new(HashMap::new()))
}

/// Denies all pending approval waiters (used on lock release or session shutdown).
pub fn deny_all_pending(pending: &PendingApprovals) {
    if let Ok(mut map) = pending.lock() {
        for (_, tx) in map.drain() {
            let _ = tx.send(ApprovalDecision::Deny);
        }
    }
}

/// Operations sent by any frontend (TUI, Web, RPC) into an agent session.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Op {
    Prompt {
        id: String,
        input: String,
    },
    SetPermissionMode {
        id: String,
        mode: PermissionMode,
    },
    SetPlanMode {
        id: String,
        enabled: bool,
    },
    SetModel {
        id: String,
        provider: String,
        model: Option<String>,
    },
    SetSandbox {
        id: String,
        mode: Option<SandboxMode>,
        network: Option<NetworkAccess>,
    },
    Reset {
        id: String,
    },
    GetHistory {
        id: String,
    },
    ListTools {
        id: String,
    },
    ListSkills {
        id: String,
    },
    UseSkill {
        id: String,
        name: String,
    },
    DropSkill {
        id: String,
        name: String,
    },
    Compact {
        id: String,
        keep_recent_turns: Option<usize>,
        focus: Option<String>,
    },
    Undo {
        id: String,
    },
    GetPlan {
        id: String,
    },
    SetPlan {
        id: String,
        explanation: Option<String>,
        items: Vec<PlanItem>,
    },
    TodoCommand {
        id: String,
        command: String,
    },
    Shutdown {
        id: String,
    },
}

impl Op {
    pub fn id(&self) -> &str {
        match self {
            Self::Prompt { id, .. }
            | Self::SetPermissionMode { id, .. }
            | Self::SetPlanMode { id, .. }
            | Self::SetModel { id, .. }
            | Self::SetSandbox { id, .. }
            | Self::Reset { id }
            | Self::GetHistory { id }
            | Self::ListTools { id }
            | Self::ListSkills { id }
            | Self::UseSkill { id, .. }
            | Self::DropSkill { id, .. }
            | Self::Compact { id, .. }
            | Self::Undo { id }
            | Self::GetPlan { id }
            | Self::SetPlan { id, .. }
            | Self::TodoCommand { id, .. }
            | Self::Shutdown { id } => id,
        }
    }
}

/// Stable error codes exposed on the protocol boundary.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ErrorCode {
    EmptyInput,
    InvalidConfig,
    ModelFailure,
    Interrupted,
}

impl ErrorCode {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::EmptyInput => "empty_input",
            Self::InvalidConfig => "invalid_config",
            Self::ModelFailure => "model_failure",
            Self::Interrupted => "interrupted",
        }
    }
}

/// Display-agnostic events emitted by the protocol layer.
/// TUI renders these to terminal output; Web forwards them via SSE/WebSocket.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Event {
    SessionReady {
        session_id: String,
        tools: Vec<ToolSpec>,
        permission_mode: PermissionMode,
        provider: String,
        model: String,
    },
    PermissionModeChanged {
        op_id: String,
        mode: PermissionMode,
    },
    PlanModeChanged {
        op_id: String,
        enabled: bool,
    },
    ModelChanged {
        op_id: String,
        provider: String,
        model: String,
    },
    SandboxChanged {
        op_id: String,
        mode: SandboxMode,
        network: NetworkAccess,
    },
    TurnStarted {
        op_id: String,
    },
    StepStarted {
        op_id: String,
        step: usize,
    },
    ModelDelta {
        op_id: String,
        step: usize,
        kind: StreamDeltaKind,
        delta: String,
    },
    ModelOutput {
        op_id: String,
        step: usize,
        text: String,
        tool_call_count: usize,
        reasoning: Option<String>,
    },
    ApprovalRequired {
        op_id: String,
        approval_id: String,
        step: usize,
        call: ToolCall,
        reason: String,
    },
    ApprovalResolved {
        op_id: String,
        approval_id: String,
        decision: ApprovalDecision,
    },
    ToolStarted {
        op_id: String,
        step: usize,
        call: ToolCall,
    },
    ToolFinished {
        op_id: String,
        step: usize,
        result: ToolResult,
    },
    ToolOutputDelta {
        op_id: String,
        step: usize,
        call_id: String,
        tool_name: String,
        stream: String,
        chunk: String,
    },
    SubagentProgress {
        op_id: String,
        subagent_id: String,
        profile: String,
        phase: String,
        step: usize,
        detail: String,
    },
    HookExecuted {
        op_id: String,
        step: usize,
        event: String,
        command: String,
        ok: bool,
        blocked: bool,
        output: String,
    },
    CompactionStarted {
        op_id: String,
        manual: bool,
    },
    CompactionCompleted {
        op_id: String,
        compacted_turns: usize,
        kept_turns: usize,
        tokens_before: usize,
        tokens_after: usize,
        used_fallback: bool,
        skipped_reason: Option<String>,
    },
    TurnCompleted {
        op_id: String,
        reply: String,
        steps: usize,
        stop_reason: StopReason,
    },
    HistorySnapshot {
        op_id: String,
        messages: Vec<Message>,
        entries: Vec<HistoryEntry>,
    },
    ToolsList {
        op_id: String,
        tools: Vec<ToolSpec>,
    },
    SkillsList {
        op_id: String,
        skills: Vec<SkillSpec>,
        active_skills: Vec<String>,
    },
    SkillActivated {
        op_id: String,
        skill: SkillSpec,
        active_skills: Vec<String>,
    },
    SkillDeactivated {
        op_id: String,
        name: String,
        active_skills: Vec<String>,
    },
    SessionReset {
        op_id: String,
    },
    UndoCompleted {
        op_id: String,
        checkpoint_id: usize,
        restored_files: Vec<String>,
        removed_files: Vec<String>,
    },
    PlanUpdated {
        op_id: String,
        step: Option<usize>,
        explanation: Option<String>,
        items: Vec<PlanItem>,
        from_tool: bool,
    },
    Error {
        op_id: Option<String>,
        code: ErrorCode,
        message: String,
    },
    ShutdownAck {
        op_id: String,
    },
}

/// Output sink implemented by any frontend transport (callback, buffer, channel, SSE).
pub trait EventSink {
    fn emit(&mut self, event: Event);
}

impl<F> EventSink for F
where
    F: FnMut(Event),
{
    fn emit(&mut self, event: Event) {
        self(event);
    }
}

impl EventSink for Vec<Event> {
    fn emit(&mut self, event: Event) {
        self.push(event);
    }
}

impl EventSink for Sender<Event> {
    fn emit(&mut self, event: Event) {
        let _ = self.send(event);
    }
}

/// Lifecycle state returned after handling an `Op`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SessionStatus {
    Active,
    Shutdown,
}

pub struct OutOfBandApprovalGate {
    pending: PendingApprovals,
    waiters: HashMap<String, Receiver<ApprovalDecision>>,
    cancel_flag: Arc<AtomicBool>,
}

impl OutOfBandApprovalGate {
    pub fn new(pending: PendingApprovals, cancel_flag: Arc<AtomicBool>) -> Self {
        Self {
            pending,
            waiters: HashMap::new(),
            cancel_flag,
        }
    }
}

impl ApprovalGate for OutOfBandApprovalGate {
    fn prepare(&mut self, approval_id: &str) {
        if self.is_cancelled() {
            return;
        }
        let (tx, rx) = mpsc::channel();
        if let Ok(mut map) = self.pending.lock() {
            // Re-check cancellation under lock so an intervening `interrupt()` cannot race past us.
            if self.is_cancelled() {
                return;
            }
            map.insert(approval_id.to_string(), tx);
        }
        self.waiters.insert(approval_id.to_string(), rx);
    }

    fn request(
        &mut self,
        _step: usize,
        approval_id: &str,
        _call: &ToolCall,
        _reason: &str,
    ) -> ApprovalDecision {
        let Some(rx) = self.waiters.remove(approval_id) else {
            return ApprovalDecision::Deny;
        };
        let decision = loop {
            if self.is_cancelled() {
                break ApprovalDecision::Deny;
            }
            match rx.recv_timeout(std::time::Duration::from_millis(25)) {
                Ok(dec) => break dec,
                Err(mpsc::RecvTimeoutError::Timeout) => continue,
                Err(mpsc::RecvTimeoutError::Disconnected) => break ApprovalDecision::Deny,
            }
        };
        if let Ok(mut map) = self.pending.lock() {
            map.remove(approval_id);
        }
        decision
    }

    fn is_cancelled(&self) -> bool {
        self.cancel_flag.load(Ordering::SeqCst)
    }
}

/// Protocol boundary bridging frontends (`Op`/`Event`) and the core `Agent` loop.
pub struct AgentSession<M: Model> {
    session_id: String,
    agent: Agent<M>,
    pending_approvals: PendingApprovals,
    cancel_flag: Arc<AtomicBool>,
}

impl<M: Model> AgentSession<M> {
    pub fn new(session_id: impl Into<String>, agent: Agent<M>) -> Self {
        Self::with_approvals(session_id, agent, new_pending_approvals())
    }

    pub fn with_approvals(
        session_id: impl Into<String>,
        agent: Agent<M>,
        pending_approvals: PendingApprovals,
    ) -> Self {
        let cancel_flag = agent.cancel_signal();
        Self {
            session_id: session_id.into(),
            agent,
            pending_approvals,
            cancel_flag,
        }
    }

    pub fn with_cancel_signal(mut self, cancel_flag: Arc<AtomicBool>) -> Self {
        self.agent.set_cancel_signal(Arc::clone(&cancel_flag));
        self.cancel_flag = cancel_flag;
        self
    }

    pub fn session_id(&self) -> &str {
        &self.session_id
    }

    pub fn pending_approvals(&self) -> PendingApprovals {
        Arc::clone(&self.pending_approvals)
    }

    pub fn cancel_signal(&self) -> Arc<AtomicBool> {
        Arc::clone(&self.cancel_flag)
    }

    /// Emits the initial handshake event describing the session and registered tools.
    pub fn start(&self, sink: &mut impl EventSink) {
        let (provider, model) = self.agent.model_label();
        sink.emit(Event::SessionReady {
            session_id: self.session_id.clone(),
            tools: self.agent.tool_specs(),
            permission_mode: self.agent.permission_mode(),
            provider,
            model,
        });
    }

    /// Executes a single frontend operation and emits corresponding protocol events.
    pub fn handle(&mut self, op: Op, sink: &mut impl EventSink) -> SessionStatus {
        match op {
            Op::Prompt { id, input } => {
                let mut gate = OutOfBandApprovalGate::new(
                    Arc::clone(&self.pending_approvals),
                    Arc::clone(&self.cancel_flag),
                );
                let result = self.agent.prompt_with_gate(
                    &input,
                    |event| {
                        if let Some(mapped) = map_agent_event(&id, event) {
                            sink.emit(mapped);
                        }
                    },
                    &mut gate,
                );
                match result {
                    Ok(outcome) => {
                        sink.emit(Event::TurnCompleted {
                            op_id: id,
                            reply: outcome.reply,
                            steps: outcome.steps,
                            stop_reason: outcome.stop_reason,
                        });
                    }
                    Err(err) => {
                        sink.emit(Event::Error {
                            op_id: Some(id),
                            code: map_error_code(&err),
                            message: err.to_string(),
                        });
                    }
                }
                SessionStatus::Active
            }
            Op::SetPermissionMode { id, mode } => {
                self.agent.set_permission_mode(mode);
                sink.emit(Event::PermissionModeChanged { op_id: id, mode });
                SessionStatus::Active
            }
            Op::SetPlanMode { id, enabled } => {
                self.agent.set_plan_mode(enabled);
                sink.emit(Event::PlanModeChanged { op_id: id, enabled });
                SessionStatus::Active
            }
            Op::SetModel {
                id,
                provider,
                model,
            } => {
                match self.agent.switch_model(&provider, model.as_deref()) {
                    Ok((next_provider, next_model)) => {
                        sink.emit(Event::ModelChanged {
                            op_id: id,
                            provider: next_provider,
                            model: next_model,
                        });
                    }
                    Err(message) => {
                        sink.emit(Event::Error {
                            op_id: Some(id),
                            code: ErrorCode::InvalidConfig,
                            message,
                        });
                    }
                }
                SessionStatus::Active
            }
            Op::SetSandbox { id, mode, network } => {
                let (next_mode, next_net) = self.agent.set_sandbox(mode, network);
                sink.emit(Event::SandboxChanged {
                    op_id: id,
                    mode: next_mode,
                    network: next_net,
                });
                SessionStatus::Active
            }
            Op::Reset { id } => {
                deny_all_pending(&self.pending_approvals);
                self.agent.reset();
                sink.emit(Event::SessionReset { op_id: id });
                SessionStatus::Active
            }
            Op::GetHistory { id } => {
                sink.emit(Event::HistorySnapshot {
                    op_id: id,
                    messages: self.agent.history().to_vec(),
                    entries: self.agent.active_entries().to_vec(),
                });
                SessionStatus::Active
            }
            Op::ListTools { id } => {
                sink.emit(Event::ToolsList {
                    op_id: id,
                    tools: self.agent.tool_specs(),
                });
                SessionStatus::Active
            }
            Op::ListSkills { id } => {
                sink.emit(Event::SkillsList {
                    op_id: id,
                    skills: self.agent.list_skills(),
                    active_skills: self.agent.active_skills().to_vec(),
                });
                SessionStatus::Active
            }
            Op::UseSkill { id, name } => {
                match self.agent.activate_skill(&name) {
                    Ok(skill) => sink.emit(Event::SkillActivated {
                        op_id: id,
                        skill,
                        active_skills: self.agent.active_skills().to_vec(),
                    }),
                    Err(message) => sink.emit(Event::Error {
                        op_id: Some(id),
                        code: ErrorCode::InvalidConfig,
                        message,
                    }),
                }
                SessionStatus::Active
            }
            Op::DropSkill { id, name } => {
                self.agent.deactivate_skill(&name);
                sink.emit(Event::SkillDeactivated {
                    op_id: id,
                    name,
                    active_skills: self.agent.active_skills().to_vec(),
                });
                SessionStatus::Active
            }
            Op::Compact {
                id,
                keep_recent_turns,
                focus,
            } => {
                let op_id = id.clone();
                let req = crate::compaction::CompactionRequest {
                    keep_recent_turns,
                    focus,
                    force: true,
                };
                if let Err(message) = self.agent.compact_with_events(req, true, |ev| {
                    if let Some(mapped) = map_agent_event(&op_id, ev) {
                        sink.emit(mapped);
                    }
                }) {
                    sink.emit(Event::Error {
                        op_id: Some(id),
                        code: ErrorCode::InvalidConfig,
                        message,
                    });
                }
                SessionStatus::Active
            }
            Op::Undo { id } => {
                match self.agent.undo_last_turn() {
                    Ok(summary) => sink.emit(Event::UndoCompleted {
                        op_id: id,
                        checkpoint_id: summary.checkpoint_id,
                        restored_files: summary.restored_files,
                        removed_files: summary.removed_files,
                    }),
                    Err(message) => sink.emit(Event::Error {
                        op_id: Some(id),
                        code: ErrorCode::InvalidConfig,
                        message,
                    }),
                }
                SessionStatus::Active
            }
            Op::GetPlan { id } => {
                let snap = self.agent.plan_snapshot();
                sink.emit(Event::PlanUpdated {
                    op_id: id,
                    step: None,
                    explanation: snap.explanation,
                    items: snap.items,
                    from_tool: false,
                });
                SessionStatus::Active
            }
            Op::SetPlan {
                id,
                explanation,
                items,
            } => {
                let snap = self.agent.set_plan(explanation, items);
                sink.emit(Event::PlanUpdated {
                    op_id: id,
                    step: None,
                    explanation: snap.explanation,
                    items: snap.items,
                    from_tool: false,
                });
                SessionStatus::Active
            }
            Op::TodoCommand { id, command } => {
                match self.agent.apply_todo_command(&command) {
                    Ok((_, _, snap)) => sink.emit(Event::PlanUpdated {
                        op_id: id,
                        step: None,
                        explanation: snap.explanation,
                        items: snap.items,
                        from_tool: false,
                    }),
                    Err(message) => sink.emit(Event::Error {
                        op_id: Some(id),
                        code: ErrorCode::InvalidConfig,
                        message,
                    }),
                }
                SessionStatus::Active
            }
            Op::Shutdown { id } => {
                deny_all_pending(&self.pending_approvals);
                sink.emit(Event::ShutdownAck { op_id: id });
                SessionStatus::Shutdown
            }
        }
    }
}

/// Runs a session over mpsc channels so TUI or Web servers can host the loop on a worker thread.
pub fn run_channel_session<M: Model>(
    mut session: AgentSession<M>,
    ops: Receiver<Op>,
    mut events: impl EventSink,
) {
    session.start(&mut events);
    while let Ok(op) = ops.recv() {
        if session.handle(op, &mut events) == SessionStatus::Shutdown {
            break;
        }
    }
}

pub fn map_agent_event(op_id: &str, event: AgentEvent) -> Option<Event> {
    let op_id = op_id.to_string();
    match event {
        AgentEvent::TurnStart => Some(Event::TurnStarted { op_id }),
        AgentEvent::StepStart { step } => Some(Event::StepStarted { op_id, step }),
        AgentEvent::ModelDelta { step, kind, delta } => Some(Event::ModelDelta {
            op_id,
            step,
            kind,
            delta,
        }),
        AgentEvent::ModelResponse {
            step,
            text,
            tool_call_count,
            reasoning,
            ..
        } => Some(Event::ModelOutput {
            op_id,
            step,
            text,
            tool_call_count,
            reasoning,
        }),
        AgentEvent::ApprovalRequired {
            step,
            approval_id,
            call,
            reason,
        } => Some(Event::ApprovalRequired {
            op_id,
            approval_id,
            step,
            call,
            reason,
        }),
        AgentEvent::ApprovalResolved {
            approval_id,
            decision,
            ..
        } => Some(Event::ApprovalResolved {
            op_id,
            approval_id,
            decision,
        }),
        AgentEvent::ToolStart { step, call } => Some(Event::ToolStarted { op_id, step, call }),
        AgentEvent::ToolEnd { step, result } => Some(Event::ToolFinished {
            op_id,
            step,
            result,
        }),
        AgentEvent::ToolOutputDelta {
            step,
            call_id,
            tool_name,
            stream,
            chunk,
        } => Some(Event::ToolOutputDelta {
            op_id,
            step,
            call_id,
            tool_name,
            stream,
            chunk,
        }),
        AgentEvent::SubagentProgress {
            subagent_id,
            profile,
            phase,
            step,
            detail,
        } => Some(Event::SubagentProgress {
            op_id,
            subagent_id,
            profile,
            phase,
            step,
            detail,
        }),
        AgentEvent::HookExecuted {
            step,
            event,
            command,
            ok,
            blocked,
            output,
        } => Some(Event::HookExecuted {
            op_id,
            step,
            event,
            command,
            ok,
            blocked,
            output,
        }),
        AgentEvent::CompactionStarted { manual } => {
            Some(Event::CompactionStarted { op_id, manual })
        }
        AgentEvent::CompactionCompleted {
            compacted_turns,
            kept_turns,
            tokens_before,
            tokens_after,
            used_fallback,
            skipped_reason,
        } => Some(Event::CompactionCompleted {
            op_id,
            compacted_turns,
            kept_turns,
            tokens_before,
            tokens_after,
            used_fallback,
            skipped_reason,
        }),
        AgentEvent::PlanUpdated {
            step,
            explanation,
            items,
        } => Some(Event::PlanUpdated {
            op_id,
            step: Some(step),
            explanation,
            items,
            from_tool: true,
        }),
        AgentEvent::TurnEnd { .. } => None,
    }
}

fn map_error_code(err: &AgentError) -> ErrorCode {
    match err {
        AgentError::EmptyInput => ErrorCode::EmptyInput,
        AgentError::InvalidConfig(_) => ErrorCode::InvalidConfig,
        AgentError::ModelFailure(_) => ErrorCode::ModelFailure,
        AgentError::Interrupted => ErrorCode::Interrupted,
    }
}
