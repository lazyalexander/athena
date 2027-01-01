use std::io::{self, BufRead, Read, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, mpsc};
use std::thread;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use serde_json::json;

static SHUTDOWN_SIGNALED: AtomicBool = AtomicBool::new(false);
static CLI_INTERRUPT_SIGNALED: AtomicBool = AtomicBool::new(false);

#[cfg(unix)]
extern "C" fn handle_shutdown_signal(_sig: i32) {
    SHUTDOWN_SIGNALED.store(true, Ordering::SeqCst);
}

#[cfg(unix)]
extern "C" fn handle_cli_sigint(_sig: i32) {
    CLI_INTERRUPT_SIGNALED.store(true, Ordering::SeqCst);
}

#[cfg(unix)]
fn install_shutdown_signal_handlers() {
    const SIGINT: i32 = 2;
    const SIGTERM: i32 = 15;
    unsafe extern "C" {
        fn signal(sig: i32, handler: extern "C" fn(i32)) -> usize;
    }
    unsafe {
        let _ = signal(SIGINT, handle_shutdown_signal);
        let _ = signal(SIGTERM, handle_shutdown_signal);
    }
}

#[cfg(unix)]
fn install_cli_interrupt_handler() {
    const SIGINT: i32 = 2;
    unsafe extern "C" {
        fn signal(sig: i32, handler: extern "C" fn(i32)) -> usize;
        fn siginterrupt(sig: i32, flag: i32) -> i32;
    }
    unsafe {
        let _ = signal(SIGINT, handle_cli_sigint);
        let _ = siginterrupt(SIGINT, 1);
    }
}

#[cfg(not(unix))]
fn install_shutdown_signal_handlers() {}

#[cfg(not(unix))]
fn install_cli_interrupt_handler() {}

use athena::wire::event_to_json;
use athena::{
    Agent, AgentConfig, AgentError, AgentEvent, AgentFactory, ApprovalDecision, ApprovalGate,
    CaseDiffStatus, CommandOutputHub, ConversationHistory, CustomProvidersConfig,
    EnvironmentContext, EvalAgentFactory, EvalComparison, EvalRunConfig, EvalRunSummary, Event,
    FnTool, HookRunner, HooksConfig, JsonlSessionStore, LspManager, McpConfig, McpManager,
    MemoryKind, MemoryScope, MemorySnapshot, MemoryStore, NetworkAccess, Op, PermissionMode,
    PermissionPolicy, PlanState, ProjectDocBundle, ProviderRegistry, SandboxMode, SandboxPolicy,
    SessionManager, SessionMeta, SharedPlanState, SkillRegistry, StopReason, StreamDeltaKind,
    SubagentConfig, SubagentModelFactory, SubagentProgressHub, SubagentRegistry, SubagentStore,
    SwitchableModel, TerminalManager, ToolCall, ToolRegistry, TurnCheckpointManager, WebServer,
    Workspace, compare_eval_runs, filter_eval_cases, load_eval_suite, load_eval_summary,
    map_agent_event, now_millis, register_lsp_tools, register_mcp_tools, register_memory_tools,
    register_plan_tool, register_sandbox_tools_with_stream, register_skill_tool,
    register_subagent_tool_with_options, register_terminal_tools, register_worktree_worker_tool,
    register_workspace_tools_with_options, resolve_provider_model_spec, run_eval_suite,
};

fn build_workspace_agent(
    ws: &Workspace,
    registry: Arc<ProviderRegistry>,
) -> Agent<SwitchableModel> {
    build_workspace_agent_with_store(ws, registry, None)
}

fn build_workspace_agent_with_store(
    ws: &Workspace,
    registry: Arc<ProviderRegistry>,
    persisted: Option<(ConversationHistory, SessionMeta)>,
) -> Agent<SwitchableModel> {
    let project_docs = ProjectDocBundle::for_workspace(&ws.root);
    let skills = SkillRegistry::for_workspace(&ws.root);
    let memory_store = MemoryStore::for_workspace(&ws.root);
    let memory_snapshot = MemorySnapshot::load(&memory_store);
    let mut default_config = AgentConfig::default();
    if let Ok(raw_steps) = std::env::var("ATHENA_MAX_STEPS")
        && let Ok(parsed) = raw_steps.trim().parse::<usize>()
        && parsed > 0
    {
        default_config.max_steps = parsed;
    }
    let sandbox_policy_raw = SandboxPolicy::for_workspace(&ws.root);
    let env_ctx = EnvironmentContext::for_workspace(
        &ws.root,
        sandbox_policy_raw.mode,
        sandbox_policy_raw.network,
        default_config.permission_mode,
    );
    let sandbox_policy = sandbox_policy_raw.shared();
    let permission_policy = PermissionPolicy::default().shared();
    let checkpoints = TurnCheckpointManager::new(&ws.root).shared();
    let cancel_flag = Arc::new(AtomicBool::new(false));
    let mut tools = ToolRegistry::new();
    register_workspace_tools_with_options(
        &mut tools,
        ws.clone(),
        Some(Arc::clone(&sandbox_policy)),
        Some(Arc::clone(&checkpoints)),
    );
    register_skill_tool(&mut tools, skills.clone());
    register_memory_tools(&mut tools, memory_store.clone());
    let lsp_manager = Arc::new(LspManager::for_workspace(&ws.root));
    register_lsp_tools(&mut tools, ws.clone(), lsp_manager);
    let subagent_registry = Arc::clone(&registry);
    let subagent_model_factory: SubagentModelFactory = Arc::new(move |provider, model| {
        let custom = CustomProvidersConfig::load_default();
        let env_provider = std::env::var("ATHENA_SUBAGENT_PROVIDER")
            .ok()
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty());
        let env_model = std::env::var("ATHENA_SUBAGENT_MODEL")
            .ok()
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty());
        let (default_p, default_m) = subagent_registry.default_selection_with_custom(&custom);
        let chosen_p = provider
            .map(ToString::to_string)
            .or(env_provider)
            .unwrap_or(default_p);
        let chosen_m = model
            .map(ToString::to_string)
            .or(env_model)
            .or(default_m);
        subagent_registry
            .build_model_with_custom(&chosen_p, chosen_m.as_deref(), &custom)
            .map(|(_, _, m)| m)
    });
    let subagent_registry = SubagentRegistry::for_workspace(&ws.root);
    let subagent_store = SubagentStore::default().shared();
    let subagent_progress = SubagentProgressHub::default();
    let worker_factory = Arc::clone(&subagent_model_factory);
    register_subagent_tool_with_options(
        &mut tools,
        ws.clone(),
        subagent_model_factory,
        Some(memory_store),
        Some(skills.clone()),
        Some(project_docs.clone()),
        Arc::clone(&cancel_flag),
        SubagentConfig::default(),
        subagent_registry,
        subagent_store,
        Some(subagent_progress.clone()),
    );
    register_worktree_worker_tool(
        &mut tools,
        ws.clone(),
        worker_factory,
        Some(project_docs.clone()),
        Arc::clone(&cancel_flag),
        12,
        default_config.max_parallel_tools,
        Some(subagent_progress.clone()),
    );
    let mcp_cfg = McpConfig::for_workspace(&ws.root);
    if !mcp_cfg.servers.is_empty() {
        let mcp_mgr = McpManager::connect(&mcp_cfg);
        let _ = register_mcp_tools(&mut tools, &mcp_mgr);
        for st in mcp_mgr.statuses() {
            if let Some(err) = &st.error {
                eprintln!("MCP server '{}' warning: {err}", st.name);
            }
        }
    }
    let command_output = CommandOutputHub::default();
    register_sandbox_tools_with_stream(
        &mut tools,
        Arc::clone(&sandbox_policy),
        Arc::clone(&cancel_flag),
        Some(command_output.clone()),
    );
    let terminal_manager = Arc::new(TerminalManager::new());
    register_terminal_tools(&mut tools, Arc::clone(&sandbox_policy), terminal_manager);
    let plan_state = SharedPlanState::default();
    register_plan_tool(&mut tools, Arc::clone(&plan_state));
    tools.register(
        FnTool::new(
            "current_time",
            "Returns the current UTC timestamp (ISO-8601) and UNIX epoch seconds.",
            |_| {
                let secs = SystemTime::now()
                    .duration_since(UNIX_EPOCH)
                    .map_err(|e| e.to_string())?
                    .as_secs();
                Ok(format_utc_and_unix(secs))
            },
        )
        .parallel_safe()
        .with_parameters(r#"{"type":"object","properties":{}}"#),
    );
    let hook_runner = HookRunner::for_workspace(&ws.root).shared();
    let model_backend = SwitchableModel::from_live_registry(Arc::clone(&registry));
    let mut agent = match persisted {
        Some((history, meta)) => {
            Agent::with_history(model_backend, tools, default_config, history, Some(meta))
        }
        None => Agent::new(model_backend, tools, default_config),
    }
    .with_project_docs(project_docs)
    .with_env_context(env_ctx)
    .with_memory_snapshot(memory_snapshot)
    .with_skills(skills)
    .with_sandbox_policy(sandbox_policy)
    .with_permission_policy(permission_policy)
    .with_workspace(ws.clone())
    .with_checkpoints(checkpoints)
    .with_plan_state(plan_state)
    .with_subagent_progress(subagent_progress)
    .with_command_output(command_output)
    .with_hooks(hook_runner)
    .with_cancel_signal(cancel_flag);
    if let Some((cp, cm, comp_model)) = registry.build_compactor_model() {
        agent = agent.with_labeled_compactor(cp, cm, comp_model);
    }
    agent
}

fn runtime_factory(registry: Arc<ProviderRegistry>) -> AgentFactory<SwitchableModel> {
    Box::new(move |ws: &Workspace| build_workspace_agent(ws, Arc::clone(&registry)))
}

