use crate::agent_loop::run_turn;
use crate::model::Model;
use crate::tool::ToolRegistry;
use crate::types::{AgentConfig, AgentError, AgentEvent, Message, ToolSpec, TurnOutcome};

/// Stateful personal agent holding conversation history, model backend, and tools.
pub struct Agent<M: Model> {
    model: M,
    tools: ToolRegistry,
    config: AgentConfig,
    history: Vec<Message>,
}

impl<M: Model> Agent<M> {
    pub fn new(model: M, tools: ToolRegistry, config: AgentConfig) -> Self {
        let mut history = Vec::new();
        if !config.system_prompt.trim().is_empty() {
            history.push(Message::system(&config.system_prompt));
        }
        Self {
            model,
            tools,
            config,
            history,
        }
    }

    pub fn prompt(&mut self, input: &str) -> Result<TurnOutcome, AgentError> {
        self.prompt_with_events(input, |_| {})
    }

    pub fn prompt_with_events<F>(
        &mut self,
        input: &str,
        on_event: F,
    ) -> Result<TurnOutcome, AgentError>
    where
        F: FnMut(AgentEvent),
    {
        run_turn(
            &mut self.model,
            &self.tools,
            &self.config,
            &mut self.history,
            input,
            on_event,
        )
    }

    pub fn reset(&mut self) {
        self.history.clear();
        if !self.config.system_prompt.trim().is_empty() {
            self.history
                .push(Message::system(&self.config.system_prompt));
        }
    }

    pub fn history(&self) -> &[Message] {
        &self.history
    }

    pub fn tool_specs(&self) -> Vec<ToolSpec> {
        self.tools.specs()
    }
}
