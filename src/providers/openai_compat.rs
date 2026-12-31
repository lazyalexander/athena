use std::collections::BTreeMap;
use std::time::Duration;

use serde_json::{Value, json};

use crate::model::{CancelCheck, Model, StreamSink};
use crate::providers::http::{
    RetryPolicy, format_provider_http_error, post_json_with_retry, read_sse_stream,
};
use crate::types::{Message, ModelOutput, Role, StreamDeltaKind, TokenUsage, ToolCall, ToolSpec};

/// Client for OpenAI Chat Completions (`/chat/completions`) and compatible APIs (e.g. DeepSeek).
pub struct OpenAICompatModel {
    provider_id: String,
    base_url: String,
    api_key: String,
    model: String,
    context_window_override: Option<usize>,
    prompt_cache_key: Option<String>,
    retry_policy: RetryPolicy,
    http: ureq::Agent,
    next_call_id: usize,
}

impl OpenAICompatModel {
    pub fn new(
        provider_id: impl Into<String>,
        base_url: impl Into<String>,
        api_key: impl Into<String>,
        model: impl Into<String>,
    ) -> Result<Self, String> {
        let provider_id = provider_id.into();
        let api_key = api_key.into();
        if api_key.trim().is_empty() {
            return Err(format!("provider '{provider_id}' requires an API key"));
        }
        Self::new_with_optional_key(provider_id, base_url, api_key, model)
    }

    /// Creates an OpenAI-compatible client permitting empty keys (for local servers like vLLM/LM Studio).
    pub fn new_with_optional_key(
        provider_id: impl Into<String>,
        base_url: impl Into<String>,
        api_key: impl Into<String>,
        model: impl Into<String>,
    ) -> Result<Self, String> {
        let provider_id = provider_id.into();
        let api_key = api_key.into().trim().to_string();
        let base_url = base_url.into().trim().trim_end_matches('/').to_string();
        if base_url.is_empty() {
            return Err(format!("provider '{provider_id}' requires a base_url"));
        }
        let model = model.into();

        let config = ureq::Agent::config_builder()
            .timeout_global(Some(Duration::from_secs(300)))
            .http_status_as_error(false)
            .build();

        Ok(Self {
            provider_id,
            base_url,
            api_key,
            model,
            context_window_override: None,
            prompt_cache_key: None,
            retry_policy: RetryPolicy::from_env(),
            http: config.into(),
            next_call_id: 1,
        })
    }

    pub fn with_context_window(mut self, context_window: Option<usize>) -> Self {
        self.context_window_override = context_window.filter(|w| *w >= 1024);
        self
    }

    pub fn with_cache_key(mut self, key: impl Into<String>) -> Self {
        self.set_cache_key(&key.into());
        self
    }

    pub fn with_retry_policy(mut self, policy: RetryPolicy) -> Self {
        self.retry_policy = policy;
        self
    }

    fn needs_reasoning_echo(&self) -> bool {
        self.provider_id == "deepseek" && self.model.to_ascii_lowercase().contains("reasoner")
    }
}

impl Model for OpenAICompatModel {
    fn generate(
        &mut self,
        messages: &[Message],
        tools: &[ToolSpec],
    ) -> Result<ModelOutput, String> {
        self.generate_with_limit(messages, tools, None)
    }

    fn generate_with_limit(
        &mut self,
        messages: &[Message],
        tools: &[ToolSpec],
        max_output_tokens: Option<usize>,
    ) -> Result<ModelOutput, String> {
        let url = format!("{}/chat/completions", self.base_url);
        let cache_key = if self.provider_id == "openai" {
            self.prompt_cache_key.as_deref()
        } else {
            None
        };
        let payload = build_openai_request_full(
            &self.model,
            messages,
            tools,
            max_output_tokens,
            cache_key,
            false,
            false,
            self.needs_reasoning_echo(),
        );
        let body = serde_json::to_string(&payload)
            .map_err(|e| format!("failed to encode request: {e}"))?;
        let auth_header = if self.api_key.is_empty() {
            None
        } else {
            Some(format!("Bearer {}", self.api_key))
        };
        let mut header_vec = Vec::new();
        if let Some(ref auth) = auth_header {
            header_vec.push(("Authorization", auth.as_str()));
        }

        let mut resp = post_json_with_retry(
            &self.http,
            &self.provider_id,
            &url,
            &header_vec,
            &body,
            &self.retry_policy,
            &|| false,
        )?;
        let text = resp
            .body_mut()
            .read_to_string()
            .map_err(|e| format!("{} failed reading response: {e}", self.provider_id))?;

        parse_openai_response_with_counter(&text, &mut self.next_call_id)
    }

