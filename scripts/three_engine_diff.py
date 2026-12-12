#!/usr/bin/env python3
"""Differential runner for Interpreter / Cranelift Native JIT / Adesh Native JIT.

Usage:
  python3 scripts/three_engine_diff.py path/to/example.adesh
  python3 scripts/three_engine_diff.py --inventory docs/three-engine-audit/examples_inventory.json

Records requested backend, engine identity line, exit code, stdout/stderr, and
duration. A missing `[engine]` identity marker for JIT backends is a failure
(prevents silent wrong-backend passes).
"""

from __future__ import annotations

import argparse
import json
import os
import subprocess
import sys
import time
from pathlib import Path

ENGINES = (
    ("interpreter", ["run", "--backend=interpreter", "--quiet"]),
    ("cranelift-njit", ["run", "--backend=njit", "--jit-backend=cranelift", "--quiet"]),
    ("adesh-njit", ["run", "--adesh-njit", "--quiet"]),
)

IDENTITY = {
    "cranelift-njit": "[engine] Cranelift Native JIT",
    "adesh-njit": "[engine] Adesh Native JIT",
}

_ANSI_RE = __import__("re").compile(r"\x1b\[[0-9;]*m")


def strip_ansi(s: str) -> str:
    """Normalize terminal chrome and CRLF for visible-output comparison.

    Engines may place trailing spaces inside vs outside color spans, and on
    Windows C stdio vs Rust stdout can emit CRLF vs LF; visible glyphs must
    still match. Raw stdout is retained in the JSON report.
    """
    return _ANSI_RE.sub("", s).replace("\r\n", "\n")


def find_adesh_bin() -> str:
    env = os.environ.get("ADESH_BIN")
    if env:
        return env
    root = Path(__file__).resolve().parents[1]
    exe = "adesh.exe" if os.name == "nt" else "adesh"
    # Prefer debug for iteration speed; release only if explicitly present and
    # debug is missing (ADESH_BIN always wins).
    for candidate in (
        root / "target" / "debug" / exe,
        root / "target" / "release" / exe,
    ):
        if candidate.exists():
            return str(candidate)
    return "adesh"


def run_one(adesh: str, engine: str, args: list[str], path: Path, timeout: float) -> dict:
    cmd = [adesh, *args, str(path)]
    start = time.perf_counter()
    try:
        proc = subprocess.run(
            cmd,
            capture_output=True,
            text=True,
            encoding="utf-8",
            errors="replace",
            timeout=timeout,
            env={**os.environ, "ADESH_REPORT_ENGINE": "1"},
        )
        duration = time.perf_counter() - start
        stdout = proc.stdout
        stderr = proc.stderr
        identity_ok = True
        expected = IDENTITY.get(engine)
        if expected and expected not in stderr:
            identity_ok = False
        return {
            "engine": engine,
            "command": cmd,
            "exit_code": proc.returncode,
            "stdout": stdout,
            "stderr": stderr,
            "duration_s": duration,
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
            "command": cmd,
            "exit_code": None,
            "stdout": _as_text(exc.stdout),
            "stderr": _as_text(exc.stderr) + "\nTIMEOUT",
            "duration_s": timeout,
            "identity_ok": False,
            "timeout": True,
        }


def classify(results: list[dict]) -> str:
    if any(r.get("timeout") for r in results):
        return "TIMEOUT"
    if any(not r.get("identity_ok", True) for r in results):
        return "BACKEND_IDENTITY_FAILURE"
    exits = {r["exit_code"] for r in results}
    if len(exits) > 1:
        return "EXIT_MISMATCH"
    visible = {strip_ansi(r["stdout"]) for r in results}
    if len(visible) > 1:
        return "STDOUT_MISMATCH"
    raw = {r["stdout"] for r in results}
    if len(raw) > 1:
        # Visible text matches; ANSI / color-span placement differs.
        if exits == {0}:
            return "PASS_VISIBLE"
        return "RUNTIME_FAILURE"
    if exits == {0}:
        return "PASS"
    return "RUNTIME_FAILURE"


def main() -> int:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("paths", nargs="*", help=".adesh files to run")
    parser.add_argument("--inventory", help="JSON inventory; runs STANDALONE entries")
    parser.add_argument("--timeout", type=float, default=30.0)
    parser.add_argument("--json-out", help="Write machine-readable report")
    parser.add_argument("--limit", type=int, default=0, help="Max examples (0 = all)")
    parser.add_argument("--jobs", type=int, default=1, help="Parallel worker count")
    args = parser.parse_args()

    root = Path(__file__).resolve().parents[1]
    files: list[Path] = [Path(p) for p in args.paths]
    if args.inventory:
        inv = json.loads(Path(args.inventory).read_text())
        items = inv if isinstance(inv, list) else inv.get("examples", inv.get("items", []))
        for item in items:
            if item.get("classification") != "STANDALONE":
                continue
            rel = item.get("path") or item.get("relative_path")
            if not rel or not str(rel).endswith(".adesh"):
                continue
            candidate = root / rel
            if candidate.is_file():
                files.append(candidate)

    # de-dupe while preserving order
    seen = set()
    uniq: list[Path] = []
    for f in files:
        key = str(f.resolve()) if f.exists() else str(f)
        if key in seen:
            continue
        seen.add(key)
        uniq.append(f)
    if args.limit:
        uniq = uniq[: args.limit]

    adesh = find_adesh_bin()
    report = {"adesh_bin": adesh, "results": []}
    failures = 0

    def _eval_one(path: Path) -> tuple[dict, bool, str]:
        if not path.exists():
            return {"path": str(path), "status": "MISSING"}, False, f"MISSING {path}"
        engine_results = [
            run_one(adesh, name, cmd_args, path, args.timeout) for name, cmd_args in ENGINES
        ]
        status = classify(engine_results)
        entry = {"path": str(path), "status": status, "engines": engine_results}
        ok = status in ("PASS", "PASS_VISIBLE")
        marker = "OK" if status == "PASS" else status
        return entry, ok, f"{marker:24} {path}"

    if args.jobs > 1:
        from concurrent.futures import ThreadPoolExecutor

        with ThreadPoolExecutor(max_workers=args.jobs) as pool:
            outcomes = list(pool.map(_eval_one, uniq))
    else:
        outcomes = [_eval_one(p) for p in uniq]

    for entry, ok, line in outcomes:
        report["results"].append(entry)
        if not ok:
            failures += 1
        print(line)

    if args.json_out:
        Path(args.json_out).write_text(json.dumps(report, indent=2))
        print(f"wrote {args.json_out}")

    print(f"summary: {len(uniq)} examples, {failures} failures")
    return 1 if failures else 0


if __name__ == "__main__":
    sys.exit(main())
