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
# Exit 0 means beets ran without skipping, not that the album is new: a
# duplicate_action skip also exits 0. coda's owned flag is the check.
set -u
dir=${1:?usage: beets-import.sh <dir as coda-beets sees it>}
release=${CODA_RELEASE_MBID:-}

out=$(docker exec coda-beets sh -c '
  if [ -n "$1" ]; then
    printf "match:\n  strong_rec_thresh: 1.0\n" > /tmp/coda-pinned.yaml
    exec beet -c /tmp/coda-pinned.yaml import -q --search-id "$1" "$2"
  fi
  exec beet import -q "$2"
' sh "$release" "$dir" 2>&1)
status=$?
# coda keeps stdout of a success and stderr of a failure.
if [ $status -eq 0 ]; then printf '%s\n' "$out"; else printf '%s\n' "$out" >&2; fi
exit $status
