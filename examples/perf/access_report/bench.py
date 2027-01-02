"""Linux build and execution benchmark. Run from the repository root."""
import argparse
import csv
import os
from pathlib import Path
import random
import shutil
import subprocess
import sys
import tempfile
import time


def fixture(path, count):
    rng = random.Random(42)
    totals = dict(success=0, client_errors=0, server_errors=0,
                  checkout_failures=0, slow=0, invalid=0)
    with path.open("w", encoding="ascii", newline="") as out:
        for i in range(count):
            route = rng.choice(["/home", "/cart", "/checkout", "/products"])
            status = rng.choice([200, 200, 200, 201, 403, 404, 500, 503])
            latency = rng.choice(["fast", "fast", "fast", "slow"])
            if i % 97 == 0:
                out.write("truncated\n")
                totals["invalid"] += 1
                continue
            out.write(f"{route}\t{status}\t{latency}\n")
            totals[{2: "success", 4: "client_errors", 5: "server_errors"}[status // 100]] += 1
            totals["checkout_failures"] += status >= 500 and route == "/checkout"
            totals["slow"] += latency == "slow"
    return "".join(f"{key} {value}\n" for key, value in totals.items()).encode()


def measure(command, cwd, log):
    with log.open("wb") as output:
        start = time.monotonic()
        proc = subprocess.Popen(command, cwd=cwd, stdout=output, stderr=subprocess.STDOUT)
        _, status, usage = os.wait4(proc.pid, 0)
        elapsed = time.monotonic() - start
        proc.returncode = os.waitstatus_to_exitcode(status)
    result = log.read_bytes()
    if proc.returncode:
        raise RuntimeError((command, proc.returncode, result[-2000:]))
    return elapsed, usage.ru_maxrss, result


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("compiler", type=Path, nargs="+")
    parser.add_argument("--rows", type=int, default=500000)
    parser.add_argument("--runs", type=int, default=3)
    parser.add_argument("--references", action="store_true", help="also build with cc and rustc")
    args = parser.parse_args()
    if args.rows < 1 or args.runs < 1:
        parser.error("rows and runs must be positive")
    writer = csv.writer(sys.stdout)
    writer.writerow(["compiler", "level", "trial", "input_bytes", "build_s",
                     "build_peak_KiB", "exe_bytes", "run_s", "run_peak_KiB"])
    with tempfile.TemporaryDirectory() as tmp:
        root = Path(tmp)
        source = Path(__file__).with_name("main.adesh").resolve()
        data = root / "access.tsv"
        expected = fixture(data, args.rows)
        exe = root / "report"
        for trial in range(args.runs):
            for level in range(4):
                builds = [(c.name, [c.resolve(), "build", source, f"-O{level}",
                                    "--no-cache", "-o", exe]) for c in args.compiler]
                if args.references:
                    strip_c = ["-s"] if level else []
                    strip_rs = ["-C", "strip=symbols"] if level else []
                    builds.extend([
                        ("cc", [shutil.which("cc") or "cc", source.with_name("reference.c"),
                                f"-O{level}", *strip_c, "-o", exe]),
                        ("rustc", ["rustc", source.with_name("reference.rs"), "--edition=2024",
                                   "-C", f"opt-level={level}", *strip_rs, "-o", exe]),
                    ])
                for name, command in builds[::1 if trial % 2 == 0 else -1]:
                    build, peak, _ = measure(command, Path.cwd(), root / "build.log")
                    runtime, rss, actual = measure([exe], root, root / "result")
                    if actual != expected:
                        raise ValueError((level, expected, actual[:500]))
                    writer.writerow([name, level, trial, data.stat().st_size,
                                     round(build, 5), peak, exe.stat().st_size,
                                     round(runtime, 5), rss])
                    sys.stdout.flush()


if __name__ == "__main__":
    main()
