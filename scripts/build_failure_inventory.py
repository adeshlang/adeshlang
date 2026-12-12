#!/usr/bin/env python3
"""Build a clustered three-engine failure inventory from the full audit.

Re-executes every EXIT_MISMATCH / STDOUT_MISMATCH / BACKEND_IDENTITY_FAILURE /
TIMEOUT record with full stdout/stderr capture, then clusters by normalized
stderr / divergence signature for Stage-1 remediation planning.

Outputs:
  - docs/three-engine-audit/FAILURE_INVENTORY.json
  - docs/three-engine-audit/FAILURE_INVENTORY.md
"""

from __future__ import annotations

import argparse
import json
import re
import sys
from collections import Counter, defaultdict
from concurrent.futures import ThreadPoolExecutor
from pathlib import Path

from three_engine_diff import ENGINES, classify, find_adesh_bin, strip_ansi
from full_example_audit import run_one_with_input

_PATH_RE = re.compile(r"(/[^\s:]+)+\.adesh")
_LINE_RE = re.compile(r"line\s+\d+|:\d+:\d+")
_HEX_RE = re.compile(r"0x[0-9a-fA-F]+")
_TMP_RE = re.compile(r"/tmp/[^\s]+")


def normalize_diag(text: str, limit: int = 400) -> str:
    s = strip_ansi(text or "")
    s = _TMP_RE.sub("<tmp>", s)
    s = _PATH_RE.sub("<path>.adesh", s)
    s = _LINE_RE.sub("<loc>", s)
    s = _HEX_RE.sub("<hex>", s)
    s = re.sub(r"\s+", " ", s).strip()
    return s[:limit]


def suspect_subsystem(status: str, engines: list[dict]) -> str:
    joined = "\n".join(
        (e.get("stderr") or "") + "\n" + (e.get("stdout") or "") for e in engines
    )
    low = joined.lower()
    if "memory safety" in low or "e0382" in low or "ownership" in low:
        return "memory_safety/ownership"
    if "unsupported stdlib" in low or "unsupported builtin" in low:
        return "stdlib_dispatch"
    if "json" in low:
        return "json"
    if "type mismatch" in low or "e0308" in low:
        return "type_system"
    if "expect" in low and "ad0002" in low:
        return "parser"
    if "native jit error" in low or "unhandled runtime" in low:
        return "jit_runtime"
    if "segfault" in low or "signal" in low or "stack overflow" in low:
        return "native_crash"
    if status == "STDOUT_MISMATCH":
        return "stdout_formatting_or_eval_order"
    if status == "TIMEOUT":
        return "timeout_or_hang"
    if status == "BACKEND_IDENTITY_FAILURE":
        return "frontend_or_identity"
    return "uncategorized"


