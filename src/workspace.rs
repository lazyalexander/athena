use std::ffi::OsString;
use std::fs;
use std::io::{BufRead, BufReader, Read};
use std::path::{Component, Path, PathBuf};

use serde_json::Value;

use crate::checkpoint::SharedCheckpoints;
use crate::fs_atomic::{FileFingerprint, atomic_write_file, atomic_write_file_checked};
use crate::sandbox::{SandboxMode, SharedSandboxPolicy};
use crate::tool::{FnTool, ToolRegistry};
use crate::types::ToolCall;

/// A single search-and-replace hunk applied inside `Workspace::edit_file_hunks`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EditHunk {
    pub old_text: String,
    pub new_text: String,
    pub replace_all: bool,
}

const MAX_READ_BYTES: usize = 64 * 1024;
const MAX_EDIT_BYTES: usize = 2 * 1024 * 1024;
const MAX_SEARCH_FILE_BYTES: u64 = 1024 * 1024;
const MAX_WALK_DEPTH: usize = 16;
const MAX_FIND_RESULTS: usize = 200;
const MAX_GREP_MATCHES: usize = 100;
const MAX_GREP_FILES_SCANNED: usize = 2_000;
const MAX_LINE_SCAN_BYTES: usize = 16 * 1024 * 1024;

/// A workspace maps an agent environment to a concrete directory on disk.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Workspace {
    pub id: String,
    pub name: String,
    pub root: PathBuf,
}

impl Workspace {
    pub fn open(id: impl Into<String>, path: impl AsRef<Path>) -> Result<Self, String> {
        let raw = path.as_ref();
        if !raw.exists() {
            return Err(format!(
                "workspace folder does not exist: {}",
                raw.display()
            ));
        }
        if !raw.is_dir() {
            return Err(format!(
                "workspace path is not a directory: {}",
                raw.display()
            ));
        }
        let root = fs::canonicalize(raw)
            .map_err(|e| format!("failed to resolve workspace {}: {e}", raw.display()))?;
        let name = root
            .file_name()
            .map(|n| n.to_string_lossy().to_string())
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| root.display().to_string());