    fn generate_stream(
        &mut self,
        messages: &[Message],
        tools: &[ToolSpec],
        max_output_tokens: Option<usize>,
        is_cancelled: CancelCheck<'_>,
        on_delta: StreamSink<'_>,
    ) -> Result<ModelOutput, String> {
        let url = format!("{}/chat/completions", self.base_url);
        let cache_key = if self.provider_id == "openai" {
            self.prompt_cache_key.as_deref()
        } else {
            None
        };
        let auth_header = if self.api_key.is_empty() {
            None
        } else {
            Some(format!("Bearer {}", self.api_key))
        };
        let mut header_vec = Vec::new();
        if let Some(ref auth) = auth_header {
            header_vec.push(("Authorization", auth.as_str()));
        }
        let force_reasoning_echo = self.needs_reasoning_echo();

        let send_stream = |include_stream_options: bool| -> Result<ureq::http::Response<ureq::Body>, String> {
            let payload = build_openai_request_full(
                &self.model,
                messages,
                tools,
                max_output_tokens,
                cache_key,
                true,
                include_stream_options,
                force_reasoning_echo,
            );
            let body = serde_json::to_string(&payload)
                .map_err(|e| format!("failed to encode request: {e}"))?;
            post_json_with_retry(
                &self.http,
                &self.provider_id,
                &url,
                &header_vec,
                &body,
                &self.retry_policy,
                is_cancelled,
            )
        };

        let mut resp = match send_stream(true) {
            Ok(r) => r,
            Err(err)
                if err.contains("HTTP 400")
                    && err.to_ascii_lowercase().contains("stream_options") =>
            {
                send_stream(false)?
            }
            Err(err) => return Err(err),
        };

        let content_type = resp
            .headers()
            .get("content-type")
            .and_then(|v| v.to_str().ok())
            .unwrap_or("")
            .to_ascii_lowercase();

        if !content_type.contains("text/event-stream") {
            let text = resp
                .body_mut()
                .read_to_string()
                .map_err(|e| format!("{} failed reading response: {e}", self.provider_id))?;
            let out = parse_openai_response_with_counter(&text, &mut self.next_call_id)?;
            if let Some(r) = &out.reasoning
                && !r.is_empty()
            {
                on_delta(StreamDeltaKind::Reasoning, r);
            }
            if !out.text.is_empty() {
                on_delta(StreamDeltaKind::Text, &out.text);
            }
            return Ok(out);
        }

        let reader = resp.body_mut().as_reader();
        parse_openai_sse_stream(reader, is_cancelled, on_delta, &mut self.next_call_id)
    }

    fn context_window(&self) -> Option<usize> {
        if let Some(w) = self.context_window_override {
            return Some(w);
        }
        Some(infer_openai_compat_context_window(
            &self.provider_id,
            &self.model,
        ))
    }

    fn set_cache_key(&mut self, key: &str) {
        let trimmed = key.trim();
        self.prompt_cache_key = if trimmed.is_empty() {
            None
        } else {
            Some(trimmed.to_string())
        };
    }
}

fn infer_openai_compat_context_window(provider_id: &str, model: &str) -> usize {
    let lower = model.to_ascii_lowercase();
    if lower.contains("gpt-4.1") || provider_id == "deepseek" || lower.contains("deepseek") {
        128_000
    } else {
        64_000
    }
}

pub fn build_openai_request(model: &str, messages: &[Message], tools: &[ToolSpec]) -> Value {
    build_openai_request_with_limit(model, messages, tools, None)
}

