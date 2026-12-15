//! Opt-in resource lifecycle tracing for Phase 28.
//!
//! Records a bounded ring of process and file-descriptor events so abandoned
//! handles, stale operations and shutdown cleanup can be inspected without
//! enabling process-wide heap profiling. Tracing is disabled by default and
//! uses atomics plus a mutex-protected ring; the disabled fast path is a
//! single atomic load.

use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Mutex, OnceLock};
use std::time::{SystemTime, UNIX_EPOCH};

const TRACE_CAPACITY: usize = 256;

/// Kind of resource lifecycle event.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ResourceEventKind {
    ProcessSpawn,
    ProcessWait,
    ProcessKill,
    ProcessRelease,
    ProcessStale,
    FdOpen,
    FdClose,
    FdStale,
    FdOverflow,
    SocketOpen,
    SocketClose,
    TaskSpawn,
    TaskJoin,
    LockAcquire,
    LockRelease,
    ChannelOpen,
    ChannelClose,
    HandleOverflow,
    ShutdownCleanup,
}

impl ResourceEventKind {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::ProcessSpawn => "process.spawn",
            Self::ProcessWait => "process.wait",
            Self::ProcessKill => "process.kill",
            Self::ProcessRelease => "process.release",
            Self::ProcessStale => "process.stale",
            Self::FdOpen => "fd.open",
            Self::FdClose => "fd.close",
            Self::FdStale => "fd.stale",
            Self::FdOverflow => "fd.overflow",
            Self::SocketOpen => "socket.open",
            Self::SocketClose => "socket.close",
            Self::TaskSpawn => "task.spawn",
            Self::TaskJoin => "task.join",
            Self::LockAcquire => "lock.acquire",
            Self::LockRelease => "lock.release",
            Self::ChannelOpen => "channel.open",
            Self::ChannelClose => "channel.close",
            Self::HandleOverflow => "handle.overflow",
            Self::ShutdownCleanup => "shutdown.cleanup",
        }
    }
}

/// One recorded lifecycle event.
#[derive(Debug, Clone)]
pub struct ResourceEvent {
    pub kind: ResourceEventKind,
    pub id: u64,
    pub detail: String,
    pub nanos_since_epoch: u64,
}

/// Snapshot of counters and recent events.
#[derive(Debug, Clone, Default)]
pub struct ResourceTraceReport {
    pub enabled: bool,
    pub process_spawns: u64,
    pub process_waits: u64,
    pub process_kills: u64,
    pub process_releases: u64,
    pub process_stale: u64,
    pub fd_opens: u64,
    pub fd_closes: u64,
    pub fd_stale: u64,
    pub fd_overflows: u64,
    pub socket_opens: u64,
    pub socket_closes: u64,
    pub task_spawns: u64,
    pub task_joins: u64,
    pub lock_acquires: u64,
    pub lock_releases: u64,
    pub channel_opens: u64,
    pub channel_closes: u64,
    pub handle_overflows: u64,
    pub shutdown_cleanups: u64,
    pub active_process_handles: u64,
    pub active_fds: u64,
    pub active_sockets: u64,
    pub active_tasks: u64,
    pub active_locks: u64,
    pub active_channels: u64,
    pub events: Vec<ResourceEvent>,
    pub dropped_events: u64,
}

impl ResourceTraceReport {
    pub fn format(&self) -> String {
        let mut out = String::from("Resource Trace Report:\n");
        out.push_str(&format!("  enabled: {}\n", self.enabled));
        out.push_str(&format!(
            "  processes: spawn={}, wait={}, kill={}, release={}, stale={}\n",
            self.process_spawns,
            self.process_waits,
            self.process_kills,
            self.process_releases,
            self.process_stale
        ));
        out.push_str(&format!(
            "  fds: open={}, close={}, stale={}, overflow={}\n",
            self.fd_opens, self.fd_closes, self.fd_stale, self.fd_overflows
        ));
        out.push_str(&format!(
            "  sockets: open={}, close={}\n",
            self.socket_opens, self.socket_closes
        ));
        out.push_str(&format!(
            "  tasks: spawn={}, join={}\n",
            self.task_spawns, self.task_joins
        ));
        out.push_str(&format!(
            "  locks: acquire={}, release={}\n",
            self.lock_acquires, self.lock_releases
        ));
        out.push_str(&format!(
            "  channels: open={}, close={}\n",
            self.channel_opens, self.channel_closes
        ));
        out.push_str(&format!(
            "  active: processes={}, fds={}, sockets={}, tasks={}, locks={}, channels={}\n",
            self.active_process_handles,
            self.active_fds,
            self.active_sockets,
            self.active_tasks,
            self.active_locks,
            self.active_channels
        ));
        out.push_str(&format!(
            "  handle overflows: {}, shutdown cleanups: {}, dropped events: {}\n",
            self.handle_overflows, self.shutdown_cleanups, self.dropped_events
        ));
        if !self.events.is_empty() {
            out.push_str("  recent events (oldest→newest):\n");
            for event in &self.events {
                out.push_str(&format!(
                    "    - {} id={} {}\n",
                    event.kind.as_str(),
                    event.id,
                    event.detail
                ));
            }
        }
        out
    }
}

