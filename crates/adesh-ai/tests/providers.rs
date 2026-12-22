use adesh_ai::providers::AiProvider;
use adesh_ai::providers::http::HttpClient;
use adesh_ai::providers::ollama::OllamaProvider;
use adesh_ai::providers::openai::OpenAiProvider;
use adesh_ai::types::{AiMode, ChatMessage, ChatRequest};
use std::io::{Read, Write};
use std::net::TcpListener;
use std::sync::{Arc, Mutex};
use std::thread;

type MockHandler = Arc<dyn Fn(&str) -> (u16, String) + Send + Sync>;

fn spawn_mock(handler: MockHandler) -> String {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let addr = listener.local_addr().unwrap();
    thread::spawn(move || {
        for stream in listener.incoming().take(8) {
            let mut stream = stream.unwrap();
            let mut buf = [0u8; 8192];
            let n = stream.read(&mut buf).unwrap_or(0);
            let req = String::from_utf8_lossy(&buf[..n]).to_string();
            let (status, body) = handler(&req);
            let response = format!(
                "HTTP/1.1 {status} OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                body.len()
            );
            let _ = stream.write_all(response.as_bytes());
        }
    });
    format!("http://{addr}")
}

#[tokio::test]
async fn openai_compatible_chat_parses_response() {
    let last = Arc::new(Mutex::new(String::new()));
    let last2 = last.clone();
    let base = spawn_mock(Arc::new(move |req| {
        *last2.lock().unwrap() = req.to_string();
        (
            200,
            r#"{"choices":[{"message":{"content":"fn add(a: i64, b: i64): i64 { return a + b; }"},"finish_reason":"stop"}],"usage":{"prompt_tokens":3,"completion_tokens":5,"total_tokens":8}}"#
                .into(),
        )
    }));
    let provider = OpenAiProvider {
        id: "local".into(),
        base_url: format!("{base}/v1"),
        api_key: None,
        local: true,
        http: HttpClient::new(AiMode::Local, 5_000).unwrap(),
        kind_label: "openai-compatible".into(),
    };
    let response = provider
        .chat(ChatRequest::new(
            "coder",
            vec![ChatMessage::user("write add")],
        ))
        .await
        .unwrap();
    assert!(response.content.contains("fn add"));
    assert_eq!(response.usage.total_tokens, Some(8));
}

#[tokio::test]
async fn ollama_lists_models() {
    let base = spawn_mock(Arc::new(|req| {
        if req.contains("/api/tags") {
            (200, r#"{"models":[{"name":"llama3"}]}"#.into())
        } else {
            (200, r#"{"message":{"content":"ok"},"done":true}"#.into())
        }
    }));
    let provider = OllamaProvider {
        id: "ollama".into(),
        base_url: base,
        local: true,
        http: HttpClient::new(AiMode::Local, 5_000).unwrap(),
    };
    let models = provider.list_models().await.unwrap();
    assert_eq!(models[0].id, "llama3");
}

#[tokio::test]
async fn auth_failure_is_normalized() {
    let base = spawn_mock(Arc::new(|_| (401, r#"{"error":"nope"}"#.into())));
    let provider = OpenAiProvider {
        id: "openai".into(),
        base_url: format!("{base}/v1"),
        api_key: None,
        local: false,
        http: HttpClient::new(AiMode::Auto, 5_000).unwrap(),
        kind_label: "openai".into(),
    };
    let err = provider
        .chat(ChatRequest::new("gpt", vec![ChatMessage::user("hi")]))
        .await
        .unwrap_err();
    assert!(err.to_string().contains("authentication"));
}

#[tokio::test]
async fn local_mode_refuses_cloud_http() {
    let provider = OpenAiProvider {
        id: "openai".into(),
        base_url: "https://api.openai.com/v1".into(),
        api_key: None,
        local: false,
        http: HttpClient::new(AiMode::Local, 5_000).unwrap(),
        kind_label: "openai".into(),
    };
    let err = provider
        .chat(ChatRequest::new("gpt", vec![ChatMessage::user("hi")]))
        .await
        .unwrap_err();
    assert!(err.to_string().contains("local mode"));
}

#[tokio::test]
async fn offline_mode_refuses_network() {
    let provider = OllamaProvider {
        id: "ollama".into(),
        base_url: "http://127.0.0.1:9".into(),
        local: true,
        http: HttpClient::new(AiMode::Offline, 5_000).unwrap(),
    };
    let err = provider.list_models().await.unwrap_err();
    assert!(err.to_string().contains("offline"));
}
