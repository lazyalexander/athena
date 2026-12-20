use std::any::Any;
use std::collections::BTreeMap;
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::mpsc::{self, Receiver, Sender};
use std::sync::{Arc, Mutex};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use crate::history::now_millis;
use crate::model::Model;
use crate::protocol::{
    AgentSession, ErrorCode, Event, EventSink, Op, PendingApprovals, SessionStatus,
    deny_all_pending,
};

/// Live execution state of a managed `Threader`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ThreadState {
    Starting,
    Idle,
    Running { op_id: String, step: usize },
    WaitingApproval { op_id: String, approval_id: String },
    Stopping,
    Stopped,
    Panicked { message: String },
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

/// Introspection snapshot of a single managed `Threader`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ThreadSnapshot {
    pub id: String,
    pub name: String,
    pub state: ThreadState,
    pub completed_turns: u64,
    pub pending_ops: usize,
    pub started_at_ms: u64,
    pub last_activity_ms: u64,
    pub restart_count: u32,
}

#[derive(Debug, Clone)]
struct ThreadStats {
    state: ThreadState,
    completed_turns: u64,
    started_at_ms: u64,
    last_activity_ms: u64,
}

impl ThreadStats {
    fn new(now: u64) -> Self {
        Self {
            state: ThreadState::Starting,
            completed_turns: 0,
            started_at_ms: now,
            last_activity_ms: now,
        }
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
                    s.state = ThreadState::Running {
                        op_id: op_id.clone(),
                        step: 0,
                    };
                });
            }
            Event::StepStarted { op_id, step } => {
                self.update_stats(|s| {
                    s.state = ThreadState::Running {
                        op_id: op_id.clone(),
                        step: *step,
                    };
                });
            }
            Event::ApprovalRequired {
                op_id, approval_id, ..
            } => {
                self.update_stats(|s| {
                    s.state = ThreadState::WaitingApproval {
                        op_id: op_id.clone(),
                        approval_id: approval_id.clone(),
                    };
                });
            }
            Event::ApprovalResolved { op_id, .. } => {
                self.update_stats(|s| {
                    if let ThreadState::WaitingApproval { .. } = &s.state {
                        s.state = ThreadState::Running {
                            op_id: op_id.clone(),
                            step: 0,
                        };
                    }
                });
            }
            Event::TurnCompleted { .. } => {
                self.update_stats(|s| {
                    s.completed_turns += 1;
                    if !matches!(s.state, ThreadState::Stopping) {
                        s.state = ThreadState::Idle;
                    }
                });
            }
            Event::Error { .. } => {
                self.update_stats(|s| {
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

/// Handle to one supervised worker thread (`Threader`).
pub struct Threader {
    id: String,
    name: String,
    op_tx: Sender<Op>,
    pending_approvals: PendingApprovals,
    cancel_flag: Arc<AtomicBool>,
    pending_ops: Arc<AtomicUsize>,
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

    pub fn send_op(&self, op: Op) -> Result<(), String> {
        self.pending_ops.fetch_add(1, Ordering::SeqCst);
        if self.op_tx.send(op).is_err() {
            self.pending_ops.fetch_sub(1, Ordering::SeqCst);
            return Err(format!("threader [{}] channel closed", self.id));
        }
        Ok(())
    }

    pub fn interrupt(&self) {
        self.cancel_flag.store(true, Ordering::SeqCst);
        deny_all_pending(&self.pending_approvals);
    }

    pub fn is_alive(&self) -> bool {
        self.worker.as_ref().is_some_and(|h| !h.is_finished())
    }

    pub fn snapshot(&self) -> ThreadSnapshot {
        let stats = self
            .stats
            .lock()
            .map(|g| g.clone())
            .unwrap_or_else(|_| ThreadStats::new(0));
        ThreadSnapshot {
            id: self.id.clone(),
            name: self.name.clone(),
            state: stats.state,
            completed_turns: stats.completed_turns,
            pending_ops: self.pending_ops.load(Ordering::SeqCst),
            started_at_ms: stats.started_at_ms,
            last_activity_ms: stats.last_activity_ms,
            restart_count: self.restart_count,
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
        let _ = self.op_tx.send(Op::Shutdown {
            id: "thread_stop".to_string(),
        });
    }
}

/// Coordinates the lifecycle, event forwarding, panic isolation, interruption, and teardown
/// of `Threader` worker threads without detached/untracked background forwarder threads.
pub struct ThreadManager {
    threads: BTreeMap<String, Threader>,
    event_forwarder: Sender<(String, Event)>,
    reaper_tx: Option<Sender<JoinHandle<()>>>,
    reaper_handle: Option<JoinHandle<()>>,
}

impl ThreadManager {
    pub fn new(event_forwarder: Sender<(String, Event)>) -> Self {
        let (reaper_tx, reaper_rx): (Sender<JoinHandle<()>>, Receiver<JoinHandle<()>>) =
            mpsc::channel();
        let reaper_handle = thread::Builder::new()
            .name("athena-thread-reaper".to_string())
            .spawn(move || {
                while let Ok(handle) = reaper_rx.recv() {
                    let _ = handle.join();
                }
            })
            .ok();

        Self {
            threads: BTreeMap::new(),
            event_forwarder,
            reaper_tx: Some(reaper_tx),
            reaper_handle,
        }
    }

    /// Spawns a supervised `Threader` running `session` directly (1 thread per session, no extra forwarder thread).
    /// Replaces any previously stopped or panicked `Threader` under `id`, incrementing `restart_count`.
    pub fn spawn_session_worker<M: Model + Send + 'static>(
        &mut self,
        id: impl Into<String>,
        thread_name: impl Into<String>,
        session: AgentSession<M>,
    ) -> Result<(), String> {
        let id = id.into();
        let thread_name = thread_name.into();
        let mut restart_count = 0u32;

        if let Some(existing) = self.threads.get(&id) {
            if existing.is_alive() {
                return Err(format!("threader [{id}] is already active"));
            }
            restart_count = existing.restart_count + 1;
            self.threads.remove(&id);
        }

        let cancel_flag = Arc::new(AtomicBool::new(false));
        let session = session.with_cancel_signal(Arc::clone(&cancel_flag));
        let pending_approvals = session.pending_approvals();
        let pending_ops = Arc::new(AtomicUsize::new(0));
        let stats = Arc::new(Mutex::new(ThreadStats::new(now_millis())));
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

        let worker = thread::Builder::new()
            .name(thread_name.clone())
            .spawn(move || {
                run_supervised_worker(
                    worker_id,
                    session,
                    op_rx,
                    sink,
                    worker_stats,
                    worker_pending,
                    worker_approvals,
                    worker_forwarder,
                );
            })
            .map_err(|e| format!("failed to spawn threader [{id}]: {e}"))?;

        self.threads.insert(
            id.clone(),
            Threader {
                id,
                name: thread_name,
                op_tx,
                pending_approvals,
                cancel_flag,
                pending_ops,
                stats,
                restart_count,
                worker: Some(worker),
            },
        );
        Ok(())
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
        let threader = self
            .threads
            .get_mut(id)
            .ok_or_else(|| format!("threader [{id}] not found"))?;
        threader.request_stop();
        if let Some(handle) = threader.worker.take() {
            Self::join_bounded_or_reap(handle, self.reaper_tx.as_ref());
        }
        Ok(())
    }

    pub fn remove_thread(&mut self, id: &str) -> bool {
        let Some(mut threader) = self.threads.remove(id) else {
            return false;
        };
        threader.request_stop();
        if let Some(handle) = threader.worker.take() {
            Self::join_bounded_or_reap(handle, self.reaper_tx.as_ref());
        }
        true
    }

    pub fn is_alive(&self, id: &str) -> bool {
        self.threads.get(id).is_some_and(Threader::is_alive)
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
        for threader in drained.values_mut() {
            if let Some(handle) = threader.worker.take() {
                let _ = handle.join();
            }
        }
        self.reaper_tx.take();
        if let Some(reaper) = self.reaper_handle.take() {
            let _ = reaper.join();
        }
    }

    fn join_bounded_or_reap(handle: JoinHandle<()>, reaper_tx: Option<&Sender<JoinHandle<()>>>) {
        let deadline = Instant::now() + Duration::from_millis(50);
        while !handle.is_finished() && Instant::now() < deadline {
            thread::sleep(Duration::from_millis(2));
        }
        if handle.is_finished() {
            let _ = handle.join();
        } else if let Some(tx) = reaper_tx {
            let _ = tx.send(handle);
        }
    }
}

impl Drop for ThreadManager {
    fn drop(&mut self) {
        self.shutdown_all();
    }
}

#[allow(clippy::too_many_arguments)]
fn run_supervised_worker<M: Model>(
    id: String,
    mut session: AgentSession<M>,
    op_rx: Receiver<Op>,
    mut sink: ThreaderEventSink,
    stats: Arc<Mutex<ThreadStats>>,
    pending_ops: Arc<AtomicUsize>,
    pending_approvals: PendingApprovals,
    forwarder: Sender<(String, Event)>,
) {
    let outcome = catch_unwind(AssertUnwindSafe(|| {
        session.start(&mut sink);
        while let Ok(op) = op_rx.recv() {
            let status = session.handle(op, &mut sink);
            pending_ops.fetch_sub(1, Ordering::SeqCst);
            if status == SessionStatus::Shutdown {
                break;
            }
        }
    }));

    match outcome {
        Ok(()) => {
            if let Ok(mut guard) = stats.lock() {
                guard.state = ThreadState::Stopped;
                guard.last_activity_ms = now_millis();
            }
        }
        Err(payload) => {
            let msg = panic_payload_to_string(payload);
            deny_all_pending(&pending_approvals);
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
