use std::collections::HashSet;
use std::env;
use std::fs;
use std::io::Read;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

/// Default byte budget for combined global + project instruction documents (Codex-compatible 32 KiB).
pub const DEFAULT_PROJECT_DOC_MAX_BYTES: usize = 32 * 1024;
pub const OVERRIDE_FILENAME: &str = "AGENTS.override.md";
pub const PRIMARY_FILENAME: &str = "AGENTS.md";

const MIN_MAX_BYTES: usize = 1024;
const MAX_CONFIG_BYTES: usize = 256 * 1024;
const MAX_FILE_READ_BYTES: usize = 512 * 1024;

/// Origin scope of a discovered instruction document.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ProjectDocScope {
    Global,
    Project,
}

impl ProjectDocScope {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Global => "global",
            Self::Project => "project",
        }
    }
}

/// Configuration controlling hierarchical `AGENTS.md` / `AGENTS.override.md` discovery.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProjectDocConfig {
    pub max_bytes: usize,
    pub global_dir: Option<PathBuf>,
    pub fallback_filenames: Vec<String>,
}

impl Default for ProjectDocConfig {
    fn default() -> Self {
        let max_bytes = env::var("ATHENA_PROJECT_DOC_MAX_BYTES")
            .ok()
            .and_then(|s| s.trim().parse::<usize>().ok())
            .map(|n| n.clamp(MIN_MAX_BYTES, MAX_CONFIG_BYTES))
            .unwrap_or(DEFAULT_PROJECT_DOC_MAX_BYTES);

        let global_dir = env::var_os("ATHENA_HOME")
            .filter(|v| !v.is_empty())
            .map(PathBuf::from)
            .or_else(|| env::var_os("HOME").map(|h| PathBuf::from(h).join(".athena")));

        let fallback_filenames = match env::var("ATHENA_PROJECT_DOC_FALLBACKS") {
            Ok(raw) => raw
                .split(',')
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(ToString::to_string)
                .collect(),
            Err(_) => vec!["CLAUDE.md".to_string()],
        };

        Self {
            max_bytes,
            global_dir,
            fallback_filenames,
        }
    }
}

/// Single loaded instruction document retained in precedence order (`global -> root -> nested`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProjectDocEntry {
    pub scope: ProjectDocScope,
    pub path: String,
    pub display_path: String,
    pub filename: String,
    pub content: String,
    pub bytes: usize,
    pub truncated: bool,
}

/// Frozen snapshot of instruction documents loaded once at session start so `Message::system`
/// stays byte-for-byte invariant across turns for maximum KV prompt-cache hit rate.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProjectDocBundle {
    entries: Vec<ProjectDocEntry>,
    total_bytes: usize,
    max_bytes: usize,
    truncated: bool,
    rendered: Option<String>,
}

impl ProjectDocBundle {
    pub fn empty(max_bytes: usize) -> Self {
        Self {
            entries: Vec::new(),
            total_bytes: 0,
            max_bytes,
            truncated: false,
            rendered: None,
        }
    }

    pub fn for_workspace(workspace_root: impl AsRef<Path>) -> Self {
        Self::load(workspace_root, &ProjectDocConfig::default())
    }

