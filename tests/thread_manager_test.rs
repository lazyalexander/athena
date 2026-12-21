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

#[test]
fn epoch_interrupt_cancels_queued_prompts_and_resets_cleanly_for_next_turn() {
    let (ev_tx, ev_rx) = mpsc::channel();
    let mut tm = ThreadManager::new(ev_tx);

    let agent = Agent::new(
        ModeModel {
            behavior: Behavior::Slow(Duration::from_millis(60)),
        },
        ToolRegistry::new(),
        AgentConfig::default(),
    );
    tm.spawn_session_worker("s-ep", "athena-s-ep", AgentSession::new("s-ep", agent))
        .unwrap();
    assert!(matches!(
        ev_rx.recv().unwrap(),
        (_, Event::SessionReady { .. })
    ));

    // Enqueue two prompts back-to-back, then interrupt before op_queued runs.
    tm.send_op(
        "s-ep",
        Op::Prompt {
            id: "op_1".into(),
            input: "first".into(),
        },
    )
    .unwrap();
    tm.send_op(
        "s-ep",
        Op::Prompt {
            id: "op_queued".into(),
            input: "second".into(),
        },
    )
    .unwrap();

    while let Ok((_, ev)) = ev_rx.recv() {
        if matches!(ev, Event::TurnStarted { .. }) {
            break;
        }
    }
    tm.interrupt("s-ep").unwrap();

    let mut interrupted_ids = Vec::new();
    while interrupted_ids.len() < 2 {
        if let (
            _,
            Event::Error {
                op_id: Some(id),
                code: ErrorCode::Interrupted,
                ..
            },
        ) = ev_rx.recv().unwrap()
        {
            interrupted_ids.push(id);
        }
    }
    assert_eq!(interrupted_ids, vec!["op_1", "op_queued"]);

    // A brand-new prompt sent AFTER interrupt executes normally without stale cancel_flag!
    tm.send_op(
        "s-ep",
        Op::Prompt {
            id: "op_3".into(),
            input: "third".into(),
        },
    )
    .unwrap();

    let mut op3_completed = false;
    while let Ok((_, ev)) = ev_rx.recv() {
        if matches!(ev, Event::TurnCompleted { op_id, .. } if op_id == "op_3") {
            op3_completed = true;
            break;
        }
    }
    assert!(op3_completed);
}

#[test]
fn thread_manager_runs_background_tasks_and_enforces_concurrency_cap() {
    use athena::{ThreadKind, ThreadManagerConfig};
    use std::sync::Arc;
    use std::sync::atomic::{AtomicUsize, Ordering};

    struct PeakTrackingModel {
        active: Arc<AtomicUsize>,
        peak: Arc<AtomicUsize>,
    }

    impl Model for PeakTrackingModel {
        fn generate(
            &mut self,
            _messages: &[Message],
            _tools: &[ToolSpec],
        ) -> Result<ModelOutput, String> {
            let cur = self.active.fetch_add(1, Ordering::SeqCst) + 1;
            self.peak.fetch_max(cur, Ordering::SeqCst);
            thread::sleep(Duration::from_millis(40));
            self.active.fetch_sub(1, Ordering::SeqCst);
            Ok(ModelOutput::text("ok"))
        }
    }

    let (ev_tx, ev_rx) = mpsc::channel();
    let config = ThreadManagerConfig {
        max_concurrent_turns: Some(1),
        ..ThreadManagerConfig::default()
    };
    let mut tm = ThreadManager::with_config(ev_tx, config);

    // 1. Background task runs and reports kind=BackgroundTask + Event.
    tm.spawn_task("bg-1", "athena-bg-1", |ctx| {
        ctx.set_step("bg", 1);
        ctx.emit(Event::TurnCompleted {
            op_id: "bg".into(),
            reply: "bg done".into(),
            steps: 1,
            stop_reason: athena::StopReason::FinalAnswer,
        });
    })
    .unwrap();

    assert!(matches!(
        ev_rx.recv().unwrap(),
        (id, Event::TurnCompleted { reply, .. }) if id == "bg-1" && reply == "bg done"
    ));
    assert_eq!(
        tm.snapshot("bg-1").unwrap().kind,
        ThreadKind::BackgroundTask
    );

    // 2. Concurrent turns across 2 sessions serialize when max_concurrent_turns == 1.
    let active = Arc::new(AtomicUsize::new(0));
    let peak = Arc::new(AtomicUsize::new(0));
    for sid in ["s-cap-1", "s-cap-2"] {
        let agent = Agent::new(
            PeakTrackingModel {
                active: Arc::clone(&active),
                peak: Arc::clone(&peak),
            },
            ToolRegistry::new(),
            AgentConfig::default(),
        );
        tm.spawn_session_worker(sid, sid, AgentSession::new(sid, agent))
            .unwrap();
        assert!(matches!(
            ev_rx.recv().unwrap(),
            (_, Event::SessionReady { .. })
        ));
    }

    tm.send_op(
        "s-cap-1",
        Op::Prompt {
            id: "c1".into(),
            input: "go".into(),
        },
    )
    .unwrap();
    tm.send_op(
        "s-cap-2",
        Op::Prompt {
            id: "c2".into(),
            input: "go".into(),
        },
    )
    .unwrap();

    let mut done = 0;
    while done < 2 {
        if matches!(ev_rx.recv().unwrap(), (_, Event::TurnCompleted { .. })) {
            done += 1;
        }
    }
    assert_eq!(peak.load(Ordering::SeqCst), 1);
}