        Ok(Self {
            id: id.into(),
            name,
            root,
        })
    }

    fn normalize_lexical(&self, rel: &str) -> Result<PathBuf, String> {
        let trimmed = rel.trim();
        let candidate_rel = if trimmed.is_empty() || trimmed == "." {
            Path::new(".")
        } else {
            Path::new(trimmed)
        };

        if candidate_rel.is_absolute() {
            return Err("absolute paths are not allowed; use a path relative to workspace".into());
        }

        let mut normalized = self.root.clone();
        for comp in candidate_rel.components() {
            match comp {
                Component::CurDir => {}
                Component::Normal(seg) => normalized.push(seg),
                Component::ParentDir => {
                    if !normalized.pop() || !normalized.starts_with(&self.root) {
                        return Err("path escapes workspace root".into());
                    }
                }
                Component::RootDir | Component::Prefix(_) => {
                    return Err("path escapes workspace root".into());
                }
            }
        }
        Ok(normalized)
    }

    /// Resolves a relative path strictly within `self.root`, rejecting `..` or symlink escapes.
    pub fn resolve_inside(&self, rel: &str) -> Result<PathBuf, String> {
        let normalized = self.normalize_lexical(rel)?;

        // Reject dangling symlinks and resolve existing paths canonically.
        if let Ok(meta) = fs::symlink_metadata(&normalized) {
            if meta.file_type().is_symlink() && !normalized.exists() {
                return Err("dangling symlink is not allowed inside workspace".into());
            }
            let real = fs::canonicalize(&normalized)
                .map_err(|e| format!("failed to resolve path: {e}"))?;
            if !real.starts_with(&self.root) {
                return Err("symlink escapes workspace root".into());
            }
            return Ok(real);
        }

        // For non-existent targets, walk upward to the deepest existing ancestor,
        // verify it stays inside `self.root` after canonicalization, and rebuild
        // the resolved path from that canonical ancestor so internal symlinks
        // (e.g. `link -> .git/hooks`) cannot bypass protected-path guards.
        let mut cursor = normalized.as_path();
        let mut suffix: Vec<OsString> = Vec::new();
        while !cursor.exists() {
            if let Ok(meta) = fs::symlink_metadata(cursor)
                && meta.file_type().is_symlink()
            {
                return Err("dangling symlink ancestor is not allowed inside workspace".into());
            }
            let Some(name) = cursor.file_name() else {
                return Err("path escapes workspace root".into());
            };
            suffix.push(name.to_os_string());
            let Some(parent) = cursor.parent() else {
                return Err("path escapes workspace root".into());
            };
            cursor = parent;
        }

        let real_ancestor = fs::canonicalize(cursor)
            .map_err(|e| format!("failed to resolve ancestor path: {e}"))?;
        if !real_ancestor.starts_with(&self.root) {
            return Err("symlink ancestor escapes workspace root".into());
        }

        let mut resolved = real_ancestor;
        for part in suffix.into_iter().rev() {
            resolved.push(part);
        }
        Ok(resolved)
    }

    pub fn list_entries(&self, rel: &str) -> Result<Vec<String>, String> {
        let dir = self.resolve_inside(rel)?;
        if !dir.is_dir() {
            return Err(format!("not a directory: {}", dir.display()));
        }

        let mut entries = Vec::new();
        let rd = fs::read_dir(&dir).map_err(|e| format!("read_dir failed: {e}"))?;
        for item in rd {
            let item = item.map_err(|e| format!("read_dir entry error: {e}"))?;
            let name = item.file_name().to_string_lossy().to_string();
            if matches!(name.as_str(), ".git" | "target" | "node_modules") {
                continue;
            }
            let is_dir = item.file_type().map(|t| t.is_dir()).unwrap_or(false);
            if is_dir {
                entries.push(format!("{name}/"));
            } else {
                entries.push(name);
            }
        }
        entries.sort();
        Ok(entries)
    }

    pub fn read_file(&self, rel: &str) -> Result<String, String> {
        if rel.trim().is_empty() {
            return Err("file path is required".into());
        }
        let target = self.resolve_inside(rel)?;
        if !target.is_file() {
            return Err(format!("not a file: {rel}"));
        }
        let file = fs::File::open(&target).map_err(|e| format!("failed to read {rel}: {e}"))?;
        let total_len = file.metadata().map(|m| m.len()).unwrap_or(0);
        let mut bytes = Vec::new();
        file.take((MAX_READ_BYTES + 1) as u64)
            .read_to_end(&mut bytes)
            .map_err(|e| format!("failed to read {rel}: {e}"))?;
        if bytes.len() > MAX_READ_BYTES {
            let slice = String::from_utf8_lossy(&bytes[..MAX_READ_BYTES]);
            return Ok(format!(
                "{slice}\n\n... [truncated after {MAX_READ_BYTES} bytes, total {total_len} bytes]"
            ));
        }
        Ok(String::from_utf8_lossy(&bytes).to_string())
    }

    /// Reads a 1-based inclusive line range (`start_line..=end_line`) from a UTF-8 file
    /// with line numbers (`L{n}: ...`), capped at `MAX_READ_BYTES`.
    pub fn read_file_lines(
        &self,
        rel: &str,
        start_line: Option<usize>,
        end_line: Option<usize>,
    ) -> Result<String, String> {
        if rel.trim().is_empty() {
            return Err("file path is required".into());
        }
        let start = start_line.unwrap_or(1);
        if start == 0 {
            return Err("start_line must be >= 1".into());
        }
        if let Some(end) = end_line
            && end < start
        {
            return Err("end_line must be >= start_line".into());
        }

        let target = self.resolve_inside(rel)?;
        if !target.is_file() {
            return Err(format!("not a file: {rel}"));
        }
        let file = fs::File::open(&target).map_err(|e| format!("failed to read {rel}: {e}"))?;
        let mut reader = BufReader::new(file);

        let mut line_buf = String::new();
        let mut line_no = 0usize;
        let mut scanned_bytes = 0usize;
        let mut out = String::new();
        let mut first_shown: Option<usize> = None;
        let mut last_shown: usize = 0;
        let mut truncated = false;
        let mut scan_capped = false;

        loop {
            line_buf.clear();
            let n = reader
                .read_line(&mut line_buf)
                .map_err(|e| format!("failed to read {rel}: {e}"))?;
            if n == 0 {
                break;
            }
            scanned_bytes += n;
            line_no += 1;

            let in_range = line_no >= start && end_line.is_none_or(|e| line_no <= e);
            if in_range && !truncated {
                let text = line_buf.trim_end_matches(['\r', '\n']);
                let formatted = format!("L{line_no}: {text}\n");
                if out.len() + formatted.len() > MAX_READ_BYTES {
                    truncated = true;
                } else {
                    if first_shown.is_none() {
                        first_shown = Some(line_no);
                    }
                    last_shown = line_no;
                    out.push_str(&formatted);
                }
            }

            if scanned_bytes >= MAX_LINE_SCAN_BYTES {
                scan_capped = true;
                break;
            }
        }

        if line_no == 0 {
            return Ok("(empty file)".to_string());
        }
        if start > line_no {
            return Err(format!(
                "start_line {start} exceeds total lines ({line_no}) in {rel}"
            ));
        }

        let shown_start = first_shown.unwrap_or(start);
        let shown_end = last_shown.max(shown_start);
        let total_label = if scan_capped {
            format!("{line_no}+")
        } else {
            line_no.to_string()
        };
        let mut result = format!("[lines {shown_start}..{shown_end} of {total_label}]\n{out}");
        if truncated {
            result.push_str(&format!("\n... [truncated after {MAX_READ_BYTES} bytes]"));
        }
        Ok(result.trim_end_matches('\n').to_string())
    }

    pub fn write_file(&self, rel: &str, content: &str) -> Result<String, String> {
        let trimmed = rel.trim();
        if trimmed.is_empty() || trimmed == "." {
            return Err("file path is required".into());
        }
        let target = self.resolve_inside(trimmed)?;
        if is_protected_write_target(&self.root, &target) {
            return Err(format!(
                "write rejected by sandbox guard: '{trimmed}' targets a protected metadata or git config/hook path"
            ));
        }
        if let Some(parent) = target.parent() {
            fs::create_dir_all(parent)
                .map_err(|e| format!("failed to create parent directory: {e}"))?;
        }
        atomic_write_file(&target, content.as_bytes())
            .map_err(|e| format!("failed to write {trimmed}: {e}"))?;
        Ok(format!("wrote {} bytes to {trimmed}", content.len()))
    }

    /// Performs an exact local text replacement in an existing UTF-8 file inside the workspace.
    pub fn edit_file(
        &self,
        rel: &str,
        old_text: &str,
        new_text: &str,
        replace_all: bool,
    ) -> Result<String, String> {
        self.edit_file_hunks(
            rel,
            &[EditHunk {
                old_text: old_text.to_string(),
                new_text: new_text.to_string(),
                replace_all,
            }],
        )
    }

    /// Applies one or more search-and-replace hunks atomically against a single file fingerprint.
    /// If any hunk fails to match (or is ambiguous), nothing is written to disk.
    pub fn edit_file_hunks(&self, rel: &str, hunks: &[EditHunk]) -> Result<String, String> {
        let trimmed = rel.trim();
        if trimmed.is_empty() || trimmed == "." {
            return Err("file path is required".into());
        }
        if hunks.is_empty() {
            return Err("at least one edit hunk is required".into());
        }
        for (idx, h) in hunks.iter().enumerate() {
            if h.old_text.is_empty() {
                return Err(format!("hunk #{} old_text must not be empty", idx + 1));
            }
        }
        let target = self.resolve_inside(trimmed)?;
        if is_protected_write_target(&self.root, &target) {
            return Err(format!(
                "edit rejected by sandbox guard: '{trimmed}' targets a protected metadata or git config/hook path"
            ));
        }
        if !target.is_file() {
            return Err(format!("not a file: {trimmed}"));
        }

        let fingerprint = FileFingerprint::capture(&target)
            .map_err(|e| format!("failed to inspect {trimmed}: {e}"))?;
        let file = fs::File::open(&target).map_err(|e| format!("failed to read {trimmed}: {e}"))?;
        let mut raw = Vec::new();
        file.take((MAX_EDIT_BYTES + 1) as u64)
            .read_to_end(&mut raw)
            .map_err(|e| format!("failed to read {trimmed}: {e}"))?;
        if raw.len() > MAX_EDIT_BYTES {
            return Err(format!(
                "file '{trimmed}' exceeds edit size limit ({MAX_EDIT_BYTES} bytes)"
            ));
        }
        let content =
            String::from_utf8(raw).map_err(|_| format!("file '{trimmed}' is not valid UTF-8"))?;

        let (updated, total_replaced) = apply_edit_hunks(trimmed, &content, hunks)?;

        atomic_write_file_checked(&target, updated.as_bytes(), Some(&fingerprint))
            .map_err(|e| format!("failed to write {trimmed}: {e}"))?;
        let diff = unified_diff_preview(trimmed, &content, &updated, 40);
        if diff.is_empty() {
            Ok(format!(
                "edited {trimmed}: replaced {total_replaced} occurrence(s) ({} -> {} bytes)",
                content.len(),
                updated.len()
            ))
        } else {
            Ok(format!(
                "edited {trimmed}: replaced {total_replaced} occurrence(s) ({} -> {} bytes)\n{diff}",
                content.len(),
                updated.len()
            ))
        }
    }

    /// Generates a compact unified diff preview for mutating file tool calls prior to approval.
    pub fn preview_tool_call_diff(&self, call: &ToolCall) -> Option<String> {
        match call.name.as_str() {
            "edit_file" => {
                let (path, hunks) = extract_edit_hunks_args(&call.args).ok()?;
                let target = self.resolve_inside(&path).ok()?;
                if !target.is_file() {
                    return None;
                }
                let before = fs::read_to_string(&target).ok()?;
                let (after, _) = apply_edit_hunks(&path, &before, &hunks).ok()?;
                let diff = unified_diff_preview(&path, &before, &after, 40);
                if diff.is_empty() { None } else { Some(diff) }
            }
            "write_file" => {
                let (path, content) = extract_write_args(&call.args).ok()?;
                let target = self.resolve_inside(&path).ok()?;
                let before = if target.is_file() {
                    fs::read_to_string(&target).unwrap_or_default()
                } else {
                    String::new()
                };
                let diff = unified_diff_preview(&path, &before, &content, 40);
                if diff.is_empty() { None } else { Some(diff) }
            }
            "delete_file" => {
                let path = extract_string_arg(&call.args, &["path", "file", "filename", "input"]);
                let target = self.resolve_inside(&path).ok()?;
                if !target.is_file() {
                    return None;
                }
                let before = fs::read_to_string(&target).unwrap_or_default();
                let diff = unified_diff_preview(&path, &before, "", 24);
                if diff.is_empty() { None } else { Some(diff) }
            }
            _ => None,
        }
    }

    /// Deletes a single regular file inside the workspace (refuses directories, symlinks, and protected paths).
    pub fn delete_file(&self, rel: &str) -> Result<String, String> {
        let trimmed = rel.trim();
        if trimmed.is_empty() || trimmed == "." {
            return Err("file path is required".into());
        }
        // Check lexically normalized path first (resolving `sub/../link` and trailing slashes)
        // so deleting a symlink never follows it to the target file.
        let normalized = self.normalize_lexical(trimmed)?;
        if let Ok(raw_meta) = fs::symlink_metadata(&normalized)
            && raw_meta.file_type().is_symlink()
        {
            return Err(format!("refusing to delete symlink: {trimmed}"));
        }
        let target = self.resolve_inside(trimmed)?;
        if is_protected_write_target(&self.root, &target) {
            return Err(format!(
                "delete rejected by sandbox guard: '{trimmed}' targets a protected metadata or git config/hook path"
            ));
        }
        let meta = fs::symlink_metadata(&target)
            .map_err(|e| format!("failed to inspect {trimmed}: {e}"))?;
        if meta.file_type().is_symlink() {
            return Err(format!("refusing to delete symlink: {trimmed}"));
        }
        if !meta.is_file() {
            return Err(format!(
                "not a regular file (directories cannot be deleted): {trimmed}"
            ));
        }
        fs::remove_file(&target).map_err(|e| format!("failed to delete {trimmed}: {e}"))?;
        Ok(format!("deleted {trimmed}"))
    }

    /// Recursively searches for files matching an optional pattern (glob `*`/`?` or substring),
    /// respecting `.gitignore` and skipping symlinks and build/VCS directories.
    pub fn find_files(&self, rel_dir: &str, pattern: Option<&str>) -> Result<Vec<String>, String> {
        self.find_files_with_options(rel_dir, pattern, true)
    }

    pub fn find_files_with_options(
        &self,
        rel_dir: &str,
        pattern: Option<&str>,
        respect_gitignore: bool,
    ) -> Result<Vec<String>, String> {
        let start = self.resolve_inside(rel_dir)?;
        let pat = pattern.map(str::trim).filter(|s| !s.is_empty());
        let ignore = if respect_gitignore {
            Some(GitIgnoreMatcher::for_workspace(&self.root))
        } else {
            None
        };
        let mut results = Vec::new();
        let mut truncated = false;

        if start.is_file() {
            if let Ok(rel) = start.strip_prefix(&self.root) {
                let rel_str = rel.display().to_string();
                if matches_file_pattern(&rel_str, pat) {
                    results.push(rel_str);
                }
            }
            return Ok(results);
        }
        if !start.is_dir() {
            return Err(format!("not a directory: {rel_dir}"));
        }

        walk_workspace_files(
            &self.root,
            &start,
            0,
            &mut results,
            pat,
            ignore.as_ref(),
            &mut truncated,
            MAX_FIND_RESULTS,
        );
        results.sort();
        if truncated {
            results.push(format!("... [truncated at {MAX_FIND_RESULTS} files]"));
        }
        Ok(results)
    }

    /// Searches UTF-8 workspace files for `query`, returning `path:line: snippet` hits.
    pub fn grep_files(
        &self,
        query: &str,
        rel_dir: &str,
        file_pattern: Option<&str>,
        case_sensitive: bool,
    ) -> Result<String, String> {
        self.grep_files_with_options(query, rel_dir, file_pattern, case_sensitive, 0, false, true)
    }

    #[allow(clippy::too_many_arguments)]
    pub fn grep_files_with_options(
        &self,
        query: &str,
        rel_dir: &str,
        file_pattern: Option<&str>,
        case_sensitive: bool,
        context_lines: usize,
        use_pattern: bool,
        respect_gitignore: bool,
    ) -> Result<String, String> {
        if query.is_empty() {
            return Err("query must not be empty".into());
        }
        let ctx_lines = context_lines.min(5);
        let start = self.resolve_inside(rel_dir)?;
        let pat = file_pattern.map(str::trim).filter(|s| !s.is_empty());
        if let Some(rg_out) = self.try_ripgrep(
            query,
            &start,
            pat,
            case_sensitive,
            ctx_lines,
            use_pattern,
            respect_gitignore,
        ) {
            return Ok(rg_out);
        }
        let ignore = if respect_gitignore {
            Some(GitIgnoreMatcher::for_workspace(&self.root))
        } else {
            None
        };
        let needle = if case_sensitive {
            query.to_string()
        } else {
            query.to_lowercase()
        };

        let mut files = Vec::new();
        let mut walk_truncated = false;
        if start.is_file() {
            if let Ok(rel) = start.strip_prefix(&self.root) {
                let rel_str = rel.display().to_string();
                if matches_file_pattern(&rel_str, pat) {
                    files.push(rel_str);
                }
            }
        } else if start.is_dir() {
            walk_workspace_files(
                &self.root,
                &start,
                0,
                &mut files,
                pat,
                ignore.as_ref(),
                &mut walk_truncated,
                MAX_GREP_FILES_SCANNED,
            );
            files.sort();
        } else {
            return Err(format!("path not found: {rel_dir}"));
        }

        let mut hits = Vec::new();
        let mut match_count = 0usize;
        let mut capped = false;
        'outer: for rel_str in files {
            let abs = self.root.join(&rel_str);
            let Ok(meta) = fs::symlink_metadata(&abs) else {
                continue;
            };
            if meta.file_type().is_symlink()
                || !meta.is_file()
                || meta.len() > MAX_SEARCH_FILE_BYTES
            {
                continue;
            }
            if path_starts_with_ignore_ascii_case(
                Path::new(&rel_str),
                Path::new(".athena/sessions"),
            ) {
                continue;
            }
            let Ok(mut file) = fs::File::open(&abs) else {
                continue;
            };
            let mut probe = [0u8; 4096];
            let Ok(probe_len) = file.read(&mut probe) else {
                continue;
            };
            if probe[..probe_len].contains(&0) {
                continue; // skip binary file
            }

            let Ok(content) = fs::read_to_string(&abs) else {
                continue;
            };
            let lines: Vec<&str> = content.lines().collect();
            let matched_indices: Vec<usize> = lines
                .iter()
                .enumerate()
                .filter_map(|(idx, line)| {
                    if line_matches_query(line, &needle, case_sensitive, use_pattern) {
                        Some(idx)
                    } else {
                        None
                    }
                })
                .collect();

            if matched_indices.is_empty() {
                continue;
            }

            if ctx_lines == 0 {
                for idx in matched_indices {
                    let snippet = truncate_snippet(lines[idx].trim(), 200);
                    hits.push(format!("{rel_str}:{}: {snippet}", idx + 1));
                    match_count += 1;
                    if match_count >= MAX_GREP_MATCHES {
                        capped = true;
                        break 'outer;
                    }
                }
            } else {
                let mut last_emitted: Option<usize> = None;
                let match_set: std::collections::HashSet<usize> =
                    matched_indices.iter().copied().collect();
                for idx in &matched_indices {
                    let start_idx = idx.saturating_sub(ctx_lines);
                    let end_idx = (*idx + ctx_lines).min(lines.len().saturating_sub(1));
                    if let Some(prev) = last_emitted
                        && start_idx > prev + 1
                    {
                        hits.push("--".to_string());
                    }
                    let begin = last_emitted.map(|p| start_idx.max(p + 1)).unwrap_or(start_idx);
                    for (ln, text) in lines.iter().enumerate().take(end_idx + 1).skip(begin) {
                        let snippet = truncate_snippet(text.trim(), 200);
                        if match_set.contains(&ln) {
                            hits.push(format!("{rel_str}:{}: {snippet}", ln + 1));
                            match_count += 1;
                        } else {
                            hits.push(format!("{rel_str}-{}- {snippet}", ln + 1));
                        }
                        last_emitted = Some(ln);
                    }
                    if match_count >= MAX_GREP_MATCHES {
                        capped = true;
                        break 'outer;
                    }
                }
            }
        }

        if hits.is_empty() {
            return Ok(format!("(no matches for '{query}')"));
        }
        if capped {
            hits.push(format!("... [truncated at {MAX_GREP_MATCHES} matches]"));
        } else if walk_truncated {
            hits.push(format!(
                "... [file scan capped at {MAX_GREP_FILES_SCANNED} files]"
            ));
        }
        Ok(hits.join("\n"))
    }
}

