//! Async-aware concurrency channels:
//! - Bounded MPMC (`bounded`) with strict capacity enforcement and zero silent drops.
//! - Oneshot (`oneshot`) for single-value request/reply handoff.
//! - Broadcast (`broadcast`) multi-consumer ring buffer with explicit lag reporting.
//! - Unbounded MPMC (`unbounded`) with a documented safety ceiling against unbounded OOM.
//!
//! All waiting futures are cancellation-safe: dropping a pending `SendFuture` or `RecvFuture`
//! cleanly removes its waiter registration and forwards wakeups when needed so no wakeup is lost.

use std::collections::VecDeque;
use std::future::Future;
use std::pin::Pin;
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::task::{Context, Poll, Waker};

static NEXT_WAITER_ID: AtomicU64 = AtomicU64::new(1);
static NEXT_CHANNEL_ID: AtomicU64 = AtomicU64::new(1);

/// Safety ceiling for `unbounded()` channels to prevent runaway memory exhaustion.
pub const MAX_UNBOUNDED_CHANNEL_LEN: usize = 1_048_576;

/// Tracks open/close resource-trace events exactly once per channel lifetime.
struct ChannelLifecycle {
    id: u64,
    kind: &'static str,
    closed: AtomicUsize, // 0 = open, 1 = closed (traced)
}

impl ChannelLifecycle {
    fn open(kind: &'static str) -> Self {
        let id = NEXT_CHANNEL_ID.fetch_add(1, Ordering::Relaxed);
        crate::resource_trace::trace_channel_open(id, kind);
        Self {
            id,
            kind,
            closed: AtomicUsize::new(0),
        }
    }

    fn id(&self) -> u64 {
        self.id
    }

    fn close(&self) {
        if self
            .closed
            .compare_exchange(0, 1, Ordering::AcqRel, Ordering::Relaxed)
            .is_ok()
        {
            crate::resource_trace::trace_channel_close(self.id, self.kind);
        }
    }
}

impl Drop for ChannelLifecycle {
    fn drop(&mut self) {
        self.close();
    }
}

/// Error returned by `try_send` on bounded/unbounded channels.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TrySendError<T> {
    Full(T),
    Closed(T),
}

/// Error returned by async `send` when the channel is closed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SendError<T>(pub T);

/// Error returned by `try_recv`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TryRecvError {
    Empty,
    Closed,
}

// ===========================================================================
// Bounded / Unbounded MPMC Async Channel
// ===========================================================================

struct ChannelInner<T> {
    queue: VecDeque<T>,
    capacity: usize,
    closed: bool,
    sender_waiters: VecDeque<(u64, Waker)>,
    recv_waiters: VecDeque<(u64, Waker)>,
}

struct SharedChannel<T> {
    lifecycle: ChannelLifecycle,
    state: Mutex<ChannelInner<T>>,
    senders: AtomicUsize,
    receivers: AtomicUsize,
}

impl<T> SharedChannel<T> {
    fn wake_one_receiver(state: &mut ChannelInner<T>) -> Option<Waker> {
        state.recv_waiters.pop_front().map(|(_, w)| w)
    }

    fn wake_one_sender(state: &mut ChannelInner<T>) -> Option<Waker> {
        state.sender_waiters.pop_front().map(|(_, w)| w)
    }

    fn close_all(&self) {
        let wakers: Vec<Waker> = {
            let mut st = self.state.lock().unwrap_or_else(|e| e.into_inner());
            st.closed = true;
            let mut out: Vec<Waker> = st.sender_waiters.drain(..).map(|(_, w)| w).collect();
            out.extend(st.recv_waiters.drain(..).map(|(_, w)| w));
            out
        };
        self.lifecycle.close();
        for w in wakers {
            w.wake();
        }
    }

    fn id(&self) -> u64 {
        self.lifecycle.id()
    }
}

/// Multi-producer sender half of an async channel.
pub struct AsyncSender<T> {
    shared: Arc<SharedChannel<T>>,
}

impl<T> Clone for AsyncSender<T> {
    fn clone(&self) -> Self {
        self.shared.senders.fetch_add(1, Ordering::Relaxed);
        Self {
            shared: self.shared.clone(),
        }
    }
}

