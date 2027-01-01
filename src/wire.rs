use std::fmt::Write;

use crate::protocol::Event;
use crate::providers::ProviderDescriptor;
use crate::session::{SessionInfo, StateSnapshot, WorkspaceSnapshot};
use crate::skills::SkillSpec;
use crate::thread_manager::{ThreadSnapshot, ThreadState};
use crate::types::{Message, Role, StopReason, ToolCall, ToolResult, ToolSpec};

/// Returns the stable protocol event name used for Web SSE and JSONL transports.
pub fn event_type(event: &Event) -> &'static str {
    match event {
        Event::SessionReady { .. } => "session_ready",
        Event::PermissionModeChanged { .. } => "permission_mode_changed",
        Event::PlanModeChanged { .. } => "plan_mode_changed",
        Event::ModelChanged { .. } => "model_changed",
        Event::SandboxChanged { .. } => "sandbox_changed",
        Event::TurnStarted { .. } => "turn_started",
        Event::StepStarted { .. } => "step_started",
        Event::ModelDelta { .. } => "model_delta",
        Event::ModelOutput { .. } => "model_output",
        Event::ApprovalRequired { .. } => "approval_required",
        Event::ApprovalResolved { .. } => "approval_resolved",
        Event::ToolStarted { .. } => "tool_started",
        Event::ToolFinished { .. } => "tool_finished",
        Event::ToolOutputDelta { .. } => "tool_output_delta",
        Event::SubagentProgress { .. } => "subagent_progress",
        Event::HookExecuted { .. } => "hook_executed",
        Event::CompactionStarted { .. } => "compaction_started",
        Event::CompactionCompleted { .. } => "compaction_completed",
        Event::TurnCompleted { .. } => "turn_completed",
        Event::HistorySnapshot { .. } => "history_snapshot",
        Event::ToolsList { .. } => "tools_list",
        Event::SkillsList { .. } => "skills_list",
        Event::SkillActivated { .. } => "skill_activated",
        Event::SkillDeactivated { .. } => "skill_deactivated",
        Event::SessionReset { .. } => "session_reset",
        Event::UndoCompleted { .. } => "undo_completed",
        Event::PlanUpdated { .. } => "plan_updated",
        Event::Error { .. } => "error",
        Event::ShutdownAck { .. } => "shutdown_ack",
    }
}

/// Formats an `Event` as a Server-Sent Events (SSE) frame for Web frontends.
pub fn format_sse(event: &Event) -> String {
    format!(
        "event: {}\ndata: {}\n\n",
        event_type(event),
        event_to_json(event)
    )
}

/// Formats a named raw JSON payload as an SSE frame.
pub fn format_raw_sse(event_name: &str, json_payload: &str) -> String {
    format!("event: {event_name}\ndata: {json_payload}\n\n")
}

/// Serializes `StateSnapshot` (workspaces + sessions + lock status) to JSON.
pub fn state_to_json(state: &StateSnapshot) -> String {
    let mut out = String::with_capacity(256);
    out.push('{');
    push_kv_str(&mut out, "type", "state_snapshot");
    out.push(',');
    push_key(&mut out, "workspaces");
    push_array(&mut out, &state.workspaces, push_workspace_snapshot);
    out.push(',');
    push_key(&mut out, "sessions");
    push_array(&mut out, &state.sessions, push_session_info);
    out.push('}');
    out
}

pub fn workspace_to_json(ws: &WorkspaceSnapshot) -> String {
    let mut out = String::with_capacity(128);
    push_workspace_snapshot(&mut out, ws);
    out
}

pub fn session_to_json(info: &SessionInfo) -> String {
    let mut out = String::with_capacity(192);
    push_session_info(&mut out, info);
    out
}

pub fn session_locked_json(session_id: &str, locked_by: &str) -> String {
    let mut out = String::with_capacity(128);
    out.push('{');
    push_kv_str(&mut out, "type", "session_locked");
    out.push(',');
    push_kv_str(&mut out, "session_id", session_id);
    out.push(',');
    push_kv_str(&mut out, "locked_by", locked_by);
    out.push('}');
    out
}

pub fn json_escape(s: &str) -> String {
    let mut out = String::with_capacity(s.len() + 2);
    push_json_str(&mut out, s);
    out
}

