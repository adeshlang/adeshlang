//! Lock-free runtime diagnostics, counters, latency tracking, and optional tracing
//! for the Phase 20 AdeshLang native async runtime.
//!
//! Designed for zero-overhead release operation when tracing is disabled and safe
//! snapshot export for CLI reporting (`--async-stats`, `--async-trace`) and future
//! Desk Studio / ARO inspection.

use std::collections::VecDeque;
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Mutex, OnceLock};
use std::time::Instant;

/// Maximum number of trace events retained in the bounded ring buffer.
pub const MAX_TRACE_RING_EVENTS: usize = 4096;

/// Classification of an observable runtime trace event.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TraceEventKind {
    TaskSpawned,
    TaskScheduled,
    TaskPollStart,
    TaskPollPending,
    TaskPollReady,
    TaskWoken,
    TaskCancelled,
    TaskPanicked,
    TaskDropped,
    TimerRegistered,
    TimerFired,
    TimerCancelled,
    IoRegistered,
    IoReady,
    ExecutorStarted,
    ExecutorShutdown,
}

/// Structured trace record captured when async tracing is enabled.
/// Never stores task payload memory or user data.
#[derive(Debug, Clone)]
pub struct AsyncTraceEvent {
    pub seq: u64,
    pub elapsed_us: u64,
    pub task_id: u64,
    pub worker_id: usize,
    pub kind: TraceEventKind,
}

/// Point-in-time snapshot of all runtime observability counters.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct RuntimeMetricsSnapshot {
    pub spawned_tasks: u64,
    pub active_tasks: usize,
    pub pending_tasks: usize,
    pub completed_tasks: u64,
    pub failed_tasks: u64,
    pub cancelled_tasks: u64,
    pub worker_count: usize,
    pub queue_depth: usize,
    pub wakeup_count: u64,
    pub coalesced_wakeups: u64,
    pub poll_count: u64,
    pub steal_count: u64,
    pub active_timers: usize,
    pub fired_timers: u64,
    pub cancelled_timers: u64,
    pub io_ops: u64,
    pub blocking_tasks: u64,
    pub total_poll_time_ns: u64,
    pub total_schedule_latency_ns: u64,
    pub max_schedule_latency_ns: u64,
}

impl RuntimeMetricsSnapshot {
    /// Average poll execution duration in nanoseconds.
    pub fn avg_poll_ns(&self) -> u64 {
        self.total_poll_time_ns
            .checked_div(self.poll_count)
            .unwrap_or(0)
    }

    /// Average scheduling latency in nanoseconds.
    pub fn avg_schedule_latency_ns(&self) -> u64 {
        self.total_schedule_latency_ns
            .checked_div(self.poll_count)
            .unwrap_or(0)
    }

    /// Human-readable summary suitable for CLI `--async-stats` output.
    pub fn format_summary(&self) -> String {
        format!(
            "[adesh-async-stats] workers={} spawned={} active={} pending={} completed={} failed={} cancelled={} polls={} wakeups={} coalesced={} steals={} queue_depth={} timers_active={} timers_fired={} timers_cancelled={} io_ops={} blocking_tasks={} avg_poll_ns={} avg_sched_ns={} max_sched_ns={}",
            self.worker_count,
            self.spawned_tasks,
            self.active_tasks,
            self.pending_tasks,
            self.completed_tasks,
            self.failed_tasks,
            self.cancelled_tasks,
            self.poll_count,
            self.wakeup_count,
            self.coalesced_wakeups,
            self.steal_count,
            self.queue_depth,
            self.active_timers,
            self.fired_timers,
            self.cancelled_timers,
            self.io_ops,
            self.blocking_tasks,
            self.avg_poll_ns(),
            self.avg_schedule_latency_ns(),
            self.max_schedule_latency_ns,
        )
    }
}

/// Lock-free atomic metrics container shared across workers, timer reactor, and I/O reactor.
pub struct RuntimeMetrics {
    pub spawned_tasks: AtomicU64,
    pub active_tasks: AtomicUsize,
    pub pending_tasks: AtomicUsize,
    pub completed_tasks: AtomicU64,
    pub failed_tasks: AtomicU64,
    pub cancelled_tasks: AtomicU64,
    pub worker_count: AtomicUsize,
    pub queue_depth: AtomicUsize,
    pub wakeup_count: AtomicU64,
    pub coalesced_wakeups: AtomicU64,
    pub poll_count: AtomicU64,
    pub steal_count: AtomicU64,
    pub active_timers: AtomicUsize,
    pub fired_timers: AtomicU64,
    pub cancelled_timers: AtomicU64,
    pub io_ops: AtomicU64,
    pub blocking_tasks: AtomicU64,
    pub total_poll_time_ns: AtomicU64,
    pub total_schedule_latency_ns: AtomicU64,
    pub max_schedule_latency_ns: AtomicU64,
    tracing_enabled: AtomicBool,
    trace_seq: AtomicU64,
    origin: Instant,
    trace_ring: Mutex<VecDeque<AsyncTraceEvent>>,
}

