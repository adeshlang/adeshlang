//! OpenAI and OpenAI-compatible adapters.

use super::AiProvider;
use super::http::{HttpClient, join_url, map_reqwest, send_json, send_stream};
use super::sse::{LineBuffer, stream_error};
use crate::credentials::Secret;
use crate::error::Result;
use crate::types::*;
use async_trait::async_trait;
use futures_util::StreamExt;
use serde_json::{Value, json};

pub struct OpenAiProvider {
    pub id: String,
    pub base_url: String,
    pub api_key: Option<Secret>,
    pub local: bool,
    pub http: HttpClient,
    pub kind_label: String,
}

#[async_trait]
impl AiProvider for OpenAiProvider {
    fn id(&self) -> ProviderId {
        ProviderId::new(self.id.clone())
    }

    fn is_local(&self) -> bool {
        self.local
    }

    async fn capabilities(&self) -> Result<ProviderCapabilities> {
        Ok(ProviderCapabilities::openai_like())
    }

    async fn list_models(&self) -> Result<Vec<ModelInfo>> {
        let mut req = self.http.client().get(join_url(&self.base_url, "models"));
        if let Some(key) = &self.api_key {
            req = req.bearer_auth(key.expose());
        }
        let value = send_json(&self.http, &self.id, self.local, req).await?;
        let mut models = Vec::new();
        if let Some(arr) = value.get("data").and_then(|v| v.as_array()) {
            for item in arr {
                if let Some(id) = item.get("id").and_then(|v| v.as_str()) {
                    models.push(ModelInfo {
                        id: id.to_string(),
                        provider: self.id.clone(),
                        display_name: Some(id.to_string()),
                        context_window: None,
                        owned_by: item
                            .get("owned_by")
                            .and_then(|v| v.as_str())
                            .map(str::to_string),
                    });
                }
            }
        }
        Ok(models)
    }

    async fn chat(&self, request: ChatRequest) -> Result<ChatResponse> {
        let body = openai_body(&request, false, &self.kind_label);
        let mut req = self
            .http
            .client()
            .post(join_url(&self.base_url, "chat/completions"))
            .json(&body);
        if let Some(key) = &self.api_key {
            req = req.bearer_auth(key.expose());
        }
        let value = send_json(&self.http, &self.id, self.local, req).await?;
        parse_openai_chat(&self.id, &request.model, &value)
    }

    async fn stream(
        &self,
        request: ChatRequest,
        on_chunk: &mut (dyn FnMut(StreamChunk) + Send),
    ) -> Result<ChatResponse> {
        let body = openai_body(&request, true, &self.kind_label);
        let mut req = self
            .http
            .client()
            .post(join_url(&self.base_url, "chat/completions"))
            .json(&body);
        if let Some(key) = &self.api_key {
            req = req.bearer_auth(key.expose());
        }
        let response = send_stream(&self.http, &self.id, self.local, req).await?;
        let mut stream = response.bytes_stream();
        let mut buffer = LineBuffer::default();
        let mut finish_reason = None;
        let mut content = String::new();
        let mut usage = TokenUsage::default();
        let mut tool_acc: Vec<ToolCall> = Vec::new();
        while let Some(item) = stream.next().await {
            let bytes = item.map_err(|e| map_reqwest(&self.id, e))?;
            buffer.push(&bytes);
            for data in buffer.sse_data() {
                if data == "[DONE]" {
                    on_chunk(StreamChunk {
                        delta: String::new(),
                        tool_calls: tool_acc.clone(),
                        done: true,
                        usage: Some(usage.clone()),
                    });
                    return Ok(ChatResponse {
                        content,
                        tool_calls: tool_acc,
                        usage,
                        provider: self.id.clone(),
                        model: request.model.clone(),
                        finish_reason,
                    });
                }
                let value: Value = serde_json::from_str(&data).unwrap_or(Value::Null);
                stream_error(&self.id, &value)?;
                if let Some(reason) = value
                    .pointer("/choices/0/finish_reason")
                    .and_then(|v| v.as_str())
                {
                    finish_reason = Some(reason.to_string());
                }
                if let Some(delta) = value
                    .pointer("/choices/0/delta/content")
                    .and_then(|v| v.as_str())
                {
                    content.push_str(delta);
                    on_chunk(StreamChunk {
                        delta: delta.to_string(),
                        tool_calls: Vec::new(),
                        done: false,
                        usage: None,
                    });
                }
                if let Some(calls) = value
                    .pointer("/choices/0/delta/tool_calls")
                    .and_then(|v| v.as_array())
                {
                    assemble_stream_tool_calls(&mut tool_acc, calls);
                    on_chunk(StreamChunk {
                        delta: String::new(),
                        tool_calls: tool_acc.clone(),
                        done: false,
                        usage: None,
                    });
                }
                if let Some(u) = value.get("usage").filter(|u| !u.is_null()) {
                    usage = parse_usage(u);
                }
            }
        }
        Ok(ChatResponse {
            content,
            tool_calls: tool_acc,
            usage,
            provider: self.id.clone(),
            model: request.model,
            finish_reason,
        })
    }

