//! Provider abstraction and registry construction.

pub mod anthropic;
pub mod gemini;
pub mod http;
pub mod ollama;
pub mod openai;
pub mod sse;

use crate::config::{AiConfig, ProviderConfig};
use crate::credentials::resolve_api_key;
use crate::error::{AiError, Result};
use crate::paths::AdiPaths;
use crate::types::*;
use anthropic::AnthropicProvider;
use async_trait::async_trait;
use gemini::GeminiProvider;
use http::HttpClient;
use ollama::OllamaProvider;
use openai::OpenAiProvider;
use std::collections::BTreeMap;
use std::sync::Arc;

#[async_trait]
pub trait AiProvider: Send + Sync {
    fn id(&self) -> ProviderId;
    fn is_local(&self) -> bool;
    async fn capabilities(&self) -> Result<ProviderCapabilities>;
    async fn list_models(&self) -> Result<Vec<ModelInfo>>;
    async fn chat(&self, request: ChatRequest) -> Result<ChatResponse>;
    async fn stream(
        &self,
        request: ChatRequest,
        on_chunk: &mut (dyn FnMut(StreamChunk) + Send),
    ) -> Result<ChatResponse>;
    async fn embed(&self, request: EmbeddingRequest) -> Result<EmbeddingResponse>;

    async fn test_connection(&self) -> Result<String> {
        match self.list_models().await {
            Ok(models) => Ok(format!("connected; discovered {} model(s)", models.len())),
            Err(_) => {
                let response = self
                    .chat(ChatRequest::new(
                        "ping",
                        vec![ChatMessage::user("Reply with the word pong.")],
                    ))
                    .await?;
                Ok(format!(
                    "connected; chat responded with {} character(s)",
                    response.content.len()
                ))
            }
        }
    }
}

pub struct ProviderRegistry {
    providers: BTreeMap<String, Arc<dyn AiProvider>>,
}

impl ProviderRegistry {
    pub fn new() -> Self {
        Self {
            providers: BTreeMap::new(),
        }
    }

    pub fn insert(&mut self, provider: Arc<dyn AiProvider>) {
        self.providers
            .insert(provider.id().as_str().to_string(), provider);
    }

    pub fn get(&self, id: &str) -> Result<Arc<dyn AiProvider>> {
        self.providers
            .get(id)
            .cloned()
            .ok_or_else(|| AiError::Config(format!("provider `{id}` is not registered")))
    }

    pub fn ids(&self) -> Vec<String> {
        self.providers.keys().cloned().collect()
    }

    pub fn from_config(paths: &AdiPaths, config: &AiConfig) -> Result<Self> {
        let mut registry = Self::new();
        for (id, cfg) in &config.providers {
            registry.insert(build_provider(paths, config.mode, id, cfg)?);
        }
        Ok(registry)
    }
}

impl Default for ProviderRegistry {
    fn default() -> Self {
        Self::new()
    }
}

pub fn build_provider(
    paths: &AdiPaths,
    mode: AiMode,
    id: &str,
    cfg: &ProviderConfig,
) -> Result<Arc<dyn AiProvider>> {
    let kind = cfg.kind()?;
    let local = cfg.is_local();
    if mode.local_only() && !local {
        // Still construct the provider so listing/config works, but HTTP calls
        // will be refused by HttpClient::ensure_allowed.
    }
    let http = HttpClient::new(mode, cfg.timeout_ms)?;
    let base = cfg
        .base_url
        .clone()
        .or_else(|| kind.default_base_url().map(str::to_string))
        .ok_or_else(|| AiError::Config(format!("provider `{id}` requires base_url")))?;

    match kind {
        ProviderKind::Anthropic => {
            let key = crate::credentials::require_key(paths, id, cfg)?;
            Ok(Arc::new(AnthropicProvider {
                id: id.to_string(),
                base_url: base,
                api_key: key,
                local,
                http,
            }))
        }
        ProviderKind::Gemini => {
            let key = crate::credentials::require_key(paths, id, cfg)?;
            Ok(Arc::new(GeminiProvider {
                id: id.to_string(),
                base_url: base,
                api_key: key,
                local,
                http,
            }))
        }
        ProviderKind::Ollama => Ok(Arc::new(OllamaProvider {
            id: id.to_string(),
            base_url: base,
            local: true,
            http,
        })),
        ProviderKind::Openai
        | ProviderKind::OpenaiCompatible
        | ProviderKind::Vllm
        | ProviderKind::Lmstudio
        | ProviderKind::LlamaCpp
        | ProviderKind::Local => {
            let api_key = resolve_api_key(paths, id, cfg)?;
            if matches!(kind, ProviderKind::Openai) && api_key.is_none() {
                return Err(AiError::Auth(id.to_string()));
            }
            Ok(Arc::new(OpenAiProvider {
                id: id.to_string(),
                base_url: base,
                api_key,
                local,
                http,
                kind_label: kind.as_str().to_string(),
            }))
        }
    }
}