fn is_terminal_event(
    event: &Event,
    expected_op_id: &str,
    expects_compaction_terminal: bool,
) -> bool {
    match event {
        Event::CompactionCompleted { op_id, .. } => {
            expects_compaction_terminal && op_id == expected_op_id
        }
        Event::PlanUpdated {
            op_id, from_tool, ..
        } => !*from_tool && op_id == expected_op_id,
        Event::TurnCompleted { .. }
        | Event::PermissionModeChanged { .. }
        | Event::PlanModeChanged { .. }
        | Event::ModelChanged { .. }
        | Event::SandboxChanged { .. }
        | Event::SessionReset { .. }
        | Event::UndoCompleted { .. }
        | Event::ToolsList { .. }
        | Event::SkillsList { .. }
        | Event::SkillActivated { .. }
        | Event::SkillDeactivated { .. }
        | Event::HistorySnapshot { .. }
        | Event::Error { .. }
        | Event::ShutdownAck { .. } => true,
        _ => false,
    }
}

#[derive(Default)]
struct CliStreamRenderer {
    active_kind: Option<StreamDeltaKind>,
    streamed_text_in_step: bool,
    active_cmd_output: bool,
}

impl CliStreamRenderer {
    fn end_stream_line(&mut self) {
        if self.active_kind.take().is_some() || self.active_cmd_output {
            self.active_cmd_output = false;
            println!();
            let _ = io::stdout().flush();
        }
    }

    fn render(&mut self, event: &Event) {
        match event {
            Event::StepStarted { .. } => {
                self.end_stream_line();
                self.streamed_text_in_step = false;
            }
            Event::ModelDelta { kind, delta, .. } => {
                if delta.is_empty() {
                    return;
                }
                match (self.active_kind, *kind) {
                    (None, StreamDeltaKind::Reasoning) => {
                        print!("  [thinking] {delta}");
                    }
                    (Some(StreamDeltaKind::Reasoning), StreamDeltaKind::Reasoning) => {
                        print!("{delta}");
                    }
                    (Some(StreamDeltaKind::Reasoning), StreamDeltaKind::Text) => {
                        println!();
                        print!("{delta}");
                        self.streamed_text_in_step = true;
                    }
                    (_, StreamDeltaKind::Text) => {
                        print!("{delta}");
                        self.streamed_text_in_step = true;
                    }
                    (Some(StreamDeltaKind::Text), StreamDeltaKind::Reasoning) => {
                        println!();
                        print!("  [thinking] {delta}");
                    }
                }
                self.active_kind = Some(*kind);
                let _ = io::stdout().flush();
            }
            Event::ModelOutput {
                tool_call_count,
                reasoning,
                ..
            } => {
                let had_reasoning_stream = self.active_kind == Some(StreamDeltaKind::Reasoning);
                self.end_stream_line();
                if !had_reasoning_stream
                    && let Some(r) = reasoning
                    && !r.trim().is_empty()
                {
                    println!("  [thinking] {}", r.trim());
                }
                if *tool_call_count > 0 {
                    self.streamed_text_in_step = false;
                }
            }
            Event::TurnCompleted {
                reply,
                steps,
                stop_reason,
                ..
            } => {
                self.end_stream_line();
                if *stop_reason == StopReason::FinalAnswer {
                    if !self.streamed_text_in_step {
                        println!("{reply}");
                    }
                } else {
                    println!("Stopped after {steps} steps: {stop_reason:?}");
                }
                self.streamed_text_in_step = false;
            }
            Event::ToolOutputDelta { chunk, .. } => {
                if !chunk.is_empty() {
                    if self.active_kind.take().is_some() {
                        println!();
                    }
                    print!("{chunk}");
                    let _ = io::stdout().flush();
                    self.active_cmd_output = !chunk.ends_with('\n');
                }
            }
            _ => {
                self.end_stream_line();
                render_tui_event(event);
            }
        }
    }
}

fn render_tui_event(event: &Event) {
    match event {
        Event::SessionReady {
            session_id,
            tools,
            permission_mode,
            provider,
            model,
        } => {
            println!(
                "Athena session [{session_id}] ready (model: {provider}:{model}, {} tools, permission: {}). Type /help for commands.",
                tools.len(),
                permission_mode.as_str()
            );
        }
        Event::PermissionModeChanged { mode, .. } => {
            println!("Permission mode set to: {}", mode.as_str());
        }
        Event::PlanModeChanged { enabled, .. } => {
            println!(
                "Plan mode set to: {}",
                if *enabled { "on (read-only planning)" } else { "off (normal execution)" }
            );
        }
        Event::ModelChanged {
            provider, model, ..
        } => {
            println!("Switched model to: {provider}:{model}");
        }
        Event::SandboxChanged { mode, network, .. } => {
            println!(
                "Sandbox updated: mode={}, network={}",
                mode.as_str(),
                network.as_str()
            );
        }
        Event::ApprovalResolved {
            approval_id,
            decision,
            ..
        } => {
            println!("  [approval {approval_id}] -> {}", decision.as_str());
        }
        Event::ToolStarted { step, call, .. } => {
            println!("  [step {step}] -> {}({})", call.name, call.args);
        }
        Event::ToolFinished { step, result, .. } => {
            let tag = if result.is_error { "err" } else { "ok" };
            println!("  [step {step}] <- [{tag}] {}", result.output);
        }
        Event::SubagentProgress {
            subagent_id,
            profile,
            phase,
            step,
            detail,
            ..
        } => {
            println!("  [subagent {subagent_id} ({profile}) step {step}] {phase}: {detail}");
        }
        Event::PlanUpdated {
            step,
            explanation,
            items,
            ..
        } => {
            let mut snap = PlanState::default();
            snap.apply(explanation.clone(), items.clone(), 0);
            if let Some(s) = step {
                println!("  [step {s}] {}", snap.format_plain());
            } else {
                println!("{}", snap.format_plain());
            }
        }
        Event::HookExecuted {
            step,
            event,
            command,
            ok,
            blocked,
            output,
            ..
        } => {
            let status = if *blocked {
                "BLOCKED"
            } else if *ok {
                "ok"
            } else {
                "err"
            };
            if output.trim().is_empty() {
                println!("  [step {step}] # hook {event} ({command}) -> {status}");
            } else {
                println!("  [step {step}] # hook {event} ({command}) -> {status}: {output}");
            }
        }
        Event::CompactionStarted { manual, .. } => {
            let tag = if *manual { "manual" } else { "auto" };
            println!("  [compaction] starting ({tag})...");
        }
        Event::CompactionCompleted {
            compacted_turns,
            kept_turns,
            tokens_before,
            tokens_after,
            used_fallback,
            skipped_reason,
            ..
        } => {
            if let Some(reason) = skipped_reason {
                println!("  [compaction] skipped: {reason}");
            } else {
                let mode = if *used_fallback { "fallback" } else { "llm" };
                println!(
                    "  [compaction] {compacted_turns} turn(s) -> summary ({kept_turns} kept), ~{tokens_before} -> ~{tokens_after} tokens [{mode}]"
                );
            }
        }
        Event::TurnCompleted {
            reply,
            steps,
            stop_reason,
            ..
        } => {
            if *stop_reason == StopReason::FinalAnswer {
                println!("{reply}");
            } else {
                println!("Stopped after {steps} steps: {stop_reason:?}");
            }
        }
        Event::ToolsList { tools, .. } => {
            for tool in tools {
                println!(
                    "  - {} [{}]: {}",
                    tool.name,
                    tool.risk.as_str(),
                    tool.description
                );
            }
        }
        Event::SkillsList {
            skills,
            active_skills,
            ..
        } => {
            if skills.is_empty() {
                println!("No skills found in workspace (.athena/skills) or ~/.athena/skills.");
            } else {
                for sk in skills {
                    let active = if active_skills
                        .iter()
                        .any(|a| a.eq_ignore_ascii_case(&sk.name))
                    {
                        " [pinned]"
                    } else {
                        ""
                    };
                    println!(
                        "  - {} [{}]{}: {}",
                        sk.name,
                        sk.scope.as_str(),
                        active,
                        sk.description
                    );
                }
            }
        }
        Event::SkillActivated { skill, .. } => {
            println!("Skill pinned: {} [{}]", skill.name, skill.scope.as_str());
        }
        Event::SkillDeactivated { name, .. } => {
            println!("Skill unpinned: {name}");
        }
        Event::SessionReset { .. } => {
            println!("Conversation reset.");
        }
        Event::UndoCompleted {
            checkpoint_id,
            restored_files,
            removed_files,
            ..
        } => {
            println!(
                "Undid checkpoint #{checkpoint_id}: restored [{}], removed [{}]",
                restored_files.join(", "),
                removed_files.join(", ")
            );
        }
        Event::Error { code, message, .. } => {
            eprintln!("Error [{}]: {message}", code.as_str());
        }
        _ => {}
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum OutputFormat {
    Text,
    Json,
    StreamJson,
}

impl OutputFormat {
    fn parse(raw: &str) -> Option<Self> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "text" | "plain" => Some(Self::Text),
            "json" => Some(Self::Json),
            "stream-json" | "stream_json" | "jsonl" => Some(Self::StreamJson),
            _ => None,
        }
    }
}

#[derive(Debug, Clone)]
struct CliOptions {
    web_addr: Option<String>,
    prompt: Option<String>,
    output_format: OutputFormat,
    output_format_explicit: bool,
    json_flag: bool,
    permission_mode: Option<PermissionMode>,
    sandbox_mode: Option<SandboxMode>,
    network_access: Option<NetworkAccess>,
    plan_mode: bool,
    max_steps: Option<usize>,
    provider: Option<String>,
    model: Option<String>,
    workspace: Option<PathBuf>,
    save_session: bool,
    show_help: bool,
    show_version: bool,
}

