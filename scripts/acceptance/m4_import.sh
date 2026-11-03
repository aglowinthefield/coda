#!/bin/sh
# coda command importer for M4 acceptance: one line per call, then a quiet
# beets import into the throwaway library.  Exits non-zero unless the album
# is in that library afterwards, so a beets "skip" reaches coda as a refusal.
export BEETSDIR=/tmp/coda-m4/beets
B="beet -c /tmp/coda-m4/beets/config.yaml"
echo "$(date -Is) batch=$CODA_BATCH_ID wanted=$CODA_WANTED_ID release=$CODA_RELEASE_MBID path=$1" >> /tmp/coda-m4/import-calls.log
if [ -n "$CODA_RELEASE_MBID" ]; then
  $B import -q --search-id "$CODA_RELEASE_MBID" "$1"
else
  $B import -q "$1"
fi
n=$($B ls -a "mb_releasegroupid:$CODA_RG_MBID" | wc -l)
if [ "$n" -eq 0 ]; then
  echo "beets did not import $1 (release group $CODA_RG_MBID)" >&2
  exit 1
fi
$B ls -a -f '$albumartist - $album [$mb_albumid] $path' "mb_releasegroupid:$CODA_RG_MBID"
