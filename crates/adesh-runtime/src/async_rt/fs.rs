//! Asynchronous File I/O (`AsyncFile`) backed transparently by the bounded `BlockingPool`.
//!
//! Honest OS Capability Disclosure:
//! Regular disk files on Linux `epoll` and macOS `kqueue` always report ready and block on
//! actual disk I/O rather than delivering nonblocking readiness. Therefore `AsyncFile`
//! explicitly reports `AsyncFileBackend::BlockingPool` and dispatches blocking syscalls onto
//! the bounded `BlockingPool` so async executor workers are never stalled.

use std::fs::{File, Metadata, OpenOptions};
use std::io::{self, Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use crate::async_rt::diagnostics::global_metrics;
use crate::async_rt::executor::{AsyncRuntime, global_runtime};

/// Maximum bytes transferred per single async file read/write operation (bounded buffer limit).
pub const MAX_ASYNC_FILE_CHUNK: usize = 1024 * 1024;

/// Explicitly documents how `AsyncFile` executes disk operations.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AsyncFileBackend {
    /// Dispatched to the runtime's bounded blocking worker pool.
    BlockingPool,
    /// Genuine kernel async file I/O (reserved for future optional io_uring backend).
    KernelAsync,
}

/// Asynchronous file handle dispatching disk operations onto a bounded `BlockingPool`.
pub struct AsyncFile {
    file: Arc<Mutex<Option<File>>>,
    runtime: &'static AsyncRuntime,
}

impl AsyncFile {
    /// Returns the execution mechanism used by `AsyncFile` on the current platform.
    pub const fn backend() -> AsyncFileBackend {
        AsyncFileBackend::BlockingPool
    }

    /// Open an existing file for reading.
    pub async fn open<P: AsRef<Path>>(path: P) -> io::Result<Self> {
        let p: PathBuf = path.as_ref().to_path_buf();
        let rt = global_runtime();
        let f = rt
            .spawn_blocking(move || File::open(p))
            .map_err(|e| io::Error::other(e.to_string()))?
            .await
            .map_err(|e| io::Error::other(e.to_string()))??;
        global_metrics()
            .io_ops
            .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        Ok(Self {
            file: Arc::new(Mutex::new(Some(f))),
            runtime: rt,
        })
    }

    /// Create or truncate a file for read/write.
    pub async fn create<P: AsRef<Path>>(path: P) -> io::Result<Self> {
        let p: PathBuf = path.as_ref().to_path_buf();
        let rt = global_runtime();
        let f = rt
            .spawn_blocking(move || {
                OpenOptions::new()
                    .read(true)
                    .write(true)
                    .create(true)
                    .truncate(true)
                    .open(p)
            })
            .map_err(|e| io::Error::other(e.to_string()))?
            .await
            .map_err(|e| io::Error::other(e.to_string()))??;
        global_metrics()
            .io_ops
            .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        Ok(Self {
            file: Arc::new(Mutex::new(Some(f))),
            runtime: rt,
        })
    }

    /// Read up to `max_bytes` (capped at `MAX_ASYNC_FILE_CHUNK` for bounded memory safety).
    pub async fn read_chunk(&self, max_bytes: usize) -> io::Result<Vec<u8>> {
        let cap = max_bytes.min(MAX_ASYNC_FILE_CHUNK);
        let file_arc = self.file.clone();
        let data = self
            .runtime
            .spawn_blocking(move || {
                let mut guard = file_arc.lock().unwrap_or_else(|e| e.into_inner());
                let f = guard
                    .as_mut()
                    .ok_or_else(|| io::Error::new(io::ErrorKind::BrokenPipe, "file closed"))?;
                let mut buf = vec![0u8; cap];
                let n = f.read(&mut buf)?;
                buf.truncate(n);
                Ok::<Vec<u8>, io::Error>(buf)
            })
            .map_err(|e| io::Error::other(e.to_string()))?
            .await
            .map_err(|e| io::Error::other(e.to_string()))??;
        global_metrics()
            .io_ops
            .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        Ok(data)
    }