/// Serializes an `Event` into valid single-line JSON (suitable for SSE, WebSocket, or JSONL RPC).
pub fn event_to_json(event: &Event) -> String {
    let mut out = String::with_capacity(128);
    out.push('{');
    push_kv_str(&mut out, "type", event_type(event));

    match event {
        Event::SessionReady {
            session_id,
            tools,
            permission_mode,
            provider,
            model,
        } => {
            out.push(',');
            push_kv_str(&mut out, "session_id", session_id);
            out.push(',');
            push_kv_str(&mut out, "permission_mode", permission_mode.as_str());
            out.push(',');
            push_kv_str(&mut out, "provider", provider);
            out.push(',');
            push_kv_str(&mut out, "model", model);
            out.push(',');
            push_key(&mut out, "tools");
            push_array(&mut out, tools, push_tool_spec);
        }
        Event::PermissionModeChanged { op_id, mode } => {
            out.push(',');
            push_kv_str(&mut out, "op_id", op_id);
            out.push(',');
            push_kv_str(&mut out, "mode", mode.as_str());
        }
        Event::PlanModeChanged { op_id, enabled } => {
            out.push(',');
            push_kv_str(&mut out, "op_id", op_id);
            out.push(',');
            push_kv_bool(&mut out, "enabled", *enabled);
        }
        Event::ModelChanged {
            op_id,
            provider,
            model,
        } => {
            out.push(',');
            push_kv_str(&mut out, "op_id", op_id);
            out.push(',');
            push_kv_str(&mut out, "provider", provider);
            out.push(',');
            push_kv_str(&mut out, "model", model);
        }
        Event::SandboxChanged {
            op_id,
            mode,
            network,
        } => {
            out.push(',');
            push_kv_str(&mut out, "op_id", op_id);
            out.push(',');
            push_kv_str(&mut out, "mode", mode.as_str());
            out.push(',');
            push_kv_str(&mut out, "network", network.as_str());
        }
        Event::TurnStarted { op_id } => {
            out.push(',');
            push_kv_str(&mut out, "op_id", op_id);
        }
        Event::StepStarted { op_id, step } => {
            out.push(',');
            push_kv_str(&mut out, "op_id", op_id);
            out.push(',');
            push_kv_usize(&mut out, "step", *step);
        }
        Event::ModelDelta {
            op_id,
            step,
            kind,
            delta,
        } => {
            out.push(',');
            push_kv_str(&mut out, "op_id", op_id);
            out.push(',');
            push_kv_usize(&mut out, "step", *step);
            out.push(',');
            push_kv_str(&mut out, "kind", kind.as_str());
            out.push(',');
            push_kv_str(&mut out, "delta", delta);
        }
        Event::ModelOutput {
            op_id,
            step,
            text,
            tool_call_count,
            reasoning,
        } => {
            out.push(',');
            push_kv_str(&mut out, "op_id", op_id);
            out.push(',');
            push_kv_usize(&mut out, "step", *step);
            out.push(',');
            push_kv_str(&mut out, "text", text);
            out.push(',');
            push_kv_usize(&mut out, "tool_call_count", *tool_call_count);
            if let Some(r) = reasoning {
                out.push(',');
                push_kv_str(&mut out, "reasoning", r);
            }
        }
        Event::ApprovalRequired {
            op_id,
            approval_id,
            step,
            call,
            reason,
        } => {
            out.push(',');
            push_kv_str(&mut out, "op_id", op_id);
            out.push(',');
            push_kv_str(&mut out, "approval_id", approval_id);
            out.push(',');
            push_kv_usize(&mut out, "step", *step);
            out.push(',');
            push_key(&mut out, "call");
            push_tool_call(&mut out, call);
            out.push(',');
            push_kv_str(&mut out, "reason", reason);
        }
        Event::ApprovalResolved {
            op_id,
            approval_id,
            decision,
        } => {
            out.push(',');
            push_kv_str(&mut out, "op_id", op_id);
            out.push(',');
            push_kv_str(&mut out, "approval_id", approval_id);
            out.push(',');
            push_kv_str(&mut out, "decision", decision.as_str());
        }
        Event::ToolStarted { op_id, step, call } => {
            out.push(',');
            push_kv_str(&mut out, "op_id", op_id);
            out.push(',');
            push_kv_usize(&mut out, "step", *step);
            out.push(',');
            push_key(&mut out, "call");
            push_tool_call(&mut out, call);
        }
        Event::ToolFinished {
            op_id,
            step,
            result,
        } => {
            out.push(',');
            push_kv_str(&mut out, "op_id", op_id);
            out.push(',');
            push_kv_usize(&mut out, "step", *step);
            out.push(',');
            push_key(&mut out, "result");
            push_tool_result(&mut out, result);
        }
        Event::ToolOutputDelta {
            op_id,
            step,
            call_id,
            tool_name,
            stream,
            chunk,
        } => {
            out.push(',');
            push_kv_str(&mut out, "op_id", op_id);
            out.push(',');
            push_kv_usize(&mut out, "step", *step);
            out.push(',');
            push_kv_str(&mut out, "call_id", call_id);
            out.push(',');
            push_kv_str(&mut out, "tool_name", tool_name);
            out.push(',');
            push_kv_str(&mut out, "stream", stream);
            out.push(',');
            push_kv_str(&mut out, "chunk", chunk);
        }
        Event::SubagentProgress {
            op_id,
            subagent_id,
            profile,
            phase,
            step,
            detail,
        } => {
            out.push(',');
            push_kv_str(&mut out, "op_id", op_id);
            out.push(',');
            push_kv_str(&mut out, "subagent_id", subagent_id);
            out.push(',');
            push_kv_str(&mut out, "profile", profile);
            out.push(',');
            push_kv_str(&mut out, "phase", phase);
            out.push(',');
            push_kv_usize(&mut out, "step", *step);
            out.push(',');
            push_kv_str(&mut out, "detail", detail);
        }
        Event::HookExecuted {
            op_id,
            step,
            event,
            command,
            ok,
            blocked,
            output,
        } => {
            out.push(',');
            push_kv_str(&mut out, "op_id", op_id);
            out.push(',');
            push_kv_usize(&mut out, "step", *step);
            out.push(',');
            push_kv_str(&mut out, "event", event);
            out.push(',');
            push_kv_str(&mut out, "command", command);
            out.push(',');
            push_kv_bool(&mut out, "ok", *ok);
            out.push(',');
            push_kv_bool(&mut out, "blocked", *blocked);
            out.push(',');
            push_kv_str(&mut out, "output", output);
        }
        Event::CompactionStarted { op_id, manual } => {
            out.push(',');
            push_kv_str(&mut out, "op_id", op_id);
            out.push(',');
            push_kv_bool(&mut out, "manual", *manual);
        }
        Event::CompactionCompleted {
            op_id,
            compacted_turns,
            kept_turns,
            tokens_before,
            tokens_after,
            used_fallback,
            skipped_reason,
        } => {
            out.push(',');
            push_kv_str(&mut out, "op_id", op_id);
            out.push(',');
            push_kv_usize(&mut out, "compacted_turns", *compacted_turns);
            out.push(',');
            push_kv_usize(&mut out, "kept_turns", *kept_turns);
            out.push(',');
            push_kv_usize(&mut out, "tokens_before", *tokens_before);
            out.push(',');
            push_kv_usize(&mut out, "tokens_after", *tokens_after);
            out.push(',');
            push_kv_bool(&mut out, "used_fallback", *used_fallback);
            out.push(',');
            push_key(&mut out, "skipped_reason");
            match skipped_reason {
                Some(reason) => push_json_str(&mut out, reason),
                None => out.push_str("null"),
            }
        }
        Event::TurnCompleted {
            op_id,
            reply,
            steps,
            stop_reason,
        } => {
            out.push(',');
            push_kv_str(&mut out, "op_id", op_id);
            out.push(',');
            push_kv_str(&mut out, "reply", reply);
            out.push(',');
            push_kv_usize(&mut out, "steps", *steps);
            out.push(',');
            push_kv_str(&mut out, "stop_reason", stop_reason_str(*stop_reason));
        }
        Event::HistorySnapshot {
            op_id,
            messages,
            entries,
        } => {
            out.push(',');
            push_kv_str(&mut out, "op_id", op_id);
            out.push(',');
            push_key(&mut out, "messages");
            push_array(&mut out, messages, push_message);
            out.push(',');
            push_key(&mut out, "entries");
            let encoded_entries =
                serde_json::to_string(entries).unwrap_or_else(|_| "[]".to_string());
            out.push_str(&encoded_entries);
        }
        Event::ToolsList { op_id, tools } => {
            out.push(',');
            push_kv_str(&mut out, "op_id", op_id);
            out.push(',');
            push_key(&mut out, "tools");
            push_array(&mut out, tools, push_tool_spec);
        }
        Event::SkillsList {
            op_id,
            skills,
            active_skills,
        } => {
            out.push(',');
            push_kv_str(&mut out, "op_id", op_id);
            out.push(',');
            push_key(&mut out, "skills");
            let encoded = serde_json::to_string(skills).unwrap_or_else(|_| "[]".to_string());
            out.push_str(&encoded);
            out.push(',');
            push_key(&mut out, "active_skills");
            push_array(&mut out, active_skills, |o, s| push_json_str(o, s));
        }
        Event::SkillActivated {
            op_id,
            skill,
            active_skills,
        } => {
            out.push(',');
            push_kv_str(&mut out, "op_id", op_id);
            out.push(',');
            push_key(&mut out, "skill");
            let encoded = serde_json::to_string(skill).unwrap_or_else(|_| "{}".to_string());
            out.push_str(&encoded);
            out.push(',');
            push_key(&mut out, "active_skills");
            push_array(&mut out, active_skills, |o, s| push_json_str(o, s));
        }
        Event::SkillDeactivated {
            op_id,
            name,
            active_skills,
        } => {
            out.push(',');
            push_kv_str(&mut out, "op_id", op_id);
            out.push(',');
            push_kv_str(&mut out, "name", name);
            out.push(',');
            push_key(&mut out, "active_skills");
            push_array(&mut out, active_skills, |o, s| push_json_str(o, s));
        }
        Event::SessionReset { op_id } | Event::ShutdownAck { op_id } => {
            out.push(',');
            push_kv_str(&mut out, "op_id", op_id);
        }
        Event::UndoCompleted {
            op_id,
            checkpoint_id,
            restored_files,
            removed_files,
        } => {
            out.push(',');
            push_kv_str(&mut out, "op_id", op_id);
            out.push(',');
            push_kv_usize(&mut out, "checkpoint_id", *checkpoint_id);
            out.push(',');
            push_key(&mut out, "restored_files");
            push_array(&mut out, restored_files, |o, s| push_json_str(o, s));
            out.push(',');
            push_key(&mut out, "removed_files");
            push_array(&mut out, removed_files, |o, s| push_json_str(o, s));
        }
        Event::PlanUpdated {
            op_id,
            step,
            explanation,
            items,
            from_tool,
        } => {
            out.push(',');
            push_kv_str(&mut out, "op_id", op_id);
            out.push(',');
            push_key(&mut out, "step");
            match step {
                Some(n) => {
                    let _ = write!(out, "{n}");
                }
                None => out.push_str("null"),
            }
            out.push(',');
            push_key(&mut out, "explanation");
            match explanation {
                Some(exp) => push_json_str(&mut out, exp),
                None => out.push_str("null"),
            }
            out.push(',');
            push_key(&mut out, "items");
            let encoded_items =
                serde_json::to_string(items).unwrap_or_else(|_| "[]".to_string());
            out.push_str(&encoded_items);
            out.push(',');
            push_kv_bool(&mut out, "from_tool", *from_tool);
        }
        Event::Error {
            op_id,
            code,
            message,
        } => {
            out.push(',');
            push_key(&mut out, "op_id");
            match op_id {
                Some(id) => push_json_str(&mut out, id),
                None => out.push_str("null"),
            }
            out.push(',');
            push_kv_str(&mut out, "code", code.as_str());
            out.push(',');
            push_kv_str(&mut out, "message", message);
        }
    }

    out.push('}');
    out
}

