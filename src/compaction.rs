use std::sync::atomic::{AtomicBool, Ordering};

use crate::history::{HistoryEntry, HistoryEntryKind};
use crate::model::Model;
use crate::types::{Message, Role};

/// Tunable policy controlling automatic and manual context compaction.
#[derive(Debug, Clone)]
pub struct CompactionConfig {
    /// Default number of most-recent complete User->Assistant turns preserved verbatim.
    pub default_keep_recent_turns: usize,
    /// Soft trigger threshold relative to the active chat model's context window.
    pub soft_trigger_ratio: f64,
    /// Fraction of chat model context window reserved for kept recent turns.
    pub keep_recent_budget_ratio: f64,
    /// Hard cap on summary size in tokens.
    pub max_summary_tokens: usize,
    /// Minimum target summary budget when a model's window is narrow.
    pub min_summary_tokens: usize,
    /// Tool results longer than this (chars) outside the protected recent turns are micro-pruned.
    pub micro_prune_tool_chars: usize,
    /// Number of recent turns whose tool outputs stay unpruned during Stage 1 micro-pruning.
    pub micro_prune_keep_turns: usize,
    /// Minimum fraction of the active context window before Stage 1 sliding-window micro-pruning
    /// engages. Below this ratio, historical tool outputs stay byte-for-byte untouched so provider
    /// KV prompt caches remain warm across turns.
    pub micro_prune_trigger_ratio: f64,
    /// Minimum required compression gain (`tokens_after < tokens_before * min_reduction_ratio`)
    /// for non-forced compactions.
    pub min_reduction_ratio: f64,
}

impl Default for CompactionConfig {
    fn default() -> Self {
        Self {
            default_keep_recent_turns: 2,
            soft_trigger_ratio: 0.78,
            keep_recent_budget_ratio: 0.45,
            max_summary_tokens: 1_500,
            min_summary_tokens: 400,
            micro_prune_tool_chars: 1_200,
            micro_prune_keep_turns: 2,
            micro_prune_trigger_ratio: 0.65,
            min_reduction_ratio: 0.90,
        }
    }
}

/// Request parameters for running a manual or automatic compaction pass.
#[derive(Debug, Clone, Default)]
pub struct CompactionRequest {
    pub keep_recent_turns: Option<usize>,
    pub focus: Option<String>,
    pub force: bool,
}

/// Outcome produced by a completed compaction pass.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CompactionOutcome {
    pub summary: String,
    pub compacted_up_to_seq: u64,
    pub first_kept_seq: u64,
    pub compacted_turns: usize,
    pub kept_turns: usize,
    pub tokens_before: usize,
    pub tokens_after: usize,
    pub used_fallback: bool,
    pub skipped_reason: Option<String>,
}

/// A single atomic User->Assistant(+Tools) conversation turn for safe cut-point selection.
#[derive(Debug, Clone)]
pub struct TurnGroup<'a> {
    pub entries: &'a [HistoryEntry],
    pub start_seq: u64,
    pub end_seq: u64,
    pub tokens: usize,
}

/// Estimates token count conservatively for mixed CJK/ASCII text without external tokenizer crates.
pub fn estimate_tokens(text: &str) -> usize {
    if text.is_empty() {
        return 0;
    }
    let mut cjk = 0usize;
    let mut other = 0usize;
    for ch in text.chars() {
        if is_wide_or_cjk(ch) {
            cjk += 1;
        } else {
            other += 1;
        }
    }
    // ~1.5 chars/token for CJK, ~3.5 chars/token for ASCII/punctuation.
    (cjk * 2).div_ceil(3) + (other * 2).div_ceil(7)
}

pub fn estimate_message_tokens(msg: &Message) -> usize {
    let mut total = 6 + estimate_tokens(&msg.content);
    for call in &msg.tool_calls {
        total += 6 + estimate_tokens(&call.name) + estimate_tokens(&call.args);
    }
    if let Some(name) = &msg.tool_name {
        total += 2 + estimate_tokens(name);
    }
    total
}

pub fn estimate_messages_tokens(messages: &[Message]) -> usize {
    messages.iter().map(estimate_message_tokens).sum()
}

