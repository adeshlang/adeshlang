//! `adesh ai` command dispatcher.

use crate::CompilerHost;
use crate::agent_loop;
use crate::agents::{
    all_agents, find_agent_with_custom, load_custom_agent_file, save_custom_agent,
};
use crate::audit;
use crate::bench;
use crate::codeindex::CodeIndex;
use crate::config::{ModelConfig, ProviderConfig};
use crate::context::{self, ContextBudget};
use crate::credentials::{delete_api_key, store_api_key};
use crate::error::{AiError, Result};
use crate::fs_sandbox::FsSandbox;
use crate::intel;
use crate::knowledge;
use crate::paths::AdiPaths;
use crate::permissions::{PermissionLevel, PermissionProfile};
use crate::rag::RagIndex;
use crate::reliability;
use crate::runtime::AdiRuntime;
use crate::security;
use crate::sessions;
use crate::store::MemoryStore;
use crate::types::{AiMode, ChatMessage, ProviderKind};
use crate::workflow;
use std::io::{self, BufRead, Write};
use std::path::PathBuf;
use std::sync::Arc;

pub fn execute(args: &[String], compiler: Arc<dyn CompilerHost>) -> i32 {
    let rt = match tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()
    {
        Ok(rt) => rt,
        Err(err) => {
            eprintln!("failed to start ADI runtime: {err}");
            return 1;
        }
    };
    match rt.block_on(dispatch(args, compiler)) {
        Ok(()) => 0,
        Err(err) => {
            eprintln!("error: {err}");
            1
        }
    }
}

async fn dispatch(args: &[String], compiler: Arc<dyn CompilerHost>) -> Result<()> {
    let mut runtime = AdiRuntime::open(compiler)?;
    let cmd = args.first().map(|s| s.as_str()).unwrap_or("chat");
    let rest = if args.is_empty() { &[][..] } else { &args[1..] };
    let json = rest.iter().any(|a| a == "--json");
    let assume_yes = rest.iter().any(|a| a == "--yes");
    let model = flag_value(rest, "--model");
    let agent = flag_value(rest, "--agent");

    match cmd {
        "status" => cmd_status(&runtime, json),
        "setup" | "setup-provider" => cmd_setup(&mut runtime, rest),
        "editor" => crate::editor::run(&mut runtime, rest).await,
        "providers" => cmd_providers(&mut runtime, rest).await,
        "models" => cmd_models(&mut runtime, rest).await,
        "use" => cmd_use(&mut runtime, rest.first().map(|s| s.as_str()), false),
        "use-model" => cmd_use(&mut runtime, rest.first().map(|s| s.as_str()), true),
        "current" => cmd_current(&runtime),
        "mode" => cmd_mode(&mut runtime, rest.first().map(|s| s.as_str())),
        "chat" | "" => {
            cmd_chat(
                &runtime,
                model.as_deref(),
                agent.as_deref(),
                flag_value(rest, "--session").as_deref(),
            )
            .await
        }
        "generate" => {
            let prompt = positional(rest).join(" ");
            cmd_complete(&runtime, &prompt, model.as_deref(), agent.as_deref(), true).await
        }
        "explain" | "review" | "document" | "optimize" | "refactor" => {
            let target = positional(rest).join(" ");
            let prompt = build_file_prompt(cmd, &target)?;
            cmd_complete(&runtime, &prompt, model.as_deref(), agent.as_deref(), true).await
        }
        "diagnose" => cmd_diagnose(&runtime, rest),
        "fix" => cmd_fix(&runtime, rest, assume_yes).await,
        "knowledge" => cmd_knowledge(&runtime, rest),
        "rag" => cmd_rag(&runtime, rest),
        "memory" => cmd_memory(&runtime, rest),
        "permissions" => cmd_permissions(&runtime, rest),
        "security" => cmd_security(&runtime, rest, json),
        "audit" => cmd_audit(&runtime),
        "approvals" => {
            println!(
                "Pending approvals are not queued; mutating operations require --yes or an interactive grant."
            );
            Ok(())
        }
        "sessions" => cmd_sessions(&runtime, rest).await,
        "workflow" => cmd_workflow(&runtime, rest).await,
        "agent" => cmd_agent(&runtime, rest, model.as_deref()).await,
        "project" => cmd_project(&runtime, rest),
        "stats" | "usage" | "cost" => cmd_stats(&runtime, cmd),
        "index" => cmd_index(&runtime, rest),
        "intel" => cmd_intel(&runtime, rest),
        "context" => cmd_context(&runtime, rest),
        "bench" => cmd_bench(&runtime, json),
        "mcp" => cmd_mcp(&runtime, rest, assume_yes).await,
        "a2a" => cmd_a2a(&runtime, rest, assume_yes).await,
        "change" => cmd_change(&runtime, rest, assume_yes),
        "dashboard" => {
            print!("{}", crate::dashboard::render(&runtime.paths)?);
            Ok(())
        }
        "orchestrate" => {
            let task = positional(rest).join(" ");
            if task.trim().is_empty() {
                return Err(AiError::msg("usage: adesh ai orchestrate <task> [--yes]"));
            }
            let report = crate::orchestrator::run(&runtime, &task, assume_yes).await?;
            println!("{}", serde_json::to_string_pretty(&report)?);
            if report.status == "approval-required" {
                return Err(AiError::ApprovalRequired(
                    "orchestration requires --yes after you review the plan".into(),
                ));
            }
            Ok(())
        }
        other => Err(AiError::msg(format!(
            "unknown ADI command `{other}`. Run `adesh ai --help`."
        ))),
    }
}

fn cmd_status(runtime: &AdiRuntime, json: bool) -> Result<()> {
    if json {
        println!(
            "{}",
            serde_json::json!({
                "enabled": runtime.config.enabled,
                "configured": runtime.config.is_configured(),
                "mode": runtime.config.mode.as_str(),
                "providers": runtime.registry.ids(),
                "models": runtime.config.models.keys().cloned().collect::<Vec<_>>(),
                "current_provider": runtime.config.current_provider,
                "current_model": runtime.config.current_model,
            })
        );
        return Ok(());
    }
    println!("Adesh Intelligence (ADI)");
    println!("  configured: {}", runtime.config.is_configured());
    println!("  mode: {}", runtime.config.mode.as_str());
    println!(
        "  current: {} / {}",
        runtime
            .config
            .current_provider
            .as_deref()
            .unwrap_or("(none)"),
        runtime.config.current_model.as_deref().unwrap_or("(none)")
    );
    println!("  providers: {}", runtime.registry.ids().join(", "));
    if !runtime.config.is_configured() {
        println!("\nAI is optional. Configure a provider with:");
        println!("  adesh ai setup --provider ollama --model llama3");
        println!("  adesh ai setup --provider openai --api-key-env OPENAI_API_KEY --model gpt-4.1");
    }
    Ok(())
}

