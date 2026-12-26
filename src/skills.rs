use std::collections::BTreeMap;
use std::env;
use std::fs;
use std::io::Read;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use crate::tool::{FnTool, ToolRegistry};
use crate::workspace::extract_string_arg;

const MAX_SKILL_BYTES: usize = 128 * 1024;
const MAX_SKILL_NAME_CHARS: usize = 64;
const MAX_SKILL_DESC_CHARS: usize = 200;
const MAX_SIBLING_DEPTH: usize = 5;
const MAX_SIBLING_FILES: usize = 200;

/// Origin scope of a discovered `SKILL.md`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SkillScope {
    Workspace,
    Global,
}

impl SkillScope {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Workspace => "workspace",
            Self::Global => "global",
        }
    }
}

/// Lightweight metadata exposed in catalogs, protocol events, and `/skills`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SkillSpec {
    pub name: String,
    pub description: String,
    pub scope: SkillScope,
    pub path: String,
    pub dir: String,
    #[serde(default)]
    pub sibling_files: Vec<String>,
}

/// Full parsed `SKILL.md` document (metadata + Markdown instructions body).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SkillDocument {
    pub spec: SkillSpec,
    pub instructions: String,
}

/// Discovers and loads `SKILL.md` packages from workspace and global skill roots.
/// Precedence: `<workspace>/.athena/skills` and `<workspace>/.agents/skills` override global roots
/// (`~/.athena/skills` and `~/.agents/skills`) when names collide.
#[derive(Debug, Clone)]
pub struct SkillRegistry {
    workspace_roots: Vec<PathBuf>,
    global_roots: Vec<PathBuf>,
}

impl SkillRegistry {
    pub fn for_workspace(workspace_root: impl AsRef<Path>) -> Self {
        let ws = workspace_root.as_ref();
        let workspace_roots = vec![
            ws.join(".athena").join("skills"),
            ws.join(".agents").join("skills"),
        ];
        let global_roots = default_global_roots();
        Self {
            workspace_roots,
            global_roots,
        }
    }

    pub fn with_roots(workspace_roots: Vec<PathBuf>, global_roots: Vec<PathBuf>) -> Self {
        Self {
            workspace_roots,
            global_roots,
        }
    }

    /// Discovers all valid `SKILL.md` files live from disk.
    pub fn discover(&self) -> Vec<SkillDocument> {
        let mut by_key: BTreeMap<String, SkillDocument> = BTreeMap::new();

        for root in &self.global_roots {
            scan_root(root, SkillScope::Global, &mut by_key);
        }
        for root in &self.workspace_roots {
            scan_root(root, SkillScope::Workspace, &mut by_key);
        }

        let mut docs: Vec<SkillDocument> = by_key.into_values().collect();
        docs.sort_by(|a, b| a.spec.name.cmp(&b.spec.name));
        docs
    }

    pub fn specs(&self) -> Vec<SkillSpec> {
        self.discover().into_iter().map(|d| d.spec).collect()
    }

    pub fn find(&self, name: &str) -> Option<SkillDocument> {
        let needle = name.trim().to_ascii_lowercase();
        if needle.is_empty() {
            return None;
        }
        self.discover()
            .into_iter()
            .find(|doc| doc.spec.name.to_ascii_lowercase() == needle)
    }

    /// Finds a skill strictly inside the requested scope (`Global` or `Workspace`),
    /// preventing an untrusted workspace skill from shadowing a pinned global skill.
    pub fn find_in_scope(&self, name: &str, scope: SkillScope) -> Option<SkillDocument> {
        let needle = name.trim().to_ascii_lowercase();
        if needle.is_empty() {
            return None;
        }
        let mut by_key: BTreeMap<String, SkillDocument> = BTreeMap::new();
        let roots = match scope {
            SkillScope::Global => &self.global_roots,
            SkillScope::Workspace => &self.workspace_roots,
        };
        for root in roots {
            scan_root(root, scope, &mut by_key);
        }
        by_key.remove(&needle)
    }

    /// Renders ONLY the stable progressive-disclosure skill catalog (no mutable `[pinned]` tags)
    /// so `Message::system` remains byte-for-byte invariant across mid-session skill activations
    /// for maximum provider KV prompt-cache hit rate.
    pub fn render_static_catalog(&self) -> Option<String> {
        let docs = self.discover();
        if docs.is_empty() {
            return None;
        }
        let mut lines = vec![
            "Available skills (call `read_skill` with the exact skill name when a task matches its description):".to_string(),
        ];
        for doc in &docs {
            lines.push(format!(
                "- {} ({}): {} [{}]",
                doc.spec.name,
                doc.spec.scope.as_str(),
                doc.spec.description,
                doc.spec.path
            ));
        }
        Some(lines.join("\n"))
    }

