use std::collections::{BTreeMap, VecDeque};
use std::fs::File;
use std::io::{Read, Write};
use std::process::{Child, Stdio};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::sandbox::runner::{EphemeralRunDir, build_command, kill_process_group};
use crate::sandbox::{CommandSpec, NetworkAccess, SandboxMode, SharedSandboxPolicy};
use crate::tool::{FnTool, ToolRegistry};

const MAX_TERMINAL_SESSIONS: usize = 16;
const MAX_OUTPUT_BUFFER_BYTES: usize = 256 * 1024;
const DEFAULT_TAIL_CHARS: usize = 8_000;
const MAX_START_WAIT_MS: u64 = 10_000;
const MAX_READ_WAIT_MS: u64 = 10_000;
const MAX_WRITE_WAIT_MS: u64 = 5_000;

static NEXT_TERMINAL_SEQ: AtomicU64 = AtomicU64::new(1);

type TerminalWriter = Box<dyn Write + Send>;
type SpawnedTerminal = (Child, Option<TerminalWriter>, bool);

/// Options controlling how a new terminal session is started.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct TerminalStartOptions {
    pub pty: bool,
    pub cols: u16,
    pub rows: u16,
    pub wait_ms: u64,
    pub bypass_sandbox: bool,
}

impl Default for TerminalStartOptions {
    fn default() -> Self {
        Self {
            pty: true,
            cols: 120,
            rows: 24,
            wait_ms: 500,
            bypass_sandbox: false,
        }
    }
}

/// Snapshot of a tracked background/interactive terminal session.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TerminalSummary {
    pub id: String,
    pub command: String,
    pub pty: bool,
    pub status: String,
    pub exit_code: Option<i32>,
    pub sandbox: String,
    pub bytes_seen: usize,
}

#[derive(Default)]
struct OutputRing {
    buf: VecDeque<u8>,
    total_bytes: usize,
    dropped_bytes: usize,
}

impl OutputRing {
    fn push(&mut self, data: &[u8]) {
        if data.is_empty() {
            return;
        }
        self.total_bytes += data.len();
        self.buf.extend(data.iter().copied());
        if self.buf.len() > MAX_OUTPUT_BUFFER_BYTES {
            let overflow = self.buf.len() - MAX_OUTPUT_BUFFER_BYTES;
            self.buf.drain(0..overflow);
            self.dropped_bytes += overflow;
        }
    }

    fn read_from_offset(&self, offset: usize) -> (String, usize, bool) {
        let truncated = offset < self.dropped_bytes;
        let effective_start = offset.saturating_sub(self.dropped_bytes);
        let bytes: Vec<u8> = if effective_start < self.buf.len() {
            self.buf.iter().skip(effective_start).copied().collect()
        } else {
            Vec::new()
        };
        let text = String::from_utf8_lossy(&bytes).to_string();
        (text, self.total_bytes, truncated)
    }

    fn read_tail_chars(&self, max_chars: usize) -> (String, usize, bool) {
        let all: Vec<u8> = self.buf.iter().copied().collect();
        let text = String::from_utf8_lossy(&all).to_string();
        let char_count = text.chars().count();
        if char_count <= max_chars {
            return (text, self.total_bytes, self.dropped_bytes > 0);
        }
        let skip = char_count - max_chars;
        let tail: String = text.chars().skip(skip).collect();
        (tail, self.total_bytes, true)
    }
}

struct TerminalSession {
    id: String,
    command: String,
    pty: bool,
    sandbox_used: String,
    child: Child,
    pgid: u32,
    writer: Option<TerminalWriter>,
    output: Arc<Mutex<OutputRing>>,
    closed: Arc<AtomicBool>,
    exit_code: Option<i32>,
    stopped: bool,
    _run_guard: EphemeralRunDir,
}