impl CliOptions {
    fn parse(args: &[String]) -> Result<Self, String> {
        let mut opts = Self {
            web_addr: None,
            prompt: None,
            output_format: OutputFormat::Text,
            output_format_explicit: false,
            json_flag: false,
            permission_mode: None,
            sandbox_mode: None,
            network_access: None,
            plan_mode: false,
            max_steps: None,
            provider: None,
            model: None,
            workspace: None,
            save_session: false,
            show_help: false,
            show_version: false,
        };

        let mut i = 0;
        while i < args.len() {
            let arg = &args[i];
            let next_val = |flag: &str, idx: &mut usize| -> Result<String, String> {
                *idx += 1;
                args.get(*idx)
                    .cloned()
                    .ok_or_else(|| format!("missing value for {flag}"))
            };

            if arg == "-h" || arg == "--help" {
                opts.show_help = true;
            } else if arg == "-V" || arg == "--version" {
                opts.show_version = true;
            } else if arg == "--web" {
                let addr = args
                    .get(i + 1)
                    .filter(|next| !next.starts_with('-'))
                    .cloned();
                if let Some(a) = addr {
                    i += 1;
                    opts.web_addr = Some(a);
                } else {
                    opts.web_addr = Some("127.0.0.1:8787".to_string());
                }
            } else if let Some(addr) = arg.strip_prefix("--web=") {
                opts.web_addr = Some(addr.to_string());
            } else if arg == "--json" {
                opts.json_flag = true;
                if !opts.output_format_explicit {
                    opts.output_format = OutputFormat::StreamJson;
                }
            } else if arg == "-p" || arg == "--prompt" {
                opts.prompt = Some(next_val(arg, &mut i)?);
            } else if let Some(val) = arg.strip_prefix("--prompt=") {
                opts.prompt = Some(val.to_string());
            } else if arg == "--output-format" {
                let raw = next_val(arg, &mut i)?;
                opts.output_format = OutputFormat::parse(&raw)
                    .ok_or_else(|| format!("invalid --output-format '{raw}' (expected: text, json, stream-json)"))?;
                opts.output_format_explicit = true;
            } else if let Some(raw) = arg.strip_prefix("--output-format=") {
                opts.output_format = OutputFormat::parse(raw)
                    .ok_or_else(|| format!("invalid --output-format '{raw}' (expected: text, json, stream-json)"))?;
                opts.output_format_explicit = true;
            } else if arg == "--permission-mode" || arg == "--perm" {
                let raw = next_val(arg, &mut i)?;
                opts.permission_mode = Some(PermissionMode::parse(&raw).ok_or_else(|| {
                    format!("invalid {arg} '{raw}' (expected: never, necessary, always)")
                })?);
            } else if let Some(raw) = arg
                .strip_prefix("--permission-mode=")
                .or_else(|| arg.strip_prefix("--perm="))
            {
                opts.permission_mode = Some(PermissionMode::parse(raw).ok_or_else(|| {
                    format!("invalid permission mode '{raw}' (expected: never, necessary, always)")
                })?);
            } else if arg == "--sandbox" {
                let raw = next_val(arg, &mut i)?;
                opts.sandbox_mode = Some(SandboxMode::parse(&raw).ok_or_else(|| {
                    format!("invalid --sandbox '{raw}' (expected: ro, ws, off)")
                })?);
            } else if let Some(raw) = arg.strip_prefix("--sandbox=") {
                opts.sandbox_mode = Some(SandboxMode::parse(raw).ok_or_else(|| {
                    format!("invalid --sandbox '{raw}' (expected: ro, ws, off)")
                })?);
            } else if arg == "--net" || arg == "--network" {
                let raw = next_val(arg, &mut i)?;
                opts.network_access = Some(NetworkAccess::parse(&raw).ok_or_else(|| {
                    format!("invalid {arg} '{raw}' (expected: denied, localhost, allowed)")
                })?);
            } else if let Some(raw) = arg
                .strip_prefix("--net=")
                .or_else(|| arg.strip_prefix("--network="))
            {
                opts.network_access = Some(NetworkAccess::parse(raw).ok_or_else(|| {
                    format!("invalid network policy '{raw}' (expected: denied, localhost, allowed)")
                })?);
            } else if arg == "--plan" {
                opts.plan_mode = true;
            } else if arg == "--max-steps" {
                let raw = next_val(arg, &mut i)?;
                let parsed = raw
                    .trim()
                    .parse::<usize>()
                    .map_err(|_| format!("invalid --max-steps '{raw}'"))?;
                if parsed == 0 {
                    return Err("--max-steps must be greater than 0".to_string());
                }
                opts.max_steps = Some(parsed);
            } else if let Some(raw) = arg.strip_prefix("--max-steps=") {
                let parsed = raw
                    .trim()
                    .parse::<usize>()
                    .map_err(|_| format!("invalid --max-steps '{raw}'"))?;
                if parsed == 0 {
                    return Err("--max-steps must be greater than 0".to_string());
                }
                opts.max_steps = Some(parsed);
            } else if arg == "--provider" {
                opts.provider = Some(next_val(arg, &mut i)?);
            } else if let Some(raw) = arg.strip_prefix("--provider=") {
                opts.provider = Some(raw.to_string());
            } else if arg == "-m" || arg == "--model" {
                opts.model = Some(next_val(arg, &mut i)?);
            } else if let Some(raw) = arg.strip_prefix("--model=") {
                opts.model = Some(raw.to_string());
            } else if arg == "-C" || arg == "--workspace" {
                opts.workspace = Some(PathBuf::from(next_val(arg, &mut i)?));
            } else if let Some(raw) = arg.strip_prefix("--workspace=") {
                opts.workspace = Some(PathBuf::from(raw));
            } else if arg == "--save-session" {
                opts.save_session = true;
            } else if arg == "--ephemeral" || arg == "--no-session" {
                opts.save_session = false;
            } else {
                return Err(format!("unknown argument '{arg}' (run with --help for usage)"));
            }
            i += 1;
        }
        Ok(opts)
    }
}

fn resolve_initial_workspace(override_dir: Option<&Path>) -> PathBuf {
    if let Some(dir) = override_dir {
        return dir.to_path_buf();
    }
    std::env::current_dir().unwrap_or_else(|_| PathBuf::from("."))
}

fn print_cli_help() {
    println!(
        "Athena ({}) — minimalist Rust coding agent

USAGE:
    athena [OPTIONS]

MODES:
    (default)                       Start interactive CLI session
    --web [ADDR]                    Start Web UI server (default: 127.0.0.1:8787)
    -p, --prompt <PROMPT|->         Run non-interactive headless turn and exit (`-` reads stdin)
    eval <list|run|compare> ...     Run, inspect, or compare offline/live agent eval suites

OPTIONS:
    -C, --workspace <DIR>           Target workspace directory (default: current directory)
    --output-format <FMT>           Headless output format: text | json | stream-json
    --json                          Emit JSONL events (sets stream-json in headless mode)
    --provider <NAME>               Model provider (demo, ollama, anthropic, openai, deepseek)
    -m, --model <MODEL>             Model name or <provider>:<model>
    --permission-mode, --perm <M>   Approval mode: never | necessary | always
    --sandbox <MODE>                Sandbox filesystem mode: ro | ws | off
    --net <POLICY>                  Sandbox network access: denied | localhost | allowed
    --plan                          Start in kernel-enforced read-only Plan Mode
    --max-steps <N>                 Maximum ReAct steps per turn
    --save-session                  Persist headless turn under .athena/sessions (default: ephemeral)
    --ephemeral                     Do not write headless session files (default for -p)
    -h, --help                      Show this help message
    -V, --version                   Show version

HEADLESS EXIT CODES:
    0   Completed with FinalAnswer
    1   Runtime, configuration, or model error
    2   Reached --max-steps limit without FinalAnswer
    130 Interrupted (SIGINT / SIGTERM)",
        env!("CARGO_PKG_VERSION")
    );
}

#[cfg(unix)]
fn stdin_is_tty() -> bool {
    unsafe extern "C" {
        fn isatty(fd: i32) -> i32;
    }
    unsafe { isatty(0) != 0 }
}

#[cfg(not(unix))]
fn stdin_is_tty() -> bool {
    true
}

fn read_bounded_stdin(max_bytes: usize) -> Result<String, String> {
    let mut buf = Vec::new();
    let stdin = io::stdin();
    let mut handle = stdin.lock().take((max_bytes + 1) as u64);
    handle
        .read_to_end(&mut buf)
        .map_err(|e| format!("failed to read stdin: {e}"))?;
    let truncated = buf.len() > max_bytes;
    if truncated {
        buf.truncate(max_bytes);
    }
    let mut text = String::from_utf8_lossy(&buf).to_string();
    if truncated {
        text.push_str("\n... [stdin truncated]");
    }
    Ok(text)
}

fn build_headless_prompt(raw_prompt: &str) -> Result<String, String> {
    const MAX_STDIN_BYTES: usize = 512 * 1024;
    if raw_prompt.trim() == "-" {
        let stdin_text = read_bounded_stdin(MAX_STDIN_BYTES)?;
        if stdin_text.trim().is_empty() {
            return Err("stdin was empty while using '-p -'".to_string());
        }
        return Ok(stdin_text);
    }
    if !stdin_is_tty() {
        let piped = read_bounded_stdin(MAX_STDIN_BYTES)?;
        if !piped.trim().is_empty() {
            return Ok(format!(
                "<stdin>\n{}\n</stdin>\n\n{}",
                piped.trim_end(),
                raw_prompt
            ));
        }
    }
    Ok(raw_prompt.to_string())
}

struct HeadlessApprovalGate {
    cancel_flag: Arc<AtomicBool>,
    denied_tools: Vec<String>,
}

impl HeadlessApprovalGate {
    fn new(cancel_flag: Arc<AtomicBool>) -> Self {
        Self {
            cancel_flag,
            denied_tools: Vec::new(),
        }
    }
}

impl ApprovalGate for HeadlessApprovalGate {
    fn request(
        &mut self,
        _step: usize,
        _approval_id: &str,
        call: &ToolCall,
        _reason: &str,
    ) -> ApprovalDecision {
        self.denied_tools.push(call.name.clone());
        ApprovalDecision::Deny
    }

    fn is_cancelled(&self) -> bool {
        if CLI_INTERRUPT_SIGNALED.load(Ordering::SeqCst) || SHUTDOWN_SIGNALED.load(Ordering::SeqCst)
        {
            self.cancel_flag.store(true, Ordering::SeqCst);
            return true;
        }
        self.cancel_flag.load(Ordering::SeqCst)
    }
}

fn resolve_cli_model_selection(
    provider_arg: Option<&str>,
    model_arg: Option<&str>,
    custom: &CustomProvidersConfig,
) -> (Option<String>, Option<String>) {
    resolve_provider_model_spec(provider_arg, model_arg, custom)
}

