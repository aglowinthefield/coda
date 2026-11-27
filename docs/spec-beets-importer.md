# Spec: coda runs the import itself

Status: proposed. Supersedes the "coda never imports" clause of ADR 0007 once
accepted (write ADR 0011 then).

## Why

1. **Seeing the result.** Betanin answers "I took the folder". All 1,759
   hand-offs on 2026-11-16 read `accepted`, and none failed, but coda cannot
   tell "imported" from "skipped with no match". A skipped album looks done.
2. **One fewer moving part.** Betanin is a web app, a job queue, its own
   copy of the beets config and a patched beets 1.6.1 image
   (`mochi/betanin:0.5.6-mochi`), all to run `beet import` on a folder coda
   already knows everything about.
3. **Use the match coda already made** (maybe). The scorer picks a release
   MBID before the download. Passing it to beets with `--search-id` replaces
   beets' own search, which today fails on albums the scorer matched.

## Boundary after this change

- coda starts `beet import` as a subprocess. **beets stays the only writer** of
  the library: tags, renames, moves, `library.db`.
- coda's own connection to `library.db` stays read-only. Only the subprocess
  writes. This is the user's call that AGENTS.md reserves for the operator,
  and the implementing PRs update `README.md`, `docs/plan.md` and `AGENTS.md`.
- coda never edits tags or moves audio in Rust, and never rebuilds beets
  plugins. fetchart, replaygain, embedart and the rest run inside beets.

## What betanin does today that this must keep

Read from `~/code/mochi/data/mochis/betanin-slsk/beets/config.yaml` and `docker-compose.yml`.

| Behaviour | Where it lives now | In coda |
|---|---|---|
| Move, not copy (`import.move: yes`) | betanin-slsk config | coda's beets config |
| `flat: yes`: one folder is one album, disc subfolders included | same | same |
| `duplicate_action: skip`, duplicates by `albumartist album` | same | same |
| Tuned `match:` weights and `strong_rec_thresh: 0.07`, ignored media, preferred countries | same | same, tested (see Risks) |
| `quiet_fallback: skip`: no match leaves the folder alone | same | `-q`, plus `needs_review` (below) |
| Prompts surface as NEEDS_INPUT in betanin's UI | betanin fork | coda has no prompts; a skip becomes `needs_review` |
| Plugins: fetchart replaygain embedart info mbretry skipfail | same | same list, or the host's equivalents |
| Navidrome rescan | subsonic plugin | same |
| Discord message per job | betanin notifications | not carried over (open question 3) |
| 12 parallel jobs (`num_parallel_jobs`) | betanin | 1 at first (below) |

The non-slsk betanin (the other tracker) is untouched.

## Design

### Importer kind `beets`

A new built-in kind next to `betanin`, `wrtag`, `command`, `webhook` in
`crates/coda-server/src/importer.rs`, chosen the same way (`CODA_IMPORTER=beets`
or the settings page, ADR 0008). Nothing else in the hand-off changes: the
`handoff` row is inserted first, its UNIQUE `local_dir` is the lock, a
multi-disc batch waits for every transfer, the path is `localDirectoryName`
through the path map.

