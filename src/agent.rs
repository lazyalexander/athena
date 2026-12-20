use crate::agent_loop::{ApprovalGate, run_turn, run_turn_with_gate};
use crate::model::Model;
use crate::tool::ToolRegistry;
use crate::types::{
    AgentConfig, AgentError, AgentEvent, Message, PermissionMode, ToolSpec, TurnOutcome,
};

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

    pub fn prompt_with_gate<F, G>(
        &mut self,
        input: &str,
        on_event: F,
        gate: &mut G,
    ) -> Result<TurnOutcome, AgentError>
    where
        F: FnMut(AgentEvent),
        G: ApprovalGate + ?Sized,
    {
        run_turn_with_gate(
            &mut self.model,
            &self.tools,
            &self.config,
            &mut self.history,
            input,
            on_event,
            gate,
        )
    }

    pub fn model_label(&self) -> (String, String) {
        self.model
            .model_label()
            .unwrap_or_else(|| ("custom".to_string(), "scripted".to_string()))
    }

    pub fn switch_model(
        &mut self,
        provider: &str,
        model: Option<&str>,
    ) -> Result<(String, String), String> {
        self.model.switch_model(provider, model)
    }

    pub fn permission_mode(&self) -> PermissionMode {
        self.config.permission_mode
    }

    pub fn set_permission_mode(&mut self, mode: PermissionMode) {
        self.config.permission_mode = mode;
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
