//! ADI error types.

use thiserror::Error;

pub type Result<T> = std::result::Result<T, AiError>;

#[derive(Debug, Error)]
pub enum AiError {
    #[error("{0}")]
    Message(String),

    #[error("configuration error: {0}")]
    Config(String),

    #[error("provider `{provider}`: {message}")]
    Provider { provider: String, message: String },

    #[error("no API key is saved for provider `{0}`")]
    MissingKey(String),

    #[error("authentication failed: provider `{0}` rejected the API key")]
    Auth(String),

    #[error("rate limited by provider `{0}`")]
    RateLimited(String),

    #[error("provider `{0}` timed out")]
    Timeout(String),

    #[error("operation cancelled")]
    Cancelled,

    #[error("network access is disabled in offline mode")]
    Offline,

    #[error("local mode refused a cloud provider `{0}`")]
    LocalOnly(String),

    #[error("no configured model is available for this request")]
    NoModel,

    #[error("permission denied: {0}")]
    Permission(String),

    #[error("approval required: {0}")]
    ApprovalRequired(String),

    #[error("path `{0}` is outside the authorized workspace")]
    PathEscape(String),

    #[error("sensitive path blocked: {0}")]
    SensitivePath(String),

    #[error("guardrail rejected the request: {0}")]
    Guardrail(String),

    #[error("I/O error: {0}")]
    Io(#[from] std::io::Error),

    #[error("JSON error: {0}")]
    Json(#[from] serde_json::Error),

    #[error("TOML error: {0}")]
    Toml(#[from] toml::de::Error),

    #[error("database error: {0}")]
    Database(String),

    #[error("HTTP error: {0}")]
    Http(String),
}

impl From<rusqlite::Error> for AiError {
    fn from(value: rusqlite::Error) -> Self {
        Self::Database(value.to_string())
    }
}

impl AiError {
    /// A stable name for the failure, for programs that read ADI's output.
    pub fn code(&self) -> &'static str {
        match self {
            Self::MissingKey(_) => "missing_key",
            Self::Auth(_) => "auth",
            Self::RateLimited(_) => "rate_limited",
            Self::Timeout(_) => "timeout",
            Self::Offline => "offline",
            Self::LocalOnly(_) => "local_only",
            Self::NoModel => "no_model",
            Self::Guardrail(_) => "guardrail",
            Self::Config(_) | Self::Toml(_) => "config",
            Self::Http(_) => "network",
            Self::Provider { .. } => "provider",
            _ => "other",
        }
    }

    pub fn msg(message: impl Into<String>) -> Self {
        Self::Message(message.into())
    }

    pub fn provider(provider: impl Into<String>, message: impl Into<String>) -> Self {
        Self::Provider {
            provider: provider.into(),
            message: message.into(),
        }
    }
}
