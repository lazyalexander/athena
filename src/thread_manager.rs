use std::any::Any;
use std::collections::BTreeMap;
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::sync::mpsc::{self, Receiver, Sender};
use std::sync::{Arc, Condvar, Mutex};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use crate::history::now_millis;
use crate::model::Model;
use crate::protocol::{
    AgentSession, ErrorCode, Event, EventSink, Op, PendingApprovals, SessionStatus,
    deny_all_pending, new_pending_approvals,
};

/// Distinguishes interactive long-lived session threads from short-lived background job threads.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ThreadKind {
    Session,
    BackgroundTask,
}

impl ThreadKind {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Session => "session",
            Self::BackgroundTask => "background_task",
        }
    }
}

/// Live execution state of a managed `Threader`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ThreadState {
    Starting,
    Idle,
    Running {
        op_id: String,
        step: usize,
    },
    WaitingApproval {
        op_id: String,
        approval_id: String,
        step: usize,
    },
    Stopping,
    Stopped,
    Panicked {
        message: String,
    },
}

impl ThreadState {
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::Starting => "starting",
            Self::Idle => "idle",
            Self::Running { .. } => "running",
            Self::WaitingApproval { .. } => "waiting_approval",
            Self::Stopping => "stopping",
            Self::Stopped => "stopped",
            Self::Panicked { .. } => "panicked",
        }
    }

    pub fn is_terminal(&self) -> bool {
        matches!(self, Self::Stopped | Self::Panicked { .. })
    }
}

/// Resource & recovery policy for `ThreadManager`.
#[derive(Debug, Clone)]
pub struct ThreadManagerConfig {
    pub max_restarts: u32,
    pub max_active_threads: Option<usize>,
    pub max_concurrent_turns: Option<usize>,
    pub stop_wait_timeout: Duration,
    pub shutdown_wait_timeout: Duration,
}

impl Default for ThreadManagerConfig {
    fn default() -> Self {
        Self {
            max_restarts: 3,
            max_active_threads: None,
            max_concurrent_turns: None,
            stop_wait_timeout: Duration::from_millis(50),
            shutdown_wait_timeout: Duration::from_millis(200),
        }
    }
}

/// Introspection snapshot of a single managed `Threader`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ThreadSnapshot {
    pub id: String,
    pub name: String,
    pub kind: ThreadKind,
    pub state: ThreadState,
    pub completed_turns: u64,
    pub pending_ops: usize,
    pub started_at_ms: u64,
    pub last_activity_ms: u64,
    pub restart_count: u32,
    pub alive: bool,
}

#[derive(Debug, Clone)]
struct ThreadStats {
    state: ThreadState,
    completed_turns: u64,
    started_at_ms: u64,
    last_activity_ms: u64,
    last_step: usize,
}

impl ThreadStats {
    fn new(now: u64, initial_state: ThreadState) -> Self {
        Self {
            state: initial_state,
            completed_turns: 0,
            started_at_ms: now,
            last_activity_ms: now,
            last_step: 0,
        }
    }
}

struct ConcurrencyLimiter {
    max: usize,
    active: Mutex<usize>,
    cv: Condvar,
}

impl ConcurrencyLimiter {
    fn new(max: usize) -> Arc<Self> {
        Arc::new(Self {
            max: max.max(1),
            active: Mutex::new(0),
            cv: Condvar::new(),
        })
    }

    fn acquire(self: &Arc<Self>, cancel_flag: &AtomicBool) -> Option<ConcurrencyPermit> {
        let mut guard = self.active.lock().ok()?;
        while *guard >= self.max {
            if cancel_flag.load(Ordering::SeqCst) {
                return None;
            }
            let (next_guard, _) = self
                .cv
                .wait_timeout(guard, Duration::from_millis(20))
                .ok()?;
            guard = next_guard;
        }
        *guard += 1;
        Some(ConcurrencyPermit {
            limiter: Arc::clone(self),
        })
    }
}

