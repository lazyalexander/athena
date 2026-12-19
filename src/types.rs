use std::fmt;

/// Role of a message inside the conversation history.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Role {
    System,
    User,
    Assistant,
    Tool,
}

/// A single tool invocation requested by the model.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ToolCall {
    pub id: String,
    pub name: String,
    pub args: String,
}

/// Result produced after executing a tool call.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ToolResult {
    pub call_id: String,
    pub name: String,
    pub output: String,
    pub is_error: bool,
}

/// A single conversation item passed to and produced by the model.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Message {
    pub role: Role,
    pub content: String,
    pub tool_calls: Vec<ToolCall>,
    pub tool_call_id: Option<String>,
    pub tool_name: Option<String>,
}

impl Message {
    pub fn system(content: impl Into<String>) -> Self {
        Self {
            role: Role::System,
            content: content.into(),
            tool_calls: Vec::new(),
            tool_call_id: None,
            tool_name: None,
        }
    }

    pub fn user(content: impl Into<String>) -> Self {
        Self {
            role: Role::User,
            content: content.into(),
            tool_calls: Vec::new(),
            tool_call_id: None,
            tool_name: None,
        }
    }

    pub fn assistant(content: impl Into<String>, tool_calls: Vec<ToolCall>) -> Self {
        Self {
            role: Role::Assistant,
            content: content.into(),
            tool_calls,
            tool_call_id: None,
            tool_name: None,
        }
    }

    pub fn tool_result(result: &ToolResult) -> Self {
        Self {
            role: Role::Tool,
            content: result.output.clone(),
            tool_calls: Vec::new(),
            tool_call_id: Some(result.call_id.clone()),
            tool_name: Some(result.name.clone()),
        }
    }
}

/// Metadata exposed to the model describing an available tool.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ToolSpec {
    pub name: String,
    pub description: String,
}

/// Normalized response returned from a single model call.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ModelOutput {
    pub text: String,
    pub tool_calls: Vec<ToolCall>,
}

impl ModelOutput {
    pub fn text(content: impl Into<String>) -> Self {
        Self {
            text: content.into(),
            tool_calls: Vec::new(),
        }
    }

    pub fn with_tools(text: impl Into<String>, tool_calls: Vec<ToolCall>) -> Self {
        Self {
            text: text.into(),
            tool_calls,
        }
    }
}

/// Why an agent turn stopped.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StopReason {
    FinalAnswer,
    MaxStepsReached,
}

/// Lifecycle events emitted during a turn so UI/loggers can observe progress.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AgentEvent {
    TurnStart,
    StepStart {
        step: usize,
    },
    ModelResponse {
        step: usize,
        text: String,
        tool_call_count: usize,
    },
    ToolStart {
        step: usize,
        call: ToolCall,
    },
    ToolEnd {
        step: usize,
        result: ToolResult,
    },
    TurnEnd {
        steps: usize,
        stop_reason: StopReason,
    },
}

/// Result returned when a full turn completes.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TurnOutcome {
    pub reply: String,
    pub steps: usize,
    pub stop_reason: StopReason,
}

/// Configuration for the agent loop.
#[derive(Debug, Clone)]
pub struct AgentConfig {
    pub system_prompt: String,
    pub max_steps: usize,
}

impl Default for AgentConfig {
    fn default() -> Self {
        Self {
            system_prompt: "You are Athena, a minimalist personal assistant. Use tools when needed and answer concisely."
                .to_string(),
            max_steps: 12,
        }
    }
}

/// Errors that abort a turn immediately rather than being fed back to the model.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AgentError {
    EmptyInput,
    InvalidConfig(String),
    ModelFailure(String),
}

impl fmt::Display for AgentError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::EmptyInput => write!(f, "input cannot be empty"),
            Self::InvalidConfig(msg) => write!(f, "invalid config: {msg}"),
            Self::ModelFailure(msg) => write!(f, "model error: {msg}"),
        }
    }
}

impl std::error::Error for AgentError {}
