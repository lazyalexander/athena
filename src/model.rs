use crate::types::{Message, ModelOutput, ToolSpec};

/// Minimal LLM backend contract.
/// Concrete HTTP providers (OpenAI, Anthropic, Ollama, etc.) implement this trait.
pub trait Model {
    fn generate(&mut self, messages: &[Message], tools: &[ToolSpec])
    -> Result<ModelOutput, String>;
}