impl<T> Drop for AsyncSender<T> {
    fn drop(&mut self) {
        if self.shared.senders.fetch_sub(1, Ordering::AcqRel) == 1 {
            self.shared.close_all();
        }
    }
}

impl<T> AsyncSender<T> {
    pub fn try_send(&self, item: T) -> Result<(), TrySendError<T>> {
        let waker = {
            let mut st = self.shared.state.lock().unwrap_or_else(|e| e.into_inner());
            if st.closed {
                return Err(TrySendError::Closed(item));
            }
            if st.queue.len() >= st.capacity {
                return Err(TrySendError::Full(item));
            }
            st.queue.push_back(item);
            SharedChannel::wake_one_receiver(&mut st)
        };
        if let Some(w) = waker {
            w.wake();
        }
        Ok(())
    }

    pub fn send(&self, item: T) -> AsyncSendFuture<'_, T> {
        AsyncSendFuture {
            sender: self,
            item: Some(item),
            waiter_id: None,
        }
    }

    pub fn close(&self) {
        self.shared.close_all();
    }

    /// Stable resource-trace identifier for this channel.
    pub fn channel_id(&self) -> u64 {
        self.shared.id()
    }

    pub fn is_closed(&self) -> bool {
        self.shared.state.lock().map(|s| s.closed).unwrap_or(true)
    }

    pub fn len(&self) -> usize {
        self.shared.state.lock().map(|s| s.queue.len()).unwrap_or(0)
    }

    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }
}

/// Cancellation-safe future for sending on an `AsyncSender<T>`.
pub struct AsyncSendFuture<'a, T> {
    sender: &'a AsyncSender<T>,
    item: Option<T>,
    waiter_id: Option<u64>,
}

impl<T: Unpin> Future for AsyncSendFuture<'_, T> {
    type Output = Result<(), SendError<T>>;

    fn poll(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Self::Output> {
        let this = &mut *self;
        let waker_to_notify = {
            let mut st = this
                .sender
                .shared
                .state
                .lock()
                .unwrap_or_else(|e| e.into_inner());
            if let Some(id) = this.waiter_id.take() {
                st.sender_waiters.retain(|(wid, _)| *wid != id);
            }
            if st.closed {
                let item = this
                    .item
                    .take()
                    .expect("SendFuture polled after completion");
                return Poll::Ready(Err(SendError(item)));
            }
            if st.queue.len() < st.capacity {
                let item = this
                    .item
                    .take()
                    .expect("SendFuture polled after completion");
                st.queue.push_back(item);
                SharedChannel::wake_one_receiver(&mut st)
            } else {
                let id = NEXT_WAITER_ID.fetch_add(1, Ordering::Relaxed);
                st.sender_waiters.push_back((id, cx.waker().clone()));
                this.waiter_id = Some(id);
                return Poll::Pending;
            }
        };
        if let Some(w) = waker_to_notify {
            w.wake();
        }
        Poll::Ready(Ok(()))
    }
}

impl<T> Drop for AsyncSendFuture<'_, T> {
    fn drop(&mut self) {
        if let Some(id) = self.waiter_id.take() {
            let next_sender = {
                let mut st = self
                    .sender
                    .shared
                    .state
                    .lock()
                    .unwrap_or_else(|e| e.into_inner());
                let existed = st.sender_waiters.iter().any(|(wid, _)| *wid == id);
                st.sender_waiters.retain(|(wid, _)| *wid != id);
                // If we were already popped (woken) and dropped before sending, forward wakeup.
                if !existed && st.queue.len() < st.capacity {
                    SharedChannel::wake_one_sender(&mut st)
                } else {
                    None
                }
            };
            if let Some(w) = next_sender {
                w.wake();
            }
        }
    }
}

/// Multi-consumer receiver half of an async channel.
pub struct AsyncReceiver<T> {
    shared: Arc<SharedChannel<T>>,
}

impl<T> Clone for AsyncReceiver<T> {
    fn clone(&self) -> Self {
        self.shared.receivers.fetch_add(1, Ordering::Relaxed);
        Self {
            shared: self.shared.clone(),
        }
    }
}

