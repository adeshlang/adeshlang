#!/usr/bin/env python3
"""Build, check and time the native_core programs.

Times the produced executables, never the compiler. Usage:
    run.py --adesh PATH [--opt O2] [--runs 10] [--parity] [program[:n] ...]
"""
import argparse, os, re, statistics, subprocess, sys, tempfile, time

HERE = os.path.dirname(os.path.abspath(__file__))
# program -> problem sizes
DEFAULT = {
    "array_fill_sum": [1000, 10000],
    "bubble_sort": [200],
    "matmul": [16],
    "struct_update": [20000],
    "nbody": [200],
    "binary_trees": [8],
    "string_scan": [500],
    "calls": [22],
}


def with_n(text, n):
    out, k = re.subn(r"(let n(?:: \w+)? = )\d+;", rf"\g<1>{n};", text, count=1)
    assert k == 1, "program has no `let n = ...;`"
    return out


def run(cmd, timeout=600):
    p = subprocess.run(cmd, capture_output=True, text=True, timeout=timeout)
    return p.returncode, p.stdout.strip(), p.stderr.strip()


def median_ms(cmd, runs):
    samples = []
    for _ in range(runs):
        t = time.perf_counter()
        subprocess.run(cmd, stdout=subprocess.DEVNULL, check=False)
        samples.append((time.perf_counter() - t) * 1000)
    return statistics.median(samples)


def instructions(exe):
    """Total user instructions executed, from callgrind (deterministic)."""
    with tempfile.NamedTemporaryFile() as f:
        p = subprocess.run(
            ["valgrind", "--tool=callgrind", f"--callgrind-out-file={f.name}", exe],
            capture_output=True, text=True, check=False,
        )
    m = re.search(r"Collected : (\d+)", p.stderr)
    return int(m.group(1)) if m else None


def main():
    ap = argparse.ArgumentParser()
    ap.add_argument("--adesh", required=True)
    ap.add_argument("--opt", default="O2")
    ap.add_argument("--runs", type=int, default=10)
    ap.add_argument("--parity", action="store_true")
    ap.add_argument("--count", action="store_true", help="count instructions with callgrind")
    ap.add_argument("programs", nargs="*")
    a = ap.parse_args()
    todo = {}
    for p in a.programs:
        name, _, n = p.partition(":")
        todo.setdefault(name, []).extend([int(n)] if n else DEFAULT[name])
    todo = todo or DEFAULT
    bad = 0
    tmp = tempfile.mkdtemp(prefix="native_core_")
    for name, sizes in todo.items():
        for n in sizes:
            src = os.path.join(tmp, f"{name}_{n}.adesh")
            ref_src = os.path.join(tmp, f"{name}_{n}.rs")
            exe, ref = os.path.join(tmp, f"{name}_{n}"), os.path.join(tmp, f"{name}_{n}_ref")
            open(src, "w").write(with_n(open(os.path.join(HERE, name + ".adesh")).read(), n))
            text = open(os.path.join(HERE, name + ".rs")).read()
            text = re.sub(r"(let n(?:: \w+)? = )\d+;", rf"\g<1>{n};", text, count=1)
            open(ref_src, "w").write(text)
            subprocess.run(["rustc", "-O", "-o", ref, ref_src], check=True)
            want = run([ref])[1]
            row = [f"{name:15} n={n:<7}"]
            if a.parity:
                for label, flags in [
                    ("interp", ["--backend=interpreter"]),
                    ("njit", ["--njit"]),
                    ("adesh-njit", ["--adesh-njit"]),
                ]:
                    code, out, err = run([a.adesh, "run", *flags, "--quiet", src])
                    ok = code == 0 and out == want
                    bad += not ok
                    row.append(f"{label}={'ok' if ok else f'FAIL({code}: {(out or err)[-160:]!r})'}")
            code, out, err = run([a.adesh, "compile-aot", src, exe, "--opt", a.opt, "--no-cache"])
            if code != 0:
                bad += 1
                row.append(f"aot=COMPILE-FAIL {(err or out)[-200:]!r}")
                print("  ".join(row), flush=True)
                continue
            code, out, err = run([exe])
            ok = code == 0 and out == want
            bad += not ok
            row.append(f"aot={'ok' if ok else f'FAIL({code}: {(out or err)[-160:]!r} want {want!r})'}")
            if a.runs:
                t, r = median_ms([exe], a.runs), median_ms([ref], a.runs)
                row.append(f"adesh={t:.2f}ms rustc={r:.2f}ms x{t / r:.1f}")
            if a.count:
                row.append(f"instr={instructions(exe):,} ref={instructions(ref):,}")
            print("  ".join(row), flush=True)
    return 1 if bad else 0


if __name__ == "__main__":
    sys.exit(main())
