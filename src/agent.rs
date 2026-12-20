use std::sync::Arc;
use std::sync::atomic::AtomicBool;

use crate::agent_loop::{ApprovalGate, run_turn, run_turn_with_gate};
use crate::history::{ConversationHistory, HistoryEntry, SessionMeta, now_millis};
use crate::model::Model;
use crate::sandbox::{NetworkAccess, SandboxMode, SandboxPolicy, SharedSandboxPolicy};
use crate::skills::{SkillRegistry, SkillSpec};
use crate::tool::ToolRegistry;
use crate::types::{
    AgentConfig, AgentError, AgentEvent, Message, PermissionMode, ToolSpec, TurnOutcome,
};

/// Stateful personal agent holding conversation history, model backend, tools, skills, and sandbox policy.
pub struct Agent<M: Model> {
    model: M,
    tools: ToolRegistry,
    config: AgentConfig,
    history: ConversationHistory,
    meta: Option<SessionMeta>,
    skills: Option<SkillRegistry>,
    active_skills: Vec<String>,
    sandbox_policy: SharedSandboxPolicy,
    cancel_flag: Arc<AtomicBool>,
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
            skills: None,
            active_skills: Vec::new(),
            sandbox_policy: SandboxPolicy::default().shared(),
            cancel_flag: Arc::new(AtomicBool::new(false)),
        }
    }

    pub fn with_history(
        mut model: M,
        tools: ToolRegistry,
        mut config: AgentConfig,
        history: ConversationHistory,
        meta: Option<SessionMeta>,
    ) -> Self {
        let mut active_skills = Vec::new();
        let sandbox_policy = SandboxPolicy::default().shared();
        if let Some(m) = &meta {
            config.permission_mode = m.permission_mode;
            active_skills = m.active_skills.clone();
            if let Ok(mut guard) = sandbox_policy.lock() {
                guard.mode = m.sandbox_mode;
                guard.network = m.network_access;
            }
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
            skills: None,
            active_skills,
            sandbox_policy,
            cancel_flag: Arc::new(AtomicBool::new(false)),
        }
    }

    pub fn with_skills(mut self, skills: SkillRegistry) -> Self {
        self.skills = Some(skills);
        self
    }

    pub fn with_sandbox_policy(mut self, sandbox_policy: SharedSandboxPolicy) -> Self {
        if let Some(m) = &self.meta
            && let Ok(mut guard) = sandbox_policy.lock()
        {
            guard.mode = m.sandbox_mode;
            guard.network = m.network_access;
        }
        self.sandbox_policy = sandbox_policy;
        self
    }

    pub fn with_cancel_signal(mut self, cancel_flag: Arc<AtomicBool>) -> Self {
        self.cancel_flag = cancel_flag;
        self
    }

    pub fn skills_registry(&self) -> Option<&SkillRegistry> {
        self.skills.as_ref()
    }

    pub fn sandbox_policy_shared(&self) -> SharedSandboxPolicy {
        Arc::clone(&self.sandbox_policy)
    }

    pub fn cancel_signal(&self) -> Arc<AtomicBool> {
        Arc::clone(&self.cancel_flag)
    }

    pub fn sandbox_settings(&self) -> (SandboxMode, NetworkAccess) {
        self.sandbox_policy
            .lock()
            .map(|g| (g.mode, g.network))
            .unwrap_or_default()
    }

    pub fn set_sandbox(
        &mut self,
        mode: Option<SandboxMode>,
        network: Option<NetworkAccess>,
    ) -> (SandboxMode, NetworkAccess) {
        let (prev_mode, prev_net, next_mode, next_net) = {
            let Ok(mut guard) = self.sandbox_policy.lock() else {
                return self.sandbox_settings();
            };
            let pm = guard.mode;
            let pn = guard.network;
            if let Some(m) = mode {
                guard.mode = m;
            }
            if let Some(n) = network {
                guard.network = n;
            }
            (pm, pn, guard.mode, guard.network)
        };

        if prev_mode != next_mode || prev_net != next_net {
            let (provider, model) = self.model_label();
            let _ = self
                .history
                .record_sandbox_change(next_mode, next_net, &provider, &model);
            if let Some(meta) = &mut self.meta {
                meta.sandbox_mode = next_mode;
                meta.network_access = next_net;
            }
            self.touch_meta();
        }
        (next_mode, next_net)
    }

    pub fn list_skills(&self) -> Vec<SkillSpec> {
        self.skills
            .as_ref()
            .map(SkillRegistry::specs)
            .unwrap_or_default()
    }

    pub fn active_skills(&self) -> &[String] {
        &self.active_skills
    }

    pub fn activate_skill(&mut self, name: &str) -> Result<SkillSpec, String> {
        let Some(registry) = &self.skills else {
            return Err("skills are not enabled for this agent".to_string());
        };
        let doc = registry
            .find(name)
            .ok_or_else(|| format!("unknown skill '{}'", name.trim()))?;
        if !self
            .active_skills
            .iter()
            .any(|s| s.eq_ignore_ascii_case(&doc.spec.name))
        {
            self.active_skills.push(doc.spec.name.clone());
            let (provider, model) = self.model_label();
            let _ = self
                .history
                .record_skill_change(&doc.spec.name, true, &provider, &model);
            if let Some(meta) = &mut self.meta {
                meta.active_skills = self.active_skills.clone();
            }
            self.touch_meta();
        }
        Ok(doc.spec)
    }

    pub fn deactivate_skill(&mut self, name: &str) -> bool {
        let target = name.trim();
        let before = self.active_skills.len();
        if target == "*" || target.eq_ignore_ascii_case("all") {
            self.active_skills.clear();
        } else {
            self.active_skills
                .retain(|s| !s.eq_ignore_ascii_case(target));
        }
        let changed = self.active_skills.len() != before;
        if changed {
            let (provider, model) = self.model_label();
            let _ = self
                .history
                .record_skill_change(target, false, &provider, &model);
            if let Some(meta) = &mut self.meta {
                meta.active_skills = self.active_skills.clone();
            }
            self.touch_meta();
        }
        changed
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
        let (provider, model, mut turn_ctx) = self.prepare_turn_context();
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
        let (provider, model, mut turn_ctx) = self.prepare_turn_context();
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

    fn prepare_turn_context(&self) -> (String, String, Vec<Message>) {
        let (provider, model) = self.model_label();
        let skill_section = self
            .skills
            .as_ref()
            .and_then(|reg| reg.render_system_section(&self.active_skills));
        let ctx =
            self.history
                .project_for_model_with_skills(&provider, &model, skill_section.as_deref());
        (provider, model, ctx)
    }

    fn commit_turn(&mut self, produced: &[Message], succeeded: bool, provider: &str, model: &str) {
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