impl TerminalSession {
    fn refresh_status(&mut self) -> (&'static str, Option<i32>) {
        if self.exit_code.is_some() {
            return if self.stopped {
                ("stopped", self.exit_code)
            } else {
                ("exited", self.exit_code)
            };
        }
        match self.child.try_wait() {
            Ok(Some(st)) => {
                self.exit_code = Some(st.code().unwrap_or(-1));
                self.writer = None;
                if self.stopped {
                    ("stopped", self.exit_code)
                } else {
                    ("exited", self.exit_code)
                }
            }
            Ok(None) => ("running", None),
            Err(_) => {
                self.exit_code = Some(-1);
                self.writer = None;
                ("exited", self.exit_code)
            }
        }
    }

    fn bytes_seen(&self) -> usize {
        self.output.lock().map(|g| g.total_bytes).unwrap_or(0)
    }

    fn summary(&mut self) -> TerminalSummary {
        let (status, exit_code) = self.refresh_status();
        TerminalSummary {
            id: self.id.clone(),
            command: self.command.clone(),
            pty: self.pty,
            status: status.to_string(),
            exit_code,
            sandbox: self.sandbox_used.clone(),
            bytes_seen: self.bytes_seen(),
        }
    }

    fn wait_for_output(&mut self, prev_bytes: usize, wait_ms: u64) {
        if wait_ms == 0 {
            return;
        }
        let deadline = Instant::now() + Duration::from_millis(wait_ms);
        let mut last_bytes = prev_bytes;
        let mut last_change = Instant::now();
        while Instant::now() < deadline {
            let (status, _) = self.refresh_status();
            let cur = self.bytes_seen();
            if cur > last_bytes {
                last_bytes = cur;
                last_change = Instant::now();
            } else if cur > prev_bytes && last_change.elapsed() >= Duration::from_millis(120) {
                // Output arrived and settled briefly.
                break;
            }
            if status != "running" && self.closed.load(Ordering::SeqCst) {
                break;
            }
            thread::sleep(Duration::from_millis(15));
        }
    }

    fn stop(&mut self) -> (&'static str, Option<i32>) {
        self.stopped = true;
        self.writer = None;
        if self.exit_code.is_none() {
            #[cfg(unix)]
            {
                send_signal_to_pgid(self.pgid, SIGTERM_NUM);
            }
            let grace = Instant::now() + Duration::from_millis(150);
            while Instant::now() < grace {
                if let Ok(Some(st)) = self.child.try_wait() {
                    self.exit_code = Some(st.code().unwrap_or(-1));
                    break;
                }
                thread::sleep(Duration::from_millis(10));
            }
            if self.exit_code.is_none() {
                kill_process_group(&mut self.child);
                let code = self
                    .child
                    .wait()
                    .ok()
                    .and_then(|s| s.code())
                    .unwrap_or(-1);
                self.exit_code = Some(code);
            }
        }
        ("stopped", self.exit_code)
    }

    fn read_output(&self, offset: Option<usize>, tail_chars: usize) -> (String, usize, bool) {
        let Ok(guard) = self.output.lock() else {
            return (String::new(), 0, false);
        };
        if let Some(off) = offset {
            guard.read_from_offset(off)
        } else {
            guard.read_tail_chars(tail_chars)
        }
    }
}

impl Drop for TerminalSession {
    fn drop(&mut self) {
        self.writer = None;
        if self.exit_code.is_none() {
            let _ = self.stop();
        }
    }
}

/// Manages background processes and interactive PTY terminal sessions for an agent.
#[derive(Default)]
pub struct TerminalManager {
    sessions: Mutex<BTreeMap<String, TerminalSession>>,
}

impl TerminalManager {
    pub fn new() -> Self {
        Self {
            sessions: Mutex::new(BTreeMap::new()),
        }
    }

    pub fn list(&self) -> Vec<TerminalSummary> {
        let Ok(mut guard) = self.sessions.lock() else {
            return Vec::new();
        };
        guard.values_mut().map(TerminalSession::summary).collect()
    }