fn push_workspace_snapshot(out: &mut String, ws: &WorkspaceSnapshot) {
    out.push('{');
    push_kv_str(out, "id", &ws.id);
    out.push(',');
    push_kv_str(out, "name", &ws.name);
    out.push(',');
    push_kv_str(out, "path", &ws.path);
    out.push('}');
}

fn push_session_info(out: &mut String, info: &SessionInfo) {
    out.push('{');
    push_kv_str(out, "id", &info.id);
    out.push(',');
    push_kv_str(out, "workspace_id", &info.workspace_id);
    out.push(',');
    push_kv_str(out, "title", &info.title);
    out.push(',');
    push_kv_str(out, "thread_name", &info.thread_name);
    out.push(',');
    push_key(out, "locked_by");
    match &info.locked_by {
        Some(holder) => push_json_str(out, holder),
        None => out.push_str("null"),
    }
    out.push(',');
    push_kv_usize(out, "observer_count", info.observer_count);
    out.push(',');
    push_kv_str(out, "permission_mode", info.permission_mode.as_str());
    out.push(',');
    push_kv_str(out, "provider", &info.provider);
    out.push(',');
    push_kv_str(out, "model", &info.model);
    out.push(',');
    push_key(out, "tools");
    push_array(out, &info.tools, push_tool_spec);
    out.push(',');
    push_key(out, "active_skills");
    push_array(out, &info.active_skills, |o, s| push_json_str(o, s));
    out.push(',');
    push_kv_str(out, "sandbox_mode", info.sandbox_mode.as_str());
    out.push(',');
    push_kv_str(out, "network_access", info.network_access.as_str());
    out.push('}');
}

