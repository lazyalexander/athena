use std::collections::BTreeMap;

use crate::types::{ToolCall, ToolResult, ToolRisk, ToolSpec};

pub const DEFAULT_TOOL_PARAMETERS: &str =
    r#"{"type":"object","properties":{"input":{"type":"string","description":"Tool input"}}}"#;

/// Default unified upper bound applied to any single tool output (head+tail truncated).
pub const DEFAULT_MAX_TOOL_OUTPUT_CHARS: usize = 32_000;

/// Minimal synchronous tool contract.
pub trait Tool: Send + Sync {
    fn name(&self) -> &str;
    fn description(&self) -> &str;
    fn risk(&self) -> ToolRisk {
        ToolRisk::ReadOnly
    }
    /// Returns `true` if this tool is safe to run concurrently with other parallel-safe read-only tools.
    fn is_parallel_safe(&self) -> bool {
        false
    }
    fn parameters(&self) -> &str {
        DEFAULT_TOOL_PARAMETERS
    }
    fn execute(&self, args: &str) -> Result<String, String>;
}

/// Convenience wrapper to build a tool from a closure or function pointer.
pub struct FnTool<F>
where
    F: Fn(&str) -> Result<String, String> + Send + Sync,
{
    name: String,
    description: String,
    risk: ToolRisk,
    parallel_safe: bool,
    parameters: String,
    handler: F,
}

impl<F> FnTool<F>
where
    F: Fn(&str) -> Result<String, String> + Send + Sync,
{
    pub fn new(name: impl Into<String>, description: impl Into<String>, handler: F) -> Self {
        Self {
            name: name.into(),
            description: description.into(),
            risk: ToolRisk::ReadOnly,
            parallel_safe: false,
            parameters: DEFAULT_TOOL_PARAMETERS.to_string(),
            handler,
        }
    }

    pub fn sensitive(name: impl Into<String>, description: impl Into<String>, handler: F) -> Self {
        Self {
            name: name.into(),
            description: description.into(),
            risk: ToolRisk::Sensitive,
            parallel_safe: false,
            parameters: DEFAULT_TOOL_PARAMETERS.to_string(),
            handler,
        }
    }

    pub fn parallel_safe(mut self) -> Self {
        self.parallel_safe = true;
        self
    }

    pub fn with_parameters(mut self, schema_json: impl Into<String>) -> Self {
        self.parameters = schema_json.into();
        self
    }
}

impl<F> Tool for FnTool<F>
where
    F: Fn(&str) -> Result<String, String> + Send + Sync,
{
    fn name(&self) -> &str {
        &self.name
    }

    fn description(&self) -> &str {
        &self.description
    }

    fn risk(&self) -> ToolRisk {
        self.risk
    }

    fn is_parallel_safe(&self) -> bool {
        self.parallel_safe
    }

    fn parameters(&self) -> &str {
        &self.parameters
    }

    fn execute(&self, args: &str) -> Result<String, String> {
        (self.handler)(args)
    }
}

/// Registry holding tools in deterministic name order.
pub struct ToolRegistry {
    tools: BTreeMap<String, Box<dyn Tool>>,
    max_output_chars: usize,
}

impl Default for ToolRegistry {
    fn default() -> Self {
        Self {
            tools: BTreeMap::new(),
            max_output_chars: DEFAULT_MAX_TOOL_OUTPUT_CHARS,
        }
    }
}

impl ToolRegistry {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn with_max_output_chars(mut self, max_chars: usize) -> Self {
        self.max_output_chars = max_chars.max(256);
        self
    }

    pub fn register(&mut self, tool: impl Tool + 'static) {
        self.tools.insert(tool.name().to_string(), Box::new(tool));
    }

    /// Moves a registered tool by exact name into `dest`, returning `true` if moved.
    pub fn move_tool_into(&mut self, name: &str, dest: &mut ToolRegistry) -> bool {
        if let Some((k, v)) = self.tools.remove_entry(name) {
            dest.tools.insert(k, v);
            true
        } else {
            false
        }
    }

    pub fn specs(&self) -> Vec<ToolSpec> {
        self.tools
            .values()
            .map(|tool| ToolSpec {
                name: tool.name().to_string(),
                description: tool.description().to_string(),
                risk: tool.risk(),
                parameters: tool.parameters().to_string(),
            })
            .collect()
    }

    /// Returns the declared risk level of `name` (`ReadOnly` if unregistered so unknown calls fail fast).
    pub fn risk_of(&self, name: &str) -> ToolRisk {
        self.tools
            .get(name)
            .map(|tool| tool.risk())
            .unwrap_or(ToolRisk::ReadOnly)
    }

    /// Returns `true` if `name` is registered as both `ToolRisk::ReadOnly` and parallel-safe.
    pub fn is_parallel_safe(&self, name: &str) -> bool {
        self.tools
            .get(name)
            .is_some_and(|tool| tool.risk() == ToolRisk::ReadOnly && tool.is_parallel_safe())
    }

    /// Executes a tool call. Unknown tools, malformed/truncated JSON arguments, and execution
    /// failures are returned as error-flagged `ToolResult` observations so the model can recover.
    /// Outputs exceeding `max_output_chars` are head+tail truncated at UTF-8 char boundaries.
    pub fn execute(&self, call: &ToolCall) -> ToolResult {
        let Some(tool) = self.tools.get(&call.name) else {
            return ToolResult {
                call_id: call.id.clone(),
                name: call.name.clone(),
                output: format!("unknown tool: {}", call.name),
                is_error: true,
            };
        };

        let trimmed_args = call.args.trim();
        if trimmed_args.starts_with('{')
            && let Err(err) = serde_json::from_str::<serde_json::Value>(trimmed_args)
        {
            return ToolResult {
                call_id: call.id.clone(),
                name: call.name.clone(),
                output: format!(
                    "invalid or truncated JSON tool arguments ({err}). Retry the tool call with a complete, valid JSON object."
                ),
                is_error: true,
            };
        }

        match tool.execute(&call.args) {
            Ok(output) => ToolResult {
                call_id: call.id.clone(),
                name: call.name.clone(),
                output: truncate_tool_output_head_tail(&output, self.max_output_chars),
                is_error: false,
            },
            Err(err) => ToolResult {
                call_id: call.id.clone(),
                name: call.name.clone(),
                output: truncate_tool_output_head_tail(
                    &format!("tool error: {err}"),
                    self.max_output_chars,
                ),
                is_error: true,
            },
        }
    }
}

fn truncate_tool_output_head_tail(output: &str, max_chars: usize) -> String {
    let total = output.chars().count();
    if total <= max_chars {
        return output.to_string();
    }
    let head_chars = (max_chars * 70) / 100;
    let tail_chars = (max_chars * 25) / 100;
    let omitted = total.saturating_sub(head_chars + tail_chars);

    let head_end = output
        .char_indices()
        .nth(head_chars)
        .map(|(i, _)| i)
        .unwrap_or(output.len());
    let tail_start = output
        .char_indices()
        .nth(total.saturating_sub(tail_chars))
        .map(|(i, _)| i)
        .unwrap_or(head_end);

    format!(
        "{}\n\n[output truncated: omitted {omitted} chars; narrow your query or pass start_line/end_line]\n\n{}",
        &output[..head_end],
        &output[tail_start..]
    )
}
