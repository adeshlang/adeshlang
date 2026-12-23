//! Ollama native HTTP adapter.

use super::AiProvider;
use super::http::{HttpClient, join_url, send_json, send_stream};
use crate::error::{AiError, Result};
use crate::types::*;
use async_trait::async_trait;
use futures_util::StreamExt;
use serde_json::{Value, json};

pub struct OllamaProvider {
    pub id: String,
    pub base_url: String,
    pub local: bool,
    pub http: HttpClient,
}

#[async_trait]
impl AiProvider for OllamaProvider {
    fn id(&self) -> ProviderId {
        ProviderId::new(self.id.clone())
    }

    fn is_local(&self) -> bool {
        self.local
    }

    async fn capabilities(&self) -> Result<ProviderCapabilities> {
        Ok(ProviderCapabilities::ollama())
    }

    async fn list_models(&self) -> Result<Vec<ModelInfo>> {
        let req = self.http.client().get(join_url(&self.base_url, "api/tags"));
        let value = send_json(&self.http, &self.id, self.local, req).await?;
        let mut models = Vec::new();
        if let Some(arr) = value.get("models").and_then(|v| v.as_array()) {
            for item in arr {
                if let Some(name) = item.get("name").and_then(|v| v.as_str()) {
                    models.push(ModelInfo {
                        id: name.to_string(),
                        provider: self.id.clone(),
                        display_name: Some(name.to_string()),
                        context_window: None,
                        owned_by: Some("ollama".into()),
                    });
                }
            }
        }
        Ok(models)
    }

    async fn chat(&self, request: ChatRequest) -> Result<ChatResponse> {
        let req = self
            .http
            .client()
            .post(join_url(&self.base_url, "api/chat"))
            .json(&ollama_body(&request, false));
        let value = send_json(&self.http, &self.id, self.local, req).await?;
        parse_ollama(&self.id, &request.model, &value)
    }

    async fn stream(
        &self,
        request: ChatRequest,
        on_chunk: &mut (dyn FnMut(StreamChunk) + Send),
    ) -> Result<ChatResponse> {
        let req = self
            .http
            .client()
            .post(join_url(&self.base_url, "api/chat"))
            .json(&ollama_body(&request, true));
        let response = send_stream(&self.http, &self.id, self.local, req).await?;
        let mut stream = response.bytes_stream();
        let mut buffer = String::new();
        let mut content = String::new();
        let mut usage = TokenUsage::default();
        while let Some(item) = stream.next().await {
            let bytes = item.map_err(|e| AiError::Http(e.to_string()))?;
            buffer.push_str(&String::from_utf8_lossy(&bytes));
            while let Some(idx) = buffer.find('\n') {
                let line = buffer[..idx].trim().to_string();
                buffer.drain(..=idx);
                if line.is_empty() {
                    continue;
                }
                let value: Value = serde_json::from_str(&line).unwrap_or(Value::Null);
                if let Some(delta) = value.pointer("/message/content").and_then(|v| v.as_str()) {
                    content.push_str(delta);
                    on_chunk(StreamChunk {
                        delta: delta.to_string(),
                        tool_calls: Vec::new(),
                        done: false,
                        usage: None,
                    });
                }
                if value.get("done").and_then(|v| v.as_bool()) == Some(true) {
                    usage = TokenUsage {
                        prompt_tokens: value
                            .get("prompt_eval_count")
                            .and_then(|v| v.as_u64())
                            .map(|n| n as u32),
                        completion_tokens: value
                            .get("eval_count")
                            .and_then(|v| v.as_u64())
                            .map(|n| n as u32),
                        total_tokens: None,
                    };
                }
            }
        }
        on_chunk(StreamChunk {
            delta: String::new(),
            tool_calls: Vec::new(),
            done: true,
            usage: Some(usage.clone()),
        });
        Ok(ChatResponse {
            content,
            tool_calls: Vec::new(),
            usage,
            provider: self.id.clone(),
            model: request.model,
            finish_reason: Some("stop".into()),
        })
    }

    async fn embed(&self, request: EmbeddingRequest) -> Result<EmbeddingResponse> {
        let mut vectors = Vec::new();
        for input in &request.inputs {
            let req = self
                .http
                .client()
                .post(join_url(&self.base_url, "api/embeddings"))
                .json(&json!({
                    "model": request.model,
                    "prompt": input,
                }));
            let value = send_json(&self.http, &self.id, self.local, req).await?;
            let vec = value
                .get("embedding")
                .and_then(|v| v.as_array())
                .map(|nums| {
                    nums.iter()
                        .filter_map(|n| n.as_f64().map(|f| f as f32))
                        .collect::<Vec<_>>()
                })
                .unwrap_or_default();
            vectors.push(vec);
        }
        Ok(EmbeddingResponse {
            vectors,
            provider: self.id.clone(),
            model: request.model,
        })
    }
}

fn ollama_body(request: &ChatRequest, stream: bool) -> Value {
    json!({
        "model": request.model,
        "stream": stream,
        "messages": request.messages.iter().map(|m| json!({
            "role": match m.role {
                Role::System => "system",
                Role::User => "user",
                Role::Assistant => "assistant",
                Role::Tool => "tool",
            },
            "content": m.content,
        })).collect::<Vec<_>>(),
    })
}

fn parse_ollama(provider: &str, model: &str, value: &Value) -> Result<ChatResponse> {
    let content = value
        .pointer("/message/content")
        .and_then(|v| v.as_str())
        .unwrap_or("")
        .to_string();
    Ok(ChatResponse {
        content,
        tool_calls: Vec::new(),
        usage: TokenUsage {
            prompt_tokens: value
                .get("prompt_eval_count")
                .and_then(|v| v.as_u64())
                .map(|n| n as u32),
            completion_tokens: value
                .get("eval_count")
                .and_then(|v| v.as_u64())
                .map(|n| n as u32),
            total_tokens: None,
        },
        provider: provider.to_string(),
        model: model.to_string(),
        finish_reason: Some("stop".into()),
    })
}