fn cmd_setup(runtime: &mut AdiRuntime, rest: &[String]) -> Result<()> {
    let provider = flag_value(rest, "--provider").unwrap_or_else(|| "ollama".into());
    let kind = flag_value(rest, "--type").unwrap_or_else(|| provider.clone());
    let parsed = ProviderKind::parse(&kind)
        .ok_or_else(|| AiError::Config(format!("unknown provider type `{kind}`")))?;
    let model = flag_value(rest, "--model").unwrap_or_else(|| match parsed {
        ProviderKind::Ollama => "llama3".into(),
        ProviderKind::Openai => "gpt-4.1".into(),
        ProviderKind::Anthropic => "claude-sonnet-4-5".into(),
        ProviderKind::Gemini => "gemini-2.0-flash".into(),
        _ => "local-model".into(),
    });
    let alias = flag_value(rest, "--alias").unwrap_or_else(|| provider.clone());
    let base_url =
        flag_value(rest, "--base-url").or_else(|| parsed.default_base_url().map(str::to_string));
    let api_key_env = flag_value(rest, "--api-key-env");
    if let Some(key) = flag_value(rest, "--api-key") {
        store_api_key(&runtime.paths, &provider, &key)?;
    } else if rest.iter().any(|arg| arg == "--api-key-stdin") {
        let mut key = String::new();
        io::stdin().lock().read_line(&mut key)?;
        if key.trim().is_empty() {
            return Err(AiError::Config("no API key was given on stdin".into()));
        }
        store_api_key(&runtime.paths, &provider, &key)?;
    }
    runtime.config.enabled = true;
    runtime.config.providers.insert(
        provider.clone(),
        ProviderConfig {
            kind: parsed.as_str().to_string(),
            base_url,
            api_key_env,
            api_key_file: None,
            local: Some(parsed.is_typically_local()),
            timeout_ms: 60_000,
            max_retries: 2,
        },
    );
    runtime.config.models.insert(
        alias.clone(),
        ModelConfig {
            provider: provider.clone(),
            model,
            context_window: None,
            latency_hint_ms: None,
            coding: matches!(parsed, ProviderKind::Ollama | ProviderKind::Openai),
            reasoning: matches!(parsed, ProviderKind::Anthropic | ProviderKind::Openai),
            ..ModelConfig::default()
        },
    );
    if runtime.config.defaults.general.is_none() {
        runtime.config.defaults.general = Some(alias.clone());
    }
    if runtime.config.defaults.coding.is_none() {
        runtime.config.defaults.coding = Some(alias.clone());
    }
    runtime.config.current_provider = Some(provider);
    runtime.config.current_model = Some(alias);
    runtime.config.save(&runtime.paths)?;
    runtime.reload()?;
    println!(
        "Saved ADI configuration to {}",
        runtime.paths.ai_config.display()
    );
    Ok(())
}

async fn cmd_providers(runtime: &mut AdiRuntime, rest: &[String]) -> Result<()> {
    match rest.first().map(|s| s.as_str()) {
        None | Some("list") => {
            if runtime.config.providers.is_empty() {
                println!("No providers configured.");
            }
            for (id, cfg) in &runtime.config.providers {
                println!(
                    "{id}\ttype={}\tlocal={}\tbase={}",
                    cfg.kind,
                    cfg.is_local(),
                    cfg.base_url.clone().unwrap_or_else(|| "(default)".into())
                );
            }
            Ok(())
        }
        Some("add") => cmd_setup(runtime, &rest[1..]),
        Some("remove") => {
            let id = rest
                .get(1)
                .ok_or_else(|| AiError::msg("usage: adesh ai providers remove <id>"))?;
            runtime.config.providers.remove(id);
            runtime.config.models.retain(|_, m| m.provider != *id);
            delete_api_key(&runtime.paths, id)?;
            runtime.config.save(&runtime.paths)?;
            runtime.reload()?;
            println!("Removed provider `{id}`");
            Ok(())
        }
        Some("test") => {
            let id = rest
                .get(1)
                .cloned()
                .or_else(|| runtime.config.current_provider.clone())
                .ok_or_else(|| AiError::msg("no provider selected"))?;
            let provider = runtime.registry.get(&id)?;
            let started = std::time::Instant::now();
            match provider.test_connection().await {
                Ok(result) => {
                    reliability::store_health(
                        &runtime.paths,
                        reliability::health_now(
                            &id,
                            true,
                            started.elapsed().as_millis() as u64,
                            &result,
                        ),
                    )?;
                    println!("{id}: {result}");
                    Ok(())
                }
                Err(err) => {
                    let _ = reliability::store_health(
                        &runtime.paths,
                        reliability::health_now(
                            &id,
                            false,
                            started.elapsed().as_millis() as u64,
                            &err.to_string(),
                        ),
                    );
                    Err(err)
                }
            }
        }
        Some("health") => {
            let health = reliability::load_health(&runtime.paths)?;
            if health.is_empty() {
                println!("no provider health records yet");
            }
            for (id, record) in health {
                println!(
                    "{id}\tok={}\tlatency_ms={}\t{}",
                    record.ok, record.latency_ms, record.detail
                );
            }
            Ok(())
        }
        Some("config") => {
            println!(
                "{}",
                toml::to_string_pretty(&runtime.config).unwrap_or_default()
            );
            Ok(())
        }
        Some(other) => Err(AiError::msg(format!(
            "unknown providers subcommand `{other}`"
        ))),
    }
}

async fn cmd_models(runtime: &mut AdiRuntime, rest: &[String]) -> Result<()> {
    match rest.first().map(|s| s.as_str()) {
        None | Some("list") => {
            for (alias, model) in &runtime.config.models {
                println!("{alias}\t{} / {}", model.provider, model.model);
            }
            Ok(())
        }
        Some("discover") => {
            let id = rest
                .get(1)
                .cloned()
                .or_else(|| runtime.config.current_provider.clone())
                .ok_or_else(|| AiError::msg("no provider selected"))?;
            let provider = runtime.registry.get(&id)?;
            for model in provider.list_models().await? {
                println!("{}", model.id);
            }
            Ok(())
        }
        Some("add") => {
            let alias = rest.get(1).ok_or_else(|| {
                AiError::msg("usage: adesh ai models add <alias> --provider <id> --model <name>")
            })?;
            let provider = flag_value(rest, "--provider")
                .ok_or_else(|| AiError::msg("--provider is required"))?;
            let model =
                flag_value(rest, "--model").ok_or_else(|| AiError::msg("--model is required"))?;
            runtime.config.models.insert(
                alias.clone(),
                ModelConfig {
                    provider,
                    model,
                    context_window: None,
                    latency_hint_ms: None,
                    coding: false,
                    reasoning: false,
                    ..ModelConfig::default()
                },
            );
            runtime.config.save(&runtime.paths)?;
            println!("Added model `{alias}`");
            Ok(())
        }
        Some("remove") => {
            let alias = rest
                .get(1)
                .ok_or_else(|| AiError::msg("usage: adesh ai models remove <alias>"))?;
            runtime.config.models.remove(alias);
            runtime.config.save(&runtime.paths)?;
            println!("Removed model `{alias}`");
            Ok(())
        }
        Some(other) => Err(AiError::msg(format!("unknown models subcommand `{other}`"))),
    }
}

fn cmd_use(runtime: &mut AdiRuntime, value: Option<&str>, model: bool) -> Result<()> {
    let value = value.ok_or_else(|| AiError::msg("missing name"))?;
    if model {
        if !runtime.config.models.contains_key(value) {
            return Err(AiError::msg(format!("unknown model alias `{value}`")));
        }
        runtime.config.current_model = Some(value.to_string());
        if let Some(cfg) = runtime.config.models.get(value) {
            runtime.config.current_provider = Some(cfg.provider.clone());
        }
    } else {
        if !runtime.config.providers.contains_key(value) {
            return Err(AiError::msg(format!("unknown provider `{value}`")));
        }
        runtime.config.current_provider = Some(value.to_string());
        if let Some((alias, _)) = runtime
            .config
            .models
            .iter()
            .find(|(_, m)| m.provider == value)
        {
            runtime.config.current_model = Some(alias.clone());
        }
    }
    runtime.config.save(&runtime.paths)?;
    cmd_current(runtime)
}

