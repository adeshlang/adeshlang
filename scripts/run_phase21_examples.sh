#!/usr/bin/env bash
set -euo pipefail

# Compile and execute all 26 Phase 21 networking examples locally across
# Native AOT (`adesh build` -> ADOB -> `adeshlink`), NJIT, and Interpreter.

REPO_ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
cd "${REPO_ROOT}"

ADESH_BIN="${ADESH_BIN:-${REPO_ROOT}/target/debug/adesh}"
if [[ ! -x "${ADESH_BIN}" ]]; then
  echo "Building adesh compiler and libadesh_runtime.a..."
  cargo build -p adesh-runtime --quiet
  cargo build --bin adesh --quiet
fi

# Generate local ephemeral dev certs if not already present.
if [[ ! -f "examples/phase-21-networking/.certs/localhost.crt" ]]; then
  bash examples/phase-21-networking/generate_dev_certs.sh
fi

TMP_DIR="$(mktemp -d)"
trap 'rm -rf "${TMP_DIR}"' EXIT

PASS=0
FAIL=0

for ex_dir in examples/phase-21-networking/[0-9][0-9]-*; do
  name="$(basename "${ex_dir}")"
  src="${ex_dir}/main.adesh"
  bin="${TMP_DIR}/${name}"
  echo "=== [${name}] ==="

  interp_out="$("${ADESH_BIN}" run --interpreter --quiet "${src}")"
  njit_out="$("${ADESH_BIN}" run --njit --quiet "${src}")"
  "${ADESH_BIN}" build --quiet "${src}" -o "${bin}"
  aot_out="$("${bin}")"

  if [[ "${interp_out}" == "${njit_out}" && "${interp_out}" == "${aot_out}" ]]; then
    echo "  PASS (Interpreter == NJIT == Standalone AOT)"
    PASS=$((PASS + 1))
  else
    echo "  FAIL: backend output mismatch!"
    echo "  --- Interpreter ---"
    echo "${interp_out}"
    echo "  --- NJIT ---"
    echo "${njit_out}"
    echo "  --- AOT ---"
    echo "${aot_out}"
    FAIL=$((FAIL + 1))
  fi
done

echo ""
echo "Phase 21 Examples Summary: ${PASS} passed, ${FAIL} failed"
[[ "${FAIL}" -eq 0 ]]
