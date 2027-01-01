//! Google Gemini generateContent adapter.

use super::AiProvider;
use super::http::{HttpClient, join_url, map_reqwest, send_json, send_stream};
use super::sse::{LineBuffer, stream_error};
use crate::credentials::Secret;
use crate::error::Result;
use crate::types::*;
use async_trait::async_trait;
use futures_util::StreamExt;
use serde_json::{Value, json};

pub struct GeminiProvider {
    pub id: String,
    pub base_url: String,
    pub api_key: Secret,
    pub local: bool,
    pub http: HttpClient,
}

#[async_trait]
impl AiProvider for GeminiProvider {
    fn id(&self) -> ProviderId {
        ProviderId::new(self.id.clone())
    }

    fn is_local(&self) -> bool {
        self.local
    }

    async fn capabilities(&self) -> Result<ProviderCapabilities> {
        Ok(ProviderCapabilities::gemini())
    }

    async fn list_models(&self) -> Result<Vec<ModelInfo>> {
        let url = join_url(&self.base_url, "v1beta/models");
        let req = self
            .http
            .client()
            .get(url)
            .header("x-goog-api-key", self.api_key.expose());
        let value = send_json(&self.http, &self.id, self.local, req).await?;
        let mut models = Vec::new();
        if let Some(arr) = value.get("models").and_then(|v| v.as_array()) {
            for item in arr {
                if let Some(name) = item.get("name").and_then(|v| v.as_str()) {
                    let id = name.rsplit('/').next().unwrap_or(name).to_string();
                    models.push(ModelInfo {
                        id,
                        provider: self.id.clone(),
                        display_name: item
                            .get("displayName")
                            .and_then(|v| v.as_str())
                            .map(str::to_string),
                        context_window: item
                            .get("inputTokenLimit")
                            .and_then(|v| v.as_u64())
                            .map(|n| n as u32),
                        owned_by: Some("google".into()),
                    });
                }
            }
        }
        Ok(models)
    }

    async fn chat(&self, request: ChatRequest) -> Result<ChatResponse> {
        let url = join_url(
            &self.base_url,
            &format!("v1beta/models/{}:generateContent", request.model),
        );
        let req = self
            .http
            .client()
            .post(url)
            .header("x-goog-api-key", self.api_key.expose())
            .json(&gemini_body(&request));
        let value = send_json(&self.http, &self.id, self.local, req).await?;
        parse_gemini(&self.id, &request.model, &value)
    }

    async fn stream(
        &self,
        request: ChatRequest,
        on_chunk: &mut (dyn FnMut(StreamChunk) + Send),
    ) -> Result<ChatResponse> {
        let url = format!(
            "{}?alt=sse",
            join_url(
                &self.base_url,
                &format!("v1beta/models/{}:streamGenerateContent", request.model)
            )
        );
        let req = self
            .http
            .client()
            .post(url)
            .header("x-goog-api-key", self.api_key.expose())
            .json(&gemini_body(&request));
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
                let chunk = parse_gemini(&self.id, &request.model, &value)?;
                if chunk.usage.prompt_tokens.is_some() {
                    usage = chunk.usage;
                }
                finish_reason = chunk.finish_reason.or(finish_reason);
                if let Some(text) = gemini_text(&value) {
                    content.push_str(&text);
                    on_chunk(StreamChunk {
                        delta: text,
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

    async fn embed(&self, request: EmbeddingRequest) -> Result<EmbeddingResponse> {
        let mut vectors = Vec::new();
        for input in &request.inputs {
            let url = join_url(
                &self.base_url,
                &format!("v1beta/models/{}:embedContent", request.model),
            );
            let req = self
                .http
                .client()
                .post(url)
                .header("x-goog-api-key", self.api_key.expose())
                .json(&json!({
                    "content": { "parts": [{ "text": input }] }
                }));
            let value = send_json(&self.http, &self.id, self.local, req).await?;
            let vec = value
                .pointer("/embedding/values")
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

fn gemini_body(request: &ChatRequest) -> Value {
    let mut contents = Vec::new();
    let mut system = String::new();
    for message in &request.messages {
        match message.role {
            Role::System => {
                if !system.is_empty() {
                    system.push('\n');
                }
                system.push_str(&message.content);
            }
            Role::User | Role::Tool => contents.push(json!({
                "role": "user",
                "parts": [{ "text": message.content }]
            })),
            Role::Assistant => contents.push(json!({
                "role": "model",
                "parts": [{ "text": message.content }]
            })),
        }
    }
    let mut body = json!({ "contents": contents });
    if !system.is_empty() {
        body["systemInstruction"] = json!({ "parts": [{ "text": system }] });
    }
    if request.json_mode {
        body["generationConfig"]["responseMimeType"] = json!("application/json");
    }
    if let Some(temperature) = request.temperature {
        body["generationConfig"]["temperature"] = json!(temperature);
    }
    if let Some(max) = request.max_tokens {
        body["generationConfig"]["maxOutputTokens"] = json!(max);
    }
    body
}

fn gemini_text(value: &Value) -> Option<String> {
    let parts = value
        .pointer("/candidates/0/content/parts")
        .and_then(|v| v.as_array())?;
    Some(
        parts
            .iter()
            .filter_map(|part| part.get("text")?.as_str())
            .collect(),
    )
}

fn parse_gemini(provider: &str, model: &str, value: &Value) -> Result<ChatResponse> {
    let content = gemini_text(value).unwrap_or_default();
    let usage = TokenUsage {
        prompt_tokens: value
            .pointer("/usageMetadata/promptTokenCount")
            .and_then(|v| v.as_u64())
            .map(|n| n as u32),
        completion_tokens: value
            .pointer("/usageMetadata/candidatesTokenCount")
            .and_then(|v| v.as_u64())
            .map(|n| n as u32),
        total_tokens: value
            .pointer("/usageMetadata/totalTokenCount")
            .and_then(|v| v.as_u64())
            .map(|n| n as u32),
    };
    Ok(ChatResponse {
        content,
        tool_calls: Vec::new(),
        usage,
        provider: provider.to_string(),
        model: model.to_string(),
        finish_reason: value
            .pointer("/candidates/0/finishReason")
            .and_then(|v| v.as_str())
            .map(str::to_string),
    })
}
