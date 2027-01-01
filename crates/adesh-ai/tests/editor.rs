//! The editor interface against a provider that runs inside the test.

use adesh_ai::AdiRuntime;
use adesh_ai::compiler::StaticCompilerHost;
use adesh_ai::editor::{Attachment, ConnectRequest, TurnEvent, TurnRequest, connect, state, turn};
use adesh_ai::paths::AdiPaths;
use adesh_ai::sessions;
use adesh_ai::types::Role;
use serde_json::{Value, json};
use std::io::{Read, Write};
use std::net::TcpListener;
use std::sync::{Arc, Mutex};

struct Server {
    url: String,
    bodies: Arc<Mutex<Vec<Value>>>,
}

/// Answers each request in turn with (status, body).
fn serve(answers: Vec<(u16, String)>) -> Server {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let url = format!("http://{}/v1", listener.local_addr().unwrap());
    let bodies = Arc::new(Mutex::new(Vec::new()));
    let seen = bodies.clone();
    std::thread::spawn(move || {
        for (status, body) in answers {
            let (mut stream, _) = listener.accept().unwrap();
            let mut request = Vec::new();
            let mut chunk = [0; 4096];
            loop {
                let n = stream.read(&mut chunk).unwrap();
                request.extend_from_slice(&chunk[..n]);
                let text = String::from_utf8_lossy(&request);
                let Some((head, rest)) = text.split_once("\r\n\r\n") else {
                    continue;
                };
                let length = head
                    .lines()
                    .find_map(|l| {
                        l.to_ascii_lowercase()
                            .strip_prefix("content-length: ")?
                            .parse()
                            .ok()
                    })
                    .unwrap_or(0);
                if rest.len() >= length {
                    seen.lock()
                        .unwrap()
                        .push(serde_json::from_str(rest).unwrap_or(Value::Null));
                    break;
                }
            }
            let head = format!("HTTP/1.1 {status} X\r\nConnection: close\r\n\r\n");
            stream.write_all(head.as_bytes()).unwrap();
            stream.write_all(body.as_bytes()).unwrap();
        }
    });
    Server { url, bodies }
}

