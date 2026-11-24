# ADR 0002 — A curated MusicBrainz subset, not a full mirror

- **Status:** Superseded by [ADR 0011](0011-musicbrainz-from-mb-mirror.md)
- **Date:** 2026-09-15
- **Implements:** plan Stage 1

## Context

Lidarr's hosted metadata server is a single point of failure that has broken for
weeks at a time, and self-hosting it was closed Won't Fix upstream. coda needs
MusicBrainz data locally. The options were a full `musicbrainz-docker` mirror
(~350 GB with search indexes, 16 GB RAM, Solr, replication tokens), the 2.35 GB
canonical CSV dumps, or a curated subset of the CC0 core dump.

The canonical dumps are ruled out by a hard requirement: they carry only
artist/release/recording name mappings, with **no label or series relations**.
Label and series watching is the feature this project exists to do well, so the
relational schema is not optional.

## Decision

Load **39 tables** from the CC0 `mbdump.tar.bz2` into a dedicated Postgres 17
container, via `scripts/import-mb.sh`.

Excluded: edit history, annotations, tags, cover art, and
`mbdump-derived.tar.bz2` — the last deliberately, since it is CC-BY-NC-SA and
would contaminate the licensing story for a project intended to be open-sourced.

Included beyond the obvious entities: `link`, `link_type`, `l_release_series`,
`l_release_group_series`, `l_label_series`, `l_artist_series`. The plan
originally said to skip link tables; that would have silently killed series
support, since MB models series membership as a relationship.

Not `release_group_meta`, despite it holding `first_release_date_year`
ready-made — it is derived data, shipped in `mbdump-derived.tar.bz2`, and so
falls under the same CC-BY-NC-SA exclusion. See the `first_year` note below.

## Results (release 20260912-002318, schema sequence 31)

Import: **3m57s**, **19 GB on disk** — against a 25–35 GB estimate and the
350 GB a full mirror would cost.

| table | rows | vs MB published | |
|---|---|---|---|
| track | 57,831,755 | | |
| recording | 40,162,273 | | |
| release | 5,770,260 | 5,778,183 | −0.14% |
| release_group | 4,512,576 | | |
| artist | 2,982,971 | 2,985,931 | −0.10% |
| label | 349,372 | 349,697 | −0.09% |
| series | 37,699 | | |

Deltas are negative and tiny because the dump is a 2026-09-12 snapshot against
current statistics. Well inside the ±1% acceptance bar.

### Query shapes, after the primary-key fix

| shape | before PKs | after |
|---|---|---|
| label → release groups | 413 ms | **3.65 ms** |
| series → release groups | 827 ms | **0.34 ms** |
| release group → tracks + lengths | — | **2.70 ms** |
| artist trigram (CJK) | — | **3.43 ms** |
| artist tsvector (latin) | — | **0.22 ms** |
| first_year for a label's groups | 3138 ms | **10.92 ms** |

**The primary keys are load-bearing and easy to lose.** `extract_ddl.py` emits
columns only — no constraints — because MB's real DDL pulls in functions from
`CreateFunctions.sql` that we do not load. That also drops PRIMARY KEY, leaving
every join onto an `id` column doing a sequential scan. The index stage now adds
them explicitly. Omitting them cost 100–2400x.

`pg_trgm` rather than tsvector alone is what makes CJK searchable: `to_tsvector('simple', …)`
tokenises 鈴木昭男 as a single blob. Trigram search finds it in 3.4 ms.

### `first_year`, and two wrong turns

Computing the earliest release year took three attempts, both failures worth
recording because each looked green.

**Attempt 1 — correlated subquery.** `min(date_year)` across `release_country`
and `release_unknown_country`, inline in the SELECT list. It executes once per
**pre-DISTINCT** row, scanning `release` twice each time: **5.3 s** for a
206-row result, against 8 ms for the same query without it.

**Attempt 2 — `LEFT JOIN release_group_meta`.** Fast (8.3 ms) and wrong.
`release_group_meta` is not in the CC0 core dump; `tar` said so after a 7m56s
scan, the subsequent `COPY` failed, and the table was created but left **empty**.
Joining an empty table is quick and returns NULL for every row, so:

