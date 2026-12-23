# Architecture

coda is one Rust binary (axum, with sqlx and SQLite) that serves an embedded web UI and runs its own background jobs. It talks to Soulseek only through slskd's HTTP API.

```
MusicBrainz mirror (Postgres)           beets library.db (read-only)
        |                                        |
  artist, label, series                   "do I own this?"
        |                                        |
        +-----------> wanted list <--------------+
                          |
                 search and score (slskd)
                          |
                  grab (one batch per album)
                          |
        importer (betanin, wrtag, webhook, or command)
                          |
                    your library
```

## Where each fact lives

coda stores its own decisions and the MusicBrainz IDs they refer to. It reads everything else from the source each time.

| Fact | Source | In `coda.db`? |
|---|---|---|
| Artists, albums, titles, track lengths | MusicBrainz mirror | No, only IDs |
| What you own | beets `library.db` | No |
| Downloads in progress | slskd | Only coda's record of each grab |
| Wanted albums, searches, scores, grabs, hand-offs, settings | coda | Yes |

There is no `owned` column on purpose. A cached copy goes stale, and a stale list of owned albums caused 243 GiB of duplicate downloads in the setup coda replaced.

## From wanted to handed off

1. **Want.** A daily job for each watch reads its releases from MusicBrainz, drops the ones beets has, and adds the rest to the wanted list.
2. **Search.** coda checks ownership again, then sends a query to slskd. It tries a broader query only when the previous one found no candidate folders.
3. **Score.** coda scores every folder, asks peers for full listings of the best five, and scores again. It stores every folder with its verdict and reasons.
4. **Grab.** slskd downloads the folder as one batch. coda chooses the batch ID, so a repeated request returns a conflict instead of a second download.
5. **Monitor.** Every 15 seconds, coda reads progress from slskd. It cancels a download that has received nothing for 30 minutes, unless the peer's queue is still moving.
6. **Hand off.** coda records the hand-off, then calls the importer. The record prevents a second call for the same folder after a crash.

## Scoring

| Part | Weight |
|---|---|
| Track lengths, against the closest MusicBrainz release | 0.55 |
| Audio format | 0.15 |
| Track count | 0.10 |
| Peer's free slot, queue, and speed | 0.10 |
| Folder name | 0.10 |

If there is not enough data for a part, its weight is shared among the others. Words that suggest a different version, such as "live", subtract points.

coda rejects a folder when it has fewer or more tracks than any release of the album, or when no track length matches. A rejected folder scores 0 but keeps its reasons, and you can still grab it. Auto-grab never takes a folder without usable track lengths.

## Crates

| Crate | Purpose |
|---|---|
| `coda-server` | HTTP API, jobs, monitor, importers, embedded UI |
| `coda-core` | `coda.db`: schema, queries, job queue, search limiter |
| `coda-mb` | MusicBrainz queries |
| `coda-beets` | Read-only beets queries |
| `coda-slskd` | slskd client, folder grouping, scoring |
| `coda-query` | Command-line queries: what a watch would want |

The UI is a React app in `ui/`. The [decision records](adr/) explain the choices, and [`plan.md`](plan.md) has the original design. Parts of the plan are out of date: [ADR 0011](adr/0011-musicbrainz-from-mb-mirror.md) replaced its MusicBrainz subset with a full mirror.
