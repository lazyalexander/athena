use std::env;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use serde::{Deserialize, Serialize};

/// Filesystem/process isolation level enforced by the sandbox runner.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SandboxMode {
    /// Workspace and system are read-only; no writes allowed (except `/dev/null`).
    ReadOnly,
    /// Writes permitted only within `workspace_root` (excluding protected metadata/hooks)
    /// and a run-scoped temporary directory.
    #[default]
    WorkspaceWrite,
    /// Disables OS sandbox wrapping for commands (`bypass`).
    FullAccess,
}

impl SandboxMode {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::ReadOnly => "read_only",
            Self::WorkspaceWrite => "workspace_write",
            Self::FullAccess => "full_access",
        }
    }

    pub fn short_label(self) -> &'static str {
        match self {
            Self::ReadOnly => "ro",
            Self::WorkspaceWrite => "ws",
            Self::FullAccess => "off",
        }
    }

    pub fn parse(raw: &str) -> Option<Self> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "read_only" | "read-only" | "ro" | "readonly" => Some(Self::ReadOnly),
            "workspace_write" | "workspace-write" | "workspace" | "ws" => {
                Some(Self::WorkspaceWrite)
            }
            "full_access" | "full-access" | "full" | "off" | "none" | "bypass" => {
                Some(Self::FullAccess)
            }
            _ => None,
        }
    }
}

/// Network access policy enforced on sandboxed child processes.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum NetworkAccess {
    /// All outbound and inbound sockets denied by default.
    #[default]
    Denied,
    /// Only loopback (`localhost` / `127.0.0.1`) bind and connect allowed.
    LocalhostOnly,
    /// Full network access allowed.
    Allowed,
}

impl NetworkAccess {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Denied => "denied",
            Self::LocalhostOnly => "localhost",
            Self::Allowed => "allowed",
        }
    }

    pub fn parse(raw: &str) -> Option<Self> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "denied" | "deny" | "off" | "none" | "no" => Some(Self::Denied),
            "localhost" | "localhost_only" | "local" => Some(Self::LocalhostOnly),
            "allowed" | "allow" | "on" | "yes" | "full" => Some(Self::Allowed),
            _ => None,
        }
    }
}

/// Complete sandbox policy applied to external commands and workspace paths.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SandboxPolicy {
    pub mode: SandboxMode,
    pub network: NetworkAccess,
    pub workspace_root: PathBuf,
    #[serde(default)]
    pub extra_readable_roots: Vec<PathBuf>,
    #[serde(default)]
    pub writable_roots: Vec<PathBuf>,
    #[serde(default)]
    pub protected_rel_paths: Vec<PathBuf>,
    #[serde(default)]
    pub denied_read_paths: Vec<PathBuf>,
    pub default_timeout_ms: u64,
    pub max_output_bytes: usize,
}

pub type SharedSandboxPolicy = Arc<Mutex<SandboxPolicy>>;

impl Default for SandboxPolicy {
    fn default() -> Self {
        Self::for_workspace(".")
    }
}