impl<T> Drop for AsyncReceiver<T> {
    fn drop(&mut self) {
        if self.shared.receivers.fetch_sub(1, Ordering::AcqRel) == 1 {
            self.shared.close_all();
        }
    }
}

impl<T> AsyncReceiver<T> {
    pub fn try_recv(&self) -> Result<T, TryRecvError> {
        let (item, waker) = {
            let mut st = self.shared.state.lock().unwrap_or_else(|e| e.into_inner());
            if let Some(val) = st.queue.pop_front() {
                let w = SharedChannel::wake_one_sender(&mut st);
                (Ok(val), w)
            } else if st.closed {
                (Err(TryRecvError::Closed), None)
            } else {
                (Err(TryRecvError::Empty), None)
            }
        };
        if let Some(w) = waker {
            w.wake();
        }
        item
    }

    pub fn recv(&self) -> AsyncRecvFuture<'_, T> {
        AsyncRecvFuture {
            receiver: self,
            waiter_id: None,
        }
    }

    pub fn close(&self) {
        self.shared.close_all();
    }

    /// Stable resource-trace identifier for this channel.
    pub fn channel_id(&self) -> u64 {
        self.shared.id()
    }
}

/// Cancellation-safe future for receiving from an `AsyncReceiver<T>`.
pub struct AsyncRecvFuture<'a, T> {
    receiver: &'a AsyncReceiver<T>,
    waiter_id: Option<u64>,
}

impl<T> Future for AsyncRecvFuture<'_, T> {
    type Output = Option<T>;

    fn poll(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Self::Output> {
        let (result, sender_waker) = {
            let mut st = self
                .receiver
                .shared
                .state
                .lock()
                .unwrap_or_else(|e| e.into_inner());
            if let Some(id) = self.waiter_id.take() {
                st.recv_waiters.retain(|(wid, _)| *wid != id);
            }
            if let Some(val) = st.queue.pop_front() {
                let w = SharedChannel::wake_one_sender(&mut st);
                (Poll::Ready(Some(val)), w)
            } else if st.closed {
                (Poll::Ready(None), None)
            } else {
                let id = NEXT_WAITER_ID.fetch_add(1, Ordering::Relaxed);
                st.recv_waiters.push_back((id, cx.waker().clone()));
                self.waiter_id = Some(id);
                (Poll::Pending, None)
            }
        };
        if let Some(w) = sender_waker {
            w.wake();
        }
        result
    }
}

impl<T> Drop for AsyncRecvFuture<'_, T> {
    fn drop(&mut self) {
        if let Some(id) = self.waiter_id.take() {
            let next_recv = {
                let mut st = self
                    .receiver
                    .shared
                    .state
                    .lock()
                    .unwrap_or_else(|e| e.into_inner());
                let existed = st.recv_waiters.iter().any(|(wid, _)| *wid == id);
                st.recv_waiters.retain(|(wid, _)| *wid != id);
                if !existed && !st.queue.is_empty() {
                    SharedChannel::wake_one_receiver(&mut st)
                } else {
                    None
                }
            };
            if let Some(w) = next_recv {
                w.wake();
            }
        }
    }
}

/// Create a bounded async MPMC channel with strict backpressure (never discards messages).
pub fn bounded<T>(capacity: usize) -> (AsyncSender<T>, AsyncReceiver<T>) {
    channel_with_kind(capacity, "bounded")
}

/// Create a high-capacity MPMC channel capped at `MAX_UNBOUNDED_CHANNEL_LEN` to prevent OOM DoS.
pub fn unbounded<T>() -> (AsyncSender<T>, AsyncReceiver<T>) {
    channel_with_kind(MAX_UNBOUNDED_CHANNEL_LEN, "unbounded")
}

fn channel_with_kind<T>(
    capacity: usize,
    kind: &'static str,
) -> (AsyncSender<T>, AsyncReceiver<T>) {
    let cap = capacity.max(1);
    let shared = Arc::new(SharedChannel {
        lifecycle: ChannelLifecycle::open(kind),
        state: Mutex::new(ChannelInner {
            queue: VecDeque::with_capacity(cap.min(1024)),
            capacity: cap,
            closed: false,
            sender_waiters: VecDeque::new(),
            recv_waiters: VecDeque::new(),
        }),
        senders: AtomicUsize::new(1),
        receivers: AtomicUsize::new(1),
    });
    (
        AsyncSender {
            shared: shared.clone(),
        },
        AsyncReceiver { shared },
    )
}