fn cmd_current(runtime: &AdiRuntime) -> Result<()> {
    println!(
        "provider={} model={} mode={}",
        runtime
            .config
            .current_provider
            .as_deref()
            .unwrap_or("(none)"),
        runtime.config.current_model.as_deref().unwrap_or("(none)"),
        runtime.config.mode.as_str()
    );
    Ok(())
}

fn cmd_mode(runtime: &mut AdiRuntime, value: Option<&str>) -> Result<()> {
    if let Some(value) = value {
        let mode =
            AiMode::parse(value).ok_or_else(|| AiError::msg(format!("unknown mode `{value}`")))?;
        runtime.config.mode = mode;
        runtime.config.save(&runtime.paths)?;
        runtime.reload()?;
    }
    println!("mode={}", runtime.config.mode.as_str());
    Ok(())
}

async fn cmd_complete(
    runtime: &AdiRuntime,
    prompt: &str,
    model: Option<&str>,
    agent: Option<&str>,
    stream: bool,
) -> Result<()> {
    if prompt.trim().is_empty() {
        return Err(AiError::msg("missing prompt"));
    }
    let mut printed = false;
    let mut on_chunk = |delta: &str| {
        printed = true;
        print!("{delta}");
        let _ = io::stdout().flush();
    };
    let response = runtime
        .complete(prompt, model, agent, stream, Some(&mut on_chunk))
        .await?;
    if stream && printed {
        println!();
    } else {
        println!("{}", response.content);
    }
    eprintln!("[{} / {}]", response.provider, response.model);
    Ok(())
}

async fn cmd_chat(
    runtime: &AdiRuntime,
    model: Option<&str>,
    agent: Option<&str>,
    resume_id: Option<&str>,
) -> Result<()> {
    if !runtime.config.is_configured() {
        return Err(AiError::msg(
            "ADI is not configured. Run `adesh ai setup --provider ollama --model <name>`.",
        ));
    }
    let mut session = if let Some(id) = resume_id {
        sessions::load(&runtime.paths, id)?
    } else {
        runtime.new_session(agent.map(str::to_string), model.map(str::to_string))?
    };
    let agent = agent.or(session.agent.as_deref());
    let model = model.or(session.model.as_deref());
    if resume_id.is_some() {
        println!(
            "ADI chat session {} resumed with {} messages. Type /exit to quit.",
            session.id,
            session.messages.len()
        );
    } else {
        println!("ADI chat session {}. Type /exit to quit.", session.id);
    }
    let stdin = io::stdin();
    loop {
        print!("> ");
        io::stdout().flush()?;
        let mut line = String::new();
        if stdin.lock().read_line(&mut line)? == 0 {
            break;
        }
        let line = line.trim();
        if line.is_empty() {
            continue;
        }
        if line == "/exit" || line == "/quit" {
            break;
        }
        let history = session.messages.clone();
        let response = runtime
            .complete_with_history(
                line,
                model,
                agent,
                true,
                Some(&mut |d| {
                    print!("{d}");
                    let _ = io::stdout().flush();
                }),
                &history,
            )
            .await?;
        println!();
        session.messages.push(crate::types::ChatMessage::user(line));
        session
            .messages
            .push(crate::types::ChatMessage::assistant(response.content));
        session.updated_at = chrono::Utc::now().to_rfc3339();
        sessions::save(&runtime.paths, &session)?;
    }
    Ok(())
}

fn cmd_diagnose(runtime: &AdiRuntime, rest: &[String]) -> Result<()> {
    let path = positional(rest)
        .first()
        .cloned()
        .ok_or_else(|| AiError::msg("usage: adesh ai diagnose <file.adesh>"))?;
    let report = runtime.diagnose_file(PathBuf::from(&path).as_path())?;
    println!("{}", serde_json::to_string_pretty(&report)?);
    if report.ok {
        Ok(())
    } else {
        Err(AiError::msg(report.summary))
    }
}

async fn cmd_fix(runtime: &AdiRuntime, rest: &[String], assume_yes: bool) -> Result<()> {
    let path = positional(rest)
        .first()
        .cloned()
        .ok_or_else(|| AiError::msg("usage: adesh ai fix <file.adesh> [--yes]"))?;
    let apply = rest.iter().any(|a| a == "--apply");
    let output = runtime
        .fix_file(PathBuf::from(path).as_path(), apply, assume_yes)
        .await?;
    println!("{output}");
    Ok(())
}

fn cmd_knowledge(runtime: &AdiRuntime, rest: &[String]) -> Result<()> {
    match rest.first().map(|s| s.as_str()).unwrap_or("status") {
        "index" | "update" => {
            let index = RagIndex::open(&runtime.paths)?;
            let mut n = 0;
            for root in knowledge::knowledge_roots(&runtime.project_root, repo_root().as_deref()) {
                n += index.index_path(&root)?;
            }
            println!("indexed {n} new chunk(s)");
            Ok(())
        }
        "search" => {
            let query = rest[1..].join(" ");
            let index = RagIndex::open(&runtime.paths)?;
            for hit in index.search(&query, 8)? {
                println!(
                    "{:.3}\t{}\t{}",
                    hit.score,
                    hit.source,
                    hit.snippet.replace('\n', " ")
                );
            }
            Ok(())
        }
        "verify" => {
            let missing = knowledge::missing_knowledge_files(&runtime.project_root);
            if missing.is_empty() {
                println!("knowledge roots look present");
            } else {
                for item in missing {
                    println!("warning: {item}");
                }
            }
            Ok(())
        }
        "status" => {
            let files =
                knowledge::discover_instruction_files(&runtime.project_root, &runtime.project_root);
            println!("instruction files: {}", files.len());
            for file in files {
                println!("  {}", file.display());
            }
            println!(
                "knowledge roots: {}",
                knowledge::knowledge_roots(&runtime.project_root, repo_root().as_deref()).len()
            );
            for root in knowledge::knowledge_roots(&runtime.project_root, repo_root().as_deref()) {
                println!("  {}", root.display());
            }
            Ok(())
        }
        other => Err(AiError::msg(format!(
            "unknown knowledge subcommand `{other}`"
        ))),
    }
}

fn cmd_rag(runtime: &AdiRuntime, rest: &[String]) -> Result<()> {
    match rest.first().map(|s| s.as_str()).unwrap_or("status") {
        "index" => cmd_knowledge(runtime, &["index".into()]),
        "rebuild" => {
            let index = RagIndex::open(&runtime.paths)?;
            index.rebuild()?;
            cmd_knowledge(runtime, &["index".into()])
        }
        "search" => {
            let mut args = vec!["search".to_string()];
            args.extend(rest.iter().skip(1).cloned());
            cmd_knowledge(runtime, &args)
        }
        "status" => {
            let index = RagIndex::open(&runtime.paths)?;
            let (sources, chunks) = index.stats()?;
            println!("rag sources={sources} chunks={chunks}");
            Ok(())
        }
        other => Err(AiError::msg(format!("unknown rag subcommand `{other}`"))),
    }
}

