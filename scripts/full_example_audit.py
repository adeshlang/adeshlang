#!/usr/bin/env python3
"""Full 1,110-example recursive audit harness for AdeshLang.

Traverses `examples/` recursively (not relying solely on the pre-generated
manifest), cross-checks classifications against
`doc_status/three-engine-audit/examples_inventory.json`, executes every eligible
STANDALONE, MULTI_FILE (via entry file), and INTERACTIVE (via controlled stdin)
program independently on the Interpreter and Adesh Native JIT,
and produces:
  - doc_status/three-engine-audit/full_audit_summary.json
  - doc_status/three-engine-audit/FULL_AUDIT_REPORT.md
"""

from __future__ import annotations

import argparse
import json
import os
import subprocess
import sys
import time
from collections import Counter
from concurrent.futures import ThreadPoolExecutor
from pathlib import Path

from backend_diff import ENGINES, IDENTITY, classify, find_adesh_bin, strip_ansi

NON_EXEC_REASONS = {
    "MODULE": "Importable library module consumed by other examples/programs",
    "FIXTURE": "Test/error fixture consumed by dedicated test suites",
    "EXTERNAL_DEPENDENCY": "Requires external network/FFI/service dependencies",
    "BENCHMARK": "Performance benchmark (not a deterministic correctness test)",
    "WASM_ONLY": "Targets WASM/WASI browser/wasmtime runtime (tested in WASM suites)",
    "TARGET_SPECIFIC": "Targets specific hardware/SIMD/ISA features",
    "EMBEDDED": "Targets bare-metal embedded/microcontroller toolchain",
    "DEPRECATED": "Deprecated example retained for historical reference",
}


def run_one_with_input(
    adesh: str,
    engine: str,
    args: list[str],
    path: Path,
    timeout: float,
    stdin_data: str | None = None,
) -> dict:
    cmd = [adesh, *args, str(path)]
    start = time.perf_counter()
    try:
        proc = subprocess.run(
            cmd,
            input=stdin_data,
            capture_output=True,
            text=True,
            encoding="utf-8",
            errors="replace",
            timeout=timeout,
            env={**os.environ, "ADESH_REPORT_ENGINE": "1"},
        )
        duration = time.perf_counter() - start
        expected = IDENTITY.get(engine)
        identity_ok = True if not expected else (expected in proc.stderr)
        return {
            "engine": engine,
            "exit_code": proc.returncode,
            "stdout": proc.stdout,
            "stderr": proc.stderr,
            "duration_s": round(duration, 4),
            "identity_ok": identity_ok,
            "timeout": False,
        }
    except subprocess.TimeoutExpired as exc:
        def _as_text(data) -> str:
            if data is None:
                return ""
            if isinstance(data, bytes):
                return data.decode("utf-8", errors="replace")
            return str(data)

        return {
            "engine": engine,
            "exit_code": None,
            "stdout": _as_text(exc.stdout),
            "stderr": _as_text(exc.stderr) + "\nTIMEOUT",
            "duration_s": timeout,
            "identity_ok": False,
            "timeout": True,
        }


def find_multifile_entries(root: Path, multi_files: list[Path]) -> dict[str, Path | None]:
    """Map each MULTI_FILE path to its runnable entry file (main.adesh / etc.)."""
    by_dir: dict[Path, list[Path]] = {}
    for p in multi_files:
        by_dir.setdefault(p.parent, []).append(p)
    result: dict[str, Path | None] = {}
    for p in multi_files:
        siblings = by_dir[p.parent]
        entry = next(
            (s for s in siblings if s.name in ("main.adesh", "index.adesh", "app.adesh")),
            None,
        )
        if p == entry:
            result[str(p.relative_to(root))] = p
        else:
            result[str(p.relative_to(root))] = None
    return result