pub fn skills_to_json(skills: &[SkillSpec], active_skills: &[String]) -> String {
    let mut out = String::with_capacity(256);
    out.push_str("{\"skills\":");
    let encoded = serde_json::to_string(skills).unwrap_or_else(|_| "[]".to_string());
    out.push_str(&encoded);
    out.push_str(",\"active_skills\":");
    push_array(&mut out, active_skills, |o, s| push_json_str(o, s));
    out.push('}');
    out
}

fn stop_reason_str(reason: StopReason) -> &'static str {
    match reason {
        StopReason::FinalAnswer => "final_answer",
        StopReason::MaxStepsReached => "max_steps_reached",
    }
}

fn role_str(role: &Role) -> &'static str {
    match role {
        Role::System => "system",
        Role::User => "user",
        Role::Assistant => "assistant",
        Role::Tool => "tool",
    }
}

fn push_tool_spec(out: &mut String, spec: &ToolSpec) {
    out.push('{');
    push_kv_str(out, "name", &spec.name);
    out.push(',');
    push_kv_str(out, "description", &spec.description);
    out.push(',');
    push_kv_str(out, "risk", spec.risk.as_str());
    out.push('}');
}

fn push_tool_call(out: &mut String, call: &ToolCall) {
    out.push('{');
    push_kv_str(out, "id", &call.id);
    out.push(',');
    push_kv_str(out, "name", &call.name);
    out.push(',');
    push_kv_str(out, "args", &call.args);
    out.push('}');
}

