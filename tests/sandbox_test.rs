use std::collections::VecDeque;
use std::fs;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, mpsc};
use std::thread;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use athena::{
    Agent, AgentConfig, ConversationHistory, JsonlSessionStore, Message, Model, ModelOutput,
    NetworkAccess, Op, PermissionMode, SandboxMode, SandboxPolicy, SandboxRunner, SessionManager,
    SessionMeta, SessionStore, ToolCall, ToolRegistry, ToolSpec, Workspace, build_seatbelt_profile,
    now_millis, register_sandbox_tools, register_workspace_tools,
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
