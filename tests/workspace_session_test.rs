use std::fs;
use std::path::PathBuf;
use std::sync::mpsc;
use std::time::{SystemTime, UNIX_EPOCH};

use athena::{
    Agent, AgentConfig, FnTool, Message, Model, ModelOutput, Op, SessionError, SessionManager,
    ToolCall, ToolRegistry, ToolSpec, Workspace, register_workspace_tools,
};

struct ThreadRecordingModel;

impl Model for ThreadRecordingModel {
    fn generate(
        &mut self,
        messages: &[Message],
        _tools: &[ToolSpec],
    ) -> Result<ModelOutput, String> {
        let last = messages.last().unwrap();
        if last.role == athena::Role::Tool {
            return Ok(ModelOutput::text(last.content.clone()));
        }
        let tid = format!("{:?}", std::thread::current().id());
        if last.content == "tid" {
            return Ok(ModelOutput::text(tid));
        }
        Ok(ModelOutput::with_tools(
            "",
            vec![ToolCall {
                id: "c1".into(),
                name: "read_file".into(),
                args: "hello.txt".into(),
            }],
        ))
    }
}

fn temp_dir(prefix: &str) -> PathBuf {
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    let dir = std::env::temp_dir().join(format!("{prefix}_{}_{}", std::process::id(), nanos));
    fs::create_dir_all(&dir).unwrap();
    dir
}

