use crate::{StudioError, StudioResult};
use serde::{Deserialize, Serialize};
use ts_rs::TS;

pub const TRACE_SCHEMA_VERSION: &str = "1.0.0";
pub const MAX_TRACE_BYTES: usize = 16 * 1024 * 1024;
pub const MAX_TRACE_STEPS: usize = 10_000;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
pub struct TraceFrame {
    pub name: String,
    pub file: String,
    pub line: u32,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
pub struct LiveHeaderField {
    pub name: String,
    pub offset: u32,
    pub size: u32,
    pub value: String,
    pub category: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
pub struct LiveMemoryHeader {
    pub name: String,
    pub scope: String,
    pub header_kind: String,
    pub storage: String,
    #[ts(type = "number")]
    pub total_bytes: u64,
    #[ts(type = "number")]
    pub header_bytes: u64,
    #[ts(type = "number")]
    pub payload_bytes: u64,
    pub align_bytes: u32,
    #[serde(default)]
    pub fields: Vec<LiveHeaderField>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
pub struct TraceVar {
    pub name: String,
    pub scope: String,
    pub type_name: String,
    pub value: String,
    #[ts(type = "number")]
    pub size_bytes: u64,
    #[ts(type = "number")]
    pub header_bytes: u64,
    #[ts(type = "number")]
    pub payload_bytes: u64,
    pub storage: String,
    pub is_const: bool,
    pub header: LiveMemoryHeader,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
pub struct TraceVarChange {
    pub kind: String,
    pub name: String,
    pub scope: String,
    pub type_name: String,
    pub old_value: Option<String>,
    pub new_value: Option<String>,
    #[ts(type = "number")]
    pub delta_bytes: i64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
pub struct TraceStepMemory {
    #[ts(type = "number")]
    pub total_variable_bytes: u64,
    #[ts(type = "number")]
    pub heap_memory: u64,
    #[ts(type = "number")]
    pub stack_memory: u64,
    #[ts(type = "number")]
    pub array_memory: u64,
    #[ts(type = "number")]
    pub string_memory: u64,
    #[ts(type = "number")]
    pub object_memory: u64,
    #[ts(type = "number")]
    pub active_shared: u64,
    #[ts(type = "number")]
    pub active_unique: u64,
    #[ts(type = "number")]
    pub active_weak: u64,
    #[ts(type = "number")]
    pub scope_count: u64,
    #[ts(type = "number")]
    pub total_allocs: u64,
    #[ts(type = "number")]
    pub delta_bytes: i64,
    #[ts(type = "number")]
    pub delta_allocs: i64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
pub struct TraceStep {
    #[ts(type = "number")]
    pub index: u64,
    pub event: String,
    pub file: String,
    pub line: u32,
    pub col: u32,
    pub statement_kind: String,
    pub source_line: String,
    pub function: String,
    pub depth: u32,
    #[serde(default)]
    pub stack: Vec<TraceFrame>,
    #[ts(type = "number")]
    pub elapsed_us: u64,
    #[ts(type = "number")]
    pub delta_us: u64,
    #[serde(default)]
    pub variables: Vec<TraceVar>,
    #[serde(default)]
    pub changes: Vec<TraceVarChange>,
    #[serde(default)]
    pub output: String,
    pub error: Option<String>,
    pub memory: TraceStepMemory,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
pub struct TraceFunctionStat {
    pub name: String,
    #[ts(type = "number")]
    pub calls: u64,
    #[ts(type = "number")]
    pub steps: u64,
    #[ts(type = "number")]
    pub total_us: u64,
    #[ts(type = "number")]
    pub self_us: u64,
    pub max_depth: u32,
    #[ts(type = "number")]
    pub peak_bytes: u64,
    #[ts(type = "number")]
    pub error_count: u64,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, TS)]
pub struct MemorySummary {
    #[ts(type = "number")]
    pub variable_count: u64,
    #[ts(type = "number")]
    pub total_variable_bytes: u64,
    #[ts(type = "number")]
    pub final_variable_bytes: u64,
    #[ts(type = "number")]
    pub peak_variable_bytes: u64,
    #[ts(type = "number")]
    pub total_array_metadata_bytes: u64,
    #[ts(type = "number")]
    pub total_array_data_bytes: u64,
    #[ts(type = "number")]
    pub scope_count: u64,
    #[ts(type = "number")]
    pub promise_count: u64,
    #[ts(type = "number")]
    pub timer_count: u64,
    #[ts(type = "number")]
    pub method_cache_count: u64,
    #[ts(type = "number")]
    pub method_cache_hits: u64,
    #[ts(type = "number")]
    pub method_cache_lookups: u64,
    pub method_cache_hit_pct: f64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
pub struct MemoryCategories {
    #[ts(type = "number")]
    pub compiler_memory: u64,
    #[ts(type = "number")]
    pub runtime_memory: u64,
    #[ts(type = "number")]
    pub heap_memory: u64,
    #[ts(type = "number")]
    pub stack_memory: u64,
    #[ts(type = "number")]
    pub static_data: u64,
    #[ts(type = "number")]
    pub object_memory: u64,
    #[ts(type = "number")]
    pub array_memory: u64,
    #[ts(type = "number")]
    pub string_memory: u64,
    #[ts(type = "number")]
    pub function_metadata: u64,
    #[ts(type = "number")]
    pub type_metadata: u64,
    #[ts(type = "number")]
    pub symbol_metadata: u64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
pub struct AllocSiteInfo {
    pub label: String,
    pub file: Option<String>,
    pub line: Option<u32>,
    pub function: Option<String>,
    pub category: String,
    #[ts(type = "number")]
    pub count: u64,
    #[ts(type = "number")]
    pub bytes: u64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
pub struct AllocatorTelemetry {
    #[ts(type = "number")]
    pub heap_allocations: u64,
    #[ts(type = "number")]
    pub heap_deallocations: u64,
    #[ts(type = "number")]
    pub heap_bytes: u64,
    #[ts(type = "number")]
    pub arena_allocations: u64,
    #[ts(type = "number")]
    pub arena_deallocations: u64,
    #[ts(type = "number")]
    pub arena_bytes: u64,
    #[ts(type = "number")]
    pub bump_allocations: u64,
    #[ts(type = "number")]
    pub bump_deallocations: u64,
    #[ts(type = "number")]
    pub bump_bytes: u64,
    #[ts(type = "number")]
    pub total_allocations: u64,
    #[ts(type = "number")]
    pub total_deallocations: u64,
    #[ts(type = "number")]
    pub current_live_bytes: u64,
    #[ts(type = "number")]
    pub peak_live_bytes: u64,
    #[ts(type = "number")]
    pub tracked_allocated_bytes: u64,
    #[ts(type = "number")]
    pub failed_allocations: u64,
    #[ts(type = "number")]
    pub bump_fragmentation_bp: u64,
    #[ts(type = "number")]
    pub bump_live_bytes: u64,
    #[ts(type = "number")]
    pub bump_reserved_bytes: u64,
    #[ts(type = "number")]
    pub active_shared: u64,
    #[ts(type = "number")]
    pub active_unique: u64,
    #[ts(type = "number")]
    pub active_weak: u64,
    #[serde(default)]
    pub allocation_sites: Vec<AllocSiteInfo>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
pub struct TypeMemoryStat {
    pub type_name: String,
    #[ts(type = "number")]
    pub count: u64,
    #[ts(type = "number")]
    pub bytes: u64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
pub struct VariableMemoryStat {
    pub name: String,
    pub type_name: String,
    #[ts(type = "number")]
    pub size_bytes: u64,
    pub is_const: bool,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, TS)]
pub struct ArrayHeaderInfo {
    pub name: String,
    pub scope: String,
    pub element_type: String,
    #[ts(type = "number")]
    pub length: u64,
    #[ts(type = "number")]
    pub capacity: u64,
    #[ts(type = "number")]
    pub metadata_bytes: u64,
    #[ts(type = "number")]
    pub data_bytes: u64,
    #[ts(type = "number")]
    pub total_bytes: u64,
    #[ts(type = "number")]
    pub slack_bytes: u64,
    pub utilization_pct: f64,
    pub inline_sao: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
pub struct StringHeaderInfo {
    pub name: String,
    pub scope: String,
    #[ts(type = "number")]
    pub byte_len: u64,
    #[ts(type = "number")]
    pub char_len: u64,
    #[ts(type = "number")]
    pub capacity: u64,
    #[ts(type = "number")]
    pub header_bytes: u64,
    #[ts(type = "number")]
    pub payload_bytes: u64,
    pub sso_eligible: bool,
    pub storage: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
pub struct ObjectHeaderInfo {
    pub name: String,
    pub scope: String,
    pub class_name: String,
    #[ts(type = "number")]
    pub field_count: u64,
    #[ts(type = "number")]
    pub header_bytes: u64,
    #[ts(type = "number")]
    pub slot_bytes: u64,
    #[ts(type = "number")]
    pub map_bytes: u64,
    #[ts(type = "number")]
    pub total_bytes: u64,
    pub packed_layout: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
pub struct SmartPointerInfo {
    pub name: String,
    pub scope: String,
    pub kind: String,
    #[ts(type = "number")]
    pub strong_count: u64,
    #[ts(type = "number")]
    pub weak_count: u64,
    pub is_alive: bool,
    pub inner_type: String,
    #[ts(type = "number")]
    pub header_bytes: u64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
pub struct HeaderFieldSpec {
    pub name: String,
    pub type_name: String,
    pub offset: u32,
    pub size: u32,
    pub category: String,
    pub note: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
pub struct MemoryHeaderSchema {
    pub id: String,
    pub name: String,
    pub source: String,
    pub repr: String,
    pub total_bytes: u32,
    pub align_bytes: u32,
    pub description: String,
    #[serde(default)]
    pub fields: Vec<HeaderFieldSpec>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
pub struct MemoryInsight {
    pub severity: String,
    pub category: String,
    pub title: String,
    pub detail: String,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, TS)]
pub struct MemoryIntelReport {
    pub summary: MemorySummary,
    pub categories: MemoryCategories,
    pub allocator: AllocatorTelemetry,
    #[serde(default)]
    pub by_type: Vec<TypeMemoryStat>,
    #[serde(default)]
    pub variables: Vec<VariableMemoryStat>,
    #[serde(default)]
    pub arrays: Vec<ArrayHeaderInfo>,
    #[serde(default)]
    pub strings: Vec<StringHeaderInfo>,
    #[serde(default)]
    pub objects: Vec<ObjectHeaderInfo>,
    #[serde(default)]
    pub smart_pointers: Vec<SmartPointerInfo>,
    #[serde(default)]
    pub live_headers: Vec<LiveMemoryHeader>,
    #[serde(default)]
    pub header_schemas: Vec<MemoryHeaderSchema>,
    #[serde(default)]
    pub insights: Vec<MemoryInsight>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, TS)]
pub struct TraceReport {
    pub schema_version: String,
    pub compiler_version: String,
    pub target_triple: String,
    pub source_fingerprint: String,
    pub source_path: String,
    pub pointer_width_bits: u32,
    pub exit_code: i32,
    #[ts(type = "number")]
    pub duration_us: u64,
    #[ts(type = "number")]
    pub total_steps_recorded: u64,
    #[ts(type = "number")]
    pub total_steps_seen: u64,
    pub truncated: bool,
    pub peak_depth: u32,
    #[serde(default)]
    pub stdout: String,
    pub error: Option<String>,
    #[serde(default)]
    pub steps: Vec<TraceStep>,
    #[serde(default)]
    pub functions: Vec<TraceFunctionStat>,
    pub memory: MemoryIntelReport,
}

impl TraceReport {
    pub fn parse_and_validate(raw: &[u8]) -> StudioResult<Self> {
        if raw.len() > MAX_TRACE_BYTES {
            return Err(StudioError::new("resource_limit", "Trace report exceeds the 16 MiB limit."));
        }
        let report: Self = serde_json::from_slice(raw)
            .map_err(|err| StudioError::new("invalid_artifact", format!("Trace report JSON is malformed: {err}")))?;
        report.validate()?;
        Ok(report)
    }

