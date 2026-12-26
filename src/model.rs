use crate::types::{Message, ModelOutput, StreamDeltaKind, ToolSpec};

/// Callback queried by streaming model backends to abort long-running requests promptly.
pub type CancelCheck<'a> = &'a dyn Fn() -> bool;

/// Callback receiving incremental text or reasoning chunks emitted during streaming generation.
pub type StreamSink<'a> = &'a mut dyn FnMut(StreamDeltaKind, &str);

/// Minimal LLM backend contract.
/// Concrete HTTP providers (Ollama, Anthropic, OpenAI, DeepSeek, etc.) implement this trait.
pub trait Model {
    fn generate(&mut self, messages: &[Message], tools: &[ToolSpec])
    -> Result<ModelOutput, String>;

    /// Variant supporting an explicit output token limit (used e.g. for bounded compaction).
    fn generate_with_limit(
        &mut self,
        messages: &[Message],
        tools: &[ToolSpec],
        _max_output_tokens: Option<usize>,
    ) -> Result<ModelOutput, String> {
        self.generate(messages, tools)
    }

    /// Streaming variant emitting incremental text/reasoning deltas while supporting cancellation.
    /// Defaults to non-streaming `generate_with_limit` without emitting synthetic deltas so
    /// scripted/non-streaming backends preserve their exact event sequence.
    fn generate_stream(
        &mut self,
        messages: &[Message],
        tools: &[ToolSpec],
        max_output_tokens: Option<usize>,
        _is_cancelled: CancelCheck<'_>,
        _on_delta: StreamSink<'_>,
    ) -> Result<ModelOutput, String> {
        self.generate_with_limit(messages, tools, max_output_tokens)
    }

    /// Optional context window budget in tokens for the active model.
    fn context_window(&self) -> Option<usize> {
        None
    }

    /// Whether this backend can perform real LLM summarization (false for scripted/demo stubs).
    fn supports_llm_compaction(&self) -> bool {
        true
    }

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

    /// Optional stable session/thread routing key for provider-side KV prompt caching
    /// (e.g. OpenAI `prompt_cache_key`).
    fn set_cache_key(&mut self, _key: &str) {}
}

impl Model for Box<dyn Model + Send> {
    fn generate(
        &mut self,
        messages: &[Message],
        tools: &[ToolSpec],
    ) -> Result<ModelOutput, String> {
        (**self).generate(messages, tools)
    }

    fn generate_with_limit(
        &mut self,
        messages: &[Message],
        tools: &[ToolSpec],
        max_output_tokens: Option<usize>,
    ) -> Result<ModelOutput, String> {
        (**self).generate_with_limit(messages, tools, max_output_tokens)
    }

    fn generate_stream(
        &mut self,
        messages: &[Message],
        tools: &[ToolSpec],
        max_output_tokens: Option<usize>,
        is_cancelled: CancelCheck<'_>,
        on_delta: StreamSink<'_>,
    ) -> Result<ModelOutput, String> {
        (**self).generate_stream(messages, tools, max_output_tokens, is_cancelled, on_delta)
    }

    fn context_window(&self) -> Option<usize> {
        (**self).context_window()
    }

    fn supports_llm_compaction(&self) -> bool {
        (**self).supports_llm_compaction()
    }

    fn model_label(&self) -> Option<(String, String)> {
        (**self).model_label()
    }

    fn switch_model(
        &mut self,
        provider: &str,
        model: Option<&str>,
    ) -> Result<(String, String), String> {
        (**self).switch_model(provider, model)
    }

    fn set_cache_key(&mut self, key: &str) {
        (**self).set_cache_key(key);
    }
}
