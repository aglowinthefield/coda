# ADR 0011: coda reads MusicBrainz from the mb-mirror replica

- **Status:** Accepted, implemented
- **Date:** 2026-11-24
- **Supersedes:** [ADR 0002](0002-musicbrainz-subset.md) and [ADR 0006](0006-musicbrainz-storage-on-kura.md)

## Context

coda's MusicBrainz data came from a 39-table subset of the quarterly CC0 dump, loaded by `import-mb.sh` into a `coda-mb` Postgres container on this host (ADR 0002), with its data on the kura HDD pool (ADR 0006). In November 2026 that copy was 73 days old, the "newest on MusicBrainz" sort returned 500 because its schema predated the derived table (ADR 0009), and a cold Warp label page took 177 s reading from spinning disks.

`mb-mirror` is a full musicbrainz-docker replica on the tailnet. It serves mb.halfnotes.club, applies MusicBrainz replication packets hourly, and publishes Postgres 18 on 5432 to tailnet clients only (the DigitalOcean firewall drops public traffic). Its tables come from the same musicbrainz-server DDL that `import-mb.sh` extracted, so coda's SQL runs unchanged against the `musicbrainz` schema.

## Decision

coda connects to `musicbrainz_db` on `mb-mirror` as a `coda` role. `crates/coda-mb/mirror-setup.sql` creates everything coda needs there:

- The role, with `search_path = coda, musicbrainz, public`, SELECT on `musicbrainz`, and a 5-minute statement timeout. No query names a schema, as before.
- A `coda` schema the role owns. The derived tables (ADR 0009) live there, out of replication's way. coda-server rebuilds them daily as the `mb_derive` job, which takes about 65 s.
- Four indexes for artist and label search, prefixed `coda_`, on the replicated tables.

The mirror's database is C-collated. In C, `lower()` and `ILIKE` fold ASCII only, and pg_trgm takes no trigrams from CJK. coda's search therefore folds case with `COLLATE "pg_c_utf8"` and indexes those exact expressions. The word branch uses MusicBrainz's own `mb_simple_tsvector` indexes, which also fold accents. An all-CJK query skips the trigram branch, which would otherwise seq-scan `artist` (750 ms). It still matches whole names, prefixes, and aliases.

`/api/replica` reports the mirror's last replication date and flags it stale after 2 days.

The `coda-mb` container, `import-mb.sh`, and `extract_ddl.py` are removed.

## Consequences

- Data is at most about an hour behind MusicBrainz instead of up to a quarter. Live tests that pinned counts from `mb_20261024` assert them as floors, since labels and artists gain releases.
- Every query pays the tailnet round trip, about 13 ms. Warm pages measured against the local copy (old, then new): Bach 117 → 441 ms, the watched-labels list 85 → 345 ms, `/api/wanted` 8 → 65 ms. Cold pages improve: Warp 177 s → 352 ms, an album page 2.6 s → 109 ms.
- Artist search folds non-ASCII case ("ólafur arnalds" finds Ólafur Arnalds) and, through `mb_simple`, accents ("sigur ros" finds Sigur Rós). A CJK fragment from the middle of a name no longer matches.
- coda depends on `mb-mirror` and Tailscale being up. An outage fails MusicBrainz-backed pages and jobs, each after waiting up to 10 seconds for a connection. That limit covers getting a connection, including a free one when all 8 are busy, not running a query. It does not stop coda: the server connects on first use, so it also starts during an outage. Failed jobs retry, and recurring ones keep their next scheduled run.
- A MusicBrainz schema upgrade that rebuilds `artist`, `artist_alias`, or `label` drops coda's indexes. Re-run `mirror-setup.sql` after one.
- About 30 GB on kura and the HDD reads behind it go away.