    pub fn validate(&self) -> StudioResult<()> {
        if self.schema_version != TRACE_SCHEMA_VERSION {
            return Err(StudioError::new(
                "unsupported_schema",
                format!("Unsupported trace schema version `{}` (expected `{TRACE_SCHEMA_VERSION}`).", self.schema_version),
            ));
        }
        if self.compiler_version.trim().is_empty() || self.source_fingerprint.trim().is_empty() {
            return Err(StudioError::new(
                "invalid_artifact",
                "Trace report must include compiler_version and source_fingerprint.",
            ));
        }
        if self.steps.len() > MAX_TRACE_STEPS {
            return Err(StudioError::new("resource_limit", "Trace report exceeds the maximum step limit."));
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample_report() -> TraceReport {
        TraceReport {
            schema_version: TRACE_SCHEMA_VERSION.into(),
            compiler_version: "0.4.0".into(),
            target_triple: "x86_64-pc-windows-msvc".into(),
            source_fingerprint: "deadbeef".into(),
            source_path: "main.adesh".into(),
            pointer_width_bits: 64,
            exit_code: 0,
            duration_us: 420,
            total_steps_recorded: 1,
            total_steps_seen: 1,
            truncated: false,
            peak_depth: 1,
            stdout: "hello\n".into(),
            error: None,
            steps: vec![TraceStep {
                index: 0,
                event: "assign".into(),
                file: "main.adesh".into(),
                line: 1,
                col: 1,
                statement_kind: "declaration".into(),
                source_line: "let x = 42".into(),
                function: "(module)".into(),
                depth: 1,
                stack: vec![TraceFrame { name: "(module)".into(), file: "main.adesh".into(), line: 1 }],
                elapsed_us: 12,
                delta_us: 12,
                variables: vec![],
                changes: vec![],
                output: String::new(),
                error: None,
                memory: TraceStepMemory {
                    total_variable_bytes: 8,
                    heap_memory: 0,
                    stack_memory: 128,
                    array_memory: 0,
                    string_memory: 0,
                    object_memory: 0,
                    active_shared: 0,
                    active_unique: 0,
                    active_weak: 0,
                    scope_count: 1,
                    total_allocs: 0,
                    delta_bytes: 8,
                    delta_allocs: 0,
                },
            }],
            functions: vec![TraceFunctionStat {
                name: "(module)".into(),
                calls: 1,
                steps: 1,
                total_us: 12,
                self_us: 12,
                max_depth: 1,
                peak_bytes: 8,
                error_count: 0,
            }],
            memory: MemoryIntelReport {
                summary: MemorySummary {
                    variable_count: 1,
                    total_variable_bytes: 8,
                    final_variable_bytes: 8,
                    peak_variable_bytes: 8,
                    total_array_metadata_bytes: 0,
                    total_array_data_bytes: 0,
                    scope_count: 1,
                    promise_count: 0,
                    timer_count: 0,
                    method_cache_count: 0,
                    method_cache_hits: 0,
                    method_cache_lookups: 0,
                    method_cache_hit_pct: 0.0,
                },
                categories: MemoryCategories {
                    compiler_memory: 1,
                    runtime_memory: 8,
                    heap_memory: 0,
                    stack_memory: 128,
                    static_data: 0,
                    object_memory: 0,
                    array_memory: 0,
                    string_memory: 0,
                    function_metadata: 0,
                    type_metadata: 0,
                    symbol_metadata: 1,
                },
                allocator: AllocatorTelemetry {
                    heap_allocations: 0,
                    heap_deallocations: 0,
                    heap_bytes: 0,
                    arena_allocations: 0,
                    arena_deallocations: 0,
                    arena_bytes: 0,
                    bump_allocations: 0,
                    bump_deallocations: 0,
                    bump_bytes: 0,
                    total_allocations: 0,
                    total_deallocations: 0,
                    current_live_bytes: 0,
                    peak_live_bytes: 0,
                    tracked_allocated_bytes: 0,
                    failed_allocations: 0,
                    bump_fragmentation_bp: 0,
                    bump_live_bytes: 0,
                    bump_reserved_bytes: 0,
                    active_shared: 0,
                    active_unique: 0,
                    active_weak: 0,
                    allocation_sites: vec![],
                },
                by_type: vec![],
                variables: vec![],
                arrays: vec![],
                strings: vec![],
                objects: vec![],
                smart_pointers: vec![],
                live_headers: vec![],
                header_schemas: vec![],
                insights: vec![],
            },
        }
    }

    #[test]
    fn validates_roundtrip_trace_report() {
        let raw = serde_json::to_vec(&sample_report()).unwrap();
        let parsed = TraceReport::parse_and_validate(&raw).unwrap();
        assert_eq!(parsed.steps.len(), 1);
        assert_eq!(parsed.pointer_width_bits, 64);
    }

    #[test]
    fn rejects_wrong_schema_version() {
        let mut r = sample_report();
        r.schema_version = "9.9.9".into();
        assert_eq!(r.validate().unwrap_err().code, "unsupported_schema");
    }
}
