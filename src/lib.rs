pub mod agent;
pub mod agent_loop;
pub mod compaction;
pub mod fs_atomic;
pub mod history;
pub mod model;
pub mod protocol;
pub mod providers;
pub mod sandbox;
pub mod session;
pub mod skills;
pub mod thread_manager;
pub mod tool;
pub mod types;
pub mod web;
pub mod wire;
pub mod workspace;

pub use agent::Agent;
pub use agent_loop::{
    AllowAllGate, ApprovalGate, run_turn, run_turn_with_gate, run_turn_with_hooks,
};
pub use compaction::{
    CompactionConfig, CompactionOutcome, CompactionRequest, TurnGroup,
    compute_target_summary_tokens, estimate_message_tokens, estimate_messages_tokens,
    estimate_tokens, extractive_fallback_summary, group_turn_entries, head_tail_truncate,
    is_context_overflow_error, partition_turns, prune_tool_outputs, run_compaction,
};
pub use fs_atomic::{
    FileFingerprint, atomic_write_file, atomic_write_file_checked, cleanup_stale_tmp_files,
};
pub use history::{
    ConversationHistory, HistoryEntry, HistoryEntryKind, InMemoryStore, JsonlSessionStore,
    SessionMeta, SessionStore, normalize_messages_for_model, now_millis,
};
pub use model::Model;
pub use protocol::{
    AgentSession, ErrorCode, Event, EventSink, Op, PendingApprovals, SessionStatus,
    deny_all_pending, new_pending_approvals, run_channel_session,
};
pub use providers::{
    DemoModel, OllamaModel, OpenAICompatModel, ProviderDescriptor, ProviderRegistry,
    SwitchableModel,
};
pub use sandbox::{
    CommandResult, CommandSpec, NetworkAccess, SandboxBackend, SandboxMode, SandboxPolicy,
    SandboxRunner, SharedSandboxPolicy, SystemSandboxRunner, build_seatbelt_profile,
    register_sandbox_tools,
};
pub use session::{
    AgentFactory, SessionError, SessionInfo, SessionManager, StateSnapshot, WorkspaceSnapshot,
};
pub use skills::{
    SkillDocument, SkillRegistry, SkillScope, SkillSpec, format_skill_block, parse_skill_markdown,
    register_skill_tool,
};
pub use thread_manager::{
    TaskContext, ThreadKind, ThreadManager, ThreadManagerConfig, ThreadSnapshot, ThreadState,
    Threader,
};
pub use tool::{FnTool, Tool, ToolRegistry};
pub use types::{
    AgentConfig, AgentError, AgentEvent, ApprovalDecision, Message, ModelOutput, PermissionMode,
    Role, StopReason, TokenUsage, ToolCall, ToolResult, ToolRisk, ToolSpec, TurnOutcome,
    needs_approval,
};
pub use web::{WebServer, WebShutdownHandle};
pub use workspace::{
    Workspace, extract_string_arg, register_workspace_tools, register_workspace_tools_with_sandbox,
};
