use std::collections::BTreeMap;
use std::env;
use std::io::Read;
use std::time::Duration;

use serde_json::{Value, json};

use crate::model::{CancelCheck, Model, StreamSink};
use crate::providers::http::{RetryPolicy, post_json_with_retry, read_sse_stream};
use crate::types::{Message, ModelOutput, Role, StreamDeltaKind, TokenUsage, ToolCall, ToolSpec};

const ANTHROPIC_VERSION: &str = "2023-06-01";
const DEFAULT_MAX_TOKENS: usize = 8192;
const DEFAULT_THINKING_BUDGET: usize = 4096;

/// Native Anthropic Messages API (`/v1/messages`) provider with prompt caching,
/// extended thinking (`thinking` / `redacted_thinking` signature round-trip), and SSE streaming.
pub struct AnthropicModel {
    base_url: String,
    api_key: String,
    model: String,
    context_window_override: Option<usize>,
    thinking_budget: Option<usize>,
    retry_policy: RetryPolicy,
    http: ureq::Agent,
    next_call_id: usize,
}

impl AnthropicModel {
    pub fn new(
        base_url: impl Into<String>,
        api_key: impl Into<String>,
        model: impl Into<String>,
    ) -> Result<Self, String> {
        let api_key = api_key.into();
        if api_key.trim().is_empty() {
            return Err("provider 'anthropic' requires an API key".to_string());
        }
        let raw_base = base_url.into().trim_end_matches('/').to_string();
        let base_url = raw_base
            .strip_suffix("/v1")
            .unwrap_or(&raw_base)
            .to_string();
        let model = model.into();
        let thinking_budget = resolve_default_thinking_budget(&model);

        let config = ureq::Agent::config_builder()
            .timeout_global(Some(Duration::from_secs(300)))
            .http_status_as_error(false)
            .build();

        Ok(Self {
            base_url,
            api_key,
            model,
            context_window_override: None,
            thinking_budget,
            retry_policy: RetryPolicy::from_env(),
            http: config.into(),
            next_call_id: 1,
        })
    }

    pub fn with_context_window(mut self, context_window: Option<usize>) -> Self {
        self.context_window_override = context_window.filter(|w| *w >= 1024);
        self
    }

    pub fn with_thinking_budget(mut self, budget: Option<usize>) -> Self {
        self.thinking_budget = budget;
        self
    }

    pub fn with_retry_policy(mut self, policy: RetryPolicy) -> Self {
        self.retry_policy = policy;
        self
    }

    fn endpoint(&self) -> String {
        format!("{}/v1/messages", self.base_url)
    }

    fn is_thinking_unsupported_error(err: &str) -> bool {
        err.contains("HTTP 400") && err.to_ascii_lowercase().contains("thinking")
    }
}

fn resolve_default_thinking_budget(model: &str) -> Option<usize> {
    if let Ok(raw) = env::var("ANTHROPIC_THINKING_BUDGET").or_else(|_| env::var("ATHENA_THINKING"))
    {
        let lower = raw.trim().to_ascii_lowercase();
        if matches!(lower.as_str(), "0" | "off" | "false" | "no" | "disabled") {
            return None;
        }
        if let Ok(parsed) = lower.parse::<usize>() {
            return Some(parsed.max(1024));
        }
        if matches!(lower.as_str(), "1" | "true" | "on" | "yes" | "enabled") {
            return Some(DEFAULT_THINKING_BUDGET);
        }
    }

    let lower = model.to_ascii_lowercase();
    if lower.contains("claude-3-7")
        || lower.contains("claude-sonnet-4")
        || lower.contains("claude-opus-4")
        || lower.contains("claude-haiku-4-5")
        || lower.contains("claude-4")
    {
        Some(DEFAULT_THINKING_BUDGET)
    } else {
        None
    }
}

impl Model for AnthropicModel {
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
        let url = self.endpoint();
        let headers = [
            ("x-api-key", self.api_key.as_str()),
            ("anthropic-version", ANTHROPIC_VERSION),
        ];

