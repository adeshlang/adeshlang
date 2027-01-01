//! `adesh ai editor`: the interface for editors. Requests are JSON on stdin and
//! answers are JSON on stdout, so no prompt, file or key is ever an argument
//! that other programs could read from the process list.

use crate::agents::all_agents;
use crate::config::{ModelConfig, ProviderConfig};
use crate::context::ContextBudget;
use crate::credentials::{key_source, store_api_key};
use crate::error::{AiError, Result};
use crate::guardrails::wrap_untrusted;
use crate::runtime::{AdiRuntime, Turn};
use crate::sessions::{self, Session};
use crate::types::{AiMode, ChatMessage, ProviderKind, Role};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::io::{Read, Write};
use std::time::{Duration, Instant};

const SAVE_EVERY: Duration = Duration::from_millis(400);

#[derive(Debug, Deserialize)]
pub struct ConnectRequest {
    pub provider: String,
    #[serde(default)]
    pub base_url: Option<String>,
    /// Kept as it is when absent.
    #[serde(default)]
    pub model: Option<String>,
    #[serde(default)]
    pub api_key: Option<String>,
    #[serde(default)]
    pub api_key_env: Option<String>,
}

#[derive(Debug, Default, Deserialize)]
pub struct TurnRequest {
    pub prompt: String,
    #[serde(default)]
    pub session: Option<String>,
    #[serde(default)]
    pub agent: Option<String>,
    #[serde(default)]
    pub model: Option<String>,
    #[serde(default)]
    pub instructions: String,
    #[serde(default)]
    pub temperature: Option<f32>,
    #[serde(default)]
    pub max_tokens: Option<u32>,
    #[serde(default)]
    pub attachments: Vec<Attachment>,
    /// Keep only this many earlier messages: set to ask an earlier question again.
    #[serde(default)]
    pub keep_messages: Option<usize>,
}

#[derive(Debug, Deserialize)]
pub struct Attachment {
    pub label: String,
    pub text: String,
}

#[derive(Debug, Serialize, PartialEq)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum TurnEvent {
    Started {
        session: String,
        title: String,
        /// Attachments that were cut to fit the context budget.
        shortened: Vec<String>,
    },
    Delta {
        text: String,
    },
    Done {
        /// The whole answer. It can differ from the deltas when it held a secret.
        text: String,
        provider: String,
        model: String,
        prompt_tokens: Option<u32>,
        completion_tokens: Option<u32>,
        /// The answer stopped at the length limit.
        cut_off: bool,
    },
    Error {
        code: &'static str,
        message: String,
    },
}

impl From<&AiError> for TurnEvent {
    fn from(error: &AiError) -> Self {
        Self::Error {
            code: error.code(),
            message: error.to_string(),
        }
    }
}

pub async fn run(runtime: &mut AdiRuntime, args: &[String]) -> Result<()> {
    match args.first().map(String::as_str) {
        Some("state") => print_json(&state(runtime)),
        Some("connect") => {
            let request = read_request()?;
            let answer = match connect(runtime, request).await {
                Ok(models) => json!({ "models": models }),
                Err(error) => json!({ "error": TurnEvent::from(&error) }),
            };
            print_json(&answer)
        }
        Some("turn") => {
            let request = read_request()?;
            let mut emit = |event: &TurnEvent| {
                let _ = print_json(event);
            };
            if let Err(error) = turn(runtime, request, &mut emit).await {
                emit(&TurnEvent::from(&error));
            }
            Ok(())
        }
        Some("sessions") => print_json(&session_list(runtime)?),
        Some("session") => {
            let id = args
                .get(1)
                .ok_or_else(|| AiError::msg("usage: adesh ai editor session <id>"))?;
            let mut session = sessions::load(&runtime.paths, id)?;
            drop_unanswered(&mut session.messages);
            print_json(&json!({
                "id": session.id,
                "title": session.title(),
                "agent": session.agent,
                "messages": session.messages.iter().map(|m| json!({
                    "role": m.role,
                    "content": m.content,
                })).collect::<Vec<_>>(),
            }))
        }
        _ => Err(AiError::msg(
            "usage: adesh ai editor <state|connect|turn|sessions|session <id>>",
        )),
    }
}

fn read_request<T: serde::de::DeserializeOwned>() -> Result<T> {
    let mut text = String::new();
    std::io::stdin().lock().read_to_string(&mut text)?;
    Ok(serde_json::from_str(&text)?)
}

fn print_json(value: &impl Serialize) -> Result<()> {
    let mut out = std::io::stdout().lock();
    serde_json::to_writer(&mut out, value)?;
    out.write_all(b"\n")?;
    out.flush()?;
    Ok(())
}