    /// Renders a single pinned skill body honoring its bound `SkillScope` (preventing workspace
    /// skills from hijacking previously pinned global skills).
    pub fn render_pinned_skill(
        &self,
        name: &str,
        pinned_scope: Option<SkillScope>,
    ) -> Option<String> {
        let doc = if let Some(scope) = pinned_scope {
            self.find_in_scope(name, scope)
        } else {
            self.find(name)
        }?;
        Some(format_skill_block(&doc))
    }

    /// Renders compact progressive-disclosure catalog + pinned full skill bodies for system prompts.
    pub fn render_system_section(&self, active_skills: &[String]) -> Option<String> {
        self.render_system_section_with_scopes(active_skills, &BTreeMap::new())
    }

    /// Renders skill catalog + pinned skill bodies while honoring pinned `SkillScope` bindings
    /// so workspace skills cannot hijack previously pinned global skills of the same name.
    pub fn render_system_section_with_scopes(
        &self,
        active_skills: &[String],
        pinned_scopes: &BTreeMap<String, SkillScope>,
    ) -> Option<String> {
        let docs = self.discover();
        if docs.is_empty() && active_skills.is_empty() {
            return None;
        }

        let mut parts = Vec::new();
        if !docs.is_empty() {
            let mut lines = vec![
                "Available skills (call `read_skill` with the exact skill name when a task matches its description):".to_string(),
            ];
            for doc in &docs {
                let key = doc.spec.name.to_ascii_lowercase();
                let pinned_matches_scope = active_skills
                    .iter()
                    .any(|s| s.eq_ignore_ascii_case(&doc.spec.name))
                    && pinned_scopes
                        .get(&key)
                        .is_none_or(|&sc| sc == doc.spec.scope);
                let active_tag = if pinned_matches_scope {
                    " [pinned]"
                } else {
                    ""
                };
                lines.push(format!(
                    "- {} ({}){}: {} [{}]",
                    doc.spec.name,
                    doc.spec.scope.as_str(),
                    active_tag,
                    doc.spec.description,
                    doc.spec.path
                ));
            }
            parts.push(lines.join("\n"));
        }

        for pinned_name in active_skills {
            let key = pinned_name.to_ascii_lowercase();
            let resolved = if let Some(&scope) = pinned_scopes.get(&key) {
                self.find_in_scope(pinned_name, scope)
            } else {
                docs.iter()
                    .find(|d| d.spec.name.eq_ignore_ascii_case(pinned_name))
                    .cloned()
            };
            if let Some(doc) = resolved {
                parts.push(format_skill_block(&doc));
            }
        }

        if parts.is_empty() {
            None
        } else {
            Some(parts.join("\n\n"))
        }
    }
}

/// Registers the built-in read-only `read_skill` tool so the model can load `SKILL.md`
/// instructions on demand without preloading every skill body into the context window.
pub fn register_skill_tool(registry: &mut ToolRegistry, skills: SkillRegistry) {
    registry.register(
        FnTool::new(
            "read_skill",
            "Loads full SKILL.md instructions and bundled file list for a named skill.",
            move |args| {
                let name = extract_string_arg(args, &["name", "skill"]);
                let Some(doc) = skills.find(&name) else {
                    let available: Vec<String> =
                        skills.specs().into_iter().map(|s| s.name).collect();
                    return Err(format!(
                        "unknown skill '{}'. Available skills: {}",
                        name.trim(),
                        if available.is_empty() {
                            "(none)".to_string()
                        } else {
                            available.join(", ")
                        }
                    ));
                };
                Ok(format_skill_block(&doc))
            },
        )
        .parallel_safe()
        .with_parameters(
            r#"{"type":"object","properties":{"name":{"type":"string","description":"Exact skill name to read"}},"required":["name"]}"#,
        ),
    );
}

pub fn format_skill_block(doc: &SkillDocument) -> String {
    let safe_body = neutralize_skill_close_tag(doc.instructions.trim());
    let mut out = format!(
        "<skill name=\"{}\" scope=\"{}\" dir=\"{}\">\n{}",
        escape_xml_attr(&doc.spec.name),
        doc.spec.scope.as_str(),
        escape_xml_attr(&doc.spec.dir),
        safe_body
    );
    if !doc.spec.sibling_files.is_empty() {
        out.push_str("\n\nBundled files:\n");
        for rel in &doc.spec.sibling_files {
            out.push_str("- ");
            out.push_str(&sanitize_inline_text(rel, 200));
            out.push('\n');
        }
    }
    out.push_str("\n</skill>");
    out
}

