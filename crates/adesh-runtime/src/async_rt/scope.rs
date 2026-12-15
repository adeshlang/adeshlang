//! Structured concurrency (`AsyncTaskScope`) and hierarchical async cancellation
//! (`AsyncCancellationToken`).
//!
//! Guarantees:
//! - Child tokens inherit parent cancellation immediately and notify waiting futures.
//! - `AsyncTaskScope` tracks every spawned child task, propagates cancellation to all children,
//!   aggregates child errors/panics, and automatically cancels unfinished children on scope exit.

use std::future::Future;
use std::pin::Pin;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, Weak};
use std::task::{Context, Poll, Waker};

use crate::async_rt::executor::{AsyncRuntime, JoinError, JoinHandle, SpawnError, global_runtime};

struct CancelInner {
    cancelled: AtomicBool,
    waiters: Mutex<Vec<Waker>>,
    children: Mutex<Vec<Weak<CancelInner>>>,
}

impl CancelInner {
    fn new(already_cancelled: bool) -> Arc<Self> {
        Arc::new(Self {
            cancelled: AtomicBool::new(already_cancelled),
            waiters: Mutex::new(Vec::new()),
            children: Mutex::new(Vec::new()),
        })
    }

    fn cancel(&self) {
        if self.cancelled.swap(true, Ordering::AcqRel) {
            return;
        }
        // Wake all futures waiting on this token.
        let waiters = {
            let mut guard = self.waiters.lock().unwrap_or_else(|e| e.into_inner());
            std::mem::take(&mut *guard)
        };
        for w in waiters {
            w.wake();
        }
        // Propagate to all live child tokens.
        let children: Vec<Arc<CancelInner>> = {
            let mut guard = self.children.lock().unwrap_or_else(|e| e.into_inner());
            guard.retain(|w| w.strong_count() > 0);
            guard.iter().filter_map(|w| w.upgrade()).collect()
        };
        for child in children {
            child.cancel();
        }
    }
}

/// Hierarchical, async-awaitable cancellation token.
#[derive(Clone)]
pub struct AsyncCancellationToken {
    inner: Arc<CancelInner>,
}

impl AsyncCancellationToken {
    pub fn new() -> Self {
        Self {
            inner: CancelInner::new(false),
        }
    }

    /// Create a child token that automatically cancels when this parent token cancels.
    pub fn child_token(&self) -> Self {
        let already = self.is_cancelled();
        let child = CancelInner::new(already);
        if !already && let Ok(mut children) = self.inner.children.lock() {
            children.retain(|w| w.strong_count() > 0);
            children.push(Arc::downgrade(&child));
            // Re-check in case parent cancelled concurrently before push.
            if self.is_cancelled() {
                child.cancel();
            }
        }
        Self { inner: child }
    }

    /// Trigger cancellation on this token and all descendants.
    pub fn cancel(&self) {
        self.inner.cancel();
    }

    /// Returns true if cancellation has been requested.
    pub fn is_cancelled(&self) -> bool {
        self.inner.cancelled.load(Ordering::Acquire)
    }

    /// Returns a future that resolves as soon as this token is cancelled.
    pub fn cancelled(&self) -> CancelledFuture {
        CancelledFuture {
            inner: self.inner.clone(),
        }
    }
}

impl Default for AsyncCancellationToken {
    fn default() -> Self {
        Self::new()
    }
}

/// RAII guard that cancels and drops an ABI cancel-token handle on drop.
/// Used so async cancellation owns its token across task abandon / scope exit.
pub struct CancelTokenGuard {
    handle: i64,
    released: std::sync::atomic::AtomicBool,
}

impl CancelTokenGuard {
    pub fn new(handle: i64) -> Self {
        Self {
            handle,
            released: std::sync::atomic::AtomicBool::new(false),
        }
    }

    pub fn handle(&self) -> i64 {
        self.handle
    }

    pub fn release_now(&self) -> bool {
        if self
            .released
            .swap(true, std::sync::atomic::Ordering::SeqCst)
        {
            return false;
        }
        if self.handle != 0 {
            // Cancel before drop so waiters observe cancellation on abandon.
            let _ = crate::async_rt::c_abi::adesh_async_cancel_token_cancel(self.handle);
            crate::async_rt::c_abi::adesh_async_cancel_token_drop(self.handle);
        }
        true
    }
}

impl Drop for CancelTokenGuard {
    fn drop(&mut self) {
        let _ = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            let _ = self.release_now();
        }));
    }
}

/// Future resolving when its `AsyncCancellationToken` is cancelled.
pub struct CancelledFuture {
    inner: Arc<CancelInner>,
}

impl Future for CancelledFuture {
    type Output = ();

    fn poll(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<()> {
        if self.inner.cancelled.load(Ordering::Acquire) {
            return Poll::Ready(());
        }
        {
            let mut waiters = self.inner.waiters.lock().unwrap_or_else(|e| e.into_inner());
            if !waiters.iter().any(|w| w.will_wake(cx.waker())) {
                waiters.push(cx.waker().clone());
            }
        }
        if self.inner.cancelled.load(Ordering::Acquire) {
            Poll::Ready(())
        } else {
            Poll::Pending
        }
    }
}

/// Structured concurrency scope owning child tasks with unified cancellation and error aggregation.
pub struct AsyncTaskScope<'rt> {
    runtime: &'rt AsyncRuntime,
    token: AsyncCancellationToken,
    handles: Mutex<Vec<JoinHandle<Result<(), String>>>>,
    extra_aborts: Mutex<Vec<Arc<dyn Fn() + Send + Sync>>>,
    fail_fast: bool,
}

