"""String forwarding control. The argument is a variable, not a literal call operand."""
import pathlib
import statistics
import subprocess
import sys
import tempfile

SOURCE = """
fn measure(depth: i64, text) {
    if depth <= 0 { return len(text); }
    return measure(depth - 1, text);
}
fn main() {
    let text = "hello";
    let total = 0;
    let i = 0;
    let start = clock();
    while i < 10000 {
        total = total + measure(64, text);
        i = i + 1;
    }
    let elapsed = clock() - start;
    print(total);
    print(elapsed);
}
"""

def run(folder, mode, binaries):
    src = folder / "strings.adesh"
    src.write_text(SOURCE)
    cmds = []
    for i, binary in enumerate(binaries):
        if mode == "aot":
            exe = folder / f"app{i}.exe"
            subprocess.run([binary, "build", "-O0", "--debug", src, "-o", exe], check=True)
            cmds.append([exe])
        else:
            cmds.append([binary, "run", mode, "--quiet", src])
    samples = [[], []]
    for r in range(5):
        for i in ([0, 1] if r % 2 == 0 else [1, 0]):
            result = subprocess.run(cmds[i], text=True, capture_output=True, check=True, timeout=90)
            count, elapsed = map(float, result.stdout.split())
            if count != 50000:
                raise ValueError(result.stdout)
            samples[i].append(elapsed * 100)
    a, b = map(statistics.median, samples)
    print(mode, a, b, a/b, flush=True)

if __name__ == "__main__":
    for mode in ["--backend=interpreter", "--njit", "--adesh-njit", "aot"]:
        with tempfile.TemporaryDirectory() as d:
            run(pathlib.Path(d), mode, sys.argv[1:])
