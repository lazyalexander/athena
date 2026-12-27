use std::io::{self, BufRead, Write};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, mpsc};
use std::thread;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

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
    Agent, AgentConfig, AgentFactory, ApprovalDecision, CommandOutputHub, EnvironmentContext,
    Event, FnTool, LspManager, McpConfig, McpManager, MemoryKind, MemoryScope, MemorySnapshot,
    MemoryStore, NetworkAccess, Op, PermissionMode, PermissionPolicy, ProjectDocBundle,
    ProviderRegistry, SandboxMode, SandboxPolicy, SessionManager, SkillRegistry, StopReason,
    StreamDeltaKind, SubagentConfig, SubagentModelFactory, SubagentProgressHub, SubagentRegistry,
    SubagentStore, SwitchableModel, TerminalManager, ToolRegistry, TurnCheckpointManager,
    WebServer, Workspace, register_lsp_tools, register_mcp_tools, register_memory_tools,
    register_sandbox_tools_with_stream, register_skill_tool, register_subagent_tool_with_options,
    register_terminal_tools, register_worktree_worker_tool, register_workspace_tools_with_options,
};

fn build_workspace_agent(
    ws: &Workspace,
    registry: Arc<ProviderRegistry>,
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
        let env_provider = std::env::var("ATHENA_SUBAGENT_PROVIDER")
            .ok()
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty());
        let env_model = std::env::var("ATHENA_SUBAGENT_MODEL")
            .ok()
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty());
        let (default_p, default_m) = subagent_registry.default_selection();
        let chosen_p = provider
            .map(ToString::to_string)
            .or(env_provider)
            .unwrap_or(default_p);
        let chosen_m = model
            .map(ToString::to_string)
            .or(env_model)
            .or(default_m);
        subagent_registry
            .build_model(&chosen_p, chosen_m.as_deref())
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
    let mut agent = Agent::new(
        SwitchableModel::from_registry(Arc::clone(&registry)),
        tools,
        default_config,
    )
    .with_project_docs(project_docs)
    .with_env_context(env_ctx)
    .with_memory_snapshot(memory_snapshot)
    .with_skills(skills)
    .with_sandbox_policy(sandbox_policy)
    .with_permission_policy(permission_policy)
    .with_workspace(ws.clone())
    .with_checkpoints(checkpoints)
    .with_subagent_progress(subagent_progress)
    .with_command_output(command_output)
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

fn parse_web_addr(args: &[String]) -> Option<String> {
    let mut iter = args.iter();
    while let Some(arg) = iter.next() {
        if arg == "--web" {
            let addr = iter
                .next()
                .filter(|next| !next.starts_with('-'))
                .cloned()
                .unwrap_or_else(|| "127.0.0.1:8787".to_string());
            return Some(addr);
        }
        if let Some(addr) = arg.strip_prefix("--web=") {
            return Some(addr.to_string());
        }
    }
    None
}

fn resolve_initial_workspace() -> PathBuf {
    std::env::current_dir().unwrap_or_else(|_| PathBuf::from("."))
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
    println!("Providers:");
    for desc in registry.descriptors() {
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
        println!("  - {} ({}) [{}]: {}", desc.id, desc.name, status, models);
    }
    println!("Usage: /model <ollama|anthropic|openai|deepseek|demo> [model_name]");
}

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let workspace_dir = resolve_initial_workspace();
    let registry = Arc::new(ProviderRegistry::from_env());

    if let Some(addr) = parse_web_addr(&args) {
        install_shutdown_signal_handlers();
        match WebServer::bind_workspace(
            &workspace_dir,
            runtime_factory(Arc::clone(&registry)),
            &addr,
        ) {
            Ok(server) => {
                let (p, m) = registry.default_selection();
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

    let json_mode = args.iter().any(|arg| arg == "--json");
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
                "Commands: /help, /model [provider [model]], /perm [never|necessary|always], /plan [on|off], /sandbox [ro|ws|off] [net:<denied|localhost|allowed>], /rules, /agents, /mcp, /memory [distill], /remember [global|project] <text>, /forget [global|project] <slug>, /undo, /skills, /skill <name|off <name>>, /compact [N] [focus], /threads, /tools, /reset, /exit"
            );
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
