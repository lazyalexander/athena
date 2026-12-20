use std::sync::mpsc;
use std::thread;
use std::time::{Duration, Instant};

use athena::{
    Agent, AgentConfig, AgentSession, ErrorCode, Event, FnTool, Message, Model, ModelOutput, Op,
    PermissionMode, ThreadManager, ThreadState, ToolCall, ToolRegistry, ToolSpec,
};

struct ModeModel {
    behavior: Behavior,
}

enum Behavior {
    Immediate(String),
    NeedTool(String),
    Panic(&'static str),
    Slow(Duration),
}

impl Model for ModeModel {
    fn generate(
        &mut self,
        messages: &[Message],
        _tools: &[ToolSpec],
    ) -> Result<ModelOutput, String> {
        match &self.behavior {
            Behavior::Immediate(reply) => Ok(ModelOutput::text(reply.clone())),
            Behavior::NeedTool(tool_name) => {
                if messages
                    .last()
                    .is_some_and(|m| m.role == athena::Role::Tool)
                {
                    Ok(ModelOutput::text("tool done"))
                } else {
                    Ok(ModelOutput::with_tools(
                        "",
                        vec![ToolCall {
                            id: "c1".into(),
                            name: tool_name.clone(),
                            args: "x".into(),
                        }],
                    ))
                }
            }
            Behavior::Panic(msg) => panic!("{msg}"),
            Behavior::Slow(dur) => {
                thread::sleep(*dur);
                Ok(ModelOutput::text("slow reply"))
            }
        }
    }
}

#[test]
fn thread_manager_tracks_states_turns_and_clean_stop() {
    let (ev_tx, ev_rx) = mpsc::channel();
    let mut tm = ThreadManager::new(ev_tx);

    let agent = Agent::new(
        ModeModel {
            behavior: Behavior::Immediate("ok".into()),
        },
        ToolRegistry::new(),
        AgentConfig::default(),
    );
    let session = AgentSession::new("s-1", agent);
    tm.spawn_session_worker("s-1", "athena-s-1", session)
        .unwrap();

    assert!(matches!(
        ev_rx.recv().unwrap(),
        (_, Event::SessionReady { .. })
    ));

    let snap = tm.snapshot("s-1").unwrap();
    assert_eq!(snap.state, ThreadState::Idle);
    assert_eq!(snap.completed_turns, 0);
    assert_eq!(snap.restart_count, 0);

    tm.send_op(
        "s-1",
        Op::Prompt {
            id: "op1".into(),
            input: "hi".into(),
        },
    )
    .unwrap();

    while let Ok((_, ev)) = ev_rx.recv() {
        if matches!(ev, Event::TurnCompleted { .. }) {
            break;
        }
    }

    let snap_after = tm.snapshot("s-1").unwrap();
    assert_eq!(snap_after.state, ThreadState::Idle);
    assert_eq!(snap_after.completed_turns, 1);

    tm.stop_thread("s-1").unwrap();
    assert_eq!(tm.snapshot("s-1").unwrap().state, ThreadState::Stopped);
    assert!(!tm.is_alive("s-1"));
}

#[test]
fn thread_manager_isolates_worker_panic_and_allows_restart() {
    let (ev_tx, ev_rx) = mpsc::channel();
    let mut tm = ThreadManager::new(ev_tx);

    let panicked_agent = Agent::new(
        ModeModel {
            behavior: Behavior::Panic("simulated panic"),
        },
        ToolRegistry::new(),
        AgentConfig::default(),
    );
    tm.spawn_session_worker(
        "s-panic",
        "athena-s-panic",
        AgentSession::new("s-panic", panicked_agent),
    )
    .unwrap();
    assert!(matches!(
        ev_rx.recv().unwrap(),
        (_, Event::SessionReady { .. })
    ));

    tm.send_op(
        "s-panic",
        Op::Prompt {
            id: "op_boom".into(),
            input: "trigger".into(),
        },
    )
    .unwrap();

    let mut saw_panic_error = false;
    while let Ok((_, ev)) = ev_rx.recv() {
        if let Event::Error { message, .. } = ev
            && message.contains("simulated panic")
        {
            saw_panic_error = true;
            break;
        }
    }
    assert!(saw_panic_error);

    // Wait briefly for post-catch_unwind state update.
    let deadline = Instant::now() + Duration::from_secs(1);
    while tm.is_alive("s-panic") && Instant::now() < deadline {
        thread::sleep(Duration::from_millis(5));
    }

    let snap = tm.snapshot("s-panic").unwrap();
    assert!(matches!(snap.state, ThreadState::Panicked { .. }));

    // Re-spawning under the same id increments `restart_count` and recovers cleanly.
    let healthy_agent = Agent::new(
        ModeModel {
            behavior: Behavior::Immediate("recovered".into()),
        },
        ToolRegistry::new(),
        AgentConfig::default(),
    );
    tm.spawn_session_worker(
        "s-panic",
        "athena-s-panic",
        AgentSession::new("s-panic", healthy_agent),
    )
    .unwrap();
    assert!(matches!(
        ev_rx.recv().unwrap(),
        (_, Event::SessionReady { .. })
    ));
    assert_eq!(tm.snapshot("s-panic").unwrap().restart_count, 1);
    assert!(tm.is_alive("s-panic"));
}

#[test]
fn thread_manager_interrupts_waiting_approval_and_reaps_slow_thread_non_blocking() {
    let (ev_tx, ev_rx) = mpsc::channel();
    let mut tm = ThreadManager::new(ev_tx);

    // 1. Interrupting a thread blocked in WaitingApproval unblocks immediately with Interrupted.
    let mut tools = ToolRegistry::new();
    tools.register(FnTool::sensitive(
        "write_demo",
        "write",
        |_| Ok("ok".into()),
    ));
    let agent = Agent::new(
        ModeModel {
            behavior: Behavior::NeedTool("write_demo".into()),
        },
        tools,
        AgentConfig {
            permission_mode: PermissionMode::Always,
            ..AgentConfig::default()
        },
    );
    tm.spawn_session_worker("s-int", "athena-s-int", AgentSession::new("s-int", agent))
        .unwrap();
    assert!(matches!(
        ev_rx.recv().unwrap(),
        (_, Event::SessionReady { .. })
    ));

    tm.send_op(
        "s-int",
        Op::Prompt {
            id: "op_wait".into(),
            input: "run".into(),
        },
    )
    .unwrap();

    while let Ok((_, ev)) = ev_rx.recv() {
        if matches!(ev, Event::ApprovalRequired { .. }) {
            break;
        }
    }
    assert!(matches!(
        tm.snapshot("s-int").unwrap().state,
        ThreadState::WaitingApproval { .. }
    ));

    tm.interrupt("s-int").unwrap();
    let mut got_interrupted = false;
    while let Ok((_, ev)) = ev_rx.recv() {
        if matches!(
            ev,
            Event::Error {
                code: ErrorCode::Interrupted,
                ..
            }
        ) {
            got_interrupted = true;
            break;
        }
    }
    assert!(got_interrupted);

    // 2. Removing a slow thread returns promptly (~50ms bound) instead of waiting 300ms.
    let slow_agent = Agent::new(
        ModeModel {
            behavior: Behavior::Slow(Duration::from_millis(300)),
        },
        ToolRegistry::new(),
        AgentConfig::default(),
    );
    tm.spawn_session_worker(
        "s-slow",
        "athena-s-slow",
        AgentSession::new("s-slow", slow_agent),
    )
    .unwrap();
    assert!(matches!(
        ev_rx.recv().unwrap(),
        (_, Event::SessionReady { .. })
    ));
    tm.send_op(
        "s-slow",
        Op::Prompt {
            id: "op_slow".into(),
            input: "sleep".into(),
        },
    )
    .unwrap();
    while let Ok((_, ev)) = ev_rx.recv() {
        if matches!(ev, Event::TurnStarted { .. }) {
            break;
        }
    }

    let start = Instant::now();
    assert!(tm.remove_thread("s-slow"));
    assert!(start.elapsed() < Duration::from_millis(180));
}