pub fn build_openai_request_with_limit(
    model: &str,
    messages: &[Message],
    tools: &[ToolSpec],
    max_output_tokens: Option<usize>,
) -> Value {
    build_openai_request_with_options(model, messages, tools, max_output_tokens, None)
}

pub fn build_openai_request_with_options(
    model: &str,
    messages: &[Message],
    tools: &[ToolSpec],
    max_output_tokens: Option<usize>,
    prompt_cache_key: Option<&str>,
) -> Value {
    build_openai_request_full(
        model,
        messages,
        tools,
        max_output_tokens,
        prompt_cache_key,
        false,
        false,
        false,
    )
}

#[allow(clippy::too_many_arguments)]
pub fn build_openai_request_full(
    model: &str,
    messages: &[Message],
    tools: &[ToolSpec],
    max_output_tokens: Option<usize>,
    prompt_cache_key: Option<&str>,
    stream: bool,
    include_stream_options: bool,
    force_active_reasoning_content: bool,
) -> Value {
    // DeepSeek requires `reasoning_content` echoed back on assistant tool-call turns within the
    // *active* turn (after the latest User message) and stripped from earlier completed turns.
    let last_user_idx = messages.iter().rposition(|m| m.role == Role::User);

    let encoded_msgs: Vec<Value> = messages
        .iter()
        .enumerate()
        .map(|(idx, msg)| match msg.role {
            Role::System => json!({ "role": "system", "content": msg.content }),
            Role::User => json!({ "role": "user", "content": msg.content }),
            Role::Assistant => {
                let in_active_turn = match last_user_idx {
                    Some(lu) => idx > lu,
                    None => true,
                };
                let mut obj = if msg.tool_calls.is_empty() {
                    json!({ "role": "assistant", "content": msg.content })
                } else {
                    let calls: Vec<Value> = msg
                        .tool_calls
                        .iter()
                        .map(|c| {
                            json!({
                                "id": c.id,
                                "type": "function",
                                "function": {
                                    "name": c.name,
                                    "arguments": normalize_json_args(&c.args)
                                }
                            })
                        })
                        .collect();
                    let content = if msg.content.is_empty() {
                        Value::Null
                    } else {
                        Value::String(msg.content.clone())
                    };
                    json!({
                        "role": "assistant",
                        "content": content,
                        "tool_calls": calls
                    })
                };
                if in_active_turn {
                    if let Some(reasoning) = &msg.reasoning {
                        obj["reasoning_content"] = json!(reasoning);
                    } else if force_active_reasoning_content {
                        obj["reasoning_content"] = json!("");
                    }
                }
                obj
            }
            Role::Tool => json!({
                "role": "tool",
                "tool_call_id": msg.tool_call_id.clone().unwrap_or_default(),
                "content": msg.content
            }),
        })
        .collect();

    let mut req = json!({
        "model": model,
        "messages": encoded_msgs
    });
    if stream {
        req["stream"] = json!(true);
        if include_stream_options {
            req["stream_options"] = json!({ "include_usage": true });
        }
    }
    if let Some(limit) = max_output_tokens {
        req["max_tokens"] = json!(limit);
    }
    if let Some(key) = prompt_cache_key.map(str::trim).filter(|s| !s.is_empty()) {
        req["prompt_cache_key"] = json!(key);
    }

    if !tools.is_empty() {
        let encoded_tools: Vec<Value> = tools
            .iter()
            .map(|t| {
                let params: Value = serde_json::from_str(&t.parameters)
                    .unwrap_or_else(|_| json!({ "type": "object", "properties": {} }));
                json!({
                    "type": "function",
                    "function": {
                        "name": t.name,
                        "description": t.description,
                        "parameters": params
                    }
                })
            })
            .collect();
        req["tools"] = Value::Array(encoded_tools);
    }

    req
}

#[derive(Default)]
struct StreamToolCallAcc {
    id: String,
    name: String,
    args: String,
}

