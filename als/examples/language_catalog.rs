//! Writes `als/data/language_catalog.json`, the names the runtime provides.
//!
//! Run from the repository root:
//! `cargo run -p als --example language_catalog`

use adeshlang::execution::language_catalog::{language_catalog, method_candidates};

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let catalog = language_catalog(&method_candidates(std::path::Path::new("."))?)?;
    let json = serde_json::to_string_pretty(&catalog)? + "\n";
    std::fs::write("als/data/language_catalog.json", json)?;
    Ok(())
}
