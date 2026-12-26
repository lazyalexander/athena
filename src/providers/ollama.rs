use std::env;
use std::io::{BufRead, BufReader, Read};
use std::time::Duration;

use serde_json::{Value, json};

use crate::model::{CancelCheck, Model, StreamSink};
use crate::providers::http::{CANCELLED_ERR, RetryPolicy, post_json_with_retry};
use crate::types::{Message, ModelOutput, Role, StreamDeltaKind, TokenUsage, ToolCall, ToolSpec};

/// Local Ollama provider using `/api/chat` and `/api/tags`.
pub struct OllamaModel {
    host: String,
    model: String,
    think: Option<bool>,
    retry_policy: RetryPolicy,
    next_call_id: usize,
    http: ureq::Agent,
}

impl OllamaModel {
    pub fn new(host: impl Into<String>, model: impl Into<String>) -> Self {
        let host = host.into().trim_end_matches('/').to_string();
        let model = model.into();
        let think = infer_ollama_think(&model);
        let config = ureq::Agent::config_builder()
            .timeout_global(Some(Duration::from_secs(300)))
            .http_status_as_error(false)
            .build();
        Self {
            host,
            model,
            think,
            retry_policy: RetryPolicy::from_env(),
            next_call_id: 1,
            http: config.into(),
        }
    }

    pub fn with_think(mut self, think: Option<bool>) -> Self {
        self.think = think;
        self
    }

    pub fn with_retry_policy(mut self, policy: RetryPolicy) -> Self {
        self.retry_policy = policy;
        self
    }

    fn effective_think(&self, tools: &[ToolSpec], max_output_tokens: Option<usize>) -> Option<bool> {
        // Skip thinking during bounded compaction calls so tokens go straight to the summary.
        if max_output_tokens.is_some() && tools.is_empty() {
            None
        } else {
            self.think
        }
    }
}

fn infer_ollama_think(model: &str) -> Option<bool> {
    if let Ok(raw) = env::var("OLLAMA_THINK").or_else(|_| env::var("ATHENA_THINKING")) {
        match raw.trim().to_ascii_lowercase().as_str() {
            "1" | "true" | "on" | "yes" => return Some(true),
            "0" | "false" | "off" | "no" => return Some(false),
            _ => {}
        }
    }
    let lower = model.to_ascii_lowercase();
    if lower.contains("qwen3")
        || lower.contains("qwq")
        || lower.contains("deepseek-r1")
        || lower.contains("gpt-oss")
        || lower.contains("think")
        || lower.contains("reasoner")
        || lower.ends_with(":r1")
        || lower.contains("-r1")
    {
        Some(true)
    } else {
        None
    }
}

fn is_think_unsupported_error(err: &str) -> bool {
    err.contains("HTTP 400") && err.to_ascii_lowercase().contains("think")
}

impl Model for OllamaModel {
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
        let url = format!("{}/api/chat", self.host);
        let initial_think = self.effective_think(tools, max_output_tokens);

        let send_once = |think: Option<bool>| -> Result<ureq::http::Response<ureq::Body>, String> {
            let payload = build_ollama_request_with_options(
                &self.model,
                messages,
                tools,
                max_output_tokens,
                false,
                think,
            );
            let body = serde_json::to_string(&payload)
                .map_err(|e| format!("failed to encode ollama request: {e}"))?;
            post_json_with_retry(
                &self.http,
                "ollama",
                &url,
                &[],
                &body,
                &self.retry_policy,
                &|| false,
            )
        };

        let mut resp = match send_once(initial_think) {
            Ok(r) => r,
            Err(err) if initial_think.is_some() && is_think_unsupported_error(&err) => {
                send_once(None)?
            }
            Err(err) => return Err(err),
        };

        let text = resp
            .body_mut()
            .read_to_string()
            .map_err(|e| format!("ollama failed reading response: {e}"))?;