fn apply_edit_hunks(
    rel: &str,
    original: &str,
    hunks: &[EditHunk],
) -> Result<(String, usize), String> {
    let mut updated = original.to_string();
    let mut total_replaced = 0usize;
    for (idx, h) in hunks.iter().enumerate() {
        let match_count = updated.matches(&h.old_text).count();
        if match_count == 0 {
            return Err(format!(
                "hunk #{} old_text not found in '{rel}'; inspect the file with read_file and provide exact matching text",
                idx + 1
            ));
        }
        if match_count > 1 && !h.replace_all {
            return Err(format!(
                "hunk #{} old_text matched {match_count} locations in '{rel}'; include more surrounding context or set replace_all=true",
                idx + 1
            ));
        }
        if h.replace_all {
            updated = updated.replace(&h.old_text, &h.new_text);
            total_replaced += match_count;
        } else {
            updated = updated.replacen(&h.old_text, &h.new_text, 1);
            total_replaced += 1;
        }
    }
    Ok((updated, total_replaced))
}

/// Pure-Rust compact unified diff preview with 2 lines of surrounding context.
pub fn unified_diff_preview(path: &str, before: &str, after: &str, max_lines: usize) -> String {
    if before == after {
        return String::new();
    }
    let old_lines: Vec<&str> = before.lines().collect();
    let new_lines: Vec<&str> = after.lines().collect();

    let mut prefix = 0usize;
    while prefix < old_lines.len()
        && prefix < new_lines.len()
        && old_lines[prefix] == new_lines[prefix]
    {
        prefix += 1;
    }

    let mut suffix = 0usize;
    while suffix < old_lines.len().saturating_sub(prefix)
        && suffix < new_lines.len().saturating_sub(prefix)
        && old_lines[old_lines.len() - 1 - suffix] == new_lines[new_lines.len() - 1 - suffix]
    {
        suffix += 1;
    }

    let ctx = 2usize;
    let old_change_end = old_lines.len().saturating_sub(suffix);
    let new_change_end = new_lines.len().saturating_sub(suffix);
    let start_ctx = prefix.saturating_sub(ctx);
    let end_ctx_old = (old_change_end + ctx).min(old_lines.len());
    let end_ctx_new = (new_change_end + ctx).min(new_lines.len());

    let mut out = vec![
        format!("--- a/{path}"),
        format!("+++ b/{path}"),
        format!(
            "@@ -{},{} +{},{} @@",
            start_ctx + 1,
            end_ctx_old.saturating_sub(start_ctx),
            start_ctx + 1,
            end_ctx_new.saturating_sub(start_ctx)
        ),
    ];

    for line in &old_lines[start_ctx..prefix] {
        out.push(format!(" {line}"));
    }
    for line in &old_lines[prefix..old_change_end] {
        out.push(format!("-{line}"));
    }
    for line in &new_lines[prefix..new_change_end] {
        out.push(format!("+{line}"));
    }
    for line in &old_lines[old_change_end..end_ctx_old] {
        out.push(format!(" {line}"));
    }

    let limit = max_lines.max(6);
    if out.len() > limit {
        let omitted = out.len() - limit;
        out.truncate(limit);
        out.push(format!("... ({omitted} more diff line(s) omitted)"));
    }
    out.join("\n")
}

