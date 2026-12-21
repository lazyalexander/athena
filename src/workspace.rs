use std::ffi::OsString;
use std::fs;
use std::io::{BufRead, BufReader, Read};
use std::path::{Component, Path, PathBuf};

use serde_json::Value;

use crate::fs_atomic::{FileFingerprint, atomic_write_file, atomic_write_file_checked};
use crate::sandbox::{SandboxMode, SharedSandboxPolicy};
use crate::tool::{FnTool, ToolRegistry};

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
        let trimmed = rel.trim();
        if trimmed.is_empty() || trimmed == "." {
            return Err("file path is required".into());
        }
        if old_text.is_empty() {
            return Err("old_text must not be empty".into());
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

        let match_count = content.matches(old_text).count();
        if match_count == 0 {
            return Err(format!(
                "old_text not found in '{trimmed}'; inspect the file with read_file and provide exact matching text"
            ));
        }
        if match_count > 1 && !replace_all {
            return Err(format!(
                "old_text matched {match_count} locations in '{trimmed}'; include more surrounding context or set replace_all=true"
            ));
        }

        let updated = if replace_all {
            content.replace(old_text, new_text)
        } else {
            content.replacen(old_text, new_text, 1)
        };
        let replaced = if replace_all { match_count } else { 1 };

        atomic_write_file_checked(&target, updated.as_bytes(), Some(&fingerprint))
            .map_err(|e| format!("failed to write {trimmed}: {e}"))?;
        Ok(format!(
            "edited {trimmed}: replaced {replaced} occurrence(s) ({} -> {} bytes)",
            content.len(),
            updated.len()
        ))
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
    /// skipping symlinks and build/VCS directories.
    pub fn find_files(&self, rel_dir: &str, pattern: Option<&str>) -> Result<Vec<String>, String> {
        let start = self.resolve_inside(rel_dir)?;
        let pat = pattern.map(str::trim).filter(|s| !s.is_empty());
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
        if query.is_empty() {
            return Err("query must not be empty".into());
        }
        let start = self.resolve_inside(rel_dir)?;
        let pat = file_pattern.map(str::trim).filter(|s| !s.is_empty());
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
                &mut walk_truncated,
                MAX_GREP_FILES_SCANNED,
            );
            files.sort();
        } else {
            return Err(format!("path not found: {rel_dir}"));
        }

        let mut hits = Vec::new();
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

            let Ok(full_file) = fs::File::open(&abs) else {
                continue;
            };
            let reader = BufReader::new(full_file);
            for (idx, line_res) in reader.lines().enumerate() {
                let Ok(line) = line_res else {
                    break;
                };
                let matched = if case_sensitive {
                    line.contains(&needle)
                } else {
                    line.to_lowercase().contains(&needle)
                };
                if matched {
                    let snippet = truncate_snippet(line.trim(), 200);
                    hits.push(format!("{rel_str}:{}: {snippet}", idx + 1));
                    if hits.len() >= MAX_GREP_MATCHES {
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

fn walk_workspace_files(
    root: &Path,
    current: &Path,
    depth: usize,
    out: &mut Vec<String>,
    pattern: Option<&str>,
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
        if ft.is_dir() {
            walk_workspace_files(root, &path, depth + 1, out, pattern, truncated, limit);
        } else if ft.is_file()
            && let Ok(rel) = path.strip_prefix(root)
        {
            let rel_str = rel.display().to_string();
            if matches_file_pattern(&rel_str, pattern) {
                out.push(rel_str);
            }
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

fn is_protected_write_target(ws_root: &Path, target: &Path) -> bool {
    let Ok(rel) = target.strip_prefix(ws_root) else {
        return false;
    };
    let protected_prefixes = [
        Path::new(".athena/sessions"),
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
    register_workspace_tools_with_sandbox(tools, workspace, None);
}

/// Registers workspace tools with optional `SharedSandboxPolicy` enforcement so mutating
/// tools (`write_file`, `edit_file`, `delete_file`) honor `SandboxMode::ReadOnly` and custom
/// protected paths dynamically.
pub fn register_workspace_tools_with_sandbox(
    tools: &mut ToolRegistry,
    workspace: Workspace,
    sandbox_policy: Option<SharedSandboxPolicy>,
) {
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
        .with_parameters(
            r#"{"type":"object","properties":{"path":{"type":"string","description":"Relative directory path inside workspace (empty or '.' for root)"}}}"#,
        ),
    );

    let ws_find = workspace.clone();
    tools.register(
        FnTool::new(
            "find_files",
            "Recursively finds files inside the workspace matching an optional glob/substring pattern.",
            move |args| {
                let (path, pattern) = extract_find_args(args);
                let entries = ws_find.find_files(&path, pattern.as_deref())?;
                if entries.is_empty() {
                    Ok("(no matching files)".to_string())
                } else {
                    Ok(entries.join("\n"))
                }
            },
        )
        .with_parameters(
            r#"{"type":"object","properties":{"pattern":{"type":"string","description":"Optional glob (e.g. '*.rs') or substring to match file paths"},"path":{"type":"string","description":"Optional relative starting directory (default: workspace root)"}}}"#,
        ),
    );

    let ws_grep = workspace.clone();
    tools.register(
        FnTool::new(
            "grep_files",
            "Searches UTF-8 files inside the workspace for a text query and returns path:line: snippet matches.",
            move |args| {
                let (query, path, file_pattern, case_sensitive) = extract_grep_args(args)?;
                ws_grep.grep_files(&query, &path, file_pattern.as_deref(), case_sensitive)
            },
        )
        .with_parameters(
            r#"{"type":"object","properties":{"query":{"type":"string","description":"Text to search for"},"path":{"type":"string","description":"Optional relative directory or file to search within"},"file_pattern":{"type":"string","description":"Optional glob or substring filter on file paths (e.g. '*.rs')"},"case_sensitive":{"type":"boolean","description":"Whether matching is case-sensitive (default: true)"}},"required":["query"]}"#,
        ),
    );

    let ws_read = workspace.clone();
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
        .with_parameters(
            r#"{"type":"object","properties":{"path":{"type":"string","description":"Relative file path inside workspace"},"start_line":{"type":"integer","description":"Optional 1-based start line (inclusive)"},"end_line":{"type":"integer","description":"Optional 1-based end line (inclusive)"}},"required":["path"]}"#,
        ),
    );

    let ws_write = workspace.clone();
    let sb_write = sandbox_policy.clone();
    tools.register(
        FnTool::sensitive(
            "write_file",
            "Writes full text content to a relative file path inside the workspace (creates parent dirs).",
            move |args| {
                let (path, content) = extract_write_args(args)?;
                check_sandbox_write_policy(sb_write.as_ref(), &ws_write, &path)?;
                ws_write.write_file(&path, &content)
            },
        )
        .with_parameters(
            r#"{"type":"object","properties":{"path":{"type":"string","description":"Relative file path inside workspace"},"content":{"type":"string","description":"Text content to write"}},"required":["path","content"]}"#,
        ),
    );

    let ws_edit = workspace.clone();
    let sb_edit = sandbox_policy.clone();
    tools.register(
        FnTool::sensitive(
            "edit_file",
            "Replaces an exact text snippet inside an existing workspace file (unique match by default).",
            move |args| {
                let (path, old_text, new_text, replace_all) = extract_edit_args(args)?;
                check_sandbox_write_policy(sb_edit.as_ref(), &ws_edit, &path)?;
                ws_edit.edit_file(&path, &old_text, &new_text, replace_all)
            },
        )
        .with_parameters(
            r#"{"type":"object","properties":{"path":{"type":"string","description":"Relative file path inside workspace"},"old_text":{"type":"string","description":"Exact text to find and replace"},"new_text":{"type":"string","description":"Replacement text"},"replace_all":{"type":"boolean","description":"Replace all occurrences instead of requiring a unique match (default: false)"}},"required":["path","old_text","new_text"]}"#,
        ),
    );

    let ws_delete = workspace;
    let sb_delete = sandbox_policy;
    tools.register(
        FnTool::sensitive(
            "delete_file",
            "Deletes a single regular file inside the workspace.",
            move |args| {
                let path = extract_string_arg(args, &["path", "file", "filename", "input"]);
                check_sandbox_write_policy(sb_delete.as_ref(), &ws_delete, &path)?;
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

fn extract_find_args(raw: &str) -> (String, Option<String>) {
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
        return (path, pattern);
    }
    if trimmed.is_empty() {
        (String::new(), None)
    } else {
        (String::new(), Some(trimmed.to_string()))
    }
}

fn extract_grep_args(raw: &str) -> Result<(String, String, Option<String>, bool), String> {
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
        return Ok((query.to_string(), path, file_pattern, case_sensitive));
    }
    if trimmed.is_empty() {
        return Err("query is required".to_string());
    }
    Ok((trimmed.to_string(), String::new(), None, true))
}

fn extract_edit_args(raw: &str) -> Result<(String, String, String, bool), String> {
    let trimmed = raw.trim();
    let Value::Object(map) = serde_json::from_str::<Value>(trimmed)
        .map_err(|_| "edit_file requires JSON {\"path\",\"old_text\",\"new_text\"}".to_string())?
    else {
        return Err("edit_file requires a JSON object".to_string());
    };
    let path = ["path", "file", "filename"]
        .iter()
        .find_map(|k| map.get(*k).and_then(Value::as_str))
        .ok_or_else(|| "missing 'path' field in JSON arguments".to_string())?;
    let old_text = ["old_text", "target", "old"]
        .iter()
        .find_map(|k| map.get(*k).and_then(Value::as_str))
        .ok_or_else(|| "missing 'old_text' field in JSON arguments".to_string())?;
    let new_text = ["new_text", "replacement", "new"]
        .iter()
        .find_map(|k| map.get(*k).and_then(Value::as_str))
        .ok_or_else(|| "missing 'new_text' field in JSON arguments".to_string())?;
    let replace_all = map
        .get("replace_all")
        .and_then(Value::as_bool)
        .unwrap_or(false);
    Ok((
        path.to_string(),
        old_text.to_string(),
        new_text.to_string(),
        replace_all,
    ))
}
