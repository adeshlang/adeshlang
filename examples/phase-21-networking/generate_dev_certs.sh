#!/usr/bin/env bash
set -euo pipefail

# Generate ephemeral localhost self-signed TLS certificates for Phase 21 examples.
# TEST/DEVELOPMENT FIXTURE ONLY — NEVER USE IN PRODUCTION.

SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
CERT_DIR="${SCRIPT_DIR}/.certs"
mkdir -p "${CERT_DIR}"

openssl req -x509 -newkey rsa:2048 -sha256 -days 30 -nodes \
  -keyout "${CERT_DIR}/localhost.key" \
  -out "${CERT_DIR}/localhost.crt" \
  -subj "/CN=localhost" \
  -addext "subjectAltName=DNS:localhost,IP:127.0.0.1" \
  2>/dev/null

chmod 600 "${CERT_DIR}/localhost.key"
echo "Generated localhost test certificate in ${CERT_DIR}/"