fn push_tool_result(out: &mut String, res: &ToolResult) {
    out.push('{');
    push_kv_str(out, "call_id", &res.call_id);
    out.push(',');
    push_kv_str(out, "name", &res.name);
    out.push(',');
    push_kv_str(out, "output", &res.output);
    out.push(',');
    push_kv_bool(out, "is_error", res.is_error);
    out.push('}');
}

fn push_message(out: &mut String, msg: &Message) {
    out.push('{');
    push_kv_str(out, "role", role_str(&msg.role));
    out.push(',');
    push_kv_str(out, "content", &msg.content);
    out.push(',');
    push_key(out, "tool_calls");
    push_array(out, &msg.tool_calls, push_tool_call);
    if let Some(call_id) = &msg.tool_call_id {
        out.push(',');
        push_kv_str(out, "tool_call_id", call_id);
    }
    if let Some(tool_name) = &msg.tool_name {
        out.push(',');
        push_kv_str(out, "tool_name", tool_name);
    }
    if let Some(reasoning) = &msg.reasoning {
        out.push(',');
        push_kv_str(out, "reasoning", reasoning);
    }
    out.push('}');
}

fn push_array<T, F>(out: &mut String, items: &[T], mut push_item: F)
where
    F: FnMut(&mut String, &T),
{
    out.push('[');
    for (idx, item) in items.iter().enumerate() {
        if idx > 0 {
            out.push(',');
        }
        push_item(out, item);
    }
    out.push(']');
}

fn push_key(out: &mut String, key: &str) {
    push_json_str(out, key);
    out.push(':');
}

fn push_kv_str(out: &mut String, key: &str, val: &str) {
    push_key(out, key);
    push_json_str(out, val);
}

fn push_kv_usize(out: &mut String, key: &str, val: usize) {
    push_key(out, key);
    let _ = write!(out, "{val}");
}

fn push_kv_bool(out: &mut String, key: &str, val: bool) {
    push_key(out, key);
    out.push_str(if val { "true" } else { "false" });
}

fn push_json_str(out: &mut String, s: &str) {
    out.push('"');
    for ch in s.chars() {
        match ch {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            c if (c as u32) < 0x20 => {
                let _ = write!(out, "\\u{:04x}", c as u32);
            }
            c => out.push(c),
        }
    }
    out.push('"');
}

