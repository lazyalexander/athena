pub mod agent;
pub mod agent_loop;
pub mod model;
pub mod protocol;
pub mod session;
pub mod tool;
pub mod types;
pub mod web;
pub mod wire;
pub mod workspace;

pub use agent::Agent;
pub use agent_loop::run_turn;
pub use model::Model;
pub use protocol::{
    AgentSession, ErrorCode, Event, EventSink, Op, SessionStatus, run_channel_session,
};
pub use session::{
    AgentFactory, SessionError, SessionInfo, SessionManager, StateSnapshot, WorkspaceSnapshot,
};
pub use tool::{FnTool, Tool, ToolRegistry};
pub use types::{
    AgentConfig, AgentError, AgentEvent, Message, ModelOutput, Role, StopReason, ToolCall,
    ToolResult, ToolSpec, TurnOutcome,
};
pub use web::{WebServer, WebShutdownHandle};
pub use workspace::{Workspace, register_workspace_tools};