fn line_matches_query(line: &str, needle: &str, case_sensitive: bool, use_pattern: bool) -> bool {
    let hay = if case_sensitive {
        std::borrow::Cow::Borrowed(line)
    } else {
        std::borrow::Cow::Owned(line.to_lowercase())
    };
    if !use_pattern {
        return hay.contains(needle);
    }
    for branch in needle.split('|') {
        let b = branch.trim();
        if b.is_empty() {
            continue;
        }
        let anchored_start = b.starts_with('^');
        let anchored_end = b.ends_with('$') && b.len() > usize::from(anchored_start);
        let core = b
            .strip_prefix('^')
            .unwrap_or(b)
            .strip_suffix('$')
            .unwrap_or_else(|| b.strip_prefix('^').unwrap_or(b));
        let mut pat = String::new();
        if !anchored_start {
            pat.push('*');
        }
        pat.push_str(core);
        if !anchored_end {
            pat.push('*');
        }
        if wildcard_match_ignore_ascii_case(&pat, &hay) {
            return true;
        }
    }
    false
}

struct GitIgnoreRule {
    negated: bool,
    dir_only: bool,
    anchored: bool,
    pattern: String,
}

struct GitIgnoreMatcher {
    rules: Vec<GitIgnoreRule>,
}

impl GitIgnoreMatcher {
    fn for_workspace(root: &Path) -> Self {
        let mut rules = Vec::new();
        for rel in [".gitignore", ".git/info/exclude"] {
            if let Ok(raw) = fs::read_to_string(root.join(rel)) {
                for line in raw.lines() {
                    if let Some(rule) = parse_gitignore_line(line) {
                        rules.push(rule);
                    }
                }
            }
        }
        Self { rules }
    }