fn emit_headless_config_error(format: OutputFormat, code: &str, message: &str) -> i32 {
    if format == OutputFormat::Json {
        println!(
            "{}",
            json!({
                "ok": false,
                "stop_reason": null,
                "steps": 0,
                "reply": "",
                "error": { "code": code, "message": message },
            })
        );
    } else if format == OutputFormat::StreamJson {
        let ev = Event::Error {
            op_id: Some("op_1".to_string()),
            code: athena::ErrorCode::InvalidConfig,
            message: message.to_string(),
        };
        println!("{}", event_to_json(&ev));
    } else {
        eprintln!("Error [{code}]: {message}");
    }
    1
}

fn run_headless(opts: &CliOptions, workspace_dir: &Path, registry: Arc<ProviderRegistry>) -> i32 {
    install_cli_interrupt_handler();
    CLI_INTERRUPT_SIGNALED.store(false, Ordering::SeqCst);

    let Some(raw_prompt) = opts.prompt.as_deref() else {
        return emit_headless_config_error(opts.output_format, "empty_input", "missing prompt");
    };
    let prompt = match build_headless_prompt(raw_prompt) {
        Ok(p) => p,
        Err(err) => {
            return emit_headless_config_error(opts.output_format, "empty_input", &err);
        }
    };

    let ws = match Workspace::open("ws_headless", workspace_dir) {
        Ok(w) => w,
        Err(err) => {
            return emit_headless_config_error(opts.output_format, "invalid_config", &err);
        }
    };

    let session_id = if opts.save_session {
        format!("headless_{}_{}", now_millis(), std::process::id())
    } else {
        "headless".to_string()
    };

    let persisted = if opts.save_session {
        let store = JsonlSessionStore::for_workspace(&ws.root);
        let default_cfg = AgentConfig::default();
        let history = ConversationHistory::with_store(
            &session_id,
            default_cfg.system_prompt,
            Box::new(store),
        );
        let now = now_millis();
        let meta = SessionMeta {
            id: session_id.clone(),
            title: "Headless Run".to_string(),
            created_at_ms: now,
            updated_at_ms: now,
            permission_mode: default_cfg.permission_mode,
            provider: String::new(),
            model: String::new(),
            active_skills: Vec::new(),
            sandbox_mode: SandboxMode::WorkspaceWrite,
            network_access: NetworkAccess::Denied,
        };
        Some((history, meta))
    } else {
        None
    };

    let mut agent = build_workspace_agent_with_store(&ws, Arc::clone(&registry), persisted);

    let custom_cfg = CustomProvidersConfig::load_default();
    let (cli_provider, cli_model) =
        resolve_cli_model_selection(opts.provider.as_deref(), opts.model.as_deref(), &custom_cfg);
    if cli_provider.is_some() || cli_model.is_some() {
        let target_provider = cli_provider.unwrap_or_else(|| agent.model_label().0);
        if let Err(err) = agent.switch_model(&target_provider, cli_model.as_deref()) {
            return emit_headless_config_error(opts.output_format, "invalid_config", &err);
        }
    }
    if let Some(pm) = opts.permission_mode {
        agent.set_permission_mode(pm);
    }
    if opts.plan_mode {
        agent.set_plan_mode(true);
    }
    if opts.sandbox_mode.is_some() || opts.network_access.is_some() {
        agent.set_sandbox(opts.sandbox_mode, opts.network_access);
    }
    if let Some(max_steps) = opts.max_steps
        && let Err(err) = agent.set_max_steps(max_steps)
    {
        return emit_headless_config_error(opts.output_format, "invalid_config", &err);
    }

    let (provider, model) = agent.model_label();
    let cancel_flag = agent.cancel_signal();
    let mut gate = HeadlessApprovalGate::new(cancel_flag);

    let mut streamed_text_in_step = false;
    let mut text_printed_any = false;
    let mut tool_calls_log = Vec::new();
    let mut hooks_log = Vec::new();
    let mut current_step = 0usize;

    let op_id = "op_1".to_string();
    let outcome = agent.prompt_with_gate(
        &prompt,
        |ev| {
            match &ev {
                AgentEvent::StepStart { step } => {
                    current_step = *step;
                    streamed_text_in_step = false;
                }
                AgentEvent::ModelDelta { kind, delta, .. } => {
                    if opts.output_format == OutputFormat::Text
                        && *kind == StreamDeltaKind::Text
                        && !delta.is_empty()
                    {
                        print!("{delta}");
                        let _ = io::stdout().flush();
                        streamed_text_in_step = true;
                        text_printed_any = true;
                    }
                }
                AgentEvent::ModelResponse { tool_call_count, .. } => {
                    if opts.output_format == OutputFormat::Text && *tool_call_count > 0 {
                        if streamed_text_in_step {
                            println!();
                            let _ = io::stdout().flush();
                        }
                        streamed_text_in_step = false;
                    }
                }
                AgentEvent::ApprovalRequired { call, reason, .. } => {
                    if opts.output_format == OutputFormat::Text {
                        eprintln!(
                            "[headless] denied unapproved sensitive tool '{}' ({}); rerun with --permission-mode never if intended",
                            call.name,
                            reason.lines().next().unwrap_or("")
                        );
                    }
                }
                AgentEvent::ToolEnd { step, result } => {
                    tool_calls_log.push(json!({
                        "step": step,
                        "id": result.call_id,
                        "name": result.name,
                        "is_error": result.is_error,
                    }));
                }
                AgentEvent::HookExecuted {
                    step,
                    event,
                    command,
                    ok,
                    blocked,
                    output,
                } => {
                    hooks_log.push(json!({
                        "step": step,
                        "event": event,
                        "command": command,
                        "ok": ok,
                        "blocked": blocked,
                        "output": output,
                    }));
                }
                _ => {}
            }

            if opts.output_format == OutputFormat::StreamJson
                && let Some(wire_ev) = map_agent_event(&op_id, ev)
            {
                println!("{}", event_to_json(&wire_ev));
            }
        },
        &mut gate,
    );

    match outcome {
        Ok(out) => {
            let stop_str = match out.stop_reason {
                StopReason::FinalAnswer => "final_answer",
                StopReason::MaxStepsReached => "max_steps_reached",
            };
            let ok = out.stop_reason == StopReason::FinalAnswer;
            match opts.output_format {
                OutputFormat::StreamJson => {
                    let done_ev = Event::TurnCompleted {
                        op_id,
                        reply: out.reply,
                        steps: out.steps,
                        stop_reason: out.stop_reason,
                    };
                    println!("{}", event_to_json(&done_ev));
                }
                OutputFormat::Json => {
                    let err_val = if ok {
                        serde_json::Value::Null
                    } else {
                        json!({
                            "code": "max_steps_reached",
                            "message": format!("reached max steps ({}) without final answer", out.steps),
                        })
                    };
                    println!(
                        "{}",
                        json!({
                            "ok": ok,
                            "workspace": ws.root.display().to_string(),
                            "session_id": session_id,
                            "provider": provider,
                            "model": model,
                            "stop_reason": stop_str,
                            "steps": out.steps,
                            "reply": out.reply,
                            "usage": {
                                "prompt_tokens": out.usage.prompt_tokens,
                                "cached_tokens": out.usage.cached_tokens,
                                "completion_tokens": out.usage.completion_tokens,
                            },
                            "tool_calls": tool_calls_log,
                            "hooks": hooks_log,
                            "denied_tools": gate.denied_tools,
                            "error": err_val,
                        })
                    );
                }
                OutputFormat::Text => {
                    if ok {
                        if !streamed_text_in_step {
                            if text_printed_any {
                                println!();
                            }
                            println!("{}", out.reply);
                        } else {
                            println!();
                        }
                    } else {
                        if text_printed_any {
                            println!();
                        }
                        eprintln!(
                            "Error [max_steps_reached]: stopped after {} steps without final answer",
                            out.steps
                        );
                    }
                }
            }
            if ok { 0 } else { 2 }
        }
        Err(err) => {
            let (code, code_enum, exit_code) = match &err {
                AgentError::EmptyInput => ("empty_input", athena::ErrorCode::EmptyInput, 1),
                AgentError::InvalidConfig(_) => {
                    ("invalid_config", athena::ErrorCode::InvalidConfig, 1)
                }
                AgentError::ModelFailure(_) => ("model_failure", athena::ErrorCode::ModelFailure, 1),
                AgentError::Interrupted => ("interrupted", athena::ErrorCode::Interrupted, 130),
            };
            let usage = agent.session_usage();
            match opts.output_format {
                OutputFormat::StreamJson => {
                    let err_ev = Event::Error {
                        op_id: Some(op_id),
                        code: code_enum,
                        message: err.to_string(),
                    };
                    println!("{}", event_to_json(&err_ev));
                }
                OutputFormat::Json => {
                    println!(
                        "{}",
                        json!({
                            "ok": false,
                            "workspace": ws.root.display().to_string(),
                            "session_id": session_id,
                            "provider": provider,
                            "model": model,
                            "stop_reason": null,
                            "steps": current_step,
                            "reply": "",
                            "usage": {
                                "prompt_tokens": usage.prompt_tokens,
                                "cached_tokens": usage.cached_tokens,
                                "completion_tokens": usage.completion_tokens,
                            },
                            "tool_calls": tool_calls_log,
                            "hooks": hooks_log,
                            "denied_tools": gate.denied_tools,
                            "error": { "code": code, "message": err.to_string() },
                        })
                    );
                }
                OutputFormat::Text => {
                    if text_printed_any {
                        println!();
                    }
                    eprintln!("Error [{code}]: {err}");
                }
            }
            exit_code
        }
    }
}

fn prompt_cli_approval(
    stdin: &io::Stdin,
    stdout: &mut io::Stdout,
    json_mode: bool,
    step: usize,
    call: &athena::ToolCall,
    reason: &str,
) -> ApprovalDecision {
    if !json_mode {
        print!(
            "  [step {step}] ? permission required for {}({})\n    reason: {reason}\n    Allow? [y/s(ession)/N]: ",
            call.name, call.args
        );
        let _ = stdout.flush();
    }
    let mut answer = String::new();
    match stdin.lock().read_line(&mut answer) {
        Ok(0) | Err(_) => ApprovalDecision::Deny,
        Ok(_) if CLI_INTERRUPT_SIGNALED.load(Ordering::SeqCst) => ApprovalDecision::Deny,
        Ok(_) => ApprovalDecision::parse(&answer).unwrap_or(ApprovalDecision::Deny),
    }
}