fn cmd_memory(runtime: &AdiRuntime, rest: &[String]) -> Result<()> {
    let store = MemoryStore::open(&runtime.paths)?;
    match rest.first().map(|s| s.as_str()).unwrap_or("show") {
        "show" => {
            for record in store.list(None)? {
                println!("{}\t{}\t{}", record.id, record.scope, record.content);
            }
            Ok(())
        }
        "search" => {
            let query = rest[1..].join(" ");
            for record in store.search(&query)? {
                println!("{}\t{}", record.id, record.content);
            }
            Ok(())
        }
        "inspect" => {
            let id = rest
                .get(1)
                .ok_or_else(|| AiError::msg("missing memory id"))?;
            match store.get(id)? {
                Some(record) => println!("{}", serde_json::to_string_pretty(&record)?),
                None => return Err(AiError::msg("memory record not found")),
            }
            Ok(())
        }
        "edit" => {
            let id = rest
                .get(1)
                .ok_or_else(|| AiError::msg("missing memory id"))?;
            let content = rest[2..].join(" ");
            store.update(id, &content)?;
            println!("updated {id}");
            Ok(())
        }
        "delete" => {
            let id = rest
                .get(1)
                .ok_or_else(|| AiError::msg("missing memory id"))?;
            store.delete(id)?;
            println!("deleted {id}");
            Ok(())
        }
        "rebuild" => {
            store.rebuild()?;
            println!("memory cleared");
            Ok(())
        }
        "stats" => {
            let (memory, usage) = store.stats()?;
            println!("memory_records={memory} usage_events={usage}");
            Ok(())
        }
        "remember" => {
            let content = rest[1..].join(" ");
            let record = store.insert("project", "note", &content, "user")?;
            let project = crate::memory_layers::project_id(&runtime.project_root);
            store.set_project(&record.id, &project, "")?;
            println!("{}", record.id);
            Ok(())
        }
        "layer" => {
            let layer = crate::memory_layers::MemoryLayer::parse(rest.get(1).map(|s| s.as_str()).unwrap_or(""))
                .ok_or_else(|| AiError::msg("usage: adesh ai memory layer <conversation|working|episodic|semantic|procedural|code|agent> <content>"))?;
            let content = rest[2..].join(" ");
            let project = crate::memory_layers::project_id(&runtime.project_root);
            let record = crate::memory_layers::save_layer_for_project(
                &store,
                layer,
                None,
                &content,
                "user",
                Some(&project),
            )?;
            println!("{}", record.id);
            Ok(())
        }
        "retrieve" => {
            let query = rest[1..].join(" ");
            let project = crate::memory_layers::project_id(&runtime.project_root);
            for hit in crate::memory_layers::retrieve_for_project(
                &store,
                &query,
                None,
                None,
                Some(&project),
                12,
            )? {
                println!("{:.3}\t{}\t{}", hit.score, hit.layer, hit.record.content);
            }
            Ok(())
        }
        "consolidate" => {
            let layer = crate::memory_layers::MemoryLayer::parse(
                rest.get(1).map(|s| s.as_str()).unwrap_or("semantic"),
            )
            .ok_or_else(|| AiError::msg("unknown memory layer"))?;
            let removed = crate::memory_layers::consolidate(&store, layer)?;
            println!("removed {removed} duplicate record(s)");
            Ok(())
        }
        "export" => {
            println!(
                "{}",
                serde_json::to_string_pretty(&crate::memory_layers::export_records(&store)?)?
            );
            Ok(())
        }
        "backup" => {
            let stamp = std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|d| d.as_secs())
                .unwrap_or(0);
            let dest = runtime
                .paths
                .memory_dir
                .join("backups")
                .join(format!("memory-{stamp}.sqlite"));
            store.backup_to(&dest)?;
            prune_memory_backups(&runtime.paths.memory_dir.join("backups"), 5)?;
            println!("{}", dest.display());
            Ok(())
        }
        "retain" => {
            let removed = store.prune_expired()?;
            println!("removed {removed} expired memory record(s)");
            Ok(())
        }
        other => Err(AiError::msg(format!("unknown memory subcommand `{other}`"))),
    }
}

fn cmd_permissions(runtime: &AdiRuntime, rest: &[String]) -> Result<()> {
    let path = AdiPaths::project_permissions(&runtime.project_root);
    let mut profile = PermissionProfile::load(&path)?;
    match rest.first().map(|s| s.as_str()).unwrap_or("show") {
        "show" | "permissions" => {
            println!("{}", toml::to_string_pretty(&profile).unwrap_or_default());
            Ok(())
        }
        "set" => {
            let key = rest
                .get(1)
                .ok_or_else(|| AiError::msg("missing permission name"))?;
            let value = rest
                .get(2)
                .ok_or_else(|| AiError::msg("missing permission level"))?;
            let level = match value.as_str() {
                "allow" => PermissionLevel::Allow,
                "approval" => PermissionLevel::Approval,
                "deny" => PermissionLevel::Deny,
                other => return Err(AiError::msg(format!("unknown level `{other}`"))),
            };
            profile.set(key, level)?;
            profile.save(&path)?;
            println!("updated {key}");
            Ok(())
        }
        other => Err(AiError::msg(format!(
            "unknown permissions subcommand `{other}`"
        ))),
    }
}

fn cmd_security(runtime: &AdiRuntime, rest: &[String], json: bool) -> Result<()> {
    let target = positional(rest)
        .iter()
        .find(|a| *a != "scan")
        .cloned()
        .unwrap_or_else(|| runtime.project_root.display().to_string());
    let path = PathBuf::from(&target);
    let mut findings = Vec::new();
    let mut files = 0;
    if path.is_file() {
        let source = std::fs::read_to_string(&path)?;
        files = 1;
        findings.extend(security::scan_source(&target, &source));
    } else {
        for entry in walkdir::WalkDir::new(&path)
            .into_iter()
            .filter_map(|e| e.ok())
        {
            if entry.path().extension().and_then(|e| e.to_str()) == Some("adesh")
                && let Ok(source) = std::fs::read_to_string(entry.path())
            {
                files += 1;
                findings.extend(security::scan_source(
                    &entry.path().display().to_string(),
                    &source,
                ));
            }
        }
    }
    if json {
        println!("{}", serde_json::to_string_pretty(&findings)?);
        return Ok(());
    }
    for finding in &findings {
        let doubt = if finding.verified {
            ""
        } else {
            " (please check)"
        };
        println!(
            "{}: {} [{}]{doubt}",
            finding.severity, finding.message, finding.kind
        );
    }
    println!("{files} file(s) scanned, {} finding(s)", findings.len());
    Ok(())
}

fn cmd_audit(runtime: &AdiRuntime) -> Result<()> {
    for event in audit::read_all(&runtime.paths)? {
        println!("{}\t{}\t{}", event.ts, event.kind, event.detail);
    }
    Ok(())
}

async fn cmd_sessions(runtime: &AdiRuntime, rest: &[String]) -> Result<()> {
    match rest.first().map(|s| s.as_str()).unwrap_or("list") {
        "list" | "sessions" => {
            for session in sessions::list(&runtime.paths)? {
                println!("{}\t{} messages", session.id, session.messages.len());
            }
            Ok(())
        }
        "show" => {
            let id = rest
                .get(1)
                .ok_or_else(|| AiError::msg("missing session id"))?;
            println!(
                "{}",
                serde_json::to_string_pretty(&sessions::load(&runtime.paths, id)?)?
            );
            Ok(())
        }
        "resume" => {
            let id = rest
                .get(1)
                .ok_or_else(|| AiError::msg("missing session id"))?;
            cmd_chat(runtime, None, None, Some(id)).await
        }
        "delete" => {
            let id = rest
                .get(1)
                .ok_or_else(|| AiError::msg("missing session id"))?;
            sessions::delete(&runtime.paths, id)?;
            println!("deleted {id}");
            Ok(())
        }
        other => Err(AiError::msg(format!(
            "unknown sessions subcommand `{other}`"
        ))),
    }
}

