# coda operations runbook

## Service management

coda runs as a systemd user service, so no command needs sudo:

    systemctl --user start coda
    systemctl --user stop coda
    systemctl --user restart coda
    systemctl --user status coda

The service restarts automatically on failure (`Restart=on-failure`, 5-second delay). A crash
caused by a locked database recovers without intervention.

coda starts and keeps running while MusicBrainz is unreachable. `/api/health` reports `mb` as
`down`, and a page or job that needs MusicBrainz fails after waiting up to 10 seconds for a
connection. That limit does not cut off a query that is already running. Connections resume
without a restart, and recurring jobs that failed run again at their next scheduled time.

## Logs

All output goes to the systemd journal:

    journalctl --user -u coda -f            # follow live
    journalctl --user -u coda -n 200        # last 200 lines
    journalctl --user -u coda --since today
    journalctl --user -u coda-deploy        # deploys

The log level is controlled by `RUST_LOG`. The default is `coda_server=info,warn`. To raise it:

    Environment=RUST_LOG=coda_server=debug,coda_core=debug,warn

Set that in `deploy/coda.service` under `[Service]`, then `systemctl --user daemon-reload` and
`systemctl --user restart coda`.

## Database location

`coda.db` is at `/home/redbean/code/coda/coda.db` (set by `CODA_DB` in the service file). It is a
SQLite WAL-mode database on the nvme. It holds only MBIDs and coda's own decisions — no audio
metadata, no `owned` column. All metadata comes from the MusicBrainz replica at query time; all
ownership from beets' `library.db`.

MusicBrainz comes from `musicbrainz_db` on `mb-mirror` over Tailscale, as the `coda` role
(`CODA_MB_URL`). If MusicBrainz-backed pages fail, check `/api/health` for the connection error,
then `tailscale status`. A wrong password also shows there, not at start-up. `/api/replica`
reports the mirror's last replication date. After a MusicBrainz schema
upgrade on the mirror, re-run `crates/coda-mb/mirror-setup.sql`. See
[ADR 0011](adr/0011-musicbrainz-from-mb-mirror.md).

Do not put `coda.db` on the ZFS kura pool. That pool sits on the Thunderbolt enclosure throwing
~3k correctable PCIe errors/day with mirror-0 at 98.9% full.

## beets library.db journal mode

coda reads beets' `library.db` read-only and never changes it. In beets' default
`journal_mode=delete`, a betanin import commit blocks coda's ownership checks. WAL mode removes
that blocking (ADR 0005). It was enabled on this host on 2026-10-11.

    scripts/beets-wal.sh status                 # print the mode
    scripts/beets-wal.sh enable                 # back up, check the copy, switch to WAL
    scripts/beets-wal.sh disable                # back to delete; stop betanin first

The path defaults to `$CODA_BEETS_DB`, then `~/.config/beets/library.db`; pass another as the
second argument. Run `enable` while no import is running. coda-server logs the mode at start-up.

In WAL mode, back up the library with `sqlite3 library.db ".backup <dest>"`. A `cp` of
`library.db` alone misses commits still in `library.db-wal`.

## Pausing acquisition

To pause everything without stopping the service, disable every watch via the API:

    curl -s -b coda_session=<token> http://127.0.0.1:8770/api/watches \
      | jq '.[] | .id'

Then PATCH each id to `enabled: false` once the API supports it (M3+). Until then, stop the
service:

    systemctl --user stop coda

The job queue persists in `coda.db`. Pending and in-progress jobs resume exactly where they left
off when the service restarts. Nothing re-derives intent from scratch; the `grab` rows record what
was already enqueued, so no album can be re-requested after restart.

## Importer hand-off

coda imports each finished grab itself with `scripts/beets-import.sh`, the `command` importer
(ADR 0007). The script runs `beet import` inside the `coda-beets` container, so it uses that
container's beets config and writes the main library with `move: yes`. It passes the release
coda matched (`--search-id`) and accepts it at any distance: coda has already checked the track
count and every length against that release. betanin itself no longer takes coda's grabs.

`.env` sets it (ADR 0008 keeps `command` out of the settings page):

    CODA_IMPORTER=command
    CODA_IMPORTER_COMMAND=/home/redbean/code/coda/scripts/beets-import.sh

The saved path map in `coda.db`, `/downloads:/slsk-downloads`, still applies: slskd reports
`/downloads/coda/<id>-<batch>`, and the container mounts that directory at `/slsk-downloads`.

The Imports page lists every hand-off and what became of it, read from the download folders and
beets on each load. It needs the downloads directory as coda sees it, set in `.env`:

    CODA_DOWNLOAD_DIR=/media/slsk/downloads