    pub fn start(
        &self,
        command: &str,
        policy: &SharedSandboxPolicy,
        opts: TerminalStartOptions,
    ) -> Result<String, String> {
        let trimmed = command.trim();
        if trimmed.is_empty() {
            return Err("command cannot be empty".to_string());
        }

        // Enforce active session cap by pruning exited sessions first.
        {
            let mut guard = self
                .sessions
                .lock()
                .map_err(|_| "terminal manager lock poisoned".to_string())?;
            let mut running_count = 0usize;
            for s in guard.values_mut() {
                if s.refresh_status().0 == "running" {
                    running_count += 1;
                }
            }
            if running_count >= MAX_TERMINAL_SESSIONS {
                return Err(format!(
                    "maximum active terminal sessions ({MAX_TERMINAL_SESSIONS}) reached; stop an existing terminal first"
                ));
            }
            if guard.len() >= MAX_TERMINAL_SESSIONS {
                let mut exited_ids = Vec::new();
                for (id, s) in guard.iter_mut() {
                    if s.refresh_status().0 != "running" {
                        exited_ids.push(id.clone());
                    }
                }
                for id in exited_ids {
                    if guard.len() < MAX_TERMINAL_SESSIONS {
                        break;
                    }
                    guard.remove(&id);
                }
            }
        }

        let mut effective_policy = policy
            .lock()
            .map_err(|_| "sandbox policy lock poisoned".to_string())?
            .clone();
        if opts.bypass_sandbox {
            effective_policy.mode = SandboxMode::FullAccess;
            effective_policy.network = NetworkAccess::Allowed;
        }

        let run_guard = EphemeralRunDir::create()?;
        let effective_tmp = run_guard.tmp_dir();
        let spec = CommandSpec::shell(trimmed, effective_policy.workspace_root.clone(), None);
        let (mut cmd, sandbox_used) =
            build_command(&spec, &effective_policy, run_guard.profile_path(), effective_tmp)?;

        let mut clean_env = effective_policy.sanitized_env(Some(effective_tmp));
        clean_env.retain(|(k, _)| k != "TERM");
        clean_env.push(("TERM".to_string(), "xterm-256color".to_string()));
        cmd.env_clear();
        for (k, v) in clean_env {
            cmd.env(k, v);
        }
        cmd.current_dir(&spec.cwd);

        let output = Arc::new(Mutex::new(OutputRing::default()));
        let closed = Arc::new(AtomicBool::new(false));
        let (child, writer, actual_pty) = spawn_terminal_child(
            &mut cmd,
            opts.pty,
            opts.cols.clamp(20, 400),
            opts.rows.clamp(5, 200),
            Arc::clone(&output),
            Arc::clone(&closed),
        )?;

        let pgid = child.id();
        let id = format!("term_{}", NEXT_TERMINAL_SEQ.fetch_add(1, Ordering::Relaxed));
        let mut session = TerminalSession {
            id: id.clone(),
            command: trimmed.to_string(),
            pty: actual_pty,
            sandbox_used,
            child,
            pgid,
            writer,
            output,
            closed,
            exit_code: None,
            stopped: false,
            _run_guard: run_guard,
        };

        session.wait_for_output(0, opts.wait_ms.min(MAX_START_WAIT_MS));
        let (status, exit_code) = session.refresh_status();
        let (text, next_offset, truncated) = session.read_output(Some(0), DEFAULT_TAIL_CHARS);
        let header = format_terminal_header(
            &session.id,
            status,
            exit_code,
            session.pty,
            &session.sandbox_used,
            next_offset,
            truncated,
        );

        let mut guard = self
            .sessions
            .lock()
            .map_err(|_| "terminal manager lock poisoned".to_string())?;
        guard.insert(id, session);

        if text.is_empty() {
            Ok(format!("{header}\n(no output yet)"))
        } else {
            Ok(format!("{header}\n{text}"))
        }
    }