struct TraceState {
    events: Vec<ResourceEvent>,
    next: usize,
    len: usize,
    dropped: u64,
}

impl TraceState {
    fn new() -> Self {
        Self {
            events: Vec::with_capacity(TRACE_CAPACITY),
            next: 0,
            len: 0,
            dropped: 0,
        }
    }

    fn push(&mut self, event: ResourceEvent) {
        if self.events.len() < TRACE_CAPACITY {
            self.events.push(event);
            self.len = self.events.len();
            self.next = self.len % TRACE_CAPACITY;
            return;
        }
        self.events[self.next] = event;
        self.next = (self.next + 1) % TRACE_CAPACITY;
        self.len = TRACE_CAPACITY;
        self.dropped = self.dropped.saturating_add(1);
    }

    fn snapshot(&self) -> (Vec<ResourceEvent>, u64) {
        if self.len == 0 {
            return (Vec::new(), self.dropped);
        }
        let mut ordered = Vec::with_capacity(self.len);
        if self.events.len() < TRACE_CAPACITY {
            ordered.extend(self.events.iter().cloned());
        } else {
            let start = self.next;
            for i in 0..TRACE_CAPACITY {
                ordered.push(self.events[(start + i) % TRACE_CAPACITY].clone());
            }
        }
        (ordered, self.dropped)
    }
}

static TRACE_ENABLED: AtomicBool = AtomicBool::new(false);
static PROCESS_SPAWNS: AtomicU64 = AtomicU64::new(0);
static PROCESS_WAITS: AtomicU64 = AtomicU64::new(0);
static PROCESS_KILLS: AtomicU64 = AtomicU64::new(0);
static PROCESS_RELEASES: AtomicU64 = AtomicU64::new(0);
static PROCESS_STALE: AtomicU64 = AtomicU64::new(0);
static FD_OPENS: AtomicU64 = AtomicU64::new(0);
static FD_CLOSES: AtomicU64 = AtomicU64::new(0);
static FD_STALE: AtomicU64 = AtomicU64::new(0);
static FD_OVERFLOWS: AtomicU64 = AtomicU64::new(0);
static SOCKET_OPENS: AtomicU64 = AtomicU64::new(0);
static SOCKET_CLOSES: AtomicU64 = AtomicU64::new(0);
static TASK_SPAWNS: AtomicU64 = AtomicU64::new(0);
static TASK_JOINS: AtomicU64 = AtomicU64::new(0);
static LOCK_ACQUIRES: AtomicU64 = AtomicU64::new(0);
static LOCK_RELEASES: AtomicU64 = AtomicU64::new(0);
static CHANNEL_OPENS: AtomicU64 = AtomicU64::new(0);
static CHANNEL_CLOSES: AtomicU64 = AtomicU64::new(0);
static HANDLE_OVERFLOWS: AtomicU64 = AtomicU64::new(0);
static SHUTDOWN_CLEANUPS: AtomicU64 = AtomicU64::new(0);
static ACTIVE_PROCESSES: AtomicU64 = AtomicU64::new(0);
static ACTIVE_FDS: AtomicU64 = AtomicU64::new(0);
static ACTIVE_SOCKETS: AtomicU64 = AtomicU64::new(0);
static ACTIVE_TASKS: AtomicU64 = AtomicU64::new(0);
static ACTIVE_LOCKS: AtomicU64 = AtomicU64::new(0);
static ACTIVE_CHANNELS: AtomicU64 = AtomicU64::new(0);

fn ring() -> &'static Mutex<TraceState> {
    static RING: OnceLock<Mutex<TraceState>> = OnceLock::new();
    RING.get_or_init(|| Mutex::new(TraceState::new()))
}

