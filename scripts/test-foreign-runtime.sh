#!/usr/bin/env bash
# Run each guest runtime's unit suite, including tests that re-exec themselves.
# Requires Rust target libraries, GNU cross compilers, jq and QEMU user mode.
set -euo pipefail
cd "$(dirname "$0")/.."

run_target() {
    local triple=$1 emulator=$2 sysroot=$3 compiler=$4
    local runner binary
    local -a link_args=()
    runner=$(command -v "$emulator")
    if [[ -n "${ADESH_CROSS_SYSROOT:-}" ]]; then
        link_args+=(-C "link-arg=--sysroot=$ADESH_CROSS_SYSROOT")
    fi
    binary=$(cargo rustc --profile test -p adesh-runtime --lib --target "$triple" \
        --message-format=json-render-diagnostics -- -C "linker=$compiler" "${link_args[@]}" |
        jq -r 'select(.target.name=="adesh_runtime" and .executable!=null) | .executable')
    test -x "$binary"
    echo "Running $triple runtime tests"
    QEMU_LD_PREFIX="$sysroot" ADESH_RUNTIME_TEST_RUNNER="$runner" \
        "$runner" -L "$sysroot" "$binary" --test-threads=1
}

run_target aarch64-unknown-linux-gnu qemu-aarch64 \
    "${ADESH_AARCH64_SYSROOT:-/usr/aarch64-linux-gnu}" \
    "${CC_aarch64_unknown_linux_gnu:-aarch64-linux-gnu-gcc}"
run_target riscv64gc-unknown-linux-gnu qemu-riscv64 \
    "${ADESH_RISCV64_SYSROOT:-/usr/riscv64-linux-gnu}" \
    "${CC_riscv64gc_unknown_linux_gnu:-riscv64-linux-gnu-gcc}"
