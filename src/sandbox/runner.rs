use std::fs;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::mpsc::{self, Receiver, Sender};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant};

use super::policy::{SandboxMode, SandboxPolicy};

#[cfg(target_os = "macos")]
use super::macos_seatbelt::build_seatbelt_profile;

static SANDBOX_RUN_SEQ: AtomicU64 = AtomicU64::new(1);

type OutputSenderSlot = Arc<Mutex<Option<Sender<(String, String)>>>>;

/// Lightweight single-subscriber channel streaming live `stdout`/`stderr` chunks from
/// long-running `run_command` executions back to the active turn loop.
#[derive(Clone, Default)]
pub struct CommandOutputHub {
    sender: OutputSenderSlot,
}

impl CommandOutputHub {
    pub fn emit(&self, stream: &str, chunk: &str) {
        if chunk.is_empty() {
            return;
        }
        if let Ok(guard) = self.sender.lock()
            && let Some(tx) = guard.as_ref()
        {
            let _ = tx.send((stream.to_string(), chunk.to_string()));
        }
    }

    pub fn subscribe(&self) -> (Receiver<(String, String)>, CommandOutputGuard) {
        let (tx, rx) = mpsc::channel();
        if let Ok(mut guard) = self.sender.lock() {
            *guard = Some(tx);
        }
        (
            rx,
            CommandOutputGuard {
                sender: Arc::clone(&self.sender),
            },
        )
    }
}

pub struct CommandOutputGuard {
    sender: OutputSenderSlot,
}

impl Drop for CommandOutputGuard {
    fn drop(&mut self) {
        if let Ok(mut guard) = self.sender.lock() {
            *guard = None;
        }
    }
}

/// Specification for executing an external command inside a sandbox.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CommandSpec {
    pub program: String,
    pub args: Vec<String>,
    pub cwd: PathBuf,
    pub timeout_ms: Option<u64>,
}

impl CommandSpec {
    pub fn direct(
        program: impl Into<String>,
        args: Vec<String>,
        cwd: impl Into<PathBuf>,
        timeout_ms: Option<u64>,
    ) -> Self {
        Self {
            program: program.into(),
            args,
            cwd: cwd.into(),
            timeout_ms,
        }
    }

    pub fn shell(
        command: impl Into<String>,
        cwd: impl Into<PathBuf>,
        timeout_ms: Option<u64>,
    ) -> Self {
        Self {
            program: "/bin/sh".to_string(),
            args: vec!["-c".to_string(), command.into()],
            cwd: cwd.into(),
            timeout_ms,
        }
    }
}

/// Normalized result returned after sandboxed process execution.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CommandResult {
    pub exit_code: i32,
    pub stdout: String,
    pub stderr: String,
    pub timed_out: bool,
    pub cancelled: bool,
    pub sandbox_blocked: bool,
    pub sandbox_used: String,
}

/// Pluggable execution backend (`SystemSandboxRunner` vs test mocks).
pub trait SandboxBackend: Send + Sync {
    fn execute(
        &self,
        spec: &CommandSpec,
        policy: &SandboxPolicy,
        cancel_flag: &AtomicBool,
    ) -> Result<CommandResult, String>;
}

/// High-level sandbox execution runner.
#[derive(Debug, Clone, Default)]
pub struct SandboxRunner {
    backend: SystemSandboxRunner,
}

impl SandboxRunner {
    pub fn new() -> Self {
        Self {
            backend: SystemSandboxRunner::new(),
        }
    }

    pub fn run(
        &self,
        spec: &CommandSpec,
        policy: &SandboxPolicy,
        cancel_flag: &AtomicBool,
    ) -> Result<CommandResult, String> {
        self.backend.execute(spec, policy, cancel_flag)
    }
}

/// Concrete OS-backed sandbox runner:
/// - macOS (`target_os = "macos"`): wraps processes with `/usr/bin/sandbox-exec -f <profile.sb>`
///   when `policy.mode != SandboxMode::FullAccess`.
/// - Linux (`target_os = "linux"`): wraps processes with `bwrap` (bubblewrap) when
///   `policy.mode != SandboxMode::FullAccess`.
/// - Other OSes or `FullAccess`: runs directly (`FullAccess`) or errors asking for `/sandbox off`.
#[derive(Debug, Clone, Default)]
pub struct SystemSandboxRunner;

impl SystemSandboxRunner {
    pub fn new() -> Self {
        Self
    }

    pub fn run(
        &self,
        spec: &CommandSpec,
        policy: &SandboxPolicy,
        cancel_flag: &AtomicBool,
    ) -> Result<CommandResult, String> {
        self.run_streaming(spec, policy, cancel_flag, None)
    }