/// Everything an editor shows about the setup. Keys are only ever named as
/// saved, missing or from the environment.
pub fn state(runtime: &AdiRuntime) -> Value {
    let config = &runtime.config;
    let providers: Vec<Value> = config
        .providers
        .iter()
        .map(|(id, provider)| {
            let kind = provider.kind().ok();
            let needs_key = matches!(
                kind,
                Some(ProviderKind::Openai | ProviderKind::Anthropic | ProviderKind::Gemini)
            );
            let source = key_source(&runtime.paths, id, provider);
            json!({
                "id": id,
                "kind": provider.kind,
                "local": provider.is_local(),
                "base_url": provider.base_url.clone().or_else(|| {
                    kind.and_then(ProviderKind::default_base_url).map(str::to_string)
                }),
                "api_key_env": provider.api_key_env,
                "key": if source == "missing" && !needs_key { "not_needed" } else { source },
            })
        })
        .collect();
    let models: Vec<Value> = config
        .models
        .iter()
        .map(|(alias, model)| {
            json!({ "alias": alias, "provider": model.provider, "model": model.model })
        })
        .collect();
    let agents: Vec<Value> = all_agents(&runtime.paths.agents_dir)
        .iter()
        .map(|agent| {
            json!({
                "id": agent.id,
                "name": agent.name,
                "responsibility": agent.responsibility,
            })
        })
        .collect();
    json!({
        "configured": config.is_configured(),
        "mode": config.mode.as_str(),
        "current_provider": config.current_provider,
        "current_model": config.current_model,
        "providers": providers,
        "models": models,
        "agents": agents,
    })
}

/// Saves a provider and reports the models it offers. A provider that cannot be
/// reached stays saved, so the user can correct it instead of starting again.
pub async fn connect(runtime: &mut AdiRuntime, request: ConnectRequest) -> Result<Vec<String>> {
    let id = request.provider.trim().to_string();
    sessions::safe_id(&id)?;
    let existing = runtime.config.providers.get(&id).cloned();
    let kind = match &existing {
        Some(provider) => provider.kind()?,
        None => ProviderKind::parse(&id)
            .ok_or_else(|| AiError::Config(format!("unknown provider `{id}`")))?,
    };
    let given = |value: Option<String>| {
        value
            .map(|text| text.trim().to_string())
            .filter(|text| !text.is_empty())
    };
    let base_url = given(request.base_url)
        .or_else(|| existing.as_ref().and_then(|p| p.base_url.clone()))
        .or_else(|| kind.default_base_url().map(str::to_string))
        .ok_or_else(|| AiError::Config("enter the server address".into()))?;
    if !base_url.starts_with("https://") && !base_url.starts_with("http://") {
        return Err(AiError::Config(
            "the server address must start with http:// or https://".into(),
        ));
    }
    if let Some(key) = given(request.api_key) {
        store_api_key(&runtime.paths, &id, &key)?;
    }
    let api_key_env = given(request.api_key_env)
        .or_else(|| existing.as_ref().and_then(|p| p.api_key_env.clone()));
    let local = crate::config::is_local_url(&base_url);

    // The project's own settings are merged into `runtime.config`, and saving
    // that would copy them into the user's. Start from the user's file instead.
    let mut config = crate::config::AiConfig::load(&runtime.paths, None)?;
    config.enabled = true;
    config.providers.insert(
        id.clone(),
        ProviderConfig {
            kind: kind.as_str().to_string(),
            base_url: Some(base_url),
            api_key_env,
            api_key_file: existing.as_ref().and_then(|p| p.api_key_file.clone()),
            local: Some(local),
            timeout_ms: existing.as_ref().map_or(60_000, |p| p.timeout_ms),
            max_retries: existing.as_ref().map_or(2, |p| p.max_retries),
        },
    );
    if config.mode.local_only() != local {
        // Local mode refuses every cloud provider, so choosing one leaves it.
        config.mode = if local { AiMode::Local } else { AiMode::Auto };
    }
    config.current_provider = Some(id.clone());
    if let Some(model) = given(request.model) {
        config.models.insert(
            id.clone(),
            ModelConfig {
                provider: id.clone(),
                model,
                ..ModelConfig::default()
            },
        );
    }
    config.current_model = config.models.contains_key(&id).then(|| id.clone());
    config.save(&runtime.paths)?;
    runtime.reload()?;

    let models = runtime.registry.get(&id)?.list_models().await?;
    Ok(models.into_iter().map(|model| model.id).collect())
}

fn session_list(runtime: &AdiRuntime) -> Result<Value> {
    let project = runtime.project_root.display().to_string();
    let sessions: Vec<Value> = sessions::list(&runtime.paths)?
        .iter()
        .filter(|s| s.project.as_ref() == Some(&project) && !s.messages.is_empty())
        .take(100)
        .map(|s| {
            json!({
                "id": s.id,
                "title": s.title(),
                "updated_at": s.updated_at,
                "messages": s.messages.len(),
            })
        })
        .collect();
    Ok(json!(sessions))
}