/// Computes bounded summary target tokens: min(max_summary_tokens, max(min_summary_tokens, 15% of window)).
pub fn compute_target_summary_tokens(context_window: usize, cfg: &CompactionConfig) -> usize {
    let scaled = ((context_window as f64) * 0.15).floor() as usize;
    let upper = cfg.max_summary_tokens.min((context_window / 4).max(200));
    let lower = cfg.min_summary_tokens.min(upper);
    scaled.clamp(lower, upper)
}

/// Stage 1: lossless/low-loss projection pruning of oversized historical `Role::Tool` outputs
/// outside the most recent `keep_turns` turns. Never mutates persisted JSONL history.
pub fn prune_tool_outputs(
    messages: &[Message],
    keep_turns: usize,
    max_tool_chars: usize,
) -> Vec<Message> {
    if messages.is_empty() || max_tool_chars == 0 {
        return messages.to_vec();
    }

    let cutoff_idx = recent_turns_start_index(messages, keep_turns);
    messages
        .iter()
        .enumerate()
        .map(|(idx, msg)| {
            if idx < cutoff_idx
                && msg.role == Role::Tool
                && msg.content.chars().count() > max_tool_chars
            {
                let mut cloned = msg.clone();
                let tool_name = cloned.tool_name.as_deref().unwrap_or("tool");
                let total_chars = cloned.content.chars().count();
                let preview: String = cloned
                    .content
                    .lines()
                    .next()
                    .unwrap_or("")
                    .chars()
                    .take(100)
                    .collect();
                cloned.content = format!(
                    "[pruned output of {tool_name} ({total_chars} chars); first line: {preview}]"
                );
                cloned
            } else {
                msg.clone()
            }
        })
        .collect()
}

fn recent_turns_start_index(messages: &[Message], keep_turns: usize) -> usize {
    if keep_turns == 0 {
        return messages.len();
    }
    let mut seen_users = 0usize;
    for idx in (0..messages.len()).rev() {
        if messages[idx].role == Role::User {
            seen_users += 1;
            if seen_users >= keep_turns {
                return idx;
            }
        }
    }
    0
}

/// Groups active message entries since the latest `Reset` or `Compaction` into atomic Turn units
/// starting at `Role::User` boundaries so `Assistant(tool_calls)` and `Tool` outputs stay together.
pub fn group_turn_entries(entries: &[HistoryEntry]) -> Vec<TurnGroup<'_>> {
    let mut start_indices = Vec::new();
    for (idx, entry) in entries.iter().enumerate() {
        if let HistoryEntryKind::Message { message } = &entry.kind
            && message.role == Role::User
        {
            start_indices.push(idx);
        }
    }

    if start_indices.is_empty() {
        return Vec::new();
    }

    let mut groups = Vec::with_capacity(start_indices.len());
    for (pos, &start_idx) in start_indices.iter().enumerate() {
        let end_idx = start_indices.get(pos + 1).copied().unwrap_or(entries.len());
        let slice = &entries[start_idx..end_idx];
        let Some(first) = slice.first() else {
            continue;
        };
        let Some(last) = slice.last() else {
            continue;
        };
        let tokens: usize = slice
            .iter()
            .filter_map(|e| match &e.kind {
                HistoryEntryKind::Message { message } if message.role != Role::System => {
                    Some(estimate_message_tokens(message))
                }
                _ => None,
            })
            .sum();
        groups.push(TurnGroup {
            entries: slice,
            start_seq: first.seq,
            end_seq: last.seq,
            tokens,
        });
    }
    groups
}

