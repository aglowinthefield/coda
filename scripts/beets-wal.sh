#!/usr/bin/env bash
set -euo pipefail

# Opt in to (or out of) WAL mode on a beets library.db. See ADR 0005.
#
# coda never runs this itself: library.db belongs to beets, and changing its
# journal mode is a write. You run it once, by hand.
#
# Usage:
#   scripts/beets-wal.sh status  [path/to/library.db]
#   scripts/beets-wal.sh enable  [path/to/library.db]
#   scripts/beets-wal.sh disable [path/to/library.db]
#
# The path defaults to $CODA_BEETS_DB, then ~/.config/beets/library.db.
#
# enable takes a consistent online backup (`sqlite3 .backup`, which also
# captures pages still in a WAL file), checks it, and only then switches the
# mode. It is idempotent: on a library already in WAL mode it does nothing.
#
# Run enable while no import is running. The switch needs a brief exclusive
# lock; if betanin holds one for longer than BEETS_WAL_TIMEOUT_MS (default
# 30000), the switch fails with "database is locked" and the library is left
# unchanged. disable needs every other connection closed, so stop betanin first.

usage() {
    sed -n '9,13p' "$0" | sed 's/^# \{0,1\}//' >&2
    exit 2
}

[[ $# -ge 1 ]] || usage
CMD="$1"
DB="${2:-${CODA_BEETS_DB:-${HOME}/.config/beets/library.db}}"
TIMEOUT_MS="${BEETS_WAL_TIMEOUT_MS:-30000}"

command -v sqlite3 >/dev/null || {
    echo "error: sqlite3 not found on PATH" >&2
    exit 1
}
if [[ ! -f "${DB}" ]]; then
    echo "error: beets library not found: ${DB}" >&2
    echo "pass the path as the second argument or set CODA_BEETS_DB" >&2
    exit 1
fi

# -readonly so that checking the mode can never create a database or change it.
mode() {
    sqlite3 -readonly -cmd ".timeout ${TIMEOUT_MS}" "$1" "PRAGMA journal_mode;"
}

# sqlite3 prints the resulting mode; a refused switch prints the old one or
# fails with "database is locked", so the caller compares the output.
set_mode() {
    sqlite3 -cmd ".timeout ${TIMEOUT_MS}" "${DB}" "PRAGMA journal_mode=$1;" | tail -n 1
}

current="$(mode "${DB}")"

case "${CMD}" in
status)
    echo "${DB}: journal_mode=${current}"
    ;;

enable)
    if [[ "${current}" == "wal" ]]; then
        echo "${DB} is already in WAL mode; nothing to do"
        exit 0
    fi

    backup="${DB}.pre-wal-$(date +%Y%m%d-%H%M%S)"
    echo "Backing up ${DB} -> ${backup} ..."
    sqlite3 -cmd ".timeout ${TIMEOUT_MS}" "${DB}" ".backup '${backup}'"

    # quick_check reads every page, so a truncated or torn copy fails here,
    # before the original is touched.
    check="$(sqlite3 -readonly "${backup}" "PRAGMA quick_check;")"
    if [[ "${check}" != "ok" ]]; then
        echo "error: backup failed quick_check, library left unchanged:" >&2
        echo "${check}" >&2
        exit 1
    fi
    albums="$(sqlite3 -readonly "${backup}" "SELECT count(*) FROM albums;")"
    echo "Backup ok (${albums} albums)"

    result="$(set_mode WAL 2>&1)" || true
    if [[ "${result}" != "wal" ]]; then
        echo "error: switch refused (journal_mode=${result}); is an import running?" >&2
        exit 1
    fi
    echo "${DB}: journal_mode=$(mode "${DB}")"
    echo "Backup kept at ${backup}"
    echo
    echo "From now on, copy library.db with \`sqlite3 library.db \".backup <dest>\"\`, not cp:"
    echo "recent commits can sit in library.db-wal, and cp of the main file alone misses them."
    ;;

disable)
    if [[ "${current}" != "wal" ]]; then
        echo "${DB} is not in WAL mode (journal_mode=${current}); nothing to do"
        exit 0
    fi
    result="$(set_mode DELETE 2>&1)" || true
    if [[ "${result}" != "delete" ]]; then
        echo "error: switch refused (journal_mode=${result}); stop betanin and retry" >&2
        exit 1
    fi
    echo "${DB}: journal_mode=$(mode "${DB}")"
    ;;

*)
    usage
    ;;
esac
