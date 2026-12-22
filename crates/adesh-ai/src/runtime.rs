//! ADI runtime facade used by the CLI and agent loop.

use crate::agents::{agent_system_prompt, find_agent_with_custom};
use crate::audit;
use crate::compiler::CompilerHost;
use crate::config::AiConfig;
use crate::error::{AiError, Result};
use crate::guardrails::{check_model_output, check_user_input, wrap_untrusted};
use crate::knowledge;
use crate::patches::{FilePatch, PatchSet, extract_code_block};
use crate::paths::{AdiPaths, discover_project_root};
use crate::providers::ProviderRegistry;
use crate::rag::RagIndex;
use crate::routing::{classify_task, enforce_chain, route};
use crate::sessions::{self, Session};
use crate::store::MemoryStore;
use crate::types::{ChatMessage, ChatRequest, ChatResponse, Role, StreamChunk, TaskKind};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Instant;

pub struct AdiRuntime {
    pub paths: AdiPaths,
    pub project_root: PathBuf,
    pub config: AiConfig,
    pub registry: ProviderRegistry,
    pub compiler: Arc<dyn CompilerHost>,
}

impl AdiRuntime {
    pub fn open(compiler: Arc<dyn CompilerHost>) -> Result<Self> {
        let paths = AdiPaths::discover()?;
        paths.ensure()?;
        let cwd = std::env::current_dir()?;
        let project_root = discover_project_root(&cwd);
        let config = AiConfig::load(&paths, Some(&project_root))?;
        let registry = if config.providers.is_empty() {
            ProviderRegistry::new()
        } else {
            ProviderRegistry::from_config(&paths, &config)?
        };
        Ok(Self {
            paths,
            project_root,
            config,
            registry,
            compiler,
        })
    }

    pub fn reload(&mut self) -> Result<()> {
        self.config = AiConfig::load(&self.paths, Some(&self.project_root))?;
        self.registry = if self.config.providers.is_empty() {
            ProviderRegistry::new()
        } else {
            ProviderRegistry::from_config(&self.paths, &self.config)?
        };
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
        mut on_chunk: Option<&mut (dyn FnMut(&str) + Send)>,
        history: &[ChatMessage],
    ) -> Result<ChatResponse> {
        if self.config.mode == crate::types::AiMode::Offline {
            return Err(AiError::Offline);
        }
        let cleaned = check_user_input(prompt)?;
        let task = classify_task(&cleaned);
        let chain = route(&self.config, task, model)?;
        enforce_chain(&self.config, &chain)?;

        let knowledge = knowledge::load_instructions(&self.project_root, &self.project_root, None)?;
        let mut system = knowledge;
        if let Some(agent_id) = agent_id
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
            system = agent_system_prompt(&agent, &extra);
        }

        let rag = RagIndex::open(&self.paths)?;
        let hits = rag.search(&cleaned, 4).unwrap_or_default();
        if !hits.is_empty() {
            system.push_str("\n\nRetrieved context:\n");
            for hit in hits {
                system.push_str(&format!(
                    "- {} ({:.2}): {}\n",
                    hit.source, hit.score, hit.snippet
                ));
            }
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
            let request = ChatRequest::new(
                candidate.model.clone(),
                conversation_messages(system.clone(), history, cleaned.clone()),
            );
            let started = Instant::now();
            let result = if stream {
                let mut printer = |chunk: StreamChunk| {
                    if let Some(cb) = on_chunk.as_mut()
                        && !chunk.delta.is_empty()
                    {
                        cb(&chunk.delta);
                    }
                };
                provider.stream(request, &mut printer).await
            } else {
                provider.chat(request).await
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
                    audit::record(
                        &self.paths,
                        "chat",
                        &format!("{} / {}", response.provider, response.model),
                    )?;
                    return Ok(response);
                }
                Err(err) => {
                    last_err = err;
                }
            }
        }
        Err(last_err)
    }

    pub fn diagnose_file(&self, path: &Path) -> Result<crate::types::CompilerReport> {
        let source = std::fs::read_to_string(path)?;
        Ok(self
            .compiler
            .diagnose_source(Some(&path.display().to_string()), &source))
    }

    pub async fn fix_file(&self, path: &Path, apply: bool, assume_yes: bool) -> Result<String> {
        let original = std::fs::read_to_string(path)?;
        let report = self
            .compiler
            .diagnose_source(Some(&path.display().to_string()), &original);
        if report.ok {
            return Ok("compiler reported no diagnostics; nothing to fix".into());
        }
        let prompt = format!(
            "The Adesh compiler reported these diagnostics for `{}`:\n{}\n\nSource:\n```\n{}\n```\n\
             Return a complete corrected Adesh source file in a fenced code block. Do not claim success; the compiler will re-check.",
            path.display(),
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
                path: path.display().to_string(),
                original: original.clone(),
                updated: updated.clone(),
            }],
        };
        let mut out = patch.preview();
        let recheck = self
            .compiler
            .diagnose_source(Some(&path.display().to_string()), &updated);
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
            std::fs::write(path, &updated)?;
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
}

const MAX_HISTORY_MESSAGES: usize = 20;

pub fn conversation_messages(
    system: String,
    history: &[ChatMessage],
    user: String,
) -> Vec<ChatMessage> {
    let mut messages = vec![ChatMessage::system(system)];
    let start = history.len().saturating_sub(MAX_HISTORY_MESSAGES);
    for message in &history[start..] {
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
