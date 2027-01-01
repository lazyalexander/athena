use std::collections::BTreeMap;
use std::sync::Arc;
use std::sync::atomic::AtomicBool;

use crate::agent_loop::{AllowAllGate, ApprovalGate, DiffPreviewFn, TurnWalItem, run_turn_full_with_plan};
use crate::checkpoint::{CheckpointSummary, SharedCheckpoints, UndoSummary};
use crate::compaction::{
    CompactionConfig, CompactionOutcome, CompactionRequest, estimate_tokens,
    is_context_overflow_error, partition_turns, run_compaction,
};
use crate::context::EnvironmentContext;
use crate::history::{ConversationHistory, HistoryEntry, ProjectionContext, SessionMeta, now_millis};
use crate::hooks::SharedHookRunner;
use crate::memory::MemorySnapshot;
use crate::model::Model;
use crate::permissions::{PermissionPolicy, SharedPermissionPolicy};
use crate::plan::{PlanItem, PlanState, SharedPlanState, apply_todo_command};
use crate::project_doc::ProjectDocBundle;
use crate::sandbox::{
    CommandOutputHub, NetworkAccess, SandboxMode, SandboxPolicy, SharedSandboxPolicy,
};
use crate::skills::{SkillRegistry, SkillScope, SkillSpec};
use crate::subagent::SubagentProgressHub;
use crate::tool::ToolRegistry;
use crate::types::{
    AgentConfig, AgentError, AgentEvent, Message, PermissionMode, TokenUsage, ToolCall, ToolSpec,
    TurnOutcome,
};
use crate::workspace::Workspace;

/// Optional labeled compactor backend override stored inside `Agent`.
pub type BoxedCompactor = (Option<(String, String)>, Box<dyn Model + Send>);

