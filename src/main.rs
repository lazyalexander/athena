use std::io::{self, BufRead, Write};
use std::path::PathBuf;
use std::sync::mpsc;
use std::time::{SystemTime, UNIX_EPOCH};

use athena::wire::event_to_json;
use athena::{
    Agent, AgentConfig, AgentFactory, ApprovalDecision, Event, FnTool, Message, Model, ModelOutput,
    Op, PermissionMode, Role, SessionManager, StopReason, ToolCall, ToolRegistry, ToolSpec,
    WebServer, Workspace, register_workspace_tools,
};

/// Minimal built-in demo model wired to workspace tools (`list_files`, `read_file`, `write_file`, `unix_time`, `echo`).
struct DemoModel {
    next_call_id: usize,
}

impl DemoModel {
    fn new() -> Self {
        Self { next_call_id: 1 }
    }

    fn next_id(&mut self) -> String {
        let id = format!("call_{}", self.next_call_id);
        self.next_call_id += 1;
        id
    }
}

impl Model for DemoModel {
    fn generate(
        &mut self,
        messages: &[Message],
        _tools: &[ToolSpec],
    ) -> Result<ModelOutput, String> {
        let last = messages.last().ok_or_else(|| "empty history".to_string())?;

        if last.role == Role::Tool {
            return Ok(ModelOutput::text(last.content.clone()));
        }

        let input = last.content.trim();
        if input == "time" {
            return Ok(ModelOutput::with_tools(
                "",
                vec![ToolCall {
                    id: self.next_id(),
                    name: "unix_time".to_string(),
                    args: String::new(),
                }],
            ));
        }

        if input == "ls" || input.starts_with("ls ") {
            let subdir = input.strip_prefix("ls").unwrap_or("").trim().to_string();
            return Ok(ModelOutput::with_tools(
                "",
                vec![ToolCall {
                    id: self.next_id(),
                    name: "list_files".to_string(),
                    args: subdir,
                }],
            ));
        }

        if let Some(path) = input.strip_prefix("read ") {
            return Ok(ModelOutput::with_tools(
                "",
                vec![ToolCall {
                    id: self.next_id(),
                    name: "read_file".to_string(),
                    args: path.trim().to_string(),
                }],
            ));
        }

        if let Some(rest) = input.strip_prefix("write ") {
            let parts = rest.trim().split_once(' ');
            if let Some((path, content)) = parts {
                return Ok(ModelOutput::with_tools(
                    "",
                    vec![ToolCall {
                        id: self.next_id(),
                        name: "write_file".to_string(),
                        args: format!("{}\n{}", path.trim(), content),
                    }],
                ));
            }
        }

        if let Some(rest) = input.strip_prefix("echo ") {
            return Ok(ModelOutput::with_tools(
                "",
                vec![ToolCall {
                    id: self.next_id(),
                    name: "echo".to_string(),
                    args: rest.to_string(),
                }],
            ));
        }

        Ok(ModelOutput::text(format!(
            "[demo] received: {input}\nTry: 'ls', 'read Cargo.toml', 'write note.txt hello', 'echo hello', 'time'"
        )))
    }
}

fn build_workspace_agent(ws: &Workspace) -> Agent<DemoModel> {
    let mut tools = ToolRegistry::new();
    register_workspace_tools(&mut tools, ws.clone());
    tools.register(FnTool::new(
        "unix_time",
        "Returns current UNIX timestamp in seconds.",
        |_| {
            let secs = SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .map_err(|e| e.to_string())?
                .as_secs();
            Ok(secs.to_string())
        },
    ));
    tools.register(FnTool::new("echo", "Echoes back its input.", |args| {
        Ok(args.to_string())
    }));
    Agent::new(DemoModel::new(), tools, AgentConfig::default())
}

fn demo_factory() -> AgentFactory<DemoModel> {
    Box::new(build_workspace_agent)
}