struct ConcurrencyPermit {
    limiter: Arc<ConcurrencyLimiter>,
}

impl Drop for ConcurrencyPermit {
    fn drop(&mut self) {
        if let Ok(mut guard) = self.limiter.active.lock() {
            *guard = guard.saturating_sub(1);
            self.limiter.cv.notify_one();
        }
    }
}

/// Execution context passed to generic background task threaders (`spawn_task`).
pub struct TaskContext {
    id: String,
    cancel_flag: Arc<AtomicBool>,
    stats: Arc<Mutex<ThreadStats>>,
    forwarder: Sender<(String, Event)>,
}

impl TaskContext {
    pub fn thread_id(&self) -> &str {
        &self.id
    }

    pub fn is_cancelled(&self) -> bool {
        self.cancel_flag.load(Ordering::SeqCst)
    }

    pub fn set_step(&self, op_id: impl Into<String>, step: usize) {
        if let Ok(mut guard) = self.stats.lock() {
            guard.last_step = step;
            guard.last_activity_ms = now_millis();
            guard.state = ThreadState::Running {
                op_id: op_id.into(),
                step,
            };
        }
    }

    pub fn emit(&self, event: Event) {
        if let Ok(mut guard) = self.stats.lock() {
            guard.last_activity_ms = now_millis();
        }
        let _ = self.forwarder.send((self.id.clone(), event));
    }
}

struct ThreaderEventSink {
    thread_id: String,
    forwarder: Sender<(String, Event)>,
    stats: Arc<Mutex<ThreadStats>>,
}

impl ThreaderEventSink {
    fn update_stats<F>(&self, f: F)
    where
        F: FnOnce(&mut ThreadStats),
    {
        if let Ok(mut guard) = self.stats.lock() {
            guard.last_activity_ms = now_millis();
            f(&mut guard);
        }
    }
}

impl EventSink for ThreaderEventSink {
    fn emit(&mut self, event: Event) {
        match &event {
            Event::SessionReady { .. } | Event::SessionReset { .. } => {
                self.update_stats(|s| {
                    s.last_step = 0;
                    if !matches!(
                        s.state,
                        ThreadState::Stopping | ThreadState::Panicked { .. }
                    ) {
                        s.state = ThreadState::Idle;
                    }
                });
            }
            Event::TurnStarted { op_id } => {
                self.update_stats(|s| {
                    s.last_step = 0;
                    if !matches!(
                        s.state,
                        ThreadState::Stopping | ThreadState::Stopped | ThreadState::Panicked { .. }
                    ) {
                        s.state = ThreadState::Running {
                            op_id: op_id.clone(),
                            step: 0,
                        };
                    }
                });
            }
            Event::StepStarted { op_id, step } => {
                self.update_stats(|s| {
                    s.last_step = *step;
                    if !matches!(
                        s.state,
                        ThreadState::Stopping | ThreadState::Stopped | ThreadState::Panicked { .. }
                    ) {
                        s.state = ThreadState::Running {
                            op_id: op_id.clone(),
                            step: *step,
                        };
                    }
                });
            }
            Event::ApprovalRequired {
                op_id,
                approval_id,
                step,
                ..
            } => {
                self.update_stats(|s| {
                    s.last_step = *step;
                    if !matches!(
                        s.state,
                        ThreadState::Stopping | ThreadState::Stopped | ThreadState::Panicked { .. }
                    ) {
                        s.state = ThreadState::WaitingApproval {
                            op_id: op_id.clone(),
                            approval_id: approval_id.clone(),
                            step: *step,
                        };
                    }
                });
            }
            Event::ApprovalResolved { op_id, .. } => {
                self.update_stats(|s| {
                    if let ThreadState::WaitingApproval { step, .. } = &s.state {
                        s.state = ThreadState::Running {
                            op_id: op_id.clone(),
                            step: *step,
                        };
                    }
                });
            }
            Event::TurnCompleted { .. } => {
                self.update_stats(|s| {
                    s.completed_turns += 1;
                    s.last_step = 0;
                    if !matches!(s.state, ThreadState::Stopping) {
                        s.state = ThreadState::Idle;
                    }
                });
            }
            Event::Error { .. } => {
                self.update_stats(|s| {
                    s.last_step = 0;
                    if matches!(
                        s.state,
                        ThreadState::Running { .. } | ThreadState::WaitingApproval { .. }
                    ) {
                        s.state = ThreadState::Idle;
                    }
                });
            }
            Event::ShutdownAck { .. } => {
                self.update_stats(|s| {
                    s.state = ThreadState::Stopping;
                });
            }
            _ => {
                self.update_stats(|_| {});
            }
        }

        let _ = self.forwarder.send((self.thread_id.clone(), event));
    }
}

