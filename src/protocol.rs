use std::sync::mpsc::{Receiver, Sender};

use crate::agent::Agent;
use crate::model::Model;
use crate::types::{AgentError, AgentEvent, Message, StopReason, ToolCall, ToolResult, ToolSpec};

/// Operations sent by any frontend (TUI, Web, RPC) into an agent session.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Op {
    Prompt { id: String, input: String },
    Reset { id: String },
    GetHistory { id: String },
    ListTools { id: String },
    Shutdown { id: String },
}

impl Op {
    pub fn id(&self) -> &str {
        match self {
            Self::Prompt { id, .. }
            | Self::Reset { id }
            | Self::GetHistory { id }
            | Self::ListTools { id }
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
}

impl ErrorCode {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::EmptyInput => "empty_input",
            Self::InvalidConfig => "invalid_config",
            Self::ModelFailure => "model_failure",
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
    },
    TurnStarted {
        op_id: String,
    },
    StepStarted {
        op_id: String,
        step: usize,
    },
    ModelOutput {
        op_id: String,
        step: usize,
        text: String,
        tool_call_count: usize,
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
    TurnCompleted {
        op_id: String,
        reply: String,
        steps: usize,
        stop_reason: StopReason,
    },
    HistorySnapshot {
        op_id: String,
        messages: Vec<Message>,
    },
    ToolsList {
        op_id: String,
        tools: Vec<ToolSpec>,
    },
    SessionReset {
        op_id: String,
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

/// Protocol boundary bridging frontends (`Op`/`Event`) and the core `Agent` loop.
pub struct AgentSession<M: Model> {
    session_id: String,
    agent: Agent<M>,
}

impl<M: Model> AgentSession<M> {
    pub fn new(session_id: impl Into<String>, agent: Agent<M>) -> Self {
        Self {
            session_id: session_id.into(),
            agent,
        }
    }

    pub fn session_id(&self) -> &str {
        &self.session_id
    }

    /// Emits the initial handshake event describing the session and registered tools.
    pub fn start(&self, sink: &mut impl EventSink) {
        sink.emit(Event::SessionReady {
            session_id: self.session_id.clone(),
            tools: self.agent.tool_specs(),
        });
    }

    /// Executes a single frontend operation and emits corresponding protocol events.
    pub fn handle(&mut self, op: Op, sink: &mut impl EventSink) -> SessionStatus {
        match op {
            Op::Prompt { id, input } => {
                let result = self.agent.prompt_with_events(&input, |event| {
                    if let Some(mapped) = map_agent_event(&id, event) {
                        sink.emit(mapped);
                    }
                });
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
            Op::Reset { id } => {
                self.agent.reset();
                sink.emit(Event::SessionReset { op_id: id });
                SessionStatus::Active
            }
            Op::GetHistory { id } => {
                sink.emit(Event::HistorySnapshot {
                    op_id: id,
                    messages: self.agent.history().to_vec(),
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
            Op::Shutdown { id } => {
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
    mut events: Sender<Event>,
) {
    session.start(&mut events);
    while let Ok(op) = ops.recv() {
        if session.handle(op, &mut events) == SessionStatus::Shutdown {
            break;
        }
    }
}

fn map_agent_event(op_id: &str, event: AgentEvent) -> Option<Event> {
    let op_id = op_id.to_string();
    match event {
        AgentEvent::TurnStart => Some(Event::TurnStarted { op_id }),
        AgentEvent::StepStart { step } => Some(Event::StepStarted { op_id, step }),
        AgentEvent::ModelResponse {
            step,
            text,
            tool_call_count,
        } => Some(Event::ModelOutput {
            op_id,
            step,
            text,
            tool_call_count,
        }),
        AgentEvent::ToolStart { step, call } => Some(Event::ToolStarted { op_id, step, call }),
        AgentEvent::ToolEnd { step, result } => Some(Event::ToolFinished {
            op_id,
            step,
            result,
        }),
        // TurnCompleted carries the final reply and is emitted right after prompt_with_events returns.
        AgentEvent::TurnEnd { .. } => None,
    }
}

fn map_error_code(err: &AgentError) -> ErrorCode {
    match err {
        AgentError::EmptyInput => ErrorCode::EmptyInput,
        AgentError::InvalidConfig(_) => ErrorCode::InvalidConfig,
        AgentError::ModelFailure(_) => ErrorCode::ModelFailure,
    }
}
