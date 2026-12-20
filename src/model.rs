use crate::types::{Message, ModelOutput, ToolSpec};

/// Minimal LLM backend contract.
/// Concrete HTTP providers (Ollama, OpenAI, DeepSeek, etc.) implement this trait.
pub trait Model {
    fn generate(&mut self, messages: &[Message], tools: &[ToolSpec])
    -> Result<ModelOutput, String>;

    /// Optional active `(provider_id, model_name)` metadata for runtime introspection.
    fn model_label(&self) -> Option<(String, String)> {
        None
    }

    /// Optional runtime provider/model switching hook (implemented by `SwitchableModel`).
    fn switch_model(
        &mut self,
        _provider: &str,
        _model: Option<&str>,
    ) -> Result<(String, String), String> {
        Err("model switching is not supported by this backend".to_string())
    }
}
