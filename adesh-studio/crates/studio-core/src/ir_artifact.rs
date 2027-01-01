use crate::{StudioError, StudioResult};
use serde::{Deserialize, Serialize};
use std::collections::HashSet;
use ts_rs::TS;

pub const IR_SCHEMA_VERSION: &str = "1.0.0";
pub const MAX_IR_ARTIFACT_BYTES: usize = 8 * 1024 * 1024;
const MAX_CFG_FUNCTIONS: usize = 2_000;
const MAX_CFG_BLOCKS_PER_FN: usize = 10_000;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "snake_case")]
pub enum IrStage {
    Source,
    Ast,
    Hir,
    Cfg,
    Lir,
    Vir,
    Mlir,
    Mir,
    MachineIr,
    Adob,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "snake_case")]
pub enum IrCompleteness {
    Complete,
    Partial,
    Unavailable,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
pub struct SourceSpan {
    pub start_line: u32,
    pub start_col: u32,
    pub end_line: u32,
    pub end_col: u32,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
pub struct CfgBlock {
    pub id: u32,
    pub kind: String,
    pub predecessors: Vec<u32>,
    pub successors: Vec<u32>,
    pub statement_count: u32,
    #[serde(default)]
    pub label: String,
    #[serde(default)]
    pub statements: Vec<String>,
    pub span: Option<SourceSpan>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
pub struct CfgVariable {
    pub name: String,
    pub initial_state: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
pub struct CfgFunction {
    pub function_name: String,
    pub entry: u32,
    pub exits: Vec<u32>,
    pub blocks: Vec<CfgBlock>,
    pub variables: Vec<CfgVariable>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
pub struct IrArtifact {
    pub schema_version: String,
    pub compiler_version: String,
    pub target_triple: String,
    pub source_fingerprint: String,
    pub stage: IrStage,
    pub completeness: IrCompleteness,
    #[serde(default)]
    pub build_options: Vec<String>,
    pub pass_id: Option<String>,
    pub text: Option<String>,
    #[serde(default)]
    pub cfg: Vec<CfgFunction>,
    #[serde(default)]
    pub diagnostics: Vec<String>,
}

impl IrArtifact {
    pub fn parse_and_validate(raw: &[u8]) -> StudioResult<Self> {
        if raw.len() > MAX_IR_ARTIFACT_BYTES {
            return Err(StudioError::new("resource_limit", "IR artifact exceeds the 8 MiB limit."));
        }
        let artifact: Self = serde_json::from_slice(raw)
            .map_err(|_| StudioError::new("invalid_artifact", "IR artifact JSON is malformed."))?;
        artifact.validate()?;
        Ok(artifact)
    }

    pub fn validate(&self) -> StudioResult<()> {
        if self.schema_version != IR_SCHEMA_VERSION {
            return Err(StudioError::new(
                "unsupported_schema",
                format!("Unsupported IR artifact schema version `{}` (expected `{IR_SCHEMA_VERSION}`).", self.schema_version),
            ));
        }
        if self.compiler_version.trim().is_empty()
            || self.target_triple.trim().is_empty()
            || self.source_fingerprint.trim().is_empty()
        {
            return Err(StudioError::new(
                "invalid_artifact",
                "IR artifact must include compiler_version, target_triple, and source_fingerprint.",
            ));
        }
        if self.cfg.len() > MAX_CFG_FUNCTIONS {
            return Err(StudioError::new("resource_limit", "IR artifact contains too many CFG functions."));
        }
        for func in &self.cfg {
            validate_cfg(func)?;
        }
        Ok(())
    }
}

fn validate_cfg(func: &CfgFunction) -> StudioResult<()> {
    if func.blocks.len() > MAX_CFG_BLOCKS_PER_FN {
        return Err(StudioError::new("resource_limit", "CFG function exceeds maximum basic block limit."));
    }
    if func.blocks.is_empty() {
        return Err(StudioError::new("invalid_artifact", format!("CFG function `{}` has no basic blocks.", func.function_name)));
    }
    let mut ids = HashSet::with_capacity(func.blocks.len());
    for block in &func.blocks {
        if !ids.insert(block.id) {
            return Err(StudioError::new(
                "invalid_artifact",
                format!("CFG function `{}` has duplicate block ID {}.", func.function_name, block.id),
            ));
        }
    }
    if !ids.contains(&func.entry) {
        return Err(StudioError::new(
            "invalid_artifact",
            format!("CFG function `{}` entry block {} does not exist.", func.function_name, func.entry),
        ));
    }
    for exit in &func.exits {
        if !ids.contains(exit) {
            return Err(StudioError::new(
                "invalid_artifact",
                format!("CFG function `{}` exit block {} does not exist.", func.function_name, exit),
            ));
        }
    }
    for block in &func.blocks {
        for edge in block.predecessors.iter().chain(block.successors.iter()) {
            if !ids.contains(edge) {
                return Err(StudioError::new(
                    "invalid_artifact",
                    format!("CFG function `{}` block {} references missing block {}.", func.function_name, block.id, edge),
                ));
            }
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample_cfg_artifact() -> IrArtifact {
        IrArtifact {
            schema_version: IR_SCHEMA_VERSION.into(),
            compiler_version: "0.4.0".into(),
            target_triple: "x86_64-unknown-linux-gnu".into(),
            source_fingerprint: "abc123".into(),
            stage: IrStage::Cfg,
            completeness: IrCompleteness::Complete,
            build_options: vec!["-O0".into()],
            pass_id: None,
            text: None,
            cfg: vec![CfgFunction {
                function_name: "main".into(),
                entry: 0,
                exits: vec![1],
                blocks: vec![
                    CfgBlock { id: 0, kind: "entry".into(), predecessors: vec![], successors: vec![1], statement_count: 2, label: "entry".into(), statements: vec![], span: None },
                    CfgBlock { id: 1, kind: "exit".into(), predecessors: vec![0], successors: vec![], statement_count: 1, label: "exit".into(), statements: vec![], span: None },
                ],
                variables: vec![CfgVariable { name: "x".into(), initial_state: "owned".into() }],
            }],
            diagnostics: vec![],
        }
    }

    #[test]
    fn accepts_valid_versioned_cfg_artifact() {
        let raw = serde_json::to_vec(&sample_cfg_artifact()).unwrap();
        let parsed = IrArtifact::parse_and_validate(&raw).unwrap();
        assert_eq!(parsed.stage, IrStage::Cfg);
        assert_eq!(parsed.cfg[0].blocks.len(), 2);
    }

    #[test]
    fn rejects_unsupported_schema_and_missing_provenance() {
        let mut a = sample_cfg_artifact();
        a.schema_version = "9.9.9".into();
        assert_eq!(a.validate().unwrap_err().code, "unsupported_schema");
        a.schema_version = IR_SCHEMA_VERSION.into();
        a.source_fingerprint = "   ".into();
        assert_eq!(a.validate().unwrap_err().code, "invalid_artifact");
    }

    #[test]
    fn rejects_dangling_cfg_edges_and_duplicate_blocks() {
        let mut a = sample_cfg_artifact();
        a.cfg[0].blocks[0].successors.push(99);
        assert_eq!(a.validate().unwrap_err().code, "invalid_artifact");

        let mut dup = sample_cfg_artifact();
        dup.cfg[0].blocks[1].id = 0;
        assert_eq!(dup.validate().unwrap_err().code, "invalid_artifact");
    }
}
