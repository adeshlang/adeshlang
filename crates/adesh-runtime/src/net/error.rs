//! Structured Phase 21 networking error model (`NET-E001` through `NET-E020`).
//!
//! Preserves underlying OS error codes and rich diagnostic context without
//! exposing secrets (authorization headers, cookies, private keys).

use std::cell::RefCell;
use std::fmt;
use std::io;
use std::sync::{Mutex, OnceLock};

/// Stable public networking error categories.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum NetworkErrorKind {
    DnsError,
    ResolveFailed,
    InvalidAddress,
    ConnectionRefused,
    ConnectionReset,
    BrokenPipe,
    ConnectionTimeout,
    ReadTimeout,
    WriteTimeout,
    ReadError,
    WriteError,
    UnexpectedEof,
    TlsError,
    CertificateError,
    HttpError,
    HttpProtocolError,
    WebSocketError,
    Cancelled,
    ResourceLimitExceeded,
    UnsupportedOperation,
    PolicyDenied,
}

impl NetworkErrorKind {
    /// Stable public error code string for diagnostics and language-level APIs.
    pub const fn code(self) -> &'static str {
        match self {
            Self::DnsError => "NET-E001",
            Self::ResolveFailed => "NET-E002",
            Self::InvalidAddress => "NET-E003",
            Self::ConnectionRefused => "NET-E004",
            Self::ConnectionReset => "NET-E005",
            Self::BrokenPipe => "NET-E006",
            Self::ConnectionTimeout => "NET-E007",
            Self::ReadTimeout => "NET-E008",
            Self::WriteTimeout => "NET-E009",
            Self::ReadError => "NET-E010",
            Self::WriteError => "NET-E011",
            Self::UnexpectedEof => "NET-E012",
            Self::TlsError => "NET-E013",
            Self::CertificateError => "NET-E014",
            Self::HttpError => "NET-E015",
            Self::HttpProtocolError => "NET-E016",
            Self::WebSocketError => "NET-E017",
            Self::Cancelled => "NET-E018",
            Self::ResourceLimitExceeded => "NET-E019",
            Self::UnsupportedOperation => "NET-E020",
            Self::PolicyDenied => "NET-E021",
        }
    }

    /// Numeric error code matching `NET-E###` for compact C-ABI reporting.
    pub const fn numeric_code(self) -> i64 {
        match self {
            Self::DnsError => 1,
            Self::ResolveFailed => 2,
            Self::InvalidAddress => 3,
            Self::ConnectionRefused => 4,
            Self::ConnectionReset => 5,
            Self::BrokenPipe => 6,
            Self::ConnectionTimeout => 7,
            Self::ReadTimeout => 8,
            Self::WriteTimeout => 9,
            Self::ReadError => 10,
            Self::WriteError => 11,
            Self::UnexpectedEof => 12,
            Self::TlsError => 13,
            Self::CertificateError => 14,
            Self::HttpError => 15,
            Self::HttpProtocolError => 16,
            Self::WebSocketError => 17,
            Self::Cancelled => 18,
            Self::ResourceLimitExceeded => 19,
            Self::UnsupportedOperation => 20,
            Self::PolicyDenied => 21,
        }
    }
}

/// Structured networking error carrying category, message, and optional OS errno.
#[derive(Debug, Clone)]
pub struct NetworkError {
    pub kind: NetworkErrorKind,
    pub message: String,
    pub os_code: Option<i32>,
}

pub type NetResult<T> = Result<T, NetworkError>;

impl NetworkError {
    pub fn new(kind: NetworkErrorKind, message: impl Into<String>) -> Self {
        Self {
            kind,
            message: message.into(),
            os_code: None,
        }
    }

    pub fn with_os_code(mut self, code: Option<i32>) -> Self {
        self.os_code = code;
        self
    }

    pub const fn code(&self) -> &'static str {
        self.kind.code()
    }

    pub fn from_io(err: io::Error, default_kind: NetworkErrorKind) -> Self {
        let os_code = err.raw_os_error();
        let kind = match err.kind() {
            io::ErrorKind::ConnectionRefused => NetworkErrorKind::ConnectionRefused,
            io::ErrorKind::ConnectionReset | io::ErrorKind::ConnectionAborted => {
                NetworkErrorKind::ConnectionReset
            }
            io::ErrorKind::BrokenPipe => NetworkErrorKind::BrokenPipe,
            io::ErrorKind::TimedOut => match default_kind {
                NetworkErrorKind::ReadError => NetworkErrorKind::ReadTimeout,
                NetworkErrorKind::WriteError => NetworkErrorKind::WriteTimeout,
                _ => NetworkErrorKind::ConnectionTimeout,
            },
            io::ErrorKind::UnexpectedEof => NetworkErrorKind::UnexpectedEof,
            io::ErrorKind::InvalidInput => NetworkErrorKind::InvalidAddress,
            io::ErrorKind::Unsupported => NetworkErrorKind::UnsupportedOperation,
            _ => default_kind,
        };
        Self {
            kind,
            message: err.to_string(),
            os_code,
        }
    }

    pub fn cancelled(context: &str) -> Self {
        Self::new(
            NetworkErrorKind::Cancelled,
            format!("operation cancelled: {context}"),
        )
    }

    pub fn invalid_address(detail: impl Into<String>) -> Self {
        Self::new(NetworkErrorKind::InvalidAddress, detail)
    }

    pub fn resource_limit(detail: impl Into<String>) -> Self {
        Self::new(NetworkErrorKind::ResourceLimitExceeded, detail)
    }

    pub fn unsupported(detail: impl Into<String>) -> Self {
        Self::new(NetworkErrorKind::UnsupportedOperation, detail)
    }

    pub fn policy_denied(detail: impl Into<String>) -> Self {
        Self::new(NetworkErrorKind::PolicyDenied, detail)
    }
}

impl fmt::Display for NetworkError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self.os_code {
            Some(os) => write!(
                f,
                "[{}] {} (os error {})",
                self.kind.code(),
                self.message,
                os
            ),
            None => write!(f, "[{}] {}", self.kind.code(), self.message),
        }
    }
}

impl std::error::Error for NetworkError {}

impl From<io::Error> for NetworkError {
    fn from(err: io::Error) -> Self {
        Self::from_io(err, NetworkErrorKind::ReadError)
    }
}

thread_local! {
    static LAST_NET_ERROR: RefCell<Option<NetworkError>> = const { RefCell::new(None) };
}

fn global_last_net_error() -> &'static Mutex<Option<NetworkError>> {
    static GLOBAL: OnceLock<Mutex<Option<NetworkError>>> = OnceLock::new();
    GLOBAL.get_or_init(|| Mutex::new(None))
}

/// Record the last structured networking error (both thread-local and global fallback
/// so errors produced on async worker threads remain visible to `net.last_error()`).
pub fn set_last_network_error(err: NetworkError) {
    if let Ok(mut g) = global_last_net_error().lock() {
        *g = Some(err.clone());
    }
    LAST_NET_ERROR.with(|slot| {
        *slot.borrow_mut() = Some(err);
    });
}

/// Clear both the thread-local and global last networking error slots.
pub fn clear_last_network_error() {
    if let Ok(mut g) = global_last_net_error().lock() {
        *g = None;
    }
    LAST_NET_ERROR.with(|slot| {
        *slot.borrow_mut() = None;
    });
}

/// Inspect the last structured networking error.
pub fn last_network_error() -> Option<NetworkError> {
    if let Some(local) = LAST_NET_ERROR.with(|slot| slot.borrow().clone()) {
        return Some(local);
    }
    global_last_net_error().lock().ok().and_then(|g| g.clone())
}