impl SandboxPolicy {
    pub fn for_workspace(workspace_root: impl AsRef<Path>) -> Self {
        let raw = workspace_root.as_ref();
        let resolved_ws = fs::canonicalize(raw).unwrap_or_else(|_| raw.to_path_buf());
        let mut extra_readable_roots = Vec::new();
        #[cfg(target_os = "macos")]
        {
            extra_readable_roots.push(PathBuf::from("/opt/homebrew"));
            extra_readable_roots.push(PathBuf::from("/usr/local"));
            extra_readable_roots.push(PathBuf::from("/Applications"));
        }
        #[cfg(not(target_os = "macos"))]
        {
            for sys_root in ["/usr/local", "/opt"] {
                let p = PathBuf::from(sys_root);
                if p.exists() {
                    extra_readable_roots.push(p);
                }
            }
        }
        let mut denied_read_paths = Vec::new();

        if let Some(home) = env::var_os("HOME").map(PathBuf::from) {
            let resolved_home = fs::canonicalize(&home).unwrap_or(home);
            for rel in [
                ".athena/skills",
                ".agents/skills",
                ".cargo",
                ".rustup",
                ".bun",
                ".nvm",
                ".pyenv",
                ".local",
            ] {
                let candidate = resolved_home.join(rel);
                if candidate.exists() {
                    extra_readable_roots.push(fs::canonicalize(&candidate).unwrap_or(candidate));
                }
            }

            for secret_rel in [
                ".ssh",
                ".aws",
                ".gnupg",
                ".kube",
                ".cargo/credentials",
                ".cargo/credentials.toml",
            ] {
                let candidate = resolved_home.join(secret_rel);
                denied_read_paths.push(fs::canonicalize(&candidate).unwrap_or(candidate));
            }
            #[cfg(target_os = "macos")]
            for mac_secret in [
                "Library/Keychains",
                "Library/Application Support/Google/Chrome",
                "Library/Application Support/BraveSoftware",
            ] {
                let candidate = resolved_home.join(mac_secret);
                denied_read_paths.push(fs::canonicalize(&candidate).unwrap_or(candidate));
            }
            #[cfg(target_os = "linux")]
            for linux_secret in [
                ".local/share/keyrings",
                ".config/google-chrome",
                ".config/chromium",
                ".config/BraveSoftware",
            ] {
                let candidate = resolved_home.join(linux_secret);
                denied_read_paths.push(fs::canonicalize(&candidate).unwrap_or(candidate));
            }
        }

        Self {
            mode: SandboxMode::WorkspaceWrite,
            network: NetworkAccess::Denied,
            workspace_root: resolved_ws,
            extra_readable_roots,
            writable_roots: Vec::new(),
            protected_rel_paths: vec![
                PathBuf::from(".athena/sessions"),
                PathBuf::from(".athena/memory"),
                PathBuf::from(".athena/agents"),
                PathBuf::from(".athena/mcp.json"),
                PathBuf::from(".git/hooks"),
                PathBuf::from(".git/config"),
            ],
            denied_read_paths,
            default_timeout_ms: 120_000,
            max_output_bytes: 64 * 1024,
        }
    }

    pub fn shared(self) -> SharedSandboxPolicy {
        Arc::new(Mutex::new(self))
    }

    /// Builds a minimal whitelisted environment map so sandboxed child processes do not inherit
    /// sensitive host credentials like `OPENAI_API_KEY`, `DEEPSEEK_API_KEY`, or cloud tokens.
    pub fn sanitized_env(&self, tmp_dir: Option<&Path>) -> Vec<(String, String)> {
        let mut out = Vec::new();
        for key in [
            "PATH", "HOME", "USER", "LOGNAME", "LANG", "LC_ALL", "TERM", "SHELL",
        ] {
            if let Ok(val) = env::var(key)
                && !val.is_empty()
            {
                out.push((key.to_string(), val));
            }
        }
        if !out.iter().any(|(k, _)| k == "PATH") {
            out.push((
                "PATH".to_string(),
                "/usr/local/bin:/usr/bin:/bin:/usr/sbin:/sbin".to_string(),
            ));
        }
        if let Some(tmp) = tmp_dir {
            let s = tmp.display().to_string();
            out.push(("TMPDIR".to_string(), s.clone()));
            out.push(("TMP".to_string(), s));
        }
        out
    }

    /// Returns true if `rel_path` falls under one of the protected workspace subpaths
    /// (ASCII case-insensitive so macOS APFS cannot bypass via `.GIT/...`).
    pub fn is_protected_workspace_rel(&self, rel: &Path) -> bool {
        self.protected_rel_paths
            .iter()
            .any(|p| path_starts_with_ignore_ascii_case(rel, p))
    }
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

/// Resolves symlinks on `path`, falling back to canonicalizing its parent directory when the leaf
/// does not exist yet (e.g. `/tmp/missing` -> `/private/tmp/missing` on macOS).
pub(crate) fn canonical_or_raw(path: &Path) -> PathBuf {
    fs::canonicalize(path).unwrap_or_else(|_| {
        if let (Some(parent), Some(file)) = (path.parent(), path.file_name())
            && parent.exists()
            && let Ok(real_parent) = fs::canonicalize(parent)
        {
            return real_parent.join(file);
        }
        path.to_path_buf()
    })
}
