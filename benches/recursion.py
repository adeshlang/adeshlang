"""Compare two debug Adesh binaries. Usage: python benches/recursion.py BEFORE AFTER"""
from pathlib import Path
import statistics
import subprocess
import sys
import tempfile

FUNCTIONS = """
fn fib(n: i64): i64 {
    if n <= 1 { return n; }
    return fib(n - 1) + fib(n - 2);
}
fn dynfib(n) {
    if n <= 1 { return n; }
    return dynfib(n - 1) + dynfib(n - 2);
}
fn even(n: i64): i64 {
    if n <= 0 { return 1; }
    return odd(n - 1);
}
fn odd(n: i64): i64 {
    if n <= 0 { return 0; }
    return even(n - 1);
}
"""


def measure(binary, mode, optimized, folder):
    interp = "interpreter" in mode
    n, depth, fib = (16, 16, 987) if interp else (24, 128, 46368)
    # Amortize coarse AOT clocks without doing billions of baseline calls.
    batches = (1, 1, 100) if interp else (
        (100000, 100000, 2000000) if optimized else (50, 3, 100000)
    )
    calls = [f"fib({n})", f"dynfib({n})", f"even({depth})"]
    source = FUNCTIONS + "fn main() {\n"
    for call, count in zip(calls, batches):
        source += f"""
        {{
            let total = 0;
            let i = 0;
            let start = clock();
            while i < {count} {{
                total = total + {call};
                i = i + 1;
            }}
            let elapsed = clock() - start;
            print(total);
            print(elapsed);
        }}
"""
    path = folder / "rec.adesh"
    path.write_text(source + "}\n")
    cmd = [binary, "run", mode, "--quiet", path]
    if mode == "aot":
        exe = folder / ("bench.exe" if sys.platform == "win32" else "bench")
        subprocess.run([binary, "build", "-O0", "--debug", path, "-o", exe], check=True)
        cmd = [exe]
    samples = []
    for _ in range(5):
        result = subprocess.run(cmd, capture_output=True, text=True, timeout=90)
        if result.returncode:
            raise RuntimeError(result.stderr or result.returncode)
        values = list(map(float, result.stdout.split()))
        if values[::2] != [fib * batches[0], fib * batches[1], batches[2]]:
            raise ValueError(result.stdout)
        samples.append([t * 1e6 / k for t, k in zip(values[1::2], batches)])
    return list(map(statistics.median, zip(*samples)))


if __name__ == "__main__":
    before, after = sys.argv[1:]
    for backend in ["--backend=interpreter", "--njit", "--adesh-njit", "aot"]:
        with tempfile.TemporaryDirectory() as folder:
            old = measure(before, backend, False, Path(folder))
            new = measure(after, backend, True, Path(folder))
            for name, a, b in zip(["fib", "dynfib", "even"], old, new):
                print(backend, name, f"{a:.5f} -> {b:.5f} us ({a/b:.2f}x)", flush=True)