    pub fn load(workspace_root: impl AsRef<Path>, config: &ProjectDocConfig) -> Self {
        let mut entries = Vec::new();
        let mut seen_canonical: HashSet<PathBuf> = HashSet::new();
        let mut remaining = config.max_bytes;
        let mut any_truncated = false;

        // 1. Global scope (`$ATHENA_HOME` or `~/.athena`).
        if let Some(global_dir) = &config.global_dir
            && let Ok(canon_global) = fs::canonicalize(global_dir)
            && canon_global.is_dir()
        {
            let candidates = [OVERRIDE_FILENAME, PRIMARY_FILENAME];
            if let Some((canon_file, filename, content)) =
                pick_first_non_empty(&canon_global, &canon_global, &candidates)
                && seen_canonical.insert(canon_file.clone())
            {
                if remaining == 0 {
                    any_truncated = true;
                } else {
                    let (slice, was_truncated) = truncate_utf8_bytes(&content, remaining);
                    let used = slice.len();
                    remaining = remaining.saturating_sub(used);
                    if was_truncated {
                        any_truncated = true;
                    }
                    entries.push(ProjectDocEntry {
                        scope: ProjectDocScope::Global,
                        path: canon_file.display().to_string(),
                        display_path: format!("~/.athena/{filename}"),
                        filename: filename.to_string(),
                        content: slice.to_string(),
                        bytes: used,
                        truncated: was_truncated,
                    });
                }
            }
        }

        // 2. Project scope: walk up to `.git` root (if any), then descend root -> workspace_root.
        let ws_raw = workspace_root.as_ref();
        if let Ok(canon_ws) = fs::canonicalize(ws_raw)
            && canon_ws.is_dir()
        {
            let project_root = find_project_root(&canon_ws);
            let dir_chain = build_dir_chain(&project_root, &canon_ws);

            let mut rel_candidates: Vec<String> = vec![
                OVERRIDE_FILENAME.to_string(),
                PRIMARY_FILENAME.to_string(),
                format!(".athena/{OVERRIDE_FILENAME}"),
                format!(".athena/{PRIMARY_FILENAME}"),
            ];
            for fb in &config.fallback_filenames {
                let clean = fb.trim().trim_start_matches("./");
                if !clean.is_empty()
                    && !clean.contains("..")
                    && !Path::new(clean).is_absolute()
                    && !rel_candidates.iter().any(|c| c == clean)
                {
                    rel_candidates.push(clean.to_string());
                }
            }
            let candidate_refs: Vec<&str> = rel_candidates.iter().map(String::as_str).collect();

            for dir in dir_chain {
                let Some((canon_file, rel_name, content)) =
                    pick_first_non_empty(&dir, &project_root, &candidate_refs)
                else {
                    continue;
                };
                if !seen_canonical.insert(canon_file.clone()) {
                    continue;
                }
                if remaining == 0 {
                    any_truncated = true;
                    break;
                }
                let (slice, was_truncated) = truncate_utf8_bytes(&content, remaining);
                let used = slice.len();
                remaining = remaining.saturating_sub(used);
                if was_truncated {
                    any_truncated = true;
                }
                let display_path = canon_file
                    .strip_prefix(&project_root)
                    .map(|p| p.display().to_string())
                    .unwrap_or_else(|_| rel_name.to_string());
                let filename = canon_file
                    .file_name()
                    .map(|n| n.to_string_lossy().to_string())
                    .unwrap_or_else(|| rel_name.to_string());

                entries.push(ProjectDocEntry {
                    scope: ProjectDocScope::Project,
                    path: canon_file.display().to_string(),
                    display_path,
                    filename,
                    content: slice.to_string(),
                    bytes: used,
                    truncated: was_truncated,
                });
            }
        }

        let total_bytes: usize = entries.iter().map(|e| e.bytes).sum();
        let rendered = render_entries(&entries);

        Self {
            entries,
            total_bytes,
            max_bytes: config.max_bytes,
            truncated: any_truncated,
            rendered,
        }
    }

    pub fn entries(&self) -> &[ProjectDocEntry] {
        &self.entries
    }

    pub fn total_bytes(&self) -> usize {
        self.total_bytes
    }

    pub fn max_bytes(&self) -> usize {
        self.max_bytes
    }

    pub fn is_truncated(&self) -> bool {
        self.truncated
    }

    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    pub fn render_system_section(&self) -> Option<&str> {
        self.rendered.as_deref()
    }
}

fn find_project_root(canonical_ws: &Path) -> PathBuf {
    let mut cursor = canonical_ws;
    loop {
        let marker = cursor.join(".git");
        if marker.exists() {
            return cursor.to_path_buf();
        }
        let Some(parent) = cursor.parent() else {
            break;
        };
        if parent == cursor {
            break;
        }
        cursor = parent;
    }
    canonical_ws.to_path_buf()
}