fn now_nanos() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_nanos() as u64)
        .unwrap_or(0)
}

/// Enable or disable resource lifecycle tracing.
pub fn set_resource_tracing_enabled(enabled: bool) {
    TRACE_ENABLED.store(enabled, Ordering::Relaxed);
}

/// Whether resource lifecycle tracing is enabled.
pub fn resource_tracing_enabled() -> bool {
    TRACE_ENABLED.load(Ordering::Relaxed)
}

/// Clear counters and the event ring.
pub fn reset_resource_trace() {
    PROCESS_SPAWNS.store(0, Ordering::Relaxed);
    PROCESS_WAITS.store(0, Ordering::Relaxed);
    PROCESS_KILLS.store(0, Ordering::Relaxed);
    PROCESS_RELEASES.store(0, Ordering::Relaxed);
    PROCESS_STALE.store(0, Ordering::Relaxed);
    FD_OPENS.store(0, Ordering::Relaxed);
    FD_CLOSES.store(0, Ordering::Relaxed);
    FD_STALE.store(0, Ordering::Relaxed);
    FD_OVERFLOWS.store(0, Ordering::Relaxed);
    SOCKET_OPENS.store(0, Ordering::Relaxed);
    SOCKET_CLOSES.store(0, Ordering::Relaxed);
    TASK_SPAWNS.store(0, Ordering::Relaxed);
    TASK_JOINS.store(0, Ordering::Relaxed);
    LOCK_ACQUIRES.store(0, Ordering::Relaxed);
    LOCK_RELEASES.store(0, Ordering::Relaxed);
    CHANNEL_OPENS.store(0, Ordering::Relaxed);
    CHANNEL_CLOSES.store(0, Ordering::Relaxed);
    HANDLE_OVERFLOWS.store(0, Ordering::Relaxed);
    SHUTDOWN_CLEANUPS.store(0, Ordering::Relaxed);
    ACTIVE_PROCESSES.store(0, Ordering::Relaxed);
    ACTIVE_FDS.store(0, Ordering::Relaxed);
    ACTIVE_SOCKETS.store(0, Ordering::Relaxed);
    ACTIVE_TASKS.store(0, Ordering::Relaxed);
    ACTIVE_LOCKS.store(0, Ordering::Relaxed);
    ACTIVE_CHANNELS.store(0, Ordering::Relaxed);
    if let Ok(mut state) = ring().lock() {
        *state = TraceState::new();
    }
}

fn bump(counter: &AtomicU64) {
    counter.fetch_add(1, Ordering::Relaxed);
}

fn record(kind: ResourceEventKind, id: u64, detail: impl Into<String>) {
    if !resource_tracing_enabled() {
        return;
    }
    let event = ResourceEvent {
        kind,
        id,
        detail: detail.into(),
        nanos_since_epoch: now_nanos(),
    };
    if let Ok(mut state) = ring().lock() {
        state.push(event);
    }
}

/// Record a successful high-level process spawn.
/// Callers must keep `ACTIVE_PROCESSES` in sync via `set_active_process_count`.
pub fn trace_process_spawn(handle: u64, pid: u64) {
    bump(&PROCESS_SPAWNS);
    record(
        ResourceEventKind::ProcessSpawn,
        handle,
        format!("pid={pid}"),
    );
}

/// Record a successful wait/reap that retires a handle.
pub fn trace_process_wait(handle: u64, code: i64) {
    bump(&PROCESS_WAITS);
    record(
        ResourceEventKind::ProcessWait,
        handle,
        format!("code={code}"),
    );
}

/// Record a kill signal delivery (handle may remain live until wait/release).
pub fn trace_process_kill(handle: u64, ok: bool) {
    bump(&PROCESS_KILLS);
    record(
        ResourceEventKind::ProcessKill,
        handle,
        if ok { "ok" } else { "missing" },
    );
}

/// Record explicit release/abandon of a managed process handle.
pub fn trace_process_release(handle: u64, had_entry: bool) {
    bump(&PROCESS_RELEASES);
    record(
        ResourceEventKind::ProcessRelease,
        handle,
        if had_entry {
            "released"
        } else {
            "already-gone"
        },
    );
}

/// Record a stale/invalid process handle operation.
pub fn trace_process_stale(handle: u64, op: &str) {
    bump(&PROCESS_STALE);
    record(ResourceEventKind::ProcessStale, handle, op);
}