fn models() -> (u16, String) {
    (200, r#"{"data":[{"id":"coder"},{"id":"other"}]}"#.into())
}

fn answer(words: &[&str], finish: &str) -> (u16, String) {
    let mut body = String::new();
    for word in words {
        let event = json!({"choices": [{"delta": {"content": word}}]});
        body.push_str(&format!("data: {event}\n\n"));
    }
    let last = json!({
        "choices": [{"delta": {}, "finish_reason": finish}],
        "usage": {"prompt_tokens": 7, "completion_tokens": 2}
    });
    body.push_str(&format!("data: {last}\n\ndata: [DONE]\n\n"));
    (200, body)
}

struct Setup {
    runtime: AdiRuntime,
    _home: tempfile::TempDir,
    _project: tempfile::TempDir,
}

fn setup() -> Setup {
    let home = tempfile::tempdir().unwrap();
    let project = tempfile::tempdir().unwrap();
    let paths = AdiPaths::from_home(home.path().to_path_buf()).unwrap();
    let runtime = AdiRuntime::open_at(
        Arc::new(StaticCompilerHost),
        paths,
        project.path().to_path_buf(),
    )
    .unwrap();
    Setup {
        runtime,
        _home: home,
        _project: project,
    }
}

fn local(server: &Server) -> ConnectRequest {
    ConnectRequest {
        provider: "lmstudio".into(),
        base_url: Some(server.url.clone()),
        model: Some("coder".into()),
        api_key: None,
        api_key_env: None,
    }
}

fn ask(prompt: &str, session: Option<&str>) -> TurnRequest {
    TurnRequest {
        prompt: prompt.into(),
        session: session.map(str::to_string),
        ..TurnRequest::default()
    }
}

async fn run(runtime: &AdiRuntime, request: TurnRequest) -> (Vec<TurnEvent>, Option<String>) {
    let mut events = Vec::new();
    let error = turn(runtime, request, &mut |event| {
        events.push(serde_json::to_value(event).unwrap());
    })
    .await
    .err()
    .map(|error| error.code().to_string());
    let events = events.into_iter().map(from_json).collect();
    (events, error)
}

fn from_json(value: Value) -> TurnEvent {
    let text = |name: &str| value[name].as_str().unwrap_or_default().to_string();
    match value["type"].as_str().unwrap() {
        "started" => TurnEvent::Started {
            session: text("session"),
            title: text("title"),
            shortened: value["shortened"]
                .as_array()
                .unwrap()
                .iter()
                .map(|v| v.as_str().unwrap().into())
                .collect(),
        },
        "delta" => TurnEvent::Delta { text: text("text") },
        "done" => TurnEvent::Done {
            text: text("text"),
            provider: text("provider"),
            model: text("model"),
            prompt_tokens: value["prompt_tokens"].as_u64().map(|n| n as u32),
            completion_tokens: value["completion_tokens"].as_u64().map(|n| n as u32),
            cut_off: value["cut_off"].as_bool().unwrap(),
        },
        other => panic!("unexpected event {other}"),
    }
}

#[tokio::test]
async fn a_conversation_streams_remembers_and_can_ask_again() {
    let server = serve(vec![
        models(),
        answer(&["Hel", "lo ✓"], "stop"),
        answer(&["Again"], "length"),
        answer(&["Redo"], "stop"),
    ]);
    let mut s = setup();
    assert_eq!(
        connect(&mut s.runtime, local(&server)).await.unwrap(),
        ["coder", "other"]
    );

    let mut first = ask("What does main do?", None);
    first.temperature = Some(0.5);
    first.max_tokens = Some(50);
    first.attachments = vec![Attachment {
        label: "src/main.adesh".into(),
        text: "fn login(password: string) {}".into(),
    }];
    let (events, error) = run(&s.runtime, first).await;
    assert_eq!(error, None);
    let TurnEvent::Started { session, title, .. } = &events[0] else {
        panic!("{events:?}");
    };
    assert_eq!(title, "What does main do?");
    // A word is held back until it is complete: it could be half of a secret.
    assert_eq!(
        events[1],
        TurnEvent::Delta {
            text: "Hello ✓".into()
        }
    );
    assert!(
        matches!(&events[2], TurnEvent::Done { text, prompt_tokens: Some(7), cut_off: false, .. } if text == "Hello ✓")
    );

    let (events, _) = run(&s.runtime, ask("And now?", Some(session))).await;
    assert!(matches!(
        events.last(),
        Some(TurnEvent::Done { cut_off: true, .. })
    ));

    let mut redo = ask("And now, shorter?", Some(session));
    redo.keep_messages = Some(2);
    run(&s.runtime, redo).await;

    let bodies = server.bodies.lock().unwrap();
    assert_eq!(bodies[1]["temperature"], 0.5);
    assert_eq!(bodies[1]["max_tokens"], 50);
    let question = bodies[1]["messages"][1]["content"].as_str().unwrap();
    assert!(
        question.contains("fn login(password: string) {}"),
        "{question}"
    );
    let contents = |body: &Value| -> Vec<String> {
        body["messages"].as_array().unwrap()[1..]
            .iter()
            .map(|m| m["content"].as_str().unwrap().to_string())
            .collect()
    };
    // The file belongs to the first question only.
    assert_eq!(
        contents(&bodies[2]),
        ["What does main do?", "Hello ✓", "And now?"]
    );
    assert_eq!(
        contents(&bodies[3]),
        ["What does main do?", "Hello ✓", "And now, shorter?"]
    );
    let saved = sessions::load(&s.runtime.paths, session).unwrap();
    assert_eq!(saved.messages.len(), 4);
    assert_eq!(saved.messages[3].content, "Redo");
}

#[tokio::test]
async fn a_secret_in_a_broken_answer_is_neither_shown_nor_saved() {
    let broken = "data: {\"choices\":[{\"delta\":{\"content\":\"Use sk-proj-abcdefgh\"}}]}\n\n\
                  data: {\"choices\":[{\"delta\":{\"content\":\"ij_klmnopqrst here, or sk-pr\"}}]}\n\n\
                  data: {\"error\":{\"message\":\"model crashed\"}}\n\n";
    let server = serve(vec![models(), (200, broken.into())]);
    let mut s = setup();
    connect(&mut s.runtime, local(&server)).await.unwrap();
    let (events, _) = run(&s.runtime, ask("One", None)).await;
    let TurnEvent::Started { session, .. } = &events[0] else {
        panic!("{events:?}");
    };
    let shown: String = events
        .iter()
        .filter_map(|event| match event {
            TurnEvent::Delta { text } => Some(text.as_str()),
            _ => None,
        })
        .collect();
    assert_eq!(shown, "Use [REDACTED] here, or ");
    let saved = sessions::load(&s.runtime.paths, session).unwrap();
    assert_eq!(saved.messages[1].content, shown);
}

#[tokio::test]
async fn a_failed_answer_keeps_what_arrived_and_drops_an_empty_question() {
    let broken = "data: {\"choices\":[{\"delta\":{\"content\":\"Part\"}}]}\n\n\
                  data: {\"error\":{\"message\":\"model crashed\"}}\n\n";
    let server = serve(vec![
        models(),
        (200, broken.into()),
        (401, "{}".into()),
        (400, r#"{"error":"temperature is not supported"}"#.into()),
        answer(&["Fine"], "stop"),
    ]);
    let mut s = setup();
    connect(&mut s.runtime, local(&server)).await.unwrap();

    let (events, error) = run(&s.runtime, ask("One", None)).await;
    assert_eq!(error.as_deref(), Some("provider"));
    let TurnEvent::Started { session, .. } = &events[0] else {
        panic!("{events:?}");
    };
    let saved = sessions::load(&s.runtime.paths, session).unwrap();
    assert_eq!(saved.messages[1].content, "Part");

    let (_, error) = run(&s.runtime, ask("Two", Some(session))).await;
    assert_eq!(error.as_deref(), Some("auth"));
    let saved = sessions::load(&s.runtime.paths, session).unwrap();
    assert_eq!(saved.messages.last().unwrap().role, Role::Assistant);

    let mut warm = ask("Three", Some(session));
    warm.temperature = Some(0.2);
    assert_eq!(run(&s.runtime, warm).await.1, None);
    assert!(server.bodies.lock().unwrap()[4]["temperature"].is_null());
}

#[tokio::test]
async fn a_missing_key_is_reported_and_can_be_added_without_being_shown() {
    let server = serve(vec![models()]);
    let mut s = setup();
    let mut request = local(&server);
    request.provider = "openai".into();
    let error = connect(&mut s.runtime, request).await.unwrap_err();
    assert_eq!(error.code(), "missing_key");

    // The setup survives, so every other command still works.
    let paths = s.runtime.paths.clone();
    let root = s.runtime.project_root.clone();
    let mut runtime = AdiRuntime::open_at(Arc::new(StaticCompilerHost), paths, root).unwrap();
    assert_eq!(state(&runtime)["providers"][0]["key"], "missing");

    let key = "sk-test-abcdefghijklmnop";
    let request = ConnectRequest {
        provider: "openai".into(),
        base_url: None,
        model: None,
        api_key: Some(key.into()),
        api_key_env: None,
    };
    assert_eq!(connect(&mut runtime, request).await.unwrap().len(), 2);
    let shown = state(&runtime).to_string();
    assert!(shown.contains(r#""key":"saved""#), "{shown}");
    assert!(!shown.contains(key));
    let config = std::fs::read_to_string(&runtime.paths.ai_config).unwrap();
    assert!(!config.contains(key));
}

#[tokio::test]
async fn long_attachments_are_cut_and_named() {
    let server = serve(vec![models(), answer(&["ok"], "stop")]);
    let mut s = setup();
    connect(&mut s.runtime, local(&server)).await.unwrap();
    let mut request = ask("Explain", None);
    request.attachments = vec![Attachment {
        label: "big.adesh".into(),
        text: "é".repeat(200_000),
    }];
    let (events, error) = run(&s.runtime, request).await;
    assert_eq!(error, None);
    assert!(
        matches!(&events[0], TurnEvent::Started { shortened, .. } if shortened == &["big.adesh"])
    );
}
