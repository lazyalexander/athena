use crate::model::Model;
use crate::tool::ToolRegistry;
use crate::types::{AgentConfig, AgentError, AgentEvent, Message, StopReason, TurnOutcome};

/// Runs a single user turn through the model <-> tool ReAct loop.
pub fn run_turn<M, F>(
    model: &mut M,
    tools: &ToolRegistry,
    config: &AgentConfig,
    history: &mut Vec<Message>,
    input: &str,
    mut on_event: F,
) -> Result<TurnOutcome, AgentError>
where
    M: Model + ?Sized,
    F: FnMut(AgentEvent),
{
    if config.max_steps == 0 {
        return Err(AgentError::InvalidConfig(
            "max_steps must be greater than 0".to_string(),
        ));
    }
    if input.trim().is_empty() {
        return Err(AgentError::EmptyInput);
    }

    history.push(Message::user(input));
    on_event(AgentEvent::TurnStart);

    let tool_specs = tools.specs();

    for step in 1..=config.max_steps {
        on_event(AgentEvent::StepStart { step });

        let output = model
            .generate(history, &tool_specs)
            .map_err(AgentError::ModelFailure)?;

        on_event(AgentEvent::ModelResponse {
            step,
            text: output.text.clone(),
            tool_call_count: output.tool_calls.len(),
        });

        history.push(Message::assistant(
            output.text.clone(),
            output.tool_calls.clone(),
        ));

        if output.tool_calls.is_empty() {
            on_event(AgentEvent::TurnEnd {
                steps: step,
                stop_reason: StopReason::FinalAnswer,
            });
            return Ok(TurnOutcome {
                reply: output.text,
                steps: step,
                stop_reason: StopReason::FinalAnswer,
            });
        }

        for call in &output.tool_calls {
            on_event(AgentEvent::ToolStart {
                step,
                call: call.clone(),
            });

            let result = tools.execute(call);

            on_event(AgentEvent::ToolEnd {
                step,
                result: result.clone(),
            });

            history.push(Message::tool_result(&result));
        }
    }

    on_event(AgentEvent::TurnEnd {
        steps: config.max_steps,
        stop_reason: StopReason::MaxStepsReached,
    });

    Ok(TurnOutcome {
        reply: String::new(),
        steps: config.max_steps,
        stop_reason: StopReason::MaxStepsReached,
    })
}