        parse_ollama_response(&text, &mut self.next_call_id)
    }

    fn generate_stream(
        &mut self,
        messages: &[Message],
        tools: &[ToolSpec],
        max_output_tokens: Option<usize>,
        is_cancelled: CancelCheck<'_>,
        on_delta: StreamSink<'_>,
    ) -> Result<ModelOutput, String> {
        let url = format!("{}/api/chat", self.host);
        let initial_think = self.effective_think(tools, max_output_tokens);

        let send_once = |think: Option<bool>| -> Result<ureq::http::Response<ureq::Body>, String> {
            let payload = build_ollama_request_with_options(
                &self.model,
                messages,
                tools,
                max_output_tokens,
                true,
                think,
            );
            let body = serde_json::to_string(&payload)
                .map_err(|e| format!("failed to encode ollama request: {e}"))?;
            post_json_with_retry(
                &self.http,
                "ollama",
                &url,
                &[],
                &body,
                &self.retry_policy,
                is_cancelled,
            )
        };

        let mut resp = match send_once(initial_think) {
            Ok(r) => r,
            Err(err) if initial_think.is_some() && is_think_unsupported_error(&err) => {
                send_once(None)?
            }
            Err(err) => return Err(err),
        };

        let reader = resp.body_mut().as_reader();
        parse_ollama_ndjson_stream(reader, is_cancelled, on_delta, &mut self.next_call_id)
    }

    fn context_window(&self) -> Option<usize> {
        Some(infer_ollama_context_window(&self.model))
    }
}

fn infer_ollama_context_window(model: &str) -> usize {
    if let Ok(raw) = std::env::var("OLLAMA_CONTEXT_WINDOW")
        && let Ok(parsed) = raw.trim().parse::<usize>()
        && parsed >= 1024
    {
        return parsed;
    }
    let lower = model.to_ascii_lowercase();
    if lower.contains("qwen3")
        || lower.contains("llama3.1")
        || lower.contains("llama3.2")
        || lower.contains("gemma3")
    {
        32_768
    } else {
        16_384
    }
}

/// Queries `GET {host}/api/tags` with a short timeout to discover installed local models.
pub fn list_installed_models(host: &str) -> Result<Vec<String>, String> {
    let url = format!("{}/api/tags", host.trim_end_matches('/'));
    let config = ureq::Agent::config_builder()
        .timeout_global(Some(Duration::from_millis(600)))
        .http_status_as_error(false)
        .build();
    let http: ureq::Agent = config.into();

    let mut resp = http
        .get(&url)
        .call()
        .map_err(|e| format!("ollama tags failed: {e}"))?;
    if resp.status().as_u16() >= 400 {
        return Err(format!("ollama tags HTTP {}", resp.status().as_u16()));
    }
    let body = resp
        .body_mut()
        .read_to_string()
        .map_err(|e| format!("ollama tags read error: {e}"))?;
    let val: Value =
        serde_json::from_str(&body).map_err(|e| format!("invalid ollama tags JSON: {e}"))?;

    let mut models = Vec::new();
    if let Some(arr) = val.get("models").and_then(Value::as_array) {
        for item in arr {
            if let Some(name) = item.get("name").and_then(Value::as_str) {
                models.push(name.to_string());
            }
        }
    }
    Ok(models)
}

pub fn build_ollama_request(model: &str, messages: &[Message], tools: &[ToolSpec]) -> Value {
    build_ollama_request_with_limit(model, messages, tools, None)
}

pub fn build_ollama_request_with_limit(
    model: &str,
    messages: &[Message],
    tools: &[ToolSpec],
    max_output_tokens: Option<usize>,
) -> Value {
    build_ollama_request_with_options(model, messages, tools, max_output_tokens, false, Some(false))
}

