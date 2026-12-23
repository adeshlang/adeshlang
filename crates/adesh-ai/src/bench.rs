//! Local ADI microbenchmarks. These do not call external providers.

use crate::codeindex::CodeIndex;
use crate::context::{self, ContextBudget};
use crate::error::Result;
use crate::paths::AdiPaths;
use crate::rag::RagIndex;
use crate::types::ChatMessage;
use std::path::Path;
use std::time::Instant;

#[derive(Debug, Clone)]
pub struct BenchResult {
    pub name: String,
    pub millis: u128,
    pub detail: String,
}

pub fn run(paths: &AdiPaths, project_root: &Path) -> Result<Vec<BenchResult>> {
    let mut results = Vec::new();

    let started = Instant::now();
    let index = CodeIndex::open(paths)?;
    let updated = index.index_tree(project_root)?;
    let (files, symbols, refs) = index.stats()?;
    results.push(BenchResult {
        name: "repository-indexing".into(),
        millis: started.elapsed().as_millis(),
        detail: format!("updated={updated} files={files} symbols={symbols} refs={refs}"),
    });

    let started = Instant::now();
    let hits = index.search("fn", 8)?;
    results.push(BenchResult {
        name: "semantic-search".into(),
        millis: started.elapsed().as_millis(),
        detail: format!("hits={}", hits.len()),
    });

    let started = Instant::now();
    let rag = RagIndex::open(paths)?;
    let rag_hits = rag.search("ownership", 4).unwrap_or_default();
    results.push(BenchResult {
        name: "rag-retrieval".into(),
        millis: started.elapsed().as_millis(),
        detail: format!("hits={}", rag_hits.len()),
    });

    let started = Instant::now();
    let budget = ContextBudget::from_chars(8_000);
    let packet = context::assemble(
        &["system policy".into()],
        &["retrieved snippet".into()],
        &[
            ChatMessage::user("first"),
            ChatMessage::assistant("reply"),
            ChatMessage::user("second"),
        ],
        "next",
        &budget,
    );
    results.push(BenchResult {
        name: "context-construction".into(),
        millis: started.elapsed().as_millis(),
        detail: format!(
            "system_chars={} history={}",
            packet.system.chars().count(),
            packet.history.len()
        ),
    });

    Ok(results)
}