    pub fn run_streaming(
        &self,
        spec: &CommandSpec,
        policy: &SandboxPolicy,
        cancel_flag: &AtomicBool,
        output_hub: Option<&CommandOutputHub>,
    ) -> Result<CommandResult, String> {
        let _run_guard = EphemeralRunDir::create()?;
        let effective_tmp = _run_guard.tmp_dir();

        let (mut cmd, sandbox_used) =
            build_command(spec, policy, _run_guard.profile_path(), effective_tmp)?;

        let clean_env = policy.sanitized_env(Some(effective_tmp));
        cmd.env_clear();
        for (k, v) in clean_env {
            cmd.env(k, v);
        }

        cmd.current_dir(&spec.cwd)
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());

        #[cfg(unix)]
        {
            use std::os::unix::process::CommandExt;
            cmd.process_group(0);
        }

        let mut child = cmd
            .spawn()
            .map_err(|e| format!("failed to spawn '{}': {e}", spec.program))?;

        let max_bytes = policy.max_output_bytes;
        let stdout_handle = child
            .stdout
            .take()
            .map(|r| spawn_reader(r, max_bytes, "stdout", output_hub.cloned()));
        let stderr_handle = child
            .stderr
            .take()
            .map(|r| spawn_reader(r, max_bytes, "stderr", output_hub.cloned()));

        const MAX_TIMEOUT_MS: u64 = 600_000;
        let timeout_ms = spec
            .timeout_ms
            .unwrap_or(policy.default_timeout_ms)
            .clamp(50, MAX_TIMEOUT_MS);
        let deadline = Instant::now()
            .checked_add(Duration::from_millis(timeout_ms))
            .unwrap_or_else(|| Instant::now() + Duration::from_millis(MAX_TIMEOUT_MS));

        let pgid = child.id();
        let mut timed_out = false;
        let mut cancelled = false;
        let status = loop {
            match child.try_wait() {
                Ok(Some(st)) => break Some(st),
                Ok(None) => {
                    if cancel_flag.load(Ordering::SeqCst) {
                        cancelled = true;
                        kill_process_group(&mut child);
                        break child.wait().ok();
                    }
                    if Instant::now() >= deadline {
                        timed_out = true;
                        kill_process_group(&mut child);
                        break child.wait().ok();
                    }
                    thread::sleep(Duration::from_millis(10));
                }
                Err(_) => {
                    kill_process_group(&mut child);
                    let _ = child.wait();
                    break None;
                }
            }
        };

        // Guard against background grandchildren (e.g. `sleep 300 &`) keeping stdio pipes open
        // after the shell exits: wait briefly for EOF, then terminate remaining group members.
        let stdout = join_reader_bounded(stdout_handle, pgid);
        let stderr = join_reader_bounded(stderr_handle, pgid);

        let exit_code = status.and_then(|s| s.code()).unwrap_or(-1);
        let sandbox_blocked = policy.mode != SandboxMode::FullAccess
            && !cancelled
            && !timed_out
            && exit_code != 0
            && is_sandbox_denial(&stderr);

        Ok(CommandResult {
            exit_code,
            stdout,
            stderr,
            timed_out,
            cancelled,
            sandbox_blocked,
            sandbox_used,
        })
    }
}

impl SandboxBackend for SystemSandboxRunner {
    fn execute(
        &self,
        spec: &CommandSpec,
        policy: &SandboxPolicy,
        cancel_flag: &AtomicBool,
    ) -> Result<CommandResult, String> {
        self.run_streaming(spec, policy, cancel_flag, None)
    }
}

pub(crate) fn build_command(
    spec: &CommandSpec,
    policy: &SandboxPolicy,
    profile_path: &Path,
    tmp_dir: &Path,
) -> Result<(Command, String), String> {
    if policy.mode == SandboxMode::FullAccess {
        let mut cmd = Command::new(&spec.program);
        cmd.args(&spec.args);
        return Ok((cmd, "none (full_access)".to_string()));
    }

    #[cfg(target_os = "macos")]
    {
        if !Path::new("/usr/bin/sandbox-exec").exists() {
            return Err("macOS /usr/bin/sandbox-exec binary not found".to_string());
        }
        let sbpl = build_seatbelt_profile(policy, Some(tmp_dir));
        fs::write(profile_path, sbpl).map_err(|e| {
            format!(
                "failed to write seatbelt profile {}: {e}",
                profile_path.display()
            )
        })?;

        let mut cmd = Command::new("/usr/bin/sandbox-exec");
        cmd.arg("-f")
            .arg(profile_path)
            .arg("--")
            .arg(&spec.program)
            .args(&spec.args);
        let label = format!(
            "macos-seatbelt:{}/net={}",
            policy.mode.short_label(),
            policy.network.as_str()
        );
        Ok((cmd, label))
    }

    #[cfg(target_os = "linux")]
    {
        let _ = profile_path;
        let bwrap = super::linux_bwrap::resolve_bwrap_binary().ok_or_else(|| {
            "Linux OS sandbox requires 'bwrap' (bubblewrap); install bubblewrap (e.g. `sudo apt install bubblewrap`) or switch to /sandbox off (full_access)".to_string()
        })?;
        let args = super::linux_bwrap::build_bwrap_args(
            policy,
            Some(tmp_dir),
            &spec.program,
            &spec.args,
            &spec.cwd,
        );
        let mut cmd = Command::new(bwrap);
        cmd.args(args);
        let label = format!(
            "linux-bwrap:{}/net={}",
            policy.mode.short_label(),
            policy.network.as_str()
        );
        Ok((cmd, label))
    }

    #[cfg(not(any(target_os = "macos", target_os = "linux")))]
    {
        let _ = (profile_path, tmp_dir);
        Err(format!(
            "OS sandbox ({}) is only supported on macOS (seatbelt) and Linux (bwrap); switch to /sandbox off (full_access) to run unsandboxed",
            policy.mode.as_str()
        ))
    }
}

