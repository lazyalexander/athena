use std::env;
use std::fs;
use std::path::Path;

use crate::sandbox::{NetworkAccess, SandboxMode};
use crate::types::PermissionMode;

const MAX_TOP_LEVEL_ENTRIES: usize = 40;
const PROJECT_MARKERS: &[&str] = &[
    "Cargo.toml",
    "package.json",
    "pyproject.toml",
    "go.mod",
    "Makefile",
    "CMakeLists.txt",
    "Dockerfile",
    "tsconfig.json",
    "AGENTS.md",
];

/// Frozen runtime environment snapshot captured once at session startup so `Message::system`
/// stays byte-for-byte stable for KV prompt caching. Runtime sandbox/permission changes are
/// emitted chronologically as append-only `<environment_update>` blocks instead of mutating this.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EnvironmentContext {
    pub cwd: String,
    pub os: String,
    pub arch: String,
    pub shell: String,
    pub sandbox_mode: SandboxMode,
    pub network_access: NetworkAccess,
    pub permission_mode: PermissionMode,
    pub project_markers: Vec<String>,
    pub top_level_entries: Vec<String>,
}

impl EnvironmentContext {
    pub fn for_workspace(
        workspace_root: impl AsRef<Path>,
        sandbox_mode: SandboxMode,
        network_access: NetworkAccess,
        permission_mode: PermissionMode,
    ) -> Self {
        let raw = workspace_root.as_ref();
        let root = fs::canonicalize(raw).unwrap_or_else(|_| raw.to_path_buf());
        let os = std::env::consts::OS.to_string();
        let arch = std::env::consts::ARCH.to_string();
        let shell = env::var("SHELL")
            .ok()
            .filter(|s| !s.trim().is_empty())
            .unwrap_or_else(|| "/bin/sh".to_string());

        let mut project_markers = Vec::new();
        for marker in PROJECT_MARKERS {
            if root.join(marker).exists() {
                project_markers.push((*marker).to_string());
            }
        }
        if root.join("web/tsconfig.json").exists()
            && !project_markers.iter().any(|m| m == "web/tsconfig.json")
        {
            project_markers.push("web/tsconfig.json".to_string());
        }

        let mut all_entries = Vec::new();
        if let Ok(rd) = fs::read_dir(&root) {
            for item in rd.flatten() {
                let name = item.file_name().to_string_lossy().to_string();
                if matches!(name.as_str(), ".git" | "target" | "node_modules" | ".athena") {
                    continue;
                }
                let is_dir = item.file_type().map(|t| t.is_dir()).unwrap_or(false);
                if is_dir {
                    all_entries.push(format!("{name}/"));
                } else {
                    all_entries.push(name);
                }
            }
        }
        all_entries.sort();

        let total = all_entries.len();
        let mut top_level_entries: Vec<String> = all_entries
            .into_iter()
            .take(MAX_TOP_LEVEL_ENTRIES)
            .collect();
        if total > MAX_TOP_LEVEL_ENTRIES {
            top_level_entries.push(format!("... (+{} more)", total - MAX_TOP_LEVEL_ENTRIES));
        }

        Self {
            cwd: root.display().to_string(),
            os,
            arch,
            shell,
            sandbox_mode,
            network_access,
            permission_mode,
            project_markers,
            top_level_entries,
        }
    }

    pub fn render_xml(&self) -> String {
        self.render_with_overrides(None, None)
    }

    /// Renders `<environment_context>` optionally folding pre-compaction sandbox/permission
    /// changes into the initial block when projecting after a compaction cut-point.
    pub fn render_with_overrides(
        &self,
        sandbox: Option<(SandboxMode, NetworkAccess)>,
        permission: Option<PermissionMode>,
    ) -> String {
        self.render_with_state(sandbox, permission, None)
    }

    pub fn render_with_state(
        &self,
        sandbox: Option<(SandboxMode, NetworkAccess)>,
        permission: Option<PermissionMode>,
        plan_mode: Option<bool>,
    ) -> String {
        let (sb_mode, net_access) = sandbox.unwrap_or((self.sandbox_mode, self.network_access));
        let perm_mode = permission.unwrap_or(self.permission_mode);
        let plan_on = plan_mode.unwrap_or(false);

        let mut lines = vec![
            "<environment_context>".to_string(),
            format!("  <cwd>{}</cwd>", escape_xml_text(&self.cwd)),
            format!("  <os>{}/{}</os>", escape_xml_text(&self.os), escape_xml_text(&self.arch)),
            format!("  <shell>{}</shell>", escape_xml_text(&self.shell)),
            format!("  <sandbox_mode>{}</sandbox_mode>", sb_mode.as_str()),
            format!("  <network_access>{}</network_access>", net_access.as_str()),
            format!("  <permission_mode>{}</permission_mode>", perm_mode.as_str()),
            format!("  <plan_mode>{}</plan_mode>", if plan_on { "on" } else { "off" }),
            "  <sandbox_escalation>supported (pass bypass_sandbox=true and escalation_reason to run_command for single-command user approval)</sandbox_escalation>".to_string(),
        ];

        if !self.project_markers.is_empty() {
            lines.push(format!(
                "  <project_markers>{}</project_markers>",
                escape_xml_text(&self.project_markers.join(", "))
            ));
        }
        if !self.top_level_entries.is_empty() {
            lines.push(format!(
                "  <top_level_entries>{}</top_level_entries>",
                escape_xml_text(&self.top_level_entries.join(", "))
            ));
        }
        lines.push("</environment_context>".to_string());
        lines.join("\n")
    }
}

/// Renders a compact append-only runtime environment update emitted chronologically whenever
/// sandbox policy or permission mode changes mid-session.
pub fn render_environment_update(
    sandbox: Option<(SandboxMode, NetworkAccess)>,
    permission: Option<PermissionMode>,
) -> String {
    let mut attrs = Vec::new();
    if let Some((mode, net)) = sandbox {
        attrs.push(format!("sandbox_mode=\"{}\"", mode.as_str()));
        attrs.push(format!("network_access=\"{}\"", net.as_str()));
    }
    if let Some(perm) = permission {
        attrs.push(format!("permission_mode=\"{}\"", perm.as_str()));
    }
    format!(
        "[Environment update]\n<environment_update {} />",
        attrs.join(" ")
    )
}

/// Renders a compact append-only runtime update emitted when Plan Mode toggles mid-session.
pub fn render_plan_mode_update(enabled: bool) -> String {
    let state = if enabled { "on" } else { "off" };
    format!("[Environment update]\n<environment_update plan_mode=\"{state}\" />")
}

fn escape_xml_text(raw: &str) -> String {
    raw.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
}