async fn cmd_workflow(runtime: &AdiRuntime, rest: &[String]) -> Result<()> {
    match rest.first().map(|s| s.as_str()).unwrap_or("list") {
        "list" => {
            println!("fix-compilation-errors");
            println!("create-project");
            println!("security-review");
            println!("engineer");
            Ok(())
        }
        "inspect" => {
            let name = rest
                .get(1)
                .map(|s| s.as_str())
                .unwrap_or("fix-compilation-errors");
            match name {
                "fix-compilation-errors" => {
                    println!(
                        "fix-compilation-errors: diagnose -> retrieve -> propose patch -> recompile"
                    );
                }
                "create-project" => {
                    println!("create-project: list the current project layout");
                }
                "security-review" => {
                    println!(
                        "security-review: deterministic source scan plus compiler diagnostics"
                    );
                }
                "engineer" => {
                    println!(
                        "engineer: PLAN -> INSPECT -> IMPLEMENT (read-only tools) -> COMPILE -> TEST gate -> REVIEW -> REPORT; --yes required"
                    );
                }
                other => return Err(AiError::msg(format!("unknown workflow `{other}`"))),
            }
            Ok(())
        }
        "run" => {
            run_workflow(
                runtime,
                rest.get(1).map(|s| s.as_str()).unwrap_or(""),
                rest.get(2..).unwrap_or(&[]),
            )
            .await
        }
        "resume" => {
            let last = load_last_workflow(&runtime.paths.workflows_dir)?;
            println!("resuming workflow {}", last.name);
            run_workflow(runtime, &last.name, &last.args).await
        }
        other => Err(AiError::msg(format!(
            "unknown workflow subcommand `{other}`"
        ))),
    }
}

#[derive(serde::Serialize, serde::Deserialize)]
struct LastWorkflow {
    name: String,
    args: Vec<String>,
}

fn last_workflow_path(workflows_dir: &std::path::Path) -> PathBuf {
    workflows_dir.join("last.json")
}

fn save_last_workflow(workflows_dir: &std::path::Path, name: &str, args: &[String]) -> Result<()> {
    std::fs::create_dir_all(workflows_dir)?;
    let record = LastWorkflow {
        name: name.to_string(),
        args: args.to_vec(),
    };
    std::fs::write(
        last_workflow_path(workflows_dir),
        serde_json::to_vec_pretty(&record)?,
    )?;
    Ok(())
}

fn load_last_workflow(workflows_dir: &std::path::Path) -> Result<LastWorkflow> {
    let path = last_workflow_path(workflows_dir);
    if !path.exists() {
        return Err(AiError::msg(
            "no workflow has been run yet; use `adesh ai workflow run <name>`",
        ));
    }
    Ok(serde_json::from_slice(&std::fs::read(path)?)?)
}

async fn run_workflow(runtime: &AdiRuntime, name: &str, args: &[String]) -> Result<()> {
    if !matches!(
        name,
        "security-review" | "create-project" | "fix-compilation-errors" | "engineer"
    ) {
        return Err(AiError::msg(format!("unknown workflow `{name}`")));
    }
    save_last_workflow(&runtime.paths.workflows_dir, name, args)?;
    match name {
        "security-review" => cmd_security(runtime, &["scan".into()], false),
        "create-project" => cmd_project(runtime, &["analyze".into()]),
        "fix-compilation-errors" => {
            let path = args.first().ok_or_else(|| {
                AiError::msg("usage: adesh ai workflow run fix-compilation-errors <file>")
            })?;
            cmd_fix(runtime, std::slice::from_ref(path), false).await
        }
        "engineer" => {
            let task = args
                .iter()
                .filter(|a| *a != "--yes" && *a != "--apply")
                .cloned()
                .collect::<Vec<_>>()
                .join(" ");
            if task.trim().is_empty() {
                return Err(AiError::msg(
                    "usage: adesh ai workflow run engineer <task> [--yes]",
                ));
            }
            let assume_yes = args.iter().any(|a| a == "--yes");
            let report = workflow::run_engineering_workflow(runtime, &task, assume_yes).await?;
            println!("{}", serde_json::to_string_pretty(&report)?);
            if report.status == "approval-required" {
                return Err(AiError::ApprovalRequired(
                    "engineering workflow requires --yes after you review the plan".into(),
                ));
            }
            Ok(())
        }
        other => Err(AiError::msg(format!("unknown workflow `{other}`"))),
    }
}

async fn cmd_agent(runtime: &AdiRuntime, rest: &[String], model: Option<&str>) -> Result<()> {
    match rest.first().map(|s| s.as_str()).unwrap_or("list") {
        "list" => {
            for agent in all_agents(&runtime.paths.agents_dir) {
                println!("{}\t{}", agent.id, agent.responsibility);
            }
            Ok(())
        }
        "inspect" => {
            let id = rest
                .get(1)
                .ok_or_else(|| AiError::msg("missing agent id"))?;
            let agent = find_agent_with_custom(&runtime.paths.agents_dir, id)
                .ok_or_else(|| AiError::msg("unknown agent"))?;
            println!("{}", serde_json::to_string_pretty(&agent)?);
            Ok(())
        }
        "validate" => {
            let mut missing = 0;
            for agent in all_agents(&runtime.paths.agents_dir) {
                let builtin = crate::agents::find_agent(&agent.id).is_some();
                let resolved = if builtin {
                    knowledge::resolve_agent_instruction(
                        &runtime.project_root,
                        &agent.instruction_file,
                    )
                    .is_some()
                } else {
                    agent
                        .instructions
                        .as_deref()
                        .is_some_and(|text| !text.trim().is_empty())
                        || (!agent.instruction_file.is_empty()
                            && runtime
                                .paths
                                .agents_dir
                                .join(&agent.instruction_file)
                                .exists())
                };
                if !resolved {
                    println!("missing instruction file for {}", agent.id);
                    missing += 1;
                }
            }
            if missing == 0 {
                println!(
                    "{} agents registered",
                    all_agents(&runtime.paths.agents_dir).len()
                );
                Ok(())
            } else {
                Err(AiError::msg(format!(
                    "{missing} agent instruction file(s) missing"
                )))
            }
        }
        "create" => {
            let spec_path = rest
                .get(1)
                .ok_or_else(|| AiError::msg("usage: adesh ai agent create <spec.json>"))?;
            let spec = load_custom_agent_file(PathBuf::from(spec_path).as_path())?;
            let stored = save_custom_agent(&runtime.paths.agents_dir, &spec)?;
            println!("saved custom agent {} to {}", spec.id, stored.display());
            Ok(())
        }
        "run" => {
            let id = rest
                .get(1)
                .ok_or_else(|| AiError::msg("missing agent id"))?;
            let task = rest[2..]
                .iter()
                .filter(|a| *a != "--yes" && *a != "--json")
                .cloned()
                .collect::<Vec<_>>()
                .join(" ");
            cmd_complete(runtime, &task, model, Some(id), true).await
        }
        "exec" => {
            let id = rest.get(1).ok_or_else(|| {
                AiError::msg(
                    "usage: adesh ai agent exec <id> <task> [--yes] [--resume <checkpoint>]",
                )
            })?;
            let resume = flag_value(rest, "--resume");
            let task = rest[2..]
                .iter()
                .filter(|a| {
                    *a != "--yes"
                        && *a != "--json"
                        && *a != "--resume"
                        && resume.as_deref() != Some(a.as_str())
                })
                .cloned()
                .collect::<Vec<_>>()
                .join(" ");
            let assume_yes = rest.iter().any(|a| a == "--yes");
            let checkpoint =
                agent_loop::run_agent(runtime, id, &task, assume_yes, resume.as_deref()).await?;
            println!("{}", checkpoint.report);
            eprintln!(
                "checkpoint={} status={} steps={}",
                checkpoint.id, checkpoint.status, checkpoint.step
            );
            Ok(())
        }
        "checkpoints" => {
            for entry in std::fs::read_dir(&runtime.paths.checkpoints_dir)? {
                let entry = entry?;
                if entry.path().extension().and_then(|e| e.to_str()) == Some("json") {
                    println!("{}", entry.path().display());
                }
            }
            Ok(())
        }
        "cancel" => {
            let id = rest
                .get(1)
                .ok_or_else(|| AiError::msg("usage: adesh ai agent cancel <checkpoint-id>"))?;
            let checkpoint = agent_loop::cancel_checkpoint(&runtime.paths, id)?;
            println!("cancelled {}", checkpoint.id);
            Ok(())
        }
        other => Err(AiError::msg(format!("unknown agent subcommand `{other}`"))),
    }
}

