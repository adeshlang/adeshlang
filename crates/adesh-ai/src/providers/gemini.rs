//! Google Gemini generateContent adapter.

use super::AiProvider;
use super::http::{HttpClient, join_url, send_json, send_stream};
use crate::credentials::Secret;
use crate::error::{AiError, Result};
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
        let url = format!(
            "{}?key={}",
            join_url(&self.base_url, "v1beta/models"),
            self.api_key.expose()
        );
        let req = self.http.client().get(url);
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
        let url = format!(
            "{}?key={}",
            join_url(
                &self.base_url,
                &format!("v1beta/models/{}:generateContent", request.model)
            ),
            self.api_key.expose()
        );
        let req = self.http.client().post(url).json(&gemini_body(&request));
        let value = send_json(&self.http, &self.id, self.local, req).await?;
        parse_gemini(&self.id, &request.model, &value)
    }

    async fn stream(
        &self,
        request: ChatRequest,
        on_chunk: &mut (dyn FnMut(StreamChunk) + Send),
    ) -> Result<ChatResponse> {
        let url = format!(
            "{}?alt=sse&key={}",
            join_url(
                &self.base_url,
                &format!("v1beta/models/{}:streamGenerateContent", request.model)
            ),
            self.api_key.expose()
        );
        let req = self.http.client().post(url).json(&gemini_body(&request));
        let response = send_stream(&self.http, &self.id, self.local, req).await?;
        let mut stream = response.bytes_stream();
        let mut buffer = String::new();
        let mut content = String::new();
        while let Some(item) = stream.next().await {
            let bytes = item.map_err(|e| AiError::Http(e.to_string()))?;
            buffer.push_str(&String::from_utf8_lossy(&bytes));
            for data in super::sse::parse_sse_data_lines(&mut buffer) {
                let value: Value = serde_json::from_str(&data).unwrap_or(Value::Null);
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
            usage: None,
        });
        Ok(ChatResponse {
            content,
            tool_calls: Vec::new(),
            usage: TokenUsage::default(),
            provider: self.id.clone(),
            model: request.model,
            finish_reason: Some("stop".into()),
        })
    }

    async fn embed(&self, request: EmbeddingRequest) -> Result<EmbeddingResponse> {
        let mut vectors = Vec::new();
        for input in &request.inputs {
            let url = format!(
                "{}?key={}",
                join_url(
                    &self.base_url,
                    &format!("v1beta/models/{}:embedContent", request.model)
                ),
                self.api_key.expose()
            );
            let req = self.http.client().post(url).json(&json!({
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
        body["generationConfig"] = json!({ "responseMimeType": "application/json" });
    }
    body
}

fn gemini_text(value: &Value) -> Option<String> {
    value
        .pointer("/candidates/0/content/parts/0/text")
        .and_then(|v| v.as_str())
        .map(str::to_string)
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