fn print_providers(registry: &ProviderRegistry, current: Option<(String, String)>) {
    if let Some((p, m)) = current {
        println!("Current model: {p}:{m}");
    }
    let custom = CustomProvidersConfig::load_default();
    println!("Providers:");
    for desc in registry.descriptors_with_custom(&custom) {
        let status = if desc.configured {
            "ready"
        } else {
            "missing key/offline"
        };
        let models = if desc.models.is_empty() {
            desc.default_model.clone()
        } else {
            desc.models.join(", ")
        };
        println!(
            "  - {} ({}) [{} | {}]: {}",
            desc.id, desc.name, desc.protocol, status, models
        );
    }
    println!("Usage: /model <provider_id> [model_name]");
}

fn print_eval_help() {
    println!(
        "Athena Eval — run and compare agent evaluation suites

USAGE:
    athena eval list <SUITE> [OPTIONS]
    athena eval run <SUITE> [OPTIONS]
    athena eval compare <BASELINE> <CANDIDATE> [OPTIONS]

RUN OPTIONS:
    -C, --workspace <DIR>       Base workspace directory (default: current directory)
    --provider <NAME>           Override model provider for all cases
    -m, --model <MODEL>         Override model name or <provider>:<model>
    --case <PATTERN>            Filter cases by id substring or suite (repeatable)
    --tag <TAG>                 Filter cases by tag (repeatable)
    --trials <N>                Trials per case for pass@k / pass^k (default: 1)
    -j, --jobs <N>              Parallel trial workers (default: 1)
    --max-steps <N>             Override max ReAct steps per turn
    --out <DIR>                 Artifact output dir (default: .athena/evals/runs/<id>)
    --save-baseline <NAME>      Save summary.json to .athena/evals/baselines/<NAME>.json
    --keep-workspaces           Preserve isolated temp workspaces after run
    --json                      Emit JSON summary to stdout
    -v, --verbose               Print per-trial tool calls and grader details
    -h, --help                  Show eval help"
    );
}

fn next_eval_flag_value(args: &[String], i: &mut usize, flag: &str) -> Result<String, String> {
    *i += 1;
    args.get(*i)
        .cloned()
        .ok_or_else(|| format!("missing value for {flag}"))
}

fn run_eval_cli(args: &[String]) -> i32 {
    if args.is_empty() || matches!(args[0].as_str(), "-h" | "--help" | "help") {
        print_eval_help();
        return 0;
    }

    let sub = args[0].as_str();
    let rest = &args[1..];
    match sub {
        "list" => run_eval_list_cli(rest),
        "run" => run_eval_run_cli(rest),
        "compare" => run_eval_compare_cli(rest),
        other => {
            eprintln!("Unknown eval subcommand '{other}'. Run `athena eval --help` for usage.");
            1
        }
    }
}

fn run_eval_list_cli(args: &[String]) -> i32 {
    let mut suite_path: Option<PathBuf> = None;
    let mut workspace_dir: Option<PathBuf> = None;
    let mut case_filters = Vec::new();
    let mut tag_filters = Vec::new();
    let mut json_mode = false;

    let mut i = 0usize;
    while i < args.len() {
        let arg = &args[i];
        if arg == "-h" || arg == "--help" {
            print_eval_help();
            return 0;
        } else if arg == "--json" {
            json_mode = true;
        } else if arg == "-C" || arg == "--workspace" {
            match next_eval_flag_value(args, &mut i, arg) {
                Ok(v) => workspace_dir = Some(PathBuf::from(v)),
                Err(e) => {
                    eprintln!("Argument error: {e}");
                    return 1;
                }
            }
        } else if let Some(v) = arg.strip_prefix("--workspace=") {
            workspace_dir = Some(PathBuf::from(v));
        } else if arg == "--case" {
            match next_eval_flag_value(args, &mut i, arg) {
                Ok(v) => case_filters.push(v),
                Err(e) => {
                    eprintln!("Argument error: {e}");
                    return 1;
                }
            }
        } else if let Some(v) = arg.strip_prefix("--case=") {
            case_filters.push(v.to_string());
        } else if arg == "--tag" {
            match next_eval_flag_value(args, &mut i, arg) {
                Ok(v) => tag_filters.push(v),
                Err(e) => {
                    eprintln!("Argument error: {e}");
                    return 1;
                }
            }
        } else if let Some(v) = arg.strip_prefix("--tag=") {
            tag_filters.push(v.to_string());
        } else if !arg.starts_with('-') && suite_path.is_none() {
            suite_path = Some(PathBuf::from(arg));
        } else {
            eprintln!("Unknown argument '{arg}'");
            return 1;
        }
        i += 1;
    }

    let Some(raw_suite) = suite_path else {
        eprintln!("Missing <SUITE> path. Usage: athena eval list <SUITE>");
        return 1;
    };
    let base_ws = resolve_initial_workspace(workspace_dir.as_deref());
    let resolved = if raw_suite.is_absolute() {
        raw_suite
    } else {
        base_ws.join(raw_suite)
    };
    let suite = match load_eval_suite(&resolved) {
        Ok(s) => s,
        Err(err) => {
            eprintln!("Eval error: {err}");
            return 1;
        }
    };
    let selected = filter_eval_cases(&suite.cases, &case_filters, &tag_filters);
    if json_mode {
        println!(
            "{}",
            serde_json::to_string_pretty(&json!({
                "suite": suite.name,
                "description": suite.description,
                "count": selected.len(),
                "cases": selected,
            }))
            .unwrap_or_else(|_| "{}".to_string())
        );
    } else {
        println!("Suite: {} ({} cases)", suite.name, selected.len());
        if let Some(desc) = &suite.description {
            println!("  {desc}");
        }
        for c in &selected {
            let domain = c.suite.as_deref().unwrap_or("-");
            let tags = if c.tags.is_empty() {
                "-".to_string()
            } else {
                c.tags.join(",")
            };
            println!(
                "  - {:<34} [{}] tags=[{}] graders={}",
                c.id,
                domain,
                tags,
                c.graders.len()
            );
        }
    }
    0
}

fn run_eval_run_cli(args: &[String]) -> i32 {
    let mut suite_path: Option<PathBuf> = None;
    let mut workspace_dir: Option<PathBuf> = None;
    let mut out_dir: Option<PathBuf> = None;
    let mut provider: Option<String> = None;
    let mut model: Option<String> = None;
    let mut max_steps: Option<usize> = None;
    let mut trials = 1usize;
    let mut jobs = 1usize;
    let mut case_filters = Vec::new();
    let mut tag_filters = Vec::new();
    let mut save_baseline: Option<String> = None;
    let mut keep_workspaces = false;
    let mut json_mode = false;
    let mut verbose = false;

    let mut i = 0usize;
    while i < args.len() {
        let arg = &args[i];
        let parse_usize = |val: &str, name: &str| -> Result<usize, String> {
            let n = val
                .trim()
                .parse::<usize>()
                .map_err(|_| format!("invalid {name} '{val}'"))?;
            if n == 0 {
                return Err(format!("{name} must be greater than 0"));
            }
            Ok(n)
        };

        if arg == "-h" || arg == "--help" {
            print_eval_help();
            return 0;
        } else if arg == "--json" {
            json_mode = true;
        } else if arg == "-v" || arg == "--verbose" {
            verbose = true;
        } else if arg == "--keep-workspaces" {
            keep_workspaces = true;
        } else if arg == "-C" || arg == "--workspace" {
            match next_eval_flag_value(args, &mut i, arg) {
                Ok(v) => workspace_dir = Some(PathBuf::from(v)),
                Err(e) => {
                    eprintln!("Argument error: {e}");
                    return 1;
                }
            }
        } else if let Some(v) = arg.strip_prefix("--workspace=") {
            workspace_dir = Some(PathBuf::from(v));
        } else if arg == "--out" {
            match next_eval_flag_value(args, &mut i, arg) {
                Ok(v) => out_dir = Some(PathBuf::from(v)),
                Err(e) => {
                    eprintln!("Argument error: {e}");
                    return 1;
                }
            }
        } else if let Some(v) = arg.strip_prefix("--out=") {
            out_dir = Some(PathBuf::from(v));
        } else if arg == "--provider" {
            match next_eval_flag_value(args, &mut i, arg) {
                Ok(v) => provider = Some(v),
                Err(e) => {
                    eprintln!("Argument error: {e}");
                    return 1;
                }
            }
        } else if let Some(v) = arg.strip_prefix("--provider=") {
            provider = Some(v.to_string());
        } else if arg == "-m" || arg == "--model" {
            match next_eval_flag_value(args, &mut i, arg) {
                Ok(v) => model = Some(v),
                Err(e) => {
                    eprintln!("Argument error: {e}");
                    return 1;
                }
            }
        } else if let Some(v) = arg.strip_prefix("--model=") {
            model = Some(v.to_string());
        } else if arg == "--case" {
            match next_eval_flag_value(args, &mut i, arg) {
                Ok(v) => case_filters.push(v),
                Err(e) => {
                    eprintln!("Argument error: {e}");
                    return 1;
                }
            }
        } else if let Some(v) = arg.strip_prefix("--case=") {
            case_filters.push(v.to_string());
        } else if arg == "--tag" {
            match next_eval_flag_value(args, &mut i, arg) {
                Ok(v) => tag_filters.push(v),
                Err(e) => {
                    eprintln!("Argument error: {e}");
                    return 1;
                }
            }
        } else if let Some(v) = arg.strip_prefix("--tag=") {
            tag_filters.push(v.to_string());
        } else if arg == "--save-baseline" {
            match next_eval_flag_value(args, &mut i, arg) {
                Ok(v) => save_baseline = Some(v),
                Err(e) => {
                    eprintln!("Argument error: {e}");
                    return 1;
                }
            }
        } else if let Some(v) = arg.strip_prefix("--save-baseline=") {
            save_baseline = Some(v.to_string());
        } else if arg == "--trials" {
            match next_eval_flag_value(args, &mut i, arg).and_then(|v| parse_usize(&v, "--trials")) {
                Ok(n) => trials = n,
                Err(e) => {
                    eprintln!("Argument error: {e}");
                    return 1;
                }
            }
        } else if let Some(v) = arg.strip_prefix("--trials=") {
            match parse_usize(v, "--trials") {
                Ok(n) => trials = n,
                Err(e) => {
                    eprintln!("Argument error: {e}");
                    return 1;
                }
            }
        } else if arg == "-j" || arg == "--jobs" {
            match next_eval_flag_value(args, &mut i, arg).and_then(|v| parse_usize(&v, "--jobs")) {
                Ok(n) => jobs = n,
                Err(e) => {
                    eprintln!("Argument error: {e}");
                    return 1;
                }
            }
        } else if let Some(v) = arg.strip_prefix("--jobs=") {
            match parse_usize(v, "--jobs") {
                Ok(n) => jobs = n,
                Err(e) => {
                    eprintln!("Argument error: {e}");
                    return 1;
                }
            }
        } else if arg == "--max-steps" {
            match next_eval_flag_value(args, &mut i, arg).and_then(|v| parse_usize(&v, "--max-steps"))
            {
                Ok(n) => max_steps = Some(n),
                Err(e) => {
                    eprintln!("Argument error: {e}");
                    return 1;
                }
            }
        } else if let Some(v) = arg.strip_prefix("--max-steps=") {
            match parse_usize(v, "--max-steps") {
                Ok(n) => max_steps = Some(n),
                Err(e) => {
                    eprintln!("Argument error: {e}");
                    return 1;
                }
            }
        } else if !arg.starts_with('-') && suite_path.is_none() {
            suite_path = Some(PathBuf::from(arg));
        } else {
            eprintln!("Unknown argument '{arg}'");
            return 1;
        }
        i += 1;
    }

    let Some(raw_suite) = suite_path else {
        eprintln!("Missing <SUITE> path. Usage: athena eval run <SUITE> [OPTIONS]");
        return 1;
    };

    let base_ws = resolve_initial_workspace(workspace_dir.as_deref());
    let custom = CustomProvidersConfig::load_default();
    let (resolved_provider, resolved_model) =
        resolve_cli_model_selection(provider.as_deref(), model.as_deref(), &custom);

    let mut cfg = EvalRunConfig::new(raw_suite, &base_ws);
    cfg.out_dir = out_dir;
    cfg.trials = trials;
    cfg.jobs = jobs;
    cfg.provider_override = resolved_provider;
    cfg.model_override = resolved_model;
    cfg.max_steps_override = max_steps;
    cfg.case_filters = case_filters;
    cfg.tag_filters = tag_filters;
    cfg.save_baseline = save_baseline;
    cfg.keep_workspaces = keep_workspaces;

    if !json_mode {
        eprintln!(
            "Running eval suite '{}' (trials={}, jobs={})...",
            cfg.suite_path.display(),
            cfg.trials,
            cfg.jobs
        );
    }

    let registry = Arc::new(ProviderRegistry::from_env());
    let factory: EvalAgentFactory<SwitchableModel> =
        Arc::new(move |ws: &Workspace| build_workspace_agent(ws, Arc::clone(&registry)));

    match run_eval_suite(&cfg, factory) {
        Ok(summary) => {
            if json_mode {
                println!(
                    "{}",
                    serde_json::to_string_pretty(&summary).unwrap_or_else(|_| "{}".to_string())
                );
            } else {
                print_eval_summary(&summary, verbose);
            }
            if summary.passed_all_count == summary.case_count {
                0
            } else {
                2
            }
        }
        Err(err) => {
            eprintln!("Eval error: {err}");
            1
        }
    }
}

