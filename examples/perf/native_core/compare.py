#!/usr/bin/env python3
"""Compare matched outputs and interleaved process times at the native gate sizes.

Run from the repo root with python3 examples/perf/native_core/compare.py.
Uses a debug Adesh compiler, and times the binaries including process startup.
"""
import argparse
import os
from decimal import Decimal
from pathlib import Path
import random
import statistics
import subprocess
import tempfile
import time

from run import GATE, with_n

HERE = Path(__file__).resolve().parent


def checked(command):
    return subprocess.check_output(command, timeout=180, text=True).strip()


def compare(args, directory, name, size):
    programs = {lang: directory / lang for lang in ("adesh", "rust", "c")}
    for extension in ("rs", "adesh"):
        source = (HERE / f"{name}.{extension}").read_text()
        (directory / f"main.{extension}").write_text(with_n(source, size))
    checked(["rustc", "-O", directory / "main.rs", "-o", programs["rust"]])
    checked([args.cc, "-std=c11", "-O2", "-ffp-contract=off", f"-DCASE={name}",
             f"-DSIZE={size}", HERE / "reference.c", "-o", programs["c"]])
    checked([args.adesh, "compile-aot", directory / "main.adesh", programs["adesh"],
             "--opt", "O2", "--no-cache"])
    outputs = {lang: checked([exe]) for lang, exe in programs.items()}
    number = float if name in ("nbody", "matmul") else Decimal
    if len({number(text) for text in outputs.values()}) != 1:
        raise ValueError(f"{name} output mismatch {outputs}")

    samples = {lang: [] for lang in programs}
    order = list(programs)
    rng = random.Random(42)
    for _ in range(args.runs):
        rng.shuffle(order)
        for lang in order:
            start = time.perf_counter_ns()
            result = checked([programs[lang]])
            elapsed = time.perf_counter_ns() - start
            if result != outputs[lang]:
                raise ValueError(f"{name} changed output for {lang}")
            samples[lang].append(elapsed / 1e6)
    times = " ".join(f"{k}={statistics.median(v):.3f}" for k, v in samples.items())
    print(f"{name} n={size} output={outputs['rust']} {times}", flush=True)


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--adesh", default="target/debug/adesh")
    parser.add_argument("--cc", default=os.environ.get("CC", "cc"))
    parser.add_argument("--runs", type=int, default=15)
    options = parser.parse_args()
    if options.runs < 1:
        parser.error("runs must be positive")
    print(f"Median elapsed ms, {options.runs} runs including process startup")
    print(checked([options.cc, "--version"]).splitlines()[0], checked(["rustc", "--version"]))
    for case, (n, _, _) in GATE.items():
        with tempfile.TemporaryDirectory() as tmp:
            compare(options, Path(tmp), case, n)
