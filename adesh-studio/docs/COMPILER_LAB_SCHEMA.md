# Compiler Lab IR Artifact Schema (`1.0.0`)

**Workstream C — Design & Upstream Integration Contract**
Status: Studio-side schema types and validator implemented (`crates/studio-core/src/ir_artifact.rs`). Upstream non-executing CLI exporter (`adesh inspect-ir`) is **pending** and tracked separately under the parent compiler's `docs/NATIVE_QUALITY_GUIDE.md` Part 2 SOP.

> **Safety rule:** Adesh Studio **never** invokes `adesh run --dump-*` as a read-only inspector because `src/main.rs:462-470` calls `cli_impl::dump_ir(&src, &parsed.config)` and then continues directly into program execution.

## 1. Real Compiler Stage Inventory

Audited directly against `src/cli/ir_utils.rs`, `src/ir/mod.rs`, and `src/parsing/cfg_borrow/cfg.rs`:

| Stage ID | Compiler Representation | Current Upstream State | Notes |
| --- | --- | --- | --- |
| `source` | UTF-8 document | Available in Studio | Exact saved snapshot + BLAKE3 fingerprint |
| `ast` | `Parser::parse_program` | Text only (`{:#?}` Debug) | Non-executing export required |
| `hir` | `ast_to_hir(&ast, false)` | Text only (`{:#?}` Debug) | Shared across compiled engines |
| `cfg` | `CfgBuilder::build(func)` | Text only (`format_cfg_to_string`) | Contains `blocks`, `entry`, `exits`, `predecessors`, `successors`, `variables` (`CfgBorrowState`) |
| `lir` | `hir_to_lir(&hir)` | Text only (`{:#?}` Debug) | Low-level SSA IR |
| `vir` | `convert_hir_to_vir(&hir)` | Text only (`Display`) | Value IR (backend-neutral SSA) |
| `mlir` | `generate_mlir_from_hir(&hir, config)` | Text only | Multi-level IR text |
| `mir` | `src/ir/mir/MirModule` | **Blocked** | `--dump-mir` is parsed but not dispatched in `src/cli/ir_utils.rs` |
| `machine_ir` | `crates/adesh-codegen::MachineFunction` | **Blocked** | Internal to codegen; no external dump CLI |
| `adob` | `crates/adesh-object::AdobObject` | Text CLI + Studio Hex Pager | `adesh adob inspect|validate|dump-symbols|dump-sections|dump-relocations` |

Never conflate `mir` (ownership/borrow IR), `vir` (value SSA IR), `lir` (low-level SSA IR), and `machine_ir` (target codegen IR).

## 2. Proposed Minimal Upstream CLI Interface

```text
adesh inspect-ir --stage <ast|hir|cfg|lir|vir|mlir> --format json <file.adesh>
```

Guarantees required from the upstream command:
1. **Non-executing:** returns immediately after serializing the requested stage; never spawns JIT, interpreter, linker, or user code.
2. **Versioned envelope:** emits `schema_version: "1.0.0"`.
3. **Provenance:** includes compiler version, target triple, selected backend, source BLAKE3 fingerprint, and `completeness` (`"complete"` | `"partial"` | `"unavailable"`).
4. **No silent fallback:** unsupported stages exit non-zero with a clear diagnostic naming the unsupported stage.

## 3. Envelope Schema (`1.0.0`)

```json
{
  "schema_version": "1.0.0",
  "compiler_version": "0.4.0",
  "target_triple": "x86_64-unknown-linux-gnu",
  "source_fingerprint": "<blake3-hex>",
  "stage": "cfg",
  "completeness": "complete",
  "build_options": [],
  "pass_id": null,
  "text": null,
  "cfg": [
    {
      "function_name": "main",
      "entry": 0,
      "exits": [1],
      "blocks": [
        {
          "id": 0,
          "kind": "entry",
          "predecessors": [],
          "successors": [1],
          "statement_count": 2,
          "span": { "start_line": 1, "start_col": 1, "end_line": 3, "end_col": 2 }
        }
      ],
      "variables": [
        { "name": "x", "initial_state": "owned" }
      ]
    }
  ],
  "diagnostics": []
}
```

## 4. Studio Validation Rules (`studio-core/src/ir_artifact.rs`)

- Maximum serialized payload accepted: **8 MiB** (`MAX_IR_ARTIFACT_BYTES`).
- Rejects any `schema_version` other than `"1.0.0"`.
- Requires non-empty `compiler_version`, `target_triple`, and `source_fingerprint`.
- Rejects CFG graphs with:
  - duplicate block IDs,
  - `entry` block missing from `blocks`,
  - any `exit`, `predecessor`, or `successor` referencing a missing block ID.
- Never fabricates missing stages or ownership edges.
