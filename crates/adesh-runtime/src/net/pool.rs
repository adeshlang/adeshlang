//! Phase 21 HTTP Connection Pool.
//!
//! Features:
//! - Keep-alive reuse for both plaintext HTTP/1.1 and HTTPS (TLS) connections.
//! - Per-host idle limits, global idle limits, and total active connection limits.
//! - Idle expiration timeout and maximum connection lifetime enforcement.
//! - Pre-checkout health validation (`NetStream::is_alive`) to prevent stale reuse.
//! - Clean pool shutdown closing all idle connections and releasing metrics accurately.

use std::collections::{HashMap, VecDeque};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use crate::net::diagnostics::{NetTraceCategory, global_net_metrics};
use crate::net::error::{NetResult, NetworkError};
use crate::net::tls::NetStream;

/// Connection pool origin key.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct PoolKey {
    pub is_tls: bool,
    pub host: String,
    pub port: u16,
}

impl PoolKey {
    pub fn new(is_tls: bool, host: impl Into<String>, port: u16) -> Self {
        Self {
            is_tls,
            host: host.into().to_ascii_lowercase(),
            port,
        }
    }
}

/// Configuration limits for `ConnectionPool`.
#[derive(Debug, Clone)]
pub struct PoolConfig {
    pub max_idle_per_host: usize,
    pub max_idle_global: usize,
    pub max_active_connections: usize,
    pub idle_timeout: Duration,
    pub max_lifetime: Duration,
}

impl Default for PoolConfig {
    fn default() -> Self {
        Self {
            max_idle_per_host: 16,
            max_idle_global: 128,
            max_active_connections: 1024,
            idle_timeout: Duration::from_secs(90),
            max_lifetime: Duration::from_secs(600),
        }
    }
}

/// Point-in-time pool statistics.
#[derive(Debug, Clone, Default)]
pub struct PoolStats {
    pub idle_connections: usize,
    pub active_connections: usize,
    pub host_buckets: usize,
    pub closed: bool,
}

struct PooledEntry {
    stream: NetStream,
    created_at: Instant,
    last_used: Instant,
}

impl PooledEntry {
    fn is_valid(&self, now: Instant, cfg: &PoolConfig) -> bool {
        if now.saturating_duration_since(self.last_used) >= cfg.idle_timeout {
            return false;
        }
        if now.saturating_duration_since(self.created_at) >= cfg.max_lifetime {
            return false;
        }
        self.stream.is_alive()
    }
}

/// Checked-out stream carrying its creation timestamp so max-lifetime is preserved across reuses.
pub struct CheckedOutStream {
    pub stream: NetStream,
    pub created_at: Instant,
    pub reused: bool,
}

/// Thread-safe bounded HTTP/HTTPS connection pool.
pub struct ConnectionPool {
    config: PoolConfig,
    buckets: Mutex<HashMap<PoolKey, VecDeque<PooledEntry>>>,
    idle_count: AtomicUsize,
    active_count: AtomicUsize,
    closed: AtomicBool,
}

impl ConnectionPool {
    pub fn new(config: PoolConfig) -> Self {
        Self {
            config,
            buckets: Mutex::new(HashMap::new()),
            idle_count: AtomicUsize::new(0),
            active_count: AtomicUsize::new(0),
            closed: AtomicBool::new(false),
        }
    }

    pub fn config(&self) -> &PoolConfig {
        &self.config
    }

    /// Reserve an active connection slot before dialing or checking out.
    pub fn acquire_active_slot(&self) -> NetResult<()> {
        if self.closed.load(Ordering::Acquire) {
            return Err(NetworkError::cancelled("connection_pool_closed"));
        }
        loop {
            let cur = self.active_count.load(Ordering::Acquire);
            if cur >= self.config.max_active_connections {
                return Err(NetworkError::resource_limit(format!(
                    "connection pool active limit ({}) exceeded",
                    self.config.max_active_connections
                )));
            }
            if self
                .active_count
                .compare_exchange(cur, cur + 1, Ordering::AcqRel, Ordering::Acquire)
                .is_ok()
            {
                return Ok(());
            }
        }
    }

    /// Release an active connection slot when a stream is dropped or returned.
    pub fn release_active_slot(&self) {
        let prev = self.active_count.fetch_sub(1, Ordering::AcqRel);
        debug_assert!(prev > 0);
    }

    /// Try to check out a healthy idle connection for `key`.
    pub fn checkout(&self, key: &PoolKey) -> Option<CheckedOutStream> {
        if self.closed.load(Ordering::Acquire) {
            return None;
        }
        let now = Instant::now();
        let mut buckets = self.buckets.lock().ok()?;
        let queue = buckets.get_mut(key)?;
        while let Some(entry) = queue.pop_front() {
            self.dec_idle();
            if entry.is_valid(now, &self.config) {
                let metrics = global_net_metrics();
                metrics.pool_hits.fetch_add(1, Ordering::Relaxed);
                metrics.record_trace(NetTraceCategory::Pool, "checkout_hit", &key.host, 0, "ok");
                return Some(CheckedOutStream {
                    stream: entry.stream,
                    created_at: entry.created_at,
                    reused: true,
                });
            }
            // Expired or stale connection dropped immediately.
        }
        if queue.is_empty() {
            buckets.remove(key);
        }
        None
    }