fn build_dir_chain(project_root: &Path, workspace_root: &Path) -> Vec<PathBuf> {
    let mut chain = Vec::new();
    let mut cursor = workspace_root;
    loop {
        chain.push(cursor.to_path_buf());
        if cursor == project_root {
            break;
        }
        let Some(parent) = cursor.parent() else {
            break;
        };
        if parent == cursor || !parent.starts_with(project_root) {
            break;
        }
        cursor = parent;
    }
    chain.reverse();
    chain
}

fn pick_first_non_empty<'a>(
    dir: &Path,
    boundary_root: &Path,
    candidates: &'a [&'a str],
) -> Option<(PathBuf, &'a str, String)> {
    for rel in candidates {
        let target = dir.join(rel);
        let Ok(meta) = fs::symlink_metadata(&target) else {
            continue;
        };
        if meta.file_type().is_dir() {
            continue;
        }
        let Ok(canon_file) = fs::canonicalize(&target) else {
            continue;
        };
        if !canon_file.starts_with(boundary_root) || !canon_file.is_file() {
            continue;
        }
        let Some(raw) = read_bounded_utf8(&canon_file, MAX_FILE_READ_BYTES) else {
            continue;
        };
        let cleaned = raw
            .trim_start_matches('\u{feff}')
            .replace("\r\n", "\n")
            .trim()
            .to_string();
        if !cleaned.is_empty() {
            return Some((canon_file, rel, cleaned));
        }
    }
    None
}

fn read_bounded_utf8(path: &Path, max_bytes: usize) -> Option<String> {
    let file = fs::File::open(path).ok()?;
    let mut buf = Vec::new();
    file.take(max_bytes as u64).read_to_end(&mut buf).ok()?;
    // If truncated mid-UTF-8 sequence at the read cap, decode valid prefix cleanly.
    match String::from_utf8(buf) {
        Ok(s) => Some(s),
        Err(err) => {
            let valid_up_to = err.utf8_error().valid_up_to();
            if valid_up_to == 0 {
                None
            } else {
                let mut bytes = err.into_bytes();
                bytes.truncate(valid_up_to);
                String::from_utf8(bytes).ok()
            }
        }
    }
}

fn truncate_utf8_bytes(s: &str, max_bytes: usize) -> (&str, bool) {
    if s.len() <= max_bytes {
        return (s, false);
    }
    let mut end = max_bytes;
    while end > 0 && !s.is_char_boundary(end) {
        end -= 1;
    }
    (&s[..end], true)
}

fn render_entries(entries: &[ProjectDocEntry]) -> Option<String> {
    if entries.is_empty() {
        return None;
    }
    let mut parts = vec![
        "Project and user instructions (more specific directories override more general ones; system and safety policies always take precedence):".to_string(),
    ];
    for entry in entries {
        let safe_body = neutralize_instructions_close_tag(&entry.content);
        let suffix = if entry.truncated {
            "\n... [truncated at project_doc_max_bytes]"
        } else {
            ""
        };
        parts.push(format!(
            "<instructions scope=\"{}\" path=\"{}\">\n{}{}\n</instructions>",
            entry.scope.as_str(),
            escape_xml_attr(&entry.display_path),
            safe_body,
            suffix
        ));
    }
    Some(parts.join("\n\n"))
}

fn escape_xml_attr(raw: &str) -> String {
    raw.replace('&', "&amp;")
        .replace('"', "&quot;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
}

fn neutralize_instructions_close_tag(body: &str) -> String {
    let lower = body.to_ascii_lowercase();
    let needle = "</instructions>";
    if !lower.contains(needle) {
        return body.to_string();
    }
    let mut out = String::with_capacity(body.len() + 16);
    let mut cursor = 0usize;
    while let Some(rel) = lower[cursor..].find(needle) {
        let idx = cursor + rel;
        out.push_str(&body[cursor..idx]);
        out.push_str("&lt;/instructions&gt;");
        cursor = idx + needle.len();
    }
    out.push_str(&body[cursor..]);
    out
}
