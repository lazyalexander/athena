pub mod agent;
pub mod agent_loop;
pub mod checkpoint;
pub mod compaction;
pub mod context;
pub mod eval;
pub mod fs_atomic;
pub mod history;
pub mod hooks;
pub mod lsp;
pub mod mcp;
pub mod memory;
pub mod model;
pub mod permissions;
pub mod plan;
pub mod project_doc;
pub mod protocol;
pub mod providers;
pub mod sandbox;
pub mod session;
pub mod skills;
pub mod subagent;
pub mod terminal;
pub mod thread_manager;
pub mod tool;
pub mod types;
pub mod web;
pub mod wire;
pub mod workspace;

pub use agent::Agent;
pub use agent_loop::{
    AllowAllGate, ApprovalGate, TurnWalItem, run_turn, run_turn_full, run_turn_full_with_plan,
    run_turn_with_gate, run_turn_with_hooks, run_turn_with_policy, run_turn_with_runtime,
};
pub use checkpoint::{
    CheckpointSummary, SharedCheckpoints, TurnCheckpointManager, UndoSummary,
};
pub use compaction::{
    CompactionConfig, CompactionOutcome, CompactionRequest, TurnGroup,
    compute_target_summary_tokens, estimate_message_tokens, estimate_messages_tokens,
    estimate_tokens, extractive_fallback_summary, group_turn_entries, head_tail_truncate,
    is_context_overflow_error, partition_turns, prune_tool_outputs, run_compaction,
};
pub use context::{EnvironmentContext, render_environment_update};
pub use eval::{
    CaseDiffStatus, EvalAgentFactory, EvalBudgets, EvalCase, EvalCaseComparison, EvalCaseSummary,
    EvalComparison, EvalGatePolicy, EvalGrader, EvalGraderResult, EvalInput, EvalRunConfig,
    EvalRunSummary, EvalSetup, EvalSuite, EvalToolRecord, EvalTrialResult, ExpectedStopReason,
    compare_eval_runs, filter_eval_cases, load_eval_suite, load_eval_summary, run_eval_suite,
    sanitize_eval_id,
};
pub use fs_atomic::{
    FileFingerprint, atomic_write_file, atomic_write_file_checked, cleanup_stale_tmp_files,
};
pub use history::{
    ConversationHistory, HistoryEntry, HistoryEntryKind, InMemoryStore, JsonlSessionStore,
    ProjectionContext, SessionMeta, SessionStore, normalize_messages_for_model, now_millis,
};
pub use hooks::{
    HookEvent, HookRule, HookRunOutcome, HookRunner, HooksConfig, PreToolHookVerdict,
    SharedHookRunner,
};
pub use lsp::{LspConfig, LspManager, LspServerConfig, register_lsp_tools};
pub use mcp::{
    McpConfig, McpManager, McpServerConfig, McpServerStatus, McpToolSpec, register_mcp_tools,
};
pub use memory::{
    DEFAULT_MEMORY_INDEX_MAX_BYTES, DEFAULT_MEMORY_INDEX_MAX_LINES, DistillReport,
    MemoryDistillState, MemoryIndexEntry, MemoryKind, MemoryScope, MemorySnapshot, MemoryStore,
    MemoryTopic, SessionWatermark, distill_workspace_memories, register_memory_tools,
};
pub use model::Model;
pub use permissions::{
    PermissionPolicy, SharedPermissionPolicy, detect_dangerous_command, extract_command_prefix,
    has_shell_chaining_or_redirect, is_sandbox_escalation,
};
pub use plan::{
    PlanItem, PlanItemStatus, PlanState, SharedPlanState, apply_todo_command,
    parse_plan_items_value, parse_update_plan_args, register_plan_tool,
};
pub use project_doc::{
    DEFAULT_PROJECT_DOC_MAX_BYTES, ProjectDocBundle, ProjectDocConfig, ProjectDocEntry,
    ProjectDocScope,
};
pub use protocol::{
    AgentSession, ErrorCode, Event, EventSink, Op, PendingApprovals, SessionStatus,
    deny_all_pending, map_agent_event, new_pending_approvals, run_channel_session,
};
pub use providers::{
    AnthropicModel, CustomProviderEntry, CustomProvidersConfig, DemoModel, OllamaModel,
    OpenAICompatModel, ProviderDescriptor, ProviderRegistry, ProviderTestInput,
    ProviderUpsertInput, RetryPolicy, SwitchableModel, mask_api_key, resolve_provider_model_spec,
};
pub use sandbox::{
    CommandOutputGuard, CommandOutputHub, CommandResult, CommandSpec, NetworkAccess,
    SandboxBackend, SandboxMode, SandboxPolicy, SandboxRunner, SharedSandboxPolicy,
    SystemSandboxRunner, build_bwrap_args, build_seatbelt_profile, register_sandbox_tools,
    register_sandbox_tools_with_stream, resolve_bwrap_binary,
};
pub use session::{
    AgentFactory, SessionError, SessionInfo, SessionManager, StateSnapshot, WorkspaceSnapshot,
};
pub use skills::{
    SkillDocument, SkillRegistry, SkillScope, SkillSpec, format_skill_block, parse_skill_markdown,
    register_skill_tool,
};
pub use subagent::{
    READONLY_TOOL_ALLOWLIST, SharedSubagentStore, SubagentConfig, SubagentModelFactory,
    SubagentOutcome, SubagentProfile, SubagentProgress, SubagentProgressHub, SubagentRegistry,
    SubagentScope, SubagentStore, WorktreeWorkerOutcome, register_subagent_tool,
    register_subagent_tool_with_options, register_worktree_worker_tool, run_readonly_subagent,
    run_subagent_with_profile, run_worktree_worker,
};
pub use terminal::{TerminalManager, TerminalSummary, register_terminal_tools};
pub use thread_manager::{
    TaskContext, ThreadKind, ThreadManager, ThreadManagerConfig, ThreadSnapshot, ThreadState,
    Threader,
};
pub use tool::{DEFAULT_MAX_TOOL_OUTPUT_CHARS, FnTool, Tool, ToolRegistry};
pub use types::{
    AgentConfig, AgentError, AgentEvent, ApprovalDecision, Message, ModelOutput, PermissionMode,
    Role, StopReason, StreamDeltaKind, TokenUsage, ToolCall, ToolResult, ToolRisk, ToolSpec,
    TurnOutcome, needs_approval,
};
pub use web::{WebServer, WebShutdownHandle};
pub use workspace::{
    EditHunk, Workspace, extract_string_arg, register_readonly_workspace_tools,
    register_workspace_tools, register_workspace_tools_with_options,
    register_workspace_tools_with_sandbox, unified_diff_preview,
};
