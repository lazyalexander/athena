use std::collections::HashSet;
use std::sync::{Arc, Mutex};

use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::history::now_millis;
use crate::tool::{FnTool, ToolRegistry};

const MAX_PLAN_ITEMS: usize = 50;

/// Lifecycle state of a single todo/plan checklist step.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PlanItemStatus {
    #[default]
    Pending,
    InProgress,
    Completed,
    Cancelled,
}

impl PlanItemStatus {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Pending => "pending",
            Self::InProgress => "in_progress",
            Self::Completed => "completed",
            Self::Cancelled => "cancelled",
        }
    }

    pub fn checkbox(self) -> &'static str {
        match self {
            Self::Pending => "[ ]",
            Self::InProgress => "[~]",
            Self::Completed => "[x]",
            Self::Cancelled => "[-]",
        }
    }

    pub fn parse(raw: &str) -> Option<Self> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "pending" | "todo" | "open" | "queued" => Some(Self::Pending),
            "in_progress" | "in-progress" | "inprogress" | "doing" | "active" | "working" => {
                Some(Self::InProgress)
            }
            "completed" | "complete" | "done" | "finished" => Some(Self::Completed),
            "cancelled" | "canceled" | "skipped" | "skip" => Some(Self::Cancelled),
            _ => None,
        }
    }

    pub fn next_cycle(self) -> Self {
        match self {
            Self::Pending => Self::InProgress,
            Self::InProgress => Self::Completed,
            Self::Completed => Self::Pending,
            Self::Cancelled => Self::Pending,
        }
    }
}

/// Single step inside a session's todo/plan checklist.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PlanItem {
    pub id: String,
    pub content: String,
    #[serde(default)]
    pub status: PlanItemStatus,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub note: Option<String>,
}

/// Session-scoped checklist state shared between `Agent`, `update_plan`, and frontends.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct PlanState {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub explanation: Option<String>,
    #[serde(default)]
    pub items: Vec<PlanItem>,
    #[serde(default)]
    pub revision: u64,
    #[serde(default)]
    pub updated_at_ms: u64,
}

pub type SharedPlanState = Arc<Mutex<PlanState>>;

impl PlanState {
    pub fn apply(
        &mut self,
        explanation: Option<String>,
        items: Vec<PlanItem>,
        updated_at_ms: u64,
    ) {
        self.explanation = if items.is_empty() && explanation.is_none() {
            None
        } else {
            explanation
                .map(|s| s.trim().to_string())
                .filter(|s| !s.is_empty())
        };
        self.items = items;
        self.revision = self.revision.saturating_add(1);
        self.updated_at_ms = updated_at_ms;
    }

    pub fn clear(&mut self, updated_at_ms: u64) {
        self.apply(None, Vec::new(), updated_at_ms);
    }

    /// Returns `(total, completed, in_progress, pending, cancelled)`.
    pub fn counts(&self) -> (usize, usize, usize, usize, usize) {
        let mut completed = 0usize;
        let mut in_progress = 0usize;
        let mut pending = 0usize;
        let mut cancelled = 0usize;
        for item in &self.items {
            match item.status {
                PlanItemStatus::Completed => completed += 1,
                PlanItemStatus::InProgress => in_progress += 1,
                PlanItemStatus::Pending => pending += 1,
                PlanItemStatus::Cancelled => cancelled += 1,
            }
        }
        (self.items.len(), completed, in_progress, pending, cancelled)
    }

    pub fn has_incomplete(&self) -> bool {
        self.items.iter().any(|i| {
            matches!(
                i.status,
                PlanItemStatus::Pending | PlanItemStatus::InProgress
            )
        })
    }

    /// Renders compact XML block carried over across context compaction while tasks remain open.
    pub fn render_for_context(&self) -> Option<String> {
        if self.items.is_empty() {
            return None;
        }
        let mut lines = vec!["<active_plan>".to_string()];
        if let Some(exp) = &self.explanation {
            lines.push(format!("  <note>{exp}</note>"));
        }
        for item in &self.items {
            let extra = item
                .note
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(|n| format!(" ({n})"))
                .unwrap_or_default();
            lines.push(format!(
                "  {} [{}] {}{}",
                item.status.checkbox(),
                item.id,
                item.content,
                extra
            ));
        }
        lines.push("</active_plan>".to_string());
        Some(lines.join("\n"))
    }