// ===========================================================================
// Oneshot Async Channel
// ===========================================================================

struct OneshotState<T> {
    value: Option<T>,
    closed: bool,
    waker: Option<Waker>,
}

struct OneshotShared<T> {
    lifecycle: ChannelLifecycle,
    state: Mutex<OneshotState<T>>,
}

/// Single-use async sender.
pub struct OneshotSender<T> {
    shared: Arc<OneshotShared<T>>,
    sent: bool,
}

impl<T> OneshotSender<T> {
    pub fn send(mut self, value: T) -> Result<(), T> {
        let waker = {
            let mut st = self.shared.state.lock().unwrap_or_else(|e| e.into_inner());
            if st.closed {
                return Err(value);
            }
            st.value = Some(value);
            st.closed = true;
            self.sent = true;
            st.waker.take()
        };
        if let Some(w) = waker {
            w.wake();
        }
        Ok(())
    }

    /// Stable resource-trace identifier for this oneshot channel.
    pub fn channel_id(&self) -> u64 {
        self.shared.lifecycle.id()
    }
}

impl<T> Drop for OneshotSender<T> {
    fn drop(&mut self) {
        if !self.sent {
            let waker = {
                let mut st = self.shared.state.lock().unwrap_or_else(|e| e.into_inner());
                st.closed = true;
                st.waker.take()
            };
            if let Some(w) = waker {
                w.wake();
            }
        }
    }
}

/// Error returned when a `OneshotSender` is dropped without sending a value.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct OneshotRecvError;

/// Single-use async receiver.
pub struct OneshotReceiver<T> {
    shared: Arc<OneshotShared<T>>,
}

impl<T> OneshotReceiver<T> {
    pub fn try_recv(&self) -> Result<T, TryRecvError> {
        let mut st = self.shared.state.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(val) = st.value.take() {
            Ok(val)
        } else if st.closed {
            Err(TryRecvError::Closed)
        } else {
            Err(TryRecvError::Empty)
        }
    }

    /// Stable resource-trace identifier for this oneshot channel.
    pub fn channel_id(&self) -> u64 {
        self.shared.lifecycle.id()
    }
}

impl<T> Future for OneshotReceiver<T> {
    type Output = Result<T, OneshotRecvError>;

    fn poll(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Self::Output> {
        let mut st = self.shared.state.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(val) = st.value.take() {
            Poll::Ready(Ok(val))
        } else if st.closed {
            Poll::Ready(Err(OneshotRecvError))
        } else {
            st.waker = Some(cx.waker().clone());
            Poll::Pending
        }
    }
}

impl<T> Drop for OneshotReceiver<T> {
    fn drop(&mut self) {
        if let Ok(mut st) = self.shared.state.lock() {
            st.closed = true;
            st.waker = None;
        }
    }
}

/// Create a single-shot async channel.
pub fn oneshot<T>() -> (OneshotSender<T>, OneshotReceiver<T>) {
    let shared = Arc::new(OneshotShared {
        lifecycle: ChannelLifecycle::open("oneshot"),
        state: Mutex::new(OneshotState {
            value: None,
            closed: false,
            waker: None,
        }),
    });
    (
        OneshotSender {
            shared: shared.clone(),
            sent: false,
        },
        OneshotReceiver { shared },
    )
}

// ===========================================================================
// Broadcast Multi-Subscriber Async Channel
// ===========================================================================

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BroadcastRecvError {
    Closed,
    Lagged(u64),
}

struct BroadcastInner<T> {
    ring: VecDeque<(u64, T)>,
    capacity: usize,
    next_seq: u64,
    closed: bool,
    waiters: Vec<Waker>,
}

struct BroadcastShared<T> {
    lifecycle: ChannelLifecycle,
    state: Mutex<BroadcastInner<T>>,
}

pub struct BroadcastSender<T: Clone> {
    shared: Arc<BroadcastShared<T>>,
}

impl<T: Clone> BroadcastSender<T> {
    pub fn send(&self, value: T) -> Result<u64, SendError<T>> {
        let (seq, waiters) = {
            let mut st = self
                .shared
                .state
                .lock()
                .unwrap_or_else(|e| e.into_inner());
            if st.closed {
                return Err(SendError(value));
            }
            let seq = st.next_seq;
            st.next_seq = st.next_seq.saturating_add(1);
            if st.ring.len() >= st.capacity {
                st.ring.pop_front();
            }
            st.ring.push_back((seq, value));
            (seq, std::mem::take(&mut st.waiters))
        };
        for w in waiters {
            w.wake();
        }
        Ok(seq)
    }

