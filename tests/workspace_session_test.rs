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
    assert_eq!(tools.specs().len(), 3);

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