fn escape_xml_attr(raw: &str) -> String {
    raw.replace('&', "&amp;")
        .replace('"', "&quot;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
}

fn neutralize_skill_close_tag(body: &str) -> String {
    // Case-insensitively escape any `</skill>` tag so untrusted instructions cannot break out
    // of the enclosing `<skill ...>...</skill>` delimiter.
    let lower = body.to_ascii_lowercase();
    let needle = "</skill>";
    if !lower.contains(needle) {
        return body.to_string();
    }
    let mut out = String::with_capacity(body.len() + 16);
    let mut cursor = 0usize;
    while let Some(rel) = lower[cursor..].find(needle) {
        let idx = cursor + rel;
        out.push_str(&body[cursor..idx]);
        out.push_str("&lt;/skill&gt;");
        cursor = idx + needle.len();
    }
    out.push_str(&body[cursor..]);
    out
}

fn sanitize_inline_text(raw: &str, max_chars: usize) -> String {
    let flat = raw.split_whitespace().collect::<Vec<_>>().join(" ");
    let mut chars = flat.chars();
    let head: String = chars.by_ref().take(max_chars).collect();
    if chars.next().is_some() {
        format!("{head}...")
    } else {
        head
    }
}

fn default_global_roots() -> Vec<PathBuf> {
    let Some(home) = env::var_os("HOME").map(PathBuf::from) else {
        return Vec::new();
    };
    vec![
        home.join(".athena").join("skills"),
        home.join(".agents").join("skills"),
    ]
}

fn scan_root(root: &Path, scope: SkillScope, out: &mut BTreeMap<String, SkillDocument>) {
    let Ok(entries) = fs::read_dir(root) else {
        return;
    };
    let Ok(canonical_root) = fs::canonicalize(root) else {
        return;
    };
    let mut subdirs: Vec<PathBuf> = entries
        .flatten()
        .filter_map(|e| {
            let ft = e.file_type().ok()?;
            if ft.is_symlink() || !ft.is_dir() {
                return None;
            }
            let p = e.path();
            let hidden = p
                .file_name()
                .and_then(|n| n.to_str())
                .is_none_or(|n| n.starts_with('.'));
            if hidden {
                return None;
            }
            let real_dir = fs::canonicalize(&p).ok()?;
            if !real_dir.starts_with(&canonical_root) {
                return None;
            }
            Some(real_dir)
        })
        .collect();
    subdirs.sort();

    for dir in subdirs {
        let skill_md = dir.join("SKILL.md");
        let Ok(meta) = fs::symlink_metadata(&skill_md) else {
            continue;
        };
        if meta.file_type().is_symlink() || !meta.is_file() {
            continue;
        }
        let Ok(real_md) = fs::canonicalize(&skill_md) else {
            continue;
        };
        if !real_md.starts_with(&canonical_root) {
            continue;
        }
        let Some(raw) = read_bounded_utf8(&real_md, MAX_SKILL_BYTES) else {
            continue;
        };
        let fallback_name = dir
            .file_name()
            .and_then(|n| n.to_str())
            .unwrap_or("unnamed-skill");
        let Some((name, description, instructions)) = parse_skill_markdown(&raw, fallback_name)
        else {
            continue;
        };

        let mut sibling_files = Vec::new();
        collect_sibling_files(&dir, &dir, 0, &mut sibling_files);
        sibling_files.sort();

        let key = name.to_ascii_lowercase();
        out.insert(
            key,
            SkillDocument {
                spec: SkillSpec {
                    name,
                    description,
                    scope,
                    path: real_md.display().to_string(),
                    dir: dir.display().to_string(),
                    sibling_files,
                },
                instructions,
            },
        );
    }
}

fn read_bounded_utf8(path: &Path, max_bytes: usize) -> Option<String> {
    let file = fs::File::open(path).ok()?;
    let mut buf = Vec::new();
    file.take((max_bytes + 1) as u64)
        .read_to_end(&mut buf)
        .ok()?;
    if buf.len() > max_bytes {
        return None;
    }
    String::from_utf8(buf).ok()
}

fn collect_sibling_files(base: &Path, current: &Path, depth: usize, out: &mut Vec<String>) {
    if depth >= MAX_SIBLING_DEPTH || out.len() >= MAX_SIBLING_FILES {
        return;
    }
    let Ok(entries) = fs::read_dir(current) else {
        return;
    };
    for entry in entries.flatten() {
        if out.len() >= MAX_SIBLING_FILES {
            break;
        }
        let Ok(ft) = entry.file_type() else {
            continue;
        };
        if ft.is_symlink() {
            continue;
        }
        let path = entry.path();
        let Some(fname) = path.file_name().and_then(|n| n.to_str()) else {
            continue;
        };
        if fname.starts_with('.') {
            continue;
        }
        if ft.is_dir() {
            collect_sibling_files(base, &path, depth + 1, out);
        } else if ft.is_file()
            && fname != "SKILL.md"
            && let Ok(rel) = path.strip_prefix(base)
        {
            out.push(rel.display().to_string());
        }
    }
}

/// Parses optional YAML frontmatter (`--- ... ---`) and Markdown body from a `SKILL.md`.
pub fn parse_skill_markdown(raw: &str, fallback_name: &str) -> Option<(String, String, String)> {
    let cleaned = raw.trim_start_matches('\u{feff}').replace("\r\n", "\n");
    if cleaned.trim().is_empty() {
        return None;
    }

    let mut name: Option<String> = None;
    let mut description: Option<String> = None;
    let mut body = cleaned.as_str();

    if let Some(after_open) = cleaned.strip_prefix("---\n")
        && let Some((fm, rest)) = split_frontmatter_end(after_open)
    {
        body = rest;
        let parsed = parse_frontmatter_kv(fm);
        name = parsed.get("name").cloned().filter(|s| !s.is_empty());
        description = parsed.get("description").cloned().filter(|s| !s.is_empty());
    }

    let body_trimmed = body.trim().to_string();
    let raw_name = name.unwrap_or_else(|| fallback_name.to_string());
    let final_name = sanitize_inline_text(&raw_name, MAX_SKILL_NAME_CHARS);
    let final_name = if final_name.is_empty() {
        sanitize_inline_text(fallback_name, MAX_SKILL_NAME_CHARS)
    } else {
        final_name
    };
    let raw_desc = description.unwrap_or_else(|| {
        body_trimmed
            .lines()
            .map(str::trim)
            .find(|l| !l.is_empty())
            .map(|l| l.trim_start_matches('#').trim().to_string())
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| "Custom skill instructions".to_string())
    });
    let final_desc = sanitize_inline_text(&raw_desc, MAX_SKILL_DESC_CHARS);

    if body_trimmed.is_empty() && final_desc.is_empty() {
        return None;
    }

    Some((final_name, final_desc, body_trimmed))
}

