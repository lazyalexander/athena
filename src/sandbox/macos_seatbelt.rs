use std::collections::BTreeSet;
use std::fs;
use std::path::{Path, PathBuf};

use super::policy::{NetworkAccess, SandboxMode, SandboxPolicy};

/// Compiles a `SandboxPolicy` (plus optional ephemeral `run_tmp_dir`) into a macOS Seatbelt SBPL
/// profile string suitable for `/usr/bin/sandbox-exec -f <profile.sb>`.
///
/// Key macOS behaviors handled:
/// - All paths are canonicalized (`/tmp` -> `/private/tmp`, `/var` -> `/private/var`) so kernel
///   vnode matching succeeds reliably.
/// - Grants `(allow file-read-metadata)` + `(literal "/")` + system/dyld paths (`/System`,
///   `/usr`, `/bin`, `/sbin`, `/Library`, `/private/etc`, `/private/var/select`, `/private/var/db`,
///   `/dev`) so standard binaries (`sh`, `git`, `cargo`, `curl`, `python3`) initialize cleanly.
/// - Grants `(allow file-write* (literal "/dev/null"))` even in `ReadOnly` so `>/dev/null` works.
/// - Denies reads on sensitive credential directories and denies writes on protected workspace
///   subpaths (`.athena/sessions`, `.git/hooks`, `.git/config`) even under `WorkspaceWrite`.
pub fn build_seatbelt_profile(policy: &SandboxPolicy, run_tmp_dir: Option<&Path>) -> String {
    let mut sb = String::with_capacity(1024);
    sb.push_str("(version 1)\n");
    sb.push_str("(deny default)\n");
    sb.push_str("(allow process-exec)\n");
    sb.push_str("(allow process-fork)\n");
    sb.push_str("(allow signal (target same-sandbox))\n");
    sb.push_str("(allow sysctl-read)\n");
    sb.push_str("(allow file-read-metadata)\n\n");

    // Minimal Mach service allowlist: permits system logging/directory lookups needed by
    // standard CLI tools while blocking clipboard (pasteboard), LaunchServices, and UI XPC.
    sb.push_str("(allow mach-lookup\n");
    for svc in [
        "com.apple.system.logger",
        "com.apple.system.notification_center",
        "com.apple.system.opendirectoryd.libinfo",
        "com.apple.system.opendirectoryd.membership",
        "com.apple.CoreServices.coreservicesd",
        "com.apple.FSEvents",
    ] {
        sb.push_str(&format!("  (global-name \"{svc}\")\n"));
    }
    if policy.network != NetworkAccess::Denied {
        for net_svc in [
            "com.apple.SystemConfiguration.configd",
            "com.apple.SystemConfiguration.DNSConfiguration",
            "com.apple.dnssd.service",
            "com.apple.networkd",
            "com.apple.trustd.agent",
            "com.apple.SecurityServer",
        ] {
            sb.push_str(&format!("  (global-name \"{net_svc}\")\n"));
        }
    }
    sb.push_str(")\n\n");

    let ws_root = canonical_or_raw(&policy.workspace_root);

    // 1. Read permissions: baseline system roots + toolchains + workspace + writable roots.
    sb.push_str("(allow file-read*\n");
    sb.push_str("  (literal \"/\")\n");
    for sys_subpath in [
        "/System",
        "/usr",
        "/bin",
        "/sbin",
        "/Library",
        "/private/etc",
        "/private/var/select",
        "/private/var/db",
        "/dev",
    ] {
        push_subpath(&mut sb, Path::new(sys_subpath));
    }
    push_subpath(&mut sb, &ws_root);
    for root in &policy.extra_readable_roots {
        let resolved = canonical_or_raw(root);
        push_subpath(&mut sb, &resolved);
    }
    for root in &policy.writable_roots {
        let resolved = canonical_or_raw(root);
        push_subpath(&mut sb, &resolved);
    }
    if let Some(tmp) = run_tmp_dir {
        let resolved = canonical_or_raw(tmp);
        push_subpath(&mut sb, &resolved);
    }
    sb.push_str(")\n\n");

    // Explicit read denials for sensitive user credential directories.
    if !policy.denied_read_paths.is_empty() {
        sb.push_str("(deny file-read*\n");
        for denied in &policy.denied_read_paths {
            let resolved = canonical_or_raw(denied);
            push_subpath(&mut sb, &resolved);
        }
        sb.push_str(")\n\n");
    }

    // 2. Write permissions.
    sb.push_str("(allow file-write* (literal \"/dev/null\") (literal \"/dev/tty\"))\n");
    sb.push_str("(allow file-ioctl (literal \"/dev/tty\") (regex #\"^/dev/ttys[0-9]+$\"))\n");
    if policy.mode == SandboxMode::WorkspaceWrite {
        sb.push_str("(allow file-write*\n");
        push_subpath(&mut sb, &ws_root);
        for root in &policy.writable_roots {
            let resolved = canonical_or_raw(root);
            push_subpath(&mut sb, &resolved);
        }
        if let Some(tmp) = run_tmp_dir {
            let resolved = canonical_or_raw(tmp);
            push_subpath(&mut sb, &resolved);
        }
        sb.push_str(")\n\n");

        if !policy.protected_rel_paths.is_empty() {
            sb.push_str("(deny file-write*\n");
            let mut protected_parents = BTreeSet::new();
            for rel in &policy.protected_rel_paths {
                let target = ws_root.join(rel);
                let resolved = canonical_or_raw(&target);
                push_subpath(&mut sb, &resolved);

                // Collect intermediate directories (e.g. `.git`, `.athena`) between `ws_root`
                // and the protected leaf so `mv .git .git_tmp` cannot bypass child denials.
                let mut cur = rel.parent();
                while let Some(parent_rel) = cur {
                    if parent_rel.as_os_str().is_empty() {
                        break;
                    }
                    let parent_abs = canonical_or_raw(&ws_root.join(parent_rel));
                    protected_parents.insert(parent_abs);
                    cur = parent_rel.parent();
                }
            }
            sb.push_str(")\n\n");

            if !protected_parents.is_empty() {
                sb.push_str("(deny file-write-unlink\n");
                for parent in &protected_parents {
                    push_literal(&mut sb, parent);
                }
                sb.push_str(")\n");
                sb.push_str("(deny file-write-mode\n");
                for parent in &protected_parents {
                    push_literal(&mut sb, parent);
                }
                sb.push_str(")\n\n");
            }
        }
    }

    // 3. Network permissions.
    match policy.network {
        NetworkAccess::Denied => {}
        NetworkAccess::LocalhostOnly => {
            sb.push_str("(allow network-outbound (remote ip \"localhost:*\"))\n");
            sb.push_str("(allow network-inbound (local ip \"localhost:*\"))\n");
            sb.push_str("(allow network-bind (local ip \"localhost:*\"))\n");
        }
        NetworkAccess::Allowed => {
            sb.push_str("(allow network*)\n");
        }
    }

    sb
}

fn canonical_or_raw(path: &Path) -> PathBuf {
    fs::canonicalize(path).unwrap_or_else(|_| {
        // Resolve existing parent symlinks (e.g., `/tmp/foo` -> `/private/tmp/foo`) if leaf doesn't exist yet.
        if let (Some(parent), Some(file)) = (path.parent(), path.file_name())
            && parent.exists()
            && let Ok(real_parent) = fs::canonicalize(parent)
        {
            return real_parent.join(file);
        }
        path.to_path_buf()
    })
}

fn push_subpath(out: &mut String, path: &Path) {
    out.push_str("  (subpath \"");
    out.push_str(&escape_sbpl_str(&path.display().to_string()));
    out.push_str("\")\n");
}

fn push_literal(out: &mut String, path: &Path) {
    out.push_str("  (literal \"");
    out.push_str(&escape_sbpl_str(&path.display().to_string()));
    out.push_str("\")\n");
}

fn escape_sbpl_str(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len());
    for ch in raw.chars() {
        match ch {
            '\\' => out.push_str("\\\\"),
            '"' => out.push_str("\\\""),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            _ => out.push(ch),
        }
    }
    out
}
