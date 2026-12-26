use std::env;
use std::io::{BufRead, BufReader, Read};
use std::thread;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use crate::model::CancelCheck;

/// Canonical error string returned when a request or retry sleep is interrupted by cancellation.
pub const CANCELLED_ERR: &str = "request cancelled";

/// Retry policy applied to transient HTTP failures (`408`, `409`, `425`, `429`, `5xx`, `529`)
/// and network/timeout transport errors.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RetryPolicy {
    pub max_retries: usize,
    pub initial_backoff_ms: u64,
    pub max_backoff_ms: u64,
}

impl Default for RetryPolicy {
    fn default() -> Self {
        Self {
            max_retries: 3,
            initial_backoff_ms: 500,
            max_backoff_ms: 15_000,
        }
    }
}

impl RetryPolicy {
    pub fn new(max_retries: usize, initial_backoff_ms: u64, max_backoff_ms: u64) -> Self {
        Self {
            max_retries: max_retries.min(8),
            initial_backoff_ms: initial_backoff_ms.clamp(1, 30_000),
            max_backoff_ms: max_backoff_ms.max(initial_backoff_ms.clamp(1, 30_000)),
        }
    }

    /// Reads retry settings from `ATHENA_HTTP_MAX_RETRIES` and `ATHENA_HTTP_RETRY_BASE_MS`.
    pub fn from_env() -> Self {
        let mut policy = Self::default();
        if let Ok(raw) = env::var("ATHENA_HTTP_MAX_RETRIES")
            && let Ok(parsed) = raw.trim().parse::<usize>()
        {
            policy.max_retries = parsed.min(8);
        }
        if let Ok(raw) = env::var("ATHENA_HTTP_RETRY_BASE_MS")
            && let Ok(parsed) = raw.trim().parse::<u64>()
        {
            policy.initial_backoff_ms = parsed.clamp(1, 30_000);
            if policy.max_backoff_ms < policy.initial_backoff_ms {
                policy.max_backoff_ms = policy.initial_backoff_ms;
            }
        }
        policy
    }

    pub fn backoff_for_attempt(&self, attempt: usize, retry_after: Option<Duration>) -> Duration {
        if let Some(delay) = retry_after {
            let cap = Duration::from_millis(self.max_backoff_ms.max(30_000));
            return delay.min(cap);
        }
        let exp = self
            .initial_backoff_ms
            .saturating_mul(1u64 << attempt.min(6))
            .min(self.max_backoff_ms);
        let jitter_span = exp / 4;
        let jitter = if jitter_span > 0 {
            let nanos = SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .map(|d| d.subsec_nanos() as u64)
                .unwrap_or(0);
            nanos % (jitter_span + 1)
        } else {
            0
        };
        Duration::from_millis(exp.saturating_add(jitter).min(self.max_backoff_ms))
    }
}

pub fn is_retryable_status(status: u16) -> bool {
    matches!(status, 408 | 409 | 425 | 429 | 500 | 502 | 503 | 504 | 529)
}

/// Parses `retry-after-ms` or integer `retry-after` (seconds) headers case-insensitively.
pub fn parse_retry_after(headers: &ureq::http::HeaderMap) -> Option<Duration> {
    if let Some(ms_val) = headers
        .get("retry-after-ms")
        .and_then(|v| v.to_str().ok())
    {
        let trimmed = ms_val.trim();
        if let Ok(ms) = trimmed.parse::<u64>() {
            return Some(Duration::from_millis(ms));
        }
        if let Ok(ms_f) = trimmed.parse::<f64>()
            && ms_f.is_finite()
            && ms_f >= 0.0
        {
            return Some(Duration::from_millis(ms_f.ceil() as u64));
        }
    }

    if let Some(sec_val) = headers.get("retry-after").and_then(|v| v.to_str().ok()) {
        let trimmed = sec_val.trim();
        if let Ok(secs) = trimmed.parse::<u64>() {
            return Some(Duration::from_secs(secs));
        }
        if let Ok(secs_f) = trimmed.parse::<f64>()
            && secs_f.is_finite()
            && secs_f >= 0.0
        {
            return Some(Duration::from_millis((secs_f * 1000.0).ceil() as u64));
        }
    }

    None
}

/// Sleeps for `duration` in 20ms slices so user cancellations interrupt backoff promptly.
pub fn sleep_interruptible(duration: Duration, is_cancelled: CancelCheck<'_>) -> Result<(), String> {
    let mut remaining = duration;
    let slice = Duration::from_millis(20);
    while !remaining.is_zero() {
        if is_cancelled() {
            return Err(CANCELLED_ERR.to_string());
        }
        let step = remaining.min(slice);
        thread::sleep(step);
        remaining = remaining.saturating_sub(step);
    }
    if is_cancelled() {
        return Err(CANCELLED_ERR.to_string());
    }
    Ok(())
}

