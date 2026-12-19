use std::collections::VecDeque;

use athena::{
    Agent, AgentConfig, AgentError, AgentEvent, FnTool, Message, Model, ModelOutput, Role,
    StopReason, ToolCall, ToolRegistry, ToolSpec,
};

struct ScriptedModel {
    responses: VecDeque<Result<ModelOutput, String>>,
    seen_histories: Vec<Vec<Message>>,
}

impl ScriptedModel {
    fn new(responses: Vec<Result<ModelOutput, String>>) -> Self {
        Self {
            responses: responses.into(),
            seen_histories: Vec::new(),
        }
    }
}

impl Model for ScriptedModel {
    fn generate(
        &mut self,
        messages: &[Message],
        _tools: &[ToolSpec],
    ) -> Result<ModelOutput, String> {
        self.seen_histories.push(messages.to_vec());
        self.responses
            .pop_front()
            .unwrap_or_else(|| Err("no scripted response left".to_string()))
    }
}

#[test]
fn direct_final_answer_completes_in_one_step() {
    let model = ScriptedModel::new(vec![Ok(ModelOutput::text("hello from athena"))]);
    let mut agent = Agent::new(model, ToolRegistry::new(), AgentConfig::default());

    let outcome = agent.prompt("hi").expect("turn should succeed");

    assert_eq!(outcome.reply, "hello from athena");
    assert_eq!(outcome.steps, 1);
    assert_eq!(outcome.stop_reason, StopReason::FinalAnswer);
    assert_eq!(agent.history().len(), 3); // system + user + assistant
    assert_eq!(agent.history()[2].role, Role::Assistant);
}

#[test]
fn single_tool_call_feeds_observation_back_to_model() {
    let model = ScriptedModel::new(vec![
        Ok(ModelOutput::with_tools(
            "",
            vec![ToolCall {
                id: "c1".into(),
                name: "add".into(),
                args: "2,3".into(),
            }],
        )),
        Ok(ModelOutput::text("sum is 5")),
    ]);

    let mut tools = ToolRegistry::new();
    tools.register(FnTool::new(
        "add",
        "Adds two comma-separated integers",
        |args| {
            let parts: Vec<&str> = args.split(',').collect();
            if parts.len() != 2 {
                return Err("expected a,b".into());
            }
            let a: i64 = parts[0].trim().parse().map_err(|_| "bad int".to_string())?;
            let b: i64 = parts[1].trim().parse().map_err(|_| "bad int".to_string())?;
            Ok((a + b).to_string())
        },
    ));

    let mut agent = Agent::new(model, tools, AgentConfig::default());
    let mut events = Vec::new();
    let outcome = agent
        .prompt_with_events("2+3?", |e| events.push(e))
        .expect("turn should succeed");

    assert_eq!(outcome.reply, "sum is 5");
    assert_eq!(outcome.steps, 2);
    assert_eq!(outcome.stop_reason, StopReason::FinalAnswer);

    // Check tool message was appended before the second model call.
    let tool_msg = &agent.history()[3];
    assert_eq!(tool_msg.role, Role::Tool);
    assert_eq!(tool_msg.content, "5");
    assert_eq!(tool_msg.tool_call_id.as_deref(), Some("c1"));

    // Verify lifecycle event sequence.
    assert!(matches!(events.first(), Some(AgentEvent::TurnStart)));
    assert!(matches!(
        events.last(),
        Some(AgentEvent::TurnEnd {
            steps: 2,
            stop_reason: StopReason::FinalAnswer
        })
    ));
}

#[test]
fn unknown_or_failing_tool_becomes_error_observation_for_recovery() {
    let model = ScriptedModel::new(vec![
        Ok(ModelOutput::with_tools(
            "",
            vec![ToolCall {
                id: "c1".into(),
                name: "missing_tool".into(),
                args: "".into(),
            }],
        )),
        Ok(ModelOutput::text("recovered after error")),
    ]);

    let mut agent = Agent::new(model, ToolRegistry::new(), AgentConfig::default());
    let outcome = agent.prompt("do something").expect("should recover");

    assert_eq!(outcome.reply, "recovered after error");
    assert_eq!(outcome.steps, 2);
    assert_eq!(agent.history()[3].role, Role::Tool);
    assert!(agent.history()[3].content.contains("unknown tool"));
}

#[test]
fn stops_when_max_steps_reached() {
    let looping_call = ModelOutput::with_tools(
        "",
        vec![ToolCall {
            id: "loop".into(),
            name: "ping".into(),
            args: "".into(),
        }],
    );
    let model = ScriptedModel::new(vec![
        Ok(looping_call.clone()),
        Ok(looping_call.clone()),
        Ok(looping_call),
    ]);

    let mut tools = ToolRegistry::new();
    tools.register(FnTool::new("ping", "returns pong", |_| Ok("pong".into())));

    let config = AgentConfig {
        system_prompt: String::new(),
        max_steps: 2,
    };

    let mut agent = Agent::new(model, tools, config);
    let outcome = agent.prompt("loop").expect("should stop cleanly");

    assert_eq!(outcome.steps, 2);
    assert_eq!(outcome.stop_reason, StopReason::MaxStepsReached);
    assert!(outcome.reply.is_empty());
}

#[test]
fn rejects_empty_input_and_propagates_model_errors() {
    let model = ScriptedModel::new(vec![Err("network timeout".into())]);
    let mut agent = Agent::new(model, ToolRegistry::new(), AgentConfig::default());

    assert_eq!(agent.prompt("   "), Err(AgentError::EmptyInput));
    assert_eq!(
        agent.prompt("hello"),
        Err(AgentError::ModelFailure("network timeout".into()))
    );
}
