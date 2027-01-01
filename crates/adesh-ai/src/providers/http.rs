//! Shared HTTP helpers for provider adapters.

use crate::error::{AiError, Result};
use crate::redact::redact;
use crate::types::AiMode;
use reqwest::{Client, StatusCode};
use std::time::Duration;

#[derive(Clone)]
pub struct HttpClient {
    inner: Client,
    mode: AiMode,
    timeout: Duration,
}

impl HttpClient {
    pub fn new(mode: AiMode, timeout_ms: u64) -> Result<Self> {
        let timeout = Duration::from_millis(timeout_ms.max(1_000));
        // A streamed answer may take longer than the timeout as long as it keeps
        // coming, so only silence is limited here. `send_json` limits the total.
        let inner = Client::builder()
            .connect_timeout(timeout)
            .read_timeout(timeout)
            .user_agent("adesh-ai/0.4.0")
            .build()
            .map_err(|e| AiError::Http(e.to_string()))?;
        Ok(Self {
            inner,
            mode,
            timeout,
        })
    }

    pub fn client(&self) -> &Client {
        &self.inner
    }

    pub fn ensure_allowed(&self, provider: &str, local: bool) -> Result<()> {
        if !self.mode.allows_network() {
            return Err(AiError::Offline);
        }
        if self.mode.local_only() && !local {
            return Err(AiError::LocalOnly(provider.to_string()));
        }
        Ok(())
    }
}

pub async fn send_json(
    http: &HttpClient,
    provider: &str,
    local: bool,
    request: reqwest::RequestBuilder,
) -> Result<serde_json::Value> {
    http.ensure_allowed(provider, local)?;
    let response = request
        .timeout(http.timeout)
        .send()
        .await
        .map_err(|e| map_reqwest(provider, e))?;
    let status = response.status();
    let body = response
        .text()
        .await
        .map_err(|e| AiError::Http(redact(&e.to_string())))?;
    classify_status(provider, status, &body)?;
    serde_json::from_str(&body).map_err(|e| {
        AiError::provider(
            provider,
            format!(
                "malformed JSON response: {e}; body={}",
                truncate(&redact(&body))
            ),
        )
    })
}

pub async fn send_stream(
    http: &HttpClient,
    provider: &str,
    local: bool,
    request: reqwest::RequestBuilder,
) -> Result<reqwest::Response> {
    http.ensure_allowed(provider, local)?;
    let response = request.send().await.map_err(|e| map_reqwest(provider, e))?;
    let status = response.status();
    if !status.is_success() {
        let body = response.text().await.unwrap_or_else(|_| String::new());
        classify_status(provider, status, &body)?;
        return Err(AiError::provider(
            provider,
            format!("HTTP {status}: {}", truncate(&redact(&body))),
        ));
    }
    Ok(response)
}

fn classify_status(provider: &str, status: StatusCode, body: &str) -> Result<()> {
    if status.is_success() {
        return Ok(());
    }
    let snippet = truncate(&redact(body));
    match status.as_u16() {
        401 | 403 => Err(AiError::Auth(provider.to_string())),
        429 => Err(AiError::RateLimited(provider.to_string())),
        408 => Err(AiError::Timeout(provider.to_string())),
        _ => Err(AiError::provider(
            provider,
            format!("HTTP {status}: {snippet}"),
        )),
    }
}

pub fn map_reqwest(provider: &str, err: reqwest::Error) -> AiError {
    if err.is_timeout() {
        AiError::Timeout(provider.to_string())
    } else if err.is_connect() {
        AiError::provider(
            provider,
            format!(
                "could not connect to {}. Check that the server is running and the address is right",
                err.url()
                    .map(|url| url.origin().ascii_serialization())
                    .unwrap_or_else(|| "the server".into())
            ),
        )
    } else {
        // The address is left out because some providers put the key in it.
        AiError::Http(redact(&err.without_url().to_string()))
    }
}

fn truncate(text: &str) -> String {
    const MAX: usize = 400;
    if text.len() <= MAX {
        text.to_string()
    } else {
        format!("{}…", &text[..text.floor_char_boundary(MAX)])
    }
}

pub fn join_url(base: &str, path: &str) -> String {
    format!(
        "{}/{}",
        base.trim_end_matches('/'),
        path.trim_start_matches('/')
    )
}
