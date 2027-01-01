//! ADI runtime facade used by the CLI and agent loop.

use crate::agents::{agent_system_prompt, find_agent_with_custom};
use crate::audit;
use crate::codeindex::CodeIndex;
use crate::compiler::CompilerHost;
use crate::config::AiConfig;
use crate::context::{self, ContextBudget};
use crate::error::{AiError, Result};
use crate::fs_sandbox::FsSandbox;
use crate::guardrails::{check_model_output, check_user_input, wrap_untrusted};
use crate::knowledge;
use crate::logging;
use crate::patches::{FilePatch, PatchSet, extract_code_block};
use crate::paths::{AdiPaths, discover_project_root};
use crate::permissions::PermissionProfile;
use crate::providers::ProviderRegistry;
use crate::rag::RagIndex;
use crate::redact::StreamRedactor;
use crate::reliability::{self, RateLimiter};
use crate::routing::{classify_task, enforce_chain, route};
use crate::sessions::{self, Session};
use crate::store::MemoryStore;
use crate::tools::tool_specs;
use crate::types::{ChatMessage, ChatRequest, ChatResponse, Role, StreamChunk, TaskKind};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::Instant;

/// One question to a model, with everything that shapes the answer.
#[derive(Default)]
pub struct Turn<'a> {
    pub prompt: &'a str,
    /// Files, selections and diagnostics that go with this question only.
    pub attachments: &'a str,
    pub model: Option<&'a str>,
    pub agent: Option<&'a str>,
    /// Extra instructions from the user, added to the system prompt.
    pub instructions: &'a str,
    pub history: &'a [ChatMessage],
    pub tools: &'a [String],
    pub stream: bool,
    pub temperature: Option<f32>,
    pub max_tokens: Option<u32>,
    /// Leaves out what other conversations said, which may be about other projects.
    pub isolated: bool,
}

pub struct AdiRuntime {
    pub paths: AdiPaths,
    pub project_root: PathBuf,
    pub config: AiConfig,
    pub registry: ProviderRegistry,
    pub compiler: Arc<dyn CompilerHost>,
    rate_limiter: Mutex<RateLimiter>,
}

impl AdiRuntime {
    pub fn open(compiler: Arc<dyn CompilerHost>) -> Result<Self> {
        let paths = AdiPaths::discover()?;
        let cwd = std::env::current_dir()?;
        let project_root = discover_project_root(&cwd);
        Self::open_at(compiler, paths, project_root)
    }

    pub fn open_at(
        compiler: Arc<dyn CompilerHost>,
        paths: AdiPaths,
        project_root: PathBuf,
    ) -> Result<Self> {
        paths.ensure()?;
        let config = AiConfig::load(&paths, Some(&project_root))?;
        let registry = if config.providers.is_empty() {
            ProviderRegistry::new()
        } else {
            ProviderRegistry::from_config(&paths, &config)?
        };
        let rate_limiter = Mutex::new(RateLimiter::from_config(&config));
        Ok(Self {
            paths,
            project_root,
            config,
            registry,
            compiler,
            rate_limiter,
        })
    }

    pub fn context_budget(&self) -> ContextBudget {
        let window = self
            .config
            .current_model
            .as_ref()
            .and_then(|name| self.config.models.get(name))
            .and_then(|model| model.context_window);
        let configured = self.config.budgets.context_tokens.max(256);
        let tokens = match window {
            Some(window) => configured.min(window as usize).max(256),
            None => configured,
        };
        ContextBudget::from_tokens(tokens)
    }

    pub fn reload(&mut self) -> Result<()> {
        self.config = AiConfig::load(&self.paths, Some(&self.project_root))?;
        self.registry = if self.config.providers.is_empty() {
            ProviderRegistry::new()
        } else {
            ProviderRegistry::from_config(&self.paths, &self.config)?
        };
        self.rate_limiter = Mutex::new(RateLimiter::from_config(&self.config));
        Ok(())
    }