#[test]
fn workspace_resolves_scoped_files_and_blocks_escapes() {
    let dir = temp_dir("athena_ws");
    fs::write(dir.join("hello.txt"), "world").unwrap();

    let ws = Workspace::open("ws-1", &dir).unwrap();
    assert_eq!(ws.read_file("hello.txt").unwrap(), "world");
    assert!(ws.resolve_inside("../etc/passwd").is_err());
    assert!(ws.resolve_inside("/etc/passwd").is_err());

    let mut tools = ToolRegistry::new();
    register_workspace_tools(&mut tools, ws);
    assert_eq!(tools.specs().len(), 7);

    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn one_session_uses_one_dedicated_thread_and_locks_concurrent_clients() {
    let dir = temp_dir("athena_sess");
    fs::write(dir.join("hello.txt"), "inside ws").unwrap();

    let (ev_tx, ev_rx) = mpsc::channel();
    let factory = Box::new(|ws: &Workspace| {
        let mut tools = ToolRegistry::new();
        register_workspace_tools(&mut tools, ws.clone());
        tools.register(FnTool::new("noop", "noop", |_| Ok("ok".into())));
        Agent::new(ThreadRecordingModel, tools, AgentConfig::default())
    });

    let mut mgr = SessionManager::new(factory, ev_tx);
    let ws = mgr.open_workspace(&dir).unwrap();
    let s1 = mgr.create_session(&ws.id, Some("S1".into())).unwrap();
    let s2 = mgr.create_session(&ws.id, Some("S2".into())).unwrap();

    // Drain SessionReady events.
    let _ = ev_rx.recv().unwrap();
    let _ = ev_rx.recv().unwrap();

    // Client A acquires s1, Client B must be locked out.
    mgr.acquire_lock(&s1.id, "tab-a").unwrap();
    let err = mgr.acquire_lock(&s1.id, "tab-b").unwrap_err();
    assert!(matches!(
        err,
        SessionError::Locked { session_id, locked_by } if session_id == s1.id && locked_by == "tab-a"
    ));

    // Client B cannot dispatch ops to s1 while locked by tab-a.
    let dispatch_err = mgr
        .dispatch(
            &s1.id,
            "tab-b",
            Op::Prompt {
                id: "op1".into(),
                input: "tid".into(),
            },
        )
        .unwrap_err();
    assert!(matches!(dispatch_err, SessionError::Locked { .. }));

    // Client B can open and use s2 on a different thread.
    mgr.dispatch(
        &s1.id,
        "tab-a",
        Op::Prompt {
            id: "op_s1".into(),
            input: "tid".into(),
        },
    )
    .unwrap();
    let mut tid1 = String::new();
    while let Ok((sid, ev)) = ev_rx.recv() {
        if sid == s1.id
            && let athena::Event::TurnCompleted { reply, .. } = ev
        {
            tid1 = reply;
            break;
        }
    }

    mgr.dispatch(
        &s2.id,
        "tab-b",
        Op::Prompt {
            id: "op_s2".into(),
            input: "tid".into(),
        },
    )
    .unwrap();
    let mut tid2 = String::new();
    while let Ok((sid, ev)) = ev_rx.recv() {
        if sid == s2.id
            && let athena::Event::TurnCompleted { reply, .. } = ev
        {
            tid2 = reply;
            break;
        }
    }

    assert_ne!(tid1, tid2);

    // After releasing s1, tab-b can acquire it.
    assert!(mgr.release_lock(&s1.id, "tab-a"));
    mgr.acquire_lock(&s1.id, "tab-b").unwrap();

    drop(mgr);
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn stale_conn_disconnect_does_not_drop_newer_lock_and_observers_deduplicate() {
    let dir = temp_dir("athena_conn_guard");
    let (ev_tx, ev_rx) = mpsc::channel();
    let factory = Box::new(|ws: &Workspace| {
        let mut tools = ToolRegistry::new();
        register_workspace_tools(&mut tools, ws.clone());
        Agent::new(ThreadRecordingModel, tools, AgentConfig::default())
    });

    let mut mgr = SessionManager::new(factory, ev_tx);
    let ws = mgr.open_workspace(&dir).unwrap();
    let s1 = mgr.create_session(&ws.id, None).unwrap();
    let _ = ev_rx.recv().unwrap();

    // Tab A connects with conn_id=1, then refreshes -> conn_id=2 arrives BEFORE conn_id=1 closes.
    mgr.acquire_lock_with_conn(&s1.id, "tab-a", 1).unwrap();
    mgr.acquire_lock_with_conn(&s1.id, "tab-a", 2).unwrap();

    // Stale disconnect for conn_id=1 must NOT release the lock held by conn_id=2!
    assert!(!mgr.release_if_conn(&s1.id, "tab-a", 1));
    assert_eq!(
        mgr.session_info(&s1.id).unwrap().locked_by.as_deref(),
        Some("tab-a")
    );

    // Tab B connects twice (reconnecting) -> counted once as observer.
    assert!(mgr.acquire_lock_with_conn(&s1.id, "tab-b", 10).is_err());
    assert!(mgr.acquire_lock_with_conn(&s1.id, "tab-b", 11).is_err());
    assert_eq!(mgr.session_info(&s1.id).unwrap().observer_count, 1);

    // Stale observer conn_id=10 disconnect must NOT remove conn_id=11.
    assert!(!mgr.release_if_conn(&s1.id, "tab-b", 10));
    assert_eq!(mgr.session_info(&s1.id).unwrap().observer_count, 1);

    // Matching conn_id=11 removes observer cleanly.
    assert!(mgr.release_if_conn(&s1.id, "tab-b", 11));
    assert_eq!(mgr.session_info(&s1.id).unwrap().observer_count, 0);

    // Matching conn_id=2 releases writer lock cleanly.
    assert!(mgr.release_if_conn(&s1.id, "tab-a", 2));
    assert_eq!(mgr.session_info(&s1.id).unwrap().locked_by, None);

    drop(mgr);
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn force_takeover_demotes_previous_holder_to_observer_and_denies_pending_approvals() {
    let dir = temp_dir("athena_takeover");
    fs::write(dir.join("hello.txt"), "inside ws").unwrap();

    let (ev_tx, ev_rx) = mpsc::channel();
    let factory = Box::new(|ws: &Workspace| {
        let mut tools = ToolRegistry::new();
        register_workspace_tools(&mut tools, ws.clone());
        Agent::new(ThreadRecordingModel, tools, AgentConfig::default())
    });

    let mut mgr = SessionManager::new(factory, ev_tx);
    let ws = mgr.open_workspace(&dir).unwrap();
    let s1 = mgr.create_session(&ws.id, Some("Takeover".into())).unwrap();
    let _ = ev_rx.recv().unwrap(); // SessionReady

    // Tab A holds writer lock with conn_id=1; Tab B connects as observer with conn_id=2.
    mgr.acquire_lock_with_conn(&s1.id, "tab-a", 1).unwrap();
    assert!(mgr.acquire_lock_with_conn(&s1.id, "tab-b", 2).is_err());
    assert_eq!(mgr.session_info(&s1.id).unwrap().observer_count, 1);

    // Tab A triggers an approval wait under PermissionMode::Always.
    mgr.dispatch(
        &s1.id,
        "tab-a",
        Op::SetPermissionMode {
            id: "perm1".into(),
            mode: athena::PermissionMode::Always,
        },
    )
    .unwrap();
    mgr.dispatch(
        &s1.id,
        "tab-a",
        Op::Prompt {
            id: "op_wait".into(),
            input: "read".into(),
        },
    )
    .unwrap();

    loop {
        let (_, ev) = ev_rx.recv().unwrap();
        if matches!(ev, athena::Event::ApprovalRequired { .. }) {
            break;
        }
    }

    // Tab B takes over: pending approval is denied so turn completes cleanly,
    // Tab B's conn_id=2 is promoted to writer, and Tab A's conn_id=1 becomes observer.
    let (prev, info) = mgr.force_takeover(&s1.id, "tab-b", None).unwrap();
    assert_eq!(prev.as_deref(), Some("tab-a"));
    assert_eq!(info.locked_by.as_deref(), Some("tab-b"));
    assert_eq!(info.observer_count, 1);

    let mut resolved_denied = false;
    let mut completed = false;
    while let Ok((_, ev)) = ev_rx.recv() {
        match ev {
            athena::Event::ApprovalResolved { decision, .. } => {
                resolved_denied = decision == athena::ApprovalDecision::Deny;
            }
            athena::Event::TurnCompleted { .. } => {
                completed = true;
                break;
            }
            _ => {}
        }
    }
    assert!(resolved_denied);
    assert!(completed);

    // Tab A cannot dispatch ops anymore.
    assert!(
        mgr.dispatch(
            &s1.id,
            "tab-a",
            Op::Prompt {
                id: "op_denied".into(),
                input: "tid".into(),
            },
        )
        .is_err()
    );

    // Closing Tab A's conn_id=1 drops observer cleanly without touching Tab B's writer lock.
    assert!(mgr.release_if_conn(&s1.id, "tab-a", 1));
    let info_after = mgr.session_info(&s1.id).unwrap();
    assert_eq!(info_after.locked_by.as_deref(), Some("tab-b"));
    assert_eq!(info_after.observer_count, 0);

    // Closing Tab B's promoted conn_id=2 releases the writer lock.
    assert!(mgr.release_if_conn(&s1.id, "tab-b", 2));
    assert_eq!(mgr.session_info(&s1.id).unwrap().locked_by, None);

    drop(mgr);
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn persisted_sessions_restore_across_restart_and_support_deletion() {
    use athena::{ProviderRegistry, SwitchableModel};
    use std::sync::Arc;

    let dir = temp_dir("athena_persist_delete");
    let registry = Arc::new(ProviderRegistry {
        ollama_host: "http://127.0.0.1:1".into(),
        ollama_default_model: None,
        anthropic_base_url: "https://api.anthropic.com".into(),
        anthropic_api_key: None,
        anthropic_default_model: "claude-sonnet-4-6".into(),
        openai_base_url: "https://api.openai.com/v1".into(),
        openai_api_key: None,
        openai_default_model: "gpt-4o-mini".into(),
        deepseek_base_url: "https://api.deepseek.com/v1".into(),
        deepseek_api_key: None,
        deepseek_default_model: "deepseek-chat".into(),
        preferred_provider: Some("demo".into()),
        preferred_model: Some("demo".into()),
    });

    // Instance 1: create two sessions, mutate state & history, then shut down cleanly.
    let s1_id;
    let s2_id;
    {
        let (ev_tx, ev_rx) = mpsc::channel();
        let reg_clone = Arc::clone(&registry);
        let factory: athena::AgentFactory<SwitchableModel> = Box::new(move |ws: &Workspace| {
            let mut tools = ToolRegistry::new();
            register_workspace_tools(&mut tools, ws.clone());
            Agent::new(
                SwitchableModel::from_registry(Arc::clone(&reg_clone)),
                tools,
                AgentConfig::default(),
            )
        });
        let mut mgr = SessionManager::new(factory, ev_tx);
        let ws = mgr.open_workspace(&dir).unwrap();
        let s1 = mgr
            .create_session(&ws.id, Some("Persistent One".into()))
            .unwrap();
        let s2 = mgr
            .create_session(&ws.id, Some("Temp Session".into()))
            .unwrap();
        s1_id = s1.id.clone();
        s2_id = s2.id.clone();
        let _ = ev_rx.recv().unwrap();
        let _ = ev_rx.recv().unwrap();

        mgr.acquire_lock(&s1_id, "tab-a").unwrap();
        mgr.dispatch(
            &s1_id,
            "tab-a",
            Op::SetPermissionMode {
                id: "op_perm".into(),
                mode: athena::PermissionMode::Never,
            },
        )
        .unwrap();
        let _ = ev_rx.recv().unwrap();

        mgr.dispatch(
            &s1_id,
            "tab-a",
            Op::Prompt {
                id: "op_p1".into(),
                input: "hello persist".into(),
            },
        )
        .unwrap();
        while let Ok((_, ev)) = ev_rx.recv() {
            if matches!(ev, athena::Event::TurnCompleted { .. }) {
                break;
            }
        }
        mgr.release_lock(&s1_id, "tab-a");
    }

    // Instance 2: reopen workspace -> restores both sessions, permissions, and history; then delete s2.
    {
        let (ev_tx, ev_rx) = mpsc::channel();
        let reg_clone = Arc::clone(&registry);
        let factory: athena::AgentFactory<SwitchableModel> = Box::new(move |ws: &Workspace| {
            let mut tools = ToolRegistry::new();
            register_workspace_tools(&mut tools, ws.clone());
            Agent::new(
                SwitchableModel::from_registry(Arc::clone(&reg_clone)),
                tools,
                AgentConfig::default(),
            )
        });
        let mut mgr = SessionManager::new(factory, ev_tx);
        let _ws = mgr.open_workspace(&dir).unwrap();
        let snap = mgr.snapshot();
        assert_eq!(snap.sessions.len(), 2);

        let restored_s1 = snap.sessions.iter().find(|s| s.id == s1_id).unwrap();
        assert_eq!(restored_s1.title, "Persistent One");
        assert_eq!(restored_s1.permission_mode, athena::PermissionMode::Never);
        assert_eq!(restored_s1.provider, "demo");

        // History survives restart.
        mgr.acquire_lock(&s1_id, "tab-b").unwrap();
        mgr.dispatch(&s1_id, "tab-b", Op::GetHistory { id: "op_h".into() })
            .unwrap();
        let mut got_messages = Vec::new();
        while let Ok((sid, ev)) = ev_rx.recv() {
            if sid == s1_id
                && let athena::Event::HistorySnapshot { messages, .. } = ev
            {
                got_messages = messages;
                break;
            }
        }
        assert!(got_messages.iter().any(|m| m.content == "hello persist"));

        // Another client cannot delete a session locked by tab-b.
        assert!(matches!(
            mgr.delete_session(&s1_id, "tab-other"),
            Err(SessionError::Locked { .. })
        ));

        // Unlocked session s2 can be deleted and disappears from disk.
        mgr.delete_session(&s2_id, "tab-b").unwrap();
        assert!(
            !dir.join(".athena/sessions")
                .join(format!("{s2_id}.meta.json"))
                .exists()
        );
        assert!(
            !dir.join(".athena/sessions")
                .join(format!("{s2_id}.jsonl"))
                .exists()
        );
        assert_eq!(mgr.snapshot().sessions.len(), 1);
    }

    // Instance 3: deleted session stays deleted after another restart.
    {
        let (ev_tx, _ev_rx) = mpsc::channel();
        let factory: athena::AgentFactory<SwitchableModel> = Box::new(move |ws: &Workspace| {
            let mut tools = ToolRegistry::new();
            register_workspace_tools(&mut tools, ws.clone());
            Agent::new(
                SwitchableModel::from_registry(Arc::clone(&registry)),
                tools,
                AgentConfig::default(),
            )
        });
        let mut mgr = SessionManager::new(factory, ev_tx);
        let _ = mgr.open_workspace(&dir).unwrap();
        let snap = mgr.snapshot();
        assert_eq!(snap.sessions.len(), 1);
        assert_eq!(snap.sessions[0].id, s1_id);
    }

    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn lazy_spawn_park_lru_cap_and_panic_auto_recovery() {
    use athena::ThreadManagerConfig;
    use std::sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    };

    let dir = temp_dir("athena_lazy_recover");

    // Seed two persisted sessions on disk first.
    {
        let (ev_tx, _ev_rx) = mpsc::channel();
        let factory = Box::new(|ws: &Workspace| {
            let mut tools = ToolRegistry::new();
            register_workspace_tools(&mut tools, ws.clone());
            Agent::new(ThreadRecordingModel, tools, AgentConfig::default())
        });
        let mut mgr = SessionManager::new(factory, ev_tx);
        let ws = mgr.open_workspace(&dir).unwrap();
        mgr.create_session(&ws.id, Some("Seed 1".into())).unwrap();
        mgr.create_session(&ws.id, Some("Seed 2".into())).unwrap();
    }

    // Reopen with lazy spawn + max_active_threads=2 + panic auto-recovery.
    let panic_next = Arc::new(AtomicBool::new(false));
    let panic_flag = Arc::clone(&panic_next);

    struct MaybePanicModel {
        panic_flag: Arc<AtomicBool>,
    }
    impl Model for MaybePanicModel {
        fn generate(
            &mut self,
            _messages: &[Message],
            _tools: &[ToolSpec],
        ) -> Result<ModelOutput, String> {
            if self.panic_flag.swap(false, Ordering::SeqCst) {
                panic!("boom for auto-recovery");
            }
            Ok(ModelOutput::text("ok-recovered"))
        }
    }

    let (ev_tx, ev_rx) = mpsc::channel();
    let cfg = ThreadManagerConfig {
        max_active_threads: Some(2),
        max_restarts: 2,
        ..ThreadManagerConfig::default()
    };
    let factory = Box::new(move |ws: &Workspace| {
        let mut tools = ToolRegistry::new();
        register_workspace_tools(&mut tools, ws.clone());
        Agent::new(
            MaybePanicModel {
                panic_flag: Arc::clone(&panic_flag),
            },
            tools,
            AgentConfig::default(),
        )
    });

    let mut mgr = SessionManager::with_thread_config(factory, ev_tx, cfg);
    let ws = mgr.open_workspace(&dir).unwrap();
    assert_eq!(mgr.snapshot().sessions.len(), 2);
    // Lazy spawn: 0 OS threads running until a session is attached/dispatched!
    assert_eq!(mgr.list_threads().len(), 0);

    // Attach to sess-1 -> wakes sess-1 ONLY.
    mgr.acquire_lock("sess-1", "tab-a").unwrap();
    assert_eq!(mgr.list_threads().len(), 1);
    assert!(matches!(
        ev_rx.recv().unwrap(),
        (sid, athena::Event::SessionReady { .. }) if sid == "sess-1"
    ));

    // Attach to sess-2 (unlocked then released) and create sess-3 -> LRU evicts unlocked sess-2,
    // preserving locked sess-1 within max_active_threads=2!
    mgr.acquire_lock("sess-2", "tab-b").unwrap();
    let _ = ev_rx.recv().unwrap();
    assert!(mgr.release_lock("sess-2", "tab-b"));
    assert_eq!(mgr.list_threads().len(), 2);

    let s3 = mgr.create_session(&ws.id, Some("Seed 3".into())).unwrap();
    let _ = ev_rx.recv().unwrap();
    assert_eq!(mgr.list_threads().len(), 2);
    assert!(mgr.thread_snapshot("sess-1").is_some());
    assert!(mgr.thread_snapshot(&s3.id).is_some());
    assert!(mgr.thread_snapshot("sess-2").is_none());

    // Cannot park locked sess-1, CAN park unlocked s3.
    assert!(matches!(
        mgr.park_session("sess-1"),
        Err(SessionError::Locked { .. })
    ));
    assert!(mgr.park_session(&s3.id).unwrap());

    // Trigger panic on sess-1 -> verify auto-recovery on next dispatch!
    panic_next.store(true, Ordering::SeqCst);
    mgr.dispatch(
        "sess-1",
        "tab-a",
        Op::Prompt {
            id: "op_boom".into(),
            input: "crash".into(),
        },
    )
    .unwrap();
    while let Ok((_, ev)) = ev_rx.recv() {
        if let athena::Event::Error { message, .. } = ev
            && message.contains("boom for auto-recovery")
        {
            break;
        }
    }
    while mgr.thread_snapshot("sess-1").is_some_and(|t| t.alive) {
        std::thread::sleep(std::time::Duration::from_millis(5));
    }

    // Next dispatch automatically revives sess-1 from disk and completes normally!
    mgr.dispatch(
        "sess-1",
        "tab-a",
        Op::Prompt {
            id: "op_heal".into(),
            input: "hello".into(),
        },
    )
    .unwrap();
    let mut healed = false;
    while let Ok((_, ev)) = ev_rx.recv() {
        if let athena::Event::TurnCompleted { op_id, reply, .. } = ev
            && op_id == "op_heal"
            && reply == "ok-recovered"
        {
            healed = true;
            break;
        }
    }
    assert!(healed);
    assert_eq!(mgr.thread_snapshot("sess-1").unwrap().restart_count, 1);

    drop(mgr);
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn multi_workspace_colliding_sess1_both_restore_and_unowned_interrupt_does_not_lock() {
    struct NoopModel;
    impl Model for NoopModel {
        fn generate(
            &mut self,
            _messages: &[Message],
            _tools: &[ToolSpec],
        ) -> Result<ModelOutput, String> {
            Ok(ModelOutput::text("ok"))
        }
    }
    let make_factory = || -> athena::AgentFactory<NoopModel> {
        Box::new(|ws: &Workspace| {
            let mut tools = ToolRegistry::new();
            register_workspace_tools(&mut tools, ws.clone());
            Agent::new(NoopModel, tools, AgentConfig::default())
        })
    };

    let ws_a = temp_dir("athena_multi_a");
    let ws_b = temp_dir("athena_multi_b");

    // Seed independent persisted `sess-1` inside both workspaces.
    {
        let (tx, _rx) = mpsc::channel();
        let mut mgr_a = SessionManager::new(make_factory(), tx);
        let a = mgr_a.open_workspace(&ws_a).unwrap();
        let sa = mgr_a
            .create_session(&a.id, Some("Alpha Main".into()))
            .unwrap();
        assert_eq!(sa.id, "sess-1");
    }
    {
        let (tx, _rx) = mpsc::channel();
        let mut mgr_b = SessionManager::new(make_factory(), tx);
        let b = mgr_b.open_workspace(&ws_b).unwrap();
        let sb = mgr_b
            .create_session(&b.id, Some("Beta Main".into()))
            .unwrap();
        assert_eq!(sb.id, "sess-1");
    }

    // Open both workspaces in a single SessionManager: neither `sess-1` is hidden!
    let (tx, _rx) = mpsc::channel();
    let mut mgr = SessionManager::new(make_factory(), tx);
    let wa = mgr.open_workspace(&ws_a).unwrap();
    let wb = mgr.open_workspace(&ws_b).unwrap();

    let snap = mgr.snapshot();
    assert_eq!(snap.sessions.len(), 2);
    let s_a = snap
        .sessions
        .iter()
        .find(|s| s.workspace_id == wa.id)
        .unwrap();
    let s_b = snap
        .sessions
        .iter()
        .find(|s| s.workspace_id == wb.id)
        .unwrap();
    assert_eq!(s_a.id, "sess-1");
    assert_eq!(s_b.id, format!("{}:sess-1", wb.id));

    // Calling interrupt_session or resolve_approval on an UNLOCKED session must NOT acquire a lock or spawn a thread.
    assert!(matches!(
        mgr.interrupt_session(&s_b.id, "stranger"),
        Err(SessionError::Locked { .. })
    ));
    assert!(matches!(
        mgr.resolve_approval(
            &s_b.id,
            "stranger",
            "appr_1",
            athena::ApprovalDecision::Allow
        ),
        Err(SessionError::Locked { .. })
    ));
    assert!(mgr.session_info(&s_b.id).unwrap().locked_by.is_none());
    assert!(mgr.list_threads().is_empty());

    let _ = fs::remove_dir_all(&ws_a);
    let _ = fs::remove_dir_all(&ws_b);
}