pub fn providers_to_json(providers: &[ProviderDescriptor]) -> String {
    providers_state_to_json(providers, None, None)
}

pub fn providers_state_to_json(
    providers: &[ProviderDescriptor],
    default_provider: Option<&str>,
    default_model: Option<&str>,
) -> String {
    let mut out = String::with_capacity(512);
    out.push('{');
    push_key(&mut out, "default_provider");
    match default_provider {
        Some(p) if !p.trim().is_empty() => push_json_str(&mut out, p),
        _ => out.push_str("null"),
    }
    out.push(',');
    push_key(&mut out, "default_model");
    match default_model {
        Some(m) if !m.trim().is_empty() => push_json_str(&mut out, m),
        _ => out.push_str("null"),
    }
    out.push(',');
    push_key(&mut out, "providers");
    push_array(&mut out, providers, push_provider_descriptor);
    out.push('}');
    out
}

pub fn threads_to_json(threads: &[ThreadSnapshot]) -> String {
    let mut out = String::with_capacity(256);
    out.push_str("{\"threads\":");
    push_array(&mut out, threads, push_thread_snapshot);
    out.push('}');
    out
}

fn push_thread_snapshot(out: &mut String, t: &ThreadSnapshot) {
    out.push('{');
    push_kv_str(out, "id", &t.id);
    out.push(',');
    push_kv_str(out, "name", &t.name);
    out.push(',');
    push_kv_str(out, "kind", t.kind.as_str());
    out.push(',');
    push_kv_str(out, "state", t.state.as_str());
    out.push(',');
    push_kv_bool(out, "alive", t.alive);
    out.push(',');
    push_kv_usize(out, "pending_ops", t.pending_ops);
    out.push(',');
    push_kv_u64(out, "completed_turns", t.completed_turns);
    out.push(',');
    push_kv_u64(out, "started_at_ms", t.started_at_ms);
    out.push(',');
    push_kv_u64(out, "last_activity_ms", t.last_activity_ms);
    out.push(',');
    push_kv_u64(out, "restart_count", t.restart_count as u64);
    match &t.state {
        ThreadState::Running { op_id, step } => {
            out.push(',');
            push_kv_str(out, "op_id", op_id);
            out.push(',');
            push_kv_usize(out, "step", *step);
        }
        ThreadState::WaitingApproval {
            op_id,
            approval_id,
            step,
        } => {
            out.push(',');
            push_kv_str(out, "op_id", op_id);
            out.push(',');
            push_kv_str(out, "approval_id", approval_id);
            out.push(',');
            push_kv_usize(out, "step", *step);
        }
        ThreadState::Panicked { message } => {
            out.push(',');
            push_kv_str(out, "error", message);
        }
        _ => {}
    }
    out.push('}');
}

fn push_kv_u64(out: &mut String, key: &str, val: u64) {
    push_key(out, key);
    let _ = write!(out, "{val}");
}

pub fn provider_descriptor_to_json(desc: &ProviderDescriptor) -> String {
    let mut out = String::with_capacity(256);
    push_provider_descriptor(&mut out, desc);
    out
}

fn push_provider_descriptor(out: &mut String, desc: &ProviderDescriptor) {
    out.push('{');
    push_kv_str(out, "id", &desc.id);
    out.push(',');
    push_kv_str(out, "name", &desc.name);
    out.push(',');
    push_kv_str(out, "protocol", &desc.protocol);
    out.push(',');
    push_kv_str(out, "default_model", &desc.default_model);
    out.push(',');
    push_kv_bool(out, "configured", desc.configured);
    out.push(',');
    push_kv_str(out, "base_url", &desc.base_url);
    out.push(',');
    push_key(out, "key_hint");
    match &desc.key_hint {
        Some(hint) => push_json_str(out, hint),
        None => out.push_str("null"),
    }
    out.push(',');
    push_kv_bool(out, "is_custom", desc.is_custom);
    out.push(',');
    push_key(out, "context_window");
    match desc.context_window {
        Some(w) => {
            let _ = write!(out, "{w}");
        }
        None => out.push_str("null"),
    }
    out.push(',');
    push_kv_str(out, "source", &desc.source);
    out.push(',');
    push_key(out, "models");
    push_array(out, &desc.models, |o, m| push_json_str(o, m));
    out.push('}');
}
