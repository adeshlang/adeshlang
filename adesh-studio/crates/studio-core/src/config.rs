use crate::{StudioError, StudioResult, contracts::Settings};
use std::path::{Path, PathBuf};

pub struct Config { path: PathBuf }

impl Config {
    pub fn new(path: PathBuf) -> Self { Self { path } }

    pub fn load(&self) -> StudioResult<Settings> {
        if !self.path.exists() { return Ok(Settings::default()); }
        let bytes = std::fs::read(&self.path)?;
        if bytes.len() > 16 * 1024 {
            return Err(StudioError::new("resource_limit", "Settings file is too large."));
        }
        let settings: Settings = toml::from_str(std::str::from_utf8(&bytes).map_err(|_| StudioError::new("invalid_settings", "Settings must be UTF-8 TOML."))?)
            .map_err(|_| StudioError::new("invalid_settings", "Settings TOML is invalid. No settings were overwritten."))?;
        settings.validate()?;
        Ok(settings)
    }

    pub fn save(&self, settings: &Settings) -> StudioResult<()> {
        settings.validate()?;
        if let Some(parent) = self.path.parent() { std::fs::create_dir_all(parent)?; }
        let text = toml::to_string_pretty(settings).map_err(|_| StudioError::new("invalid_settings", "Cannot encode settings."))?;
        atomic_config_write(&self.path, text.as_bytes())
    }
}

fn atomic_config_write(path: &Path, bytes: &[u8]) -> StudioResult<()> {
    use std::io::Write;
    let temporary = path.with_extension(format!("{}.tmp", uuid::Uuid::new_v4()));
    let result = (|| {
        let mut file = std::fs::OpenOptions::new().write(true).create_new(true).open(&temporary)?;
        file.write_all(bytes)?;
        file.sync_all()?;
        drop(file);
        std::fs::rename(&temporary, path)
    })();
    if result.is_err() { let _ = std::fs::remove_file(temporary); }
    result.map_err(Into::into)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn roundtrip_and_invalid_settings_do_not_get_overwritten() {
        let temp = tempfile::tempdir().unwrap();
        let config = Config::new(temp.path().join("settings.toml"));
        assert_eq!(config.load().unwrap(), Settings::default());
        let settings = Settings { word_wrap: true, font_size: 18, ..Settings::default() };
        config.save(&settings).unwrap();
        assert_eq!(config.load().unwrap(), settings);
        std::fs::write(&config.path, "not valid toml").unwrap();
        assert!(config.load().is_err());
        assert_eq!(std::fs::read_to_string(&config.path).unwrap(), "not valid toml");
    }
}
