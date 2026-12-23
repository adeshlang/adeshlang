//! Layered memory on top of the existing SQLite store.

use crate::embeddings::embed_local;
use crate::error::Result;
use crate::redact::contains_secret;
use crate::store::{MemoryRecord, MemoryStore};
use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum MemoryLayer {
    Conversation,
    Working,
    Episodic,
    Semantic,
    Procedural,
    Code,
    Agent,
}

impl MemoryLayer {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Conversation => "conversation",
            Self::Working => "working",
            Self::Episodic => "episodic",
            Self::Semantic => "semantic",
            Self::Procedural => "procedural",
            Self::Code => "code",
            Self::Agent => "agent",
        }
    }

    pub fn parse(value: &str) -> Option<Self> {
        match value {
            "conversation" => Some(Self::Conversation),
            "working" => Some(Self::Working),
            "episodic" => Some(Self::Episodic),
            "semantic" => Some(Self::Semantic),
            "procedural" => Some(Self::Procedural),
            "code" => Some(Self::Code),
            "agent" => Some(Self::Agent),
            _ => None,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RankedMemory {
    pub record: MemoryRecord,
    pub score: f32,
    pub layer: String,
}

pub fn project_id(root: &std::path::Path) -> String {
    root.canonicalize()
        .unwrap_or_else(|_| root.to_path_buf())
        .display()
        .to_string()
}

pub fn save_layer(
    store: &MemoryStore,
    layer: MemoryLayer,
    agent_id: Option<&str>,
    content: &str,
    provenance: &str,
) -> Result<MemoryRecord> {
    save_layer_for_project(store, layer, agent_id, content, provenance, None)
}

pub fn save_layer_for_project(
    store: &MemoryStore,
    layer: MemoryLayer,
    agent_id: Option<&str>,
    content: &str,
    provenance: &str,
    project_id: Option<&str>,
) -> Result<MemoryRecord> {
    if contains_secret(content) {
        return Err(crate::error::AiError::Guardrail(
            "refusing to persist content that looks like a secret".into(),
        ));
    }
    let scope = match (layer, agent_id) {
        (MemoryLayer::Agent, Some(id)) => format!("agent:{id}"),
        (layer, _) => format!("layer:{}", layer.as_str()),
    };
    let record = store.insert(&scope, layer.as_str(), content, provenance)?;
    if let Some(project_id) = project_id.filter(|value| !value.is_empty()) {
        store.set_project(&record.id, project_id, agent_id.unwrap_or(""))?;
        let mut stored = record;
        stored.project_id = project_id.to_string();
        stored.agent_id = agent_id.unwrap_or("").to_string();
        return Ok(stored);
    }
    Ok(record)
}

pub fn retrieve(
    store: &MemoryStore,
    query: &str,
    layer: Option<MemoryLayer>,
    agent_id: Option<&str>,
    limit: usize,
) -> Result<Vec<RankedMemory>> {
    retrieve_for_project(store, query, layer, agent_id, None, limit)
}

pub fn retrieve_for_project(
    store: &MemoryStore,
    query: &str,
    layer: Option<MemoryLayer>,
    agent_id: Option<&str>,
    project_id: Option<&str>,
    limit: usize,
) -> Result<Vec<RankedMemory>> {
    let records = store.list(None)?;
    let query_vec = embed_local(query);
    let query_terms: Vec<String> = query
        .split_whitespace()
        .map(|t| t.to_ascii_lowercase())
        .filter(|t| t.len() > 2)
        .collect();
    let mut ranked = Vec::new();
    for record in records {
        if let Some(layer) = layer
            && record.kind != layer.as_str()
            && record.scope != format!("layer:{}", layer.as_str())
        {
            continue;
        }
        if let Some(agent_id) = agent_id {
            if record.scope.starts_with("agent:") && record.scope != format!("agent:{agent_id}") {
                continue;
            }
        } else if record.scope.starts_with("agent:") {
            continue;
        }
        if expired(record.expires_at.as_deref()) {
            continue;
        }
        if let Some(project_id) = project_id.filter(|value| !value.is_empty())
            && !record.project_id.is_empty()
            && record.project_id != project_id
        {
            continue;
        }
        let keyword = keyword_score(&record.content, &query_terms);
        let semantic = cosine(&query_vec, &embed_local(&record.content));
        if keyword == 0.0 && semantic < 0.35 {
            continue;
        }
        let recency = recency_score(&record.created_at);
        let importance = if record.importance == 0.0 {
            0.5
        } else {
            record.importance
        };
        let score = keyword * 0.40 + semantic * 0.35 + recency * 0.15 + importance * 0.10;
        if score > 0.18 {
            ranked.push(RankedMemory {
                layer: record.kind.clone(),
                record,
                score,
            });
        }
    }
    ranked.sort_by(|a, b| {
        b.score
            .partial_cmp(&a.score)
            .unwrap_or(std::cmp::Ordering::Equal)
    });
    ranked.truncate(limit.max(1));
    Ok(ranked)
}

pub fn consolidate(store: &MemoryStore, layer: MemoryLayer) -> Result<usize> {
    let records = store.list(None)?;
    let mut seen = std::collections::HashSet::new();
    let mut removed = 0;
    for record in records {
        if record.kind != layer.as_str() {
            continue;
        }
        let key = record.content.trim().to_ascii_lowercase();
        if !seen.insert(key.clone()) {
            let conflicts = contradictions(&store.list(None)?);
            if conflicts
                .iter()
                .any(|(left, right)| left == &record.id || right == &record.id)
            {
                continue;
            }
            store.delete(&record.id)?;
            removed += 1;
        }
    }
    Ok(removed)
}

pub fn export_records(store: &MemoryStore) -> Result<Vec<MemoryRecord>> {
    store.list(None)
}

pub fn contradictions(records: &[MemoryRecord]) -> Vec<(String, String)> {
    let mut hits = Vec::new();
    for (i, left) in records.iter().enumerate() {
        for right in records.iter().skip(i + 1) {
            if looks_contradictory(&left.content, &right.content) {
                hits.push((left.id.clone(), right.id.clone()));
            }
        }
    }
    hits
}

fn looks_contradictory(a: &str, b: &str) -> bool {
    let a = a.to_ascii_lowercase();
    let b = b.to_ascii_lowercase();
    (a.contains("must not") && b.contains("must ") && overlap(&a, &b))
        || (a.contains("never") && b.contains("always") && overlap(&a, &b))
}

fn overlap(a: &str, b: &str) -> bool {
    a.split_whitespace()
        .filter(|t| t.len() > 4)
        .any(|term| b.contains(term))
}

fn keyword_score(content: &str, terms: &[String]) -> f32 {
    if terms.is_empty() {
        return 0.0;
    }
    let lower = content.to_ascii_lowercase();
    let hits = terms.iter().filter(|t| lower.contains(t.as_str())).count();
    hits as f32 / terms.len() as f32
}

fn expired(expires_at: Option<&str>) -> bool {
    let Some(expires_at) = expires_at.filter(|value| !value.is_empty()) else {
        return false;
    };
    chrono::DateTime::parse_from_rfc3339(expires_at)
        .map(|when| when.with_timezone(&chrono::Utc) < chrono::Utc::now())
        .unwrap_or(false)
}

fn recency_score(created_at: &str) -> f32 {
    let Ok(parsed) = chrono::DateTime::parse_from_rfc3339(created_at) else {
        return 0.2;
    };
    let age_hours = (chrono::Utc::now() - parsed.with_timezone(&chrono::Utc))
        .num_hours()
        .max(0) as f32;
    (1.0 / (1.0 + age_hours / 24.0)).clamp(0.05, 1.0)
}

fn cosine(a: &[f32], b: &[f32]) -> f32 {
    let mut dot = 0.0;
    let mut na = 0.0;
    let mut nb = 0.0;
    for (x, y) in a.iter().zip(b.iter()) {
        dot += x * y;
        na += x * x;
        nb += y * y;
    }
    if na == 0.0 || nb == 0.0 {
        0.0
    } else {
        (dot / (na.sqrt() * nb.sqrt())).clamp(0.0, 1.0)
    }
}