pub(crate) struct EphemeralRunDir {
    root: PathBuf,
    tmp: PathBuf,
    profile: PathBuf,
}

impl EphemeralRunDir {
    pub(crate) fn create() -> Result<Self, String> {
        let seq = SANDBOX_RUN_SEQ.fetch_add(1, Ordering::Relaxed);
        let pid = std::process::id();
        let base_tmp =
            fs::canonicalize(std::env::temp_dir()).unwrap_or_else(|_| std::env::temp_dir());
        let root = base_tmp.join(format!("athena_sb_{pid}_{seq}"));
        let tmp = root.join("tmp");
        let profile = root.join("profile.sb");
        fs::create_dir_all(&tmp)
            .map_err(|e| format!("failed to create sandbox temp dir {}: {e}", tmp.display()))?;
        Ok(Self { root, tmp, profile })
    }

    pub(crate) fn tmp_dir(&self) -> &Path {
        &self.tmp
    }

    pub(crate) fn profile_path(&self) -> &Path {
        &self.profile
    }
}

impl Drop for EphemeralRunDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.root);
    }
}

fn spawn_reader<R: Read + Send + 'static>(
    mut reader: R,
    max_bytes: usize,
    stream_name: &'static str,
    output_hub: Option<CommandOutputHub>,
) -> thread::JoinHandle<String> {
    thread::spawn(move || {
        let mut buf = Vec::new();
        let mut chunk = [0u8; 4096];
        let mut truncated = false;
        while let Ok(n) = reader.read(&mut chunk) {
            if n == 0 {
                break;
            }
            if buf.len() < max_bytes {
                let take = (max_bytes - buf.len()).min(n);
                let slice = &chunk[..take];
                buf.extend_from_slice(slice);
                if let Some(hub) = &output_hub {
                    let text = String::from_utf8_lossy(slice);
                    hub.emit(stream_name, &text);
                }
                if take < n {
                    truncated = true;
                }
            } else {
                truncated = true;
            }
        }
        let mut s = String::from_utf8_lossy(&buf).to_string();
        if truncated {
            let note = "\n... [output truncated]";
            if let Some(hub) = &output_hub {
                hub.emit(stream_name, note);
            }
            s.push_str(note);
        }
        s
    })
}

fn join_reader_bounded(handle: Option<thread::JoinHandle<String>>, pgid: u32) -> String {
    let Some(h) = handle else {
        return String::new();
    };
    let drain_deadline = Instant::now() + Duration::from_millis(150);
    while !h.is_finished() && Instant::now() < drain_deadline {
        thread::sleep(Duration::from_millis(5));
    }
    if !h.is_finished() {
        kill_pgid_force(pgid);
    }
    h.join().unwrap_or_default()
}

fn kill_pgid_force(pid: u32) {
    #[cfg(unix)]
    send_pgid_signal(pid, 9);
    #[cfg(not(unix))]
    {
        let _ = pid;
    }
}

pub(crate) fn kill_process_group(child: &mut Child) {
    #[cfg(unix)]
    {
        let pid = child.id();
        send_pgid_signal(pid, 15);
        thread::sleep(Duration::from_millis(20));
        // Always SIGKILL the entire process group so grandchildren ignoring SIGTERM cannot survive.
        send_pgid_signal(pid, 9);
    }
    let _ = child.kill();
}

#[cfg(unix)]
fn send_pgid_signal(pid: u32, sig: i32) {
    unsafe extern "C" {
        fn kill(pid: i32, sig: i32) -> i32;
    }
    if let Ok(pgid) = i32::try_from(pid)
        && pgid > 0
    {
        unsafe {
            let _ = kill(-pgid, sig);
        }
    }
}

fn is_sandbox_denial(stderr: &str) -> bool {
    let lower = stderr.to_ascii_lowercase();
    lower.contains("operation not permitted")
        || lower.contains("sandbox-exec")
        || lower.contains("sandbox_apply")
        || lower.contains("read-only file system")
        || lower.contains("device or resource busy")
        || lower.contains("permission denied")
        || lower.contains("bwrap:")
}
