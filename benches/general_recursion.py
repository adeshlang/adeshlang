"""Compare two debug Adesh binaries. Usage: python benches/recursion.py BEFORE AFTER"""
from pathlib import Path
import statistics
import subprocess
import sys
import tempfile

FUNCTIONS = """
fn weighted(n: i64): i64 {
    if n <= 2 { return n + 1; }
    return weighted(n - 1) + weighted(n - 3) + n;
}
fn mixed(n) {
    if n <= 2 { return n + 1; }
    return mixed(n - 1) + mixed(n - 3) + n;
}
fn red(n: i64): i64 {
    if n <= 0 { return 3; }
    return green(n - 1) + 2;
}
fn green(n: i64): i64 {
    if n <= 0 { return 5; }
    return blue(n - 1) + 4;
}
fn blue(n: i64): i64 {
    if n <= 0 { return 7; }
    return red(n - 1) + 6;
}
"""


def measure(binary, mode, optimized, folder):
    interp = "interpreter" in mode
    n, depth = (16, 12) if interp else (23, 96)
    seq = [1,2,3]
    for i in range(3,n+1):
        seq.append(seq[-1]+seq[-3]+i)
    batches = (1, 1, 20) if interp else (
        (100000, 100000, 2000000) if optimized else (100, 10, 100000)
    )
    calls = [f"weighted({n})", f"mixed({n})", f"red({depth})"]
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
        if values[::2] != [seq[n] * batches[0], seq[n] * batches[1], (3 + 4 * depth) * batches[2]]:
            raise ValueError(result.stdout)
        samples.append([t * 1e6 / k for t, k in zip(values[1::2], batches)])
    return list(map(statistics.median, zip(*samples)))


if __name__ == "__main__":
    before, after = sys.argv[1:]
    for backend in ["--backend=interpreter", "--njit", "--adesh-njit", "aot"]:
        with tempfile.TemporaryDirectory() as folder:
            old = measure(before, backend, False, Path(folder))
            new = measure(after, backend, True, Path(folder))
            for name, a, b in zip(["weighted", "mixed", "red"], old, new):
                print(backend, name, f"{a:.5f} -> {b:.5f} us ({a/b:.2f}x)", flush=True)

