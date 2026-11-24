# ADR 0009: Each artist's newest MusicBrainz release is a table built at import

Since [ADR 0011](0011-musicbrainz-from-mb-mirror.md) the table lives in the `coda` schema on `mb-mirror` and coda-server rebuilds it daily (`mb_derive` job, `crates/coda-mb/src/derived.sql`) instead of at import.

## Context

The Library sorts by the newest release you own, from beets. Sorting by the
artist's newest release in MusicBrainz, owned or not, finds artists with
something new out (issue #85).

Computing it from release dates for the 4,939 library artists with MBIDs took
4.2 s warm and 15 s cold on mb_20261024, so it cannot run per request. beets
(SQLite) and the replica (Postgres) are separate databases, so a sort across
them cannot be a single `ORDER BY` either.

AGENTS.md says derived state lives at its source and `coda.db` holds MBIDs and
coda's own decisions only. A per-artist date copied into `coda.db` would be a
stale window of MusicBrainz data.

## Decision

1. `scripts/mb-derived.sql` builds `coda_artist_latest_release (artist_mbid
   PRIMARY KEY, release_group_mbid, released)` inside each `mb_<date>` schema.
   `import-mb.sh` runs it as the `derive` stage after `finalize`, so the table
   is refreshed by every import, disappears with `DROP SCHEMA`, and a replica
   imported before the stage existed gets it on the next run of the script.
   Building it for all 934,344 artists takes about 26 s. The build swaps the
   table in by rename, so rebuilding against the live schema locks it briefly.
2. `released` is the artist's newest release group by the group's earliest
   release date (`release_country` plus `release_unknown_country`), packed
   `YYYYMMDD` with 0 for an unknown month or day, as coda-beets packs its own
   dates. "The artist's groups" are those credited at position 0, as on the
   artist page and in discovery. Release dates more than a year after the build
   are dropped: in mb_20261024 the raw maximum was the year 3036 and 15
   artists had a newest date in 2031 or later, typos that would head a
   newest-first sort. Announced releases within the year stay in, since they
   are what the sort is for.
3. `sort=mb_latest_release` on `/api/library/artists` reads every matching
   artist from beets, fetches their dates from the table in one primary-key
   query (about 19 ms for 4,440 ids), orders in Rust and pages. Artists with
   no date sort last in either direction. The response also carries
   `mb_latest_release` on every page; if the table is missing it is left
   blank, while sorting by it returns an error.

## Consequences

- The table is a function of the dump and is rebuilt with it, so it cannot
  drift from the replica. It is not queried live: a release added to
  MusicBrainz appears after the next import, like everything else in the
  replica.
- Until `import-mb.sh` is re-run against a replica that predates this ADR,
  the new sort fails with an internal error and the column is blank. The
  script is idempotent and the `derive` stage alone takes about 30 s.
- The sort reads the whole library from beets per request (~75 ms for 5,000
  artists). Fine at this size; a library an order of magnitude bigger would
  want the dates cached in memory per replica schema.
- A new column on an existing derived table needs a new stage or marker:
  `derive.done` stops a re-run from rebuilding it. Use
  `--force-stage derive`.