    fn is_ignored(&self, rel_path: &str, is_dir: bool) -> bool {
        let rel_norm = rel_path.replace('\\', "/");
        let basename = Path::new(&rel_norm)
            .file_name()
            .and_then(|n| n.to_str())
            .unwrap_or(&rel_norm);

        let mut ignored = false;
        for rule in &self.rules {
            if rule.dir_only && !is_dir {
                continue;
            }
            let matched = if rule.anchored || rule.pattern.contains('/') {
                let pat = rule.pattern.trim_start_matches('/');
                if let Some(stripped) = pat.strip_prefix("**/") {
                    wildcard_match_ignore_ascii_case(stripped, &rel_norm)
                        || wildcard_match_ignore_ascii_case(stripped, basename)
                } else {
                    wildcard_match_ignore_ascii_case(pat, &rel_norm)
                }
            } else {
                wildcard_match_ignore_ascii_case(&rule.pattern, basename)
                    || wildcard_match_ignore_ascii_case(&rule.pattern, &rel_norm)
            };
            if matched {
                ignored = !rule.negated;
            }
        }
        ignored
    }
}

fn parse_gitignore_line(raw: &str) -> Option<GitIgnoreRule> {
    let trimmed = raw.trim();
    if trimmed.is_empty() || trimmed.starts_with('#') {
        return None;
    }
    let (negated, rest) = if let Some(r) = trimmed.strip_prefix('!') {
        (true, r)
    } else {
        (false, trimmed)
    };
    let (dir_only, rest) = if let Some(r) = rest.strip_suffix('/') {
        (true, r)
    } else {
        (false, rest)
    };
    let anchored = rest.starts_with('/');
    let pattern = rest.trim_start_matches('/').to_string();
    if pattern.is_empty() {
        return None;
    }
    Some(GitIgnoreRule {
        negated,
        dir_only,
        anchored,
        pattern,
    })
}

#[allow(clippy::too_many_arguments)]
fn walk_workspace_files(
    root: &Path,
    current: &Path,
    depth: usize,
    out: &mut Vec<String>,
    pattern: Option<&str>,
    ignore: Option<&GitIgnoreMatcher>,
    truncated: &mut bool,
    limit: usize,
) {
    if depth >= MAX_WALK_DEPTH {
        return;
    }
    let Ok(rd) = fs::read_dir(current) else {
        return;
    };
    let mut entries: Vec<fs::DirEntry> = rd.flatten().collect();
    entries.sort_by_key(|e| e.file_name());

    for entry in entries {
        if out.len() >= limit {
            *truncated = true;
            return;
        }
        let Ok(ft) = entry.file_type() else {
            continue;
        };
        if ft.is_symlink() {
            continue;
        }
        let name = entry.file_name().to_string_lossy().to_string();
        if matches!(name.as_str(), ".git" | "target" | "node_modules") {
            continue;
        }
        let path = entry.path();
        let Ok(rel) = path.strip_prefix(root) else {
            continue;
        };
        let rel_str = rel.display().to_string();
        let is_dir = ft.is_dir();
        if let Some(ig) = ignore
            && ig.is_ignored(&rel_str, is_dir)
        {
            continue;
        }
        if is_dir {
            walk_workspace_files(root, &path, depth + 1, out, pattern, ignore, truncated, limit);
        } else if ft.is_file() && matches_file_pattern(&rel_str, pattern) {
            out.push(rel_str);
        }
    }
}

fn matches_file_pattern(rel_path: &str, pattern: Option<&str>) -> bool {
    let Some(pat) = pattern else {
        return true;
    };
    let basename = Path::new(rel_path)
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or(rel_path);
    if pat.contains('*') || pat.contains('?') {
        wildcard_match_ignore_ascii_case(pat, rel_path)
            || wildcard_match_ignore_ascii_case(pat, basename)
    } else {
        let lower_pat = pat.to_ascii_lowercase();
        rel_path.to_ascii_lowercase().contains(&lower_pat)
    }
}

fn wildcard_match_ignore_ascii_case(pattern: &str, text: &str) -> bool {
    let p: Vec<char> = pattern.chars().map(|c| c.to_ascii_lowercase()).collect();
    let t: Vec<char> = text.chars().map(|c| c.to_ascii_lowercase()).collect();
    let (mut pi, mut ti) = (0usize, 0usize);
    let (mut star_idx, mut match_idx) = (None, 0usize);

    while ti < t.len() {
        if pi < p.len() && (p[pi] == '?' || p[pi] == t[ti]) {
            pi += 1;
            ti += 1;
        } else if pi < p.len() && p[pi] == '*' {
            star_idx = Some(pi);
            match_idx = ti;
            pi += 1;
        } else if let Some(s) = star_idx {
            pi = s + 1;
            match_idx += 1;
            ti = match_idx;
        } else {
            return false;
        }
    }
    while pi < p.len() && p[pi] == '*' {
        pi += 1;
    }
    pi == p.len()
}

fn truncate_snippet(s: &str, max_chars: usize) -> String {
    let mut chars = s.chars();
    let head: String = chars.by_ref().take(max_chars).collect();
    if chars.next().is_some() {
        format!("{head}...")
    } else {
        head
    }
}