struct QueuedOp {
    op: Op,
    enqueued_epoch: u64,
    counted: bool,
}

/// Handle to one supervised worker thread (`Threader`).
pub struct Threader {
    id: String,
    name: String,
    kind: ThreadKind,
    op_tx: Option<Sender<QueuedOp>>,
    pending_approvals: PendingApprovals,
    cancel_flag: Arc<AtomicBool>,
    cancel_epoch: Arc<AtomicU64>,
    pending_ops: Arc<AtomicUsize>,
    exited: Arc<AtomicBool>,
    stats: Arc<Mutex<ThreadStats>>,
    restart_count: u32,
    worker: Option<JoinHandle<()>>,
}

impl Threader {
    pub fn id(&self) -> &str {
        &self.id
    }

    pub fn name(&self) -> &str {
        &self.name
    }

    pub fn kind(&self) -> ThreadKind {
        self.kind
    }

    pub fn send_op(&self, op: Op) -> Result<(), String> {
        let Some(tx) = &self.op_tx else {
            return Err(format!("threader [{}] does not accept ops", self.id));
        };
        let enqueued_epoch = self.cancel_epoch.load(Ordering::SeqCst);
        self.pending_ops.fetch_add(1, Ordering::SeqCst);
        if tx
            .send(QueuedOp {
                op,
                enqueued_epoch,
                counted: true,
            })
            .is_err()
        {
            self.pending_ops.fetch_sub(1, Ordering::SeqCst);
            return Err(format!("threader [{}] channel closed", self.id));
        }
        Ok(())
    }

    pub fn interrupt(&self) {
        // Set `cancel_flag` and deny pending approvals BEFORE advancing `cancel_epoch` so
        // ops enqueued under the new epoch cannot be spuriously cancelled by a preempted interrupt.
        self.cancel_flag.store(true, Ordering::SeqCst);
        deny_all_pending(&self.pending_approvals);
        self.cancel_epoch.fetch_add(1, Ordering::SeqCst);
    }

    pub fn is_alive(&self) -> bool {
        self.worker.as_ref().is_some_and(|h| !h.is_finished())
    }

    pub fn snapshot(&self) -> ThreadSnapshot {
        let stats = self
            .stats
            .lock()
            .map(|g| g.clone())
            .unwrap_or_else(|_| ThreadStats::new(0, ThreadState::Stopped));
        ThreadSnapshot {
            id: self.id.clone(),
            name: self.name.clone(),
            kind: self.kind,
            state: stats.state,
            completed_turns: stats.completed_turns,
            pending_ops: self.pending_ops.load(Ordering::SeqCst),
            started_at_ms: stats.started_at_ms,
            last_activity_ms: stats.last_activity_ms,
            restart_count: self.restart_count,
            alive: self.is_alive(),
        }
    }

    fn request_stop(&mut self) {
        if let Ok(mut guard) = self.stats.lock()
            && !guard.state.is_terminal()
        {
            guard.state = ThreadState::Stopping;
            guard.last_activity_ms = now_millis();
        }
        self.cancel_flag.store(true, Ordering::SeqCst);
        deny_all_pending(&self.pending_approvals);
        let enqueued_epoch = self.cancel_epoch.fetch_add(1, Ordering::SeqCst) + 1;
        if let Some(tx) = &self.op_tx {
            let _ = tx.send(QueuedOp {
                op: Op::Shutdown {
                    id: "thread_stop".to_string(),
                },
                enqueued_epoch,
                counted: false,
            });
        }
    }
}

