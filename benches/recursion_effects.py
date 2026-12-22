"""Compare two debug Adesh binaries. Usage: python benches/recursion_effects.py BEFORE AFTER [BASELINE_AOT_EXE]"""
from pathlib import Path
import statistics
import subprocess
import sys
import tempfile

FUNCTIONS = """
class Counter {
    value: i64;
    constructor() { this.value = 0; }
}
fn walk(n: i64, c: Counter): i64 {
    if n <= 0 { return c.value; }
    c.value = c.value + n;
    return walk(n - 1, c);
}
fn hop(n, acc) {
    if n <= 0 { return acc; }
    if n % 3 == 0 { return hop(n - 2, acc + n); }
    return hop(n - 1, acc + 1);
}
fn carry(n: i64, item) { if n <= 0 { return len(item); } return carry(n - 1, item); }
let counter: i64 = 0;
fn side(n: i64): i64 {
 if n <= 0 { return counter; }
 counter = counter + 1;
 return side(n - 1) + counter;
}
"""


def prepare(binary, mode, folder, saved_aot=None):
    interp = "interpreter" in mode
    n = 10 if interp else 64
    counts = [50]*4 if interp else [50 if mode == "--njit" else 200, 2000, 20000, 50000]
    hops, k = 0, n
    while k > 0:
        hops += k if k % 3 == 0 else 1
        k -= 2 if k % 3 == 0 else 1
    calls = [f"walk({n}, c)", f"hop({n}, 0)", f'carry({n}, "hello")', f"side({n})"]
    source = FUNCTIONS + "fn main() { let c = new Counter();\n"
    for call, count in zip(calls, counts):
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
    path.write_text(source + "print(c.value); print(counter); }\n")
    cmd = [binary, "run", mode, "--quiet", path]
    if mode == "aot" and saved_aot:
        cmd = [saved_aot]
    elif mode == "aot":
        exe = folder / ("bench.exe" if sys.platform == "win32" else "bench")
        subprocess.run([binary, "build", "-O0", "--debug", path, "-o", exe], check=True)
        cmd = [exe]
    def sample():
        result = subprocess.run(cmd, capture_output=True, text=True, timeout=90)
        if result.returncode:
            raise RuntimeError(result.stderr or result.returncode)
        values = list(map(float, result.stdout.split()))
        step = n * (n + 1) // 2
        obj, irregular, string, effects = counts
        expected = [step * obj * (obj + 1) // 2, hops * irregular, 5 * string,
                    n * (n+1) * effects * (effects+1) // 2]
        if values[:-2:2] != expected or values[-2:] != [step*obj, n*effects]:
            raise ValueError(result.stdout)
        return [t * 1e6 / k for t,k in zip(values[1:-2:2], counts)]
    return sample


if __name__ == "__main__":
    before, after, *saved = sys.argv[1:]
    for backend in ["--backend=interpreter", "--njit", "--adesh-njit", "aot"]:
        with tempfile.TemporaryDirectory() as folder:
            runners = []
            for i, binary in enumerate([before, after]):
                directory = Path(folder) / str(i)
                directory.mkdir()
                runners.append(prepare(binary, backend, directory, saved[0] if saved and i == 0 else None))
            samples = [[], []]
            for trial in range(5):
                for i in ([0, 1] if trial % 2 == 0 else [1, 0]):
                    samples[i].append(runners[i]())
            old, new = [list(map(statistics.median, zip(*rows))) for rows in samples]
            for name, a, b in zip(["object", "irregular", "string", "effects"], old, new):
                if b == 0:
                    print(backend, name, f"{a:.5f} us -> below clock resolution", flush=True)
                else:
                    print(backend, name, f"{a:.5f} -> {b:.5f} us ({a/b:.2f}x)", flush=True)