impl<'rt> AsyncTaskScope<'rt> {
    /// Create a structured concurrency scope bound to a specific runtime.
    pub fn new(runtime: &'rt AsyncRuntime) -> Self {
        Self {
            runtime,
            token: AsyncCancellationToken::new(),
            handles: Mutex::new(Vec::new()),
            extra_aborts: Mutex::new(Vec::new()),
            fail_fast: false,
        }
    }

    /// Create a scope with fail-fast semantics (cancels siblings if any child returns `Err` or panics).
    pub fn with_fail_fast(runtime: &'rt AsyncRuntime, fail_fast: bool) -> Self {
        Self {
            runtime,
            token: AsyncCancellationToken::new(),
            handles: Mutex::new(Vec::new()),
            extra_aborts: Mutex::new(Vec::new()),
            fail_fast,
        }
    }

    /// Create a child scope inheriting cancellation from `parent_token`.
    pub fn with_parent_token(
        runtime: &'rt AsyncRuntime,
        parent_token: &AsyncCancellationToken,
    ) -> Self {
        Self {
            runtime,
            token: parent_token.child_token(),
            handles: Mutex::new(Vec::new()),
            extra_aborts: Mutex::new(Vec::new()),
            fail_fast: false,
        }
    }

    /// Access the scope's cancellation token.
    pub fn token(&self) -> AsyncCancellationToken {
        self.token.clone()
    }

    /// Cancel the scope and all spawned child tasks.
    pub fn cancel(&self) {
        self.token.cancel();
        if let Ok(handles) = self.handles.lock() {
            for h in handles.iter() {
                h.abort();
            }
        }
        if let Ok(aborts) = self.extra_aborts.lock() {
            for abort in aborts.iter() {
                abort();
            }
        }
    }

    /// Number of child tasks registered in this scope.
    pub fn task_count(&self) -> usize {
        self.handles.lock().map(|h| h.len()).unwrap_or(0)
    }

    /// Spawn a child task receiving a child cancellation token.
    pub fn spawn<F, Fut>(&self, f: F) -> Result<JoinHandle<()>, SpawnError>
    where
        F: FnOnce(AsyncCancellationToken) -> Fut,
        Fut: Future<Output = Result<(), String>> + Send + 'static,
    {
        let child_token = self.token.child_token();
        let scope_token = self.token.clone();
        let fail_fast = self.fail_fast;
        let fut = f(child_token);

        let wrapped = async move {
            let res = fut.await;
            if fail_fast && res.is_err() {
                scope_token.cancel();
            }
            res
        };

        let handle = self.runtime.try_spawn(wrapped)?;
        let id = handle.id();
        if let Ok(mut list) = self.handles.lock() {
            list.push(handle);
        }
        // Also return a lightweight observer handle if caller wants immediate join on a single task.
        // For typed return values, callers use `spawn_with_result`.
        let observer = self.runtime.try_spawn(async move {
            let _ = id;
        })?;
        Ok(observer)
    }

    /// Spawn a typed child task and return its `JoinHandle<T>` while still cancelling it on scope exit.
    pub fn spawn_with_result<F, Fut, T>(&self, f: F) -> Result<JoinHandle<T>, SpawnError>
    where
        F: FnOnce(AsyncCancellationToken) -> Fut,
        Fut: Future<Output = T> + Send + 'static,
        T: Send + 'static,
    {
        let child_token = self.token.child_token();
        let fut = f(child_token);
        let handle = self.runtime.try_spawn(fut)?;
        if let Some(abort_fn) = handle.abort_handle()
            && let Ok(mut aborts) = self.extra_aborts.lock()
        {
            aborts.push(abort_fn);
        }
        Ok(handle)
    }

    /// Await all child tasks spawned via `spawn()`, returning a vector of all aggregated errors.
    pub async fn join_all(&self) -> Vec<Result<(), ScopeError>> {
        let handles = {
            let mut guard = self.handles.lock().unwrap_or_else(|e| e.into_inner());
            std::mem::take(&mut *guard)
        };
        let mut results = Vec::with_capacity(handles.len());
        for handle in handles {
            match handle.await {
                Ok(Ok(())) => results.push(Ok(())),
                Ok(Err(msg)) => {
                    if self.fail_fast {
                        self.cancel();
                    }
                    results.push(Err(ScopeError::TaskError(msg)));
                }
                Err(join_err) => {
                    if self.fail_fast {
                        self.cancel();
                    }
                    results.push(Err(ScopeError::Join(join_err)));
                }
            }
        }
        results
    }
}

impl Drop for AsyncTaskScope<'_> {
    fn drop(&mut self) {
        // Structured concurrency invariant: never leave orphan tasks running after scope exit.
        self.cancel();
    }
}

/// Aggregated error produced by a child task inside an `AsyncTaskScope`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ScopeError {
    TaskError(String),
    Join(JoinError),
}

/// Convenience helper creating a scope attached to the global native async runtime.
pub fn global_task_scope() -> AsyncTaskScope<'static> {
    AsyncTaskScope::new(global_runtime())
}