While that is unset or cannot be read, the page shows the reason instead of a list. Refused imports
can be sent again as another release, and leftover folders (already in beets, or with no audio
left) can be deleted through slskd, one at a time or all at once. A beets skip exits non-zero, so
the grab also shows under Activity → Needs attention. A duplicate skip (`duplicate_action: skip`,
keyed on albumartist and album) exits 0: the hand-off reads as accepted, the folder stays under
`/media/slsk/downloads/coda/`, and the album's `owned` flag in coda is the check.
`~/code/mochi/data/mochis/coda-beets/beets.log` has the detail.

An outage is not a refusal. When the container is down, `docker exec` fails or beets cannot reach
MusicBrainz, the script exits 75, the row stays Waiting, and coda tries again on every pass. A pass stops after
three outages in a row, so a long queue does not hold up download monitoring.

Each import runs inside the monitor's pass, so a slow one (replaygain, cover art) delays the
next pass by up to `CODA_IMPORTER_TIMEOUT_SECS`, 600 s by default.

## Healthchecks integration

The job loop sends a fire-and-forget HTTP GET to `CODA_HC_PING_URL` on every iteration. Set it in
`.env`:

    CODA_HC_PING_URL=http://127.0.0.1:8000/ping/<your-check-uuid>

Configure the healthchecks check with:
- Period: 1 minute (the job loop ticks every 15 seconds when idle, faster when jobs run)
- Grace: 3 minutes

If the loop wedges (deadlock, blocking I/O on a stale connection), pings stop and the check fires
its alert after the grace period.

## Reaching the UI

coda binds to `127.0.0.1:8770`. There is no firewall on this host; a 0.0.0.0 bind would expose
the UI to the whole LAN, so the service file keeps it on loopback.

**Decision: use the existing Caddy reverse proxy.** The other services on this host (healthchecks,
glance, parcels) follow the same loopback-bind convention and are fronted by Caddy with automatic
HTTPS. Add a block to the Caddyfile:

    coda.mochi.tail {
        reverse_proxy 127.0.0.1:8770
    }

Replace `coda.mochi.tail` with the actual hostname or Tailscale MagicDNS name for this host. Caddy
obtains a certificate automatically for Tailscale domains via the Tailscale Caddy module.

If Caddy is not yet configured, the fallback is direct Tailscale access: on mochi, run:

    tailscale serve https:8770 / http://127.0.0.1:8770

This exposes `https://<mochi-tailscale-hostname>:8770` to the tailnet without any proxy config.

For temporary development on a trusted tailnet, `--no-auth` disables the session check. Keep the
server bound to loopback so Tailscale Serve remains the only remote path:

    cargo run -p coda-server -- --no-auth --bind 127.0.0.1:8770

## Deploys

`coda-deploy.timer` runs `scripts/deploy.sh` every 2 minutes. When `origin/main` has moved, the
script fast-forwards the main checkout, runs `scripts/test-migration.sh` if the new commits add a
migration, builds the UI and the release binary, and restarts coda. A merged PR is live within a
few minutes.

The script skips the run, and leaves the server alone, when:

- the main checkout is on another branch or has uncommitted changes to tracked files;
- local `main` has diverged from `origin/main`;
- the migration test or a build fails. The commit is recorded in `target/deploy/failed` and not
  retried until `main` moves again. Delete that file to retry.

To deploy now or watch one run:

    systemctl --user start coda-deploy
    journalctl --user -u coda-deploy -f

To stop automatic deploys: `systemctl --user disable --now coda-deploy.timer`.

## Legacy stack (soularr, soulport, Lidarr)

coda replaced all three on 2026-11-25 (issue #24, M5 result in
`docs/acceptance/m5.md`), and they were removed from mochi's compose file on
2026-11-26. requestrr stays up for TV and movies; its music requests went with
Lidarr (issue #9).

Their data is archived in `~/code/mochi/data/_archive/2026-11-26-mochis/`.
Lidarr's monitored list is `lidarr-config/lidarr-final-2026-11-25.db` there.
To bring them back, restore their services from mochi's git history (commit
`749f262` has the last compose file with them) and point the volumes at the
archive.

## Installing the service

    scripts/install-service.sh

It links the units in `deploy/` into `~/.config/systemd/user`, enables lingering so they run with
nobody logged in, builds the release binary if there is none, and starts coda and the deploy
timer. Rerun it after changing a unit file. To verify:

    systemctl --user status coda coda-deploy.timer
    curl http://127.0.0.1:8770/api/health