- the timing "fix" was really the feature being deleted;
- every test still passed, because they assert **counts**, and a LEFT JOIN
  cannot change a count;
- the ad-hoc load script printed "loaded ok" and exited 0 despite the failed
  COPY, because `set -e` did not propagate through a shell function.

**Attempt 3 — a second, batched query** (`hydrate_first_years`). One aggregate
across the few hundred groups that survived filtering, using only CC0 tables.
This restored the feature, and was *still* slow at first — 3138 ms, with the
end-to-end run regressing from 16.7 s to 39.3 s.

The cause was a **third missing index**. `first_year` unions both date tables,
and while `release_country` (13.3M rows) had one, `release_unknown_country`
(475k rows) had none, so it was sequentially scanned once per release:
`loops=312` at ~9.7 ms each. Adding it took the query to **10.92 ms** and the
end-to-end run back to 16.7 s.

The general shape of the mistake: when a query touches a pair of tables that
model the same thing (here, dated and undated releases), indexing only the
larger one is worse than indexing neither, because the small one hides in the
plan.

Lessons, each cheap to repeat:
- **Re-measure after editing a query.** The `EXPLAIN ANALYZE` that passed
  acceptance was run *before* `first_year` was added, so it no longer described
  what shipped.
- **Assert on values, not just row counts.** A count-only suite cannot
  distinguish a populated column from a NULL one.
- **Read the output; do not trust exit 0** from an ad-hoc script.
- sqlx's slow-statement warning (>1 s) is what surfaced attempt 1 at all. Leave
  it on.

### External validation

Everything above is internal consistency — our Rust agreeing with our SQL
against our replica — which cannot catch a systematically wrong import. Checked
against musicbrainz.org directly (`/ws/2/release?label=…`, release-count):

| label | local | mb.org | delta |
|---|---|---|---|
| 12th Isle | 31 | 31 | 0 |
| Constellation Tatsu | 158 | 158 | 0 |
| Recital | 70 | 70 | 0 |
| Music From Memory | 139 | 139 | 0 |
| Western Vinyl | 348 | 348 | 0 |

Exact on all five, across catalogue sizes from 31 to 348.

Incidentally: **five requests at 1.3 s spacing was enough to earn an HTTP 503.**
A 5 s backoff cleared it. That is the whole argument for this ADR in miniature —
the fork's label list paged this same endpoint at 1 req/s with a 500-release cap,
and any watch-refresh design built on it is one throttle away from silently
returning partial results. Locally the same question is a 3.6 ms query with no
cap and no network.

## Risk gate: `track.length` coverage

The plan flagged this as the gate on M3's matcher design — the duration-vector
matcher is the linchpin, and small-run tape/vinyl labels often have bare
tracklists. Measured across all 32 watched labels:

- **12.9%** of tracks have no length (2,620 of 20,279)
- **88.1%** of releases are fully timed (578 of 656); 60 have no timings at all

**The matcher design stands.** The `insufficient_data` fallback covers the ~9%
of releases with nothing to match on, rather than those releases being silently
rejected.

## Refresh

Re-import into a new versioned schema, then one statement:

```sql
ALTER ROLE coda SET search_path = mb_20260912, public;
```

No query in `coda-mb` names a schema, so this is the only switch, and rollback is
the same statement with the previous name. **Monthly** before M5 cutover, then
quarterly once the backlog is caught; mbslave replication is not worth its
operational surface for a personal instance.

The `scripts/import-mb.sh` script is idempotent and resumable. Run it from cron
with `--switch` to load a new dump and flip `search_path` atomically after
verification. `--drop-old` cleans up the previous schema once the live tests
pass against the new one.

## Consequences

- No third-party metadata service, for discovery or for browse.
- Discovery is one indexed SQL query instead of paging a rate-limited web
  service. The fork's `MusicBrainzLabel` hit `musicbrainz.org/ws/2/release`
  directly at 1 req/s with a `MaxReleases` cap of 500 and filtered client-side;
  coda has no cap.
- Postgres must be up for coda to render anything. The app should degrade
  visibly rather than look like data loss.
- The dump is a snapshot, so brand-new releases are missing until the next
  import. Acceptable: the acquisition backlog is measured in weeks.
