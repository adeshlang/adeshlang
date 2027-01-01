//! Versioned ADI configuration.

use crate::error::{AiError, Result};
use crate::paths::AdiPaths;
use crate::types::{AiMode, ProviderKind};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::path::Path;

pub const CONFIG_VERSION: u32 = 1;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AiConfig {
    #[serde(default = "default_version")]
    pub version: u32,
    #[serde(default)]
    pub enabled: bool,
    #[serde(default)]
    pub mode: AiMode,
    #[serde(default)]
    pub providers: BTreeMap<String, ProviderConfig>,
    #[serde(default)]
    pub models: BTreeMap<String, ModelConfig>,
    #[serde(default)]
    pub defaults: DefaultsConfig,
    #[serde(default)]
    pub routing: RoutingConfig,
    #[serde(default)]
    pub budgets: BudgetConfig,
    #[serde(default)]
    pub current_provider: Option<String>,
    #[serde(default)]
    pub current_model: Option<String>,
}

fn default_version() -> u32 {
    CONFIG_VERSION
}

impl Default for AiConfig {
    fn default() -> Self {
        Self {
            version: CONFIG_VERSION,
            enabled: false,
            mode: AiMode::Auto,
            providers: BTreeMap::new(),
            models: BTreeMap::new(),
            defaults: DefaultsConfig::default(),
            routing: RoutingConfig::default(),
            budgets: BudgetConfig::default(),
            current_provider: None,
            current_model: None,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ProviderConfig {
    #[serde(rename = "type")]
    pub kind: String,
    #[serde(default)]
    pub base_url: Option<String>,
    #[serde(default)]
    pub api_key_env: Option<String>,
    #[serde(default)]
    pub api_key_file: Option<String>,
    #[serde(default)]
    pub local: Option<bool>,
    #[serde(default = "default_timeout")]
    pub timeout_ms: u64,
    #[serde(default = "default_retries")]
    pub max_retries: u32,
}

fn default_timeout() -> u64 {
    60_000
}

fn default_retries() -> u32 {
    2
}

impl ProviderConfig {
    pub fn kind(&self) -> Result<ProviderKind> {
        ProviderKind::parse(&self.kind)
            .ok_or_else(|| AiError::Config(format!("unknown provider type `{}`", self.kind)))
    }

    pub fn is_local(&self) -> bool {
        if let Some(local) = self.local {
            return local;
        }
        if self.kind().map(|k| k.is_typically_local()).unwrap_or(false) {
            return true;
        }
        self.base_url.as_deref().map(is_local_url).unwrap_or(false)
    }
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct ModelConfig {
    pub provider: String,
    pub model: String,
    #[serde(default)]
    pub context_window: Option<u32>,
    #[serde(default)]
    pub latency_hint_ms: Option<u32>,
    #[serde(default)]
    pub coding: bool,
    #[serde(default)]
    pub reasoning: bool,
    #[serde(default)]
    pub input_price_per_mtok: Option<f64>,
    #[serde(default)]
    pub output_price_per_mtok: Option<f64>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct DefaultsConfig {
    pub general: Option<String>,
    pub coding: Option<String>,
    pub reasoning: Option<String>,
    pub fast: Option<String>,
    pub embeddings: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RoutingConfig {
    #[serde(default)]
    pub fallback: Vec<String>,
    #[serde(default = "default_true")]
    pub allow_cloud_fallback: bool,
}

fn default_true() -> bool {
    true
}

impl Default for RoutingConfig {
    fn default() -> Self {
        Self {
            fallback: Vec::new(),
            allow_cloud_fallback: true,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct BudgetConfig {
    #[serde(default = "default_iterations")]
    pub max_iterations: u32,
    #[serde(default = "default_timeout")]
    pub timeout_ms: u64,
    #[serde(default = "default_context")]
    pub context_chars: usize,
    #[serde(default)]
    pub max_cost_usd: Option<f64>,
    #[serde(default = "default_rpm")]
    pub requests_per_minute: u32,
    #[serde(default = "default_delegates")]
    pub max_delegated_agents: u32,
    #[serde(default = "default_depth")]
    pub max_delegation_depth: u32,
    #[serde(default = "default_tool_calls")]
    pub max_tool_calls: u32,
    #[serde(default = "default_tool_output")]
    pub max_tool_output: usize,
    #[serde(default = "default_context_tokens")]
    pub context_tokens: usize,
    #[serde(default = "default_provider_requests")]
    pub max_provider_requests: u32,
    #[serde(default = "default_total_tokens")]
    pub max_total_tokens: u64,
}

fn default_rpm() -> u32 {
    60
}

fn default_iterations() -> u32 {
    8
}

fn default_context() -> usize {
    24_000
}

fn default_delegates() -> u32 {
    8
}

fn default_depth() -> u32 {
    3
}

fn default_tool_calls() -> u32 {
    32
}

fn default_tool_output() -> usize {
    32_000
}

fn default_context_tokens() -> usize {
    8_000
}

fn default_provider_requests() -> u32 {
    32
}

fn default_total_tokens() -> u64 {
    120_000
}

impl Default for BudgetConfig {
    fn default() -> Self {
        Self {
            max_iterations: default_iterations(),
            timeout_ms: default_timeout(),
            context_chars: default_context(),
            max_cost_usd: None,
            requests_per_minute: default_rpm(),
            max_delegated_agents: default_delegates(),
            max_delegation_depth: default_depth(),
            max_tool_calls: default_tool_calls(),
            max_tool_output: default_tool_output(),
            context_tokens: default_context_tokens(),
            max_provider_requests: default_provider_requests(),
            max_total_tokens: default_total_tokens(),
        }
    }
}

/// Whether a server runs on this computer. The host is compared whole, because
/// `localhost.example.com` is not this computer.
pub fn is_local_url(url: &str) -> bool {
    reqwest::Url::parse(url).is_ok_and(|url| {
        matches!(
            url.host_str(),
            Some("localhost" | "127.0.0.1" | "[::1]" | "0.0.0.0")
        )
    })
}

impl AiConfig {
    pub fn load(paths: &AdiPaths, project_root: Option<&Path>) -> Result<Self> {
        let mut config = if paths.ai_config.exists() {
            let text = std::fs::read_to_string(&paths.ai_config)?;
            toml::from_str(&text)?
        } else {
            Self::default()
        };
        if let Some(root) = project_root {
            let project = AdiPaths::project_config(root);
            if project.exists() {
                let overlay: AiConfig = toml::from_str(&std::fs::read_to_string(&project)?)?;
                config.merge(overlay);
            }
        }
        config.migrate()?;
        config.validate()?;
        Ok(config)
    }

    pub fn save(&self, paths: &AdiPaths) -> Result<()> {
        paths.ensure()?;
        let text = toml::to_string_pretty(self)
            .map_err(|e| AiError::Config(format!("failed to serialize config: {e}")))?;
        std::fs::write(&paths.ai_config, text)?;
        Ok(())
    }

    fn merge(&mut self, overlay: AiConfig) {
        if overlay.enabled {
            self.enabled = true;
        }
        if overlay.mode != AiMode::Auto {
            self.mode = overlay.mode;
        }
        for (k, v) in overlay.providers {
            self.providers.insert(k, v);
        }
        for (k, v) in overlay.models {
            self.models.insert(k, v);
        }
        if overlay.defaults.general.is_some() {
            self.defaults.general = overlay.defaults.general;
        }
        if overlay.defaults.coding.is_some() {
            self.defaults.coding = overlay.defaults.coding;
        }
        if overlay.defaults.reasoning.is_some() {
            self.defaults.reasoning = overlay.defaults.reasoning;
        }
        if overlay.defaults.fast.is_some() {
            self.defaults.fast = overlay.defaults.fast;
        }
        if overlay.defaults.embeddings.is_some() {
            self.defaults.embeddings = overlay.defaults.embeddings;
        }
        if !overlay.routing.fallback.is_empty() {
            self.routing.fallback = overlay.routing.fallback;
        }
        if overlay.current_provider.is_some() {
            self.current_provider = overlay.current_provider;
        }
        if overlay.current_model.is_some() {
            self.current_model = overlay.current_model;
        }
    }

    fn migrate(&mut self) -> Result<()> {
        if self.version == 0 {
            self.version = CONFIG_VERSION;
        }
        if self.version > CONFIG_VERSION {
            return Err(AiError::Config(format!(
                "ai.toml version {} is newer than this toolchain supports ({CONFIG_VERSION})",
                self.version
            )));
        }
        self.version = CONFIG_VERSION;
        Ok(())
    }

    pub fn validate(&self) -> Result<()> {
        for (name, provider) in &self.providers {
            let kind = provider.kind()?;
            if provider.base_url.is_none() && kind.default_base_url().is_none() {
                return Err(AiError::Config(format!(
                    "provider `{name}` requires base_url"
                )));
            }
        }
        for (alias, model) in &self.models {
            if !self.providers.contains_key(&model.provider) {
                return Err(AiError::Config(format!(
                    "model `{alias}` references unknown provider `{}`",
                    model.provider
                )));
            }
        }
        Ok(())
    }

    pub fn is_configured(&self) -> bool {
        self.enabled && !self.providers.is_empty() && !self.models.is_empty()
    }
}

#[cfg(test)]
mod tests {
    use super::is_local_url;

    #[test]
    fn only_this_computer_is_local() {
        for url in [
            "http://localhost:11434",
            "HTTP://LOCALHOST/v1",
            "http://[::1]:80",
        ] {
            assert!(is_local_url(url), "{url}");
        }
        for url in [
            "http://localhost.example.com",
            "http://127.0.0.1.example.com",
            "https://example.com/?next=http://localhost",
        ] {
            assert!(!is_local_url(url), "{url}");
        }
    }
}