/// Record a successful FD registration.
/// Callers must keep `ACTIVE_FDS` in sync via `set_active_fd_count`.
pub fn trace_fd_open(fd: i64) {
    bump(&FD_OPENS);
    record(ResourceEventKind::FdOpen, fd as u64, "open");
}

/// Record FD close/removal.
pub fn trace_fd_close(fd: i64, existed: bool) {
    if existed {
        bump(&FD_CLOSES);
        record(ResourceEventKind::FdClose, fd as u64, "closed");
    } else {
        bump(&FD_STALE);
        record(ResourceEventKind::FdStale, fd as u64, "missing");
    }
}

/// Record FD number-space exhaustion.
pub fn trace_fd_overflow() {
    bump(&FD_OVERFLOWS);
    record(ResourceEventKind::FdOverflow, 0, "fd allocator exhausted");
}

/// Record a language-level socket open (TCP/UDP).
pub fn trace_socket_open(id: u64, kind: &str) {
    bump(&SOCKET_OPENS);
    ACTIVE_SOCKETS.fetch_add(1, Ordering::Relaxed);
    record(ResourceEventKind::SocketOpen, id, kind);
}

/// Record a language-level socket close/drop.
pub fn trace_socket_close(id: u64, kind: &str) {
    bump(&SOCKET_CLOSES);
    let _ = ACTIVE_SOCKETS.try_update(Ordering::Relaxed, Ordering::Relaxed, |v| {
        Some(v.saturating_sub(1))
    });
    record(ResourceEventKind::SocketClose, id, kind);
}

/// Record a language/runtime task or OS thread spawn.
pub fn trace_task_spawn(id: u64, kind: &str) {
    bump(&TASK_SPAWNS);
    ACTIVE_TASKS.fetch_add(1, Ordering::Relaxed);
    record(ResourceEventKind::TaskSpawn, id, kind);
}

/// Record a task/thread join or completion.
pub fn trace_task_join(id: u64, kind: &str) {
    bump(&TASK_JOINS);
    let _ = ACTIVE_TASKS.try_update(Ordering::Relaxed, Ordering::Relaxed, |v| {
        Some(v.saturating_sub(1))
    });
    record(ResourceEventKind::TaskJoin, id, kind);
}

/// Record a mutex/rwlock acquire that created a held guard.
pub fn trace_lock_acquire(id: u64, kind: &str) {
    bump(&LOCK_ACQUIRES);
    ACTIVE_LOCKS.fetch_add(1, Ordering::Relaxed);
    record(ResourceEventKind::LockAcquire, id, kind);
}

/// Record a mutex/rwlock release (explicit unlock or guard drop).
pub fn trace_lock_release(id: u64, kind: &str) {
    bump(&LOCK_RELEASES);
    let _ = ACTIVE_LOCKS.try_update(Ordering::Relaxed, Ordering::Relaxed, |v| {
        Some(v.saturating_sub(1))
    });
    record(ResourceEventKind::LockRelease, id, kind);
}

/// Record channel / oneshot creation.
pub fn trace_channel_open(id: u64, kind: &str) {
    bump(&CHANNEL_OPENS);
    ACTIVE_CHANNELS.fetch_add(1, Ordering::Relaxed);
    record(ResourceEventKind::ChannelOpen, id, kind);
}

/// Record channel close (explicit close, last endpoint drop, or handle drop).
pub fn trace_channel_close(id: u64, kind: &str) {
    bump(&CHANNEL_CLOSES);
    let _ = ACTIVE_CHANNELS.try_update(Ordering::Relaxed, Ordering::Relaxed, |v| {
        Some(v.saturating_sub(1))
    });
    record(ResourceEventKind::ChannelClose, id, kind);
}

/// Record process/handle identifier exhaustion.
pub fn trace_handle_overflow(kind: &str) {
    bump(&HANDLE_OVERFLOWS);
    record(ResourceEventKind::HandleOverflow, 0, kind);
}

/// Record a shutdown pass that reaped remaining resources.
pub fn trace_shutdown_cleanup(processes: u64, fds: u64) {
    bump(&SHUTDOWN_CLEANUPS);
    ACTIVE_PROCESSES.store(0, Ordering::Relaxed);
    ACTIVE_FDS.store(0, Ordering::Relaxed);
    record(
        ResourceEventKind::ShutdownCleanup,
        processes,
        format!("processes={processes} fds={fds}"),
    );
}