/// Stateful personal agent holding conversation history, model backend, tools, skills, and sandbox policy.
pub struct Agent<M: Model> {
    model: M,
    tools: ToolRegistry,
    config: AgentConfig,
    history: ConversationHistory,
    meta: Option<SessionMeta>,
    project_docs: Option<ProjectDocBundle>,
    env_context: Option<EnvironmentContext>,
    memory_snapshot: Option<MemorySnapshot>,
    skills: Option<SkillRegistry>,
    active_skills: Vec<String>,
    active_skill_scopes: BTreeMap<String, SkillScope>,
    sandbox_policy: SharedSandboxPolicy,
    permission_policy: SharedPermissionPolicy,
    workspace: Option<Workspace>,
    checkpoints: Option<SharedCheckpoints>,
    plan_state: SharedPlanState,
    subagent_progress: Option<SubagentProgressHub>,
    command_output: Option<CommandOutputHub>,
    hook_runner: Option<SharedHookRunner>,
    cancel_flag: Arc<AtomicBool>,
    compaction_config: CompactionConfig,
    compactor_override: Option<BoxedCompactor>,
    last_auto_compact_seq: u64,
    session_usage: TokenUsage,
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
            project_docs: None,
            env_context: None,
            memory_snapshot: None,
            skills: None,
            active_skills: Vec::new(),
            active_skill_scopes: BTreeMap::new(),
            sandbox_policy: SandboxPolicy::default().shared(),
            permission_policy: PermissionPolicy::default().shared(),
            workspace: None,
            checkpoints: None,
            plan_state: SharedPlanState::default(),
            subagent_progress: None,
            command_output: None,
            hook_runner: None,
            cancel_flag: Arc::new(AtomicBool::new(false)),
            compaction_config: CompactionConfig::default(),
            compactor_override: None,
            last_auto_compact_seq: 0,
            session_usage: TokenUsage::default(),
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
            if let Some(pm) = history.latest_plan_mode() {
                config.plan_mode = pm;
            }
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
        model.set_cache_key(history.session_id());
        let active_skill_scopes = history.active_skill_scopes();
        let initial_plan = history.latest_plan().unwrap_or_default();
        Self {
            model,
            tools,
            config,
            history,
            meta,
            project_docs: None,
            env_context: None,
            memory_snapshot: None,
            skills: None,
            active_skills,
            active_skill_scopes,
            sandbox_policy,
            permission_policy: PermissionPolicy::default().shared(),
            workspace: None,
            checkpoints: None,
            plan_state: Arc::new(std::sync::Mutex::new(initial_plan)),
            subagent_progress: None,
            command_output: None,
            hook_runner: None,
            cancel_flag: Arc::new(AtomicBool::new(false)),
            compaction_config: CompactionConfig::default(),
            compactor_override: None,
            last_auto_compact_seq: 0,
            session_usage: TokenUsage::default(),
        }
    }

    pub fn with_project_docs(mut self, docs: ProjectDocBundle) -> Self {
        self.project_docs = Some(docs);
        self
    }

    pub fn project_docs(&self) -> Option<&ProjectDocBundle> {
        self.project_docs.as_ref()
    }

    pub fn with_env_context(mut self, env_ctx: EnvironmentContext) -> Self {
        self.env_context = Some(env_ctx);
        self
    }

    pub fn env_context(&self) -> Option<&EnvironmentContext> {
        self.env_context.as_ref()
    }

    pub fn with_memory_snapshot(mut self, snap: MemorySnapshot) -> Self {
        self.memory_snapshot = Some(snap);
        self
    }

    pub fn memory_snapshot(&self) -> Option<&MemorySnapshot> {
        self.memory_snapshot.as_ref()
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

    pub fn with_permission_policy(mut self, policy: SharedPermissionPolicy) -> Self {
        self.permission_policy = policy;
        self
    }

    pub fn permission_policy_shared(&self) -> SharedPermissionPolicy {
        Arc::clone(&self.permission_policy)
    }

    pub fn with_workspace(mut self, workspace: Workspace) -> Self {
        self.workspace = Some(workspace);
        self
    }

    pub fn workspace(&self) -> Option<&Workspace> {
        self.workspace.as_ref()
    }

    pub fn with_checkpoints(mut self, checkpoints: SharedCheckpoints) -> Self {
        self.checkpoints = Some(checkpoints);
        self
    }

    pub fn with_plan_state(mut self, plan_state: SharedPlanState) -> Self {
        if let Some(restored) = self.history.latest_plan()
            && let Ok(mut guard) = plan_state.lock()
        {
            *guard = restored;
        }
        self.plan_state = plan_state;
        self
    }

    pub fn plan_state_shared(&self) -> SharedPlanState {
        Arc::clone(&self.plan_state)
    }

    pub fn plan_snapshot(&self) -> PlanState {
        self.plan_state
            .lock()
            .map(|g| g.clone())
            .unwrap_or_default()
    }

    pub fn set_plan(&mut self, explanation: Option<String>, items: Vec<PlanItem>) -> PlanState {
        let now = now_millis();
        let next = if let Ok(mut guard) = self.plan_state.lock() {
            guard.apply(explanation.clone(), items.clone(), now);
            guard.clone()
        } else {
            let mut s = PlanState::default();
            s.apply(explanation.clone(), items.clone(), now);
            s
        };
        let (provider, model) = self.model_label();
        let _ = self
            .history
            .record_plan_update(next.explanation.clone(), next.items.clone(), false, &provider, &model);
        self.touch_meta();
        next
    }

    pub fn apply_todo_command(&mut self, args: &str) -> Result<(String, bool, PlanState), String> {
        let now = now_millis();
        let (msg, mutated, snap) = {
            let mut guard = self
                .plan_state
                .lock()
                .map_err(|_| "plan state lock poisoned".to_string())?;
            let (msg, mutated) = apply_todo_command(&mut guard, args, now)?;
            (msg, mutated, guard.clone())
        };
        if mutated {
            let (provider, model) = self.model_label();
            let _ = self.history.record_plan_update(
                snap.explanation.clone(),
                snap.items.clone(),
                false,
                &provider,
                &model,
            );
            self.touch_meta();
        }
        Ok((msg, mutated, snap))
    }

    pub fn with_subagent_progress(mut self, hub: SubagentProgressHub) -> Self {
        self.subagent_progress = Some(hub);
        self
    }

    pub fn with_command_output(mut self, hub: CommandOutputHub) -> Self {
        self.command_output = Some(hub);
        self
    }

    pub fn with_hooks(mut self, runner: SharedHookRunner) -> Self {
        self.hook_runner = Some(runner);
        self
    }

    pub fn hooks(&self) -> Option<&SharedHookRunner> {
        self.hook_runner.as_ref()
    }

    pub fn checkpoints_shared(&self) -> Option<SharedCheckpoints> {
        self.checkpoints.clone()
    }

    pub fn undo_last_turn(&mut self) -> Result<UndoSummary, String> {
        let Some(cp) = &self.checkpoints else {
            return Err("checkpoints are not enabled for this agent".to_string());
        };
        let mut guard = cp
            .lock()
            .map_err(|_| "checkpoint lock poisoned".to_string())?;
        guard.undo_last()
    }

    pub fn list_checkpoints(&self) -> Vec<CheckpointSummary> {
        self.checkpoints
            .as_ref()
            .and_then(|cp| cp.lock().ok())
            .map(|g| g.list())
            .unwrap_or_default()
    }

    pub fn with_cancel_signal(mut self, cancel_flag: Arc<AtomicBool>) -> Self {
        self.cancel_flag = cancel_flag;
        self
    }

    pub fn set_cancel_signal(&mut self, cancel_flag: Arc<AtomicBool>) {
        self.cancel_flag = cancel_flag;
    }

    pub fn with_compactor<C: Model + Send + 'static>(mut self, compactor: C) -> Self {
        self.compactor_override = Some((None, Box::new(compactor)));
        self
    }

    pub fn with_labeled_compactor(
        mut self,
        provider: impl Into<String>,
        model: impl Into<String>,
        compactor: Box<dyn Model + Send>,
    ) -> Self {
        self.compactor_override = Some((Some((provider.into(), model.into())), compactor));
        self
    }

    pub fn with_boxed_compactor(mut self, compactor: Option<BoxedCompactor>) -> Self {
        self.compactor_override = compactor;
        self
    }

    pub fn take_compactor(&mut self) -> Option<BoxedCompactor> {
        self.compactor_override.take()
    }

    pub fn with_compaction_config(mut self, cfg: CompactionConfig) -> Self {
        self.compaction_config = cfg;
        self
    }

    pub fn compaction_config(&self) -> &CompactionConfig {
        &self.compaction_config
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
            self.active_skill_scopes
                .insert(doc.spec.name.to_ascii_lowercase(), doc.spec.scope);
            let (provider, model) = self.model_label();
            let _ = self.history.record_skill_change_with_scope(
                &doc.spec.name,
                true,
                Some(doc.spec.scope),
                &provider,
                &model,
            );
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
            self.active_skill_scopes.clear();
        } else {
            self.active_skills
                .retain(|s| !s.eq_ignore_ascii_case(target));
            self.active_skill_scopes
                .remove(&target.to_ascii_lowercase());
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
        let mut gate = AllowAllGate;
        self.prompt_with_gate(input, on_event, &mut gate)
    }

    pub fn prompt_with_gate<F, G>(
        &mut self,
        input: &str,
        mut on_event: F,
        gate: &mut G,
    ) -> Result<TurnOutcome, AgentError>
    where
        F: FnMut(AgentEvent),
        G: ApprovalGate + ?Sized,
    {
        self.maybe_auto_compact(input, &mut on_event);

        if let Some(cp) = &self.checkpoints
            && let Ok(mut guard) = cp.lock()
        {
            guard.begin_turn(input);
        }

        let ws_preview = self.workspace.clone();
        let preview_closure = move |call: &ToolCall| -> Option<String> {
            ws_preview.as_ref()?.preview_tool_call_diff(call)
        };
        let preview_opt: Option<DiffPreviewFn<'_>> = if self.workspace.is_some() {
            Some(&preview_closure)
        } else {
            None
        };

        let (provider, model, mut turn_ctx) = self.prepare_turn_context();
        let mut flushed_any = false;
        let res = {
            let hist = &mut self.history;
            let ps = &self.plan_state;
            run_turn_full_with_plan(
                &mut self.model,
                &self.tools,
                &self.config,
                &mut turn_ctx,
                input,
                &mut on_event,
                gate,
                |wal| {
                    flushed_any = true;
                    let res = match wal {
                        TurnWalItem::Message(msg) => {
                            hist.append_message(msg.clone(), &provider, &model)
                        }
                        TurnWalItem::PlanUpdate { explanation, items } => {
                            hist.record_plan_update(explanation, items, true, &provider, &model)
                        }
                    };
                    if let Err(err) = res {
                        eprintln!("Athena persistence warning (wal): {err}");
                    }
                },
                Some(&self.permission_policy),
                preview_opt,
                self.subagent_progress.as_ref(),
                self.command_output.as_ref(),
                self.hook_runner.as_ref(),
                Some(ps),
            )
        };

        // If the initial model request fails with a context overflow before any message was
        // flushed or tool executed, run an emergency forced compaction and retry cleanly once.
        if let Err(AgentError::ModelFailure(ref err_msg)) = res
            && !flushed_any
            && is_context_overflow_error(err_msg)
            && self.try_emergency_compact(&mut on_event)
        {
            let (retry_provider, retry_model, mut retry_ctx) = self.prepare_turn_context();
            let mut retry_flushed = false;
            let retry_res = {
                let hist = &mut self.history;
                let ps = &self.plan_state;
                run_turn_full_with_plan(
                    &mut self.model,
                    &self.tools,
                    &self.config,
                    &mut retry_ctx,
                    input,
                    &mut on_event,
                    gate,
                    |wal| {
                        retry_flushed = true;
                        let res = match wal {
                            TurnWalItem::Message(msg) => {
                                hist.append_message(msg.clone(), &retry_provider, &retry_model)
                            }
                            TurnWalItem::PlanUpdate { explanation, items } => hist
                                .record_plan_update(
                                    explanation,
                                    items,
                                    true,
                                    &retry_provider,
                                    &retry_model,
                                ),
                        };
                        if let Err(err) = res {
                            eprintln!("Athena persistence warning (wal): {err}");
                        }
                    },
                    Some(&self.permission_policy),
                    preview_opt,
                    self.subagent_progress.as_ref(),
                    self.command_output.as_ref(),
                    self.hook_runner.as_ref(),
                    Some(ps),
                )
            };
            if let Some(cp) = &self.checkpoints
                && let Ok(mut guard) = cp.lock()
            {
                guard.finish_turn();
            }
            if retry_flushed {
                self.touch_meta();
            }
            if let Ok(out) = &retry_res {
                self.session_usage.accumulate(out.usage);
            }
            return retry_res;
        }

        if let Some(cp) = &self.checkpoints
            && let Ok(mut guard) = cp.lock()
        {
            guard.finish_turn();
        }
        if flushed_any {
            self.touch_meta();
        }
        if let Ok(out) = &res {
            self.session_usage.accumulate(out.usage);
        }
        res
    }

    /// Manually compacts older turns into an append-only `Compaction` summary entry.
    pub fn compact(&mut self, req: CompactionRequest) -> Result<CompactionOutcome, String> {
        self.compact_with_events(req, true, |_| {})
    }

    /// Runs context compaction while emitting `CompactionStarted` / `CompactionCompleted` events.
    pub fn compact_with_events<F>(
        &mut self,
        req: CompactionRequest,
        manual: bool,
        mut on_event: F,
    ) -> Result<CompactionOutcome, String>
    where
        F: FnMut(AgentEvent),
    {
        let chat_window = self.model.context_window().unwrap_or(32_768);
        let requested_keep = req
            .keep_recent_turns
            .unwrap_or(self.compaction_config.default_keep_recent_turns);
        let recent_budget = ((chat_window as f64) * self.compaction_config.keep_recent_budget_ratio)
            .floor() as usize;

        {
            let (_, turns) = self.history.compaction_window();
            if turns.is_empty() {
                return Err("no active conversation turns to compact".to_string());
            }
            let (to_compact, to_keep) =
                partition_turns(&turns, requested_keep, recent_budget.max(512));
            if to_compact.is_empty() {
                return Err(format!(
                    "not enough older turns to compact while keeping {} recent turn(s)",
                    to_keep.len()
                ));
            }
        }

        on_event(AgentEvent::CompactionStarted { manual });

        let (chat_provider, chat_model) = self.model_label();
        let run_res = (|| -> Result<(String, String, CompactionOutcome), String> {
            let (prev_summary, turns) = self.history.compaction_window();
            if let Some((label, compactor)) = self.compactor_override.as_mut() {
                let (cp, cm) = label
                    .clone()
                    .or_else(|| compactor.model_label())
                    .unwrap_or_else(|| (chat_provider.clone(), chat_model.clone()));
                let out = run_compaction(
                    compactor,
                    prev_summary,
                    &turns,
                    chat_window,
                    &req,
                    &self.compaction_config,
                    &self.cancel_flag,
                )?;
                Ok((cp, cm, out))
            } else {
                let out = run_compaction(
                    &mut self.model,
                    prev_summary,
                    &turns,
                    chat_window,
                    &req,
                    &self.compaction_config,
                    &self.cancel_flag,
                )?;
                Ok((chat_provider, chat_model, out))
            }
        })();

        let (comp_provider, comp_model, outcome) = match run_res {
            Ok(v) => v,
            Err(err) => {
                on_event(AgentEvent::CompactionCompleted {
                    compacted_turns: 0,
                    kept_turns: 0,
                    tokens_before: 0,
                    tokens_after: 0,
                    used_fallback: false,
                    skipped_reason: Some(format!("failed: {err}")),
                });
                return Err(err);
            }
        };

        if outcome.skipped_reason.is_none() {
            if let Err(err) = self.history.record_compaction(
                outcome.summary.clone(),
                outcome.compacted_up_to_seq,
                outcome.first_kept_seq,
                outcome.tokens_before,
                outcome.tokens_after,
                &comp_provider,
                &comp_model,
                outcome.used_fallback,
            ) {
                on_event(AgentEvent::CompactionCompleted {
                    compacted_turns: 0,
                    kept_turns: 0,
                    tokens_before: outcome.tokens_before,
                    tokens_after: outcome.tokens_before,
                    used_fallback: outcome.used_fallback,
                    skipped_reason: Some(format!("failed: {err}")),
                });
                return Err(err);
            }
            self.touch_meta();
        }

        on_event(AgentEvent::CompactionCompleted {
            compacted_turns: outcome.compacted_turns,
            kept_turns: outcome.kept_turns,
            tokens_before: outcome.tokens_before,
            tokens_after: outcome.tokens_after,
            used_fallback: outcome.used_fallback,
            skipped_reason: outcome.skipped_reason.clone(),
        });

        Ok(outcome)
    }

    fn maybe_auto_compact<F>(&mut self, pending_input: &str, on_event: &mut F)
    where
        F: FnMut(AgentEvent),
    {
        let Some(window) = self.model.context_window() else {
            return;
        };
        let current_seq = self.history.entries().last().map(|e| e.seq).unwrap_or(0);
        if current_seq == 0 || current_seq == self.last_auto_compact_seq {
            return;
        }
        let (provider, model) = self.model_label();
        let proj_ctx = ProjectionContext {
            project_docs_section: self
                .project_docs
                .as_ref()
                .and_then(ProjectDocBundle::render_system_section),
            env_context: self.env_context.as_ref(),
            memory_snapshot: self.memory_snapshot.as_ref(),
        };
        let projected_tokens = self.history.estimate_projected_tokens_with_context(
            &provider,
            &model,
            proj_ctx,
            self.skills.as_ref(),
            &self.active_skills,
            &self.active_skill_scopes,
            Some(&self.compaction_config),
            Some(window),
        ) + estimate_tokens(pending_input)
            + 16;
        let threshold =
            ((window as f64) * self.compaction_config.soft_trigger_ratio).floor() as usize;
        if projected_tokens < threshold {
            return;
        }

        self.last_auto_compact_seq = current_seq;
        let _ = self.compact_with_events(
            CompactionRequest {
                keep_recent_turns: None,
                focus: None,
                force: false,
            },
            false,
            on_event,
        );
    }

    fn try_emergency_compact<F>(&mut self, on_event: &mut F) -> bool
    where
        F: FnMut(AgentEvent),
    {
        for keep in [Some(1), Some(0)] {
            let req = CompactionRequest {
                keep_recent_turns: keep,
                focus: None,
                force: true,
            };
            if let Ok(out) = self.compact_with_events(req, false, &mut *on_event)
                && out.skipped_reason.is_none()
                && out.tokens_after < out.tokens_before
            {
                return true;
            }
        }
        false
    }

    fn prepare_turn_context(&self) -> (String, String, Vec<Message>) {
        let (provider, model) = self.model_label();
        let proj_ctx = ProjectionContext {
            project_docs_section: self
                .project_docs
                .as_ref()
                .and_then(ProjectDocBundle::render_system_section),
            env_context: self.env_context.as_ref(),
            memory_snapshot: self.memory_snapshot.as_ref(),
        };
        let ctx = self.history.project_for_model_with_context(
            &provider,
            &model,
            proj_ctx,
            None,
            self.skills.as_ref(),
            &self.active_skills,
            &self.active_skill_scopes,
            Some(&self.compaction_config),
            self.model.context_window(),
        );
        (provider, model, ctx)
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

    pub fn set_max_steps(&mut self, max_steps: usize) -> Result<(), String> {
        if max_steps == 0 {
            return Err("max_steps must be greater than 0".to_string());
        }
        self.config.max_steps = max_steps;
        Ok(())
    }

    pub fn plan_mode(&self) -> bool {
        self.config.plan_mode
    }

    pub fn set_plan_mode(&mut self, enabled: bool) {
        if self.config.plan_mode == enabled {
            return;
        }
        self.config.plan_mode = enabled;
        let (provider, model) = self.model_label();
        let _ = self.history.record_plan_mode_change(enabled, &provider, &model);
        self.touch_meta();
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
        if let Err(err) = self.history.record_reset(&provider, &model) {
            eprintln!("Athena persistence warning (reset): {err}");
        }
        if let Ok(mut guard) = self.plan_state.lock() {
            guard.clear(now_millis());
        }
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

    pub fn session_usage(&self) -> TokenUsage {
        self.session_usage
    }

    pub fn config(&self) -> &AgentConfig {
        &self.config
    }

    pub fn into_parts(self) -> (M, ToolRegistry, AgentConfig) {
        (self.model, self.tools, self.config)
    }

    pub fn into_history(self) -> ConversationHistory {
        self.history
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