    pub fn subscribe(&self) -> BroadcastReceiver<T> {
        let next_seq = self
            .shared
            .state
            .lock()
            .map(|s| s.next_seq)
            .unwrap_or(0);
        BroadcastReceiver {
            shared: self.shared.clone(),
            next_seq,
        }
    }

    pub fn close(&self) {
        let waiters = {
            let mut st = self
                .shared
                .state
                .lock()
                .unwrap_or_else(|e| e.into_inner());
            st.closed = true;
            std::mem::take(&mut st.waiters)
        };
        self.shared.lifecycle.close();
        for w in waiters {
            w.wake();
        }
    }

    /// Stable resource-trace identifier for this broadcast channel.
    pub fn channel_id(&self) -> u64 {
        self.shared.lifecycle.id()
    }
}

impl<T: Clone> Drop for BroadcastSender<T> {
    fn drop(&mut self) {
        // Abandoning the publisher closes the stream (idempotent with explicit close).
        self.close();
    }
}

pub struct BroadcastReceiver<T: Clone> {
    shared: Arc<BroadcastShared<T>>,
    next_seq: u64,
}

impl<T: Clone> BroadcastReceiver<T> {
    pub fn recv(&mut self) -> BroadcastRecvFuture<'_, T> {
        BroadcastRecvFuture { receiver: self }
    }

    /// Stable resource-trace identifier for this broadcast channel.
    pub fn channel_id(&self) -> u64 {
        self.shared.lifecycle.id()
    }
}

pub struct BroadcastRecvFuture<'a, T: Clone> {
    receiver: &'a mut BroadcastReceiver<T>,
}

impl<T: Clone> Future for BroadcastRecvFuture<'_, T> {
    type Output = Result<T, BroadcastRecvError>;

    fn poll(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Self::Output> {
        let this = &mut *self;
        let mut st = this
            .receiver
            .shared
            .state
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        if let Some((oldest_seq, _)) = st.ring.front()
            && this.receiver.next_seq < *oldest_seq
        {
            let skipped = *oldest_seq - this.receiver.next_seq;
            this.receiver.next_seq = *oldest_seq;
            return Poll::Ready(Err(BroadcastRecvError::Lagged(skipped)));
        }
        if let Some((_, val)) = st
            .ring
            .iter()
            .find(|(seq, _)| *seq == this.receiver.next_seq)
        {
            let cloned = val.clone();
            this.receiver.next_seq = this.receiver.next_seq.saturating_add(1);
            return Poll::Ready(Ok(cloned));
        }
        if st.closed {
            return Poll::Ready(Err(BroadcastRecvError::Closed));
        }
        if !st.waiters.iter().any(|w| w.will_wake(cx.waker())) {
            st.waiters.push(cx.waker().clone());
        }
        Poll::Pending
    }
}

/// Create a bounded broadcast channel.
pub fn broadcast<T: Clone>(capacity: usize) -> (BroadcastSender<T>, BroadcastReceiver<T>) {
    let cap = capacity.max(1);
    let shared = Arc::new(BroadcastShared {
        lifecycle: ChannelLifecycle::open("broadcast"),
        state: Mutex::new(BroadcastInner {
            ring: VecDeque::with_capacity(cap.min(1024)),
            capacity: cap,
            next_seq: 0,
            closed: false,
            waiters: Vec::new(),
        }),
    });
    let tx = BroadcastSender { shared };
    let rx = tx.subscribe();
    (tx, rx)
}