fn run_eval_compare_cli(args: &[String]) -> i32 {
    let mut specs = Vec::new();
    let mut workspace_dir: Option<PathBuf> = None;
    let mut json_mode = false;

    let mut i = 0usize;
    while i < args.len() {
        let arg = &args[i];
        if arg == "-h" || arg == "--help" {
            print_eval_help();
            return 0;
        } else if arg == "--json" {
            json_mode = true;
        } else if arg == "-C" || arg == "--workspace" {
            match next_eval_flag_value(args, &mut i, arg) {
                Ok(v) => workspace_dir = Some(PathBuf::from(v)),
                Err(e) => {
                    eprintln!("Argument error: {e}");
                    return 1;
                }
            }
        } else if let Some(v) = arg.strip_prefix("--workspace=") {
            workspace_dir = Some(PathBuf::from(v));
        } else if !arg.starts_with('-') {
            specs.push(arg.clone());
        } else {
            eprintln!("Unknown argument '{arg}'");
            return 1;
        }
        i += 1;
    }

    if specs.len() != 2 {
        eprintln!("Usage: athena eval compare <BASELINE> <CANDIDATE> [-C <DIR>] [--json]");
        return 1;
    }

    let base_ws = resolve_initial_workspace(workspace_dir.as_deref());
    let baseline = match load_eval_summary(&specs[0], &base_ws) {
        Ok(s) => s,
        Err(e) => {
            eprintln!("Failed to load baseline '{}': {e}", specs[0]);
            return 1;
        }
    };
    let candidate = match load_eval_summary(&specs[1], &base_ws) {
        Ok(s) => s,
        Err(e) => {
            eprintln!("Failed to load candidate '{}': {e}", specs[1]);
            return 1;
        }
    };

    let comparison = compare_eval_runs(&baseline, &candidate);
    if json_mode {
        println!(
            "{}",
            serde_json::to_string_pretty(&comparison).unwrap_or_else(|_| "{}".to_string())
        );
    } else {
        print_eval_comparison(&comparison);
    }
    if comparison.regressed_count > 0 { 2 } else { 0 }
}

fn print_eval_summary(summary: &EvalRunSummary, verbose: bool) {
    println!(
        "\nEval Run: {} | Suite: {} | Model: {}:{}",
        summary.run_id, summary.suite_name, summary.provider, summary.model
    );
    println!(
        "pass^{}: {}/{} ({:.1}%) | pass@{}: {}/{} ({:.1}%) | trial_pass: {:.1}%",
        summary.trials_per_case,
        summary.passed_all_count,
        summary.case_count,
        summary.pass_all_k_rate * 100.0,
        summary.trials_per_case,
        summary.passed_any_count,
        summary.case_count,
        summary.pass_at_k_rate * 100.0,
        summary.trial_pass_rate * 100.0,
    );
    println!(
        "avg_steps: {:.2} | p50: {}ms | p95: {}ms | tokens: {} in ({} cached, {:.1}% hit) + {} out | tool_err: {:.1}%",
        summary.avg_steps,
        summary.p50_duration_ms,
        summary.p95_duration_ms,
        summary.total_usage.prompt_tokens,
        summary.total_usage.cached_tokens,
        summary.cache_hit_rate * 100.0,
        summary.total_usage.completion_tokens,
        summary.tool_error_rate * 100.0,
    );
    println!("Cases:");
    for case in &summary.cases {
        let badge = if case.pass_all_k {
            "PASS"
        } else if case.pass_at_k {
            "FLAKY"
        } else {
            "FAIL"
        };
        println!(
            "  [{badge:<5}] {:<34} {}/{} trials | steps={:.1} | {:.0}ms | cache={:.0}%",
            case.id,
            case.passed_trials,
            case.trials,
            case.avg_steps,
            case.avg_duration_ms,
            case.avg_cache_hit_rate * 100.0,
        );
        if verbose || !case.pass_all_k {
            for tr in &case.trial_results {
                if !tr.passed || verbose {
                    if let Some(err) = &tr.error {
                        println!("      trial #{}: error: {err}", tr.trial);
                    }
                    for g in &tr.graders {
                        if !g.passed || verbose {
                            let mark = if g.passed { "ok" } else { "FAIL" };
                            println!("      trial #{} [{mark}] {}: {}", tr.trial, g.kind, g.detail);
                        }
                    }
                    if let Some(patch) = &tr.patch_path {
                        println!("      trial #{} patch: {patch}", tr.trial);
                    }
                    if let Some(trace) = &tr.trace_path {
                        println!("      trial #{} trace: {trace}", tr.trial);
                    }
                }
            }
        }
    }
    println!("Artifacts: {}/summary.json", summary.artifact_dir);
}

fn print_eval_comparison(comp: &EvalComparison) {
    println!(
        "\nEval Comparison: {} ({}) -> {} ({})",
        comp.baseline_run_id, comp.baseline_model, comp.candidate_run_id, comp.candidate_model
    );
    println!(
        "pass^k: {:+.1}% | pass@k: {:+.1}% | trial_pass: {:+.1}% | avg_steps: {:+.2}",
        comp.pass_all_k_rate_delta * 100.0,
        comp.pass_at_k_rate_delta * 100.0,
        comp.trial_pass_rate_delta * 100.0,
        comp.avg_steps_delta,
    );
    println!(
        "p50: {:+}ms | p95: {:+}ms | cache_hit: {:+.1}% | tool_err: {:+.1}% | tokens: {:+} | regressed={} fixed={}",
        comp.p50_duration_ms_delta,
        comp.p95_duration_ms_delta,
        comp.cache_hit_rate_delta * 100.0,
        comp.tool_error_rate_delta * 100.0,
        comp.total_tokens_delta,
        comp.regressed_count,
        comp.fixed_count,
    );
    for c in &comp.cases {
        if c.status == CaseDiffStatus::UnchangedPass {
            continue;
        }
        println!(
            "  [{:<14}] {:<34} base={:?} cand={:?} steps_delta={:?}",
            c.status.as_str(),
            c.id,
            c.baseline_pass_rate.map(|v| format!("{:.0}%", v * 100.0)),
            c.candidate_pass_rate.map(|v| format!("{:.0}%", v * 100.0)),
            c.avg_steps_delta.map(|d| format!("{d:+.1}")),
        );
    }
}

