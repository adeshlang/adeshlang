//! Credential lookup and storage. Secrets are never written to logs.

use crate::config::ProviderConfig;
use crate::error::{AiError, Result};
use crate::paths::{AdiPaths, restrict_file};
use std::path::PathBuf;
use zeroize::Zeroize;

#[derive(Clone)]
pub struct Secret(String);

impl Secret {
    pub fn new(value: impl Into<String>) -> Self {
        Self(value.into())
    }

    pub fn expose(&self) -> &str {
        &self.0
    }

    pub fn is_empty(&self) -> bool {
        self.0.is_empty()
    }
}

impl Drop for Secret {
    fn drop(&mut self) {
        self.0.zeroize();
    }
}

impl std::fmt::Debug for Secret {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("Secret([REDACTED])")
    }
}

pub fn resolve_api_key(
    paths: &AdiPaths,
    provider_id: &str,
    cfg: &ProviderConfig,
) -> Result<Option<Secret>> {
    if let Some(env_name) = &cfg.api_key_env
        && let Ok(value) = std::env::var(env_name)
        && !value.is_empty()
    {
        return Ok(Some(Secret::new(value)));
    }
    if let Some(file) = &cfg.api_key_file {
        let path = PathBuf::from(file);
        if path.exists() {
            let value = std::fs::read_to_string(&path)?.trim().to_string();
            if !value.is_empty() {
                return Ok(Some(Secret::new(value)));
            }
        }
    }
    let stored = paths.credentials_dir.join(format!("{provider_id}.key"));
    if stored.exists() {
        let value = std::fs::read_to_string(&stored)?.trim().to_string();
        if !value.is_empty() {
            return Ok(Some(Secret::new(value)));
        }
    }
    Ok(None)
}

/// Where a provider's key would come from, without reading it out.
pub fn key_source(paths: &AdiPaths, provider_id: &str, cfg: &ProviderConfig) -> &'static str {
    if cfg
        .api_key_env
        .as_ref()
        .is_some_and(|name| std::env::var(name).is_ok_and(|value| !value.is_empty()))
    {
        "environment"
    } else if resolve_api_key(paths, provider_id, cfg).is_ok_and(|key| key.is_some()) {
        "saved"
    } else {
        "missing"
    }
}

pub fn store_api_key(paths: &AdiPaths, provider_id: &str, key: &str) -> Result<()> {
    if provider_id.contains('/') || provider_id.contains('\\') || provider_id.contains("..") {
        return Err(AiError::Config("invalid provider id".into()));
    }
    paths.ensure()?;
    let path = paths.credentials_dir.join(format!("{provider_id}.key"));
    std::fs::write(&path, key.trim())?;
    restrict_file(&path)?;
    Ok(())
}

pub fn delete_api_key(paths: &AdiPaths, provider_id: &str) -> Result<()> {
    let path = paths.credentials_dir.join(format!("{provider_id}.key"));
    if path.exists() {
        std::fs::remove_file(path)?;
    }
    Ok(())
}

pub fn require_key(paths: &AdiPaths, provider_id: &str, cfg: &ProviderConfig) -> Result<Secret> {
    resolve_api_key(paths, provider_id, cfg)?
        .ok_or_else(|| AiError::MissingKey(provider_id.to_string()))
}
