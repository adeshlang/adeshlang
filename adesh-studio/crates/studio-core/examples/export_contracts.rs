use studio_core::contracts::{Reply, Request, StudioEvent};
use ts_rs::TS;

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let target = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../apps/desktop/src/ipc/generated");
    Request::export_all_to(&target)?;
    Reply::export_all_to(&target)?;
    StudioEvent::export_all_to(&target)?;
    println!("Exported Rust IPC types to {}", target.display());
    Ok(())
}
