//! Model routing, modes, and privacy-preserving fallback.

use crate::config::AiConfig;
use crate::error::{AiError, Result};
use crate::types::{AiMode, RoutedModel, TaskKind};

pub fn classify_task(prompt: &str) -> TaskKind {
    let lower = prompt.to_ascii_lowercase();
    if lower.contains("prove")
        || lower.contains("reason")
        || lower.contains("why")
        || lower.contains("ownership")
        || lower.contains("borrow")
    {
        TaskKind::Reasoning
    } else if lower.contains("fn ")
        || lower.contains("generate")
        || lower.contains("fix")
        || lower.contains("refactor")
        || lower.contains("compile")
        || lower.contains("code")
    {
        TaskKind::Coding
    } else if lower.contains("quick") || lower.contains("summar") {
        TaskKind::Fast
    } else {
        TaskKind::General
    }
}

pub fn route(
    config: &AiConfig,
    task: TaskKind,
    requested_model: Option<&str>,
) -> Result<Vec<RoutedModel>> {
    if let Some(alias) = requested_model.or(config.current_model.as_deref())
        && let Some(model) = resolve_alias(config, alias)?
    {
        return Ok(with_fallbacks(config, model));
    }

    let preferred = match (config.mode, task) {
        (_, TaskKind::Embeddings) => config.defaults.embeddings.clone(),
        (AiMode::Coding, _) | (_, TaskKind::Coding)
            if config.mode == AiMode::Coding || task == TaskKind::Coding =>
        {
            config.defaults.coding.clone()
        }
        (AiMode::Reasoning, _) | (_, TaskKind::Reasoning)
            if config.mode == AiMode::Reasoning || task == TaskKind::Reasoning =>
        {
            config.defaults.reasoning.clone()
        }
        (AiMode::Fast, _) | (_, TaskKind::Fast)
            if config.mode == AiMode::Fast || task == TaskKind::Fast =>
        {
            config
                .defaults
                .fast
                .clone()
                .or_else(|| config.defaults.general.clone())
        }
        _ => config
            .defaults
            .general
            .clone()
            .or_else(|| config.current_model.clone()),
    };

    let alias = preferred
        .or_else(|| config.models.keys().next().cloned())
        .ok_or(AiError::NoModel)?;
    let primary = resolve_alias(config, &alias)?.ok_or(AiError::NoModel)?;
    Ok(with_fallbacks(config, primary))
}

fn with_fallbacks(config: &AiConfig, primary: RoutedModel) -> Vec<RoutedModel> {
    let mut chain = vec![primary];
    for alias in &config.routing.fallback {
        if let Ok(Some(model)) = resolve_alias(config, alias)
            && !chain.iter().any(|m| m.alias == model.alias)
        {
            chain.push(model);
        }
    }
    chain
        .into_iter()
        .filter(|model| allowed_by_mode(config, model))
        .collect()
}

pub fn allowed_by_mode(config: &AiConfig, model: &RoutedModel) -> bool {
    if config.mode == AiMode::Offline {
        return false;
    }
    if config.mode.local_only() && !model.local {
        return false;
    }
    if !config.routing.allow_cloud_fallback && !model.local && config.mode.local_only() {
        return false;
    }
    true
}

fn resolve_alias(config: &AiConfig, alias: &str) -> Result<Option<RoutedModel>> {
    if let Some(model) = config.models.get(alias) {
        let provider = config.providers.get(&model.provider).ok_or_else(|| {
            AiError::Config(format!(
                "model `{alias}` references unknown provider `{}`",
                model.provider
            ))
        })?;
        return Ok(Some(RoutedModel {
            alias: alias.to_string(),
            provider: model.provider.clone(),
            model: model.model.clone(),
            local: provider.is_local(),
        }));
    }
    // Allow selecting by provider id: use the first model bound to it.
    if config.providers.contains_key(alias)
        && let Some((model_alias, model)) = config.models.iter().find(|(_, m)| m.provider == alias)
    {
        let provider = &config.providers[alias];
        return Ok(Some(RoutedModel {
            alias: model_alias.clone(),
            provider: alias.to_string(),
            model: model.model.clone(),
            local: provider.is_local(),
        }));
    }
    Ok(None)
}

pub fn enforce_chain(config: &AiConfig, chain: &[RoutedModel]) -> Result<()> {
    if config.mode == AiMode::Offline {
        return Err(AiError::Offline);
    }
    if chain.is_empty() {
        if config.mode.local_only() {
            return Err(AiError::LocalOnly(
                "no local model is configured for the current mode".into(),
            ));
        }
        return Err(AiError::NoModel);
    }
    Ok(())
}