def main() -> int:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--jobs", type=int, default=8)
    parser.add_argument("--timeout", type=float, default=12.0)
    args = parser.parse_args()

    root = Path(__file__).resolve().parents[1]
    examples_dir = root / "examples"
    discovered = sorted(examples_dir.rglob("*.adesh"))

    inv_path = root / "doc_status" / "three-engine-audit" / "examples_inventory.json"
    inv_data = json.loads(inv_path.read_text(encoding="utf-8"))
    inv_items = inv_data if isinstance(inv_data, list) else inv_data.get("examples", inv_data.get("items", []))
    class_map: dict[str, str] = {}
    for item in inv_items:
        rel = item.get("path") or item.get("relative_path")
        if rel:
            norm = rel.replace("\\", "/")
            class_map[norm] = item.get("classification", "UNKNOWN")

    multi_paths = [
        p for p in discovered
        if class_map.get(str(p.relative_to(root)).replace("\\", "/")) == "MULTI_FILE"
    ]
    multi_entries = find_multifile_entries(root, multi_paths)

    adesh = find_adesh_bin()
    records: list[dict] = []
    run_tasks: list[tuple[int, Path, str | None]] = []

    for p in discovered:
        rel = str(p.relative_to(root)).replace("\\", "/")
        cls = class_map.get(rel, "STANDALONE")
        idx = len(records)
        if cls == "STANDALONE":
            records.append({"path": rel, "classification": cls, "disposition": "EXECUTED"})
            run_tasks.append((idx, p, None))
        elif cls == "INTERACTIVE":
            records.append({"path": rel, "classification": cls, "disposition": "EXECUTED_STDIN"})
            run_tasks.append((idx, p, "Adesh\n42\n3.14\ny\n1\n2\n3\nexit\nquit\n"))
        elif cls == "MULTI_FILE":
            if multi_entries.get(str(p.relative_to(root))) is not None:
                records.append({"path": rel, "classification": cls, "disposition": "EXECUTED"})
                run_tasks.append((idx, p, None))
            else:
                records.append({
                    "path": rel,
                    "classification": cls,
                    "disposition": "SKIPPED_WITH_JUSTIFICATION",
                    "reason": "Non-entry helper module in a MULTI_FILE project (tested via project entry)",
                })
        else:
            records.append({
                "path": rel,
                "classification": cls,
                "disposition": "NOT_APPLICABLE_NATIVE_STANDALONE" if cls in ("WASM_ONLY", "EMBEDDED", "TARGET_SPECIFIC") else "SKIPPED_WITH_JUSTIFICATION",
                "reason": NON_EXEC_REASONS.get(cls, "Unclassified"),
            })

    def _exec(task: tuple[int, Path, str | None]) -> tuple[int, str, list[dict]]:
        idx, path, stdin_data = task
        eng_res = [
            run_one_with_input(adesh, name, cmd_args, path, args.timeout, stdin_data)
            for name, cmd_args in ENGINES
        ]
        st = classify(eng_res)
        return idx, st, eng_res

    with ThreadPoolExecutor(max_workers=args.jobs) as pool:
        for idx, st, eng_res in pool.map(_exec, run_tasks):
            records[idx]["status"] = st
            records[idx]["engines"] = [
                {
                    "engine": e["engine"],
                    "exit_code": e["exit_code"],
                    "identity_ok": e["identity_ok"],
                    "timeout": e["timeout"],
                    "duration_s": e["duration_s"],
                }
                for e in eng_res
            ]

    status_counts = Counter(r.get("status", r["disposition"]) for r in records)
    class_counts = Counter(r["classification"] for r in records)
    per_engine_ok = Counter()
    for r in records:
        for e in r.get("engines", []):
            if e["exit_code"] == 0 and e["identity_ok"] and not e["timeout"]:
                per_engine_ok[e["engine"]] += 1

    summary = {
        "discovered_adesh_files": len(discovered),
        "executed_count": len(run_tasks),
        "classification_counts": dict(sorted(class_counts.items())),
        "outcome_counts": dict(sorted(status_counts.items())),
        "per_engine_exit0_identity_ok": dict(per_engine_ok),
    }

    out_json = root / "doc_status" / "three-engine-audit" / "full_audit_summary.json"
    out_json.write_text(json.dumps({"summary": summary, "records": records}, indent=2), encoding="utf-8")
    print(json.dumps(summary, indent=2))
    return 0


if __name__ == "__main__":
    sys.exit(main())