#[test]
fn stop_thread_no_pending_underflow_draining_blocks_duplicate_and_cancelled_gate_exits() {
    use std::sync::Arc;
    use std::sync::atomic::AtomicBool;

    use athena::protocol::OutOfBandApprovalGate;
    use athena::{ApprovalDecision, ApprovalGate, ThreadManagerConfig, new_pending_approvals};

    struct FastEchoModel;
    impl Model for FastEchoModel {
        fn generate(
            &mut self,
            _messages: &[Message],
            _tools: &[ToolSpec],
        ) -> Result<ModelOutput, String> {
            Ok(ModelOutput::text("ok"))
        }
    }

    // 1. OutOfBandApprovalGate cancelled before prepare/request must not deadlock.
    let pending = new_pending_approvals();
    let cancel = Arc::new(AtomicBool::new(true));
    let mut gate = OutOfBandApprovalGate::new(pending, cancel);
    gate.prepare("appr_cancelled");
    let dec = gate.request(
        1,
        "appr_cancelled",
        &athena::ToolCall {
            id: "c1".into(),
            name: "write_file".into(),
            args: "{}".into(),
        },
        "test",
    );
    assert_eq!(dec, ApprovalDecision::Deny);

    // 2. Stopping an idle thread must not underflow `pending_ops` to `usize::MAX`.
    let (ev_tx, ev_rx) = mpsc::channel();
    let mut tm = ThreadManager::with_config(
        ev_tx,
        ThreadManagerConfig {
            stop_wait_timeout: Duration::from_millis(20),
            ..ThreadManagerConfig::default()
        },
    );
    let agent = Agent::new(FastEchoModel, ToolRegistry::new(), AgentConfig::default());
    tm.spawn_session_worker("s-idle", "s-idle", AgentSession::new("s-idle", agent))
        .unwrap();
    let _ = ev_rx.recv();
    tm.stop_thread("s-idle").unwrap();
    let snap = tm.snapshot("s-idle").unwrap();
    assert_eq!(snap.pending_ops, 0);

    // 3. Draining slow worker prevents spawning a duplicate concurrent worker for same session ID.
    struct SlowStopModel;
    impl Model for SlowStopModel {
        fn generate(
            &mut self,
            _messages: &[Message],
            _tools: &[ToolSpec],
        ) -> Result<ModelOutput, String> {
            thread::sleep(Duration::from_millis(160));
            Ok(ModelOutput::text("slow done"))
        }
    }

    let slow_agent = Agent::new(SlowStopModel, ToolRegistry::new(), AgentConfig::default());
    tm.spawn_session_worker(
        "s-drain",
        "s-drain",
        AgentSession::new("s-drain", slow_agent),
    )
    .unwrap();
    let _ = ev_rx.recv();
    tm.send_op(
        "s-drain",
        Op::Prompt {
            id: "p_slow".into(),
            input: "wait".into(),
        },
    )
    .unwrap();
    thread::sleep(Duration::from_millis(20));

    tm.remove_thread("s-drain");
    let dup_agent = Agent::new(FastEchoModel, ToolRegistry::new(), AgentConfig::default());
    let dup_err = tm
        .spawn_session_worker(
            "s-drain",
            "s-drain",
            AgentSession::new("s-drain", dup_agent),
        )
        .unwrap_err();
    assert!(dup_err.contains("still shutting down"), "got: {dup_err}");

    // Once the slow worker finishes, respawning succeeds cleanly.
    thread::sleep(Duration::from_millis(200));
    let fresh_agent = Agent::new(FastEchoModel, ToolRegistry::new(), AgentConfig::default());
    tm.spawn_session_worker(
        "s-drain",
        "s-drain",
        AgentSession::new("s-drain", fresh_agent),
    )
    .unwrap();
}