    async fn embed(&self, request: EmbeddingRequest) -> Result<EmbeddingResponse> {
        let mut req = self
            .http
            .client()
            .post(join_url(&self.base_url, "embeddings"))
            .json(&json!({
                "model": request.model,
                "input": request.inputs,
            }));
        if let Some(key) = &self.api_key {
            req = req.bearer_auth(key.expose());
        }
        let value = send_json(&self.http, &self.id, self.local, req).await?;
        let mut vectors = Vec::new();
        if let Some(arr) = value.get("data").and_then(|v| v.as_array()) {
            for item in arr {
                let vec = item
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
        }
        Ok(EmbeddingResponse {
            vectors,
            provider: self.id.clone(),
            model: request.model,
        })
    }
}

fn openai_body(request: &ChatRequest, stream: bool, kind: &str) -> Value {
    let messages: Vec<Value> = request
        .messages
        .iter()
        .map(|m| {
            json!({
                "role": match m.role {
                    Role::System => "system",
                    Role::User => "user",
                    Role::Assistant => "assistant",
                    Role::Tool => "tool",
                },
                "content": m.content,
            })
        })
        .collect();
    let mut body = json!({
        "model": request.model,
        "messages": messages,
        "stream": stream,
    });
    if let Some(t) = request.temperature {
        body["temperature"] = json!(t);
    }
    if let Some(max) = request.max_tokens {
        // OpenAI's newer models refuse `max_tokens`; other servers know only that.
        let name = if kind == "openai" {
            "max_completion_tokens"
        } else {
            "max_tokens"
        };
        body[name] = json!(max);
    }
    if stream && kind == "openai" {
        body["stream_options"] = json!({"include_usage": true});
    }
    if request.json_mode {
        body["response_format"] = json!({"type": "json_object"});
    }
    if !request.tools.is_empty() {
        body["tools"] = json!(
            request
                .tools
                .iter()
                .map(|t| json!({
                    "type": "function",
                    "function": {
                        "name": t.name,
                        "description": t.description,
                        "parameters": t.parameters,
                    }
                }))
                .collect::<Vec<_>>()
        );
    }
    body
}

fn assemble_stream_tool_calls(acc: &mut Vec<ToolCall>, deltas: &[Value]) {
    for item in deltas {
        let index = item.get("index").and_then(|v| v.as_u64()).unwrap_or(0) as usize;
        while acc.len() <= index {
            acc.push(ToolCall {
                id: String::new(),
                name: String::new(),
                arguments: String::new(),
            });
        }
        if let Some(id) = item.get("id").and_then(|v| v.as_str()) {
            acc[index].id = id.to_string();
        }
        if let Some(name) = item.pointer("/function/name").and_then(|v| v.as_str()) {
            acc[index].name.push_str(name);
        }
        if let Some(arguments) = item.pointer("/function/arguments").and_then(|v| v.as_str()) {
            acc[index].arguments.push_str(arguments);
        }
    }
}

fn parse_openai_chat(provider: &str, model: &str, value: &Value) -> Result<ChatResponse> {
    let content = value
        .pointer("/choices/0/message/content")
        .and_then(|v| v.as_str())
        .unwrap_or("")
        .to_string();
    let mut tool_calls = Vec::new();
    if let Some(arr) = value
        .pointer("/choices/0/message/tool_calls")
        .and_then(|v| v.as_array())
    {
        for item in arr {
            tool_calls.push(ToolCall {
                id: item
                    .get("id")
                    .and_then(|v| v.as_str())
                    .unwrap_or("")
                    .to_string(),
                name: item
                    .pointer("/function/name")
                    .and_then(|v| v.as_str())
                    .unwrap_or("")
                    .to_string(),
                arguments: item
                    .pointer("/function/arguments")
                    .and_then(|v| v.as_str())
                    .unwrap_or("{}")
                    .to_string(),
            });
        }
    }
    let usage = value.get("usage").map(parse_usage).unwrap_or_default();
    Ok(ChatResponse {
        content,
        tool_calls,
        usage,
        provider: provider.to_string(),
        model: model.to_string(),
        finish_reason: value
            .pointer("/choices/0/finish_reason")
            .and_then(|v| v.as_str())
            .map(str::to_string),
    })
}

fn parse_usage(value: &Value) -> TokenUsage {
    TokenUsage {
        prompt_tokens: value
            .get("prompt_tokens")
            .and_then(|v| v.as_u64())
            .map(|n| n as u32),
        completion_tokens: value
            .get("completion_tokens")
            .and_then(|v| v.as_u64())
            .map(|n| n as u32),
        total_tokens: value
            .get("total_tokens")
            .and_then(|v| v.as_u64())
            .map(|n| n as u32),
    }
}
