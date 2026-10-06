#!/usr/bin/env bash
set -euo pipefail

# Test pending migrations against a copy of the production coda.db.
#
# sqlx refuses to start if an applied migration's checksum changes, so an edited
# migration is an outage. Before any deploy that includes a new migration, run
# this script to apply it to a copy of production and verify smoke checks pass.
#
# Usage:
#   CODA_DB=/path/to/coda.db ./scripts/test-migration.sh

SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
ROOT_DIR="$(cd "${SCRIPT_DIR}/.." && pwd)"

PROD_DB="${CODA_DB:-${ROOT_DIR}/coda.db}"

if [[ ! -f "${PROD_DB}" ]]; then
    echo "error: production database not found: ${PROD_DB}" >&2
    echo "set CODA_DB or run from the project root" >&2
    exit 1
fi

TMP_DIR=$(mktemp -d)
TMP_DB="${TMP_DIR}/coda-migration-test.db"

cleanup() {
    rm -rf "${TMP_DIR}"
}
trap cleanup EXIT

echo "Copying ${PROD_DB} → ${TMP_DB} ..."
cp "${PROD_DB}" "${TMP_DB}"

echo "Applying migrations and running smoke checks ..."
CODA_DB="${TMP_DB}" cargo test --package coda-core --test migration_smoke -- --ignored --nocapture

echo "OK: migrations applied cleanly and smoke checks passed."
