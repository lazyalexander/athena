use crate::agent_loop::{ApprovalGate, run_turn, run_turn_with_gate};
use crate::history::{ConversationHistory, HistoryEntry, SessionMeta, now_millis};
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
    history: ConversationHistory,
    meta: Option<SessionMeta>,
}

impl<M: Model> Agent<M> {
    pub fn new(model: M, tools: ToolRegistry, config: AgentConfig) -> Self {
        let history = ConversationHistory::in_memory("default", &config.system_prompt);
        Self {
            model,
            tools,
            config,
            history,
            meta: None,
        }
    }

    pub fn with_history(
        mut model: M,
        tools: ToolRegistry,
        mut config: AgentConfig,
        history: ConversationHistory,
        meta: Option<SessionMeta>,
    ) -> Self {
        if let Some(m) = &meta {
            config.permission_mode = m.permission_mode;
            if !m.provider.trim().is_empty() && m.provider != "custom" {
                let target_model = if m.model.trim().is_empty() {
                    None
                } else {
                    Some(m.model.as_str())
                };
                let _ = model.switch_model(&m.provider, target_model);
            }
        }
        Self {
            model,
            tools,
            config,
            history,
            meta,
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
        let (provider, model) = self.model_label();
        let mut turn_ctx = self.history.project_for_model(&provider, &model);
        let base_len = turn_ctx.len();
        let res = run_turn(
            &mut self.model,
            &self.tools,
            &self.config,
            &mut turn_ctx,
            input,
            on_event,
        );
        self.commit_turn(&turn_ctx[base_len..], res.is_ok(), &provider, &model);
        res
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
        let (provider, model) = self.model_label();
        let mut turn_ctx = self.history.project_for_model(&provider, &model);
        let base_len = turn_ctx.len();
        let res = run_turn_with_gate(
            &mut self.model,
            &self.tools,
            &self.config,
            &mut turn_ctx,
            input,
            on_event,
            gate,
        );
        self.commit_turn(&turn_ctx[base_len..], res.is_ok(), &provider, &model);
        res
    }

    fn commit_turn(&mut self, produced: &[Message], succeeded: bool, provider: &str, model: &str) {
        // If step 1 failed before any assistant/tool message was produced, avoid leaving an unpaired
        // user prompt in persisted history so switching models and retrying stays clean.
        if !succeeded && produced.len() <= 1 {
            return;
        }
        for msg in produced {
            let _ = self.history.append_message(msg.clone(), provider, model);
        }
        self.touch_meta();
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
        let (from_provider, from_model) = self.model_label();
        let (to_provider, to_model) = self.model.switch_model(provider, model)?;
        if from_provider != to_provider || from_model != to_model {
            let _ = self.history.record_model_switch(
                &from_provider,
                &from_model,
                &to_provider,
                &to_model,
            );
            if let Some(meta) = &mut self.meta {
                meta.provider = to_provider.clone();
                meta.model = to_model.clone();
            }
            self.touch_meta();
        }
        Ok((to_provider, to_model))
    }

    pub fn permission_mode(&self) -> PermissionMode {
        self.config.permission_mode
    }

    pub fn set_permission_mode(&mut self, mode: PermissionMode) {
        if self.config.permission_mode == mode {
            return;
        }
        self.config.permission_mode = mode;
        let (provider, model) = self.model_label();
        let _ = self
            .history
            .record_permission_change(mode, &provider, &model);
        if let Some(meta) = &mut self.meta {
            meta.permission_mode = mode;
        }
        self.touch_meta();
    }

    pub fn reset(&mut self) {
        let (provider, model) = self.model_label();
        let _ = self.history.record_reset(&provider, &model);
        self.touch_meta();
    }

    pub fn history(&self) -> &[Message] {
        self.history.active_messages()
    }

    pub fn active_entries(&self) -> &[HistoryEntry] {
        self.history.active_entries()
    }

    pub fn all_entries(&self) -> &[HistoryEntry] {
        self.history.entries()
    }

    pub fn tools(&self) -> &ToolRegistry {
        &self.tools
    }

    pub fn config(&self) -> &AgentConfig {
        &self.config
    }

    pub fn into_parts(self) -> (M, ToolRegistry, AgentConfig) {
        (self.model, self.tools, self.config)
    }

    pub fn tool_specs(&self) -> Vec<ToolSpec> {
        self.tools.specs()
    }

    fn touch_meta(&mut self) {
        if let Some(meta) = &mut self.meta {
            meta.updated_at_ms = now_millis();
            let _ = self.history.save_meta(meta);
        }
    }
}
