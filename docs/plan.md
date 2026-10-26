# coda — a self-hosted music acquisition manager

## Context

Lidarr is the wrong shape for how this box actually works. It is used **purely as a wishlist**:
beets/betanin does all importing, Navidrome does playback, and the Lidarr install is a heavily
patched soft fork (`ghcr.io/aglowinthefield/lidarr:mochi`, schema 81 vs upstream's 80) whose
main value is a fork-only `MusicBrainzLabel` import list — 32 of them.

Three concrete failures motivate a replacement:

1. **The 243 GiB duplicate-download bug.** soularr re-derives intent from Lidarr's "missing"
   list every 30 min; Lidarr only rescans `/music` daily. A 1440× schedule mismatch meant the
   same album was re-requested dozens of times. Mitigated by slowing soularr to 1800s, not fixed.
2. **5,132 unmapped files**, stranded by Lidarr's fixed 80% match threshold when `.N` duplicate
   copies dragged folders below it. Rejections are invisible and unappealable.
3. **Metadata is hostage.** `api.lidarr.audio` broke for weeks in 2025; self-hosting it was
   closed **Won't Fix** (Lidarr#5546, #5558). Readarr already died this way.

Upstream is ~300k LOC of inherited Sonarr scaffolding (`NzbDrone.*` namespaces, 2011 vintage)
with 97 commits in the trailing year. Forking further is a losing position.

**Outcome:** a small Rust service that owns discovery → wanted list → Soulseek acquisition, hands
finished folders to the configured importer (betanin exactly as `soulport.py` does today, wrtag, or a
command), and reads ownership straight from
beets. Metadata comes from a local MusicBrainz subset. No hosted metadata dependency, no silent
rejections, no second source of truth about what we own.

## Decisions (locked)

| | |
|---|---|
| Backend | Rust — axum 0.8.9, sqlx 0.9.0 + SQLite, single binary, embedded SPA |
| Metadata | Curated MusicBrainz subset in local Postgres 17, from the CC0 `mbdump.tar.bz2` |
| Source | Soulseek via slskd HTTP only. Torznab/usenet deferred behind a `Source` trait |
| Boundary | **Wishlist + discovery + acquisition only.** coda never reads, tags, or moves an audio file |
| Ownership truth | beets `library.db`, read-only, queried at decision time |
| Migration | Rebuild from library + MB. No lidarr.db importer, no Lidarr API shim |
| Audience | Personal first, open-source later. Single-user auth |

**Non-goal, stated in the README so it survives contact with frustration:** coda does not import,
tag, rename, or move files. betanin/beets owns the library tree. The first time betanin mis-imports
something coda grabbed perfectly, that is still not coda's job.

## Environment (verified 2026-09-15)

- slskd **0.26.0.0**, connected + logged in. `POST /transfers/downloads/batches` exists (400 on
  empty body, not 404). `GET /api/v0/events` returns a persisted log — confirmed 10×
  `DownloadDirectoryComplete` in the last 100 events.
- beets `library.db`: 20,516 albums, **99 (0.5%) lack `mb_albumid`**. `journal_mode=delete`.
  Ownership query measured at **6ms** full-scan, no index needed.
- Library `/media/sakura`: 6,463 artists / 20,447 album dirs / 4.28 TiB. Heavy CJK and one dir named `=`.
- nvme: **429 GB free** on ext4. `postgres:17` already in use (paperless) — same image, new container.
- ZFS `kura` has a 98.9%-full mirror vdev on external Thunderbolt with ~3k correctable PCIe
  errors/day. The original decision put all databases on NVMe. As of 2026-10-14,
  the reproducible MB mirror and import files live on kura to free NVMe space;
  `coda.db` stays on NVMe. See ADR 0006.
- `requestrr` (:4545) **is** wired to Lidarr — this integration dies at cutover. Deferred; see Open questions.

## Three corrections to the original premise

Found during design; each changes the architecture.

1. **slskd is NOT one-search-at-a-time.** `SearchesController` holds its `SemaphoreSlim(1,1)` only
   until `Post` returns, and `SearchService.StartAsync` spawns the search into `Task.Run` and returns
   immediately. The permit is held for *milliseconds*. 429 is a collision to retry with jitter, not a
   lane to schedule around. **The search governor exists to avoid a Soulseek server ban, not to work
   around slskd.** (Download enqueue is `SemaphoreSlim(2,2)`, also not a real constraint.)
2. **`ExternalId` is accepted and silently dropped.** It is on the request DTOs but
   `EnqueueBatchAsync` copies only `Destination`. Use the **client-minted batch `Id`** instead — a
   duplicate returns **409 Conflict**, which is a free idempotency token.
3. **The persisted event log obsoletes soulport's polling.** `GET /api/v0/events?offset&limit`
   survives restart. `DownloadDirectoryComplete.data.localDirectoryName` is exactly what betanin
   needs, with correct UTF-8 (verified on "Pepo Galán"). Hand-off becomes *consume an ordered log
   with a durable cursor*, replacing poll-and-diff-a-`state.json`.

---

## Stage 0 — the yoink gate (1 day, hard stop)

[FlyinPancake/yoink](https://github.com/FlyinPancake/yoink) is the same premise in the same stack.
Evaluate before writing code. Static review already shows heavy conflict:

| Our decision | yoink | |
|---|---|---|
| sqlx + SQLite | `sea-orm 2.0.0-rc.42` | conflict |
| Local MB Postgres | `musicbrainz_rs` → public WS @ 1 req/s | **fundamental** |
| beets is ownership truth | own `artists`/`albums`/`tracks` mirror | **fundamental** |
| Never touch files | `probe_audio_duration()` on downloads | conflict |
| Batch enqueue | the `[Obsolete]` per-file route | conflict |
| Pure SPA | TanStack **Start** (SSR) | conflict |

Its `rank_album_bundles` **hard-filters** on exact track count and on the parent dir containing the
artist/album substring, returning `None` with no reason recorded — precisely the silent-rejection
failure we are trying to eliminate. Health: 164/179 commits from one author, last feature commit
2026-07-15, open issue #79 "slskd integration fails with 404 during authentication".

**Adopt only if all six hold:** builds clean on rustc 1.98.1 · completes one real search→grab
against our slskd · sea-orm→sqlx < 2 days · library mirror removable · `musicbrainz_rs`→local PG
< 2 days · Tidal provider deletes cleanly.

Expect **4 and 5 to fail** — the library mirror and MB-web-service coupling are its spine, and both
are things we delete.

**On no-go, salvage explicitly:** `providers/soulseek/slskd_types.rs` (serde DTOs, saves half a day,
Apache-2.0 — attribute it); its `Cargo.toml` as a validated dependency set; its `WRONG_VERSION_TOKENS`
/ `TITLE_NOISE_TOKENS` lists. Its `slskd-oapi.json` is a 3.5 KB stub with `paths: {}` — useless,
generate our own via `SLSKD_SWAGGER=true`.

Record the outcome in `docs/adr/0001-yoink.md` so it is not re-litigated.

---

## Stage 1 — the MusicBrainz subset

**39 tables**, all in `@CORE_TABLE_LIST` (CC0):

- *Entities*: `artist`, `artist_credit`, `artist_credit_name`, `artist_alias`, `artist_alias_type`,
  `artist_type`, `label`, `label_type`, `release`, `release_group`, `release_label`,
  `release_country`, `release_unknown_country`, `release_status`, `release_packaging`,
  `release_group_primary_type`, `release_group_secondary_type`,
  `release_group_secondary_type_join`, `medium`, `medium_format`, `track`, `recording`
- *Series* — **the original brief said to skip link tables; that would silently kill series support**:
  `series`, `series_type`, `series_ordering_type`, `l_release_series`, `l_release_group_series`,
  `l_label_series`, `l_artist_series`, `link`, `link_type`, `link_attribute_text_value`,
  `link_text_attribute_type`
- *Lookups*: `area`, `country_area`, `iso_3166_1`, `script`, `language`, `gender`

**Do not fetch `mbdump-derived.tar.bz2`** — unnecessary, and CC-BY-NC-SA would contaminate the
licensing story for a project intended to be open-sourced.

### `scripts/import-mb.sh` — one command, idempotent, resumable

```
1. fetch .../fullexport/LATEST, then mbdump.tar.bz2 + .md5   (~7 GB)
2. tar -xjf --wildcards  (only our 39) + SCHEMA_SEQUENCE + TIMESTAMP
3. read SCHEMA_SEQUENCE → pin the matching musicbrainz-server git tag
4. from that tag: CreateTypes.sql whole + the CREATE TABLE blocks for our 39
5. CREATE SCHEMA mb_<TIMESTAMP>; run DDL
6. per table: psql -c "\copy <t> FROM 'mbdump/<t>'"     # TSV, \N nulls, NO header
7. PKs, only-traversed FKs, and only the indexes below
8. tsvector + trigram; ANALYZE; flip pointer
```

Two gotchas: dump files carry **no header and no column names** — column order is the declaration
order in `CreateTables.sql` *for that schema sequence*, so step 3→4 pinning is load-bearing. And
**never run `CreateIndexes.sql` wholesale** — hundreds of indexes for queries we never issue, and
the single largest chunk of import wall-time.

**Size ~25–35 GB** (track heap ~7 GB, recording ~5 GB, release/RG/medium/artist ~4 GB, links/lookups
<1 GB, indexes+GIN ~8–12 GB). Postgres tuned `shared_buffers=8GB`, `work_mem=256MB`,
`maintenance_work_mem=4GB` during build, lowered after.

**Refresh = re-import into a new versioned schema, then flip:**
`ALTER ROLE coda SET search_path = mb_20260915, public;` — the app never names a schema; rollback is
one `ALTER ROLE`; old schema dropped when confident. Quarterly, ~2–4 h unattended. mbslave
incremental replication is not worth its operational surface here.

### Indexes, by query shape

```sql
-- label → releases                     -- series → release groups
CREATE INDEX ON release_label (label);  CREATE INDEX ON l_release_group_series (entity1);
CREATE INDEX ON release (release_group);CREATE INDEX ON l_release_series (entity1);
-- release group → tracks (+ lengths)   -- artist watches
CREATE INDEX ON medium (release);       CREATE INDEX ON artist_credit_name (artist);
CREATE INDEX ON track (medium);         CREATE INDEX ON release_group (artist_credit);
CREATE INDEX ON release_country (release);   CREATE INDEX ON artist_alias (artist);
CREATE INDEX ON release_group_secondary_type_join (release_group);
CREATE UNIQUE INDEX ON label (gid); -- same for artist, release_group, series

-- search: 'simple' only, never 'english' — stemming harms a multilingual catalogue
ALTER TABLE artist        ADD COLUMN ts tsvector GENERATED ALWAYS AS
  (to_tsvector('simple', name || ' ' || sort_name)) STORED;
ALTER TABLE release_group ADD COLUMN ts tsvector GENERATED ALWAYS AS
  (to_tsvector('simple', name)) STORED;
CREATE INDEX ON artist USING gin (ts);  CREATE INDEX ON release_group USING gin (ts);
CREATE EXTENSION pg_trgm;   -- what actually makes 深草彰 findable; tsvector tokenises CJK as one blob
CREATE INDEX ON artist USING gin (name gin_trgm_ops);
CREATE INDEX ON release_group USING gin (name gin_trgm_ops);
```

---

## Stage 2 — domain model (`coda.db`, SQLite, on nvme)

**Governing rule: if it can be derived from MB Postgres, beets, or slskd, it is not a column.**
The 243 GiB bug was duplicated state drifting out of sync.

```sql
watch     (id, kind CHECK(label|series|artist|release_group), mbid, enabled,
           filters JSON, created_at, UNIQUE(kind,mbid))

wanted    (id, rg_mbid UNIQUE, source_watch_id, state, priority, added_at,
           state_changed_at, last_searched_at, search_attempts)
          -- state: wanted|searching|candidates|grabbing|handed_off|owned|unavailable|paused
          -- NO artist/title/year columns. NO `owned` column. That absence is the fix.

attempt   (id, wanted_id, started_at, finished_at, queries JSON,
           slskd_search_ids JSON, response_count, file_count,
           outcome)  -- grabbed|no_results|all_rejected|error

candidate (id, attempt_id, username, remote_folder, files JSON, score,
           score_breakdown JSON, reasons JSON, matched_release_mbid,
           verdict)  -- auto_grab|below_floor|rejected|superseded|manual_grab
          -- reasons populated for ACCEPTED candidates too: the UI must always
          -- answer "why this one"

grab      (id, wanted_id, candidate_id, batch_id UNIQUE, destination UNIQUE,
           state, enqueued_at, bytes_transferred, bytes_total, last_progress_at)

handoff   (id, grab_id, local_dir UNIQUE, importer, outcome, detail, external_id, at, finished_at)
          -- the UNIQUE on local_dir IS the idempotency lock

cursor    (name PK, value)       -- slskd event offset
job       (id, kind, payload, status, run_after, attempts, locked_at, last_error)
setting   (key PK, value)        session (token PK, created_at, expires_at)
```

**Deliberately not stored:** artist/album/title/year/track lengths (→ MB PG, every render) ·
owned/have/missing (→ beets, every decision) · transfer progress & queue position (→ slskd poller) ·
on-disk file lists (→ slskd event payload) · per-artist album trees (→ MB + `watch`).

**Cross-database hydration.** SQLite cannot join Postgres. Every list view is two hops: page IDs out
of SQLite, then one PG query `WHERE release_group.gid = ANY($1::uuid[])`. Build **one `MbHydrator`
service on day one** and make it the only path from API layer to metadata — ad-hoc access grows N+1
queries across a dozen handlers.

---

## Stage 3 — the ownership query

```sql
SELECT 1 FROM albums WHERE mb_releasegroupid = ?1 LIMIT 1;              -- 6ms, measured
SELECT 1 FROM albums WHERE mb_albumid IN (<releases of RG>) LIMIT 1;    -- beets mb_albumid = MB *release*
-- fallback: load the 99 MBID-less rows once, compare norm_key() in Rust
```

**`norm_key` is for comparison only** — its output never touches a path, filename, search query, or
the UI: `NFKC → casefold → strip combining marks (Mn) → collapse whitespace → drop leading "the "`.
**Never use `deunicode` or any ASCII-folding transliterator** — that turns 深草彰 into "Shen Cao
Zhang" and `=` into nothing. (yoink depends on `deunicode`; another reason its matcher won't serve.)

**Called at three points, no cache, no TTL** — a cache is a stale window and a stale window is the bug:
1. discovery, before creating a `wanted` row; 2. immediately before issuing a search;
3. immediately before `POST .../batches` — re-checked, since a search takes 15–30s and betanin may
have imported meanwhile.

**Concurrency:** `library.db` is `journal_mode=delete` and betanin-slsk writes it with 12 parallel
jobs. Open `mode=ro`, `busy_timeout=3000`, never hold a transaction across an await, retry
`SQLITE_BUSY` twice. WAL mode removes the blocking; the user opts in with
`scripts/beets-wal.sh` (ADR 0005).

### Be honest about what this buys

Measured: release-group matching caught **32/1790**, normalised strings **71/1790** — about **4%**,
because the wanted list genuinely does not overlap the library.

> The ownership query is **not** what fixes the 243 GiB bug.

What fixes it is that **coda owns both halves of the loop**. soularr re-derived intent every 30 min
from an external list that updated daily, with no memory of having already downloaded something.
coda writes a `grab` row with a unique `batch_id` the instant it enqueues, and `wanted` moves
`grabbing → handed_off`. The same album cannot be requested twice because the request is *recorded*,
not *re-derived*. The schedule mismatch is eliminated by deleting the second schedule.

The ownership query's real jobs are narrower: keep discovery from flooding the list with 20k owned
albums, catch out-of-band acquisitions, close out `wanted` rows after betanin finishes. At 6ms it is
cheap insurance — it just cannot carry architectural weight.

---

## Stage 4 — search, match, grab

### Governor (ban avoidance, not concurrency)

`governor::RateLimiter` at **1 search / 20s sustained, burst 3** (tunable, start conservative), plus:
two priority classes so interactive search preempts background sweeps (reserve ~1 in 3 tokens);
429 → retry with 50–500ms jitter, 3 attempts; a **global kill switch** in `setting`; searches/hour
counted in `attempt` and shown on the dashboard.

### Query escalation — 1–4 searches, escalate only on empty

1. `{artist} {album}`
2. `{artist} {album-brackets-stripped}`
3. `{album}` alone — **skip if single word** (counted with brackets stripped)
4. `{romanised artist alias} {album-brackets-stripped}` — from local `artist_alias`

A title that is empty once brackets are stripped (`[Untitled]`) gets no ladder: every step would
be the artist alone.

**Step 4 is where the local replica pays for itself, and it is not an edge case.** For 深草彰 /
鈴木昭男 / 王菲, step 1 will mostly return nothing — peer filenames are overwhelmingly Latin.
`artist_alias` carries locale-tagged romanisations (`Akio Suzuki`, `Faye Wong`) at zero rate-limit
cost. **Measure whether to promote it to step 1–2** on a CJK sample before fixing the ladder.

```json
{"id":"<we mint>","searchText":"...","searchTimeout":20000,"filterResponses":true,
 "minimumResponseFileCount":<min track count across the RG's releases>,
 "minimumPeerUploadSpeed":30000,"maximumPeerQueueLength":500,
 "responseLimit":250,"fileLimit":10000}
```

Driving `minimumResponseFileCount` from MB's real per-release track counts is the cheapest quality
win available — the *server* discards single-track noise before it reaches us. Then poll
`GET /searches/{id}` until `Completed`, fetch `/responses` once. Late responses are lost; accept it.

### Folder grouping

Group by `(username, parent_of(filename))` splitting on **`\` only** — Soulseek paths are
Windows-style (`@@klokp\Artists\P\Pepo Galán\...`); splitting on `/` silently mis-groups.
One `(user, folder)` = one candidate = one release.

For the **top ~5 candidates only**, call `POST /api/v0/users/{u}/directory` to get the folder's true
contents — search results are routinely a subset, and enqueueing the subset is how you get
11-of-14-track albums. This is a peer message, not a server search: outside the governor, but be polite.

### Score card — a breakdown, never a boolean

1. **Duration vector (dominant).** Per MB release in the group, match candidate file durations
   against `track.length` at ±5s with an optimal assignment (most matches, then least total |Δ|;
   greedy best-first strands tracks of similar length); score = matched/comparable, where tracks
   or files without a length are no data, times a count factor for surplus or missing files; a
   miss against the other releases never rejects while one is skipped for missing lengths; keep
   the best-fitting release in `matched_release_mbid`. Three refinements over the Lidarr plugin: if `track.length` is
   NULL for >30% of a release mark the component **`insufficient_data`** and fall back — do not
   reject (we have MB locally and can distinguish "no data" from "mismatch"); same when peers report
   no `Length`; and score the *distribution* of deltas — 17 tracks within 1s is stronger than 17
   within 4.9s.
2. **Track count** — reject only outside `[min,max]` across the RG's releases. **Not exact match:**
   measured over 13,592 folders, exact-count refuses **27%** of good content. This is the direct fix
   for the 5,132 stranded files.
3. **Format/quality** — flac > mp3 V0 > 320 > lower, plus BitDepth/SampleRate when present.
   Preference, **never a hard filter** — a lone mp3 rip of a Cosmic Winnetou cassette is worth having.
4. **Peer health** — `HasFreeUploadSlot` (+), `QueueLength` (−), `UploadSpeed` (+). Ranking only.
5. **Negative tokens** — `live`/`remix`/`karaoke`/`instrumental`/`radio` in the folder name but not
   the RG title → penalty. (Not `cover`: in folder names it means artwork, "[FLAC+Covers]".)
6. **Title/artist plausibility** — Jaro-Winkler ~0.87 floor. Weak signal; matters only when durations
   are unavailable.

**Rejections are structural, not cosmetic.** The *only* hard filters are: zero audio files in folder,
and peer offline at enqueue. Everything else records `verdict` + `reasons` and stays in the table.
One tunable `auto_grab_floor`: above → auto-grab, below → `below_floor`, sitting in the UI as a
one-click manual grab. **Nothing vanishes.** The album detail page showing every candidate with
reason chips and per-track duration deltas is the debugging tool for the next year — **build it
early, not last.**

### Enqueue

```json
POST /api/v0/transfers/downloads/batches
{"id":"<our uuid>","searchId":"<slskd search uuid>","username":"...",
 "files":[{"filename":"...","size":123}],
 "options":{"destination":"coda/<wanted_id>-<short-uuid>"}}
```

| 201 | all enqueued → `grab.state=enqueued` | **207** | **partial — inspect `failures[]`**, keep-partial or cancel |
|---|---|---|---|
| 200 | all failed → next candidate | **409** | **already did this — reconcile, never retry** |

`options.destination` does triple duty: unambiguous hand-off dir; the filter that distinguishes
coda's events from soularr's; and physical separation during parallel running. slskd sanitises it
(`FileSafety.SanitizePath`, rejects absolute/traversal) so keep it one relative segment.

---

## Stage 5 — monitor + hand-off (replaces `soulport.py`)

**Loop A — progress poller**, `GET /transfers/downloads` every 15s → `bytes_transferred`,
`bytes_total`, `state`, `last_progress_at`; feeds SSE. For UI and the watchdog — **not** completion.

**Loop B — event consumer**, `GET /events?offset=0&limit=100` every 15s, cursor persisted.
Events are **newest-first**, so offset-paging a growing log races: track `(timestamp, id)` and dedupe
by event `id`. The `data` field is a **JSON string — parse twice**. Filter
`DownloadDirectoryComplete` where `localDirectoryName` starts with our `destination`; everything else
is soularr's. **This is what lets both systems run side by side without double hand-off.**

**Hand-off goes to the configured importer (betanin, wrtag, or a command; ADR 0007).** The
betanin importer preserves soulport's exact contract:
`POST {betanin}/api/torrents/`, `X-API-Key`, form `path=<parent dir, betanin-side>` + `name=<album dir>`.

Idempotency: `INSERT INTO handoff (local_dir, …)` **first** — the UNIQUE constraint is the lock; on
conflict, stop. Then call the importer, then record its outcome. A crash between insert and call
leaves `outcome IS NULL` for a reconciler to retry. Strictly better than soulport's read-modify-write
`state.json`, which loses entries on concurrent writes and unclean shutdown.

**Unicode:** take `localDirectoryName` **verbatim**. Never reconstruct from `remoteDirectoryName`,
never normalise, never round-trip through `norm_key`. macOS peers send NFD, Linux peers NFC, both
correct on disk. Verified end-to-end on "Pepo Galán".

**Stall detection — bytes, not wall clock:**
```
stalled IF bytes_transferred unchanged 30 min
        AND NOT (all transfers Queued AND min(PlaceInQueue) decreasing)
```
slskd has its own retry (`Transfer.Attempts`/`NextAttemptAt`) — let it try before intervening. A
legitimately queued download behind a slow uploader sits for hours at zero bytes; that is *waiting*,
not *stalled*. soularr's flat 1800s wall-clock timeout is exactly the rule that kills healthy transfers.

**Re-source on stall:** `DELETE /transfers/downloads/{user}/{id}` per transfer → mark candidate
`superseded` with reason → next candidate from the stored ranked list. **No new search if the
candidate list is <24h old** — the second big reason to persist candidates, and a large saving on
the search budget.

**⚠ Multi-disc hazard — most likely correctness bug in the design.** `DownloadDirectoryComplete`
fires **per directory**, so a `CD1/`+`CD2/` album emits two events and naive consumption hands the importer
two half-albums, which it will import as two broken albums into the real library. Treat the event as a
*trigger to check the batch*, not the hand-off decision: hold until every transfer in `grab.batch_id`
is terminal (`GET /transfers/downloads/batches/{id}`), then hand off the **common parent**.

---

## Stage 6 — discovery

Each watch is a scheduled job (daily is plenty — with no duplicated ownership state, sweep frequency
is a harmless knob) that upserts `wanted` rows.

```sql
-- LABEL (replaces MusicBrainzLabel import lists for all 32)
SELECT DISTINCT rg.gid FROM label l
JOIN release_label rl ON rl.label = l.id
JOIN release r ON r.id = rl.release
JOIN release_group rg ON rg.id = r.release_group
WHERE l.gid = $1 AND (rg.type IS NULL OR rg.type = ANY($2))
  AND NOT EXISTS (SELECT 1 FROM release_group_secondary_type_join j
                  WHERE j.release_group = rg.id AND j.secondary_type = ANY($3));

-- SERIES (needs the link tables) — union of l_release_group_series and l_release_series
-- ARTIST  — artist → artist_credit_name → release_group, with acn.position = 0
--           to exclude featured credits
```

Then in Rust: per `gid`, ownership-check, skip if owned, `INSERT … ON CONFLICT DO NOTHING`. Record
counts so the UI shows *"12th Isle: 47 releases, 31 owned, 16 wanted"*. **That is the whole
import-list mechanism** — three queries and an upsert. Adding a 33rd label is inserting one row.

---

## Milestones

**M1 — MB replica + a CLI, no web app (3–4 days).** ETL, schema, indexes, and `coda-query`.
First useful slice: `coda-query label --mbid <constellation-tatsu> --not-owned` — answers a question
currently unanswerable, needs no UI/slskd/downloads, and validates the two hardest pieces (ETL, beets
read) before any app code exists. **Run it for all 32 labels on day one**; the output is both the
acceptance test and the seed of the wanted list.

**M2 — skeleton + watches + wanted list (~1 week).** axum, sqlx (note: `query*` now take
`impl SqlSafeStr`; runtime SQL needs `AssertSqlSafe`), migrations, hand-rolled job loop
(`tokio::time::interval` + `Notify` over the `job` table — **not apalis**, whose SQLite backend is
RC-only), SSE via `axum::response::sse` + `broadcast`, argon2 single-user auth, utoipa →
openapi-typescript, React 19 + Vite + TanStack Query/Router + Tailwind, rust-embed. **No downloading.**
Already replaces the import-list half of Lidarr.

**M3 — search + match, DRY RUN ONLY (~1.5 weeks).** Governor, escalation, grouping, directory
enumeration, score card, candidate UI with full reasons. A "would grab" verdict is computed and
displayed; **`POST .../batches` is not wired up.** Most important staging decision in the plan —
iterate the matcher against live Soulseek data with zero download risk and zero soularr interaction.

**M4 — enqueue + monitor + hand-off (~1 week).** Batch enqueue, poller, event consumer, stall
watchdog, re-sourcing, hand-off to the configured importer. Start with `auto_grab_floor` impossibly high — **manual
grabs only** — then lower as confidence grows.

**M5 — parallel run, then cutover (2 weeks).** coda writes `destination=coda/…`; soularr keeps its
path. Compare grabs. Then stop soularr → stop soulport → coda alone for a week → stop Lidarr.

**Deferred:** torznab/usenet (keep the `Source` trait honest, implement only Soulseek) · multi-user ·
Lidarr API shim (including requestrr, which reaches coda only through one; issue #9) ·
migration tooling · fingerprinting (`rusty-chromaprint` is a stale port not
documented as producing AcoustID-submittable output; shell to `fpcalc` if ever needed) · incremental
MB replication · cover art · anything touching audio files.

---

## Verification

**The matcher test harness is the highest-value investment in the project.**

1. **Fixture replay** — capture real slskd responses to JSON on disk; unit-test the scorer offline.
   You cannot iterate a matcher at 1 search/20s; you can at 10,000 assertions/second.
2. **The library is a labelled test set** — 20,516 albums at 99.5% MBID coverage is ground truth
   nobody else building this tool has. Sample 50 owned albums, search, assert top-ranked candidate
   matches the known release group. Track **precision@1** as a regression number.

| Stage | Proof |
|---|---|
| M1 | Row counts vs MB statistics ±1%. Spot-check 5 of 32 labels against musicbrainz.org. `EXPLAIN ANALYZE` each of the 4 query shapes <100ms. Ownership: true for 20 known-owned RGs, false for 20 known-wanted. |
| M2 | Discovery over all 32 labels; eyeball vs the current Lidarr list. Kill mid-job → resumes without duplicating. |
| M3 | precision@1 on the golden 50. Inspect 20 rejections, confirm each reason correct and legible. Candidates-in ≡ candidates-stored (zero silent drops). |
| M4 | Grab an already-owned album to a scratch destination, hand off to a **throwaway importer** (a third betanin, or wrtag) on a throwaway beets library. Kill coda mid-download → no double hand-off. Replay a batch id → 409 handled. Grab from a dead peer → stall path fires. |
| M5 | Two weeks parallel; zero duplicate downloads; diff coda's grabs vs soularr's. |

**Not disturbing the live stack — non-negotiable:**
- Read-only throughout: `library.db` `mode=ro`; Lidarr untouched; slskd config unchanged.
- coda gets its own container, port, SQLite on nvme, and `destination` prefix. Its downloads never
  land where soulport looks.
- **M1–M3 make zero write calls to slskd.** The only slskd writes in the entire system are
  `POST /searches` and `POST .../batches`.
- Test hand-offs go to a throwaway importer (a third betanin, or wrtag) with a throwaway library until M5.
- **⚠ During parallel running, two systems drive searches on one Soulseek account** — roughly double
  ban exposure. Either run coda's governor very low (1 search / 2 min) during overlap, or pause
  soularr during coda evaluation windows. Do not run both at full tilt.

---

## Risks I think are underestimated

1. **MB `track.length` coverage on *this* catalogue.** The duration matcher is the linchpin, but the
   "17/17" evidence comes from a mainstream album. 12th Isle, Cosmic Winnetou, Distant Bloom, Recital
   — small-run tape/vinyl labels — often have bare tracklists with no durations. **Gate M3 on
   measuring this in week one**; it is one query at M1. If coverage is bad, the matcher's design
   changes before it is written.
2. **Soulseek availability is the real ceiling, not matching.** 1,790 obscure albums with near-zero
   library overlap *because this music is rare*. Expect `no_results` to dominate `all_rejected`.
   Instrument that ratio from day one. coda makes acquisition **correct and legible, not fast.**
3. **Throughput barely improves** — ~1 search/20s × 1–4 per album ≈ 50–150 albums/day attempted once
   you are being polite. The 1,790 backlog takes weeks either way. The win is not downloading the
   same album 40 times.
4. **Multi-disc hand-off** (§5) — two events, two half-albums, imported into the real library.
5. **beets `library.db` contention** — `journal_mode=delete` + 12 parallel betanin jobs + a
   decision-time reader. `SQLITE_BUSY` will surface as flaky ownership checks first.
6. **The MB import will rot.** If `import-mb.sh` is not genuinely one-command and idempotent the
   first time, the replica goes stale in three months and the whole metadata premise degrades.
   Budget a full day for the script, not an afternoon for a manual run.
7. **CJK is a first-class path** — for a meaningful slice of the wanted list the romanised-alias
   query is the *only* one that works.

---

## Open questions — decide before M2

1. **requestrr dies at cutover.** Confirmed wired to Lidarr (`mochis/requestrr/settings.json`).
   Either accept losing music requests, or add a small `POST /api/wanted` endpoint — cheap now,
   annoying to retrofit.
   **Decided 2026-10-11: deferred** (issue #9). `POST /api/wanted` shipped in M2, so the
   endpoint half is done. Wiring requestrr to it (requestrr speaks the Lidarr API, so this
   means a shim) waits until much later in development and is not an M2–M5 deliverable.
   Until then, music requests through requestrr stop when Lidarr stops at M5 cutover.
2. **The 1,790-item wanted list.** "No migration tooling" was the right call for *tooling*, but
   re-adding 32 labels is the easy part; the wanted list is the expensive part, and most of it came
   from artist monitoring that label watches will not regenerate. A one-off read-only `sqlite3` query
   against `lidarr.db` dumping monitored album MBIDs, pasted in once, is **not** migration tooling —
   it is a paste. Recommend doing it.
3. **`PRAGMA journal_mode=WAL` on beets `library.db`** would eliminate reader/writer blocking and is
   a strict improvement for betanin too — but it mutates the user's beets DB. Explicit opt-in with a
   backup first; coda must never do this on its own.
   **Decided (ADR 0005):** opt-in via `scripts/beets-wal.sh enable`, which backs up first. Enabled
   on this host 2026-10-11.
