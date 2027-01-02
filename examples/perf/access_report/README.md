# Access report

Build an Adesh program that reads an LF-delimited access log from the current directory. Each record contains a route, an HTTP status and a latency class, separated by tabs. The six counters report successful requests, client and server errors, checkout failures, slow requests and malformed records. Empty lines are ignored. Accepted status codes are 200, 201, 403, 404, 500 and 503. A latency of `slow` counts only on accepted records. The input should fit in memory.

From the repository root, with the debug compiler and runtime built, try a small log in a temporary directory.

```sh
work=$(mktemp -d)
target/debug/adesh build examples/perf/access_report/main.adesh -O2 --no-cache -o "$work/report"
printf '/checkout\t503\tslow\n/home\t200\tfast\ninvalid\n' > "$work/access.tsv"
(cd "$work" && ./report)
```

Expected output

```text
success 1
client_errors 0
server_errors 1
checkout_failures 1
slow 1
invalid 1
```

## Benchmark on Linux

```sh
python3 examples/perf/access_report/bench.py target/debug/adesh --references > results.csv
```

The default generates 500,000 rows with a fixed seed. The script checks every run against independent totals. It reports three uncached builds per optimization level, file size, elapsed seconds and peak resident KiB from wait4. It uses temporary files. Supply multiple Adesh compiler paths to compare versions against the same runtime. Use `--runs 1 --rows 5000` for a smoke test. Omit `--references` to run without cc and rustc.

The reference programs load the same file, tokenize in place or borrow slices, and print the same totals. Adesh uses split arrays of owned strings. The reference compilers strip symbols at levels 1 through 3. Compiler flags and linked libraries differ across languages. The compiler and runtime are already built. Process startup, warm filesystem caches and the Python launcher's resident memory floor affect measurements. Peak RSS is per invocation and does not sum simultaneous workers.