    pub fn read(
        &self,
        terminal_id: &str,
        offset: Option<usize>,
        wait_ms: u64,
        tail_chars: usize,
    ) -> Result<String, String> {
        let mut guard = self
            .sessions
            .lock()
            .map_err(|_| "terminal manager lock poisoned".to_string())?;
        let session = guard
            .get_mut(terminal_id)
            .ok_or_else(|| format!("unknown terminal_id '{terminal_id}'"))?;
        let prev_bytes = offset.unwrap_or_else(|| session.bytes_seen());
        let clamped_wait = wait_ms.min(MAX_READ_WAIT_MS);
        if clamped_wait > 0 {
            let (cur_status, _) = session.refresh_status();
            if cur_status == "running" {
                session.wait_for_output(prev_bytes, clamped_wait);
            }
        }
        let (status, exit_code) = session.refresh_status();
        let (text, next_offset, truncated) =
            session.read_output(offset, tail_chars.clamp(100, MAX_OUTPUT_BUFFER_BYTES));
        let header = format_terminal_header(
            &session.id,
            status,
            exit_code,
            session.pty,
            &session.sandbox_used,
            next_offset,
            truncated,
        );
        if text.is_empty() {
            Ok(format!("{header}\n(no new output)"))
        } else {
            Ok(format!("{header}\n{text}"))
        }
    }

    pub fn write(
        &self,
        terminal_id: &str,
        input: Option<&str>,
        signal: Option<&str>,
        wait_ms: u64,
    ) -> Result<String, String> {
        let mut guard = self
            .sessions
            .lock()
            .map_err(|_| "terminal manager lock poisoned".to_string())?;
        let session = guard
            .get_mut(terminal_id)
            .ok_or_else(|| format!("unknown terminal_id '{terminal_id}'"))?;
        let prev_bytes = session.bytes_seen();
        let (cur_status, _) = session.refresh_status();

        if let Some(sig) = signal.map(str::trim).filter(|s| !s.is_empty()) {
            match sig.to_ascii_uppercase().as_str() {
                "SIGINT" | "INT" | "CTRL-C" => {
                    if cur_status == "running" {
                        #[cfg(unix)]
                        {
                            if session.pty
                                && let Some(w) = session.writer.as_mut()
                            {
                                let _ = w.write_all(&[0x03]);
                                let _ = w.flush();
                            }
                            send_signal_to_pgid(session.pgid, SIGINT_NUM);
                        }
                    }
                }
                "SIGTERM" | "TERM" => {
                    if cur_status == "running" {
                        #[cfg(unix)]
                        send_signal_to_pgid(session.pgid, SIGTERM_NUM);
                    }
                }
                "EOF" | "CTRL-D" => {
                    if session.pty {
                        if let Some(w) = session.writer.as_mut() {
                            let _ = w.write_all(&[0x04]);
                            let _ = w.flush();
                        }
                    } else {
                        session.writer = None;
                    }
                }
                other => {
                    return Err(format!(
                        "unsupported signal '{other}'; expected SIGINT, SIGTERM, or EOF"
                    ));
                }
            }
        }

        if let Some(data) = input {
            if cur_status != "running" {
                return Err(format!("terminal '{terminal_id}' is not running ({cur_status})"));
            }
            let writer = session
                .writer
                .as_mut()
                .ok_or_else(|| format!("terminal '{terminal_id}' stdin is closed"))?;
            writer
                .write_all(data.as_bytes())
                .map_err(|e| format!("failed to write to terminal '{terminal_id}': {e}"))?;
            writer
                .flush()
                .map_err(|e| format!("failed to flush terminal '{terminal_id}': {e}"))?;
        }

        session.wait_for_output(prev_bytes, wait_ms.min(MAX_WRITE_WAIT_MS));
        let (status, exit_code) = session.refresh_status();
        let (text, next_offset, truncated) =
            session.read_output(Some(prev_bytes), DEFAULT_TAIL_CHARS);
        let header = format_terminal_header(
            &session.id,
            status,
            exit_code,
            session.pty,
            &session.sandbox_used,
            next_offset,
            truncated,
        );
        if text.is_empty() {
            Ok(format!("{header}\n(no new output)"))
        } else {
            Ok(format!("{header}\n{text}"))
        }
    }