/// Coordinates lifecycle, state tracking, panic isolation, epoch-safe interruption,
/// concurrency limits, and non-blocking reaping for both session and background-task `Threader`s.
pub struct ThreadManager {
    config: ThreadManagerConfig,
    threads: BTreeMap<String, Threader>,
    draining: BTreeMap<String, Arc<AtomicBool>>,
    event_forwarder: Sender<(String, Event)>,
    turn_limiter: Option<Arc<ConcurrencyLimiter>>,
    reaper_tx: Option<Sender<JoinHandle<()>>>,
    reaper_handle: Option<JoinHandle<()>>,
}

impl ThreadManager {
    pub fn new(event_forwarder: Sender<(String, Event)>) -> Self {
        Self::with_config(event_forwarder, ThreadManagerConfig::default())
    }

    pub fn with_config(
        event_forwarder: Sender<(String, Event)>,
        config: ThreadManagerConfig,
    ) -> Self {
        let (reaper_tx, reaper_rx): (Sender<JoinHandle<()>>, Receiver<JoinHandle<()>>) =
            mpsc::channel();
        let reaper_handle = thread::Builder::new()
            .name("athena-thread-reaper".to_string())
            .spawn(move || {
                let mut pending: Vec<JoinHandle<()>> = Vec::new();
                loop {
                    let timeout = if pending.is_empty() {
                        Duration::from_millis(200)
                    } else {
                        Duration::from_millis(15)
                    };
                    match reaper_rx.recv_timeout(timeout) {
                        Ok(handle) => pending.push(handle),
                        Err(mpsc::RecvTimeoutError::Timeout) => {}
                        Err(mpsc::RecvTimeoutError::Disconnected) => {
                            for handle in pending.drain(..) {
                                if handle.is_finished() {
                                    let _ = handle.join();
                                }
                            }
                            break;
                        }
                    }
                    let mut still_running = Vec::with_capacity(pending.len());
                    for handle in pending.drain(..) {
                        if handle.is_finished() {
                            let _ = handle.join();
                        } else {
                            still_running.push(handle);
                        }
                    }
                    pending = still_running;
                }
            })
            .ok();

        let turn_limiter = config.max_concurrent_turns.map(ConcurrencyLimiter::new);

        Self {
            config,
            threads: BTreeMap::new(),
            draining: BTreeMap::new(),
            event_forwarder,
            turn_limiter,
            reaper_tx: Some(reaper_tx),
            reaper_handle,
        }
    }

    pub fn config(&self) -> &ThreadManagerConfig {
        &self.config
    }

    pub fn set_config(&mut self, config: ThreadManagerConfig) {
        self.turn_limiter = config.max_concurrent_turns.map(ConcurrencyLimiter::new);
        self.config = config;
    }

