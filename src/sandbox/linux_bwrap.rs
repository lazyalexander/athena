use std::env;
use std::path::{Path, PathBuf};

use super::policy::{NetworkAccess, SandboxMode, SandboxPolicy, canonical_or_raw};

/// Resolves the `bwrap` (bubblewrap) binary on Linux systems.
pub fn resolve_bwrap_binary() -> Option<PathBuf> {
    for fixed in ["/usr/bin/bwrap", "/bin/bwrap", "/usr/local/bin/bwrap"] {
        let p = Path::new(fixed);
        if p.is_file() {
            return Some(p.to_path_buf());
        }
    }
    if let Some(path_var) = env::var_os("PATH") {
        for dir in env::split_paths(&path_var) {
            let candidate = dir.join("bwrap");
            if candidate.is_file() {
                return Some(candidate);
            }
        }
    }
    None
}

/// Builds deterministic `bwrap` (bubblewrap) CLI arguments enforcing `SandboxPolicy` on Linux:
/// - Mounts host root filesystem read-only (`--ro-bind / /`) with isolated `/dev` & `/proc`.
/// - Masks `denied_read_paths` (`--tmpfs` for dirs, `--ro-bind /dev/null` for files).
/// - In `WorkspaceWrite`, binds `workspace_root`, `writable_roots`, private `/tmp`, and
///   `run_tmp_dir` read-write, then remounts existing `protected_rel_paths` read-only on top.
/// - In `ReadOnly`, leaves `/tmp` and `workspace_root` read-only (`--ro-bind`).
/// - Isolates network namespaces via `--unshare-net` when `network == NetworkAccess::Denied`.
///   (Note: `LocalhostOnly` shares the host netns in plain `bwrap` so local loopback services
///   remain reachable without requiring root/slirp4netns.)
pub fn build_bwrap_args(
    policy: &SandboxPolicy,
    run_tmp_dir: Option<&Path>,
    program: &str,
    args: &[String],
    cwd: &Path,
) -> Vec<String> {
    let mut out = vec!["--die-with-parent".to_string()];

    if policy.network == NetworkAccess::Denied {
        out.push("--unshare-net".to_string());
    }

    // Baseline read-only system root + minimal device & proc mounts.
    out.extend([
        "--ro-bind".to_string(),
        "/".to_string(),
        "/".to_string(),
        "--dev".to_string(),
        "/dev".to_string(),
        "--proc".to_string(),
        "/proc".to_string(),
    ]);

    if policy.mode == SandboxMode::WorkspaceWrite {
        // Private writable `/tmp` scoped to this invocation.
        out.extend(["--tmpfs".to_string(), "/tmp".to_string()]);
    }

    // Extra readable roots situated under `/tmp` would otherwise be shadowed by `--tmpfs /tmp`.
    for root in &policy.extra_readable_roots {
        let resolved = canonical_or_raw(root);
        if resolved.exists() && is_under_tmp(&resolved) {
            let s = resolved.display().to_string();
            out.extend(["--ro-bind".to_string(), s.clone(), s]);
        }
    }

    let ws_root = canonical_or_raw(&policy.workspace_root);
    if policy.mode == SandboxMode::WorkspaceWrite {
        if ws_root.exists() {
            let ws_str = ws_root.display().to_string();
            out.extend(["--bind".to_string(), ws_str.clone(), ws_str]);
        }
        for root in &policy.writable_roots {
            let resolved = canonical_or_raw(root);
            if resolved.exists() {
                let s = resolved.display().to_string();
                out.extend(["--bind".to_string(), s.clone(), s]);
            }
        }
        if let Some(tmp) = run_tmp_dir {
            let resolved = canonical_or_raw(tmp);
            if resolved.exists() {
                let s = resolved.display().to_string();
                out.extend(["--bind".to_string(), s.clone(), s]);
            }
        }

        // Protect internal metadata (`.athena/sessions`, `.git/hooks`, `.git/config`, etc.)
        // after mounting `workspace_root` read-write so existing paths remain immutable and
        // cannot be moved aside (`EBUSY` on active mountpoints).
        for rel in &policy.protected_rel_paths {
            let target = ws_root.join(rel);
            let resolved = canonical_or_raw(&target);
            if resolved.exists() {
                let s = resolved.display().to_string();
                out.extend(["--ro-bind".to_string(), s.clone(), s]);
            }
        }
    } else if let Some(tmp) = run_tmp_dir {
        let resolved = canonical_or_raw(tmp);
        if resolved.exists() {
            let s = resolved.display().to_string();
            out.extend(["--ro-bind".to_string(), s.clone(), s]);
        }
    }

    // Explicit read denials applied last so credentials stay hidden even inside bound subtrees.
    for denied in &policy.denied_read_paths {
        let resolved = canonical_or_raw(denied);
        if !resolved.exists() {
            continue;
        }
        let s = resolved.display().to_string();
        if resolved.is_dir() {
            out.extend(["--tmpfs".to_string(), s]);
        } else {
            out.extend(["--ro-bind".to_string(), "/dev/null".to_string(), s]);
        }
    }

    let resolved_cwd = canonical_or_raw(cwd);
    out.extend([
        "--chdir".to_string(),
        resolved_cwd.display().to_string(),
        "--".to_string(),
        program.to_string(),
    ]);
    out.extend(args.iter().cloned());
    out
}

fn is_under_tmp(path: &Path) -> bool {
    path == Path::new("/tmp") || path.starts_with("/tmp/")
}
