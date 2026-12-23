//! Storage layout for ADI.

use crate::error::{AiError, Result};
use std::path::{Path, PathBuf};

#[derive(Debug, Clone)]
pub struct AdiPaths {
    pub home: PathBuf,
    pub config_dir: PathBuf,
    pub ai_config: PathBuf,
    pub credentials_dir: PathBuf,
    pub knowledge_dir: PathBuf,
    pub indexes_dir: PathBuf,
    pub memory_dir: PathBuf,
    pub sessions_dir: PathBuf,
    pub agents_dir: PathBuf,
    pub workflows_dir: PathBuf,
    pub approvals_dir: PathBuf,
    pub audit_dir: PathBuf,
    pub cache_dir: PathBuf,
    pub memory_db: PathBuf,
    pub rag_db: PathBuf,
    pub index_db: PathBuf,
    pub audit_log: PathBuf,
    pub runtime_log: PathBuf,
    pub health_file: PathBuf,
    pub checkpoints_dir: PathBuf,
    pub changes_dir: PathBuf,
    pub events_dir: PathBuf,
}

impl AdiPaths {
    pub fn discover() -> Result<Self> {
        if let Ok(override_home) = std::env::var("ADESH_AI_HOME")
            && !override_home.is_empty()
        {
            return Self::from_home(PathBuf::from(override_home));
        }
        let home = user_home()?.join(".adesh");
        Self::from_home(home)
    }

    pub fn from_home(home: PathBuf) -> Result<Self> {
        let config_dir = home.join("config");
        let memory_dir = home.join("memory");
        let indexes_dir = home.join("indexes");
        let audit_dir = home.join("audit");
        Ok(Self {
            ai_config: config_dir.join("ai.toml"),
            credentials_dir: home.join("credentials"),
            knowledge_dir: home.join("knowledge"),
            sessions_dir: home.join("sessions"),
            agents_dir: home.join("agents"),
            workflows_dir: home.join("workflows"),
            approvals_dir: home.join("approvals"),
            cache_dir: home.join("cache"),
            memory_db: memory_dir.join("memory.sqlite"),
            rag_db: indexes_dir.join("rag.sqlite"),
            index_db: indexes_dir.join("code.sqlite"),
            audit_log: audit_dir.join("audit.jsonl"),
            runtime_log: audit_dir.join("runtime.jsonl"),
            health_file: home.join("health.json"),
            checkpoints_dir: home.join("checkpoints"),
            changes_dir: home.join("changes"),
            events_dir: home.join("events"),
            home,
            config_dir,
            indexes_dir,
            memory_dir,
            audit_dir,
        })
    }

    pub fn ensure(&self) -> Result<()> {
        for dir in [
            &self.home,
            &self.config_dir,
            &self.credentials_dir,
            &self.knowledge_dir,
            &self.indexes_dir,
            &self.memory_dir,
            &self.sessions_dir,
            &self.agents_dir,
            &self.workflows_dir,
            &self.approvals_dir,
            &self.audit_dir,
            &self.cache_dir,
            &self.checkpoints_dir,
            &self.changes_dir,
            &self.events_dir,
        ] {
            std::fs::create_dir_all(dir)?;
        }
        restrict_dir(&self.credentials_dir)?;
        Ok(())
    }

    pub fn project_config(project_root: &Path) -> PathBuf {
        project_root.join(".adesh").join("ai.toml")
    }

    pub fn project_permissions(project_root: &Path) -> PathBuf {
        project_root.join(".adesh").join("permissions.toml")
    }
}

pub fn user_home() -> Result<PathBuf> {
    if let Ok(home) = std::env::var("HOME")
        && !home.is_empty()
    {
        return Ok(PathBuf::from(home));
    }
    if let Ok(home) = std::env::var("USERPROFILE")
        && !home.is_empty()
    {
        return Ok(PathBuf::from(home));
    }
    Err(AiError::Config(
        "unable to determine the user home directory".into(),
    ))
}

pub fn discover_project_root(start: &Path) -> PathBuf {
    let mut current = if start.is_file() {
        start
            .parent()
            .map(Path::to_path_buf)
            .unwrap_or_else(|| start.to_path_buf())
    } else {
        start.to_path_buf()
    };
    loop {
        if current.join("adesh.adl").exists()
            || current.join(".adesh").exists()
            || current.join(".agents").exists()
            || current.join("Cargo.toml").exists()
        {
            return current;
        }
        if !current.pop() {
            break;
        }
    }
    start.canonicalize().unwrap_or_else(|_| start.to_path_buf())
}

fn restrict_dir(path: &Path) -> Result<()> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mut perms = std::fs::metadata(path)?.permissions();
        perms.set_mode(0o700);
        std::fs::set_permissions(path, perms)?;
    }
    let _ = path;
    Ok(())
}

pub fn restrict_file(path: &Path) -> Result<()> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mut perms = std::fs::metadata(path)?.permissions();
        perms.set_mode(0o600);
        std::fs::set_permissions(path, perms)?;
    }
    let _ = path;
    Ok(())
}