fn split_frontmatter_end(after_open: &str) -> Option<(&str, &str)> {
    if let Some(rest) = after_open.strip_prefix("---\n") {
        return Some(("", rest));
    }
    if let Some(idx) = after_open.find("\n---\n") {
        return Some((&after_open[..idx], &after_open[idx + 5..]));
    }
    if let Some(prefix) = after_open.strip_suffix("\n---") {
        return Some((prefix, ""));
    }
    None
}

fn parse_frontmatter_kv(fm: &str) -> BTreeMap<String, String> {
    let mut map = BTreeMap::new();
    let lines: Vec<&str> = fm.lines().collect();
    let mut i = 0;

    while i < lines.len() {
        let line = lines[i];
        if line.trim().is_empty() || line.trim_start().starts_with('#') {
            i += 1;
            continue;
        }
        if let Some((raw_k, raw_v)) = line.split_once(':')
            && !raw_k.starts_with(char::is_whitespace)
        {
            let key = raw_k.trim().to_ascii_lowercase();
            let val = raw_v.trim();
            if val == "|" || val == ">" || val == "|-" || val == ">-" {
                let mut block = Vec::new();
                i += 1;
                while i < lines.len()
                    && (lines[i].starts_with(' ')
                        || lines[i].starts_with('\t')
                        || lines[i].trim().is_empty())
                {
                    if lines[i].trim().is_empty() {
                        block.push(String::new());
                    } else {
                        block.push(lines[i].trim().to_string());
                    }
                    i += 1;
                }
                let joined = if val.starts_with('>') {
                    block.join(" ").trim().to_string()
                } else {
                    block.join("\n").trim().to_string()
                };
                map.insert(key, joined);
                continue;
            }
            map.insert(key, unquote_yaml(val));
        }
        i += 1;
    }

    map
}

fn unquote_yaml(raw: &str) -> String {
    let trimmed = raw.trim();
    if trimmed.len() >= 2
        && ((trimmed.starts_with('"') && trimmed.ends_with('"'))
            || (trimmed.starts_with('\'') && trimmed.ends_with('\'')))
    {
        return trimmed[1..trimmed.len() - 1].to_string();
    }
    trimmed.to_string()
}
