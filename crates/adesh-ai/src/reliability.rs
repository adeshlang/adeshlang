//! Retries, rate limits, health records, and optional cost estimates.

use crate::config::{AiConfig, ModelConfig};
use crate::error::{AiError, Result};
use crate::paths::AdiPaths;
use chrono::Utc;
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::time::{Duration, Instant};

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct HealthRecord {
    pub provider: String,
    pub ok: bool,
    pub latency_ms: u64,
    pub detail: String,
    pub checked_at: String,
}

pub fn is_retryable(err: &AiError) -> bool {
    match err {
        AiError::Timeout(_) | AiError::RateLimited(_) | AiError::Http(_) => true,
        AiError::Provider { message, .. } => {
            let lower = message.to_ascii_lowercase();
            lower.contains("connection failed") || lower.contains("timed out")
        }
        _ => false,
    }
}

pub async fn retry<T, F, Fut>(attempts: u32, mut op: F) -> Result<T>
where
    F: FnMut() -> Fut,
    Fut: std::future::Future<Output = Result<T>>,
{
    let tries = attempts.max(1);
    let mut last = AiError::msg("retry loop produced no result");
    for attempt in 0..tries {
        match op().await {
            Ok(value) => return Ok(value),
            Err(err) if is_retryable(&err) && attempt + 1 < tries => {
                last = err;
                tokio::time::sleep(Duration::from_millis(50 * u64::from(attempt + 1))).await;
            }
            Err(err) => return Err(err),
        }
    }
    Err(last)
}

pub struct RateLimiter {
    min_interval: Duration,
    last: Option<Instant>,
}

impl RateLimiter {
    pub fn from_config(config: &AiConfig) -> Self {
        let rpm = config.budgets.requests_per_minute.max(1);
        Self {
            min_interval: Duration::from_millis(60_000 / u64::from(rpm)),
            last: None,
        }
    }

    pub fn reserve(&mut self) -> Duration {
        let now = Instant::now();
        let wait = match self.last {
            Some(prev) => {
                let next = prev + self.min_interval;
                next.saturating_duration_since(now)
            }
            None => Duration::ZERO,
        };
        self.last = Some(now + wait);
        wait
    }
}

pub fn estimate_cost(
    model: &ModelConfig,
    prompt_tokens: Option<u32>,
    completion_tokens: Option<u32>,
) -> Option<f64> {
    let input = model.input_price_per_mtok?;
    let output = model.output_price_per_mtok.unwrap_or(input);
    let prompt = f64::from(prompt_tokens.unwrap_or(0));
    let completion = f64::from(completion_tokens.unwrap_or(0));
    Some((prompt * input + completion * output) / 1_000_000.0)
}

pub fn load_health(paths: &AdiPaths) -> Result<BTreeMap<String, HealthRecord>> {
    if !paths.health_file.exists() {
        return Ok(BTreeMap::new());
    }
    Ok(serde_json::from_slice(&std::fs::read(&paths.health_file)?)?)
}

pub fn store_health(paths: &AdiPaths, record: HealthRecord) -> Result<()> {
    paths.ensure()?;
    let mut all = load_health(paths)?;
    all.insert(record.provider.clone(), record);
    std::fs::write(&paths.health_file, serde_json::to_vec_pretty(&all)?)?;
    Ok(())
}

pub fn health_now(provider: &str, ok: bool, latency_ms: u64, detail: &str) -> HealthRecord {
    HealthRecord {
        provider: provider.to_string(),
        ok,
        latency_ms,
        detail: detail.to_string(),
        checked_at: Utc::now().to_rfc3339(),
    }
}