    pub async fn complete(
        &self,
        prompt: &str,
        model: Option<&str>,
        agent_id: Option<&str>,
        stream: bool,
        on_chunk: Option<&mut (dyn FnMut(&str) + Send)>,
    ) -> Result<ChatResponse> {
        self.complete_with_history(prompt, model, agent_id, stream, on_chunk, &[])
            .await
    }

    pub async fn complete_with_history(
        &self,
        prompt: &str,
        model: Option<&str>,
        agent_id: Option<&str>,
        stream: bool,
        on_chunk: Option<&mut (dyn FnMut(&str) + Send)>,
        history: &[ChatMessage],
    ) -> Result<ChatResponse> {
        self.complete_with_tools(prompt, model, agent_id, stream, on_chunk, history, &[])
            .await
    }

    #[allow(clippy::too_many_arguments)]
    pub async fn complete_with_tools(
        &self,
        prompt: &str,
        model: Option<&str>,
        agent_id: Option<&str>,
        stream: bool,
        on_chunk: Option<&mut (dyn FnMut(&str) + Send)>,
        history: &[ChatMessage],
        tools: &[String],
    ) -> Result<ChatResponse> {
        let turn = Turn {
            prompt,
            model,
            agent: agent_id,
            history,
            tools,
            stream,
            ..Turn::default()
        };
        self.complete_turn(&turn, on_chunk).await
    }