fn cmd_index(runtime: &AdiRuntime, rest: &[String]) -> Result<()> {
    let index = CodeIndex::open(&runtime.paths)?;
    match rest.first().map(|s| s.as_str()).unwrap_or("status") {
        "index" | "update" => {
            let n = index.index_tree(&runtime.project_root)?;
            println!("indexed {n} changed file(s)");
            Ok(())
        }
        "search" => {
            let query = rest[1..].join(" ");
            for hit in index.search(&query, 20)? {
                println!("{} {} {}:{}", hit.kind, hit.name, hit.path, hit.line);
            }
            Ok(())
        }
        "deps" => {
            let path = rest.get(1).map(|s| s.as_str()).unwrap_or("");
            for (file, target) in index.deps(path)? {
                println!("{file} -> {target}");
            }
            Ok(())
        }
        "calls" => {
            let name = rest
                .get(1)
                .ok_or_else(|| AiError::msg("usage: adesh ai index calls <name>"))?;
            for (path, caller, callee, line) in index.calls(name)? {
                println!("{path}:{line} {caller} -> {callee}");
            }
            Ok(())
        }
        "status" => {
            let (files, symbols, refs) = index.stats()?;
            println!("index files={files} symbols={symbols} refs={refs}");
            Ok(())
        }
        other => Err(AiError::msg(format!("unknown index subcommand `{other}`"))),
    }
}

fn sandbox_source(runtime: &AdiRuntime, path: &str) -> Result<(String, String)> {
    let perms = PermissionProfile::load(&AdiPaths::project_permissions(&runtime.project_root))?;
    let sandbox = FsSandbox::new(runtime.project_root.clone(), perms, false, false)?;
    // A path is meant from where the command runs, which can be below the project.
    let here = std::env::current_dir()?.join(path);
    let target = if here.exists() {
        here.display().to_string()
    } else {
        path.to_string()
    };
    let source = sandbox.read_file(&target)?;
    Ok((path.to_string(), source))
}

fn cmd_intel(runtime: &AdiRuntime, rest: &[String]) -> Result<()> {
    match rest.first().map(|s| s.as_str()).unwrap_or("backends") {
        "explain" => {
            let path = rest
                .get(1)
                .ok_or_else(|| AiError::msg("usage: adesh ai intel explain <file>"))?;
            let (display, source) = sandbox_source(runtime, path)?;
            let report = runtime.compiler.diagnose_source(Some(&display), &source);
            print!("{}", intel::explain_report(&report, &source));
            Ok(())
        }
        "ownership" => {
            let path = rest
                .get(1)
                .ok_or_else(|| AiError::msg("usage: adesh ai intel ownership <file>"))?;
            let (display, source) = sandbox_source(runtime, path)?;
            let report = runtime.compiler.diagnose_source(Some(&display), &source);
            print!("{}", intel::explain_report(&report, &source));
            print!("{}", intel::explain_ownership_from_report(&report));
            Ok(())
        }
        "ir" => {
            let path = rest.get(1).ok_or_else(|| {
                AiError::msg("usage: adesh ai intel ir <file> ast|hir|mir|lir|vir|ssa|machine|cfg|optimize|regalloc|link")
            })?;
            let stage = rest.get(2).map(|s| s.as_str()).unwrap_or("ast");
            let (display, source) = sandbox_source(runtime, path)?;
            let rendered = match stage {
                "ast" => runtime.compiler.inspect_ast(Some(&display), &source),
                "hir" => runtime.compiler.inspect_hir(Some(&display), &source),
                "mir" => runtime.compiler.inspect_mir(Some(&display), &source),
                "lir" => runtime.compiler.inspect_lir(Some(&display), &source),
                "vir" => runtime.compiler.inspect_vir(Some(&display), &source),
                "ssa" => runtime.compiler.inspect_ssa(Some(&display), &source),
                "machine" => runtime.compiler.inspect_machine(Some(&display), &source),
                "cfg" => runtime.compiler.inspect_cfg(Some(&display), &source),
                "optimize" => runtime.compiler.inspect_optimize(Some(&display), &source),
                "regalloc" => runtime.compiler.inspect_regalloc(Some(&display), &source),
                "link" => runtime.compiler.inspect_link(Some(&display), &source),
                other => {
                    return Err(AiError::msg(format!(
                        "unknown IR stage `{other}`; use ast, hir, mir, lir, vir, ssa, machine, cfg, optimize, regalloc, or link"
                    )));
                }
            }
            .map_err(AiError::msg)?;
            println!("IR stage `{stage}` from the current compiler:\n{rendered}");
            Ok(())
        }
        "backends" => {
            print!("{}", intel::backend_notes(&runtime.project_root));
            Ok(())
        }
        "trace" => {
            let path = rest
                .get(1)
                .ok_or_else(|| AiError::msg("usage: adesh ai intel trace <file>"))?;
            let (display, source) = sandbox_source(runtime, path)?;
            print!(
                "{}",
                runtime
                    .compiler
                    .trace_pipeline(Some(&display), &source)
                    .map_err(AiError::msg)?
            );
            Ok(())
        }
        "ownership-mir" => {
            let path = rest
                .get(1)
                .ok_or_else(|| AiError::msg("usage: adesh ai intel ownership-mir <file>"))?;
            let (display, source) = sandbox_source(runtime, path)?;
            print!(
                "{}",
                runtime
                    .compiler
                    .analyze_ownership(Some(&display), &source)
                    .map_err(AiError::msg)?
            );
            Ok(())
        }
        "async" => {
            let path = rest
                .get(1)
                .ok_or_else(|| AiError::msg("usage: adesh ai intel async <file>"))?;
            let (display, source) = sandbox_source(runtime, path)?;
            print!(
                "{}",
                runtime
                    .compiler
                    .analyze_async(Some(&display), &source)
                    .map_err(AiError::msg)?
            );
            Ok(())
        }
        "memory" => {
            let path = rest
                .get(1)
                .ok_or_else(|| AiError::msg("usage: adesh ai intel memory <file>"))?;
            let (display, source) = sandbox_source(runtime, path)?;
            for finding in intel::scan_memory_patterns(&source) {
                println!("{finding}");
            }
            let report = runtime.compiler.diagnose_source(Some(&display), &source);
            print!("{}", intel::explain_report(&report, &source));
            Ok(())
        }
        other => Err(AiError::msg(format!("unknown intel subcommand `{other}`"))),
    }
}