impl Workspace {
    #[allow(clippy::too_many_arguments)]
    fn try_ripgrep(
        &self,
        query: &str,
        start: &Path,
        file_pattern: Option<&str>,
        case_sensitive: bool,
        context_lines: usize,
        use_pattern: bool,
        respect_gitignore: bool,
    ) -> Option<String> {
        let mut cmd = std::process::Command::new("rg");
        cmd.arg("--no-heading")
            .arg("--line-number")
            .arg("--color=never")
            .arg("--max-filesize")
            .arg("2M")
            .arg("--max-count")
            .arg("200")
            .arg("--hidden")
            .arg("-g")
            .arg("!.git/**");
        if !respect_gitignore {
            cmd.arg("--no-ignore");
        }
        if !use_pattern {
            cmd.arg("-F");
        }
        if !case_sensitive {
            cmd.arg("-i");
        }
        if context_lines > 0 {
            cmd.arg("-C").arg(context_lines.to_string());
        }
        if let Some(glob) = file_pattern {
            if glob.contains('*') || glob.contains('?') || glob.contains('[') {
                cmd.arg("-g").arg(glob);
            } else {
                cmd.arg("-g").arg(format!("*{glob}*"));
            }
        }
        cmd.arg("-e").arg(query).arg(start).current_dir(&self.root);

        let output = cmd.output().ok()?;
        let code = output.status.code()?;
        if code == 1 {
            return Some("(no matches)".to_string());
        }
        if code != 0 {
            return None;
        }
        let text = String::from_utf8_lossy(&output.stdout);
        let root_prefix = format!("{}/", self.root.display());
        let mut lines: Vec<String> = Vec::new();
        let mut truncated = false;
        for line in text.lines() {
            if lines.len() >= 200 {
                truncated = true;
                break;
            }
            let cleaned = line.strip_prefix(&root_prefix).unwrap_or(line);
            lines.push(cleaned.to_string());
        }
        if lines.is_empty() {
            return Some("(no matches)".to_string());
        }
        let mut rendered = lines.join("\n");
        if truncated {
            rendered.push_str("\n... (truncated at 200 lines)");
        }
        Some(rendered)
    }
}

fn is_protected_write_target(ws_root: &Path, target: &Path) -> bool {
    let Ok(rel) = target.strip_prefix(ws_root) else {
        return false;
    };
    let protected_prefixes = [
        Path::new(".athena/sessions"),
        Path::new(".athena/memory"),
        Path::new(".athena/agents"),
        Path::new(".athena/mcp.json"),
        Path::new(".git/hooks"),
        Path::new(".git/config"),
    ];
    protected_prefixes
        .iter()
        .any(|p| path_starts_with_ignore_ascii_case(rel, p))
}

fn path_starts_with_ignore_ascii_case(path: &Path, prefix: &Path) -> bool {
    let mut path_comps = path.components();
    for p_comp in prefix.components() {
        let Some(t_comp) = path_comps.next() else {
            return false;
        };
        let p_str = p_comp.as_os_str().to_string_lossy();
        let t_str = t_comp.as_os_str().to_string_lossy();
        if !p_str.eq_ignore_ascii_case(&t_str) {
            return false;
        }
    }
    true
}

/// Extracts a string argument from either a JSON object `{"path": "..."}` or a plain string.
pub fn extract_string_arg(raw: &str, keys: &[&str]) -> String {
    let trimmed = raw.trim();
    if trimmed.starts_with('{')
        && let Ok(Value::Object(map)) = serde_json::from_str::<Value>(trimmed)
    {
        for key in keys {
            if let Some(Value::String(s)) = map.get(*key) {
                return s.clone();
            }
        }
        return String::new();
    }
    raw.to_string()
}

fn extract_write_args(raw: &str) -> Result<(String, String), String> {
    let trimmed = raw.trim();
    if trimmed.starts_with('{')
        && let Ok(Value::Object(map)) = serde_json::from_str::<Value>(trimmed)
    {
        let path = ["path", "file", "filename"]
            .iter()
            .find_map(|k| map.get(*k).and_then(Value::as_str))
            .ok_or_else(|| "missing 'path' field in JSON arguments".to_string())?;
        let content = ["content", "text", "body"]
            .iter()
            .find_map(|k| map.get(*k).and_then(Value::as_str))
            .ok_or_else(|| "missing string 'content' field in JSON arguments".to_string())?;
        return Ok((path.to_string(), content.to_string()));
    }
    let (path, content) = raw.split_once('\n').ok_or_else(|| {
        "expected '<path>\\n<content>' or JSON {\"path\",\"content\"}".to_string()
    })?;
    Ok((path.to_string(), content.to_string()))
}

/// Registers workspace-scoped file inspection, search, and edit tools on a `ToolRegistry`.
pub fn register_workspace_tools(tools: &mut ToolRegistry, workspace: Workspace) {
    register_workspace_tools_with_options(tools, workspace, None, None);
}

/// Registers workspace tools with optional `SharedSandboxPolicy` enforcement so mutating
/// tools (`write_file`, `edit_file`, `delete_file`) honor `SandboxMode::ReadOnly` and custom
/// protected paths dynamically.
pub fn register_workspace_tools_with_sandbox(
    tools: &mut ToolRegistry,
    workspace: Workspace,
    sandbox_policy: Option<SharedSandboxPolicy>,
) {
    register_workspace_tools_with_options(tools, workspace, sandbox_policy, None);
}