        let send_once = |budget: Option<usize>| -> Result<ureq::http::Response<ureq::Body>, String> {
            let payload = build_anthropic_request(
                &self.model,
                messages,
                tools,
                max_output_tokens,
                budget,
                false,
            );
            let body = serde_json::to_string(&payload)
                .map_err(|e| format!("failed to encode anthropic request: {e}"))?;
            post_json_with_retry(
                &self.http,
                "anthropic",
                &url,
                &headers,
                &body,
                &self.retry_policy,
                &|| false,
            )
        };

        let mut resp = match send_once(self.thinking_budget) {
            Ok(r) => r,
            Err(err)
                if self.thinking_budget.is_some() && Self::is_thinking_unsupported_error(&err) =>
            {
                send_once(None)?
            }
            Err(err) => return Err(err),
        };

        let text = resp
            .body_mut()
            .read_to_string()
            .map_err(|e| format!("anthropic failed reading response: {e}"))?;
        parse_anthropic_response(&text, &mut self.next_call_id)
    }

    fn generate_stream(
        &mut self,
        messages: &[Message],
        tools: &[ToolSpec],
        max_output_tokens: Option<usize>,
        is_cancelled: CancelCheck<'_>,
        on_delta: StreamSink<'_>,
    ) -> Result<ModelOutput, String> {
        let url = self.endpoint();
        let headers = [
            ("x-api-key", self.api_key.as_str()),
            ("anthropic-version", ANTHROPIC_VERSION),
        ];

        let send_once = |budget: Option<usize>| -> Result<ureq::http::Response<ureq::Body>, String> {
            let payload = build_anthropic_request(
                &self.model,
                messages,
                tools,
                max_output_tokens,
                budget,
                true,
            );
            let body = serde_json::to_string(&payload)
                .map_err(|e| format!("failed to encode anthropic request: {e}"))?;
            post_json_with_retry(
                &self.http,
                "anthropic",
                &url,
                &headers,
                &body,
                &self.retry_policy,
                is_cancelled,
            )
        };

        let mut resp = match send_once(self.thinking_budget) {
            Ok(r) => r,
            Err(err)
                if self.thinking_budget.is_some() && Self::is_thinking_unsupported_error(&err) =>
            {
                send_once(None)?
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
                .map_err(|e| format!("anthropic failed reading response: {e}"))?;
            let out = parse_anthropic_response(&text, &mut self.next_call_id)?;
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
        parse_anthropic_sse_stream(reader, is_cancelled, on_delta, &mut self.next_call_id)
    }

    fn context_window(&self) -> Option<usize> {
        Some(self.context_window_override.unwrap_or(200_000))
    }
}

/// Builds an Anthropic Messages API request body with automatic prompt caching breakpoints
/// (tools, system prompt, and latest user/tool turn) and strict role alternation.
pub fn build_anthropic_request(
    model: &str,
    messages: &[Message],
    tools: &[ToolSpec],
    max_output_tokens: Option<usize>,
    thinking_budget: Option<usize>,
    stream: bool,
) -> Value {
    let mut system_parts: Vec<&str> = Vec::new();
    let mut merged: Vec<(String, Vec<Value>)> = Vec::new();

    for msg in messages {
        match msg.role {
            Role::System => {
                if !msg.content.trim().is_empty() {
                    system_parts.push(&msg.content);
                }
            }
            Role::User => {
                let text = if msg.content.is_empty() {
                    " "
                } else {
                    msg.content.as_str()
                };
                push_anthropic_blocks(&mut merged, "user", vec![json!({ "type": "text", "text": text })]);
            }
            Role::Tool => {
                let mut block = json!({
                    "type": "tool_result",
                    "tool_use_id": msg.tool_call_id.clone().unwrap_or_default(),
                    "content": msg.content
                });
                if msg.tool_is_error
                    && let Some(obj) = block.as_object_mut()
                {
                    obj.insert("is_error".to_string(), json!(true));
                }
                push_anthropic_blocks(&mut merged, "user", vec![block]);
            }
            Role::Assistant => {
                let mut blocks = Vec::new();
                if let Some(sig) = msg.reasoning_signature.as_deref().filter(|s| !s.is_empty()) {
                    if let Some(data) = sig.strip_prefix("redacted:") {
                        blocks.push(json!({
                            "type": "redacted_thinking",
                            "data": data
                        }));
                    } else {
                        blocks.push(json!({
                            "type": "thinking",
                            "thinking": msg.reasoning.clone().unwrap_or_default(),
                            "signature": sig
                        }));
                    }
                }
                if !msg.content.is_empty() {
                    blocks.push(json!({
                        "type": "text",
                        "text": msg.content
                    }));
                }
                for call in &msg.tool_calls {
                    let input_obj = normalize_tool_input(&call.args);
                    blocks.push(json!({
                        "type": "tool_use",
                        "id": call.id,
                        "name": call.name,
                        "input": input_obj
                    }));
                }
                if blocks.is_empty() {
                    blocks.push(json!({ "type": "text", "text": "" }));
                }
                push_anthropic_blocks(&mut merged, "assistant", blocks);
            }
        }
    }

    // Ensure the conversation starts with a user message per Anthropic API contract.
    if let Some((first_role, _)) = merged.first()
        && first_role == "assistant"
    {
        merged.insert(0, ("user".to_string(), vec![json!({ "type": "text", "text": "Continue." })]));
    }

    // Cache breakpoint #3: mark the last content block of the last user message.
    if let Some((_, blocks)) = merged.iter_mut().rev().find(|(role, _)| role == "user")
        && let Some(last_block) = blocks.last_mut()
        && let Some(obj) = last_block.as_object_mut()
    {
        obj.insert("cache_control".to_string(), json!({ "type": "ephemeral" }));
    }

    let encoded_msgs: Vec<Value> = merged
        .into_iter()
        .map(|(role, content)| json!({ "role": role, "content": content }))
        .collect();

    // Disable extended thinking for bounded compaction calls or when an active-turn tool step
    // lacks an Anthropic thinking signature (e.g. after switching mid-turn from another provider).
    let is_compaction_call = max_output_tokens.is_some() && tools.is_empty();
    let has_unsigned_active_assistant = has_unsigned_active_turn_assistant(messages);
    let effective_budget = if is_compaction_call || has_unsigned_active_assistant {
        None
    } else {
        thinking_budget.map(|b| b.max(1024))
    };

    let max_tokens = match effective_budget {
        Some(budget) => max_output_tokens
            .unwrap_or(DEFAULT_MAX_TOKENS)
            .max(budget.saturating_add(4096)),
        None => max_output_tokens.unwrap_or(DEFAULT_MAX_TOKENS),
    };

    let mut req = json!({
        "model": model,
        "max_tokens": max_tokens,
        "messages": encoded_msgs
    });

    if !system_parts.is_empty() {
        req["system"] = json!([{
            "type": "text",
            "text": system_parts.join("\n\n"),
            "cache_control": { "type": "ephemeral" }
        }]);
    }

    if !tools.is_empty() {
        let mut encoded_tools: Vec<Value> = tools
            .iter()
            .map(|t| {
                let mut schema: Value = serde_json::from_str(&t.parameters)
                    .unwrap_or_else(|_| json!({ "type": "object", "properties": {} }));
                if !schema.is_object() {
                    schema = json!({ "type": "object", "properties": {} });
                } else if schema.get("type").is_none() {
                    schema["type"] = json!("object");
                }
                json!({
                    "name": t.name,
                    "description": t.description,
                    "input_schema": schema
                })
            })
            .collect();
        // Cache breakpoint #1: mark the final tool definition.
        if let Some(last_tool) = encoded_tools.last_mut()
            && let Some(obj) = last_tool.as_object_mut()
        {
            obj.insert("cache_control".to_string(), json!({ "type": "ephemeral" }));
        }
        req["tools"] = Value::Array(encoded_tools);
    }

    if let Some(budget) = effective_budget {
        req["thinking"] = json!({
            "type": "enabled",
            "budget_tokens": budget
        });
    }

    if stream {
        req["stream"] = json!(true);
    }

    req
}

fn push_anthropic_blocks(merged: &mut Vec<(String, Vec<Value>)>, role: &str, mut blocks: Vec<Value>) {
    if let Some((last_role, last_blocks)) = merged.last_mut()
        && last_role == role
    {
        last_blocks.append(&mut blocks);
    } else {
        merged.push((role.to_string(), blocks));
    }
}

fn normalize_tool_input(args: &str) -> Value {
    let trimmed = args.trim();
    if trimmed.is_empty() {
        return json!({});
    }
    match serde_json::from_str::<Value>(trimmed) {
        Ok(Value::Object(map)) => Value::Object(map),
        Ok(Value::Null) => json!({}),
        _ => json!({ "input": args }),
    }
}

fn has_unsigned_active_turn_assistant(messages: &[Message]) -> bool {
    let Some(last_user_idx) = messages.iter().rposition(|m| m.role == Role::User) else {
        return false;
    };
    messages[last_user_idx + 1..].iter().any(|m| {
        m.role == Role::Assistant
            && !m.tool_calls.is_empty()
            && m.reasoning_signature
                .as_deref()
                .is_none_or(|s| s.is_empty())
    })
}

#[derive(Default)]
struct AnthropicBlockAcc {
    kind: String,
    text: String,
    thinking: String,
    signature: String,
    redacted_data: String,
    tool_id: String,
    tool_name: String,
    tool_input_json: String,
}

/// Parses an Anthropic `/v1/messages` SSE stream, emitting incremental reasoning and text deltas.
pub fn parse_anthropic_sse_stream<R: Read>(
    reader: R,
    is_cancelled: CancelCheck<'_>,
    on_delta: StreamSink<'_>,
    next_call_id: &mut usize,
) -> Result<ModelOutput, String> {
    let mut blocks: BTreeMap<usize, AnthropicBlockAcc> = BTreeMap::new();
    let mut input_tokens = 0u64;
    let mut cache_creation = 0u64;
    let mut cache_read = 0u64;
    let mut output_tokens = 0u64;
    let mut saw_usage = false;

    read_sse_stream(reader, is_cancelled, |event_name, data| {
        let trimmed = data.trim();
        if trimmed.is_empty() {
            return Ok(true);
        }
        let val: Value = serde_json::from_str(trimmed)
            .map_err(|e| format!("invalid SSE JSON from anthropic: {e}"))?;

        let kind = event_name
            .or_else(|| val.get("type").and_then(Value::as_str))
            .unwrap_or("");

        match kind {
            "error" => {
                let msg = val
                    .get("error")
                    .and_then(|e| e.get("message"))
                    .and_then(Value::as_str)
                    .or_else(|| val.get("message").and_then(Value::as_str))
                    .unwrap_or("anthropic stream error");
                return Err(format!("anthropic stream error: {msg}"));
            }
            "message_start" => {
                if let Some(u) = val.get("message").and_then(|m| m.get("usage")) {
                    saw_usage = true;
                    if let Some(v) = u.get("input_tokens").and_then(Value::as_u64) {
                        input_tokens = v;
                    }
                    if let Some(v) = u.get("cache_creation_input_tokens").and_then(Value::as_u64) {
                        cache_creation = v;
                    }
                    if let Some(v) = u.get("cache_read_input_tokens").and_then(Value::as_u64) {
                        cache_read = v;
                    }
                    if let Some(v) = u.get("output_tokens").and_then(Value::as_u64) {
                        output_tokens = v;
                    }
                }
            }
            "content_block_start" => {
                let idx = val.get("index").and_then(Value::as_u64).unwrap_or(0) as usize;
                let Some(cb) = val.get("content_block") else {
                    return Ok(true);
                };
                let cb_type = cb.get("type").and_then(Value::as_str).unwrap_or("");
                let mut acc = AnthropicBlockAcc {
                    kind: cb_type.to_string(),
                    ..Default::default()
                };
                match cb_type {
                    "text" => {
                        if let Some(t) = cb.get("text").and_then(Value::as_str)
                            && !t.is_empty()
                        {
                            acc.text.push_str(t);
                            on_delta(StreamDeltaKind::Text, t);
                        }
                    }
                    "thinking" => {
                        if let Some(t) = cb.get("thinking").and_then(Value::as_str)
                            && !t.is_empty()
                        {
                            acc.thinking.push_str(t);
                            on_delta(StreamDeltaKind::Reasoning, t);
                        }
                        if let Some(s) = cb.get("signature").and_then(Value::as_str) {
                            acc.signature.push_str(s);
                        }
                    }
                    "redacted_thinking" => {
                        if let Some(d) = cb.get("data").and_then(Value::as_str) {
                            acc.redacted_data = d.to_string();
                        }
                    }
                    "tool_use" => {
                        if let Some(id) = cb.get("id").and_then(Value::as_str) {
                            acc.tool_id = id.to_string();
                        }
                        if let Some(name) = cb.get("name").and_then(Value::as_str) {
                            acc.tool_name = name.to_string();
                        }
                        if let Some(Value::Object(map)) = cb.get("input")
                            && !map.is_empty()
                            && let Ok(s) = serde_json::to_string(map)
                        {
                            acc.tool_input_json = s;
                        }
                    }
                    _ => {}
                }
                blocks.insert(idx, acc);
            }
            "content_block_delta" => {
                let idx = val.get("index").and_then(Value::as_u64).unwrap_or(0) as usize;
                let Some(delta) = val.get("delta") else {
                    return Ok(true);
                };
                let acc = blocks.entry(idx).or_default();
                let delta_type = delta.get("type").and_then(Value::as_str).unwrap_or("");
                match delta_type {
                    "text_delta" => {
                        if let Some(t) = delta.get("text").and_then(Value::as_str)
                            && !t.is_empty()
                        {
                            acc.text.push_str(t);
                            on_delta(StreamDeltaKind::Text, t);
                        }
                    }
                    "thinking_delta" => {
                        if let Some(t) = delta.get("thinking").and_then(Value::as_str)
                            && !t.is_empty()
                        {
                            acc.thinking.push_str(t);
                            on_delta(StreamDeltaKind::Reasoning, t);
                        }
                    }
                    "signature_delta" => {
                        if let Some(s) = delta.get("signature").and_then(Value::as_str) {
                            acc.signature.push_str(s);
                        }
                    }
                    "input_json_delta" => {
                        if let Some(pj) = delta.get("partial_json").and_then(Value::as_str) {
                            acc.tool_input_json.push_str(pj);
                        }
                    }
                    _ => {}
                }
            }
            "message_delta" => {
                if let Some(u) = val.get("usage") {
                    saw_usage = true;
                    if let Some(v) = u.get("input_tokens").and_then(Value::as_u64) {
                        input_tokens = v;
                    }
                    if let Some(v) = u.get("cache_creation_input_tokens").and_then(Value::as_u64) {
                        cache_creation = v;
                    }
                    if let Some(v) = u.get("cache_read_input_tokens").and_then(Value::as_u64) {
                        cache_read = v;
                    }
                    if let Some(v) = u.get("output_tokens").and_then(Value::as_u64) {
                        output_tokens = v;
                    }
                }
            }
            "message_stop" => {
                return Ok(false);
            }
            _ => {}
        }

        Ok(true)
    })?;

    let mut text_buf = String::new();
    let mut reasoning_buf = String::new();
    let mut signature: Option<String> = None;
    let mut tool_calls = Vec::new();

    for (_, acc) in blocks {
        match acc.kind.as_str() {
            "text" => text_buf.push_str(&acc.text),
            "thinking" => {
                if !acc.thinking.is_empty() {
                    reasoning_buf.push_str(&acc.thinking);
                }
                if !acc.signature.is_empty() && signature.is_none() {
                    signature = Some(acc.signature);
                }
            }
            "redacted_thinking" => {
                if !acc.redacted_data.is_empty() && signature.is_none() {
                    signature = Some(format!("redacted:{}", acc.redacted_data));
                }
            }
            "tool_use" => {
                if acc.tool_name.is_empty() {
                    continue;
                }
                let id = if acc.tool_id.trim().is_empty() {
                    let seq = *next_call_id;
                    *next_call_id += 1;
                    format!("toolu_{seq}")
                } else {
                    acc.tool_id
                };
                let args = if acc.tool_input_json.trim().is_empty() {
                    "{}".to_string()
                } else {
                    acc.tool_input_json
                };
                tool_calls.push(ToolCall {
                    id,
                    name: acc.tool_name,
                    args,
                });
            }
            _ => {}
        }
    }

    let usage = if saw_usage {
        Some(TokenUsage {
            prompt_tokens: input_tokens
                .saturating_add(cache_creation)
                .saturating_add(cache_read),
            cached_tokens: cache_read,
            completion_tokens: output_tokens,
        })
    } else {
        None
    };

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
        reasoning_signature: signature,
    })
}