impl RuntimeMetrics {
    pub fn new() -> Self {
        let trace_env = std::env::var("ADESH_ASYNC_TRACE")
            .map(|v| v == "1" || v.eq_ignore_ascii_case("true"))
            .unwrap_or(false);
        Self {
            spawned_tasks: AtomicU64::new(0),
            active_tasks: AtomicUsize::new(0),
            pending_tasks: AtomicUsize::new(0),
            completed_tasks: AtomicU64::new(0),
            failed_tasks: AtomicU64::new(0),
            cancelled_tasks: AtomicU64::new(0),
            worker_count: AtomicUsize::new(0),
            queue_depth: AtomicUsize::new(0),
            wakeup_count: AtomicU64::new(0),
            coalesced_wakeups: AtomicU64::new(0),
            poll_count: AtomicU64::new(0),
            steal_count: AtomicU64::new(0),
            active_timers: AtomicUsize::new(0),
            fired_timers: AtomicU64::new(0),
            cancelled_timers: AtomicU64::new(0),
            io_ops: AtomicU64::new(0),
            blocking_tasks: AtomicU64::new(0),
            total_poll_time_ns: AtomicU64::new(0),
            total_schedule_latency_ns: AtomicU64::new(0),
            max_schedule_latency_ns: AtomicU64::new(0),
            tracing_enabled: AtomicBool::new(trace_env),
            trace_seq: AtomicU64::new(1),
            origin: Instant::now(),
            trace_ring: Mutex::new(VecDeque::new()),
        }
    }

    pub fn set_tracing_enabled(&self, enabled: bool) {
        self.tracing_enabled.store(enabled, Ordering::Release);
    }

    #[inline]
    pub fn is_tracing_enabled(&self) -> bool {
        self.tracing_enabled.load(Ordering::Relaxed)
    }

    /// Record a scheduling latency sample in nanoseconds.
    #[inline]
    pub fn record_schedule_latency_ns(&self, latency_ns: u64) {
        self.total_schedule_latency_ns
            .fetch_add(latency_ns, Ordering::Relaxed);
        let mut prev = self.max_schedule_latency_ns.load(Ordering::Relaxed);
        while latency_ns > prev {
            match self.max_schedule_latency_ns.compare_exchange_weak(
                prev,
                latency_ns,
                Ordering::Relaxed,
                Ordering::Relaxed,
            ) {
                Ok(_) => break,
                Err(cur) => prev = cur,
            }
        }
    }

    /// Record a trace event if tracing is currently enabled.
    /// Zero allocation and zero locking on the hot path when disabled.
    #[inline]
    pub fn trace(&self, task_id: u64, worker_id: usize, kind: TraceEventKind) {
        if !self.is_tracing_enabled() {
            return;
        }
        self.trace_slow(task_id, worker_id, kind);
    }

    #[cold]
    fn trace_slow(&self, task_id: u64, worker_id: usize, kind: TraceEventKind) {
        let seq = self.trace_seq.fetch_add(1, Ordering::Relaxed);
        let elapsed_us = self.origin.elapsed().as_micros() as u64;
        if let Ok(mut ring) = self.trace_ring.lock() {
            if ring.len() >= MAX_TRACE_RING_EVENTS {
                ring.pop_front();
            }
            ring.push_back(AsyncTraceEvent {
                seq,
                elapsed_us,
                task_id,
                worker_id,
                kind,
            });
        }
    }

    /// Return a cloned copy of buffered trace events.
    pub fn trace_events(&self) -> Vec<AsyncTraceEvent> {
        self.trace_ring
            .lock()
            .map(|r| r.iter().cloned().collect())
            .unwrap_or_default()
    }

    /// Clear buffered trace events.
    pub fn clear_trace_events(&self) {
        if let Ok(mut r) = self.trace_ring.lock() {
            r.clear();
        }
    }

    /// Capture a consistent snapshot of all counters.
    pub fn snapshot(&self) -> RuntimeMetricsSnapshot {
        RuntimeMetricsSnapshot {
            spawned_tasks: self.spawned_tasks.load(Ordering::Relaxed),
            active_tasks: self.active_tasks.load(Ordering::Relaxed),
            pending_tasks: self.pending_tasks.load(Ordering::Relaxed),
            completed_tasks: self.completed_tasks.load(Ordering::Relaxed),
            failed_tasks: self.failed_tasks.load(Ordering::Relaxed),
            cancelled_tasks: self.cancelled_tasks.load(Ordering::Relaxed),
            worker_count: self.worker_count.load(Ordering::Relaxed),
            queue_depth: self.queue_depth.load(Ordering::Relaxed),
            wakeup_count: self.wakeup_count.load(Ordering::Relaxed),
            coalesced_wakeups: self.coalesced_wakeups.load(Ordering::Relaxed),
            poll_count: self.poll_count.load(Ordering::Relaxed),
            steal_count: self.steal_count.load(Ordering::Relaxed),
            active_timers: self.active_timers.load(Ordering::Relaxed),
            fired_timers: self.fired_timers.load(Ordering::Relaxed),
            cancelled_timers: self.cancelled_timers.load(Ordering::Relaxed),
            io_ops: self.io_ops.load(Ordering::Relaxed),
            blocking_tasks: self.blocking_tasks.load(Ordering::Relaxed),
            total_poll_time_ns: self.total_poll_time_ns.load(Ordering::Relaxed),
            total_schedule_latency_ns: self.total_schedule_latency_ns.load(Ordering::Relaxed),
            max_schedule_latency_ns: self.max_schedule_latency_ns.load(Ordering::Relaxed),
        }
    }
}

impl Default for RuntimeMetrics {
    fn default() -> Self {
        Self::new()
    }
}

/// Process-wide metrics singleton for the default global runtime (used by C-ABI and CLI diagnostics).
pub fn global_metrics() -> &'static RuntimeMetrics {
    static GLOBAL: OnceLock<RuntimeMetrics> = OnceLock::new();
    GLOBAL.get_or_init(RuntimeMetrics::new)
}