fn cmd_context(runtime: &AdiRuntime, rest: &[String]) -> Result<()> {
    let prompt = rest
        .iter()
        .filter(|a| *a != "--json")
        .cloned()
        .collect::<Vec<_>>()
        .join(" ");
    if prompt.trim().is_empty() {
        return Err(AiError::msg("usage: adesh ai context <prompt>"));
    }
    let budget = runtime.context_budget();
    let history: Vec<ChatMessage> = Vec::new();
    let packet = context::assemble(
        &["ADI context preview".into()],
        &[],
        &history,
        &prompt,
        &budget,
    );
    println!(
        "system_chars={} history={} summary={} tokens~{}",
        packet.system.chars().count(),
        packet.history.len(),
        packet.summary.is_some(),
        ContextBudget::estimate_tokens(&packet.system) + ContextBudget::estimate_tokens(&prompt)
    );
    Ok(())
}

fn cmd_bench(runtime: &AdiRuntime, json: bool) -> Result<()> {
    let results = bench::run(&runtime.paths, &runtime.project_root)?;
    if json {
        let payload: Vec<_> = results
            .iter()
            .map(|r| {
                serde_json::json!({
                    "name": r.name,
                    "millis": r.millis,
                    "detail": r.detail,
                })
            })
            .collect();
        println!("{}", serde_json::to_string_pretty(&payload)?);
        return Ok(());
    }
    for result in results {
        println!("{} {}ms {}", result.name, result.millis, result.detail);
    }
    Ok(())
}

fn cmd_project(runtime: &AdiRuntime, rest: &[String]) -> Result<()> {
    let perms = PermissionProfile::load(&AdiPaths::project_permissions(&runtime.project_root))?;
    let sandbox = FsSandbox::new(runtime.project_root.clone(), perms, false, false)?;
    match rest.first().map(|s| s.as_str()).unwrap_or("analyze") {
        "analyze" | "understand" | "map" | "plan" => {
            println!("project root: {}", runtime.project_root.display());
            for entry in sandbox.list_directory(".")? {
                println!("  {entry}");
            }
            Ok(())
        }
        other => Err(AiError::msg(format!(
            "unknown project subcommand `{other}`"
        ))),
    }
}

fn cmd_stats(runtime: &AdiRuntime, cmd: &str) -> Result<()> {
    let store = MemoryStore::open(&runtime.paths)?;
    let (memory, usage) = store.stats()?;
    println!("command={cmd} memory_records={memory} usage_events={usage}");
    if cmd == "cost" {
        let priced = runtime
            .config
            .models
            .values()
            .any(|m| m.input_price_per_mtok.is_some());
        if priced {
            println!(
                "cost estimates use configured input_price_per_mtok / output_price_per_mtok when providers report token usage"
            );
        } else {
            println!(
                "cost estimates are shown only when a provider reports usage and pricing is configured; none is configured."
            );
        }
    }
    Ok(())
}

fn build_file_prompt(cmd: &str, target: &str) -> Result<String> {
    let path = PathBuf::from(target);
    if path.exists() {
        let source = std::fs::read_to_string(&path)?;
        Ok(format!(
            "{cmd} the following Adesh source from `{}`:\n```\n{}\n```",
            path.display(),
            source
        ))
    } else {
        Ok(format!("{cmd}: {target}"))
    }
}

fn prune_memory_backups(dir: &std::path::Path, keep: usize) -> Result<()> {
    if !dir.exists() {
        return Ok(());
    }
    let mut files: Vec<_> = std::fs::read_dir(dir)?
        .filter_map(|entry| entry.ok())
        .map(|entry| entry.path())
        .filter(|path| path.extension().and_then(|ext| ext.to_str()) == Some("sqlite"))
        .collect();
    files.sort();
    if files.len() > keep {
        for path in files.iter().take(files.len() - keep) {
            let _ = std::fs::remove_file(path);
        }
    }
    Ok(())
}

fn flag_value(args: &[String], name: &str) -> Option<String> {
    args.windows(2).find(|w| w[0] == name).map(|w| w[1].clone())
}

fn positional(args: &[String]) -> Vec<String> {
    let mut out = Vec::new();
    let mut skip = false;
    for arg in args {
        if skip {
            skip = false;
            continue;
        }
        if arg.starts_with("--") {
            if arg.contains('=') {
                continue;
            }
            if matches!(
                arg.as_str(),
                "--json" | "--yes" | "--apply" | "--stream" | "--api-key-stdin"
            ) {
                continue;
            }
            skip = true;
            continue;
        }
        out.push(arg.clone());
    }
    out
}