pub fn build_ollama_request_with_options(
    model: &str,
    messages: &[Message],
    tools: &[ToolSpec],
    max_output_tokens: Option<usize>,
    stream: bool,
    think: Option<bool>,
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
                            let args_val: Value = match serde_json::from_str::<Value>(&c.args) {
                                Ok(Value::Object(map)) => Value::Object(map),
                                Ok(Value::Null) => json!({}),
                                _ if c.args.trim().is_empty() => json!({}),
                                _ => json!({ "input": c.args }),
                            };
                            json!({
                                "function": {
                                    "name": c.name,
                                    "arguments": args_val
                                }
                            })
                        })
                        .collect();
                    json!({
                        "role": "assistant",
                        "content": msg.content,
                        "tool_calls": calls
                    })
                }
            }
            Role::Tool => json!({
                "role": "tool",
                "tool_name": msg.tool_name.clone().unwrap_or_default(),
                "content": msg.content
            }),
        })
        .collect();

    let mut req = json!({
        "model": model,
        "stream": stream,
        "messages": encoded_msgs
    });
    if let Some(think_flag) = think {
        req["think"] = json!(think_flag);
    }
    if let Some(limit) = max_output_tokens {
        req["options"] = json!({ "num_predict": limit });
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

/// Parses an Ollama `/api/chat` NDJSON stream, emitting incremental thinking and text deltas.
pub fn parse_ollama_ndjson_stream<R: Read>(
    reader: R,
    is_cancelled: CancelCheck<'_>,
    on_delta: StreamSink<'_>,
    next_call_id: &mut usize,
) -> Result<ModelOutput, String> {
    let mut buf_reader = BufReader::new(reader);
    let mut line = String::new();
    let mut text_buf = String::new();
    let mut reasoning_buf = String::new();
    let mut tool_calls: Vec<ToolCall> = Vec::new();
    let mut usage: Option<TokenUsage> = None;

    loop {
        if is_cancelled() {
            return Err(CANCELLED_ERR.to_string());
        }
        line.clear();
        let n = buf_reader
            .read_line(&mut line)
            .map_err(|e| format!("ollama stream read error: {e}"))?;
        if is_cancelled() {
            return Err(CANCELLED_ERR.to_string());
        }
        if n == 0 {
            break;
        }
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }
        let val: Value =
            serde_json::from_str(trimmed).map_err(|e| format!("invalid NDJSON from ollama: {e}"))?;
        if let Some(err) = val.get("error").and_then(Value::as_str) {
            return Err(format!("ollama error: {err}"));
        }

        if let Some(message) = val.get("message") {
            if let Some(thinking) = message.get("thinking").and_then(Value::as_str)
                && !thinking.is_empty()
            {
                reasoning_buf.push_str(thinking);
                on_delta(StreamDeltaKind::Reasoning, thinking);
            }
            if let Some(content) = message.get("content").and_then(Value::as_str)
                && !content.is_empty()
            {
                text_buf.push_str(content);
                on_delta(StreamDeltaKind::Text, content);
            }
            if let Some(calls) = message.get("tool_calls").and_then(Value::as_array) {
                parse_ollama_tool_calls(calls, next_call_id, &mut tool_calls)?;
            }
        }

        if val.get("done").and_then(Value::as_bool) == Some(true) {
            usage = parse_ollama_usage(&val);
            break;
        }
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

pub fn parse_ollama_response(raw: &str, next_call_id: &mut usize) -> Result<ModelOutput, String> {
    let val: Value =
        serde_json::from_str(raw).map_err(|e| format!("invalid JSON from ollama: {e}"))?;

    if let Some(err) = val.get("error").and_then(Value::as_str) {
        return Err(format!("ollama error: {err}"));
    }

    let message = val
        .get("message")
        .ok_or_else(|| "missing message field in ollama response".to_string())?;

    let text = message
        .get("content")
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_string();

    let reasoning = message
        .get("thinking")
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
        .map(ToString::to_string);

    let mut tool_calls = Vec::new();
    if let Some(calls) = message.get("tool_calls").and_then(Value::as_array) {
        parse_ollama_tool_calls(calls, next_call_id, &mut tool_calls)?;
    }

    let usage = parse_ollama_usage(&val);

    Ok(ModelOutput {
        text,
        tool_calls,
        usage,
        reasoning,
        reasoning_signature: None,
    })
}

fn parse_ollama_tool_calls(
    calls: &[Value],
    next_call_id: &mut usize,
    out: &mut Vec<ToolCall>,
) -> Result<(), String> {
    for call in calls {
        let func = call
            .get("function")
            .ok_or_else(|| "missing function in ollama tool_call".to_string())?;
        let name = func
            .get("name")
            .and_then(Value::as_str)
            .ok_or_else(|| "missing function.name in ollama tool_call".to_string())?
            .to_string();
        let id = call
            .get("id")
            .and_then(Value::as_str)
            .map(ToString::to_string)
            .unwrap_or_else(|| {
                let seq = *next_call_id;
                *next_call_id += 1;
                format!("ollama_call_{seq}")
            });
        let args = match func.get("arguments") {
            Some(Value::String(s)) => s.clone(),
            Some(Value::Null) | None => "{}".to_string(),
            Some(other) => serde_json::to_string(other).unwrap_or_else(|_| "{}".to_string()),
        };
        out.push(ToolCall { id, name, args });
    }
    Ok(())
}

fn parse_ollama_usage(val: &Value) -> Option<TokenUsage> {
    val.get("prompt_eval_count")
        .and_then(Value::as_u64)
        .map(|pt| TokenUsage {
            prompt_tokens: pt,
            cached_tokens: 0,
            completion_tokens: val.get("eval_count").and_then(Value::as_u64).unwrap_or(0),
        })
}
