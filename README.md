# coda

A self-hosted music **acquisition manager**. It decides what to want, finds it on
Soulseek, grabs it, and hands the finished folder to the configured importer
(betanin, wrtag, or a command). That is all it does.

## What coda is not

**coda does not import, tag, rename, or move audio files.** The importer and beets own the
library tree at `/media/sakura` and is the sole authority on what is in it.

This is written down because it will be tempting to violate. The first time beets
mis-imports something coda grabbed perfectly, the obvious fix will look like "just
fix the tags before hand-off". That is how this becomes a second, worse beets.
coda's job ends when it hands the directory to the configured importer (betanin,
wrtag, or a command; ADR 0007).

Corollaries that fall out of the same boundary:

- coda has **no `owned` column**. Ownership is a query against beets' `library.db`
  at the moment a decision is made, never a cached copy. A cache is a stale window,
  and a stale window is the bug that produced 243 GiB of duplicate downloads under
  the Lidarr/soularr setup this replaces.
- coda stores no artist, album, title or track-length data. Those live in the local
  MusicBrainz replica and are read at render time.

## Why it exists

Lidarr was being used purely as a wishlist, and was bad at it:

- **Duplicate downloads.** soularr re-derived intent every 30 min from a list Lidarr
  refreshed daily — a 1440× schedule mismatch. coda records grabs instead of
  re-deriving them, so the same album cannot be requested twice.
- **Silent rejections.** A fixed 80% match threshold stranded 5,132 files with no
  explanation. In coda the only hard filters are "folder contains no audio" and
  "peer offline"; everything else is scored, kept, and shown with its reasons.
- **Hostage metadata.** `api.lidarr.audio` broke for weeks in 2025 and self-hosting
  it was closed Won't Fix. coda runs its own MusicBrainz subset and needs no
  third-party metadata service.

## Architecture

```
MusicBrainz replica (Postgres)          beets library.db (read-only)
        │                                        │
   discovery: label/series/artist            "do I own this?"
        │                                        │
        └──────────> wanted list <───────────────┘
                          │
                    search + score (slskd)
                          │
                    grab (batch = album)
                          │
                    importer (betanin | wrtag | command) ──> /media/sakura
```

Backend Rust (axum + sqlx/SQLite), single binary with the UI embedded. Soulseek via
slskd's HTTP API — coda speaks to slskd, never to the Soulseek protocol directly.

## Setup

```sh
cp .env.example .env          # then set CODA_DBPASS
mkdir -p /kura/coda/pgdata /kura/coda/mb # kura must be mounted first
docker compose up -d coda-mb  # MusicBrainz replica, 127.0.0.1:5433
./scripts/import-mb.sh        # ~7.5GB download, 2-4h unattended, resumable
```

`import-mb.sh` loads only the 39 tables coda queries (~19 GB) rather than the
~350 GB full musicbrainz-docker stack. It is idempotent: re-run it any time, and
`--force-stage <stage>` redoes one stage and everything after it.

The replica lives at `/kura/coda/pgdata`; dumps and resumable import state live
at `/kura/coda/mb`. Mount kura before starting the container or importing.
Compose requires both directories to exist. `coda.db` remains on NVMe.
See [the storage decision](docs/adr/0006-musicbrainz-storage-on-kura.md).
The last stage, `derive`, builds the per-artist newest-release table the Library's
"Newest on MusicBrainz" sort reads ([ADR 0009](docs/adr/0009-artist-latest-release-table.md)).

Refreshing is a re-import into a new versioned schema followed by one statement:

```sql
ALTER ROLE coda SET search_path = mb_20260912, public;
```

The app never names a schema, so that is the only switch — and rollback is the same
statement with the previous schema name.

### Hand-off

When every file of a grab is in, coda hands the album folder to one importer,
chosen with `CODA_IMPORTER` ([ADR 0007](docs/adr/0007-pluggable-importer.md)).
The default is `none`: hand-off is off and finished grabs wait as `downloaded`.
`CODA_IMPORTER_PATH_MAP=from:to` rewrites slskd's download directory into the
importer's view of it.

The Settings page can save each of these over `.env`, and a save takes
effect without a restart. The API key is stored in `coda.db` and never sent
back. The `command` importer can only be set here, in `.env`
([ADR 0008](docs/adr/0008-importer-settings-in-coda-db.md)).

```sh
# betanin (soulport's contract: POST /api/torrents/, form path + name)
CODA_IMPORTER=betanin
CODA_IMPORTER_URL=http://betanin-test:9393
CODA_IMPORTER_API_KEY=...
CODA_IMPORTER_PATH_MAP=/downloads:/slsk-downloads

# wrtag (wrtagweb POST /op/<operation>, form path + mbid, key as basic-auth password)
CODA_IMPORTER=wrtag
CODA_IMPORTER_URL=http://wrtag:7373
CODA_IMPORTER_API_KEY=...
CODA_IMPORTER_OPERATION=copy        # copy | move | reflink
CODA_IMPORTER_PATH_MAP=/downloads:/downloads

# command (folder as $1; CODA_PATH, CODA_SLSKD_PATH, CODA_WANTED_ID, CODA_RG_MBID,
# CODA_RELEASE_MBID, CODA_ARTIST, CODA_ALBUM, CODA_BATCH_ID in the environment;
# exit 0 = accepted, else stderr is the reason)
CODA_IMPORTER=command
CODA_IMPORTER_COMMAND=/usr/local/bin/import-album
CODA_IMPORTER_TIMEOUT_SECS=600

# webhook (JSON POST of the same context; optional X-API-Key)
CODA_IMPORTER=webhook
CODA_IMPORTER_URL=http://hooks.local/coda
```

Grabs are manual until the auto-grab score on the Settings page
(`PUT /api/acquisition/auto-grab-floor`, default 2.0, which no score reaches) is lowered. The acquisition kill switch
stops enqueues, stall cancellations and hand-offs alike.

### Development

Tools, once: `cargo install --locked watchexec-cli sccache cargo-nextest`, then
put `[build] rustc-wrapper = "sccache"` in `~/.cargo/config.toml` so every
worktree shares compiled dependencies instead of rebuilding them.

`npm test` runs the suite under nextest (about 1.5 s warm, versus about 5 s for
`cargo test`) plus the doctests.

Run these in two panes from the checkout or worktree you want to watch:

```sh
npm run server   # coda-server on 127.0.0.1:8770, rebuilt and restarted on Rust/SQL changes
npm run ui       # Vite on 127.0.0.1:5180 with hot reload, /api proxied to :8770
```

On a headless host, publish both on the tailnet once (they persist):

```sh
tailscale serve --bg --https 5173 http://127.0.0.1:5180   # dev UI, hot reload
tailscale serve --bg --https 8770 http://127.0.0.1:8770   # coda-server, built UI
```

then open `https://<host>.<tailnet>.ts.net:5173`.

`server` builds `ui/dist` first if it is missing, because rust-embed needs the
folder at compile time. In a worktree it also copies the main checkout's `coda.db`
on first run, so an unmerged migration never touches the real one.

## Status

M1 (MusicBrainz replica + CLI) done; M2 (server + UI) in progress. The staged plan is
`docs/plan.md`, work is tracked as GitHub issues by milestone, and `docs/adr/` records
decisions already made and why.