/// Sends a JSON `POST` request with transient HTTP / transport retry and cancellation awareness.
/// Returns `Ok(response)` for HTTP `< 400`, or `Err(formatted_error)` otherwise.
pub fn post_json_with_retry(
    http: &ureq::Agent,
    provider_label: &str,
    url: &str,
    headers: &[(&str, &str)],
    body: &str,
    policy: &RetryPolicy,
    is_cancelled: CancelCheck<'_>,
) -> Result<ureq::http::Response<ureq::Body>, String> {
    let mut attempt = 0usize;
    loop {
        if is_cancelled() {
            return Err(CANCELLED_ERR.to_string());
        }

        let mut req = http.post(url).header("Content-Type", "application/json");
        for (name, value) in headers {
            req = req.header(*name, *value);
        }

        match req.send(body) {
            Ok(mut resp) => {
                let status = resp.status().as_u16();
                if status < 400 {
                    return Ok(resp);
                }

                let retry_after = parse_retry_after(resp.headers());
                let err_body = resp
                    .body_mut()
                    .read_to_string()
                    .unwrap_or_default();
                let formatted = format_provider_http_error(provider_label, status, &err_body);

                if is_retryable_status(status) && attempt < policy.max_retries {
                    let delay = policy.backoff_for_attempt(attempt, retry_after);
                    attempt += 1;
                    sleep_interruptible(delay, is_cancelled)?;
                    continue;
                }
                return Err(formatted);
            }
            Err(err) => {
                if is_cancelled() {
                    return Err(CANCELLED_ERR.to_string());
                }
                let formatted = format!("{provider_label} request failed: {err}");
                if attempt < policy.max_retries {
                    let delay = policy.backoff_for_attempt(attempt, None);
                    attempt += 1;
                    sleep_interruptible(delay, is_cancelled)?;
                    continue;
                }
                return Err(formatted);
            }
        }
    }
}

pub fn format_provider_http_error(provider_id: &str, status: u16, body: &str) -> String {
    if let Ok(val) = serde_json::from_str::<serde_json::Value>(body)
        && let Some(msg) = val
            .get("error")
            .and_then(|e| e.get("message"))
            .and_then(serde_json::Value::as_str)
    {
        return format!("{provider_id} HTTP {status}: {msg}");
    }
    let preview: String = body.chars().take(200).collect();
    format!("{provider_id} HTTP {status}: {preview}")
}

/// Reads an HTTP `text/event-stream` (SSE) body line-by-line, invoking `on_event(event_name, data)`
/// for each complete event block. Returning `Ok(false)` stops reading cleanly.
pub fn read_sse_stream<R, F>(
    reader: R,
    is_cancelled: CancelCheck<'_>,
    mut on_event: F,
) -> Result<(), String>
where
    R: Read,
    F: FnMut(Option<&str>, &str) -> Result<bool, String>,
{
    let mut buf_reader = BufReader::new(reader);
    let mut line = String::new();
    let mut event_name: Option<String> = None;
    let mut data_lines: Vec<String> = Vec::new();

    loop {
        if is_cancelled() {
            return Err(CANCELLED_ERR.to_string());
        }
        line.clear();
        let n = buf_reader
            .read_line(&mut line)
            .map_err(|e| format!("SSE read error: {e}"))?;
        if is_cancelled() {
            return Err(CANCELLED_ERR.to_string());
        }
        if n == 0 {
            if !data_lines.is_empty() {
                let data = data_lines.join("\n");
                let _ = on_event(event_name.as_deref(), &data)?;
            }
            return Ok(());
        }

        let trimmed = line.trim_end_matches(['\r', '\n']);
        if trimmed.is_empty() {
            if !data_lines.is_empty() {
                let data = data_lines.join("\n");
                let keep_going = on_event(event_name.as_deref(), &data)?;
                event_name = None;
                data_lines.clear();
                if !keep_going {
                    return Ok(());
                }
            } else {
                event_name = None;
            }
            continue;
        }

        if trimmed.starts_with(':') {
            continue;
        }

        if let Some(rest) = trimmed.strip_prefix("event:") {
            let name = rest.strip_prefix(' ').unwrap_or(rest).trim();
            event_name = if name.is_empty() {
                None
            } else {
                Some(name.to_string())
            };
        } else if let Some(rest) = trimmed.strip_prefix("data:") {
            let val = rest.strip_prefix(' ').unwrap_or(rest);
            data_lines.push(val.to_string());
        }
    }
}