/// Registers ONLY read-only workspace tools (`list_files`, `find_files`, `grep_files`, `read_file`),
/// all marked parallel-safe so concurrent read batches can execute together.
pub fn register_readonly_workspace_tools(tools: &mut ToolRegistry, workspace: Workspace) {
    let ws_list = workspace.clone();
    tools.register(
        FnTool::new(
            "list_files",
            "Lists files and directories in a single workspace directory.",
            move |args| {
                let path = extract_string_arg(args, &["path", "dir", "subdir", "input"]);
                let entries = ws_list.list_entries(&path)?;
                if entries.is_empty() {
                    Ok("(empty directory)".to_string())
                } else {
                    Ok(entries.join("\n"))
                }
            },
        )
        .parallel_safe()
        .with_parameters(
            r#"{"type":"object","properties":{"path":{"type":"string","description":"Relative directory path inside workspace (empty or '.' for root)"}}}"#,
        ),
    );

    let ws_find = workspace.clone();
    tools.register(
        FnTool::new(
            "find_files",
            "Recursively finds files inside the workspace matching an optional glob/substring pattern (respects .gitignore by default).",
            move |args| {
                let (path, pattern, respect_gitignore) = extract_find_args(args);
                let entries =
                    ws_find.find_files_with_options(&path, pattern.as_deref(), respect_gitignore)?;
                if entries.is_empty() {
                    Ok("(no matching files)".to_string())
                } else {
                    Ok(entries.join("\n"))
                }
            },
        )
        .parallel_safe()
        .with_parameters(
            r#"{"type":"object","properties":{"pattern":{"type":"string","description":"Optional glob (e.g. '*.rs') or substring to match file paths"},"path":{"type":"string","description":"Optional relative starting directory (default: workspace root)"},"respect_gitignore":{"type":"boolean","description":"Skip entries matched by .gitignore (default: true)"}}}"#,
        ),
    );

    let ws_grep = workspace.clone();
    tools.register(
        FnTool::new(
            "grep_files",
            "Searches UTF-8 files inside the workspace (respecting .gitignore, using native ripgrep when available) with optional context_lines and regex/pattern matching.",
            move |args| {
                let (query, path, file_pattern, case_sensitive, context_lines, use_pattern, respect_gitignore) =
                    extract_grep_args(args)?;
                ws_grep.grep_files_with_options(
                    &query,
                    &path,
                    file_pattern.as_deref(),
                    case_sensitive,
                    context_lines,
                    use_pattern,
                    respect_gitignore,
                )
            },
        )
        .parallel_safe()
        .with_parameters(
            r#"{"type":"object","properties":{"query":{"type":"string","description":"Text or pattern to search for"},"path":{"type":"string","description":"Optional relative directory or file to search within"},"file_pattern":{"type":"string","description":"Optional glob or substring filter on file paths (e.g. '*.rs')"},"case_sensitive":{"type":"boolean","description":"Whether matching is case-sensitive (default: true)"},"context_lines":{"type":"integer","description":"Number of surrounding context lines to include (0-5, default: 0)"},"use_pattern":{"type":"boolean","description":"Enable ^, $, |, *, ? pattern matching (default: false)"},"respect_gitignore":{"type":"boolean","description":"Skip entries matched by .gitignore (default: true)"}},"required":["query"]}"#,
        ),
    );

    let ws_read = workspace;
    tools.register(
        FnTool::new(
            "read_file",
            "Reads a UTF-8 file relative to the workspace root, optionally sliced by 1-based start_line/end_line.",
            move |args| {
                let (path, start_line, end_line) = extract_read_args(args);
                if start_line.is_some() || end_line.is_some() {
                    ws_read.read_file_lines(&path, start_line, end_line)
                } else {
                    ws_read.read_file(&path)
                }
            },
        )
        .parallel_safe()
        .with_parameters(
            r#"{"type":"object","properties":{"path":{"type":"string","description":"Relative file path inside workspace"},"start_line":{"type":"integer","description":"Optional 1-based start line (inclusive)"},"end_line":{"type":"integer","description":"Optional 1-based end line (inclusive)"}},"required":["path"]}"#,
        ),
    );
}

/// Registers workspace tools with optional dynamic sandbox policy and turn-level file checkpoints.
pub fn register_workspace_tools_with_options(
    tools: &mut ToolRegistry,
    workspace: Workspace,
    sandbox_policy: Option<SharedSandboxPolicy>,
    checkpoints: Option<SharedCheckpoints>,
) {
    register_readonly_workspace_tools(tools, workspace.clone());

    let ws_write = workspace.clone();
    let sb_write = sandbox_policy.clone();
    let cp_write = checkpoints.clone();
    tools.register(
        FnTool::sensitive(
            "write_file",
            "Writes full text content to a relative file path inside the workspace (creates parent dirs).",
            move |args| {
                let (path, content) = extract_write_args(args)?;
                check_sandbox_write_policy(sb_write.as_ref(), &ws_write, &path)?;
                if let Some(cp) = &cp_write
                    && let Ok(resolved) = ws_write.resolve_inside(&path)
                    && let Ok(mut guard) = cp.lock()
                {
                    guard.record_before_write(&resolved);
                }
                ws_write.write_file(&path, &content)
            },
        )
        .with_parameters(
            r#"{"type":"object","properties":{"path":{"type":"string","description":"Relative file path inside workspace"},"content":{"type":"string","description":"Text content to write"}},"required":["path","content"]}"#,
        ),
    );

    let ws_edit = workspace.clone();
    let sb_edit = sandbox_policy.clone();
    let cp_edit = checkpoints.clone();
    tools.register(
        FnTool::sensitive(
            "edit_file",
            "Replaces exact text snippet(s) inside an existing workspace file atomically (single edit or multi-hunk 'edits' array) and returns a unified diff preview.",
            move |args| {
                let (path, hunks) = extract_edit_hunks_args(args)?;
                check_sandbox_write_policy(sb_edit.as_ref(), &ws_edit, &path)?;
                if let Some(cp) = &cp_edit
                    && let Ok(resolved) = ws_edit.resolve_inside(&path)
                    && let Ok(mut guard) = cp.lock()
                {
                    guard.record_before_write(&resolved);
                }
                ws_edit.edit_file_hunks(&path, &hunks)
            },
        )
        .with_parameters(
            r#"{"type":"object","properties":{"path":{"type":"string","description":"Relative file path inside workspace"},"old_text":{"type":"string","description":"Exact text to find and replace (single-hunk mode)"},"new_text":{"type":"string","description":"Replacement text (single-hunk mode)"},"replace_all":{"type":"boolean","description":"Replace all occurrences instead of requiring a unique match (default: false)"},"edits":{"type":"array","description":"Optional list of atomic hunks to apply together","items":{"type":"object","properties":{"old_text":{"type":"string"},"new_text":{"type":"string"},"replace_all":{"type":"boolean"}},"required":["old_text","new_text"]}}},"required":["path"]}"#,
        ),
    );

    let ws_delete = workspace;
    let sb_delete = sandbox_policy;
    let cp_delete = checkpoints;
    tools.register(
        FnTool::sensitive(
            "delete_file",
            "Deletes a single regular file inside the workspace.",
            move |args| {
                let path = extract_string_arg(args, &["path", "file", "filename", "input"]);
                check_sandbox_write_policy(sb_delete.as_ref(), &ws_delete, &path)?;
                if let Some(cp) = &cp_delete
                    && let Ok(resolved) = ws_delete.resolve_inside(&path)
                    && let Ok(mut guard) = cp.lock()
                {
                    guard.record_before_write(&resolved);
                }
                ws_delete.delete_file(&path)
            },
        )
        .with_parameters(
            r#"{"type":"object","properties":{"path":{"type":"string","description":"Relative file path to delete"}},"required":["path"]}"#,
        ),
    );
}