async fn cmd_mcp(runtime: &AdiRuntime, rest: &[String], assume_yes: bool) -> Result<()> {
    match rest.first().map(|s| s.as_str()).unwrap_or("list") {
        "list" | "status" => {
            print!(
                "{}",
                crate::mcp::inspect_status(&runtime.paths, &runtime.project_root)?
            );
            Ok(())
        }
        "add" => {
            let name = rest.get(1).ok_or_else(|| {
                AiError::msg("usage: adesh ai mcp add <name> --command <bin>|--url <url>")
            })?;
            let command = flag_value(rest, "--command");
            let url = flag_value(rest, "--url");
            let transport = if url.is_some() { "http" } else { "stdio" };
            crate::mcp::add_server(
                &runtime.paths,
                &runtime.project_root,
                crate::mcp::McpServerConfig {
                    name: name.clone(),
                    command,
                    args: rest
                        .iter()
                        .skip_while(|a| *a != "--arg")
                        .skip(1)
                        .take_while(|a| !a.starts_with("--"))
                        .cloned()
                        .collect(),
                    url,
                    transport: transport.into(),
                    env: Default::default(),
                    enabled: true,
                },
                rest.iter().any(|a| a == "--project"),
            )?;
            println!("registered MCP server {name}");
            Ok(())
        }
        "remove" => {
            let name = rest
                .get(1)
                .ok_or_else(|| AiError::msg("missing MCP server name"))?;
            crate::mcp::remove_server(&runtime.paths, &runtime.project_root, name)?;
            println!("removed MCP server {name}");
            Ok(())
        }
        "start" => {
            let server = crate::mcp::McpServer::new(
                runtime.compiler.clone(),
                runtime.project_root.clone(),
                runtime.paths.clone(),
                assume_yes,
            );
            if let Some(bind) = flag_value(rest, "--http") {
                crate::mcp::serve_http(server, &bind, std::env::var("ADESH_AI_MCP_TOKEN").ok())
                    .await
            } else {
                crate::mcp::serve_stdio(server).await
            }
        }
        "tools" => {
            if let Some(name) = rest.get(1) {
                let config = crate::mcp::load_mcp_config(&runtime.paths, &runtime.project_root)?;
                let server = config.servers.get(name).ok_or_else(|| {
                    AiError::msg(format!("MCP server `{name}` is not registered"))
                })?;
                let result = if let Some(url) = &server.url {
                    crate::mcp::client_http_request(url, "tools/list", serde_json::json!({}), None)
                        .await?
                } else if let Some(command) = &server.command {
                    crate::mcp::client_stdio_request(
                        command,
                        &server.args,
                        "tools/list",
                        serde_json::json!({}),
                    )
                    .await?
                } else {
                    return Err(AiError::msg("MCP server needs a command or url"));
                };
                println!("{}", serde_json::to_string_pretty(&result)?);
            } else {
                let server = crate::mcp::McpServer::new(
                    runtime.compiler.clone(),
                    runtime.project_root.clone(),
                    runtime.paths.clone(),
                    false,
                );
                let mut server = server;
                let _ = server
                    .handle(r#"{"jsonrpc":"2.0","id":1,"method":"server/discover","params":{}}"#)?;
                let response = server
                    .handle(r#"{"jsonrpc":"2.0","id":2,"method":"tools/list","params":{}}"#)?
                    .unwrap_or(serde_json::json!({}));
                println!("{}", serde_json::to_string_pretty(&response)?);
            }
            Ok(())
        }
        "inspect" => {
            let server = crate::mcp::McpServer::new(
                runtime.compiler.clone(),
                runtime.project_root.clone(),
                runtime.paths.clone(),
                false,
            );
            let mut server = server;
            let response = server
                .handle(r#"{"jsonrpc":"2.0","id":1,"method":"server/discover","params":{}}"#)?
                .unwrap_or(serde_json::json!({}));
            println!("{}", serde_json::to_string_pretty(&response)?);
            print!(
                "{}",
                crate::mcp::inspect_status(&runtime.paths, &runtime.project_root)?
            );
            Ok(())
        }
        other => Err(AiError::msg(format!("unknown mcp subcommand `{other}`"))),
    }
}

async fn cmd_a2a(runtime: &AdiRuntime, rest: &[String], _assume_yes: bool) -> Result<()> {
    match rest.first().map(|s| s.as_str()).unwrap_or("card") {
        "card" => {
            let bind = flag_value(rest, "--bind").unwrap_or_else(|| "127.0.0.1:8766".into());
            println!(
                "{}",
                serde_json::to_string_pretty(&crate::a2a::agent_card(&format!(
                    "http://{bind}/a2a"
                )))?
            );
            Ok(())
        }
        "serve" => {
            let bind = flag_value(rest, "--bind").unwrap_or_else(|| "127.0.0.1:8766".into());
            let server = crate::a2a::A2aServer::new(
                runtime.compiler.clone(),
                runtime.project_root.clone(),
                runtime.paths.clone(),
            );
            crate::a2a::serve(server, &bind, std::env::var("ADESH_AI_A2A_TOKEN").ok()).await
        }
        "discover" => {
            let url = rest
                .get(1)
                .ok_or_else(|| AiError::msg("usage: adesh ai a2a discover <url>"))?;
            let card = crate::a2a::discover(url).await?;
            println!("{}", serde_json::to_string_pretty(&card)?);
            Ok(())
        }
        "send" => {
            let url = rest
                .get(1)
                .ok_or_else(|| AiError::msg("usage: adesh ai a2a send <url> <task>"))?;
            let task = rest[2..].join(" ");
            let result = crate::a2a::send_message(url, &task, None).await?;
            crate::a2a::validate_remote_result(&result)?;
            println!("{}", serde_json::to_string_pretty(&result)?);
            Ok(())
        }
        "add" => {
            let name = rest
                .get(1)
                .ok_or_else(|| AiError::msg("missing remote agent name"))?;
            let url = rest
                .get(2)
                .ok_or_else(|| AiError::msg("missing remote agent url"))?;
            let mut config = crate::a2a::load_config(&runtime.paths)?;
            config.agents.insert(
                name.clone(),
                crate::a2a::A2aRemote {
                    name: name.clone(),
                    url: url.clone(),
                    token_env: flag_value(rest, "--token-env"),
                },
            );
            crate::a2a::save_config(&runtime.paths, &config)?;
            println!("registered A2A agent {name}");
            Ok(())
        }
        "list" => {
            let config = crate::a2a::load_config(&runtime.paths)?;
            for (name, agent) in config.agents {
                println!("{name}\t{}", agent.url);
            }
            Ok(())
        }
        other => Err(AiError::msg(format!("unknown a2a subcommand `{other}`"))),
    }
}

fn cmd_change(runtime: &AdiRuntime, rest: &[String], assume_yes: bool) -> Result<()> {
    let sandbox = FsSandbox::new(
        runtime.project_root.clone(),
        PermissionProfile::load(&AdiPaths::project_permissions(&runtime.project_root))?,
        false,
        assume_yes,
    )?;
    match rest.first().map(|s| s.as_str()).unwrap_or("list") {
        "list" => {
            for change in crate::changes::list_changes(&runtime.paths)? {
                println!(
                    "{}\t{:?}\t{}",
                    change.id,
                    change.approval,
                    change.files.len()
                );
            }
            Ok(())
        }
        "propose" => {
            let path = rest.get(1).ok_or_else(|| {
                AiError::msg(
                    "usage: adesh ai change propose <path> --contents <text> [--reason <text>]",
                )
            })?;
            let contents = flag_value(rest, "--contents")
                .ok_or_else(|| AiError::msg("change propose requires --contents"))?;
            let reason = flag_value(rest, "--reason").unwrap_or_else(|| "cli proposal".into());
            let change = crate::changes::propose(
                &runtime.paths,
                &sandbox,
                "cli",
                "cli",
                path,
                &contents,
                &reason,
            )?;
            print!("{}", change.preview());
            println!("id={}", change.id);
            Ok(())
        }
        "preview" => {
            let id = rest
                .get(1)
                .ok_or_else(|| AiError::msg("missing change id"))?;
            print!(
                "{}",
                crate::changes::load_change(&runtime.paths, id)?.preview()
            );
            Ok(())
        }
        "approve" => {
            let id = rest
                .get(1)
                .ok_or_else(|| AiError::msg("missing change id"))?;
            let change = crate::changes::approve(&runtime.paths, id)?;
            println!("approved {}", change.id);
            Ok(())
        }
        "reject" => {
            let id = rest
                .get(1)
                .ok_or_else(|| AiError::msg("missing change id"))?;
            let change = crate::changes::reject(&runtime.paths, id)?;
            println!("rejected {}", change.id);
            Ok(())
        }
        "apply" => {
            let id = rest
                .get(1)
                .ok_or_else(|| AiError::msg("missing change id"))?;
            let change = crate::changes::apply(&runtime.paths, &sandbox, id, assume_yes)?;
            println!("applied {}", change.id);
            Ok(())
        }
        "rollback" => {
            let id = rest
                .get(1)
                .ok_or_else(|| AiError::msg("missing change id"))?;
            let change = crate::changes::rollback_change(&runtime.paths, &sandbox, id, assume_yes)?;
            println!("rolled back {}", change.id);
            Ok(())
        }
        other => Err(AiError::msg(format!("unknown change subcommand `{other}`"))),
    }
}

fn repo_root() -> Option<PathBuf> {
    knowledge::install_home().or_else(|| {
        let mut dir = std::env::current_dir().ok()?;
        loop {
            if dir.join(".agents").exists() || dir.join("docs").exists() {
                return Some(dir);
            }
            if !dir.pop() {
                return None;
            }
        }
    })
}
