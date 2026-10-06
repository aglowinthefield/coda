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

echo "Snapshotting ${PROD_DB} → ${TMP_DB} ..."
sqlite3 "${PROD_DB}" ".backup '${TMP_DB}'"

# Verify the snapshot is complete (WAL pages included)
PROD_MIGRATIONS=$(sqlite3 "${PROD_DB}" "SELECT count(*) FROM _sqlx_migrations;")
TMP_MIGRATIONS=$(sqlite3 "${TMP_DB}" "SELECT count(*) FROM _sqlx_migrations;")
if [[ "${PROD_MIGRATIONS}" != "${TMP_MIGRATIONS}" ]]; then
    echo "error: snapshot incomplete (WAL not captured). prod=${PROD_MIGRATIONS} copy=${TMP_MIGRATIONS}" >&2
    exit 1
fi

echo "Applying migrations and running smoke checks ..."
CODA_DB="${TMP_DB}" cargo test --package coda-core --test migration_smoke -- --ignored --nocapture

echo "OK: migrations applied cleanly and smoke checks passed."