/// Parses an OpenAI/DeepSeek Chat Completions SSE stream, emitting incremental deltas.
pub fn parse_openai_sse_stream<R: std::io::Read>(
    reader: R,
    is_cancelled: CancelCheck<'_>,
    on_delta: StreamSink<'_>,
    next_call_id: &mut usize,
) -> Result<ModelOutput, String> {
    let mut text_buf = String::new();
    let mut reasoning_buf = String::new();
    let mut tool_accs: BTreeMap<usize, StreamToolCallAcc> = BTreeMap::new();
    let mut usage: Option<TokenUsage> = None;

    read_sse_stream(reader, is_cancelled, |_event_name, data| {
        let trimmed = data.trim();
        if trimmed.is_empty() {
            return Ok(true);
        }
        if trimmed == "[DONE]" {
            return Ok(false);
        }

        let val: Value = serde_json::from_str(trimmed)
            .map_err(|e| format!("invalid SSE JSON from OpenAI-compatible provider: {e}"))?;

        if let Some(err_val) = val.get("error") {
            let msg = err_val
                .get("message")
                .and_then(Value::as_str)
                .or_else(|| err_val.as_str())
                .unwrap_or("stream error");
            return Err(format!("provider stream error: {msg}"));
        }

        if let Some(u) = parse_openai_usage(&val) {
            usage = Some(u);
        }

        let Some(delta) = val
            .get("choices")
            .and_then(Value::as_array)
            .and_then(|arr| arr.first())
            .and_then(|c| c.get("delta"))
        else {
            return Ok(true);
        };

        if let Some(r_chunk) = extract_reasoning_text(delta)
            && !r_chunk.is_empty()
        {
            reasoning_buf.push_str(&r_chunk);
            on_delta(StreamDeltaKind::Reasoning, &r_chunk);
        }

        if let Some(c_chunk) = extract_content_text(delta.get("content"))
            && !c_chunk.is_empty()
        {
            text_buf.push_str(&c_chunk);
            on_delta(StreamDeltaKind::Text, &c_chunk);
        }

        if let Some(calls) = delta.get("tool_calls").and_then(Value::as_array) {
            for (pos, call) in calls.iter().enumerate() {
                let idx = call
                    .get("index")
                    .and_then(Value::as_u64)
                    .map(|v| v as usize)
                    .unwrap_or(pos);
                let acc = tool_accs.entry(idx).or_default();
                if let Some(id) = call.get("id").and_then(Value::as_str)
                    && !id.trim().is_empty()
                {
                    acc.id = id.to_string();
                }
                if let Some(func) = call.get("function") {
                    if let Some(name) = func.get("name").and_then(Value::as_str)
                        && !name.is_empty()
                    {
                        acc.name.push_str(name);
                    }
                    match func.get("arguments") {
                        Some(Value::String(s)) => acc.args.push_str(s),
                        Some(Value::Null) | None => {}
                        Some(other) => {
                            if let Ok(s) = serde_json::to_string(other) {
                                acc.args.push_str(&s);
                            }
                        }
                    }
                }
            }
        }

        Ok(true)
    })?;

    let mut tool_calls = Vec::with_capacity(tool_accs.len());
    for (_, acc) in tool_accs {
        if acc.name.is_empty() {
            continue;
        }
        let id = if acc.id.trim().is_empty() {
            let seq = *next_call_id;
            *next_call_id += 1;
            format!("call_{seq}")
        } else {
            acc.id
        };
        let args = if acc.args.trim().is_empty() {
            "{}".to_string()
        } else {
            acc.args
        };
        tool_calls.push(ToolCall { id, name: acc.name, args });
    }

    let reasoning = if reasoning_buf.is_empty() {
        None
    } else {
        Some(reasoning_buf)
    };

    Ok(ModelOutput {
        text: text_buf,
        tool_calls,
        usage,
        reasoning,
        reasoning_signature: None,
    })
}

pub fn parse_openai_response(raw: &str) -> Result<ModelOutput, String> {
    let mut seq = 1usize;
    parse_openai_response_with_counter(raw, &mut seq)
}