/// Parses a non-streaming Anthropic `/v1/messages` JSON response.
pub fn parse_anthropic_response(raw: &str, next_call_id: &mut usize) -> Result<ModelOutput, String> {
    let val: Value =
        serde_json::from_str(raw).map_err(|e| format!("invalid JSON from anthropic: {e}"))?;

    if let Some(err_obj) = val.get("error") {
        let msg = err_obj
            .get("message")
            .and_then(Value::as_str)
            .unwrap_or("anthropic error");
        return Err(format!("anthropic error: {msg}"));
    }

    let content = val
        .get("content")
        .and_then(Value::as_array)
        .ok_or_else(|| "missing content array in anthropic response".to_string())?;

    let mut text_buf = String::new();
    let mut reasoning_buf = String::new();
    let mut signature: Option<String> = None;
    let mut tool_calls = Vec::new();

    for block in content {
        match block.get("type").and_then(Value::as_str).unwrap_or("") {
            "text" => {
                if let Some(t) = block.get("text").and_then(Value::as_str) {
                    text_buf.push_str(t);
                }
            }
            "thinking" => {
                if let Some(t) = block.get("thinking").and_then(Value::as_str)
                    && !t.is_empty()
                {
                    reasoning_buf.push_str(t);
                }
                if let Some(s) = block.get("signature").and_then(Value::as_str)
                    && !s.is_empty()
                    && signature.is_none()
                {
                    signature = Some(s.to_string());
                }
            }
            "redacted_thinking" => {
                if let Some(d) = block.get("data").and_then(Value::as_str)
                    && !d.is_empty()
                    && signature.is_none()
                {
                    signature = Some(format!("redacted:{d}"));
                }
            }
            "tool_use" => {
                let name = block
                    .get("name")
                    .and_then(Value::as_str)
                    .ok_or_else(|| "missing name in anthropic tool_use block".to_string())?
                    .to_string();
                let id = block
                    .get("id")
                    .and_then(Value::as_str)
                    .filter(|s| !s.trim().is_empty())
                    .map(ToString::to_string)
                    .unwrap_or_else(|| {
                        let seq = *next_call_id;
                        *next_call_id += 1;
                        format!("toolu_{seq}")
                    });
                let args = match block.get("input") {
                    Some(Value::String(s)) => s.clone(),
                    Some(Value::Null) | None => "{}".to_string(),
                    Some(other) => {
                        serde_json::to_string(other).unwrap_or_else(|_| "{}".to_string())
                    }
                };
                tool_calls.push(ToolCall { id, name, args });
            }
            _ => {}
        }
    }

    let usage = val.get("usage").map(|u| {
        let input_tokens = u.get("input_tokens").and_then(Value::as_u64).unwrap_or(0);
        let cache_creation = u
            .get("cache_creation_input_tokens")
            .and_then(Value::as_u64)
            .unwrap_or(0);
        let cache_read = u
            .get("cache_read_input_tokens")
            .and_then(Value::as_u64)
            .unwrap_or(0);
        let output_tokens = u.get("output_tokens").and_then(Value::as_u64).unwrap_or(0);
        TokenUsage {
            prompt_tokens: input_tokens
                .saturating_add(cache_creation)
                .saturating_add(cache_read),
            cached_tokens: cache_read,
            completion_tokens: output_tokens,
        }
    });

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
        reasoning_signature: signature,
    })
}