    pub fn format_plain(&self) -> String {
        if self.items.is_empty() {
            return "No active todo/plan items.".to_string();
        }
        let (total, completed, in_progress, _, cancelled) = self.counts();
        let mut out = format!("Plan ({completed}/{total} completed");
        if in_progress > 0 {
            out.push_str(&format!(", {in_progress} in_progress"));
        }
        if cancelled > 0 {
            out.push_str(&format!(", {cancelled} cancelled"));
        }
        out.push(')');
        if let Some(exp) = &self.explanation {
            out.push_str(&format!(" — {exp}"));
        }
        for (idx, item) in self.items.iter().enumerate() {
            out.push('\n');
            out.push_str(&format!(
                "  {}. {} {} ({})",
                idx + 1,
                item.status.checkbox(),
                item.content,
                item.status.as_str()
            ));
            if let Some(note) = &item.note
                && !note.trim().is_empty()
            {
                out.push_str(&format!(" — {}", note.trim()));
            }
        }
        out
    }
}

/// Parses an array of raw JSON step objects into normalized `PlanItem` values.
pub fn parse_plan_items_value(arr: &[Value]) -> Result<Vec<PlanItem>, String> {
    if arr.len() > MAX_PLAN_ITEMS {
        return Err(format!(
            "plan cannot contain more than {MAX_PLAN_ITEMS} items"
        ));
    }

    let mut used_ids = HashSet::new();
    let mut items = Vec::with_capacity(arr.len());

    for (idx, entry) in arr.iter().enumerate() {
        let obj = entry
            .as_object()
            .ok_or_else(|| format!("plan item #{} must be a JSON object", idx + 1))?;

        let content = ["step", "content", "title", "task", "text", "description"]
            .iter()
            .find_map(|key| obj.get(*key).and_then(Value::as_str))
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .ok_or_else(|| {
                format!(
                    "plan item #{} is missing a non-empty `step` or `content` string",
                    idx + 1
                )
            })?
            .to_string();

        let status = match obj.get("status") {
            None | Some(Value::Null) => PlanItemStatus::Pending,
            Some(Value::String(s)) => PlanItemStatus::parse(s).ok_or_else(|| {
                format!(
                    "invalid status '{}' on plan item #{} (expected: pending, in_progress, completed, cancelled)",
                    s,
                    idx + 1
                )
            })?,
            Some(_) => {
                return Err(format!(
                    "plan item #{} status must be a string",
                    idx + 1
                ));
            }
        };

        let mut id = obj
            .get("id")
            .and_then(|v| {
                v.as_str()
                    .map(ToString::to_string)
                    .or_else(|| v.as_u64().map(|n| n.to_string()))
            })
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| (idx + 1).to_string());

        if !used_ids.insert(id.clone()) {
            let mut suffix = idx + 1;
            while !used_ids.insert(format!("{id}_{suffix}")) {
                suffix += 1;
            }
            id = format!("{id}_{suffix}");
        }

        let note = obj
            .get("note")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(ToString::to_string);

        items.push(PlanItem {
            id,
            content,
            status,
            note,
        });
    }

    Ok(items)
}

/// Parses arguments passed to `update_plan` (`plan`/`todos`/`items`/`steps` + optional `explanation`).
pub fn parse_update_plan_args(raw: &str) -> Result<(Option<String>, Vec<PlanItem>), String> {
    let val: Value = serde_json::from_str(raw)
        .map_err(|e| format!("invalid JSON arguments for update_plan: {e}"))?;

    if let Some(arr) = val.as_array() {
        return Ok((None, parse_plan_items_value(arr)?));
    }

    let obj = val
        .as_object()
        .ok_or_else(|| "update_plan arguments must be a JSON object".to_string())?;

    let explanation = ["explanation", "summary", "title", "note"]
        .iter()
        .find_map(|key| obj.get(*key).and_then(Value::as_str))
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(ToString::to_string);

    let items_val = ["plan", "todos", "items", "steps", "tasks"]
        .iter()
        .find_map(|key| obj.get(*key))
        .ok_or_else(|| {
            "missing `plan` (or `todos`) array in update_plan arguments".to_string()
        })?;

    let arr = items_val
        .as_array()
        .ok_or_else(|| "`plan` must be an array of task objects".to_string())?;

    let items = parse_plan_items_value(arr)?;
    Ok((explanation, items))
}

