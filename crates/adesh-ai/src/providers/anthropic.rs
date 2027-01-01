//! Anthropic Messages API adapter.

use super::AiProvider;
use super::http::{HttpClient, join_url, map_reqwest, send_json, send_stream};
use super::sse::{LineBuffer, stream_error};
use crate::credentials::Secret;
use crate::error::{AiError, Result};
use crate::types::*;
use async_trait::async_trait;
use futures_util::StreamExt;
use serde_json::{Value, json};

pub struct AnthropicProvider {
    pub id: String,
    pub base_url: String,
    pub api_key: Secret,
    pub local: bool,
    pub http: HttpClient,
}

#[async_trait]
impl AiProvider for AnthropicProvider {
    fn id(&self) -> ProviderId {
        ProviderId::new(self.id.clone())
    }

    fn is_local(&self) -> bool {
        self.local
    }

    async fn capabilities(&self) -> Result<ProviderCapabilities> {
        Ok(ProviderCapabilities::anthropic())
    }

    async fn list_models(&self) -> Result<Vec<ModelInfo>> {
        let req = self
            .http
            .client()
            .get(join_url(&self.base_url, "v1/models"))
            .header("x-api-key", self.api_key.expose())
            .header("anthropic-version", "2023-06-01");
        let value = send_json(&self.http, &self.id, self.local, req).await?;
        let mut models = Vec::new();
        if let Some(arr) = value.get("data").and_then(|v| v.as_array()) {
            for item in arr {
                if let Some(id) = item.get("id").and_then(|v| v.as_str()) {
                    models.push(ModelInfo {
                        id: id.to_string(),
                        provider: self.id.clone(),
                        display_name: item
                            .get("display_name")
                            .and_then(|v| v.as_str())
                            .map(str::to_string),
                        context_window: None,
                        owned_by: Some("anthropic".into()),
                    });
                }
            }
        }
        Ok(models)
    }

    async fn chat(&self, request: ChatRequest) -> Result<ChatResponse> {
        let body = anthropic_body(&request, false);
        let req = self
            .http
            .client()
            .post(join_url(&self.base_url, "v1/messages"))
            .header("x-api-key", self.api_key.expose())
            .header("anthropic-version", "2023-06-01")
            .json(&body);
        let value = send_json(&self.http, &self.id, self.local, req).await?;
        parse_anthropic(&self.id, &request.model, &value)
    }

    async fn stream(
        &self,
        request: ChatRequest,
        on_chunk: &mut (dyn FnMut(StreamChunk) + Send),
    ) -> Result<ChatResponse> {
        let body = anthropic_body(&request, true);
        let req = self
            .http
            .client()
            .post(join_url(&self.base_url, "v1/messages"))
            .header("x-api-key", self.api_key.expose())
            .header("anthropic-version", "2023-06-01")
            .json(&body);
        let response = send_stream(&self.http, &self.id, self.local, req).await?;
        let mut stream = response.bytes_stream();
        let mut buffer = LineBuffer::default();
        let mut usage = TokenUsage::default();
        let mut finish_reason = None;
        let mut content = String::new();
        while let Some(item) = stream.next().await {
            let bytes = item.map_err(|e| map_reqwest(&self.id, e))?;
            buffer.push(&bytes);
            for data in buffer.sse_data() {
                let value: Value = serde_json::from_str(&data).unwrap_or(Value::Null);
                stream_error(&self.id, &value)?;
                let count = |path: &str| {
                    value
                        .pointer(path)
                        .and_then(|v| v.as_u64())
                        .map(|n| n as u32)
                };
                usage.prompt_tokens = count("/message/usage/input_tokens").or(usage.prompt_tokens);
                usage.completion_tokens = count("/usage/output_tokens").or(usage.completion_tokens);
                if let Some(reason) = value.pointer("/delta/stop_reason").and_then(|v| v.as_str()) {
                    finish_reason = Some(reason.to_string());
                }
                if value.get("type").and_then(|v| v.as_str()) == Some("content_block_delta")
                    && let Some(delta) = value.pointer("/delta/text").and_then(|v| v.as_str())
                {
                    content.push_str(delta);
                    on_chunk(StreamChunk {
                        delta: delta.to_string(),
                        tool_calls: Vec::new(),
                        done: false,
                        usage: None,
                    });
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

    async fn embed(&self, _request: EmbeddingRequest) -> Result<EmbeddingResponse> {
        Err(AiError::provider(
            &self.id,
            "Anthropic does not expose an embeddings API through this adapter",
        ))
    }
}

fn anthropic_body(request: &ChatRequest, stream: bool) -> Value {
    let mut system = String::new();
    let mut messages = Vec::new();
    for message in &request.messages {
        match message.role {
            Role::System => {
                if !system.is_empty() {
                    system.push('\n');
                }
                system.push_str(&message.content);
            }
            Role::User | Role::Tool => messages.push(json!({
                "role": "user",
                "content": message.content,
            })),
            Role::Assistant => messages.push(json!({
                "role": "assistant",
                "content": message.content,
            })),
        }
    }
    let mut body = json!({
        "model": request.model,
        "messages": messages,
        "max_tokens": request.max_tokens.unwrap_or(4096),
        "stream": stream,
    });
    if let Some(temperature) = request.temperature {
        // This API stops at 1, where others accept up to 2.
        body["temperature"] = json!(temperature.min(1.0));
    }
    if !system.is_empty() {
        body["system"] = json!(system);
    }
    if !request.tools.is_empty() {
        body["tools"] = json!(
            request
                .tools
                .iter()
                .map(|t| json!({
                    "name": t.name,
                    "description": t.description,
                    "input_schema": t.parameters,
                }))
                .collect::<Vec<_>>()
        );
    }
    body
}

fn parse_anthropic(provider: &str, model: &str, value: &Value) -> Result<ChatResponse> {
    let mut content = String::new();
    let mut tool_calls = Vec::new();
    if let Some(arr) = value.get("content").and_then(|v| v.as_array()) {
        for item in arr {
            match item.get("type").and_then(|v| v.as_str()) {
                Some("text") => {
                    if let Some(text) = item.get("text").and_then(|v| v.as_str()) {
                        content.push_str(text);
                    }
                }
                Some("tool_use") => tool_calls.push(ToolCall {
                    id: item
                        .get("id")
                        .and_then(|v| v.as_str())
                        .unwrap_or("")
                        .to_string(),
                    name: item
                        .get("name")
                        .and_then(|v| v.as_str())
                        .unwrap_or("")
                        .to_string(),
                    arguments: item.get("input").cloned().unwrap_or(json!({})).to_string(),
                }),
                _ => {}
            }
        }
    }
    let usage = TokenUsage {
        prompt_tokens: value
            .pointer("/usage/input_tokens")
            .and_then(|v| v.as_u64())
            .map(|n| n as u32),
        completion_tokens: value
            .pointer("/usage/output_tokens")
            .and_then(|v| v.as_u64())
            .map(|n| n as u32),
        total_tokens: None,
    };
    Ok(ChatResponse {
        content,
        tool_calls,
        usage,
        provider: provider.to_string(),
        model: model.to_string(),
        finish_reason: value
            .get("stop_reason")
            .and_then(|v| v.as_str())
            .map(str::to_string),
    })
}