    /// Read the entire file into a byte buffer, enforcing a hard `max_total_bytes` cap.
    pub async fn read_to_end_bounded(&self, max_total_bytes: usize) -> io::Result<Vec<u8>> {
        let mut out = Vec::new();
        while out.len() < max_total_bytes {
            let remaining = max_total_bytes - out.len();
            let chunk = self.read_chunk(remaining.min(64 * 1024)).await?;
            if chunk.is_empty() {
                break;
            }
            out.extend_from_slice(&chunk);
        }
        Ok(out)
    }

    /// Write a slice (bounded per chunk to avoid unbounded allocations).
    pub async fn write_all(&self, data: &[u8]) -> io::Result<usize> {
        let mut written = 0usize;
        for chunk in data.chunks(MAX_ASYNC_FILE_CHUNK) {
            let owned = chunk.to_vec();
            let file_arc = self.file.clone();
            let n = self
                .runtime
                .spawn_blocking(move || {
                    let mut guard = file_arc.lock().unwrap_or_else(|e| e.into_inner());
                    let f = guard
                        .as_mut()
                        .ok_or_else(|| io::Error::new(io::ErrorKind::BrokenPipe, "file closed"))?;
                    f.write_all(&owned)?;
                    Ok::<usize, io::Error>(owned.len())
                })
                .map_err(|e| io::Error::other(e.to_string()))?
                .await
                .map_err(|e| io::Error::other(e.to_string()))??;
            written += n;
            global_metrics()
                .io_ops
                .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        }
        Ok(written)
    }

    /// Flush buffered writes to the OS.
    pub async fn flush(&self) -> io::Result<()> {
        let file_arc = self.file.clone();
        self.runtime
            .spawn_blocking(move || {
                let mut guard = file_arc.lock().unwrap_or_else(|e| e.into_inner());
                let f = guard
                    .as_mut()
                    .ok_or_else(|| io::Error::new(io::ErrorKind::BrokenPipe, "file closed"))?;
                f.flush()
            })
            .map_err(|e| io::Error::other(e.to_string()))?
            .await
            .map_err(|e| io::Error::other(e.to_string()))??;
        Ok(())
    }

    /// Seek to `pos` in the underlying file.
    pub async fn seek(&self, pos: SeekFrom) -> io::Result<u64> {
        let file_arc = self.file.clone();
        self.runtime
            .spawn_blocking(move || {
                let mut guard = file_arc.lock().unwrap_or_else(|e| e.into_inner());
                let f = guard
                    .as_mut()
                    .ok_or_else(|| io::Error::new(io::ErrorKind::BrokenPipe, "file closed"))?;
                f.seek(pos)
            })
            .map_err(|e| io::Error::other(e.to_string()))?
            .await
            .map_err(|e| io::Error::other(e.to_string()))?
    }

    /// Fetch file metadata without blocking the async worker.
    pub async fn metadata(&self) -> io::Result<Metadata> {
        let file_arc = self.file.clone();
        self.runtime
            .spawn_blocking(move || {
                let guard = file_arc.lock().unwrap_or_else(|e| e.into_inner());
                let f = guard
                    .as_ref()
                    .ok_or_else(|| io::Error::new(io::ErrorKind::BrokenPipe, "file closed"))?;
                f.metadata()
            })
            .map_err(|e| io::Error::other(e.to_string()))?
            .await
            .map_err(|e| io::Error::other(e.to_string()))?
    }

    /// Explicitly close the underlying file descriptor.
    pub async fn close(&self) -> io::Result<()> {
        let file_arc = self.file.clone();
        self.runtime
            .spawn_blocking(move || {
                let mut guard = file_arc.lock().unwrap_or_else(|e| e.into_inner());
                if let Some(mut f) = guard.take() {
                    let _ = f.flush();
                }
                Ok::<(), io::Error>(())
            })
            .map_err(|e| io::Error::other(e.to_string()))?
            .await
            .map_err(|e| io::Error::other(e.to_string()))?
    }
}