fn is_terminal_event(event: &Event) -> bool {
    matches!(
        event,
        Event::TurnCompleted { .. }
            | Event::PermissionModeChanged { .. }
            | Event::SessionReset { .. }
            | Event::ToolsList { .. }
            | Event::HistorySnapshot { .. }
            | Event::Error { .. }
            | Event::ShutdownAck { .. }
    )
}

fn render_tui_event(event: &Event) {
    match event {
        Event::SessionReady {
            session_id,
            tools,
            permission_mode,
        } => {
            println!(
                "Athena session [{session_id}] ready ({} tools, permission: {}). Type /perm, /tools, /reset, or /exit.",
                tools.len(),
                permission_mode.as_str()
            );
        }
        Event::PermissionModeChanged { mode, .. } => {
            println!("Permission mode set to: {}", mode.as_str());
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
        Event::SessionReset { .. } => {
            println!("Conversation reset.");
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
            "  [step {step}] ? permission required for {}({})\n    reason: {reason}\n    Allow? [y/N]: ",
            call.name, call.args
        );
        let _ = stdout.flush();
    }
    let mut answer = String::new();
    match stdin.lock().read_line(&mut answer) {
        Ok(0) | Err(_) => ApprovalDecision::Deny,
        Ok(_) => ApprovalDecision::parse(&answer).unwrap_or(ApprovalDecision::Deny),
    }
}

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let workspace_dir = resolve_initial_workspace();

    if let Some(addr) = parse_web_addr(&args) {
        match WebServer::bind_workspace(&workspace_dir, demo_factory(), &addr) {
            Ok(server) => {
                println!(
                    "Athena Web UI listening at http://{} (workspace: {})",
                    server.local_addr(),
                    workspace_dir.display()
                );
                if let Err(err) = server.serve() {
                    eprintln!("Web server error: {err}");
                    std::process::exit(1);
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

    let (ev_tx, ev_rx) = mpsc::channel();
    let mut manager = SessionManager::new(demo_factory(), ev_tx);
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

    let emit_event = |event: &Event| {
        if json_mode {
            println!("{}", event_to_json(event));
        } else {
            render_tui_event(event);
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

        let mut line = String::new();
        match stdin.lock().read_line(&mut line) {
            Ok(0) => {
                let _ = manager.dispatch(
                    &session.id,
                    &client_id,
                    Op::Shutdown {
                        id: format!("op_{next_op}"),
                    },
                );
                while let Ok((_, ev)) = ev_rx.recv() {
                    emit_event(&ev);
                    if matches!(ev, Event::ShutdownAck { .. }) {
                        break;
                    }
                }
                break;
            }
            Ok(_) => {}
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
            println!("Commands: /help, /perm [never|necessary|always], /tools, /reset, /exit");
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

        let op = if let Some(raw_mode) = input.strip_prefix("/perm ") {
            let Some(mode) = PermissionMode::parse(raw_mode) else {
                println!("Invalid mode. Use: /perm never | necessary | always");
                continue;
            };
            Op::SetPermissionMode { id: op_id, mode }
        } else {
            match input {
                "/exit" => Op::Shutdown { id: op_id },
                "/reset" => Op::Reset { id: op_id },
                "/tools" => Op::ListTools { id: op_id },
                _ => Op::Prompt {
                    id: op_id,
                    input: input.to_string(),
                },
            }
        };

        let is_shutdown = matches!(op, Op::Shutdown { .. });
        if let Err(err) = manager.dispatch(&session.id, &client_id, op) {
            eprintln!("Dispatch error: {err}");
            break;
        }

        while let Ok((_, ev)) = ev_rx.recv() {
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
                let _ = manager.resolve_approval(&session.id, &client_id, approval_id, decision);
            }
            if is_terminal_event(&ev) {
                break;
            }
        }

        if is_shutdown {
            break;
        }
    }

    manager.release_lock(&session.id, &client_id);
}