    pub async fn complete_turn(
        &self,
        turn: &Turn<'_>,
        mut on_chunk: Option<&mut (dyn FnMut(&str) + Send)>,
    ) -> Result<ChatResponse> {
        let Turn {
            model,
            history,
            tools,
            stream,
            ..
        } = *turn;
        if self.config.mode == crate::types::AiMode::Offline {
            return Err(AiError::Offline);
        }
        let cleaned = check_user_input(turn.prompt)?;
        let task = classify_task(&cleaned);
        let chain = route(&self.config, task, model)?;
        enforce_chain(&self.config, &chain)?;

        let knowledge = knowledge::load_instructions(&self.project_root, &self.project_root, None)?;
        let mut system_parts = vec![knowledge];
        if let Some(agent_id) = turn.agent
            && let Some(agent) = find_agent_with_custom(&self.paths.agents_dir, agent_id)
        {
            let agent_path = if agent.instruction_file.is_empty() {
                None
            } else if find_builtin_instruction(&agent) {
                knowledge::resolve_agent_instruction(&self.project_root, &agent.instruction_file)
            } else {
                resolve_custom_instruction(&self.paths.agents_dir, &agent.instruction_file)
            };
            let mut extra = knowledge::load_instructions(
                &self.project_root,
                &self.project_root,
                agent_path.as_deref(),
            )?;
            if let Some(instructions) = agent.instructions.as_deref()
                && !instructions.trim().is_empty()
            {
                extra.push_str("\n\n");
                extra.push_str(&wrap_untrusted("custom-agent-instructions", instructions));
            }
            system_parts = vec![agent_system_prompt(&agent, &extra)];
        }
        if tools.is_empty() {
            system_parts.insert(
                0,
                "No tools can be called in this conversation. Answer from what you are given."
                    .into(),
            );
        }
        if !turn.instructions.trim().is_empty() {
            system_parts.insert(0, format!("The user asks: {}", turn.instructions.trim()));
        }

        let mut retrieval = Vec::new();
        let rag = RagIndex::open(&self.paths)?;
        for hit in rag.search(&cleaned, 4).unwrap_or_default() {
            retrieval.push(format!(
                "{} ({:.2}): {}",
                hit.source, hit.score, hit.snippet
            ));
        }
        if let Ok(index) = CodeIndex::open(&self.paths) {
            for hit in index.search(&cleaned, 4).unwrap_or_default() {
                retrieval.push(format!(
                    "symbol {} {} {}:{}",
                    hit.kind, hit.name, hit.path, hit.line
                ));
            }
        }
        if !turn.isolated {
            retrieval.extend(
                context::relevant_prior_sessions(&self.paths, &cleaned, 2).unwrap_or_default(),
            );
        }
        let mut budget = self.context_budget();
        budget.reserve(ContextBudget::estimate_tokens(turn.attachments));
        let packet = context::assemble(&system_parts, &retrieval, history, &cleaned, &budget);

        let question = if turn.attachments.is_empty() {
            cleaned
        } else {
            format!("{}\n\n{cleaned}", turn.attachments)
        };

        let delay = self
            .rate_limiter
            .lock()
            .map(|mut limiter| limiter.reserve())
            .unwrap_or_default();
        if !delay.is_zero() {
            tokio::time::sleep(delay).await;
        }

        let mut last_err = AiError::NoModel;
        for candidate in chain {
            let provider = match self.registry.get(&candidate.provider) {
                Ok(p) => p,
                Err(err) => {
                    last_err = err;
                    continue;
                }
            };
            if self.config.mode.local_only() && !provider.is_local() {
                last_err = AiError::LocalOnly(candidate.provider.clone());
                continue;
            }
            let mut request = ChatRequest::new(
                candidate.model.clone(),
                conversation_messages(packet.system.clone(), &packet.history, question.clone()),
            );
            if !tools.is_empty() {
                request.tools = tool_specs(tools);
            }
            request.timeout_ms = Some(self.config.budgets.timeout_ms);
            request.temperature = turn.temperature;
            request.max_tokens = turn.max_tokens;
            let started = Instant::now();
            let retries = self
                .config
                .providers
                .get(&candidate.provider)
                .map(|p| p.max_retries)
                .unwrap_or(1);
            let mut answered = false;
            let mut redactor = StreamRedactor::default();
            let result = if stream {
                let mut printer = |chunk: StreamChunk| {
                    if chunk.delta.is_empty() {
                        return;
                    }
                    let Some(cb) = on_chunk.as_mut() else { return };
                    answered = true;
                    let text = redactor.push(&chunk.delta);
                    if !text.is_empty() {
                        cb(&text);
                    }
                };
                let result = match provider.stream(request.clone(), &mut printer).await {
                    // Some models accept only their own default temperature.
                    Err(AiError::Provider { message, .. })
                        if request.temperature.is_some() && message.contains("temperature") =>
                    {
                        request.temperature = None;
                        provider.stream(request.clone(), &mut printer).await
                    }
                    result => result,
                };
                let rest = match &result {
                    Ok(_) => redactor.finish(),
                    Err(_) => redactor.break_off(),
                };
                if let Some(cb) = on_chunk.as_mut()
                    && !rest.is_empty()
                {
                    cb(&rest);
                }
                result
            } else {
                reliability::retry(retries, || {
                    let request = request.clone();
                    let provider = provider.clone();
                    async move { provider.chat(request).await }
                })
                .await
            };
            match result {
                Ok(mut response) => {
                    response.content = check_model_output(&response.content)?;
                    let store = MemoryStore::open(&self.paths)?;
                    store.record_usage(
                        &response.provider,
                        &response.model,
                        "chat",
                        started.elapsed().as_millis() as u64,
                        response.usage.prompt_tokens,
                        response.usage.completion_tokens,
                        true,
                    )?;
                    if let Some(model_cfg) = self.config.models.get(&candidate.alias)
                        && let Some(cost) = reliability::estimate_cost(
                            model_cfg,
                            response.usage.prompt_tokens,
                            response.usage.completion_tokens,
                        )
                        && let Some(limit) = self.config.budgets.max_cost_usd
                        && cost > limit
                    {
                        return Err(AiError::msg(format!(
                            "estimated cost {cost:.6} exceeds configured max_cost_usd {limit}"
                        )));
                    }
                    audit::record(
                        &self.paths,
                        "chat",
                        &format!("{} / {}", response.provider, response.model),
                    )?;
                    let _ = logging::log(
                        &self.paths,
                        "info",
                        "provider.ok",
                        &format!("{} / {}", response.provider, response.model),
                    );
                    return Ok(response);
                }
                Err(err) => {
                    let _ = logging::log(
                        &self.paths,
                        "warn",
                        "provider.fail",
                        &format!("{}: {err}", candidate.provider),
                    );
                    last_err = err;
                    // Part of an answer is already shown, so another model must not
                    // start a second one after it.
                    if answered {
                        break;
                    }
                }
            }
        }
        Err(last_err)
    }

