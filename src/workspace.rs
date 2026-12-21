use std::ffi::OsString;
use std::fs;
use std::io::Read;
use std::path::{Component, Path, PathBuf};

use serde_json::Value;

use crate::tool::{FnTool, ToolRegistry};

const MAX_READ_BYTES: usize = 64 * 1024;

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

    /// Resolves a relative path strictly within `self.root`, rejecting `..` or symlink escapes.
    pub fn resolve_inside(&self, rel: &str) -> Result<PathBuf, String> {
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
        fs::write(&target, content).map_err(|e| format!("failed to write {trimmed}: {e}"))?;
        Ok(format!("wrote {} bytes to {trimmed}", content.len()))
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

/// Registers workspace-scoped file inspection and write tools on a `ToolRegistry`.
pub fn register_workspace_tools(tools: &mut ToolRegistry, workspace: Workspace) {
    let ws_list = workspace.clone();
    tools.register(
        FnTool::new(
            "list_files",
            "Lists files and directories inside the current workspace.",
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

    let ws_read = workspace.clone();
    tools.register(
        FnTool::new(
            "read_file",
            "Reads a UTF-8 file relative to the current workspace root.",
            move |args| {
                let path = extract_string_arg(args, &["path", "file", "filename", "input"]);
                ws_read.read_file(&path)
            },
        )
        .with_parameters(
            r#"{"type":"object","properties":{"path":{"type":"string","description":"Relative file path inside workspace"}},"required":["path"]}"#,
        ),
    );

    let ws_write = workspace;
    tools.register(
        FnTool::sensitive(
            "write_file",
            "Writes text content to a relative file path inside the workspace.",
            move |args| {
                let (path, content) = extract_write_args(args)?;
                ws_write.write_file(&path, &content)
            },
        )
        .with_parameters(
            r#"{"type":"object","properties":{"path":{"type":"string","description":"Relative file path inside workspace"},"content":{"type":"string","description":"Text content to write"}},"required":["path","content"]}"#,
        ),
    );
}