/// Selects how many recent turns stay verbatim, honoring both `keep_turns` and the recent-turn
/// token budget so a single giant turn cannot make post-compaction context overflow.
pub fn partition_turns<'a>(
    turns: &'a [TurnGroup<'a>],
    requested_keep: usize,
    recent_token_budget: usize,
) -> (&'a [TurnGroup<'a>], &'a [TurnGroup<'a>]) {
    if turns.is_empty() {
        return (&[], &[]);
    }
    if requested_keep == 0 {
        return (turns, &[]);
    }

    let mut keep_count = 0usize;
    let mut kept_tokens = 0usize;
    for turn in turns.iter().rev() {
        if keep_count >= requested_keep {
            break;
        }
        // Always keep at least 1 turn when `requested_keep > 0`, UNLESS that 1 turn alone
        // massively blows past `recent_token_budget` when there are multiple turns? No: if keep_count == 0
        // and turn.tokens <= recent_token_budget * 2, keep it; if it is truly huge (> budget), compact even it
        // ONLY if there are other turns or it already exceeds budget alone.
        if keep_count > 0 && kept_tokens + turn.tokens > recent_token_budget {
            break;
        }
        if keep_count == 0 && turn.tokens > recent_token_budget.max(512) {
            // Oversized latest turn: compact it too instead of preserving verbatim overflow.
            break;
        }
        kept_tokens += turn.tokens;
        keep_count += 1;
    }

    let split_idx = turns.len() - keep_count;
    (&turns[..split_idx], &turns[split_idx..])
}

