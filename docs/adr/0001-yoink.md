# ADR 0001 — Evaluate FlyinPancake/yoink before building coda

- **Status:** Accepted — **NO-GO**, build coda fresh
- **Date:** 2026-09-15
- **Evaluated:** `FlyinPancake/yoink` @ `576068a` (2026-07-15), Apache-2.0, 26,676 Rust LOC

## Context

yoink is the closest existing project to coda: Rust, axum, React, slskd as a download
source, built explicitly because of Lidarr's metadata coupling. Adopting it instead of
writing a new codebase would have saved months. The plan required this evaluation as a
gate with pre-registered criteria, so the decision could not be rationalised after the fact.

## Gate criteria and results

Pre-registered: **adopt only if all six hold.**

| # | Criterion | Result |
|---|---|---|
| 1 | `cargo build --release` clean on rustc 1.98.1 | ✅ **PASS** — exit 0, unmodified |
| 2 | Completes one real slskd search→grab | ⏭️ **NOT RUN** — moot once 4 failed; would have caused a real download |
| 3 | sea-orm → sqlx in < 2 days | ⚠️ **MARGINAL** — `sea_orm` in 50 files / 287 lines, 23 entity files. Mechanical but broad |
| 4 | Library mirror removable, app still coherent | ❌ **FAIL — decisive** |
| 5 | `musicbrainz_rs` → local Postgres in < 2 days | ✅ **PASS** — only 1 file / 5 lines. Far looser than predicted |
| 6 | Tidal provider deletes cleanly | ➖ Moot — `tidal` in 24 files / 172 lines, `hifi` in 7 / 117 |

### Why criterion 4 fails

`crates/yoink-server/src/services/library/` is **4,432 LOC** — `merge` (844), `sync` (838),
`persist` (792), `reconcile` (536), `discover` (511), `matcher` (220), `browse` (143). That is
a complete library-management subsystem: exactly the responsibility coda's boundary decision
assigns to beets.

It is not severable, because **the mirror feeds acquisition**:

```rust
// services/jobs/download.rs:1226
album_track_count: Some(album.tracks.len()),
```

```rust
// providers/soulseek/matching.rs:589
let Some(expected_tracks) = ctx.album_track_count.filter(|&n| n > 0) else {
    return Vec::new();     // no track count ⇒ zero candidates, silently
};
```

The matcher's most load-bearing input is read from yoink's own `track` table. Delete the
mirror and every album returns zero candidates. `WantedStatus` is likewise a column on the
`album` entity, so the mirror also owns wanted-state — precisely the duplicated state coda's
design forbids (`wanted` has no `owned` column; see plan §Stage 2).

Criterion 5 passing is moot: swapping in a local MB replica is easy, but the track counts it
would supply still arrive through the mirror we must delete.

### Independent finding: the candidate is the wrong unit

Beyond the gate, `matching.rs:584-628` shows a structural divergence:

```rust
.filter(|(_, files)| count_unique_tracks(files) >= expected_tracks)   // :604 hard gate
.filter_map(|(key, files)| {
    let has_context = (!artist.is_empty() && parent_norm.contains(&artist))
        || (!album.is_empty() && parent_norm.contains(&album));
    if !has_context { return None; }                                  // :609 silent drop
    let chosen = choose_track_from_bundle(&files, ctx, quality)?;     // :613 ONE file
```

- Two hard filters that record **no reason** — the exact silent-rejection failure mode coda
  exists to eliminate (cf. Lidarr's 80% threshold stranding 5,132 files).
- Exact-count gating at `:604` is the rule measured to refuse **27%** of otherwise-good folders.
- `Candidate` carries a single `filename`. **yoink's candidate is one file; coda's is one
  folder = one album grab.** That is a different domain model, not a refactor.

Health signals: 38 of the last 50 commits from one author, last feature commit 2026-07-15,
open issue #79 (slskd auth 404).

## Decision

**No-go.** Build coda fresh. Criterion 4 fails decisively, and the candidate-unit divergence
means the matcher — the part hardest to write and most valuable to inherit — would be rewritten
regardless.

## Salvage (Apache-2.0 — attribute if used)

The plan's estimate of this salvage was **too optimistic**; recorded accurately here:

- **`providers/soulseek/slskd_types.rs` — LOW value, not "half a day".** 100 lines,
  `AUTO-GENERATED` by `oas3-gen` from yoink's own `slskd-oapi.json`, which is a 3.5 KB stub
  with `paths: {}`. Defines only `LoginRequest`, `TokenResponse`, `SearchRequest`,
  `QueueDownloadRequest` — i.e. login, search, and the **obsolete per-file** download route.
  No batch enqueue, no transfers, no events, no user-directory types. coda generates its own
  from real swagger (`SLSKD_SWAGGER=true`) instead.
  - Genuinely useful: it documents slskd's server-side defaults — `fileLimit` 10000,
    `filterResponses` true, `maximumPeerQueueLength` 1000000, `minimumResponseFileCount` 1,
    `responseLimit` 100, `searchTimeout` default 15 / **min 5**. Corroborates plan §Stage 4.
- **Negative token lists — GENUINE value.** `TITLE_NOISE_TOKENS` and `WRONG_VERSION_TOKENS`
  (`matching.rs:513`, `:537`), plus `FUZZY_TOKEN_MIN = 0.87`. Copied to
  `docs/salvage/yoink-token-lists.txt`. These feed score-card component 5.
- **`Cargo.toml`** as a validated dependency set for this shape of app.

## Consequences

- coda is greenfield; M1 (MB subset + CLI) begins now.
- Take the token lists as *negative signals*, never the algorithm.
- The design commitments this validates: candidate = folder, not file; every rejection carries
  a reason; ownership is never mirrored.