/// A question whose answer never began is not part of the conversation.
fn drop_unanswered(messages: &mut Vec<ChatMessage>) {
    while messages.last().is_some_and(|m| m.role == Role::User) {
        messages.pop();
    }
}

/// Answers one question and saves the conversation as the answer arrives, so a
/// stopped answer keeps what was already written.
pub async fn turn(
    runtime: &AdiRuntime,
    request: TurnRequest,
    emit: &mut (dyn FnMut(&TurnEvent) + Send),
) -> Result<()> {
    if request.prompt.trim().is_empty() {
        return Err(AiError::msg("type a question first"));
    }
    if !runtime.config.is_configured() {
        return Err(AiError::NoModel);
    }
    let mut session = match &request.session {
        Some(id) => sessions::load(&runtime.paths, id)?,
        None => Session::new(request.agent.clone(), request.model.clone()),
    };
    session.project = Some(runtime.project_root.display().to_string());
    session.agent = request.agent.clone();
    if let Some(keep) = request.keep_messages {
        session.messages.truncate(keep);
    }
    drop_unanswered(&mut session.messages);
    let history = session.messages.clone();
    session.messages.push(ChatMessage::user(&request.prompt));

    let (attachments, shortened) = fit_attachments(&request.attachments, &runtime.context_budget());
    emit(&TurnEvent::Started {
        session: session.id.clone(),
        title: session.title(),
        shortened,
    });

    let mut answer = String::new();
    // The first words are saved at once: the editor counts a question as asked
    // as soon as part of its answer is shown.
    let mut saved: Option<Instant> = None;
    let result = {
        let mut on_chunk = |text: &str| {
            answer.push_str(text);
            emit(&TurnEvent::Delta { text: text.into() });
            if saved.is_none_or(|at| at.elapsed() >= SAVE_EVERY) {
                let _ = save_answer(runtime, &mut session, &answer);
                saved = Some(Instant::now());
            }
        };
        let options = Turn {
            prompt: &request.prompt,
            attachments: &attachments,
            model: request.model.as_deref(),
            agent: request.agent.as_deref(),
            instructions: &request.instructions,
            history: &history,
            stream: true,
            temperature: request.temperature,
            max_tokens: request.max_tokens,
            isolated: true,
            ..Turn::default()
        };
        runtime.complete_turn(&options, Some(&mut on_chunk)).await
    };
    match result {
        Ok(response) if response.content.trim().is_empty() => Err(AiError::provider(
            response.provider,
            "the model sent an empty answer",
        )),
        Ok(response) => {
            save_answer(runtime, &mut session, &response.content)?;
            emit(&TurnEvent::Done {
                text: response.content,
                provider: response.provider,
                model: response.model,
                prompt_tokens: response.usage.prompt_tokens,
                completion_tokens: response.usage.completion_tokens,
                cut_off: response.finish_reason.is_some_and(|reason| {
                    matches!(reason.as_str(), "length" | "max_tokens" | "MAX_TOKENS")
                }),
            });
            Ok(())
        }
        Err(error) => {
            if !answer.is_empty() {
                save_answer(runtime, &mut session, &answer)?;
            }
            Err(error)
        }
    }
}

fn save_answer(runtime: &AdiRuntime, session: &mut Session, answer: &str) -> Result<()> {
    if session
        .messages
        .last()
        .is_some_and(|m| m.role == Role::Assistant)
    {
        session.messages.pop();
    }
    session.messages.push(ChatMessage::assistant(answer));
    session.updated_at = chrono::Utc::now().to_rfc3339();
    sessions::save(&runtime.paths, session)
}

/// Attachments may use half of the context budget. They are given in order of
/// importance, and the ones that do not fit are cut and reported.
fn fit_attachments(attachments: &[Attachment], budget: &ContextBudget) -> (String, Vec<String>) {
    let mut room = budget.total_chars / 2;
    let mut text = String::new();
    let mut shortened = Vec::new();
    for attachment in attachments {
        let mut kept = attachment.text.as_str();
        if kept.len() > room {
            kept = &kept[..kept.floor_char_boundary(room)];
            shortened.push(attachment.label.clone());
        }
        room -= kept.len();
        if kept.is_empty() {
            continue;
        }
        if !text.is_empty() {
            text.push_str("\n\n");
        }
        // The label becomes part of a tag, so it must not be able to close it.
        let label: String = attachment
            .label
            .chars()
            .filter(|c| !matches!(c, '"' | '<' | '>' | '\n'))
            .collect();
        text.push_str(&wrap_untrusted(&label, kept));
        if kept.len() < attachment.text.len() {
            text.push_str("\n(The rest was left out because it is too long.)");
        }
    }
    (text, shortened)
}