fn main() {
    let raw_args: Vec<String> = std::env::args().skip(1).collect();
    if raw_args.first().map(String::as_str) == Some("eval") {
        let code = run_eval_cli(&raw_args[1..]);
        std::process::exit(code);
    }
    let opts = match CliOptions::parse(&raw_args) {
        Ok(o) => o,
        Err(err) => {
            eprintln!("Argument error: {err}");
            std::process::exit(1);
        }
    };

    if opts.show_help {
        print_cli_help();
        return;
    }
    if opts.show_version {
        println!("athena {}", env!("CARGO_PKG_VERSION"));
        return;
    }

    let workspace_dir = resolve_initial_workspace(opts.workspace.as_deref());
    let registry = Arc::new(ProviderRegistry::from_env());

    if opts.prompt.is_some() {
        let code = run_headless(&opts, &workspace_dir, registry);
        std::process::exit(code);
    }

    if let Some(addr) = &opts.web_addr {
        install_shutdown_signal_handlers();
        match WebServer::bind_workspace(
            &workspace_dir,
            runtime_factory(Arc::clone(&registry)),
            addr,
        ) {
            Ok(server) => {
                let custom = CustomProvidersConfig::load_default();
                let (p, m) = registry.default_selection_with_custom(&custom);
                println!(
                    "Athena Web UI listening at http://{} (workspace: {}, default: {}:{})",
                    server.local_addr(),
                    workspace_dir.display(),
                    p,
                    m.as_deref().unwrap_or("default")
                );
                let shutdown_handle = server.shutdown_handle();
                let watcher_done = Arc::new(AtomicBool::new(false));
                let watcher_done_bg = Arc::clone(&watcher_done);
                let _watcher = thread::Builder::new()
                    .name("athena-signal-watcher".to_string())
                    .spawn(move || {
                        while !watcher_done_bg.load(Ordering::Relaxed) {
                            if SHUTDOWN_SIGNALED.load(Ordering::SeqCst) {
                                shutdown_handle.shutdown();
                                break;
                            }
                            thread::sleep(Duration::from_millis(50));
                        }
                    });
                let serve_res = server.serve();
                watcher_done.store(true, Ordering::Relaxed);
                if let Err(err) = serve_res {
                    eprintln!("Web server error: {err}");
                    std::process::exit(1);
                }
                if SHUTDOWN_SIGNALED.load(Ordering::SeqCst) {
                    println!("Athena Web UI shut down cleanly.");
                }
            }
            Err(err) => {
                eprintln!("Failed to bind {addr}: {err}");
                std::process::exit(1);
            }
        }
        return;
    }

    let json_mode = opts.json_flag || opts.output_format != OutputFormat::Text;
    install_cli_interrupt_handler();

    let (ev_tx, ev_rx) = mpsc::channel();
    let mut manager = SessionManager::new(runtime_factory(Arc::clone(&registry)), ev_tx);
    let ws = match manager.open_workspace(&workspace_dir) {
        Ok(w) => w,
        Err(err) => {
            eprintln!("Failed to open workspace: {err}");
            std::process::exit(1);
        }
    };
    let session = match manager.create_session(&ws.id, Some("CLI Session".to_string())) {
        Ok(s) => s,
        Err(err) => {
            eprintln!("Failed to create session: {err}");
            std::process::exit(1);
        }
    };

    let client_id = format!("cli-{}", std::process::id());
    if let Err(err) = manager.acquire_lock(&session.id, &client_id) {
        eprintln!("Cannot attach to session: {err}");
        std::process::exit(1);
    }

    let mut cli_renderer = CliStreamRenderer::default();
    let mut emit_event = |event: &Event| {
        if json_mode {
            println!("{}", event_to_json(event));
        } else {
            cli_renderer.render(event);
        }
    };

    if let Ok((_, ready)) = ev_rx.recv() {
        emit_event(&ready);
    }

    let stdin = io::stdin();
    let mut stdout = io::stdout();
    let mut next_op = 1usize;

    loop {
        if !json_mode {
            print!("\n> ");
            if stdout.flush().is_err() {
                break;
            }
        }

        CLI_INTERRUPT_SIGNALED.store(false, Ordering::SeqCst);
        let mut line = String::new();
        match stdin.lock().read_line(&mut line) {
            Ok(0) => {
                if manager
                    .dispatch(
                        &session.id,
                        &client_id,
                        Op::Shutdown {
                            id: format!("op_{next_op}"),
                        },
                    )
                    .is_ok()
                {
                    while let Ok((_, ev)) = ev_rx.recv_timeout(Duration::from_secs(2)) {
                        emit_event(&ev);
                        if matches!(ev, Event::ShutdownAck { .. }) {
                            break;
                        }
                    }
                }
                break;
            }
            Ok(_) => {
                if CLI_INTERRUPT_SIGNALED.swap(false, Ordering::SeqCst) {
                    if !json_mode {
                        println!();
                    }
                    continue;
                }
            }
            Err(err) if err.kind() == io::ErrorKind::Interrupted => {
                CLI_INTERRUPT_SIGNALED.store(false, Ordering::SeqCst);
                if !json_mode {
                    println!();
                }
                continue;
            }
            Err(err) => {
                eprintln!("stdin error: {err}");
                break;
            }
        }

        let input = line.trim();
        if input.is_empty() {
            continue;
        }

        if input == "/help" {
            println!(
                "Commands: /help, /model [provider [model]], /perm [never|necessary|always], /plan [on|off], /todo [add <text>|start <#>|done <#>|cancel <#>|rm <#>|clear], /sandbox [ro|ws|off] [net:<denied|localhost|allowed>], /rules, /agents, /hooks, /mcp, /memory [distill], /remember [global|project] <text>, /forget [global|project] <slug>, /undo, /skills, /skill <name|off <name>>, /compact [N] [focus], /threads, /tools, /reset, /exit"
            );
            continue;
        }

        if input == "/hooks" {
            let cfg = HooksConfig::for_workspace(&workspace_dir);
            if cfg.is_empty() {
                println!(
                    "No lifecycle hooks configured. Add hooks to <workspace>/.athena/hooks.json or ~/.athena/hooks.json."
                );
            } else {
                for (ev, rule) in cfg.all_rules() {
                    let matcher = rule.matcher.as_deref().unwrap_or("*");
                    println!(
                        "  - {} [matcher={}, timeout={}ms]: {}",
                        ev.as_str(),
                        matcher,
                        rule.timeout_ms,
                        rule.command
                    );
                }
            }
            continue;
        }

        if input == "/agents" {
            let reg = SubagentRegistry::for_workspace(&workspace_dir);
            for prof in reg.list() {
                println!(
                    "  - {} [{}] (max_steps={}, tools={}): {}",
                    prof.name,
                    prof.scope.as_str(),
                    prof.max_steps,
                    prof.allowed_tools.join(","),
                    prof.description
                );
            }
            continue;
        }

        if input == "/mcp" {
            let cfg = McpConfig::for_workspace(&workspace_dir);
            if cfg.servers.is_empty() {
                println!(
                    "No MCP servers configured. Add servers to <workspace>/.athena/mcp.json or ~/.athena/mcp.json under \"mcpServers\"."
                );
            } else {
                let mgr = McpManager::connect(&cfg);
                for st in mgr.statuses() {
                    if st.connected {
                        println!(
                            "  - {} [{}] connected ({} tool(s))",
                            st.name, st.transport, st.tool_count
                        );
                    } else {
                        println!(
                            "  - {} [{}] error: {}",
                            st.name,
                            st.transport,
                            st.error.as_deref().unwrap_or("unknown")
                        );
                    }
                }
            }
            continue;
        }

        if input == "/memory" || input == "/memory distill" {
            let store = MemoryStore::for_workspace(&workspace_dir);
            if input == "/memory distill" {
                let model: Box<dyn athena::Model + Send> =
                    if let Some((_, _, comp)) = registry.build_compactor_model() {
                        comp
                    } else {
                        let (dp, dm) = registry.default_selection();
                        match registry.build_model(&dp, dm.as_deref()) {
                            Ok((_, _, m)) => m,
                            Err(err) => {
                                eprintln!("Failed to build distillation model: {err}");
                                continue;
                            }
                        }
                    };
                match manager.trigger_memory_distillation(&ws.id, model) {
                    Ok(true) => println!("Background memory distillation started."),
                    Ok(false) => println!("Background memory distillation is already running."),
                    Err(err) => eprintln!("Failed to start distillation: {err}"),
                }
            } else {
                let items = store.list_index(None);
                if items.is_empty() {
                    println!("No cross-session memories stored yet. Use /remember [global|project] <text>.");
                } else {
                    for entry in items {
                        println!(
                            "  - [{}] {}.md ({}): {}",
                            entry.scope.as_str(),
                            entry.slug,
                            entry.kind.as_str(),
                            entry.summary
                        );
                    }
                }
                let pending = manager.pending_memory_sessions(&ws.id);
                if !pending.is_empty() {
                    println!(
                        "Pending undistilled sessions: {} (run /memory distill)",
                        pending.len()
                    );
                }
            }
            continue;
        }

        if let Some(raw_rem) = input.strip_prefix("/remember ") {
            let (scope, text) = parse_memory_scope_prefix(raw_rem, MemoryScope::Project);
            if text.is_empty() {
                println!("Usage: /remember [global|project] <text>");
                continue;
            }
            let kind = if scope == MemoryScope::Global {
                MemoryKind::User
            } else {
                MemoryKind::Project
            };
            let store = MemoryStore::for_workspace(&workspace_dir);
            match store.remember(scope, kind, None, text, text, &[], "user:/remember") {
                Ok(entry) => println!(
                    "Remembered [{}] {}.md: {} (applies on next new session; current prompt prefix kept frozen for cache)",
                    entry.scope.as_str(),
                    entry.slug,
                    entry.summary
                ),
                Err(err) => eprintln!("Failed to save memory: {err}"),
            }
            continue;
        }

        if let Some(raw_forget) = input.strip_prefix("/forget ") {
            let trimmed = raw_forget.trim();
            let (scope_opt, slug) = match trimmed.split_once(char::is_whitespace) {
                Some((first, rest)) => match MemoryScope::parse(first) {
                    Some(sc) => (Some(sc), rest.trim()),
                    None => (None, trimmed),
                },
                None => (None, trimmed),
            };
            let store = MemoryStore::for_workspace(&workspace_dir);
            match store.forget(scope_opt, slug) {
                Ok(true) => println!("Forgot memory '{slug}'."),
                Ok(false) => println!("Memory '{slug}' not found."),
                Err(err) => eprintln!("Failed to forget memory: {err}"),
            }
            continue;
        }

        if input == "/rules" || input == "/instructions" {
            let docs = manager.list_project_docs(Some(&session.id));
            if docs.is_empty() {
                println!(
                    "No instruction files found (checked ~/.athena/AGENTS[.override].md and project AGENTS[.override].md / CLAUDE.md)."
                );
            } else {
                for doc in docs {
                    let trunc = if doc.truncated { " [truncated]" } else { "" };
                    println!(
                        "  - {} [{}] ({} bytes){}",
                        doc.display_path,
                        doc.scope.as_str(),
                        doc.bytes,
                        trunc
                    );
                }
            }
            continue;
        }

        if input == "/sandbox" {
            if let Some(info) = manager.session_info(&session.id) {
                println!(
                    "Sandbox: mode={}, network={} (usage: /sandbox [ro|ws|off] [net:denied|localhost|allowed])",
                    info.sandbox_mode.as_str(),
                    info.network_access.as_str()
                );
            }
            continue;
        }

        if input == "/threads" {
            for t in manager.list_threads() {
                println!(
                    "  - {} ({}) [{} | {}] turns={} pending={} restarts={}",
                    t.id,
                    t.name,
                    t.kind.as_str(),
                    t.state.as_str(),
                    t.completed_turns,
                    t.pending_ops,
                    t.restart_count
                );
            }
            continue;
        }

        if input == "/model" {
            let current = manager
                .session_info(&session.id)
                .map(|s| (s.provider, s.model));
            print_providers(&registry, current);
            continue;
        }

        if input == "/perm" {
            let mode = manager
                .session_info(&session.id)
                .map(|s| s.permission_mode)
                .unwrap_or_default();
            println!(
                "Current permission mode: {} (usage: /perm never|necessary|always)",
                mode.as_str()
            );
            continue;
        }

        let op_id = format!("op_{next_op}");
        next_op += 1;

        let op = if let Some(raw_model) = input.strip_prefix("/model ") {
            let mut parts = raw_model.split_whitespace();
            let Some(provider) = parts.next() else {
                println!("Usage: /model <provider> [model]");
                continue;
            };
            let model = parts.next().map(ToString::to_string);
            Op::SetModel {
                id: op_id,
                provider: provider.to_string(),
                model,
            }
        } else if let Some(raw_mode) = input.strip_prefix("/perm ") {
            let Some(mode) = PermissionMode::parse(raw_mode) else {
                println!("Invalid mode. Use: /perm never | necessary | always");
                continue;
            };
            Op::SetPermissionMode { id: op_id, mode }
        } else if input == "/plan" || input.starts_with("/plan ") {
            let raw = input.strip_prefix("/plan").unwrap_or("").trim().to_ascii_lowercase();
            let enabled = match raw.as_str() {
                "on" | "true" | "1" | "enable" => true,
                "off" | "false" | "0" | "disable" => false,
                _ => {
                    println!("Usage: /plan <on|off>");
                    continue;
                }
            };
            Op::SetPlanMode { id: op_id, enabled }
        } else if matches!(input, "/todo" | "/todos" | "/tasks")
            || input.starts_with("/todo ")
            || input.starts_with("/todos ")
            || input.starts_with("/tasks ")
        {
            let rest = input
                .split_once(char::is_whitespace)
                .map(|(_, r)| r.trim())
                .unwrap_or("");
            if rest.is_empty() {
                Op::GetPlan { id: op_id }
            } else {
                Op::TodoCommand {
                    id: op_id,
                    command: rest.to_string(),
                }
            }
        } else if let Some(raw_sb) = input.strip_prefix("/sandbox ") {
            let mut mode = None;
            let mut network = None;
            let mut invalid = false;
            for tok in raw_sb.split_whitespace() {
                if let Some(net_raw) = tok.strip_prefix("net:") {
                    match NetworkAccess::parse(net_raw) {
                        Some(n) => network = Some(n),
                        None => invalid = true,
                    }
                } else if let Some(m) = SandboxMode::parse(tok) {
                    mode = Some(m);
                } else if let Some(n) = NetworkAccess::parse(tok) {
                    network = Some(n);
                } else {
                    invalid = true;
                }
            }
            if invalid || (mode.is_none() && network.is_none()) {
                println!("Usage: /sandbox [ro|ws|off] [net:denied|localhost|allowed]");
                continue;
            }
            Op::SetSandbox {
                id: op_id,
                mode,
                network,
            }
        } else if let Some(raw_skill) = input.strip_prefix("/skill ") {
            let trimmed = raw_skill.trim();
            if let Some(off_name) = trimmed.strip_prefix("off ") {
                Op::DropSkill {
                    id: op_id,
                    name: off_name.trim().to_string(),
                }
            } else if trimmed == "clear" {
                Op::DropSkill {
                    id: op_id,
                    name: "*".to_string(),
                }
            } else {
                Op::UseSkill {
                    id: op_id,
                    name: trimmed.to_string(),
                }
            }
        } else if input == "/compact" || input.starts_with("/compact ") {
            let rest = input.strip_prefix("/compact").unwrap_or("").trim();
            let (keep_recent_turns, focus) = parse_compact_args(rest);
            Op::Compact {
                id: op_id,
                keep_recent_turns,
                focus,
            }
        } else {
            match input {
                "/exit" => Op::Shutdown { id: op_id },
                "/reset" => Op::Reset { id: op_id },
                "/undo" => Op::Undo { id: op_id },
                "/tools" => Op::ListTools { id: op_id },
                "/skills" => Op::ListSkills { id: op_id },
                _ => Op::Prompt {
                    id: op_id,
                    input: input.to_string(),
                },
            }
        };

        CLI_INTERRUPT_SIGNALED.store(false, Ordering::SeqCst);
        let mut interrupt_sent = false;
        let dispatched_op_id = op.id().to_string();
        let expects_compaction_terminal = matches!(op, Op::Compact { .. });
        let is_shutdown = matches!(op, Op::Shutdown { .. });
        if let Err(err) = manager.dispatch(&session.id, &client_id, op) {
            eprintln!("Dispatch error: {err}");
            break;
        }

        loop {
            if !interrupt_sent && CLI_INTERRUPT_SIGNALED.swap(false, Ordering::SeqCst) {
                interrupt_sent = true;
                let _ = manager.interrupt_session(&session.id, &client_id);
                if !json_mode {
                    println!("\n  [interrupt] cancelling current turn...");
                }
            }

            let ev = match ev_rx.recv_timeout(Duration::from_millis(50)) {
                Ok((_, ev)) => ev,
                Err(mpsc::RecvTimeoutError::Timeout) => continue,
                Err(mpsc::RecvTimeoutError::Disconnected) => break,
            };

            match &ev {
                Event::ModelChanged {
                    provider, model, ..
                } => manager.sync_model_info(&session.id, provider.clone(), model.clone()),
                Event::SandboxChanged { mode, network, .. } => {
                    manager.sync_sandbox_info(&session.id, *mode, *network);
                }
                Event::SkillActivated { active_skills, .. }
                | Event::SkillDeactivated { active_skills, .. } => {
                    manager.sync_active_skills(&session.id, active_skills.clone());
                }
                _ => {}
            }
            emit_event(&ev);
            if let Event::ApprovalRequired {
                approval_id,
                step,
                call,
                reason,
                ..
            } = &ev
            {
                let decision =
                    prompt_cli_approval(&stdin, &mut stdout, json_mode, *step, call, reason);
                if CLI_INTERRUPT_SIGNALED.swap(false, Ordering::SeqCst) {
                    interrupt_sent = true;
                    let _ = manager.interrupt_session(&session.id, &client_id);
                    if !json_mode {
                        println!("\n  [interrupt] cancelling current turn...");
                    }
                } else {
                    let _ = manager.resolve_approval(&session.id, &client_id, approval_id, decision);
                }
            }
            if is_terminal_event(&ev, &dispatched_op_id, expects_compaction_terminal) {
                break;
            }
        }

        if is_shutdown {
            break;
        }
    }

    manager.release_lock(&session.id, &client_id);
}

