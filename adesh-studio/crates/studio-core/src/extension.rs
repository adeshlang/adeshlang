use crate::{StudioError, StudioResult};
use serde::{Deserialize, Serialize};
use std::collections::BTreeSet;
use ts_rs::TS;

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize, TS)]
#[serde(rename_all = "snake_case")]
pub enum ExtensionPermission {
    ThemeRead,
    SnippetRegister,
    TemplateRegister,
    BoardDefinitionRead,
    WorkspaceRead,
    WorkspaceWrite,
    ProcessSpawn,
    NetworkAccess,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "snake_case")]
pub enum ExtensionKind {
    Declarative,
    IsolatedWorker,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(deny_unknown_fields)]
pub struct ExtensionManifest {
    pub id: String,
    pub version: String,
    pub publisher: String,
    pub studio_api_version: String,
    pub kind: ExtensionKind,
    #[serde(default)]
    pub dependencies: Vec<String>,
    #[serde(default)]
    pub permissions: Vec<ExtensionPermission>,
    #[serde(default)]
    pub entry_points: Vec<String>,
    pub content_digest: String,
}

impl ExtensionManifest {
    pub fn validate(&self) -> StudioResult<()> {
        if !valid_identifier(&self.id) {
            return Err(StudioError::new("invalid_manifest", "Extension id must use lowercase alphanumeric, '-', '_', or '.' characters."));
        }
        if self.publisher.trim().is_empty() || self.version.trim().is_empty() || self.studio_api_version.trim().is_empty() {
            return Err(StudioError::new("invalid_manifest", "Extension manifest requires publisher, version, and studio_api_version."));
        }
        if self.content_digest.len() != 64 || !self.content_digest.bytes().all(|b| b.is_ascii_hexdigit()) {
            return Err(StudioError::new("invalid_manifest", "Extension content_digest must be a 64-character hex digest."));
        }
        for entry in &self.entry_points {
            validate_entry_path(entry)?;
        }
        if self.kind == ExtensionKind::Declarative {
            for perm in &self.permissions {
                if matches!(perm, ExtensionPermission::ProcessSpawn | ExtensionPermission::NetworkAccess | ExtensionPermission::WorkspaceWrite) {
                    return Err(StudioError::new(
                        "permission_denied",
                        format!("Declarative extensions cannot request privileged permission `{perm:?}`."),
                    ));
                }
            }
        }
        Ok(())
    }

    /// Returns permissions added by `updated` relative to `self` that require renewed user approval.
    pub fn added_permissions(&self, updated: &ExtensionManifest) -> Vec<ExtensionPermission> {
        let existing: BTreeSet<_> = self.permissions.iter().copied().collect();
        let mut added: Vec<_> = updated
            .permissions
            .iter()
            .copied()
            .filter(|p| !existing.contains(p))
            .collect();
        added.sort();
        added.dedup();
        added
    }
}

fn valid_identifier(id: &str) -> bool {
    !id.is_empty()
        && id.len() <= 128
        && !id.starts_with('.')
        && !id.ends_with('.')
        && id.bytes().all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || matches!(b, b'-' | b'_' | b'.'))
}

fn validate_entry_path(path: &str) -> StudioResult<()> {
    if path.is_empty() || path.contains('\0') || path.starts_with('/') || path.starts_with('\\') || path.contains(':') {
        return Err(StudioError::new("invalid_manifest", format!("Extension entry path `{path}` is not a safe relative path.")));
    }
    if path.split(['/', '\\']).any(|seg| seg == ".." || seg.is_empty()) {
        return Err(StudioError::new("invalid_manifest", format!("Extension entry path `{path}` contains traversal segments.")));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn valid_manifest(kind: ExtensionKind, perms: Vec<ExtensionPermission>) -> ExtensionManifest {
        ExtensionManifest {
            id: "adesh.ember-theme".into(),
            version: "1.0.0".into(),
            publisher: "adeshlang".into(),
            studio_api_version: "1".into(),
            kind,
            dependencies: vec![],
            permissions: perms,
            entry_points: vec!["themes/ember.json".into()],
            content_digest: "a".repeat(64),
        }
    }

    #[test]
    fn validates_declarative_manifest_and_blocks_privileged_perms() {
        let ok = valid_manifest(ExtensionKind::Declarative, vec![ExtensionPermission::ThemeRead]);
        ok.validate().unwrap();

        let bad = valid_manifest(ExtensionKind::Declarative, vec![ExtensionPermission::ProcessSpawn]);
        assert_eq!(bad.validate().unwrap_err().code, "permission_denied");
    }

    #[test]
    fn rejects_traversal_bad_digest_and_detects_permission_escalation() {
        let mut traversal = valid_manifest(ExtensionKind::Declarative, vec![]);
        traversal.entry_points = vec!["../escape.json".into()];
        assert_eq!(traversal.validate().unwrap_err().code, "invalid_manifest");

        let mut bad_digest = valid_manifest(ExtensionKind::Declarative, vec![]);
        bad_digest.content_digest = "not-hex".into();
        assert_eq!(bad_digest.validate().unwrap_err().code, "invalid_manifest");

        let v1 = valid_manifest(ExtensionKind::IsolatedWorker, vec![ExtensionPermission::WorkspaceRead]);
        let v2 = valid_manifest(
            ExtensionKind::IsolatedWorker,
            vec![ExtensionPermission::WorkspaceRead, ExtensionPermission::NetworkAccess],
        );
        assert_eq!(v1.added_permissions(&v2), vec![ExtensionPermission::NetworkAccess]);
    }
}