    /// Spawns a supervised `Threader` running an `AgentSession<M>` (1 thread per session).
    /// Replaces a stopped or panicked threader under `id`, incrementing `restart_count`.
    pub fn spawn_session_worker<M: Model + Send + 'static>(
        &mut self,
        id: impl Into<String>,
        thread_name: impl Into<String>,
        session: AgentSession<M>,
    ) -> Result<(), String> {
        let id = id.into();
        let thread_name = thread_name.into();
        let restart_count = self.prepare_slot(&id)?;

        let cancel_flag = session.cancel_signal();
        cancel_flag.store(false, Ordering::SeqCst);
        let cancel_epoch = Arc::new(AtomicU64::new(0));
        let pending_approvals = session.pending_approvals();
        let pending_ops = Arc::new(AtomicUsize::new(0));
        let exited = Arc::new(AtomicBool::new(false));
        let stats = Arc::new(Mutex::new(ThreadStats::new(
            now_millis(),
            ThreadState::Starting,
        )));
        let (op_tx, op_rx) = mpsc::channel();

        let sink = ThreaderEventSink {
            thread_id: id.clone(),
            forwarder: self.event_forwarder.clone(),
            stats: Arc::clone(&stats),
        };

        let worker_id = id.clone();
        let worker_stats = Arc::clone(&stats);
        let worker_pending = Arc::clone(&pending_ops);
        let worker_approvals = Arc::clone(&pending_approvals);
        let worker_forwarder = self.event_forwarder.clone();
        let worker_cancel = Arc::clone(&cancel_flag);
        let worker_epoch = Arc::clone(&cancel_epoch);
        let worker_limiter = self.turn_limiter.clone();
        let worker_exited = Arc::clone(&exited);

        let worker = thread::Builder::new()
            .name(thread_name.clone())
            .spawn(move || {
                struct ExitGuard(Arc<AtomicBool>);
                impl Drop for ExitGuard {
                    fn drop(&mut self) {
                        self.0.store(true, Ordering::SeqCst);
                    }
                }
                let _exit_guard = ExitGuard(worker_exited);
                run_supervised_session_worker(
                    worker_id,
                    session,
                    op_rx,
                    sink,
                    worker_stats,
                    worker_pending,
                    worker_approvals,
                    worker_forwarder,
                    worker_cancel,
                    worker_epoch,
                    worker_limiter,
                );
            })
            .map_err(|e| format!("failed to spawn threader [{id}]: {e}"))?;

        self.threads.insert(
            id.clone(),
            Threader {
                id,
                name: thread_name,
                kind: ThreadKind::Session,
                op_tx: Some(op_tx),
                pending_approvals,
                cancel_flag,
                cancel_epoch,
                pending_ops,
                exited,
                stats,
                restart_count,
                worker: Some(worker),
            },
        );
        Ok(())
    }

    /// Spawns a supervised background task `Threader` (`ThreadKind::BackgroundTask`).
    /// Shares the same panic isolation, status snapshots, cancellation signal, and bounded reaping.
    pub fn spawn_task<F>(
        &mut self,
        id: impl Into<String>,
        thread_name: impl Into<String>,
        task: F,
    ) -> Result<(), String>
    where
        F: FnOnce(TaskContext) + Send + 'static,
    {
        let id = id.into();
        let thread_name = thread_name.into();
        let restart_count = self.prepare_slot(&id)?;

        let cancel_flag = Arc::new(AtomicBool::new(false));
        let cancel_epoch = Arc::new(AtomicU64::new(0));
        let pending_approvals = new_pending_approvals();
        let pending_ops = Arc::new(AtomicUsize::new(0));
        let exited = Arc::new(AtomicBool::new(false));
        let stats = Arc::new(Mutex::new(ThreadStats::new(
            now_millis(),
            ThreadState::Running {
                op_id: "task".to_string(),
                step: 0,
            },
        )));

        let ctx = TaskContext {
            id: id.clone(),
            cancel_flag: Arc::clone(&cancel_flag),
            stats: Arc::clone(&stats),
            forwarder: self.event_forwarder.clone(),
        };

        let worker_id = id.clone();
        let worker_stats = Arc::clone(&stats);
        let worker_forwarder = self.event_forwarder.clone();
        let worker_exited = Arc::clone(&exited);

        let worker = thread::Builder::new()
            .name(thread_name.clone())
            .spawn(move || {
                struct ExitGuard(Arc<AtomicBool>);
                impl Drop for ExitGuard {
                    fn drop(&mut self) {
                        self.0.store(true, Ordering::SeqCst);
                    }
                }
                let _exit_guard = ExitGuard(worker_exited);
                let outcome = catch_unwind(AssertUnwindSafe(|| task(ctx)));
                finalize_worker_outcome(
                    worker_id,
                    outcome,
                    &worker_stats,
                    &new_pending_approvals(),
                    &worker_forwarder,
                );
            })
            .map_err(|e| format!("failed to spawn task [{id}]: {e}"))?;

        self.threads.insert(
            id.clone(),
            Threader {
                id,
                name: thread_name,
                kind: ThreadKind::BackgroundTask,
                op_tx: None,
                pending_approvals,
                cancel_flag,
                cancel_epoch,
                pending_ops,
                exited,
                stats,
                restart_count,
                worker: Some(worker),
            },
        );
        Ok(())
    }

    fn prepare_slot(&mut self, id: &str) -> Result<u32, String> {
        self.reap_finished_draining();
        if self.wait_if_draining(id, self.config.stop_wait_timeout) {
            return Err(format!("previous worker for [{id}] is still shutting down"));
        }
        if let Some(existing) = self.threads.get(id) {
            if existing.is_alive() {
                return Err(format!("threader [{id}] is already active"));
            }
            let next = existing.restart_count + 1;
            self.threads.remove(id);
            return Ok(next);
        }
        Ok(0)
    }

    fn reap_finished_draining(&mut self) {
        self.draining.retain(|_, done| !done.load(Ordering::SeqCst));
    }

    /// Returns `true` if a previous worker for `id` is still running after waiting up to `timeout`.
    pub fn wait_if_draining(&mut self, id: &str, timeout: Duration) -> bool {
        self.reap_finished_draining();
        let Some(done) = self.draining.get(id).cloned() else {
            return false;
        };
        let deadline = Instant::now() + timeout;
        while !done.load(Ordering::SeqCst) && Instant::now() < deadline {
            thread::sleep(Duration::from_millis(2));
        }
        if done.load(Ordering::SeqCst) {
            self.draining.remove(id);
            false
        } else {
            true
        }
    }

    pub fn send_op(&self, id: &str, op: Op) -> Result<(), String> {
        let threader = self
            .threads
            .get(id)
            .ok_or_else(|| format!("threader [{id}] not found"))?;
        threader.send_op(op)
    }

    pub fn pending_approvals(&self, id: &str) -> Option<PendingApprovals> {
        self.threads
            .get(id)
            .map(|t| Arc::clone(&t.pending_approvals))
    }

    pub fn interrupt(&self, id: &str) -> Result<(), String> {
        let threader = self
            .threads
            .get(id)
            .ok_or_else(|| format!("threader [{id}] not found"))?;
        threader.interrupt();
        Ok(())
    }

    pub fn stop_thread(&mut self, id: &str) -> Result<(), String> {
        let timeout = self.config.stop_wait_timeout;
        let threader = self
            .threads
            .get_mut(id)
            .ok_or_else(|| format!("threader [{id}] not found"))?;
        let exited = Arc::clone(&threader.exited);
        threader.request_stop();
        if let Some(handle) = threader.worker.take()
            && !Self::join_bounded_or_reap(handle, timeout, self.reaper_tx.as_ref())
        {
            self.draining.insert(id.to_string(), exited);
        }
        Ok(())
    }

    pub fn remove_thread(&mut self, id: &str) -> bool {
        let Some(mut threader) = self.threads.remove(id) else {
            return false;
        };
        let exited = Arc::clone(&threader.exited);
        threader.request_stop();
        if let Some(handle) = threader.worker.take()
            && !Self::join_bounded_or_reap(
                handle,
                self.config.stop_wait_timeout,
                self.reaper_tx.as_ref(),
            )
        {
            self.draining.insert(id.to_string(), exited);
        }
        true
    }

    /// Evicts unlocked idle `Session` threads whose `last_activity_ms` exceeds `idle_ttl`.
    pub fn evict_idle<F>(&mut self, idle_ttl: Duration, is_locked: F) -> Vec<String>
    where
        F: Fn(&str) -> bool,
    {
        let now = now_millis();
        let ttl_ms = idle_ttl.as_millis() as u64;
        let victims: Vec<String> = self
            .threads
            .iter()
            .filter_map(|(id, t)| {
                let snap = t.snapshot();
                if snap.kind == ThreadKind::Session
                    && snap.state == ThreadState::Idle
                    && snap.pending_ops == 0
                    && !is_locked(id)
                    && now.saturating_sub(snap.last_activity_ms) >= ttl_ms
                {
                    Some(id.clone())
                } else {
                    None
                }
            })
            .collect();

        for id in &victims {
            self.remove_thread(id);
        }
        victims
    }

    /// Enforces `max_active_threads` using LRU order over unlocked idle `Session` threads.
    pub fn evict_lru_until<F>(
        &mut self,
        max_active: usize,
        protected_id: Option<&str>,
        is_locked: F,
    ) -> Vec<String>
    where
        F: Fn(&str) -> bool,
    {
        let mut evicted = Vec::new();
        loop {
            let active_count = self.threads.values().filter(|t| t.is_alive()).count();
            if active_count <= max_active {
                break;
            }
            let oldest = self
                .threads
                .iter()
                .filter_map(|(id, t)| {
                    if protected_id == Some(id.as_str()) || is_locked(id) {
                        return None;
                    }
                    let snap = t.snapshot();
                    if snap.kind == ThreadKind::Session
                        && snap.state == ThreadState::Idle
                        && snap.pending_ops == 0
                    {
                        Some((snap.last_activity_ms, id.clone()))
                    } else {
                        None
                    }
                })
                .min_by_key(|(ts, _)| *ts)
                .map(|(_, id)| id);

            let Some(victim) = oldest else {
                break;
            };
            self.remove_thread(&victim);
            evicted.push(victim);
        }
        evicted
    }

    pub fn is_alive(&self, id: &str) -> bool {
        self.threads.get(id).is_some_and(Threader::is_alive)
    }

    pub fn can_auto_restart(&self, id: &str) -> bool {
        match self.threads.get(id) {
            None => true,
            Some(t) => {
                let snap = t.snapshot();
                !snap.alive && snap.restart_count < self.config.max_restarts
            }
        }
    }

    pub fn snapshot(&self, id: &str) -> Option<ThreadSnapshot> {
        self.threads.get(id).map(Threader::snapshot)
    }

    pub fn list_threads(&self) -> Vec<ThreadSnapshot> {
        self.threads.values().map(Threader::snapshot).collect()
    }

    pub fn shutdown_all(&mut self) {
        let mut drained = std::mem::take(&mut self.threads);
        for threader in drained.values_mut() {
            threader.request_stop();
        }
        let deadline = Instant::now() + self.config.shutdown_wait_timeout;
        let mut hung = Vec::new();
        for threader in drained.values_mut() {
            let Some(handle) = threader.worker.take() else {
                continue;
            };
            while !handle.is_finished() && Instant::now() < deadline {
                thread::sleep(Duration::from_millis(2));
            }
            if handle.is_finished() {
                let _ = handle.join();
            } else {
                hung.push(handle);
            }
        }
        // Any still-blocked HTTP sockets are detached to OS cleanup instead of freezing teardown.
        drop(hung);
        self.reaper_tx.take();
        if let Some(reaper) = self.reaper_handle.take() {
            let reaper_deadline = Instant::now() + Duration::from_millis(50);
            while !reaper.is_finished() && Instant::now() < reaper_deadline {
                thread::sleep(Duration::from_millis(2));
            }
            if reaper.is_finished() {
                let _ = reaper.join();
            }
        }
    }

    fn join_bounded_or_reap(
        handle: JoinHandle<()>,
        timeout: Duration,
        reaper_tx: Option<&Sender<JoinHandle<()>>>,
    ) -> bool {
        let deadline = Instant::now() + timeout;
        while !handle.is_finished() && Instant::now() < deadline {
            thread::sleep(Duration::from_millis(2));
        }
        if handle.is_finished() {
            let _ = handle.join();
            true
        } else {
            if let Some(tx) = reaper_tx {
                let _ = tx.send(handle);
            }
            false
        }
    }
}

