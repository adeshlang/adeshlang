pub mod adi;
pub mod adl;
pub mod debug;
pub mod discovery;
pub mod embedded;
pub mod git;
pub mod github;
pub mod language;
pub mod process;
pub mod terminal;

pub type EventSink = std::sync::Arc<dyn Fn(studio_core::contracts::StudioEvent) + Send + Sync>;