    /// Record a pool miss when dialing a fresh connection.
    pub fn record_miss(&self, host: &str) {
        let metrics = global_net_metrics();
        metrics.pool_misses.fetch_add(1, Ordering::Relaxed);
        metrics.record_trace(NetTraceCategory::Pool, "checkout_miss", host, 0, "dial");
    }

    /// Return a clean, reusable connection back to the pool.
    /// Drops the connection if the pool is closed, full, expired, or unhealthy.
    pub fn put_back(&self, key: PoolKey, stream: NetStream, created_at: Instant) {
        if self.closed.load(Ordering::Acquire)
            || self.config.max_idle_per_host == 0
            || self.config.max_idle_global == 0
        {
            return;
        }
        let now = Instant::now();
        if now.saturating_duration_since(created_at) >= self.config.max_lifetime {
            return;
        }
        if !stream.is_alive() {
            return;
        }
        let Ok(mut buckets) = self.buckets.lock() else {
            return;
        };

        // Evict global oldest if at global idle limit.
        if self.idle_count.load(Ordering::Acquire) >= self.config.max_idle_global {
            self.evict_one_oldest_locked(&mut buckets, now);
        }

        let queue = buckets.entry(key).or_default();
        while queue.len() >= self.config.max_idle_per_host {
            if queue.pop_front().is_some() {
                self.dec_idle();
            }
        }
        queue.push_back(PooledEntry {
            stream,
            created_at,
            last_used: now,
        });
        self.inc_idle();
    }

    /// Sweep and drop all expired or closed idle connections.
    pub fn cleanup_expired(&self) -> usize {
        let now = Instant::now();
        let Ok(mut buckets) = self.buckets.lock() else {
            return 0;
        };
        let mut removed = 0usize;
        buckets.retain(|_, queue| {
            let before = queue.len();
            queue.retain(|entry| entry.is_valid(now, &self.config));
            let diff = before - queue.len();
            for _ in 0..diff {
                self.dec_idle();
            }
            removed += diff;
            !queue.is_empty()
        });
        removed
    }

    /// Close the pool and immediately drop all idle connections.
    ///
    /// Each idle `NetStream` is dropped here so underlying `TcpConnection`s
    /// decrement `active_connections` / open-TCP metrics and the peer sees FIN.
    pub fn shutdown(&self) {
        self.closed.store(true, Ordering::Release);
        let drained: Vec<PooledEntry> = {
            let Ok(mut buckets) = self.buckets.lock() else {
                return;
            };
            let mut out = Vec::new();
            for (_, mut queue) in buckets.drain() {
                while let Some(entry) = queue.pop_front() {
                    self.dec_idle();
                    out.push(entry);
                }
            }
            out
        };
        // Drop outside the lock so peer-close side effects cannot deadlock.
        drop(drained);
    }

    pub fn stats(&self) -> PoolStats {
        let host_buckets = self.buckets.lock().map(|b| b.len()).unwrap_or(0);
        PoolStats {
            idle_connections: self.idle_count.load(Ordering::Acquire),
            active_connections: self.active_count.load(Ordering::Acquire),
            host_buckets,
            closed: self.closed.load(Ordering::Acquire),
        }
    }

    fn inc_idle(&self) {
        self.idle_count.fetch_add(1, Ordering::AcqRel);
        global_net_metrics()
            .pool_idle_connections
            .fetch_add(1, Ordering::Relaxed);
    }

    fn dec_idle(&self) {
        self.idle_count.fetch_sub(1, Ordering::AcqRel);
        global_net_metrics()
            .pool_idle_connections
            .fetch_sub(1, Ordering::Relaxed);
    }

    fn evict_one_oldest_locked(
        &self,
        buckets: &mut HashMap<PoolKey, VecDeque<PooledEntry>>,
        now: Instant,
    ) {
        // First try to evict any expired entry.
        for queue in buckets.values_mut() {
            if let Some(front) = queue.front()
                && !front.is_valid(now, &self.config)
            {
                queue.pop_front();
                self.dec_idle();
                return;
            }
        }
        // Otherwise evict the oldest idle entry across all hosts.
        let oldest_key = buckets
            .iter()
            .filter_map(|(k, q)| q.front().map(|e| (k.clone(), e.last_used)))
            .min_by_key(|(_, ts)| *ts)
            .map(|(k, _)| k);
        if let Some(k) = oldest_key
            && let Some(q) = buckets.get_mut(&k)
            && q.pop_front().is_some()
        {
            self.dec_idle();
            if q.is_empty() {
                buckets.remove(&k);
            }
        }
    }
}

impl Drop for ConnectionPool {
    fn drop(&mut self) {
        self.shutdown();
    }
}

/// RAII guard that releases a pool active slot on drop unless explicitly disarmed.
/// Ensures cancelled / mid-flight dropped request futures cannot leak `active_count`.
pub struct ActiveSlotGuard {
    pool: Arc<ConnectionPool>,
    released: bool,
}

impl ActiveSlotGuard {
    pub fn new(pool: Arc<ConnectionPool>) -> NetResult<Self> {
        pool.acquire_active_slot()?;
        Ok(Self {
            pool,
            released: false,
        })
    }

    /// Release the slot now (e.g. before returning a stream to the idle pool).
    pub fn release(mut self) {
        if !self.released {
            self.released = true;
            self.pool.release_active_slot();
        }
    }
}

impl Drop for ActiveSlotGuard {
    fn drop(&mut self) {
        if !self.released {
            self.released = true;
            self.pool.release_active_slot();
        }
    }
}