/// Compacts older turns into a strictly bounded summary using rolling chunks to handle
/// compactors with smaller context windows, adaptive chunk halving on overflow, and deterministic
/// extractive fallback when LLM compaction is unavailable or fails.
pub fn run_compaction<M: Model + ?Sized>(
    compactor: &mut M,
    prev_summary: Option<&str>,
    turns: &[TurnGroup<'_>],
    chat_context_window: usize,
    req: &CompactionRequest,
    cfg: &CompactionConfig,
    cancel_flag: &AtomicBool,
) -> Result<CompactionOutcome, String> {
    if turns.is_empty() {
        return Err("no active conversation turns to compact".to_string());
    }

    let requested_keep = req
        .keep_recent_turns
        .unwrap_or(cfg.default_keep_recent_turns);
    let recent_budget =
        ((chat_context_window as f64) * cfg.keep_recent_budget_ratio).floor() as usize;
    let (to_compact, to_keep) = partition_turns(turns, requested_keep, recent_budget.max(512));

    if to_compact.is_empty() {
        return Err(format!(
            "not enough older turns to compact while keeping {} recent turn(s)",
            to_keep.len()
        ));
    }

    let compacted_up_to_seq = to_compact.last().unwrap().end_seq;
    let first_kept_seq = to_keep
        .first()
        .map(|t| t.start_seq)
        .unwrap_or(compacted_up_to_seq + 1);

    let tokens_before: usize = prev_summary.map(estimate_tokens).unwrap_or(0)
        + turns.iter().map(|t| t.tokens).sum::<usize>();
    let kept_tokens: usize = to_keep.iter().map(|t| t.tokens).sum();

    let target_summary_tok = compute_target_summary_tokens(chat_context_window, cfg);
    let compactor_window = compactor.context_window().unwrap_or(chat_context_window);
    let compactor_target_tok = target_summary_tok.min((compactor_window / 4).max(200));

    // Safe input chunk budget leaves room for prev_summary + system prompt + output tokens.
    let reserve_for_prompt_and_output = compactor_target_tok * 2 + 500;
    let initial_chunk_budget =
        ((compactor_window.saturating_sub(reserve_for_prompt_and_output)) as f64 * 0.72).floor()
            as usize;
    let chunk_budget = initial_chunk_budget.max(400);

    // Pre-shrink giant tool results inside `to_compact` so compactor tokens are spent on semantics.
    let turn_texts: Vec<String> = to_compact
        .iter()
        .map(|t| format_turn_for_compactor(t, chunk_budget))
        .collect();

    let mut used_fallback = !compactor.supports_llm_compaction();
    let mut summary = if used_fallback {
        extractive_fallback_summary(
            prev_summary,
            to_compact,
            req.focus.as_deref(),
            compactor_target_tok,
        )
    } else {
        match compact_via_rolling_chunks(
            compactor,
            prev_summary,
            &turn_texts,
            chunk_budget,
            compactor_target_tok,
            req.focus.as_deref(),
            cancel_flag,
        ) {
            Ok(text) => text,
            Err(err) if err == "compaction cancelled" => return Err(err),
            Err(_) => {
                used_fallback = true;
                extractive_fallback_summary(
                    prev_summary,
                    to_compact,
                    req.focus.as_deref(),
                    compactor_target_tok,
                )
            }
        }
    };

    summary = enforce_summary_budget(
        compactor,
        &summary,
        compactor_target_tok,
        used_fallback,
        cancel_flag,
    );

    let tokens_after = estimate_tokens(&summary) + kept_tokens;
    if !req.force && (tokens_after as f64) >= (tokens_before as f64) * cfg.min_reduction_ratio {
        return Ok(CompactionOutcome {
            summary,
            compacted_up_to_seq,
            first_kept_seq,
            compacted_turns: to_compact.len(),
            kept_turns: to_keep.len(),
            tokens_before,
            tokens_after,
            used_fallback,
            skipped_reason: Some(format!(
                "insufficient gain ({tokens_before} -> {tokens_after} tokens)"
            )),
        });
    }

    Ok(CompactionOutcome {
        summary,
        compacted_up_to_seq,
        first_kept_seq,
        compacted_turns: to_compact.len(),
        kept_turns: to_keep.len(),
        tokens_before,
        tokens_after,
        used_fallback,
        skipped_reason: None,
    })
}

fn compact_via_rolling_chunks<M: Model + ?Sized>(
    compactor: &mut M,
    prev_summary: Option<&str>,
    turn_texts: &[String],
    initial_budget: usize,
    target_summary_tok: usize,
    focus: Option<&str>,
    cancel_flag: &AtomicBool,
) -> Result<String, String> {
    let mut rolling_summary = prev_summary.map(ToString::to_string);
    let mut idx = 0usize;
    let mut budget = initial_budget.max(300);

    while idx < turn_texts.len() {
        if cancel_flag.load(Ordering::SeqCst) {
            return Err("compaction cancelled".to_string());
        }

        // Pack as many consecutive turns as fit inside `budget`.
        let mut end = idx;
        let mut used = 0usize;
        while end < turn_texts.len() {
            let cost = estimate_tokens(&turn_texts[end]) + 8;
            if end > idx && used + cost > budget {
                break;
            }
            used += cost;
            end += 1;
        }

        let chunk_body = build_bounded_chunk(&turn_texts[idx..end], budget);
        let msgs = build_compaction_messages(
            rolling_summary.as_deref(),
            &chunk_body,
            target_summary_tok,
            focus,
        );

        match compactor.generate_with_limit(&msgs, &[], Some(target_summary_tok + 128)) {
            Ok(out) => {
                let text = out.text.trim().to_string();
                if text.is_empty() {
                    return Err("compactor returned empty summary".to_string());
                }
                rolling_summary = Some(text);
                idx = end;
            }
            Err(err) if is_context_overflow_error(&err) && budget > 300 => {
                // Compactor ran out of context window: halve chunk budget and retry from `idx`.
                budget = (budget / 2).max(300);
                if let Some(prev) = rolling_summary.as_ref() {
                    rolling_summary = Some(truncate_tokens(prev, target_summary_tok / 2));
                }
            }
            Err(err) => return Err(err),
        }
    }

    rolling_summary.ok_or_else(|| "no summary produced".to_string())
}

fn build_bounded_chunk(slice: &[String], budget: usize) -> String {
    let joined = slice.join("\n\n");
    if estimate_tokens(&joined) <= budget {
        return joined;
    }
    head_tail_truncate(&joined, budget)
}

fn enforce_summary_budget<M: Model + ?Sized>(
    compactor: &mut M,
    summary: &str,
    target_tok: usize,
    already_fallback: bool,
    cancel_flag: &AtomicBool,
) -> String {
    let hard_limit = ((target_tok as f64) * 1.2).ceil() as usize;
    if estimate_tokens(summary) <= hard_limit {
        return summary.to_string();
    }

    if !already_fallback
        && compactor.supports_llm_compaction()
        && !cancel_flag.load(Ordering::SeqCst)
    {
        let msgs = vec![
            Message::system(
                "Tightly condense the conversation summary under the token budget. Keep ONLY user goals, key decisions, touched file paths/symbols, open errors, and next steps.",
            ),
            Message::user(format!(
                "Target limit: <= {target_tok} tokens.\n\nCurrent summary:\n{summary}"
            )),
        ];
        if let Ok(out) = compactor.generate_with_limit(&msgs, &[], Some(target_tok)) {
            let trimmed = out.text.trim();
            if !trimmed.is_empty() && estimate_tokens(trimmed) <= hard_limit {
                return trimmed.to_string();
            }
        }
    }

    truncate_tokens(summary, target_tok)
}

fn build_compaction_messages(
    prev_summary: Option<&str>,
    chunk_transcript: &str,
    target_summary_tok: usize,
    focus: Option<&str>,
) -> Vec<Message> {
    let focus_line = focus
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(|f| format!("\nPriority focus requested by user: {f}"))
        .unwrap_or_default();

    let sys = format!(
        "You are Athena's conversation compactor. Summarize the provided conversation turns concisely in <= {target_summary_tok} tokens using these exact Markdown sections:\n\
         ## Goal\n(1-2 sentences on user intent & constraints)\n\
         ## Key Decisions\n(<= 6 short bullets)\n\
         ## Files & Commands\n(paths read/edited and key command outcomes; DO NOT paste large code or logs)\n\
         ## Next Steps\n(<= 4 short bullets on pending work/errors){focus_line}"
    );

    let mut user_content = String::new();
    if let Some(prev) = prev_summary {
        user_content.push_str("### Existing Summary to Fold In:\n");
        user_content.push_str(prev.trim());
        user_content.push_str("\n\n");
    }
    user_content.push_str("### Conversation Turns to Compact:\n");
    user_content.push_str(chunk_transcript);

    vec![Message::system(sys), Message::user(user_content)]
}

fn format_turn_for_compactor(turn: &TurnGroup<'_>, max_turn_tokens: usize) -> String {
    let mut lines = Vec::new();
    for entry in turn.entries {
        let HistoryEntryKind::Message { message } = &entry.kind else {
            continue;
        };
        match message.role {
            Role::System => {}
            Role::User => lines.push(format!("User: {}", trim_inline(&message.content, 600))),
            Role::Assistant => {
                if !message.content.trim().is_empty() {
                    lines.push(format!(
                        "Assistant ({}:{}): {}",
                        entry.provider,
                        entry.model,
                        trim_inline(&message.content, 700)
                    ));
                }
                for call in &message.tool_calls {
                    lines.push(format!(
                        "ToolCall {}({})",
                        call.name,
                        trim_inline(&call.args, 160)
                    ));
                }
            }
            Role::Tool => {
                let name = message.tool_name.as_deref().unwrap_or("tool");
                lines.push(format!(
                    "ToolResult [{name}]: {}",
                    trim_inline(&message.content, 320)
                ));
            }
        }
    }
    let text = lines.join("\n");
    if estimate_tokens(&text) > max_turn_tokens {
        head_tail_truncate(&text, max_turn_tokens)
    } else {
        text
    }
}

/// Pure local deterministic fallback summary used when offline, on `DemoModel`, or after repeated
/// LLM compaction failures.
pub fn extractive_fallback_summary(
    prev_summary: Option<&str>,
    turns: &[TurnGroup<'_>],
    focus: Option<&str>,
    target_tok: usize,
) -> String {
    let mut out = String::new();
    out.push_str("## Goal & Context\n");
    if let Some(prev) = prev_summary
        && !prev.trim().is_empty()
    {
        out.push_str(&truncate_tokens(prev.trim(), target_tok / 3));
        out.push_str("\n\n");
    }
    if let Some(f) = focus.map(str::trim).filter(|s| !s.is_empty()) {
        out.push_str(&format!("- Focus: {f}\n"));
    }

    let mut user_bullets = Vec::new();
    let mut actions = Vec::new();
    let mut last_assistant = String::new();

    for turn in turns {
        for entry in turn.entries {
            if let HistoryEntryKind::Message { message } = &entry.kind {
                match message.role {
                    Role::User => {
                        let first_line = trim_inline(
                            message.content.lines().next().unwrap_or(&message.content),
                            140,
                        );
                        user_bullets.push(format!("- {first_line}"));
                    }
                    Role::Assistant => {
                        for call in &message.tool_calls {
                            actions.push(format!(
                                "- {}({})",
                                call.name,
                                trim_inline(&call.args, 80)
                            ));
                        }
                        if !message.content.trim().is_empty() {
                            last_assistant = trim_inline(&message.content, 240);
                        }
                    }
                    _ => {}
                }
            }
        }
    }

    out.push_str("## User Requests Compacted\n");
    for line in user_bullets.iter().rev().take(6).rev() {
        out.push_str(line);
        out.push('\n');
    }
    if !actions.is_empty() {
        out.push_str("\n## Files & Commands\n");
        for act in actions.iter().rev().take(8).rev() {
            out.push_str(act);
            out.push('\n');
        }
    }
    if !last_assistant.is_empty() {
        out.push_str("\n## Last Compacted Conclusion\n");
        out.push_str(&last_assistant);
        out.push('\n');
    }

    truncate_tokens(&out, target_tok)
}

pub fn is_context_overflow_error(err: &str) -> bool {
    let lower = err.to_ascii_lowercase();
    lower.contains("context length")
        || lower.contains("context_length_exceeded")
        || lower.contains("maximum context")
        || lower.contains("too many tokens")
        || lower.contains("token limit")
        || lower.contains("prompt is too long")
        || lower.contains("prompt too long")
        || lower.contains("exceeds the context")
}

pub fn head_tail_truncate(text: &str, max_tokens: usize) -> String {
    if estimate_tokens(text) <= max_tokens {
        return text.to_string();
    }
    let usable = max_tokens.saturating_sub(12).max(16);
    let head_budget = usable / 2;
    let tail_budget = usable - head_budget;
    let head = take_prefix_tokens(text, head_budget);
    let tail = take_suffix_tokens(text, tail_budget);
    let omitted = text
        .chars()
        .count()
        .saturating_sub(head.chars().count() + tail.chars().count());
    if omitted == 0 {
        return text.to_string();
    }
    format!("{head}\n... [omitted {omitted} chars] ...\n{tail}")
}

fn truncate_tokens(text: &str, max_tokens: usize) -> String {
    if estimate_tokens(text) <= max_tokens {
        return text.to_string();
    }
    let prefix = take_prefix_tokens(text, max_tokens.saturating_sub(2).max(1));
    format!("{prefix}...")
}

fn take_prefix_tokens(text: &str, max_tokens: usize) -> String {
    let mut out = String::new();
    let mut cjk = 0usize;
    let mut other = 0usize;
    for ch in text.chars() {
        let (next_cjk, next_other) = if is_wide_or_cjk(ch) {
            (cjk + 1, other)
        } else {
            (cjk, other + 1)
        };
        let next_tok = (next_cjk * 2).div_ceil(3) + (next_other * 2).div_ceil(7);
        if next_tok > max_tokens && !out.is_empty() {
            break;
        }
        cjk = next_cjk;
        other = next_other;
        out.push(ch);
    }
    out
}

fn take_suffix_tokens(text: &str, max_tokens: usize) -> String {
    let mut rev_chars = Vec::new();
    let mut cjk = 0usize;
    let mut other = 0usize;
    for ch in text.chars().rev() {
        let (next_cjk, next_other) = if is_wide_or_cjk(ch) {
            (cjk + 1, other)
        } else {
            (cjk, other + 1)
        };
        let next_tok = (next_cjk * 2).div_ceil(3) + (next_other * 2).div_ceil(7);
        if next_tok > max_tokens && !rev_chars.is_empty() {
            break;
        }
        cjk = next_cjk;
        other = next_other;
        rev_chars.push(ch);
    }
    rev_chars.into_iter().rev().collect()
}

fn trim_inline(text: &str, max_chars: usize) -> String {
    let flat = text.split_whitespace().collect::<Vec<_>>().join(" ");
    let count = flat.chars().count();
    if count <= max_chars {
        flat
    } else {
        let slice: String = flat.chars().take(max_chars).collect();
        format!("{slice}...")
    }
}

fn is_wide_or_cjk(ch: char) -> bool {
    let cp = ch as u32;
    (0x2E80..=0x9FFF).contains(&cp)
        || (0xF900..=0xFAFF).contains(&cp)
        || (0xAC00..=0xD7AF).contains(&cp)
        || (0xFF00..=0xFFEF).contains(&cp)
}
