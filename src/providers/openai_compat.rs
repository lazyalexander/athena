use std::time::Duration;

use serde_json::{Value, json};

use crate::model::Model;
use crate::types::{Message, ModelOutput, Role, TokenUsage, ToolCall, ToolSpec};

/// Client for OpenAI Chat Completions (`/chat/completions`) and compatible APIs (e.g. DeepSeek).
pub struct OpenAICompatModel {
    provider_id: String,
    base_url: String,
    api_key: String,
    model: String,
    prompt_cache_key: Option<String>,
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
        let base_url = base_url.into().trim_end_matches('/').to_string();
        let model = model.into();

        let config = ureq::Agent::config_builder()
            .timeout_global(Some(Duration::from_secs(120)))
            .http_status_as_error(false)
            .build();

        Ok(Self {
            provider_id,
            base_url,
            api_key,
            model,
            prompt_cache_key: None,
            http: config.into(),
            next_call_id: 1,
        })
    }

    pub fn with_cache_key(mut self, key: impl Into<String>) -> Self {
        self.set_cache_key(&key.into());
        self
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
        let payload = build_openai_request_with_options(
            &self.model,
            messages,
            tools,
            max_output_tokens,
            cache_key,
        );
        let body = serde_json::to_string(&payload)
            .map_err(|e| format!("failed to encode request: {e}"))?;

        let mut resp = self
            .http
            .post(&url)
            .header("Content-Type", "application/json")
            .header("Authorization", &format!("Bearer {}", self.api_key))
            .send(&body)
            .map_err(|e| format!("{} request failed: {e}", self.provider_id))?;

        let status = resp.status().as_u16();
        let text = resp
            .body_mut()
            .read_to_string()
            .map_err(|e| format!("{} failed reading response: {e}", self.provider_id))?;

        if status >= 400 {
            return Err(format_http_error(&self.provider_id, status, &text));
        }

        parse_openai_response_with_counter(&text, &mut self.next_call_id)
    }

    fn context_window(&self) -> Option<usize> {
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

fn infer_openai_compat_context_window(_provider_id: &str, model: &str) -> usize {
    let lower = model.to_ascii_lowercase();
    if lower.contains("gpt-4.1") {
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
    let encoded_msgs: Vec<Value> = messages
        .iter()
        .map(|msg| match msg.role {
            Role::System => json!({ "role": "system", "content": msg.content }),
            Role::User => json!({ "role": "user", "content": msg.content }),
            Role::Assistant => {
                if msg.tool_calls.is_empty() {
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
                }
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

    let text = match message.get("content") {
        Some(Value::String(s)) => s.clone(),
        Some(Value::Array(parts)) => parts
            .iter()
            .filter_map(|p| p.as_str().or_else(|| p.get("text").and_then(Value::as_str)))
            .collect::<Vec<_>>()
            .join(""),
        _ => String::new(),
    };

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
    })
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

fn format_http_error(provider_id: &str, status: u16, body: &str) -> String {
    if let Ok(val) = serde_json::from_str::<Value>(body)
        && let Some(msg) = val
            .get("error")
            .and_then(|e| e.get("message"))
            .and_then(Value::as_str)
    {
        return format!("{provider_id} HTTP {status}: {msg}");
    }
    let preview: String = body.chars().take(200).collect();
    format!("{provider_id} HTTP {status}: {preview}")
}
