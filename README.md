# coda

coda is a self-hosted web app that keeps track of the albums you want, finds them on Soulseek, downloads them, and hands each finished folder to your music importer.

![An album page in coda. It lists the MusicBrainz releases and tracklist, a finished download that the importer took, the search attempt behind it, and the copy now in the beets library.](docs/images/album-journey.webp)

It works with software you already run: [slskd](https://github.com/slskd/slskd) for Soulseek, [beets](https://beets.io) for the library, and a local MusicBrainz database for metadata. The MusicBrainz database is a large install, so read [Requirements](#requirements) first.

## What it does

### Want

Monitor an artist, a label, or a MusicBrainz series. coda checks MusicBrainz every day and adds the releases your beets library does not have. You can also monitor a single album.

By default, a monitored artist or label covers official albums and EPs, and skips compilations, live albums, remixes, and DJ mixes. You can change the release types for each one.

![An artist page in coda. A bar shows 79 of 88 monitored releases owned, 8 wanted, and 1 missing, above a list of albums marked Owned or Missing.](docs/images/artist-completeness.webp)

### Find

coda searches Soulseek through slskd and scores every folder it finds from 0 to 1. Track lengths count most, measured against the MusicBrainz release. Track count, audio format, the peer's queue and speed, and the folder name make up the rest.

Every folder stays on the album page with its score and the reasons for it, rejected ones included. You can grab any of them, whatever coda decided.

![Search results for one album. The top folder scores 0.96 and is marked Auto-grab. The second scores 0.93 and is marked Below floor. Each lists the points it earned for track lengths, track count, format, peer, and title.](docs/images/scored-candidates.webp)

### Grab

Every download starts with your click until you turn on auto-grab. To turn it on, set a minimum score under **Settings > Acquisition**. Auto-grab then runs at most 2 downloads at once and starts at most 6 in 24 hours, unless you change those limits.

If a download receives no data for 30 minutes, coda cancels it. It then tries the next folder that qualifies for auto-grab, or waits for you to pick one. **Pause acquisition**, on the same page, stops everything coda sends to slskd and to the importer.

### Hand off

When every file has arrived, coda gives the folder to one importer: [betanin](https://github.com/sentriz/betanin), [wrtag](https://github.com/sentriz/wrtag), a webhook, or a command you write. The Imports page shows what became of each folder. From there you can retry a refused import as a different release, or answer a duplicate.

![The Imports page, filtered to duplicates. The selected album shows the copy already in the library, the MusicBrainz release to import as, and each release track matched to a file, with buttons to replace the library copy or keep both.](docs/images/import-duplicate.webp)

## What it does not do

**coda does not import, tag, rename, or move your music.** Its job ends when it hands a folder to the importer. The importer and beets own the library, and beets alone decides what you own. coda opens the beets database read-only.

Two actions reach files, and other software carries out both:

- coda asks slskd to delete download folders: automatically for downloads that failed, stalled, or were cancelled, and when you choose to on the Imports page.
- **Replace library copy** on the Imports page tells the importer to replace an album. With a `command` or `webhook` importer that supports it, beets then deletes the old files. There is no undo.

If an importer tags something badly, fix the importer. Tagging does not belong in coda.

## Why it exists

coda replaced a Lidarr and soularr setup that had three problems:

- **Duplicate downloads.** The old setup worked from a stale list of what was owned, which caused 243 GiB of duplicate downloads. coda asks beets at the moment of each decision and records every grab.
- **Silent rejections.** A fixed 80% match threshold stranded 5,132 files without an explanation. coda shows its reasons and lets you overrule them.
- **Someone else's metadata server.** Lidarr's metadata service broke for weeks in 2025. coda reads your own MusicBrainz database.

## Requirements

There is no Docker image, package, or release yet. You build coda from source. It has only been run on Linux.

| You need | Notes |
|---|---|
| A MusicBrainz database | A [musicbrainz-docker](https://github.com/metabrainz/musicbrainz-docker) mirror whose Postgres port coda can reach. Upstream asks for 350 GB of disk and 16 GB of RAM, or 100 GB and 4 GB without indexed search, which coda does not use. The public MusicBrainz API is not a substitute. |
| slskd | Logged in to Soulseek, with an API key that has the `readwrite` role. coda is tested with 0.26. |
| A beets library | coda must be able to read `library.db` as a file. Albums need MusicBrainz IDs to count as owned. |
| Build tools | Rust and Node.js. CI builds with Rust 1.98.1 and Node.js 24. |
| An importer | Optional at first. Without one, finished downloads wait on the Activity page. |

> [!WARNING]
> The Imports page reads slskd's downloads from a directory that is fixed in the source. Before you build, change `DOWNLOAD_DIR` in [`disk_space.rs`](crates/coda-core/src/disk_space.rs) to your slskd downloads directory as coda sees it. If it is wrong, the page can report a skipped album as imported. Searching, downloading, and hand-off do not use it.

## Quick start

1. Set up a MusicBrainz mirror and give coda a role on it. [Set up MusicBrainz](docs/configuration.md#set-up-musicbrainz) has the commands.

2. Add an API key for coda to `slskd.yml`:

   ```yaml
   web:
     authentication:
       api_keys:
         coda:
           key: <16 to 255 random characters>
           role: readwrite
   ```

3. Get the source, and set `DOWNLOAD_DIR` as described in the preceding warning:

   ```sh
   git clone https://github.com/aglowinthefield/coda.git
   cd coda
   ```

4. Build the UI, then the server, which embeds it:

   ```sh
   npm --prefix ui ci
   npm --prefix ui run build
   cargo build --release -p coda-server
   ```

5. Create a file named `.env` in the same directory:

   ```sh
   CODA_MB_URL=postgres://coda:<role password>@<mirror host>:5432/musicbrainz_db
   CODA_BEETS_DB=/path/to/beets/library.db
   CODA_SLSKD_URL=http://localhost:5030
   CODA_SLSKD_API_KEY=<the key from step 2>
   # Your coda login, at least 12 characters. Remove this line after the first start.
   CODA_PASSWORD=<choose a password>
   ```

6. Start coda from that directory:

   ```sh
   ./target/release/coda-server
   ```

7. Open <http://127.0.0.1:8770> and log in. The **Services** list in the sidebar shows whether coda reaches MusicBrainz, beets, slskd, and the importer.

8. Search for an artist, open the artist page, and select **Monitor artist**. When you are ready to import, choose an importer under **Settings > Importer**.

coda listens on loopback only. To reach it from another machine, put it behind a reverse proxy with HTTPS. The [configuration guide](docs/configuration.md) covers that, every setting, each importer, and running coda as a service.

## Status

coda is in daily use on one server, its author's, where it replaced Lidarr and soularr on 2026-11-25. Wanting, searching, grabbing, and handing off all work there. The setup steps have not been tested from start to finish on a fresh machine, so expect rough edges.

Known problems:

- coda can still download some files twice. A three-week comparison found 27 such files among 13,243. The causes are tracked in [#125](https://github.com/aglowinthefield/coda/issues/125), [#126](https://github.com/aglowinthefield/coda/issues/126), and [#127](https://github.com/aglowinthefield/coda/issues/127).
- Soulseek is the only download source.
- There is one user account, with one password.

## More documentation

- [Configuration](docs/configuration.md): MusicBrainz, slskd, importers, and every setting
- [Architecture](docs/architecture.md): how the parts fit and where each fact lives
- [Development](docs/development.md): run it with hot reload and run the tests
- [Decision records](docs/adr/): what was decided and why
- [Issues](https://github.com/aglowinthefield/coda/issues): bugs and planned work

## License

coda is free software under the [GNU Affero General Public License](LICENSE), version 3 or later.