    pub fn diagnose_file(&self, path: &Path) -> Result<crate::types::CompilerReport> {
        let sandbox = self.sandbox(false)?;
        let display = path.display().to_string();
        let source = sandbox.read_file(&display)?;
        Ok(self.compiler.diagnose_source(Some(&display), &source))
    }

    pub async fn fix_file(&self, path: &Path, apply: bool, assume_yes: bool) -> Result<String> {
        let sandbox = self.sandbox(assume_yes)?;
        let display = path.display().to_string();
        let original = sandbox.read_file(&display)?;
        let report = self.compiler.diagnose_source(Some(&display), &original);
        if report.ok {
            return Ok("compiler reported no diagnostics; nothing to fix".into());
        }
        let prompt = format!(
            "The Adesh compiler reported these diagnostics for `{}`:\n{}\n\nSource:\n```\n{}\n```\n\
             Return a complete corrected Adesh source file in a fenced code block. Do not claim success; the compiler will re-check.",
            display,
            serde_json::to_string_pretty(&report)?,
            original
        );
        let response = self
            .complete(&prompt, None, Some("debugger"), false, None)
            .await?;
        let updated = extract_code_block(&response.content).unwrap_or(response.content.clone());
        let patch = PatchSet {
            id: uuid::Uuid::new_v4().to_string(),
            files: vec![FilePatch {
                path: display.clone(),
                original: original.clone(),
                updated: updated.clone(),
            }],
        };
        let mut out = patch.preview();
        let recheck = self.compiler.diagnose_source(Some(&display), &updated);
        out.push_str(&format!(
            "\nProposed correction compiler result: {}\n",
            recheck.summary
        ));
        if apply {
            if !assume_yes {
                return Err(AiError::ApprovalRequired(
                    "applying a patch requires --yes".into(),
                ));
            }
            sandbox.write_file(&display, &updated)?;
            let verified = self.diagnose_file(path)?;
            out.push_str(&format!(
                "\nAfter apply: {}\n",
                if verified.ok {
                    "compiler accepted the correction"
                } else {
                    "compiler still reports diagnostics"
                }
            ));
        }
        Ok(out)
    }

    pub fn new_session(&self, agent: Option<String>, model: Option<String>) -> Result<Session> {
        let session = Session::new(agent, model);
        sessions::save(&self.paths, &session)?;
        Ok(session)
    }

    fn sandbox(&self, assume_yes: bool) -> Result<FsSandbox> {
        let perms = PermissionProfile::load(&AdiPaths::project_permissions(&self.project_root))?;
        FsSandbox::new(self.project_root.clone(), perms, false, assume_yes)
    }
}

const MAX_HISTORY_MESSAGES: usize = 20;

pub fn conversation_messages(
    system: String,
    history: &[ChatMessage],
    user: String,
) -> Vec<ChatMessage> {
    let mut messages = vec![ChatMessage::system(system)];
    let start = history.len().saturating_sub(MAX_HISTORY_MESSAGES);
    // Providers expect the first message after the instructions to be the user's.
    let recent = history[start..]
        .iter()
        .skip_while(|message| message.role == Role::Assistant);
    for message in recent {
        if message.role == Role::System {
            continue;
        }
        messages.push(message.clone());
    }
    messages.push(ChatMessage::user(user));
    messages
}

fn find_builtin_instruction(agent: &crate::agents::AgentSpec) -> bool {
    crate::agents::find_agent(&agent.id).is_some()
}

fn resolve_custom_instruction(agents_dir: &Path, instruction_file: &str) -> Option<PathBuf> {
    let path = agents_dir.join(instruction_file);
    let canonical = path.canonicalize().ok()?;
    let root = agents_dir.canonicalize().ok()?;
    canonical.starts_with(&root).then_some(canonical)
}

pub fn task_from_command(command: &str) -> TaskKind {
    match command {
        "generate" | "fix" | "refactor" => TaskKind::Coding,
        "optimize" => TaskKind::Reasoning,
        _ => TaskKind::General,
    }
}
