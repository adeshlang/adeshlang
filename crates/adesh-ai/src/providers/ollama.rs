//! Ollama native HTTP adapter.

use super::AiProvider;
use super::http::{HttpClient, join_url, map_reqwest, send_json, send_stream};
use super::sse::{LineBuffer, stream_error};
use crate::error::Result;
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
        let mut buffer = LineBuffer::default();
        let mut finish_reason = None;
        let mut content = String::new();
        let mut usage = TokenUsage::default();
        while let Some(item) = stream.next().await {
            let bytes = item.map_err(|e| map_reqwest(&self.id, e))?;
            buffer.push(&bytes);
            for line in buffer.lines() {
                let value: Value = serde_json::from_str(&line).unwrap_or(Value::Null);
                stream_error(&self.id, &value)?;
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
                    finish_reason = value
                        .get("done_reason")
                        .and_then(|v| v.as_str())
                        .map(str::to_string);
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
            finish_reason,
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
    let mut body = json!({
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
    });
    if let Some(temperature) = request.temperature {
        body["options"]["temperature"] = json!(temperature);
    }
    if let Some(max) = request.max_tokens {
        body["options"]["num_predict"] = json!(max);
        // Ollama drops the start of a conversation that outgrows its window, and
        // the instructions are at the start.
        let prompt: usize = request.messages.iter().map(|m| m.content.len()).sum();
        let needed = prompt / 3 + max as usize;
        if needed > 4_096 {
            body["options"]["num_ctx"] = json!(needed.next_power_of_two());
        }
    }
    body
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
