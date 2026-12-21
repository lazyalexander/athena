use crate::model::Model;
use crate::types::{Message, ModelOutput, Role, ToolCall, ToolSpec};

/// Built-in deterministic demo model wired to local tools (`list_files`, `find_files`, `grep_files`, `read_file`, `write_file`, `current_time`).
pub struct DemoModel {
    next_call_id: usize,
}

impl DemoModel {
    pub fn new() -> Self {
        Self { next_call_id: 1 }
    }

    fn next_id(&mut self) -> String {
        let id = format!("call_{}", self.next_call_id);
        self.next_call_id += 1;
        id
    }
}

impl Default for DemoModel {
    fn default() -> Self {
        Self::new()
    }
}

impl Model for DemoModel {
    fn context_window(&self) -> Option<usize> {
        Some(16_384)
    }

    fn supports_llm_compaction(&self) -> bool {
        false
    }

    fn generate(
        &mut self,
        messages: &[Message],
        _tools: &[ToolSpec],
    ) -> Result<ModelOutput, String> {
        let last = messages.last().ok_or_else(|| "empty history".to_string())?;

        if last.role == Role::Tool {
            return Ok(ModelOutput::text(last.content.clone()));
        }

        let input = last.content.trim();
        if input == "time" {
            return Ok(ModelOutput::with_tools(
                "",
                vec![ToolCall {
                    id: self.next_id(),
                    name: "current_time".to_string(),
                    args: String::new(),
                }],
            ));
        }

        if let Some(pattern) = input.strip_prefix("find ") {
            return Ok(ModelOutput::with_tools(
                "",
                vec![ToolCall {
                    id: self.next_id(),
                    name: "find_files".to_string(),
                    args: pattern.trim().to_string(),
                }],
            ));
        }

        if let Some(query) = input.strip_prefix("grep ") {
            return Ok(ModelOutput::with_tools(
                "",
                vec![ToolCall {
                    id: self.next_id(),
                    name: "grep_files".to_string(),
                    args: query.trim().to_string(),
                }],
            ));
        }

        if input == "ls" || input.starts_with("ls ") {
            let subdir = input.strip_prefix("ls").unwrap_or("").trim().to_string();
            return Ok(ModelOutput::with_tools(
                "",
                vec![ToolCall {
                    id: self.next_id(),
                    name: "list_files".to_string(),
                    args: subdir,
                }],
            ));
        }

        if let Some(path) = input.strip_prefix("read ") {
            return Ok(ModelOutput::with_tools(
                "",
                vec![ToolCall {
                    id: self.next_id(),
                    name: "read_file".to_string(),
                    args: path.trim().to_string(),
                }],
            ));
        }

        if let Some(rest) = input.strip_prefix("write ") {
            let parts = rest.trim().split_once(' ');
            if let Some((path, content)) = parts {
                return Ok(ModelOutput::with_tools(
                    "",
                    vec![ToolCall {
                        id: self.next_id(),
                        name: "write_file".to_string(),
                        args: format!("{}\n{}", path.trim(), content),
                    }],
                ));
            }
        }

        Ok(ModelOutput::text(format!(
            "[demo] received: {input}\nTry: 'ls', 'find *.rs', 'grep Athena', 'read Cargo.toml', 'write .athena-note.txt hello', 'time'"
        )))
    }
}
