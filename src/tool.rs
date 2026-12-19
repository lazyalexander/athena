use std::collections::BTreeMap;

use crate::types::{ToolCall, ToolResult, ToolSpec};

/// Minimal synchronous tool contract.
pub trait Tool: Send {
    fn name(&self) -> &str;
    fn description(&self) -> &str;
    fn execute(&self, args: &str) -> Result<String, String>;
}

/// Convenience wrapper to build a tool from a closure or function pointer.
pub struct FnTool<F>
where
    F: Fn(&str) -> Result<String, String> + Send,
{
    name: String,
    description: String,
    handler: F,
}

impl<F> FnTool<F>
where
    F: Fn(&str) -> Result<String, String> + Send,
{
    pub fn new(name: impl Into<String>, description: impl Into<String>, handler: F) -> Self {
        Self {
            name: name.into(),
            description: description.into(),
            handler,
        }
    }
}

impl<F> Tool for FnTool<F>
where
    F: Fn(&str) -> Result<String, String> + Send,
{
    fn name(&self) -> &str {
        &self.name
    }

    fn description(&self) -> &str {
        &self.description
    }

    fn execute(&self, args: &str) -> Result<String, String> {
        (self.handler)(args)
    }
}

/// Registry holding tools in deterministic name order.
#[derive(Default)]
pub struct ToolRegistry {
    tools: BTreeMap<String, Box<dyn Tool>>,
}

impl ToolRegistry {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn register(&mut self, tool: impl Tool + 'static) {
        self.tools.insert(tool.name().to_string(), Box::new(tool));
    }

    pub fn specs(&self) -> Vec<ToolSpec> {
        self.tools
            .values()
            .map(|tool| ToolSpec {
                name: tool.name().to_string(),
                description: tool.description().to_string(),
            })
            .collect()
    }

    /// Executes a tool call. Unknown tools and execution failures are returned as
    /// error-flagged `ToolResult` observations so the model can recover.
    pub fn execute(&self, call: &ToolCall) -> ToolResult {
        let Some(tool) = self.tools.get(&call.name) else {
            return ToolResult {
                call_id: call.id.clone(),
                name: call.name.clone(),
                output: format!("unknown tool: {}", call.name),
                is_error: true,
            };
        };

        match tool.execute(&call.args) {
            Ok(output) => ToolResult {
                call_id: call.id.clone(),
                name: call.name.clone(),
                output,
                is_error: false,
            },
            Err(err) => ToolResult {
                call_id: call.id.clone(),
                name: call.name.clone(),
                output: format!("tool error: {err}"),
                is_error: true,
            },
        }
    }
}
