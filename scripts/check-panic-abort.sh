#!/usr/bin/env bash
# Run programs that throw against a runtime that ends the process where a panic
# or an exception goes through one of its functions, as in release builds.
#
# A debug build cannot show such a mistake otherwise. This needs no release
# build: only `panic = "abort"` of that profile matters here.
#
# Usage: scripts/check-panic-abort.sh [integration test ...]
set -euo pipefail
cd "$(dirname "$0")/.."

tests=("$@")
if [ ${#tests[@]} -eq 0 ]; then
    tests=(native_integer_semantics_test native_ownership_test cli_exception_cfg_regression_test)
fi

out="$PWD/target/panic-abort"
CARGO_PROFILE_DEV_PANIC=abort cargo build -p adesh-runtime --target-dir "$out"

# `ADESH_RUNTIME_DIR/<triple>` comes before `target/debug`.
triple=$(rustc -vV | sed -n 's/^host: //p')
mkdir -p "$out/runtime/$triple"
cp "$out/debug/libadesh_runtime.a" "$out/runtime/$triple/"
export ADESH_RUNTIME_DIR="$out/runtime"

args=()
for test in "${tests[@]}"; do
    args+=(--test "$test")
done
cargo test --no-fail-fast "${args[@]}"