/// Executes an interactive `/todo <subcommand>` operation on `state`.
/// Returns `(user_message, mutated)`.
pub fn apply_todo_command(
    state: &mut PlanState,
    raw_args: &str,
    ts_ms: u64,
) -> Result<(String, bool), String> {
    let trimmed = raw_args.trim();
    if trimmed.is_empty() || matches!(trimmed, "list" | "ls" | "show") {
        return Ok((state.format_plain(), false));
    }

    if matches!(trimmed, "clear" | "reset") {
        state.clear(ts_ms);
        return Ok(("Cleared all todo/plan items.".to_string(), true));
    }

    let (cmd, rest) = match trimmed.split_once(char::is_whitespace) {
        Some((c, r)) => (c.trim().to_ascii_lowercase(), r.trim()),
        None => (trimmed.to_ascii_lowercase(), ""),
    };

    if cmd == "add" || cmd == "+" {
        if rest.is_empty() {
            return Err("Usage: /todo add <task description>".to_string());
        }
        if state.items.len() >= MAX_PLAN_ITEMS {
            return Err(format!("Cannot exceed {MAX_PLAN_ITEMS} todo items"));
        }
        let next_num = next_numeric_id(&state.items);
        let mut next_items = state.items.clone();
        next_items.push(PlanItem {
            id: next_num.to_string(),
            content: rest.to_string(),
            status: PlanItemStatus::Pending,
            note: None,
        });
        let exp = state.explanation.clone();
        state.apply(exp, next_items, ts_ms);
        return Ok((state.format_plain(), true));
    }

    let target_status = match cmd.as_str() {
        "start" | "doing" | "wip" => Some(PlanItemStatus::InProgress),
        "done" | "complete" | "completed" | "check" | "finish" => Some(PlanItemStatus::Completed),
        "pending" | "reopen" | "todo" | "uncheck" => Some(PlanItemStatus::Pending),
        "cancel" | "cancelled" | "skip" => Some(PlanItemStatus::Cancelled),
        _ => None,
    };

    if let Some(status) = target_status {
        if rest.is_empty() {
            return Err(format!("Usage: /todo {cmd} <item_number_or_id>"));
        }
        let idx = find_plan_item_index(&state.items, rest)?;
        let mut next_items = state.items.clone();
        next_items[idx].status = status;
        let exp = state.explanation.clone();
        state.apply(exp, next_items, ts_ms);
        return Ok((state.format_plain(), true));
    }

    if cmd == "toggle" {
        if rest.is_empty() {
            return Err("Usage: /todo toggle <item_number_or_id>".to_string());
        }
        let idx = find_plan_item_index(&state.items, rest)?;
        let mut next_items = state.items.clone();
        next_items[idx].status = next_items[idx].status.next_cycle();
        let exp = state.explanation.clone();
        state.apply(exp, next_items, ts_ms);
        return Ok((state.format_plain(), true));
    }

    if matches!(cmd.as_str(), "rm" | "del" | "delete" | "remove") {
        if rest.is_empty() {
            return Err(format!("Usage: /todo {cmd} <item_number_or_id>"));
        }
        let idx = find_plan_item_index(&state.items, rest)?;
        let mut next_items = state.items.clone();
        next_items.remove(idx);
        let exp = state.explanation.clone();
        state.apply(exp, next_items, ts_ms);
        return Ok((state.format_plain(), true));
    }

    Err(
        "Usage: /todo [add <text> | start <#> | done <#> | toggle <#> | cancel <#> | pending <#> | rm <#> | clear]"
            .to_string(),
    )
}

fn next_numeric_id(items: &[PlanItem]) -> usize {
    let used: HashSet<&str> = items.iter().map(|i| i.id.as_str()).collect();
    let mut n = items.len() + 1;
    while used.contains(n.to_string().as_str()) {
        n += 1;
    }
    n
}

fn find_plan_item_index(items: &[PlanItem], selector: &str) -> Result<usize, String> {
    let target = selector.trim().trim_start_matches('#');
    if let Some(pos) = items.iter().position(|i| i.id == target) {
        return Ok(pos);
    }
    if let Ok(one_based) = target.parse::<usize>()
        && one_based >= 1
        && one_based <= items.len()
    {
        return Ok(one_based - 1);
    }
    Err(format!("todo item '{selector}' not found"))
}

/// Registers the session-scoped `update_plan` tool (allowed even in read-only Plan Mode).
pub fn register_plan_tool(tools: &mut ToolRegistry, plan_state: SharedPlanState) {
    tools.register(
        FnTool::new(
            "update_plan",
            "Creates or replaces the session's live todo/task plan checklist (`pending`, `in_progress`, `completed`, `cancelled`). Safe to call in Plan Mode too.",
            move |raw_args| {
                let (explanation, items) = parse_update_plan_args(raw_args)?;
                let mut guard = plan_state
                    .lock()
                    .map_err(|_| "plan state lock poisoned".to_string())?;
                guard.apply(explanation, items, now_millis());
                Ok(guard.format_plain())
            },
        )
        .with_parameters(
            r#"{"type":"object","properties":{"explanation":{"type":"string","description":"Optional brief reason or summary for this plan update"},"plan":{"type":"array","description":"Full ordered checklist replacing the previous plan","items":{"type":"object","properties":{"id":{"type":"string","description":"Optional step identifier"},"step":{"type":"string","description":"Concise imperative task description"},"status":{"type":"string","enum":["pending","in_progress","completed","cancelled"]},"note":{"type":"string","description":"Optional short detail or blocker note"}},"required":["step","status"]}}},"required":["plan"]}"#,
        ),
    );
}
