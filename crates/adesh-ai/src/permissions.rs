//! Permission profiles and approval policy.

use crate::error::{AiError, Result};
use serde::{Deserialize, Serialize};
use std::path::Path;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PermissionLevel {
    Allow,
    Approval,
    Deny,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PermissionProfile {
    pub read_project: PermissionLevel,
    pub search_project: PermissionLevel,
    pub generate_response: PermissionLevel,
    pub create_files: PermissionLevel,
    pub modify_files: PermissionLevel,
    pub delete_files: PermissionLevel,
    pub execute_shell: PermissionLevel,
    pub install_dependencies: PermissionLevel,
    pub modify_system: PermissionLevel,
    pub access_outside_workspace: PermissionLevel,
    pub git_commit_push: PermissionLevel,
}

impl Default for PermissionProfile {
    fn default() -> Self {
        Self {
            read_project: PermissionLevel::Allow,
            search_project: PermissionLevel::Allow,
            generate_response: PermissionLevel::Allow,
            create_files: PermissionLevel::Approval,
            modify_files: PermissionLevel::Approval,
            delete_files: PermissionLevel::Approval,
            execute_shell: PermissionLevel::Approval,
            install_dependencies: PermissionLevel::Approval,
            modify_system: PermissionLevel::Deny,
            access_outside_workspace: PermissionLevel::Deny,
            git_commit_push: PermissionLevel::Approval,
        }
    }
}

impl PermissionProfile {
    pub fn load(path: &Path) -> Result<Self> {
        if !path.exists() {
            return Ok(Self::default());
        }
        let text = std::fs::read_to_string(path)?;
        Ok(toml::from_str(&text)?)
    }

    pub fn save(&self, path: &Path) -> Result<()> {
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent)?;
        }
        let text = toml::to_string_pretty(self)
            .map_err(|e| AiError::Config(format!("failed to serialize permissions: {e}")))?;
        std::fs::write(path, text)?;
        Ok(())
    }

    pub fn level_for(&self, operation: &str) -> PermissionLevel {
        match operation {
            "read_file" | "list_directory" | "file_metadata" | "read_project" => self.read_project,
            "search_files" | "search_content" | "search_project" => self.search_project,
            "generate" => self.generate_response,
            "create_file" | "create_directory" => self.create_files,
            "write_file" | "patch_file" | "rename_file" | "modify_files" => self.modify_files,
            "delete_file" => self.delete_files,
            "shell" | "execute_shell" => self.execute_shell,
            "install" => self.install_dependencies,
            "system" => self.modify_system,
            "outside_workspace" => self.access_outside_workspace,
            "git" => self.git_commit_push,
            _ => PermissionLevel::Deny,
        }
    }

    pub fn set(&mut self, operation: &str, level: PermissionLevel) -> Result<()> {
        match operation {
            "read_project" => self.read_project = level,
            "search_project" => self.search_project = level,
            "generate_response" => self.generate_response = level,
            "create_files" => self.create_files = level,
            "modify_files" => self.modify_files = level,
            "delete_files" => self.delete_files = level,
            "execute_shell" => self.execute_shell = level,
            "install_dependencies" => self.install_dependencies = level,
            "modify_system" => self.modify_system = level,
            "access_outside_workspace" => self.access_outside_workspace = level,
            "git_commit_push" => self.git_commit_push = level,
            other => return Err(AiError::Permission(format!("unknown permission `{other}`"))),
        }
        // Mandatory denials cannot be relaxed.
        self.modify_system = PermissionLevel::Deny;
        self.access_outside_workspace = PermissionLevel::Deny;
        Ok(())
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ApprovalDecision {
    Granted,
    Denied,
    Required,
}

pub fn decide(level: PermissionLevel, interactive: bool, assume_yes: bool) -> ApprovalDecision {
    match level {
        PermissionLevel::Allow => ApprovalDecision::Granted,
        PermissionLevel::Deny => ApprovalDecision::Denied,
        PermissionLevel::Approval => {
            if assume_yes && interactive {
                ApprovalDecision::Granted
            } else if assume_yes && !interactive {
                // Non-interactive `--yes` is an explicit grant from the operator.
                ApprovalDecision::Granted
            } else {
                ApprovalDecision::Required
            }
        }
    }
}
