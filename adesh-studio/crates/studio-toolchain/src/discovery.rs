use std::path::PathBuf;
use studio_core::contracts::ToolInfo;

#[derive(Clone)]
pub struct Tool {
    pub info: ToolInfo,
    pub executable: PathBuf,
    fingerprint: String,
}

impl Tool {
    pub fn revalidate(&self) -> studio_core::StudioResult<()> {
        if hash_tool(&self.executable).as_deref() != Some(self.fingerprint.as_str()) {
            return Err(studio_core::StudioError::new("tool_changed", "Installed tool changed. Restart Studio and review workspace trust before launching it."));
        }
        Ok(())
    }
}

fn hash_tool(path: &std::path::Path) -> Option<String> {
    use std::io::Read;
    let mut file = std::fs::File::open(path).ok()?;
    if !file.metadata().ok()?.is_file() { return None; }
    let mut hasher = blake3::Hasher::new();
    let mut buffer = [0; 65536];
    let mut total = 0usize;
    loop {
        let count = file.read(&mut buffer).ok()?;
        if count == 0 { break; }
        total += count;
        if total > 512 * 1024 * 1024 { return None; }
        hasher.update(&buffer[..count]);
    }
    Some(hasher.finalize().to_hex().to_string())
}

pub fn discover() -> Vec<Tool> {
    let mut tools = Vec::new();
    for name in ["adesh", "adl", "als"] {
        let file_name = format!("{name}{}", std::env::consts::EXE_SUFFIX);
        let installed = if cfg!(windows) {
            std::env::var_os("ProgramFiles").map(PathBuf::from).map(|p| p.join("AdeshLang").join("bin").join(&file_name))
        } else {
            None
        };
        let candidates = installed.into_iter().map(|p| (p, "installed"))
            .chain(std::env::var_os("PATH").into_iter().flat_map(|paths| std::env::split_paths(&paths).collect::<Vec<_>>())
                .filter(|p| p.is_absolute()).map(|p| (p.join(&file_name), "PATH")));
        if let Some((executable, provenance)) = candidates.filter_map(|(p, provenance)| p.canonicalize().ok().map(|p| (p, provenance))).find(|(p, _)| p.is_file()) {
            let Some(fingerprint) = hash_tool(&executable) else { continue; };
            tools.push(Tool {
                info: ToolInfo { tool_id: uuid::Uuid::new_v4().to_string(), name: name.into(),
                    path: executable.to_string_lossy().into_owned(), provenance: provenance.into() },
                executable, fingerprint,
            });
        }
    }
    tools
}
