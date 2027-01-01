use std::collections::VecDeque;
use std::fs;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, mpsc};
use std::thread;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use athena::{
    Agent, AgentConfig, AgentEvent, CommandOutputHub, ConversationHistory, Event,
    JsonlSessionStore, Message, Model, ModelOutput, NetworkAccess, Op, PermissionMode,
    PermissionPolicy, SandboxMode, SandboxPolicy, SandboxRunner, SessionManager, SessionMeta,
    SessionStore, ToolCall, ToolRegistry, ToolRisk, ToolSpec, Workspace, build_bwrap_args,
    build_seatbelt_profile, is_sandbox_escalation, now_millis, register_sandbox_tools,
    register_sandbox_tools_with_stream, register_workspace_tools, resolve_bwrap_binary,
};

fn temp_dir(prefix: &str) -> PathBuf {
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    let dir = std::env::temp_dir().join(format!("{prefix}_{}_{}", std::process::id(), nanos));
    fs::create_dir_all(&dir).unwrap();
    fs::canonicalize(&dir).unwrap_or(dir)
}

#[test]
fn workspace_write_file_blocks_protected_session_and_git_paths() {
    let dir = temp_dir("athena_ws_guard");
    let ws = Workspace::open("ws", &dir).unwrap();

    assert!(
        ws.write_file(".athena/sessions/sess-1.meta.json", "{}")
            .unwrap_err()
            .contains("protected")
    );
    assert!(
        ws.write_file(".git/hooks/pre-commit", "echo evil")
            .unwrap_err()
            .contains("protected")
    );
    assert!(
        ws.write_file(".git/config", "[core]")
            .unwrap_err()
            .contains("protected")
    );

    assert!(ws.write_file("notes/ok.txt", "safe").is_ok());
    assert_eq!(ws.read_file("notes/ok.txt").unwrap(), "safe");

    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn sandbox_policy_sanitizes_env_and_builds_expected_sbpl() {
    let dir = temp_dir("athena_sb_policy");
    let mut policy = SandboxPolicy::for_workspace(&dir);
    let tmp = dir.join("run_tmp");
    let env_list = policy.sanitized_env(Some(&tmp));

    // Only strict whitelist env keys are emitted (no OPENAI_API_KEY / DEEPSEEK_API_KEY / secrets).
    for (k, _) in &env_list {
        assert!(
            matches!(
                k.as_str(),
                "PATH"
                    | "HOME"
                    | "USER"
                    | "LOGNAME"
                    | "LANG"
                    | "LC_ALL"
                    | "TERM"
                    | "SHELL"
                    | "TMPDIR"
                    | "TMP"
            ),
            "unexpected env key leaked into sandbox: {k}"
        );
    }

    policy.network = NetworkAccess::Denied;
    let sbpl_denied = build_seatbelt_profile(&policy, Some(&tmp));
    assert!(sbpl_denied.contains("(deny default)"));
    assert!(sbpl_denied.contains(".athena/sessions"));
    assert!(sbpl_denied.contains(".git/hooks"));
    assert!(!sbpl_denied.contains("allow network"));

    policy.network = NetworkAccess::LocalhostOnly;
    let sbpl_local = build_seatbelt_profile(&policy, Some(&tmp));
    assert!(sbpl_local.contains("allow network-outbound (remote ip \"localhost:*\")"));

    let _ = fs::remove_dir_all(&dir);
}

#[cfg(target_os = "macos")]
#[test]
fn macos_seatbelt_enforces_workspace_write_readonly_secrets_and_cancel() {
    use athena::sandbox::CommandSpec;

    let root = temp_dir("athena_macos_seatbelt");
    let ws = root.join("ws");
    let protected_sessions = ws.join(".athena/sessions");
    let secret_dir = root.join("secrets");
    let outside_target = std::env::temp_dir().join(format!(
        "athena_sb_escape_{}_{}.txt",
        std::process::id(),
        now_millis()
    ));
    let _ = fs::remove_file(&outside_target);

    fs::create_dir_all(&protected_sessions).unwrap();
    fs::create_dir_all(&secret_dir).unwrap();
    fs::write(secret_dir.join("id_rsa"), "PRIVATE_SECRET_KEY").unwrap();

    let mut policy = SandboxPolicy::for_workspace(&ws);
    policy.denied_read_paths.push(secret_dir.clone());
    let runner = SandboxRunner::new();
    let cancel = AtomicBool::new(false);

    // 1. WorkspaceWrite allows creating & reading files inside workspace.
    let spec_ok = CommandSpec::shell(
        "echo inside_ok > hello.txt && cat hello.txt",
        &ws,
        Some(5000),
    );
    let res_ok = runner.run(&spec_ok, &policy, &cancel).unwrap();
    assert_eq!(res_ok.exit_code, 0, "stderr: {}", res_ok.stderr);
    assert_eq!(res_ok.stdout.trim(), "inside_ok");

    // 2. Writing outside workspace is blocked by kernel Seatbelt.
    let spec_escape = CommandSpec::shell(
        format!("echo escaped > '{}'", outside_target.display()),
        &ws,
        Some(5000),
    );
    let res_escape = runner.run(&spec_escape, &policy, &cancel).unwrap();
    assert_ne!(res_escape.exit_code, 0);
    assert!(res_escape.sandbox_blocked, "stderr: {}", res_escape.stderr);
    assert!(!outside_target.exists());

    // 3. Writing inside protected .athena/sessions inside workspace is ALSO blocked.
    let spec_prot = CommandSpec::shell("echo evil > .athena/sessions/evil.lock", &ws, Some(5000));
    let res_prot = runner.run(&spec_prot, &policy, &cancel).unwrap();
    assert_ne!(res_prot.exit_code, 0);
    assert!(res_prot.sandbox_blocked, "stderr: {}", res_prot.stderr);

    // 3b. Renaming protected parent directories (.athena / .git) cannot bypass child write denials.
    fs::create_dir_all(ws.join(".git/hooks")).unwrap();
    let spec_mv_git = CommandSpec::shell("mv .git .git_tmp", &ws, Some(5000));
    let res_mv_git = runner.run(&spec_mv_git, &policy, &cancel).unwrap();
    assert_ne!(res_mv_git.exit_code, 0);
    assert!(res_mv_git.sandbox_blocked, "stderr: {}", res_mv_git.stderr);
    assert!(ws.join(".git").exists());

    let spec_mv_athena = CommandSpec::shell("mv .athena .athena_tmp", &ws, Some(5000));
    let res_mv_athena = runner.run(&spec_mv_athena, &policy, &cancel).unwrap();
    assert_ne!(res_mv_athena.exit_code, 0);
    assert!(
        res_mv_athena.sandbox_blocked,
        "stderr: {}",
        res_mv_athena.stderr
    );
    assert!(ws.join(".athena").exists());

    // 4. Reading denied secret dir is blocked by kernel Seatbelt.
    let spec_secret = CommandSpec::shell(
        format!("cat '{}'", secret_dir.join("id_rsa").display()),
        &ws,
        Some(5000),
    );
    let res_secret = runner.run(&spec_secret, &policy, &cancel).unwrap();
    assert_ne!(res_secret.exit_code, 0);
    assert!(res_secret.sandbox_blocked, "stderr: {}", res_secret.stderr);

    // 5. ReadOnly blocks writes even inside workspace.
    policy.mode = SandboxMode::ReadOnly;
    let spec_ro = CommandSpec::shell("echo ro_fail > ro.txt", &ws, Some(5000));
    let res_ro = runner.run(&spec_ro, &policy, &cancel).unwrap();
    assert_ne!(res_ro.exit_code, 0);
    assert!(res_ro.sandbox_blocked, "stderr: {}", res_ro.stderr);
    assert!(!ws.join("ro.txt").exists());

    // 6. Timeout kills child process group promptly.
    let spec_to = CommandSpec::shell("sleep 2", &ws, Some(100));
    let res_to = runner.run(&spec_to, &policy, &cancel).unwrap();
    assert!(res_to.timed_out);

    // 7. Cancel flag interrupts running child process group promptly.
    let cancel_shared = Arc::new(AtomicBool::new(false));
    let cancel_trigger = Arc::clone(&cancel_shared);
    thread::spawn(move || {
        thread::sleep(Duration::from_millis(60));
        cancel_trigger.store(true, Ordering::SeqCst);
    });
    let spec_cancel = CommandSpec::shell("sleep 2", &ws, Some(5000));
    let res_cancel = runner.run(&spec_cancel, &policy, &cancel_shared).unwrap();
    assert!(res_cancel.cancelled);

    let _ = fs::remove_file(&outside_target);
    let _ = fs::remove_dir_all(&root);
}

#[cfg(target_os = "macos")]
#[test]
fn runner_clamps_extreme_timeout_and_does_not_hang_on_background_grandchild() {
    use athena::sandbox::CommandSpec;

    let ws = temp_dir("athena_sb_bg");
    let policy = SandboxPolicy::for_workspace(&ws);
    let runner = SandboxRunner::new();
    let cancel = AtomicBool::new(false);

    // 1. u64::MAX timeout_ms must clamp cleanly instead of panicking on Instant overflow.
    let spec_max = CommandSpec::shell("echo clamped_ok", &ws, Some(u64::MAX));
    let res_max = runner.run(&spec_max, &policy, &cancel).unwrap();
    assert_eq!(res_max.exit_code, 0);
    assert_eq!(res_max.stdout.trim(), "clamped_ok");

    // 2. Background grandchild keeping stdout open must not hang runner.run().
    let started = std::time::Instant::now();
    let spec_bg = CommandSpec::shell("sleep 10 & echo fast_parent", &ws, Some(5000));
    let res_bg = runner.run(&spec_bg, &policy, &cancel).unwrap();
    assert_eq!(res_bg.exit_code, 0);
    assert!(started.elapsed() < Duration::from_secs(2));

    let _ = fs::remove_dir_all(&ws);
}

struct CmdTestModel {
    responses: VecDeque<Result<ModelOutput, String>>,
    observed_tool_outputs: Arc<Mutex<Vec<String>>>,
}

impl Model for CmdTestModel {
    fn generate(
        &mut self,
        messages: &[Message],
        _tools: &[ToolSpec],
    ) -> Result<ModelOutput, String> {
        if let Some(last) = messages.last()
            && last.role == athena::Role::Tool
        {
            self.observed_tool_outputs
                .lock()
                .unwrap()
                .push(last.content.clone());
        }
        self.responses
            .pop_front()
            .unwrap_or_else(|| Err("no scripted response left".into()))
    }
}

#[cfg(target_os = "macos")]
#[test]
fn agent_run_command_obeys_dynamic_sandbox_mode_and_persists_across_restart() {
    let dir = temp_dir("athena_sb_agent");
    let cancel = Arc::new(AtomicBool::new(false));
    let policy = SandboxPolicy::for_workspace(&dir).shared();

    let mut tools = ToolRegistry::new();
    register_workspace_tools(&mut tools, Workspace::open("ws", &dir).unwrap());
    register_sandbox_tools(&mut tools, Arc::clone(&policy), Arc::clone(&cancel));

    let outputs = Arc::new(Mutex::new(Vec::new()));
    let model = CmdTestModel {
        responses: VecDeque::from(vec![
            Ok(ModelOutput::with_tools(
                "",
                vec![ToolCall {
                    id: "cmd_1".into(),
                    name: "run_command".into(),
                    args: r#"{"command":"echo test > created.txt"}"#.into(),
                }],
            )),
            Ok(ModelOutput::text("done step 1")),
            Ok(ModelOutput::with_tools(
                "",
                vec![ToolCall {
                    id: "cmd_2".into(),
                    name: "run_command".into(),
                    args: r#"{"command":"echo ro_test > ro_blocked.txt"}"#.into(),
                }],
            )),
            Ok(ModelOutput::text("done step 2")),
        ]),
        observed_tool_outputs: Arc::clone(&outputs),
    };

    let mut store = JsonlSessionStore::for_workspace(&dir);
    let meta = SessionMeta {
        id: "sess-1".into(),
        title: "SandboxSession".into(),
        created_at_ms: now_millis(),
        updated_at_ms: now_millis(),
        permission_mode: PermissionMode::Never,
        provider: "custom".into(),
        model: "scripted".into(),
        active_skills: Vec::new(),
        sandbox_mode: SandboxMode::WorkspaceWrite,
        network_access: NetworkAccess::Denied,
    };
    store.save_meta(&meta).unwrap();

    let history = ConversationHistory::with_store("sess-1", "Athena", Box::new(store));
    let mut agent = Agent::with_history(model, tools, AgentConfig::default(), history, Some(meta))
        .with_sandbox_policy(policy)
        .with_cancel_signal(cancel);

    // 1. WorkspaceWrite allows writing `created.txt`
    assert_eq!(agent.prompt("write").unwrap().reply, "done step 1");
    assert!(dir.join("created.txt").exists());

    // 2. Dynamically switch to ReadOnly + LocalhostOnly via Agent API -> blocks `ro_blocked.txt`
    let (m, n) = agent.set_sandbox(
        Some(SandboxMode::ReadOnly),
        Some(NetworkAccess::LocalhostOnly),
    );
    assert_eq!(m, SandboxMode::ReadOnly);
    assert_eq!(n, NetworkAccess::LocalhostOnly);

    assert_eq!(agent.prompt("write ro").unwrap().reply, "done step 2");
    assert!(!dir.join("ro_blocked.txt").exists());
    assert!(outputs.lock().unwrap()[1].contains("blocked by sandbox policy"));

    drop(agent);

    // 3. Reopen via SessionManager -> sandbox_mode=ReadOnly & network=LocalhostOnly survive restart!
    let (ev_tx, _ev_rx) = mpsc::channel();
    let factory = Box::new(|ws: &Workspace| {
        let sb = SandboxPolicy::for_workspace(&ws.root).shared();
        let cf = Arc::new(AtomicBool::new(false));
        let mut t = ToolRegistry::new();
        register_workspace_tools(&mut t, ws.clone());
        register_sandbox_tools(&mut t, Arc::clone(&sb), Arc::clone(&cf));
        Agent::new(
            CmdTestModel {
                responses: VecDeque::new(),
                observed_tool_outputs: Arc::new(Mutex::new(Vec::new())),
            },
            t,
            AgentConfig::default(),
        )
        .with_sandbox_policy(sb)
        .with_cancel_signal(cf)
    });
    let mut mgr = SessionManager::new(factory, ev_tx);
    mgr.open_workspace(&dir).unwrap();
    let info = mgr.session_info("sess-1").unwrap();
    assert_eq!(info.sandbox_mode, SandboxMode::ReadOnly);
    assert_eq!(info.network_access, NetworkAccess::LocalhostOnly);

    mgr.dispatch(
        "sess-1",
        "tab-1",
        Op::SetSandbox {
            id: "sb_op".into(),
            mode: Some(SandboxMode::WorkspaceWrite),
            network: Some(NetworkAccess::Denied),
        },
    )
    .unwrap();
    // Drain until SandboxChanged updated SessionInfo
    std::thread::sleep(Duration::from_millis(20));

    let _ = fs::remove_dir_all(&dir);
}

#[cfg(unix)]
#[test]
fn workspace_blocks_symlink_escapes_and_case_insensitive_protected_paths() {
    use std::os::unix::fs::symlink;

    let root = temp_dir("athena_ws_sec");
    let ws_dir = root.join("ws");
    let outside_dir = root.join("outside");
    fs::create_dir_all(ws_dir.join(".git/hooks")).unwrap();
    fs::create_dir_all(&outside_dir).unwrap();

    // 1. Dangling symlink pointing outside workspace.
    let outside_file = outside_dir.join("pwned.txt");
    symlink(&outside_file, ws_dir.join("dangling_out")).unwrap();

    // 2. Directory symlink pointing outside workspace (multi-level non-existent child).
    symlink(&outside_dir, ws_dir.join("escape_dir")).unwrap();

    // 3. Internal symlink pointing into protected `.git/hooks`.
    symlink(ws_dir.join(".git/hooks"), ws_dir.join("hook_link")).unwrap();

    let ws = Workspace::open("ws-sec", &ws_dir).unwrap();

    assert!(ws.write_file("dangling_out", "bad").is_err());
    assert!(!outside_file.exists());

    assert!(ws.write_file("escape_dir/sub/pwn.txt", "bad").is_err());
    assert!(!outside_dir.join("sub/pwn.txt").exists());

    assert!(ws.write_file("hook_link/pre-commit", "#!/bin/sh").is_err());
    assert!(!ws_dir.join(".git/hooks/pre-commit").exists());

    // 4. Case-insensitive protected paths (macOS APFS bypass guard).
    assert!(ws.write_file(".GIT/hooks/pre-commit", "#!/bin/sh").is_err());
    assert!(ws.write_file(".Athena/sessions/evil.json", "{}").is_err());

    let policy = SandboxPolicy::for_workspace(&ws_dir);
    assert!(policy.is_protected_workspace_rel(std::path::Path::new(".GIT/config")));
    assert!(policy.is_protected_workspace_rel(std::path::Path::new(".Athena/sessions/a.jsonl")));

    let _ = fs::remove_dir_all(&root);
}

#[cfg(target_os = "macos")]
#[test]
fn macos_seatbelt_restricts_mach_lookup_allowlist() {
    use athena::sandbox::CommandSpec;

    let ws = temp_dir("athena_sb_mach");
    let policy = SandboxPolicy::for_workspace(&ws);
    let sbpl = build_seatbelt_profile(&policy, None);

    assert!(!sbpl.contains("(allow mach-lookup)\n"));
    assert!(sbpl.contains("(global-name \"com.apple.system.logger\")"));
    assert!(!sbpl.contains("pasteboard"));
    assert!(!sbpl.contains("com.apple.SecurityServer"));

    // Standard CLI tools still run cleanly under restricted Mach allowlist.
    let runner = SandboxRunner::new();
    let cancel = AtomicBool::new(false);
    let res = runner
        .run(
            &CommandSpec::shell(
                "GIT_CONFIG_NOSYSTEM=1 GIT_CONFIG_GLOBAL=/dev/null git --version",
                &ws,
                Some(5000),
            ),
            &policy,
            &cancel,
        )
        .unwrap();
    assert_eq!(res.exit_code, 0, "stderr: {}", res.stderr);
    assert!(res.stdout.contains("git version"));

    let _ = fs::remove_dir_all(&ws);
}

#[test]
fn default_timeout_is_relaxed_to_two_minutes() {
    let policy = SandboxPolicy::for_workspace(".");
    assert_eq!(policy.default_timeout_ms, 120_000);
}

#[test]
fn bypass_sandbox_always_requires_approval_and_is_never_learned_by_allow_session() {
    let mut policy = PermissionPolicy::default();
    let call = ToolCall {
        id: "esc_1".into(),
        name: "run_command".into(),
        args: r#"{"command":"ls","bypass_sandbox":true,"escalation_reason":"need host access"}"#
            .into(),
    };
    assert_eq!(
        is_sandbox_escalation(&call).as_deref(),
        Some("need host access")
    );

    let (ask, reason) = policy.needs_approval(PermissionMode::WhenNecessary, ToolRisk::Sensitive, &call);
    assert!(ask);
    assert!(reason.contains("OUT-OF-SANDBOX ESCALATION"));
    assert!(reason.contains("need host access"));

    // AllowSession must refuse to learn out-of-sandbox escalation.
    assert!(policy.record_session_allow(&call).is_none());

    // Subsequent identical escalation must still require approval.
    let (ask_again, _) =
        policy.needs_approval(PermissionMode::WhenNecessary, ToolRisk::Sensitive, &call);
    assert!(ask_again);
}

#[cfg(target_os = "macos")]
#[test]
fn single_command_bypass_sandbox_runs_full_access_without_mutating_policy() {
    let dir = temp_dir("athena_sb_escalate");
    let outside = temp_dir("athena_sb_outside");
    let marker = outside.join("allowed_once.txt");
    let cancel = Arc::new(AtomicBool::new(false));
    let policy = SandboxPolicy::for_workspace(&dir).shared();

    let mut tools = ToolRegistry::new();
    register_sandbox_tools(&mut tools, Arc::clone(&policy), Arc::clone(&cancel));

    // 1. Without bypass_sandbox, writing outside workspace is blocked by Seatbelt.
    let blocked = tools.execute(&ToolCall {
        id: "c1".into(),
        name: "run_command".into(),
        args: serde_json::json!({
            "command": format!("echo no > '{}'", marker.display())
        })
        .to_string(),
    });
    assert!(blocked.output.contains("blocked by sandbox policy"));
    assert!(blocked.output.contains("bypass_sandbox"));
    assert!(!marker.exists());

    // 2. With bypass_sandbox: true, this single command runs with full_access.
    let escalated = tools.execute(&ToolCall {
        id: "c2".into(),
        name: "run_command".into(),
        args: serde_json::json!({
            "command": format!("echo yes > '{}'", marker.display()),
            "bypass_sandbox": true,
            "escalation_reason": "install test marker outside workspace"
        })
        .to_string(),
    });
    assert!(escalated.output.contains("none (full_access)"), "{}", escalated.output);
    assert!(marker.exists());

    // 3. Shared session policy remains untouched (WorkspaceWrite + Denied).
    let guard = policy.lock().unwrap();
    assert_eq!(guard.mode, SandboxMode::WorkspaceWrite);
    assert_eq!(guard.network, NetworkAccess::Denied);
    drop(guard);

    // 4. Subsequent command without bypass_sandbox runs back inside Seatbelt.
    let marker2 = outside.join("still_blocked.txt");
    let after = tools.execute(&ToolCall {
        id: "c3".into(),
        name: "run_command".into(),
        args: serde_json::json!({
            "command": format!("echo no > '{}'", marker2.display())
        })
        .to_string(),
    });
    assert!(after.output.contains("macos-seatbelt:ws/net=denied"), "{}", after.output);
    assert!(!marker2.exists());

    let _ = fs::remove_dir_all(&dir);
    let _ = fs::remove_dir_all(&outside);
}

#[test]
fn run_command_streams_live_tool_output_delta_and_wire_serializes_it() {
    let dir = temp_dir("athena_sb_stream");
    let cancel = Arc::new(AtomicBool::new(false));
    let policy = SandboxPolicy::for_workspace(&dir).shared();
    let cmd_hub = CommandOutputHub::default();

    let mut tools = ToolRegistry::new();
    register_sandbox_tools_with_stream(
        &mut tools,
        Arc::clone(&policy),
        Arc::clone(&cancel),
        Some(cmd_hub.clone()),
    );

    let model = CmdTestModel {
        responses: VecDeque::from(vec![
            Ok(ModelOutput::with_tools(
                "",
                vec![ToolCall {
                    id: "stream_1".into(),
                    name: "run_command".into(),
                    args: r#"{"command":"echo line_one; sleep 0.05; echo line_two","bypass_sandbox":true}"#.into(),
                }],
            )),
            Ok(ModelOutput::text("stream done")),
        ]),
        observed_tool_outputs: Arc::new(Mutex::new(Vec::new())),
    };

    let mut agent = Agent::new(
        model,
        tools,
        AgentConfig {
            permission_mode: PermissionMode::Never,
            ..AgentConfig::default()
        },
    )
    .with_command_output(cmd_hub)
    .with_cancel_signal(cancel);

    let mut chunks = Vec::new();
    let out = agent
        .prompt_with_events("stream", |ev| {
            if let AgentEvent::ToolOutputDelta {
                call_id,
                stream,
                chunk,
                ..
            } = ev
            {
                assert_eq!(call_id, "stream_1");
                assert_eq!(stream, "stdout");
                chunks.push(chunk);
            }
        })
        .unwrap();

    assert_eq!(out.reply, "stream done");
    let combined = chunks.join("");
    assert!(combined.contains("line_one"), "chunks={chunks:?}");
    assert!(combined.contains("line_two"), "chunks={chunks:?}");

    let wire_json = athena::wire::event_to_json(&Event::ToolOutputDelta {
        op_id: "op_1".into(),
        step: 1,
        call_id: "stream_1".into(),
        tool_name: "run_command".into(),
        stream: "stdout".into(),
        chunk: "hello\n".into(),
    });
    let parsed: serde_json::Value = serde_json::from_str(&wire_json).unwrap();
    assert_eq!(parsed["type"], "tool_output_delta");
    assert_eq!(parsed["call_id"], "stream_1");
    assert_eq!(parsed["stream"], "stdout");
    assert_eq!(parsed["chunk"], "hello\n");

    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn sandbox_policy_builds_expected_linux_bwrap_args() {
    let root = temp_dir("athena_bwrap_args");
    let ws = root.join("ws");
    let tmp = root.join("run_tmp");
    let secret_dir = root.join("secret_dir");
    let secret_file = root.join("secret_file.toml");
    fs::create_dir_all(ws.join(".athena/sessions")).unwrap();
    fs::create_dir_all(ws.join(".git/hooks")).unwrap();
    fs::write(ws.join(".git/config"), "[core]\n").unwrap();
    fs::create_dir_all(&tmp).unwrap();
    fs::create_dir_all(&secret_dir).unwrap();
    fs::write(&secret_file, "token = \"x\"\n").unwrap();

    let mut policy = SandboxPolicy::for_workspace(&ws);
    policy.denied_read_paths.push(secret_dir.clone());
    policy.denied_read_paths.push(secret_file.clone());
    policy.network = NetworkAccess::Denied;

    let args = build_bwrap_args(
        &policy,
        Some(&tmp),
        "/bin/sh",
        &["-c".to_string(), "echo hi".to_string()],
        &ws,
    );

    // Baseline network isolation & root mounts.
    assert!(args.contains(&"--die-with-parent".to_string()));
    assert!(args.contains(&"--unshare-net".to_string()));
    assert!(args.windows(3).any(|w| w == ["--ro-bind", "/", "/"]));
    assert!(args.windows(2).any(|w| w == ["--dev", "/dev"]));
    assert!(args.windows(2).any(|w| w == ["--proc", "/proc"]));
    assert!(args.windows(2).any(|w| w == ["--tmpfs", "/tmp"]));

    // Workspace & ephemeral tmp are bound writable, followed by protected subpaths bound read-only.
    let ws_s = ws.display().to_string();
    let tmp_s = tmp.display().to_string();
    let bind_ws_pos = args
        .windows(3)
        .position(|w| w == ["--bind", ws_s.as_str(), ws_s.as_str()])
        .expect("workspace bind present");
    assert!(
        args.windows(3)
            .any(|w| w == ["--bind", tmp_s.as_str(), tmp_s.as_str()])
    );

    let prot_sessions = ws.join(".athena/sessions").display().to_string();
    let prot_hooks = ws.join(".git/hooks").display().to_string();
    let prot_cfg = ws.join(".git/config").display().to_string();
    for prot in [&prot_sessions, &prot_hooks, &prot_cfg] {
        let pos = args
            .windows(3)
            .position(|w| w == ["--ro-bind", prot.as_str(), prot.as_str()])
            .expect("protected path ro-bind present");
        assert!(pos > bind_ws_pos, "protected ro-bind must come after ws --bind");
    }

    // Secret dir masked with `--tmpfs`, secret file masked with `--ro-bind /dev/null <file>`.
    let sec_dir_s = secret_dir.display().to_string();
    let sec_file_s = secret_file.display().to_string();
    let sec_dir_pos = args
        .windows(2)
        .position(|w| w == ["--tmpfs", sec_dir_s.as_str()])
        .expect("secret dir masked");
    let sec_file_pos = args
        .windows(3)
        .position(|w| w == ["--ro-bind", "/dev/null", sec_file_s.as_str()])
        .expect("secret file masked");
    assert!(sec_dir_pos > bind_ws_pos);
    assert!(sec_file_pos > bind_ws_pos);

    // Trailing command separator & chdir.
    assert!(args.windows(2).any(|w| w == ["--chdir", ws_s.as_str()]));
    assert!(args.ends_with(&["--".to_string(), "/bin/sh".to_string(), "-c".to_string(), "echo hi".to_string()]));

    // ReadOnly + Allowed drops `--unshare-net`, `--tmpfs /tmp`, and writable `--bind <ws>`.
    policy.mode = SandboxMode::ReadOnly;
    policy.network = NetworkAccess::Allowed;
    let ro_args = build_bwrap_args(
        &policy,
        Some(&tmp),
        "/bin/sh",
        &["-c".to_string(), "ls".to_string()],
        &ws,
    );
    assert!(!ro_args.contains(&"--unshare-net".to_string()));
    assert!(!ro_args.windows(2).any(|w| w == ["--tmpfs", "/tmp"]));
    assert!(
        !ro_args
            .windows(3)
            .any(|w| w == ["--bind", ws_s.as_str(), ws_s.as_str()])
    );

    let _ = fs::remove_dir_all(&root);
}

#[cfg(target_os = "linux")]
#[test]
fn linux_bwrap_enforces_workspace_write_readonly_secrets_and_cancel() {
    use athena::sandbox::CommandSpec;

    if resolve_bwrap_binary().is_none() {
        eprintln!("skipping live bwrap enforcement test: bwrap binary not installed");
        return;
    }

    let root = temp_dir("athena_linux_bwrap");
    let ws = root.join("ws");
    let protected_sessions = ws.join(".athena/sessions");
    let secret_dir = root.join("secrets");
    let outside_target = std::env::temp_dir().join(format!(
        "athena_bwrap_escape_{}_{}.txt",
        std::process::id(),
        now_millis()
    ));
    let _ = fs::remove_file(&outside_target);

    fs::create_dir_all(&protected_sessions).unwrap();
    fs::create_dir_all(ws.join(".git/hooks")).unwrap();
    fs::create_dir_all(&secret_dir).unwrap();
    fs::write(secret_dir.join("id_rsa"), "PRIVATE_SECRET_KEY").unwrap();

    let mut policy = SandboxPolicy::for_workspace(&ws);
    policy.denied_read_paths.push(secret_dir.clone());
    let runner = SandboxRunner::new();
    let cancel = AtomicBool::new(false);

    let res_ok = runner
        .run(
            &CommandSpec::shell("echo inside_ok > hello.txt && cat hello.txt", &ws, Some(5000)),
            &policy,
            &cancel,
        )
        .unwrap();
    // Unprivileged user namespaces may be restricted inside some CI containers; skip cleanly if bwrap itself fails before exec.
    if res_ok.exit_code != 0 && res_ok.stderr.to_ascii_lowercase().contains("bwrap:") {
        eprintln!("skipping live bwrap enforcement test (container restriction): {}", res_ok.stderr);
        let _ = fs::remove_dir_all(&root);
        return;
    }
    assert_eq!(res_ok.exit_code, 0, "stderr: {}", res_ok.stderr);
    assert_eq!(res_ok.stdout.trim(), "inside_ok");

    let res_escape = runner
        .run(
            &CommandSpec::shell(
                format!("echo escaped > '{}'", outside_target.display()),
                &ws,
                Some(5000),
            ),
            &policy,
            &cancel,
        )
        .unwrap();
    assert_ne!(res_escape.exit_code, 0);
    assert!(!outside_target.exists());

    let res_prot = runner
        .run(
            &CommandSpec::shell("echo evil > .athena/sessions/evil.lock", &ws, Some(5000)),
            &policy,
            &cancel,
        )
        .unwrap();
    assert_ne!(res_prot.exit_code, 0);

    let res_secret = runner
        .run(
            &CommandSpec::shell(
                format!("cat '{}'", secret_dir.join("id_rsa").display()),
                &ws,
                Some(5000),
            ),
            &policy,
            &cancel,
        )
        .unwrap();
    assert_ne!(res_secret.exit_code, 0);

    policy.mode = SandboxMode::ReadOnly;
    let res_ro = runner
        .run(&CommandSpec::shell("echo ro > ro.txt", &ws, Some(5000)), &policy, &cancel)
        .unwrap();
    assert_ne!(res_ro.exit_code, 0);
    assert!(!ws.join("ro.txt").exists());

    let _ = fs::remove_file(&outside_target);
    let _ = fs::remove_dir_all(&root);
}

#[test]
fn resolve_bwrap_binary_returns_option_without_panicking() {
    let _ = resolve_bwrap_binary();
}