fn check_sandbox_write_policy(
    policy: Option<&SharedSandboxPolicy>,
    workspace: &Workspace,
    rel: &str,
) -> Result<(), String> {
    let Some(shared) = policy else {
        return Ok(());
    };
    let Ok(guard) = shared.lock() else {
        return Ok(());
    };
    if guard.mode == SandboxMode::ReadOnly {
        return Err(
            "write rejected by sandbox policy: session is in read_only mode (switch via /sandbox ws)"
                .to_string(),
        );
    }
    if let Ok(resolved) = workspace.resolve_inside(rel)
        && let Ok(rel_norm) = resolved.strip_prefix(&workspace.root)
        && guard.is_protected_workspace_rel(rel_norm)
    {
        return Err(format!(
            "write rejected by sandbox policy: '{rel}' targets a protected workspace path"
        ));
    }
    Ok(())
}

fn extract_read_args(raw: &str) -> (String, Option<usize>, Option<usize>) {
    let trimmed = raw.trim();
    if trimmed.starts_with('{')
        && let Ok(Value::Object(map)) = serde_json::from_str::<Value>(trimmed)
    {
        let path = ["path", "file", "filename", "input"]
            .iter()
            .find_map(|k| map.get(*k).and_then(Value::as_str))
            .unwrap_or("")
            .to_string();
        let start = map
            .get("start_line")
            .and_then(Value::as_u64)
            .and_then(|v| usize::try_from(v).ok());
        let end = map
            .get("end_line")
            .and_then(Value::as_u64)
            .and_then(|v| usize::try_from(v).ok());
        return (path, start, end);
    }
    (raw.to_string(), None, None)
}

fn extract_find_args(raw: &str) -> (String, Option<String>, bool) {
    let trimmed = raw.trim();
    if trimmed.starts_with('{')
        && let Ok(Value::Object(map)) = serde_json::from_str::<Value>(trimmed)
    {
        let path = ["path", "dir", "subdir"]
            .iter()
            .find_map(|k| map.get(*k).and_then(Value::as_str))
            .unwrap_or("")
            .to_string();
        let pattern = ["pattern", "query", "glob", "name"]
            .iter()
            .find_map(|k| map.get(*k).and_then(Value::as_str))
            .map(ToString::to_string);
        let respect_gitignore = map
            .get("respect_gitignore")
            .and_then(Value::as_bool)
            .unwrap_or(true);
        return (path, pattern, respect_gitignore);
    }
    if trimmed.is_empty() {
        (String::new(), None, true)
    } else {
        (String::new(), Some(trimmed.to_string()), true)
    }
}

#[allow(clippy::type_complexity)]
fn extract_grep_args(
    raw: &str,
) -> Result<(String, String, Option<String>, bool, usize, bool, bool), String> {
    let trimmed = raw.trim();
    if trimmed.starts_with('{')
        && let Ok(Value::Object(map)) = serde_json::from_str::<Value>(trimmed)
    {
        let query = ["query", "pattern", "text", "input"]
            .iter()
            .find_map(|k| map.get(*k).and_then(Value::as_str))
            .filter(|s| !s.is_empty())
            .ok_or_else(|| "missing non-empty 'query' field in JSON arguments".to_string())?;
        let path = ["path", "dir", "subdir"]
            .iter()
            .find_map(|k| map.get(*k).and_then(Value::as_str))
            .unwrap_or("")
            .to_string();
        let file_pattern = ["file_pattern", "glob", "include"]
            .iter()
            .find_map(|k| map.get(*k).and_then(Value::as_str))
            .map(ToString::to_string);
        let case_sensitive = map
            .get("case_sensitive")
            .and_then(Value::as_bool)
            .unwrap_or(true);
        let context_lines = map
            .get("context_lines")
            .and_then(Value::as_u64)
            .map(|v| (v as usize).min(5))
            .unwrap_or(0);
        let use_pattern = map
            .get("use_pattern")
            .or_else(|| map.get("regex"))
            .and_then(Value::as_bool)
            .unwrap_or(false);
        let respect_gitignore = map
            .get("respect_gitignore")
            .and_then(Value::as_bool)
            .unwrap_or(true);
        return Ok((
            query.to_string(),
            path,
            file_pattern,
            case_sensitive,
            context_lines,
            use_pattern,
            respect_gitignore,
        ));
    }
    if trimmed.is_empty() {
        return Err("query is required".to_string());
    }
    Ok((trimmed.to_string(), String::new(), None, true, 0, false, true))
}

fn extract_edit_hunks_args(raw: &str) -> Result<(String, Vec<EditHunk>), String> {
    let trimmed = raw.trim();
    let Value::Object(map) = serde_json::from_str::<Value>(trimmed).map_err(|_| {
        "edit_file requires JSON {\"path\",\"old_text\",\"new_text\"} or {\"path\",\"edits\":[...]}"
            .to_string()
    })?
    else {
        return Err("edit_file requires a JSON object".to_string());
    };
    let path = ["path", "file", "filename"]
        .iter()
        .find_map(|k| map.get(*k).and_then(Value::as_str))
        .ok_or_else(|| "missing 'path' field in JSON arguments".to_string())?
        .to_string();

    if let Some(Value::Array(arr)) = map.get("edits") {
        let mut hunks = Vec::with_capacity(arr.len());
        for (idx, item) in arr.iter().enumerate() {
            let Value::Object(hmap) = item else {
                return Err(format!("edits[{idx}] must be an object"));
            };
            let old_text = ["old_text", "target", "old"]
                .iter()
                .find_map(|k| hmap.get(*k).and_then(Value::as_str))
                .ok_or_else(|| format!("missing 'old_text' in edits[{idx}]"))?
                .to_string();
            let new_text = ["new_text", "replacement", "new"]
                .iter()
                .find_map(|k| hmap.get(*k).and_then(Value::as_str))
                .ok_or_else(|| format!("missing 'new_text' in edits[{idx}]"))?
                .to_string();
            let replace_all = hmap
                .get("replace_all")
                .and_then(Value::as_bool)
                .unwrap_or(false);
            hunks.push(EditHunk {
                old_text,
                new_text,
                replace_all,
            });
        }
        return Ok((path, hunks));
    }

    let old_text = ["old_text", "target", "old"]
        .iter()
        .find_map(|k| map.get(*k).and_then(Value::as_str))
        .ok_or_else(|| "missing 'old_text' field in JSON arguments".to_string())?
        .to_string();
    let new_text = ["new_text", "replacement", "new"]
        .iter()
        .find_map(|k| map.get(*k).and_then(Value::as_str))
        .ok_or_else(|| "missing 'new_text' field in JSON arguments".to_string())?
        .to_string();
    let replace_all = map
        .get("replace_all")
        .and_then(Value::as_bool)
        .unwrap_or(false);
    Ok((
        path,
        vec![EditHunk {
            old_text,
            new_text,
            replace_all,
        }],
    ))
}