/// Adjust active process counter when a table insertion/removal happens outside
/// the traced spawn/wait/release helpers (tests and transactional rollback).
pub fn set_active_process_count(count: u64) {
    ACTIVE_PROCESSES.store(count, Ordering::Relaxed);
}

/// Adjust active FD counter for table size synchronization.
pub fn set_active_fd_count(count: u64) {
    ACTIVE_FDS.store(count, Ordering::Relaxed);
}

/// Snapshot counters and recent events.
pub fn get_resource_trace_report() -> ResourceTraceReport {
    let (events, dropped) = ring()
        .lock()
        .map(|state| state.snapshot())
        .unwrap_or_default();
    ResourceTraceReport {
        enabled: resource_tracing_enabled(),
        process_spawns: PROCESS_SPAWNS.load(Ordering::Relaxed),
        process_waits: PROCESS_WAITS.load(Ordering::Relaxed),
        process_kills: PROCESS_KILLS.load(Ordering::Relaxed),
        process_releases: PROCESS_RELEASES.load(Ordering::Relaxed),
        process_stale: PROCESS_STALE.load(Ordering::Relaxed),
        fd_opens: FD_OPENS.load(Ordering::Relaxed),
        fd_closes: FD_CLOSES.load(Ordering::Relaxed),
        fd_stale: FD_STALE.load(Ordering::Relaxed),
        fd_overflows: FD_OVERFLOWS.load(Ordering::Relaxed),
        socket_opens: SOCKET_OPENS.load(Ordering::Relaxed),
        socket_closes: SOCKET_CLOSES.load(Ordering::Relaxed),
        task_spawns: TASK_SPAWNS.load(Ordering::Relaxed),
        task_joins: TASK_JOINS.load(Ordering::Relaxed),
        lock_acquires: LOCK_ACQUIRES.load(Ordering::Relaxed),
        lock_releases: LOCK_RELEASES.load(Ordering::Relaxed),
        channel_opens: CHANNEL_OPENS.load(Ordering::Relaxed),
        channel_closes: CHANNEL_CLOSES.load(Ordering::Relaxed),
        handle_overflows: HANDLE_OVERFLOWS.load(Ordering::Relaxed),
        shutdown_cleanups: SHUTDOWN_CLEANUPS.load(Ordering::Relaxed),
        active_process_handles: ACTIVE_PROCESSES.load(Ordering::Relaxed),
        active_fds: ACTIVE_FDS.load(Ordering::Relaxed),
        active_sockets: ACTIVE_SOCKETS.load(Ordering::Relaxed),
        active_tasks: ACTIVE_TASKS.load(Ordering::Relaxed),
        active_locks: ACTIVE_LOCKS.load(Ordering::Relaxed),
        active_channels: ACTIVE_CHANNELS.load(Ordering::Relaxed),
        events,
        dropped_events: dropped,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tracing_is_opt_in_and_records_ring_events() {
        reset_resource_trace();
        set_resource_tracing_enabled(false);
        trace_process_spawn(1, 10);
        assert_eq!(get_resource_trace_report().process_spawns, 1);
        assert!(get_resource_trace_report().events.is_empty());

        set_resource_tracing_enabled(true);
        reset_resource_trace();
        set_resource_tracing_enabled(true);
        set_active_process_count(1);
        set_active_fd_count(1);
        trace_process_spawn(7, 42);
        trace_fd_open(4);
        trace_channel_open(9, "bounded");
        set_active_process_count(0);
        set_active_fd_count(0);
        trace_process_release(7, true);
        trace_fd_close(4, true);
        trace_channel_close(9, "bounded");

        let report = get_resource_trace_report();
        assert!(report.enabled);
        assert_eq!(report.process_spawns, 1);
        assert_eq!(report.process_releases, 1);
        assert_eq!(report.fd_opens, 1);
        assert_eq!(report.fd_closes, 1);
        assert_eq!(report.channel_opens, 1);
        assert_eq!(report.channel_closes, 1);
        assert_eq!(report.active_process_handles, 0);
        assert_eq!(report.active_fds, 0);
        assert_eq!(report.active_channels, 0);
        assert_eq!(report.events.len(), 6);
        assert_eq!(report.events[0].kind, ResourceEventKind::ProcessSpawn);
        assert!(report.format().contains("process.spawn"));
        assert!(report.format().contains("channel.open"));

        set_resource_tracing_enabled(false);
        reset_resource_trace();
    }
}
