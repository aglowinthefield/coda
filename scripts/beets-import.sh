#!/bin/sh
# coda's `command` importer (ADR 0007): import one grab with the beets in the
# coda-beets container (mochi's mochis/docker-compose.yml), into the main library.
#
# With CODA_RELEASE_MBID set, beets is told the release and accepts it at any
# distance. coda has already matched the track count and every track length
# against that release before downloading; what beets adds on top is tag-text
# distance, which skipped untagged rips of the right release (Bird Cage: 37.7%
# with all 11 lengths exact). Without it, beets' own threshold applies.
#
# CODA_DUPLICATE_ACTION is a person's answer on the Imports page when beets
# skipped this folder because the library holds an album of the same artist
# and title (ADR 0012): remove replaces that album, deleting its files; keep
# imports beside it. Empty leaves beets' own duplicate_action (skip here).
#
# Exit 0 means beets ran without skipping, not that the album is new: a
# duplicate_action skip also exits 0. coda's owned flag is the check.
set -u
dir=${1:?usage: beets-import.sh <dir as coda-beets sees it>}
release=${CODA_RELEASE_MBID:-}
duplicate=${CODA_DUPLICATE_ACTION:-}
case $duplicate in
  '' | keep | remove) ;;
  *) echo "CODA_DUPLICATE_ACTION must be keep or remove, not $duplicate" >&2; exit 2 ;;
esac

out=$(docker exec coda-beets sh -c '
  # Per-run overrides; mktemp so two imports never share one.
  # A failed write must stop the import, not run it without the override.
  cfg=$(mktemp) || exit 1
  trap "rm -f $cfg" EXIT
  if [ -n "$1" ]; then
    printf "match:\n  strong_rec_thresh: 1.0\n" >> "$cfg" || exit 1
  fi
  if [ -n "$3" ]; then
    printf "import:\n  duplicate_action: %s\n" "$3" >> "$cfg" || exit 1
  fi
  if [ -n "$1" ]; then
    beet -c "$cfg" import -q --search-id "$1" "$2"
  else
    beet -c "$cfg" import -q "$2"
  fi
' sh "$release" "$dir" "$duplicate" 2>&1)
status=$?
# coda keeps stdout of a success and stderr of a failure.
if [ $status -eq 0 ]; then printf '%s\n' "$out"; else printf '%s\n' "$out" >&2; fi
exit $status
