use std::collections::VecDeque;
use std::sync::mpsc;
use std::thread;

use athena::wire::{event_to_json, event_type, format_sse};
use athena::{
    Agent, AgentConfig, AgentSession, ErrorCode, Event, FnTool, Message, Model, ModelOutput, Op,
    SessionStatus, StopReason, ToolCall, ToolRegistry, ToolSpec, run_channel_session,
};

struct ScriptedModel {
    responses: VecDeque<Result<ModelOutput, String>>,
}

impl ScriptedModel {
    fn new(responses: Vec<Result<ModelOutput, String>>) -> Self {
        Self {
            responses: responses.into(),
        }
    }
}

impl Model for ScriptedModel {
    fn generate(
        &mut self,
        _messages: &[Message],
        _tools: &[ToolSpec],
    ) -> Result<ModelOutput, String> {
        self.responses
            .pop_front()
            .unwrap_or_else(|| Err("no scripted response left".to_string()))
    }
}

#[test]
fn session_maps_prompt_tools_and_control_ops_to_events() {
    let model = ScriptedModel::new(vec![
        Ok(ModelOutput::with_tools(
            "",
            vec![ToolCall {
                id: "tc_1".into(),
                name: "echo".into(),
                args: "hi".into(),
            }],
        )),
        Ok(ModelOutput::text("done: hi")),
    ]);

    let mut tools = ToolRegistry::new();
    tools.register(FnTool::new("echo", "echoes input", |a| Ok(a.to_string())));

    let agent = Agent::new(model, tools, AgentConfig::default());
    let mut session = AgentSession::new("s-1", agent);
    let mut events = Vec::new();

    session.start(&mut events);
    assert!(matches!(
        &events[0],
        Event::SessionReady { session_id, tools, .. } if session_id == "s-1" && tools.len() == 1
    ));

    events.clear();
    let status = session.handle(
        Op::Prompt {
            id: "op_1".into(),
            input: "say hi".into(),
        },
        &mut events,
    );
    assert_eq!(status, SessionStatus::Active);

    let names: Vec<&str> = events.iter().map(event_type).collect();
    assert_eq!(
        names,
        vec![
            "turn_started",
            "step_started",
            "model_output",
            "tool_started",
            "tool_finished",
            "step_started",
            "model_output",
            "turn_completed",
        ]
    );
    assert!(matches!(
        events.last(),
        Some(Event::TurnCompleted {
            op_id,
            reply,
            steps: 2,
            stop_reason: StopReason::FinalAnswer
        }) if op_id == "op_1" && reply == "done: hi"
    ));

    events.clear();
    session.handle(Op::GetHistory { id: "op_2".into() }, &mut events);
    assert!(matches!(
        &events[0],
        Event::HistorySnapshot { op_id, messages, entries }
            if op_id == "op_2" && messages.len() == 5 && entries.len() == 4
    ));

    events.clear();
    session.handle(Op::Reset { id: "op_3".into() }, &mut events);
    assert_eq!(
        events,
        vec![Event::SessionReset {
            op_id: "op_3".into()
        }]
    );

    events.clear();
    let status = session.handle(Op::Shutdown { id: "op_4".into() }, &mut events);
    assert_eq!(status, SessionStatus::Shutdown);
    assert_eq!(
        events,
        vec![Event::ShutdownAck {
            op_id: "op_4".into()
        }]
    );
}

#[test]
fn channel_session_decouples_worker_loop_from_frontend() {
    let model = ScriptedModel::new(vec![Ok(ModelOutput::text("pong"))]);
    let agent = Agent::new(model, ToolRegistry::new(), AgentConfig::default());
    let session = AgentSession::new("web-1", agent);

    let (op_tx, op_rx) = mpsc::channel();
    let (ev_tx, ev_rx) = mpsc::channel();

    let handle = thread::spawn(move || run_channel_session(session, op_rx, ev_tx));

    assert!(matches!(ev_rx.recv(), Ok(Event::SessionReady { .. })));

    op_tx
        .send(Op::Prompt {
            id: "req_1".into(),
            input: "ping".into(),
        })
        .unwrap();

    let mut received = Vec::new();
    while let Ok(ev) = ev_rx.recv() {
        let done = matches!(ev, Event::TurnCompleted { .. });
        received.push(ev);
        if done {
            break;
        }
    }
    assert!(matches!(
        received.last(),
        Some(Event::TurnCompleted { op_id, reply, .. }) if op_id == "req_1" && reply == "pong"
    ));

    op_tx.send(Op::Shutdown { id: "req_2".into() }).unwrap();
    assert!(matches!(
        ev_rx.recv(),
        Ok(Event::ShutdownAck { op_id }) if op_id == "req_2"
    ));
    handle.join().unwrap();
}

#[test]
fn emits_protocol_error_and_escapes_wire_json_and_sse() {
    let model = ScriptedModel::new(vec![Err("bad \"quote\"\nline2\\slash".into())]);
    let agent = Agent::new(model, ToolRegistry::new(), AgentConfig::default());
    let mut session = AgentSession::new("s-err", agent);
    let mut events = Vec::new();

    session.handle(
        Op::Prompt {
            id: "op_e1".into(),
            input: "   ".into(),
        },
        &mut events,
    );
    assert!(matches!(
        &events[0],
        Event::Error {
            op_id: Some(id),
            code: ErrorCode::EmptyInput,
            ..
        } if id == "op_e1"
    ));

    events.clear();
    session.handle(
        Op::Prompt {
            id: "op_e2".into(),
            input: "trigger".into(),
        },
        &mut events,
    );

    let json = event_to_json(events.last().unwrap());
    assert!(json.contains("\"type\":\"error\""));
    assert!(json.contains("\"code\":\"model_failure\""));
    assert!(json.contains("bad \\\"quote\\\"\\nline2\\\\slash"));

    let sse = format_sse(events.last().unwrap());
    assert!(sse.starts_with("event: error\ndata: {"));
    assert!(sse.ends_with("\n\n"));
}