fn parse_memory_scope_prefix(raw: &str, default_scope: MemoryScope) -> (MemoryScope, &str) {
    let trimmed = raw.trim();
    if let Some((first, rest)) = trimmed.split_once(char::is_whitespace)
        && let Some(sc) = MemoryScope::parse(first)
    {
        return (sc, rest.trim());
    }
    (default_scope, trimmed)
}

fn parse_compact_args(rest: &str) -> (Option<usize>, Option<String>) {
    let trimmed = rest.trim();
    if trimmed.is_empty() {
        return (None, None);
    }
    let mut parts = trimmed.splitn(2, char::is_whitespace);
    let first = parts.next().unwrap_or("");
    if let Ok(n) = first.parse::<usize>() {
        let focus = parts
            .next()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(ToString::to_string);
        (Some(n), focus)
    } else {
        (None, Some(trimmed.to_string()))
    }
}

fn format_utc_and_unix(secs: u64) -> String {
    let days = (secs / 86_400) as i64;
    let rem = secs % 86_400;
    let hour = rem / 3_600;
    let min = (rem % 3_600) / 60;
    let sec = rem % 60;
    let (year, month, day) = civil_from_days(days);
    format!("{year:04}-{month:02}-{day:02}T{hour:02}:{min:02}:{sec:02}Z (unix: {secs})")
}

/// Howard Hinnant's civil-from-days algorithm (days since 1970-01-01 -> UTC Y-M-D).
fn civil_from_days(z: i64) -> (i64, u32, u32) {
    let z = z + 719_468;
    let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
    let doe = (z - era * 146_097) as u64;
    let yoe = (doe - doe / 1_460 + doe / 36_524 - doe / 146_096) / 365;
    let y = (yoe as i64) + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let year = y + if m <= 2 { 1 } else { 0 };
    (year, m as u32, d as u32)
}
