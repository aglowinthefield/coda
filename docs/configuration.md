# Configuration

coda reads its settings from environment variables, a `.env` file, or command-line flags. It looks for `.env` in the directory you start it from, then in each parent.

`coda-server --help` lists the flags. A few settings live on the Settings page instead, and take effect without a restart.

For a first install, follow the [quick start](../README.md#quick-start). This page has the detail behind it.

## Set up MusicBrainz

coda queries the MusicBrainz Postgres database directly, so it needs a mirror you control. It is tested against a full [musicbrainz-docker](https://github.com/metabrainz/musicbrainz-docker) install. That project also offers a database-only mirror, which nobody has tried with coda.

coda's search indexes need Postgres 17 or later. Current musicbrainz-docker releases use Postgres 18.

1. Install the mirror and load the database. Follow the musicbrainz-docker README through its replication steps, which need a free MetaBrainz access token. Skip its search indexes, because coda builds its own.

2. If coda runs outside the mirror's Compose project, publish the Postgres port. In the `musicbrainz-docker` directory, run:

   ```sh
   admin/configure add publishing-db-port
   docker compose up -d
   ```

   This publishes port 5432 on every network interface. To limit it to the same host, first set `MUSICBRAINZ_DOCKER_HOST_IPADDRCOL=127.0.0.1:` in that directory's `.env`.

3. Create coda's role, schema, and indexes:

   ```sh
   docker compose exec -T db psql -U musicbrainz -d musicbrainz_db \
     < /path/to/coda/crates/coda-mb/mirror-setup.sql
   ```

4. Set the role's password:

   ```sh
   docker compose exec db psql -U musicbrainz -d musicbrainz_db \
     -c "ALTER ROLE coda PASSWORD '<role password>'"
   ```

5. Put the same password in `CODA_MB_URL`. Percent-encode any character that is special in a URL.

The role can read the MusicBrainz tables and write only to its own `coda` schema. coda rebuilds the derived tables there once a day. They include each artist's newest release, which the Library page sorts by ([ADR 0009](adr/0009-artist-latest-release-table.md)).

Run `mirror-setup.sql` again after you rebuild the mirror or apply a MusicBrainz schema upgrade. Every statement is safe to repeat.

coda starts and keeps running while MusicBrainz is unreachable. Pages and jobs that need it fail after waiting up to 10 seconds, and recover when it returns.

## Set up slskd

Give coda an API key with the `readwrite` role. A `readonly` key cannot start a search or a download.

To let coda clean up after downloads that failed, stalled, or were cancelled, also set this in `slskd.yml`:

```yaml
remote_file_management: true
```

This setting lets anyone who holds a `readwrite` or administrator key delete files in slskd's downloads directory. Without it, coda leaves the folders on disk ([ADR 0010](adr/0010-delete-dropped-grab-folders.md)).

coda puts each download in its own folder under `coda/` in slskd's downloads directory.

Set `CODA_DOWNLOAD_DIR` to that directory at the path where coda can read it. If slskd runs in a container, use the path on coda's side of the mount, not slskd's own `/downloads`. The Imports page reads the folders there to tell an imported album from a skipped one. While the variable is unset or the directory cannot be read, the page shows an error instead of a list.

coda also checks the free space of that directory's filesystem before each download. A download starts only if 50 GiB would stay free after it and every download already started. Otherwise nothing is sent:

- A download you start by hand is refused with the reason.
- An album waiting for automatic download stays in **Candidates**. coda tries again every 10 minutes and downloads smaller albums that fit in the meantime. The Activity page shows the reason.

If the directory cannot be read, no download starts. If the variable is unset, nothing is checked, and the Settings page and the start-up log say so. If slskd keeps incomplete files on another filesystem, that one is not checked. If the directory is a mount point and nothing is mounted there, coda measures the filesystem underneath.

To change the 50 GiB, set the `grab.disk_floor_bytes` key in the `setting` table of `coda.db` to a number of bytes.

## Set up beets

Point `CODA_BEETS_DB` at `library.db`. coda opens it read-only.

By default, a beets import can block coda's ownership checks while it commits. SQLite's write-ahead log (WAL) mode removes that wait. coda never changes the mode itself. To switch, run `scripts/beets-wal.sh enable` while no import is running. The script backs up the library first ([ADR 0005](adr/0005-beets-wal-mode.md)).

## Choose an importer

When every file of a download has arrived, coda hands the folder to one importer ([ADR 0007](adr/0007-pluggable-importer.md)). The default is `none`: finished downloads wait on the Activity page.

You can set the importer in `.env` or under **Settings > Importer**. A value saved on the page overrides `.env`. A saved API key is stored in `coda.db` and its backups, and coda never sends it back to the browser ([ADR 0008](adr/0008-importer-settings-in-coda-db.md)). A `command` importer can be set only in `.env`.

### Path map

slskd and your importer may see the downloads directory at different paths, for example in two containers. `CODA_IMPORTER_PATH_MAP=from:to` rewrites slskd's path into the importer's. Both sides must be absolute. A download outside `from` fails the hand-off. If both programs see the same path, leave it unset.

### betanin

coda sends `POST /api/torrents/` with the folder's parent as `path` and its name as `name`.

```sh
CODA_IMPORTER=betanin
CODA_IMPORTER_URL=http://localhost:9393
CODA_IMPORTER_API_KEY=<betanin API key>
CODA_IMPORTER_PATH_MAP=/downloads:/slsk-downloads
```

### wrtag

coda sends `POST /op/<operation>` to wrtagweb with the folder and, when coda matched one, the MusicBrainz release ID. The key goes in as the basic-auth password.

```sh
CODA_IMPORTER=wrtag
CODA_IMPORTER_URL=http://localhost:7373
CODA_IMPORTER_API_KEY=<wrtagweb API key>
# copy, move, or reflink
CODA_IMPORTER_OPERATION=copy
```

A weak match waits in wrtag's own interface for you to confirm.

### command

coda runs one executable with the folder as its only argument.

```sh
CODA_IMPORTER=command
CODA_IMPORTER_COMMAND=/usr/local/bin/import-album
CODA_IMPORTER_TIMEOUT_SECS=600
```

Exit code 0 means the importer took the folder. Exit code 75 means "try again later", for an outage that says nothing about the album: coda runs the command again on its next pass. After any other exit code, or a timeout, coda records the failure with the end of standard error as the reason.

beets exits 0 when it skips an album in quiet mode. If your command wraps `beet import`, make it exit non-zero when nothing was imported, or coda records a success.

The command gets these environment variables:

| Variable | Value |
|---|---|
| `CODA_PATH` | The folder, after the path map |
| `CODA_SLSKD_PATH` | The folder as slskd reported it |
| `CODA_ARTIST`, `CODA_ALBUM` | Names from MusicBrainz |
| `CODA_RG_MBID` | MusicBrainz release group ID |
| `CODA_RELEASE_MBID` | The release coda matched, or empty |
| `CODA_WANTED_ID`, `CODA_BATCH_ID` | coda's IDs for the wanted item and the download |
| `CODA_DUPLICATE_ACTION` | `keep` or `remove` when you answered a duplicate on the Imports page, otherwise empty ([ADR 0012](adr/0012-answer-beets-duplicate-skips.md)) |

[`scripts/beets-import.sh`](../scripts/beets-import.sh) is a working example. It runs `beet import` in a container named `coda-beets`, so adapt that part to your setup.

### webhook

coda sends the same information as a JSON `POST`. If you set a key, it goes in the `X-API-Key` header.

```sh
CODA_IMPORTER=webhook
CODA_IMPORTER_URL=http://localhost:8080/coda
```

| JSON field | Matches |
|---|---|
| `path`, `slskd_path` | `CODA_PATH`, `CODA_SLSKD_PATH` |
| `artist`, `album` | `CODA_ARTIST`, `CODA_ALBUM` |
| `rg_mbid`, `release_mbid` | `CODA_RG_MBID`, `CODA_RELEASE_MBID` |
| `wanted_id`, `batch_id` | `CODA_WANTED_ID`, `CODA_BATCH_ID` |
| `duplicate_action` | `CODA_DUPLICATE_ACTION` |

betanin and wrtag ignore a duplicate answer.

## Environment variables

The [importer section](#choose-an-importer) covers the `CODA_IMPORTER*` variables.

| Variable | Default | Purpose |
|---|---|---|
| `CODA_MB_URL` | required | Postgres URL for the MusicBrainz database |
| `CODA_BEETS_DB` | required | Path to beets' `library.db` |
| `CODA_SLSKD_URL` | `http://localhost:5030` | slskd address |
| `CODA_SLSKD_API_KEY` | none | slskd API key. Without it, searching and downloading are off. |
| `CODA_DOWNLOAD_DIR` | none | slskd's downloads directory as coda sees it. Without it, the Imports page is off and free space is not checked. |
| `CODA_PASSWORD` | none | Sets the login password on the first start, at least 12 characters. Ignored once a password exists. |
| `CODA_BIND` | `127.0.0.1:8770` | Address and port to listen on |
| `CODA_DB` | `coda.db` | coda's own database, created on the first start |
| `CODA_BACKUP_DIR` | none | Directory for daily snapshots of `coda.db`. Unset means no backups. |
| `CODA_BACKUP_RETENTION_DAYS` | `7` | Days to keep snapshots |
| `CODA_HEALTHCHECK_URL` | none | URL to request after each successful backup |
| `CODA_HC_PING_URL` | none | URL to request on every pass of the job loop, for a dead man's switch such as Healthchecks |
| `CODA_STALL_AFTER_SECS` | `1800` | Seconds without data before a download counts as stalled |
| `CODA_NO_AUTH` | off | `1` turns the login off. Use it only for development on a trusted network. |
| `RUST_LOG` | `coda_server=info,warn` | Log level |

## Search rate

Soulseek can ban a client that searches too often, so coda limits itself to one search every 20 seconds, with bursts of 3. A background job looks for wanted albums every 10 minutes. After an empty search, coda waits a day before it tries that album again, and the wait grows to a week.

The rate has no control on the Settings page. To change it, set the `search.rate_seconds` and `search.burst` keys in the `setting` table of `coda.db`.

## Reach coda from another machine

coda serves plain HTTP on loopback. Put a reverse proxy with HTTPS in front of it instead of binding it to a public address, because coda holds the keys to slskd and your importer.

The proxy must pass the original `Host` header. coda rejects changes whose `Origin` header does not match it.

## Run coda as a service

Run `coda-server` under any process supervisor, with the working directory set to the one that holds `.env`. Do not load `.env` a second time through systemd's `EnvironmentFile`. systemd does not expand references such as `${CODA_DBPASS}`, and coda does not override variables that are already set.

A minimal systemd user unit:

```ini
[Unit]
Description=coda music acquisition manager

[Service]
WorkingDirectory=/path/to/coda
ExecStart=/path/to/coda/target/release/coda-server
Restart=on-failure
RestartSec=5s

[Install]
WantedBy=default.target
```

The units in `deploy/` and `scripts/install-service.sh` are written for the author's server. They wait for Tailscale, expect one checkout path, and install a timer that deploys every new commit on `main`. Do not run them unchanged.

`GET /api/health` needs no login. It always returns 200, with the state of each dependency in the body.