pub fn parse_openai_response_with_counter(
    raw: &str,
    next_call_id: &mut usize,
) -> Result<ModelOutput, String> {
    let val: Value = serde_json::from_str(raw)
        .map_err(|e| format!("invalid JSON from OpenAI-compatible provider: {e}"))?;

    let message = val
        .get("choices")
        .and_then(Value::as_array)
        .and_then(|arr| arr.first())
        .and_then(|c| c.get("message"))
        .ok_or_else(|| "missing choices[0].message in provider response".to_string())?;

    let text = extract_content_text(message.get("content")).unwrap_or_default();
    let reasoning = extract_reasoning_text(message).filter(|s| !s.is_empty());

    let mut tool_calls = Vec::new();
    if let Some(calls) = message.get("tool_calls").and_then(Value::as_array) {
        for call in calls {
            let id = call
                .get("id")
                .and_then(Value::as_str)
                .filter(|s| !s.trim().is_empty())
                .map(ToString::to_string)
                .unwrap_or_else(|| {
                    let seq = *next_call_id;
                    *next_call_id += 1;
                    format!("call_{seq}")
                });
            let func = call
                .get("function")
                .ok_or_else(|| "missing function object in tool_call".to_string())?;
            let name = func
                .get("name")
                .and_then(Value::as_str)
                .ok_or_else(|| "missing function.name in tool_call".to_string())?
                .to_string();
            let args = match func.get("arguments") {
                Some(Value::String(s)) => s.clone(),
                Some(Value::Null) | None => "{}".to_string(),
                Some(other) => serde_json::to_string(other).unwrap_or_else(|_| "{}".to_string()),
            };
            tool_calls.push(ToolCall { id, name, args });
        }
    }

    let usage = parse_openai_usage(&val);

    Ok(ModelOutput {
        text,
        tool_calls,
        usage,
        reasoning,
        reasoning_signature: None,
    })
}

fn extract_content_text(content: Option<&Value>) -> Option<String> {
    match content {
        Some(Value::String(s)) => Some(s.clone()),
        Some(Value::Array(parts)) => {
            let joined = parts
                .iter()
                .filter_map(|p| p.as_str().or_else(|| p.get("text").and_then(Value::as_str)))
                .collect::<Vec<_>>()
                .join("");
            Some(joined)
        }
        _ => None,
    }
}

fn extract_reasoning_text(obj: &Value) -> Option<String> {
    obj.get("reasoning_content")
        .or_else(|| obj.get("reasoning"))
        .and_then(Value::as_str)
        .map(ToString::to_string)
}

fn parse_openai_usage(val: &Value) -> Option<TokenUsage> {
    let usage = val.get("usage")?;
    let prompt_tokens = usage.get("prompt_tokens").and_then(Value::as_u64)?;
    let completion_tokens = usage
        .get("completion_tokens")
        .and_then(Value::as_u64)
        .unwrap_or(0);
    // DeepSeek exposes both `prompt_cache_hit_tokens` and `prompt_tokens_details.cached_tokens`;
    // OpenAI Chat Completions exposes `prompt_tokens_details.cached_tokens`.
    let cached_tokens = usage
        .get("prompt_cache_hit_tokens")
        .and_then(Value::as_u64)
        .or_else(|| {
            usage
                .get("prompt_tokens_details")
                .and_then(|d| d.get("cached_tokens"))
                .and_then(Value::as_u64)
        })
        .unwrap_or(0)
        .min(prompt_tokens);
    Some(TokenUsage {
        prompt_tokens,
        cached_tokens,
        completion_tokens,
    })
}

fn normalize_json_args(args: &str) -> String {
    let trimmed = args.trim();
    if trimmed.is_empty() {
        return "{}".to_string();
    }
    if serde_json::from_str::<Value>(trimmed).is_ok() {
        return trimmed.to_string();
    }
    json!({ "input": args }).to_string()
}

#[allow(dead_code)]
fn format_http_error(provider_id: &str, status: u16, body: &str) -> String {
    format_provider_http_error(provider_id, status, body)
}