impl Drop for ThreadManager {
    fn drop(&mut self) {
        self.shutdown_all();
    }
}

#[allow(clippy::too_many_arguments)]
fn run_supervised_session_worker<M: Model>(
    id: String,
    mut session: AgentSession<M>,
    op_rx: Receiver<QueuedOp>,
    mut sink: ThreaderEventSink,
    stats: Arc<Mutex<ThreadStats>>,
    pending_ops: Arc<AtomicUsize>,
    pending_approvals: PendingApprovals,
    forwarder: Sender<(String, Event)>,
    cancel_flag: Arc<AtomicBool>,
    cancel_epoch: Arc<AtomicU64>,
    turn_limiter: Option<Arc<ConcurrencyLimiter>>,
) {
    let outcome = catch_unwind(AssertUnwindSafe(|| {
        session.start(&mut sink);
        while let Ok(queued) = op_rx.recv() {
            let is_shutdown = matches!(queued.op, Op::Shutdown { .. });
            if !is_shutdown && queued.enqueued_epoch < cancel_epoch.load(Ordering::SeqCst) {
                sink.emit(Event::Error {
                    op_id: Some(queued.op.id().to_string()),
                    code: ErrorCode::Interrupted,
                    message: "queued operation cancelled by interrupt".to_string(),
                });
                if queued.counted {
                    pending_ops.fetch_sub(1, Ordering::SeqCst);
                }
                continue;
            }

            if !is_shutdown && cancel_epoch.load(Ordering::SeqCst) == queued.enqueued_epoch {
                cancel_flag.store(false, Ordering::SeqCst);
                if cancel_epoch.load(Ordering::SeqCst) != queued.enqueued_epoch {
                    cancel_flag.store(true, Ordering::SeqCst);
                }
            }

            let mut _permit = None;
            if matches!(queued.op, Op::Prompt { .. })
                && let Some(limiter) = &turn_limiter
            {
                let Some(permit) = limiter.acquire(&cancel_flag) else {
                    if let Op::Prompt { id: op_id, .. } = queued.op {
                        sink.emit(Event::Error {
                            op_id: Some(op_id),
                            code: ErrorCode::Interrupted,
                            message: "turn cancelled while waiting for concurrency slot"
                                .to_string(),
                        });
                    }
                    if queued.counted {
                        pending_ops.fetch_sub(1, Ordering::SeqCst);
                    }
                    continue;
                };
                _permit = Some(permit);
            }

            let status = session.handle(queued.op, &mut sink);
            if queued.counted {
                pending_ops.fetch_sub(1, Ordering::SeqCst);
            }
            if status == SessionStatus::Shutdown {
                break;
            }
        }
    }));

    finalize_worker_outcome(id, outcome, &stats, &pending_approvals, &forwarder);
}