def main() -> int:
    ap = argparse.ArgumentParser(description=__doc__)
    ap.add_argument("--jobs", type=int, default=10)
    ap.add_argument("--timeout", type=float, default=12.0)
    ap.add_argument("--limit", type=int, default=0, help="Max failures to re-run (0=all)")
    args = ap.parse_args()

    root = Path(__file__).resolve().parents[1]
    summary_path = root / "docs" / "three-engine-audit" / "full_audit_summary.json"
    data = json.loads(summary_path.read_text(encoding="utf-8"))
    fail_statuses = {
        "EXIT_MISMATCH",
        "STDOUT_MISMATCH",
        "BACKEND_IDENTITY_FAILURE",
        "TIMEOUT",
    }
    targets = [r for r in data["records"] if r.get("status") in fail_statuses]
    if args.limit:
        targets = targets[: args.limit]

    adesh = find_adesh_bin()
    inventory: list[dict] = []

    def _run(rec: dict) -> dict:
        path = root / rec["path"]
        eng_res = [
            run_one_with_input(adesh, name, cmd, path, args.timeout, None)
            for name, cmd in ENGINES
        ]
        status = classify(eng_res)
        outs = {e["engine"]: strip_ansi(e.get("stdout") or "") for e in eng_res}
        errs = {e["engine"]: normalize_diag(e.get("stderr") or "") for e in eng_res}
        # Divergence key: status + cranelift/adesh stderr head + stdout len pattern
        sig_parts = [status]
        for eng in ("interpreter", "cranelift-njit", "adesh-njit"):
            e = next(x for x in eng_res if x["engine"] == eng)
            sig_parts.append(
                f"{eng}:exit={e.get('exit_code')}:id={e.get('identity_ok')}:"
                f"t={e.get('timeout')}:{errs[eng][:160]}"
            )
        if status == "STDOUT_MISMATCH":
            # Prefer first differing line signature over full text
            lines = {k: v.splitlines() for k, v in outs.items()}
            diff_note = []
            max_len = max(len(v) for v in lines.values())
            for i in range(max_len):
                vals = {k: (lines[k][i] if i < len(lines[k]) else "<missing>") for k in lines}
                if len(set(vals.values())) > 1:
                    diff_note.append(f"L{i}:{vals}")
                    if len(diff_note) >= 2:
                        break
            sig_parts.append("stdout_diff=" + ";".join(diff_note)[:240])
        cluster_key = " || ".join(sig_parts)[:500]
        return {
            "path": rec["path"],
            "classification": rec.get("classification"),
            "prior_status": rec.get("status"),
            "status": status,
            "suspected_subsystem": suspect_subsystem(status, eng_res),
            "cluster_key": cluster_key,
            "engines": [
                {
                    "engine": e["engine"],
                    "exit_code": e["exit_code"],
                    "identity_ok": e["identity_ok"],
                    "timeout": e["timeout"],
                    "duration_s": e["duration_s"],
                    "stdout": (e.get("stdout") or "")[:2000],
                    "stderr": (e.get("stderr") or "")[:2000],
                    "stdout_visible": outs[e["engine"]][:2000],
                    "stderr_norm": errs[e["engine"]],
                }
                for e in eng_res
            ],
            "root_cause": None,
            "regression_test": None,
            "resolution_status": "open",
        }

    with ThreadPoolExecutor(max_workers=args.jobs) as pool:
        for item in pool.map(_run, targets):
            inventory.append(item)

    by_status = Counter(i["status"] for i in inventory)
    by_subsys = Counter(i["suspected_subsystem"] for i in inventory)
    clusters: dict[str, list[dict]] = defaultdict(list)
    for i in inventory:
        clusters[i["cluster_key"]].append({"path": i["path"], "status": i["status"]})

    cluster_summaries = sorted(
        (
            {
                "size": len(members),
                "status": members[0]["status"],
                "sample_paths": [m["path"] for m in members[:8]],
                "cluster_key": key[:400],
            }
            for key, members in clusters.items()
        ),
        key=lambda c: (-c["size"], c["status"], c["cluster_key"]),
    )

    out = {
        "baseline_commit_hint": "generated_from_live_repro",
        "adesh_bin": adesh,
        "failure_count": len(inventory),
        "by_status": dict(sorted(by_status.items())),
        "by_suspected_subsystem": dict(sorted(by_subsys.items())),
        "cluster_count": len(cluster_summaries),
        "top_clusters": cluster_summaries[:80],
        "records": inventory,
    }
    out_json = root / "docs" / "three-engine-audit" / "FAILURE_INVENTORY.json"
    out_json.write_text(json.dumps(out, indent=2), encoding="utf-8")

    md = [
        "# Three-Engine Failure Inventory",
        "",
        f"- Failures re-executed: **{len(inventory)}**",
        f"- Clusters: **{len(cluster_summaries)}**",
        f"- Binary: `{adesh}`",
        "",
        "## By status",
        "",
        "| Status | Count |",
        "|---|---:|",
    ]
    for k, v in sorted(by_status.items()):
        md.append(f"| {k} | {v} |")
    md += ["", "## By suspected subsystem", "", "| Subsystem | Count |", "|---|---:|"]
    for k, v in by_subsys.most_common():
        md.append(f"| {k} | {v} |")
    md += ["", "## Top clusters (by size)", ""]
    for i, c in enumerate(cluster_summaries[:40], 1):
        md.append(f"### Cluster {i} — size {c['size']} — `{c['status']}`")
        md.append("")
        md.append("Samples:")
        for p in c["sample_paths"]:
            md.append(f"- `{p}`")
        md.append("")
        md.append("Signature (truncated):")
        md.append("")
        md.append("```")
        md.append(c["cluster_key"][:500])
        md.append("```")
        md.append("")
    out_md = root / "docs" / "three-engine-audit" / "FAILURE_INVENTORY.md"
    out_md.write_text("\n".join(md) + "\n", encoding="utf-8")
    print(json.dumps({
        "failure_count": len(inventory),
        "by_status": out["by_status"],
        "by_suspected_subsystem": out["by_suspected_subsystem"],
        "cluster_count": out["cluster_count"],
        "top_cluster_sizes": [c["size"] for c in cluster_summaries[:15]],
    }, indent=2))
    return 0


if __name__ == "__main__":
    sys.exit(main())