    pub fn stop(&self, terminal_id: &str) -> Result<String, String> {
        let mut guard = self
            .sessions
            .lock()
            .map_err(|_| "terminal manager lock poisoned".to_string())?;
        let session = guard
            .get_mut(terminal_id)
            .ok_or_else(|| format!("unknown terminal_id '{terminal_id}'"))?;
        let (status, exit_code) = session.stop();
        let (text, next_offset, truncated) = session.read_output(None, 2_000);
        let header = format_terminal_header(
            &session.id,
            status,
            exit_code,
            session.pty,
            &session.sandbox_used,
            next_offset,
            truncated,
        );
        if text.is_empty() {
            Ok(header)
        } else {
            Ok(format!("{header}\n{text}"))
        }
    }
}

/// Registers background process and interactive PTY tools bound to `policy` and `manager`.
pub fn register_terminal_tools(
    tools: &mut ToolRegistry,
    policy: SharedSandboxPolicy,
    manager: Arc<TerminalManager>,
) {
    let mgr_start = Arc::clone(&manager);
    tools.register(
        FnTool::sensitive(
            "start_terminal",
            "Starts a long-running background process or interactive PTY session inside the workspace sandbox (e.g., dev server, watcher, REPL, interactive CLI). Returns terminal_id and initial output.",
            move |args| {
                let obj = parse_json_obj(args)?;
                let command = obj
                    .get("command")
                    .and_then(Value::as_str)
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .ok_or_else(|| "missing required 'command' field".to_string())?;
                let opts = TerminalStartOptions {
                    pty: obj.get("pty").and_then(Value::as_bool).unwrap_or(true),
                    cols: obj.get("cols").and_then(Value::as_u64).unwrap_or(120) as u16,
                    rows: obj.get("rows").and_then(Value::as_u64).unwrap_or(24) as u16,
                    wait_ms: obj.get("wait_ms").and_then(Value::as_u64).unwrap_or(500),
                    bypass_sandbox: obj
                        .get("bypass_sandbox")
                        .and_then(Value::as_bool)
                        .unwrap_or(false),
                };
                mgr_start.start(command, &policy, opts)
            },
        )
        .with_parameters(
            r#"{"type":"object","properties":{"command":{"type":"string","description":"Shell command to start"},"pty":{"type":"boolean","description":"Allocate an interactive PTY (default: true)"},"cols":{"type":"integer","description":"PTY column width (default: 120)"},"rows":{"type":"integer","description":"PTY row height (default: 24)"},"wait_ms":{"type":"integer","description":"Initial wait for startup output in ms (default: 500, max: 10000)"},"bypass_sandbox":{"type":"boolean","description":"Request single-command out-of-sandbox execution requiring user approval"},"escalation_reason":{"type":"string","description":"Short reason shown when bypass_sandbox is true"}},"required":["command"]}"#,
        ),
    );

    let mgr_read = Arc::clone(&manager);
    tools.register(
        FnTool::new(
            "read_terminal",
            "Reads live or incremental output from a background/interactive terminal session without blocking indefinitely.",
            move |args| {
                let obj = parse_json_obj(args)?;
                let id = obj
                    .get("terminal_id")
                    .and_then(Value::as_str)
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .ok_or_else(|| "missing required 'terminal_id' field".to_string())?;
                let offset = obj.get("offset").and_then(Value::as_u64).map(|v| v as usize);
                let wait_ms = obj.get("wait_ms").and_then(Value::as_u64).unwrap_or(200);
                let tail_chars = obj
                    .get("tail_chars")
                    .and_then(Value::as_u64)
                    .map(|v| v as usize)
                    .unwrap_or(DEFAULT_TAIL_CHARS);
                mgr_read.read(id, offset, wait_ms, tail_chars)
            },
        )
        .parallel_safe()
        .with_parameters(
            r#"{"type":"object","properties":{"terminal_id":{"type":"string","description":"Terminal ID returned by start_terminal"},"offset":{"type":"integer","description":"Byte offset (next_offset from previous read) for incremental reads"},"wait_ms":{"type":"integer","description":"Max ms to wait for new output (default: 200, max: 10000)"},"tail_chars":{"type":"integer","description":"Characters to return when offset is omitted (default: 8000)"}},"required":["terminal_id"]}"#,
        ),
    );

    let mgr_write = Arc::clone(&manager);
    tools.register(
        FnTool::sensitive(
            "write_terminal",
            "Sends stdin input or a control signal (SIGINT, SIGTERM, EOF) to a running terminal session and returns any new output.",
            move |args| {
                let obj = parse_json_obj(args)?;
                let id = obj
                    .get("terminal_id")
                    .and_then(Value::as_str)
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .ok_or_else(|| "missing required 'terminal_id' field".to_string())?;
                let input = obj.get("input").and_then(Value::as_str);
                let signal = obj.get("signal").and_then(Value::as_str);
                if input.is_none() && signal.is_none() {
                    return Err("either 'input' or 'signal' is required".to_string());
                }
                let wait_ms = obj.get("wait_ms").and_then(Value::as_u64).unwrap_or(300);
                mgr_write.write(id, input, signal, wait_ms)
            },
        )
        .with_parameters(
            r#"{"type":"object","properties":{"terminal_id":{"type":"string","description":"Terminal ID returned by start_terminal"},"input":{"type":"string","description":"Raw text to send to stdin (include \\n to submit a line)"},"signal":{"type":"string","description":"Optional signal: SIGINT, SIGTERM, or EOF"},"wait_ms":{"type":"integer","description":"Max ms to wait for response output (default: 300, max: 5000)"}},"required":["terminal_id"]}"#,
        ),
    );

    let mgr_stop = Arc::clone(&manager);
    tools.register(
        FnTool::sensitive(
            "stop_terminal",
            "Terminates a running terminal session (SIGTERM then SIGKILL to its process group) and returns final status and tail output.",
            move |args| {
                let obj = parse_json_obj(args)?;
                let id = obj
                    .get("terminal_id")
                    .and_then(Value::as_str)
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .ok_or_else(|| "missing required 'terminal_id' field".to_string())?;
                mgr_stop.stop(id)
            },
        )
        .with_parameters(
            r#"{"type":"object","properties":{"terminal_id":{"type":"string","description":"Terminal ID returned by start_terminal"}},"required":["terminal_id"]}"#,
        ),
    );

    tools.register(
        FnTool::new(
            "list_terminals",
            "Lists all tracked background and interactive terminal sessions with their status, mode, command, and output byte count.",
            move |_| {
                let items = manager.list();
                if items.is_empty() {
                    return Ok("No terminal sessions.".to_string());
                }
                let lines: Vec<String> = items
                    .into_iter()
                    .map(|t| {
                        let mode = if t.pty { "pty" } else { "pipe" };
                        let exit = t
                            .exit_code
                            .map(|c| format!(" exit={c}"))
                            .unwrap_or_default();
                        format!(
                            "- {} [{} {}{}] bytes={} cmd=`{}`",
                            t.id, t.status, mode, exit, t.bytes_seen, t.command
                        )
                    })
                    .collect();
                Ok(lines.join("\n"))
            },
        )
        .parallel_safe()
        .with_parameters(r#"{"type":"object","properties":{}}"#),
    );
}

fn parse_json_obj(raw: &str) -> Result<serde_json::Map<String, Value>, String> {
    let val: Value =
        serde_json::from_str(raw.trim()).map_err(|e| format!("invalid JSON arguments: {e}"))?;
    match val {
        Value::Object(map) => Ok(map),
        _ => Err("arguments must be a JSON object".to_string()),
    }
}

fn format_terminal_header(
    id: &str,
    status: &str,
    exit_code: Option<i32>,
    pty: bool,
    sandbox: &str,
    next_offset: usize,
    truncated: bool,
) -> String {
    let mode = if pty { "pty" } else { "pipe" };
    let exit_part = exit_code
        .map(|c| format!(" | exit_code: {c}"))
        .unwrap_or_default();
    let trunc_part = if truncated { " | truncated: true" } else { "" };
    format!(
        "[terminal: {id} | status: {status}{exit_part} | mode: {mode} | sandbox: {sandbox} | next_offset: {next_offset}{trunc_part}]"
    )
}

fn spawn_terminal_child(
    cmd: &mut std::process::Command,
    use_pty: bool,
    cols: u16,
    rows: u16,
    output: Arc<Mutex<OutputRing>>,
    closed: Arc<AtomicBool>,
) -> Result<SpawnedTerminal, String> {
    #[cfg(unix)]
    if use_pty {
        let (child, writer) = spawn_pty_unix(cmd, cols, rows, output, closed)?;
        return Ok((child, Some(Box::new(writer)), true));
    }
    let _ = (use_pty, cols, rows);
    spawn_piped(cmd, output, closed)
}

fn spawn_piped(
    cmd: &mut std::process::Command,
    output: Arc<Mutex<OutputRing>>,
    closed: Arc<AtomicBool>,
) -> Result<SpawnedTerminal, String> {
    cmd.stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    #[cfg(unix)]
    {
        use std::os::unix::process::CommandExt;
        cmd.process_group(0);
    }
    let mut child = cmd
        .spawn()
        .map_err(|e| format!("failed to spawn terminal command: {e}"))?;
    let writer = child
        .stdin
        .take()
        .map(|s| Box::new(s) as TerminalWriter);
    let stdout = child.stdout.take();
    let stderr = child.stderr.take();
    let closed_out = Arc::clone(&closed);
    let out_buf = Arc::clone(&output);
    let err_buf = output;
    if let Some(r) = stdout {
        thread::spawn(move || read_into_ring(r, out_buf, Some(closed_out)));
    }
    if let Some(r) = stderr {
        thread::spawn(move || read_into_ring(r, err_buf, None));
    }
    Ok((child, writer, false))
}

fn read_into_ring<R: Read>(mut reader: R, output: Arc<Mutex<OutputRing>>, mark_closed: Option<Arc<AtomicBool>>) {
    let mut chunk = [0u8; 4096];
    loop {
        match reader.read(&mut chunk) {
            Ok(0) => break,
            Ok(n) => {
                if let Ok(mut guard) = output.lock() {
                    guard.push(&chunk[..n]);
                }
            }
            Err(e) => {
                // On macOS/Linux, reading a PTY master after slave closes yields EIO (errno 5).
                #[cfg(unix)]
                if e.raw_os_error() == Some(5) {
                    break;
                }
                if e.kind() == std::io::ErrorKind::Interrupted {
                    continue;
                }
                break;
            }
        }
    }
    if let Some(flag) = mark_closed {
        flag.store(true, Ordering::SeqCst);
    }
}

#[cfg(unix)]
const SIGINT_NUM: i32 = 2;
#[cfg(unix)]
const SIGTERM_NUM: i32 = 15;

#[cfg(unix)]
fn send_signal_to_pgid(pgid: u32, sig: i32) {
    unsafe extern "C" {
        fn kill(pid: i32, sig: i32) -> i32;
    }
    if pgid > 0 {
        unsafe {
            let _ = kill(-(pgid as i32), sig);
        }
    }
}

#[cfg(unix)]
fn spawn_pty_unix(
    cmd: &mut std::process::Command,
    cols: u16,
    rows: u16,
    output: Arc<Mutex<OutputRing>>,
    closed: Arc<AtomicBool>,
) -> Result<(Child, File), String> {
    use std::ffi::{CStr, c_ulong};
    use std::os::unix::io::{FromRawFd, RawFd};
    use std::os::unix::process::CommandExt;

    #[cfg(target_os = "macos")]
    const O_RDWR: i32 = 0x0002;
    #[cfg(target_os = "macos")]
    const O_NOCTTY: i32 = 0x20000;
    #[cfg(target_os = "macos")]
    const TIOCSCTTY: c_ulong = 0x2000_7461;
    #[cfg(target_os = "macos")]
    const TIOCSWINSZ: c_ulong = 0x8008_7467;

    #[cfg(not(target_os = "macos"))]
    const O_RDWR: i32 = 2;
    #[cfg(not(target_os = "macos"))]
    const O_NOCTTY: i32 = 0x100;
    #[cfg(not(target_os = "macos"))]
    const TIOCSCTTY: c_ulong = 0x540E;
    #[cfg(not(target_os = "macos"))]
    const TIOCSWINSZ: c_ulong = 0x5414;

    #[repr(C)]
    struct Winsize {
        ws_row: u16,
        ws_col: u16,
        ws_xpixel: u16,
        ws_ypixel: u16,
    }

    unsafe extern "C" {
        fn posix_openpt(flags: i32) -> i32;
        fn grantpt(fd: i32) -> i32;
        fn unlockpt(fd: i32) -> i32;
        fn ptsname(fd: i32) -> *const std::ffi::c_char;
        fn open(path: *const std::ffi::c_char, oflag: i32, ...) -> i32;
        fn close(fd: i32) -> i32;
        fn dup2(oldfd: i32, newfd: i32) -> i32;
        fn setsid() -> i32;
        fn ioctl(fd: i32, request: c_ulong, ...) -> i32;
    }

    let (master_fd, slave_fd): (RawFd, RawFd) = unsafe {
        let master = posix_openpt(O_RDWR | O_NOCTTY);
        if master < 0 {
            return Err("posix_openpt failed".to_string());
        }
        if grantpt(master) != 0 || unlockpt(master) != 0 {
            close(master);
            return Err("grantpt/unlockpt failed".to_string());
        }
        let name_ptr = ptsname(master);
        if name_ptr.is_null() {
            close(master);
            return Err("ptsname returned null".to_string());
        }
        let slave = open(name_ptr, O_RDWR | O_NOCTTY);
        if slave < 0 {
            let name = CStr::from_ptr(name_ptr).to_string_lossy();
            close(master);
            return Err(format!("failed to open PTY slave '{name}'"));
        }
        let ws = Winsize {
            ws_row: rows,
            ws_col: cols,
            ws_xpixel: 0,
            ws_ypixel: 0,
        };
        let _ = ioctl(slave, TIOCSWINSZ, &ws);
        (master, slave)
    };

    cmd.stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());

    unsafe {
        cmd.pre_exec(move || {
            if setsid() < 0 {
                return Err(std::io::Error::last_os_error());
            }
            let _ = ioctl(slave_fd, TIOCSCTTY, 0);
            if dup2(slave_fd, 0) < 0 || dup2(slave_fd, 1) < 0 || dup2(slave_fd, 2) < 0 {
                return Err(std::io::Error::last_os_error());
            }
            if slave_fd > 2 {
                close(slave_fd);
            }
            if master_fd > 2 {
                close(master_fd);
            }
            Ok(())
        });
    }

    let child = match cmd.spawn() {
        Ok(c) => c,
        Err(e) => {
            unsafe {
                close(slave_fd);
                close(master_fd);
            }
            return Err(format!("failed to spawn PTY command: {e}"));
        }
    };

    unsafe {
        close(slave_fd);
    }

    let master_file = unsafe { File::from_raw_fd(master_fd) };
    let reader_file = master_file
        .try_clone()
        .map_err(|e| format!("failed to clone PTY master fd: {e}"))?;
    thread::spawn(move || read_into_ring(reader_file, output, Some(closed)));

    Ok((child, master_file))
}