Settings: `CODA_BEETS_BIN` (default `beet`), `CODA_BEETS_CONFIG` (passed as
`-c`, so coda's tuned config is separate from your interactive one),
`CODA_BEETS_TIMEOUT_SECS` (default 900). Like `command`, these are `.env`
only: the settings page cannot make coda run a chosen program (ADR 0008).

### The call

```
beet -c $CODA_BEETS_CONFIG import -q --flat \
     [-S <release_mbid>] \
     --set coda_grab=<grab id> \
     -l <work dir>/<handoff id>.log \
     <path>
```

- `-q` never prompts. An album beets cannot place is skipped.
- `-S` is passed only when the scorer matched a release
  (`ImportRequest.release_mbid`). Without it beets searches as it does today.
- `--set coda_grab=<id>` stamps every imported item and album with the grab id,
  as a flexible attribute. This is the proof of success (next section).
- `-l` records the skipped path, which gives the reason a skip happened.
- Run with a timeout; on timeout kill the process group and treat as `Retry`.

All four flags exist in the 1.6.1 inside betanin-slsk (checked with
`beet import --help`). Whether they behave as above on the host's beets 2.14.1
is the spike's first question.

### Success is read from beets, not from the exit code

Betanin's own history shows why: beets exits 0 after a `quiet_fallback` skip,
and betanin reported that as success until a fork patch on 2026-09-04.
So after the process exits, coda reads `library.db` read-only (one query, keyed
by grab id) for albums carrying `coda_grab = <id>`:

| beets said | library.db has the album | outcome |
|---|---|---|
| exit 0 | yes | `imported` |
| exit 0 | no, log names the folder | `needs_review` ("no match", log line as detail) |
| exit 0 | no, folder gone, nothing logged | `failed` ("beets exited 0 but imported nothing") |
| non-zero | any | `failed`, stderr tail as detail |
| timeout, or `database is locked` | | `Retry` |

This follows the rule that derived facts live at their source: the grab row
stores the outcome label, never a copy of what is in the library.

### Needs review replaces NEEDS_INPUT

A new handoff outcome `needs_review` (the folder is still where it was, since
a skip moves nothing). The album page and Activity show it with the log line
and three actions:

1. **Import with a release** you choose: paste an MBID, or pick from the
   other releases of the group (coda has them from the replica). Reruns the
   call with `-S`.
2. **Import as-is** (`-A`): untagged, for the case you decide it is fine.
   It carries the warning betanin's config gives: it has no `mb_albumid`, so it
   dodges duplicate detection.
3. **Discard**: marks the grab failed and deletes the folder, with the
   folder delete from ADR 0010.

The existing retry button stays for `failed`.

### Concurrency

One import at a time at first, in the monitor's `hand_off` pass (it is
already serial). beets writes one SQLite file that you also use by hand, and
a lock timeout in the config (`timeout: 30`) handles the rare clash. A setting
raises it later if the queue is slow. Betanin's 12 is not copied: nothing shows
it helps and 12 writers on one SQLite file is how `database is locked` happens.

### Schema

No new table. `handoff.outcome` gains `imported` and `needs_review` (it is
free text with the generic columns from migration `20261026152831`); `detail`
carries the log line or stderr tail. Wanted state: `handed_off` is set on
`imported` only, not on `accepted`, for this importer. Existing betanin rows
are untouched. A migration is needed only if the outcome column has a CHECK;
the implementing card checks and uses a timestamped migration if so.

## Cutover

1. Land the kind behind `CODA_IMPORTER`, default unchanged. Betanin keeps
   working.
2. Run the spike's 20 albums (below) with `beets` pointing at a **copy** of
   the library, compare with what betanin did for the same folders.
3. Switch the setting in the UI. Hand-offs already `accepted` stay as they are.
4. After two weeks with no regressions, stop `betanin-slsk` and `soulport`
   for the slskd path (the container, its `soulport` sidecar, the compose
   entries). Keep the config directory for a month.

Rollback at any point is flipping the setting back.

## Cards

1. **Spike (read-only on the real library).** On a copy of `library.db` and
   a copy of 20 recent slskd folders: does `beet import -q --flat -S --set -l`
   behave as above on 2.14.1 and on 1.6.1? Do the match weights from betanin's
   config still apply? Output: a note in `docs/acceptance/`, and the decision
   on which beets to run (host 2.14.1, a venv with 1.6.1, or `docker exec`).
2. **`beets` importer kind.** Subprocess, timeout, outcome from `library.db`,
   tests against a stub `beet` script and a real tiny library in a temp dir.
3. **`needs_review` and the three actions**, API and UI.
4. **Settings, docs, ADR 0011**, README and AGENTS.md boundary text.
5. **Cutover**, as above, and the betanin removal.

Cards 2 and 3 can run in parallel after 1.

## Risks

- **beets version.** Betanin runs 1.6.1 with a patched image and an `mbretry`
  plugin for DNS blips. The host has 2.14.1 and a different plugin set.
  Matching can differ between versions. The spike compares both on the 128
  albums betanin skipped on 2026-09-04 (the set the match weights were tuned on).
- **Two writers to `library.db`.** coda's beets and your interactive beets.
  Already true with betanin. ADR 0005 put the library in WAL mode.
- **`move: yes` and a crash.** A beets process killed mid-album can leave files
  split between the download folder and the library. The next pass reads
  `library.db`, finds no album with the grab id, and marks it `failed` with the
  folder named, for a person.
- **Everything runs as coda's user.** Same as the `command` importer.

## Open questions

1. Host beets 2.14.1, a pinned 1.6.1, or the betanin image through `docker exec`?
   Decided by the spike.
2. Should `imported` also trigger the Navidrome rescan directly, or leave it to
   the beets subsonic plugin? Leaning plugin: nothing new in coda.
3. Notifications: does anything depend on betanin's Discord message? If yes,
   a webhook from coda on `imported` and `needs_review` is a small card.
4. Does the spike confirm `--set` sets an *album* attribute in both versions,
   so that the success query is one album row and not N item rows?