fn finalize_worker_outcome(
    id: String,
    outcome: std::thread::Result<()>,
    stats: &Arc<Mutex<ThreadStats>>,
    pending_approvals: &PendingApprovals,
    forwarder: &Sender<(String, Event)>,
) {
    match outcome {
        Ok(()) => {
            if let Ok(mut guard) = stats.lock() {
                guard.state = ThreadState::Stopped;
                guard.last_activity_ms = now_millis();
            }
        }
        Err(payload) => {
            let msg = panic_payload_to_string(payload);
            deny_all_pending(pending_approvals);
            if let Ok(mut guard) = stats.lock() {
                guard.state = ThreadState::Panicked {
                    message: msg.clone(),
                };
                guard.last_activity_ms = now_millis();
            }
            let _ = forwarder.send((
                id,
                Event::Error {
                    op_id: None,
                    code: ErrorCode::ModelFailure,
                    message: format!("worker thread panicked: {msg}"),
                },
            ));
        }
    }
}

fn panic_payload_to_string(payload: Box<dyn Any + Send>) -> String {
    if let Some(s) = payload.downcast_ref::<&str>() {
        (*s).to_string()
    } else if let Some(s) = payload.downcast_ref::<String>() {
        s.clone()
    } else {
        "unknown panic payload".to_string()
    }
}
