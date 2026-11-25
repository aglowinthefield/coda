# coda operations runbook

## Service management

coda runs as a systemd user service, so no command needs sudo:

    systemctl --user start coda
    systemctl --user stop coda
    systemctl --user restart coda
    systemctl --user status coda

The service restarts automatically on failure (`Restart=on-failure`, 5-second delay). A crash
caused by a locked database or a lost MusicBrainz connection recovers without intervention.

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
(`CODA_MB_URL`). If MusicBrainz-backed pages fail, check `tailscale status` and
`/api/replica`, which reports the mirror's last replication date. After a MusicBrainz schema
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

On this host coda hands finished albums to `betanin-slsk`, the betanin soulport uses. It
imports into the main beets library with `move: yes`. The settings live in `coda.db` (saved
from Settings → Importer, ADR 0008), not in `.env`:

- kind `betanin`, URL `http://127.0.0.1:9394` (the container's published port)
- API key: betanin-slsk's key, the same value as `BETANIN_API_KEY` in the soulport container
- path map `/downloads:/slsk-downloads`. slskd reports `/downloads/coda/<id>-<batch>`, and
  betanin mounts the same directory at `/slsk-downloads`.

soulport skips transfers that carry a batch id, so coda's grabs are imported only by coda.

betanin's POST only queues a job and returns `null`. A handoff row that says `accepted` with
`HTTP 200: null` means betanin took the folder, not that beets imported it. To check that it
landed, read the job's console in betanin (`GET /api/torrents/<id>/console/stdout`), the tail
of `~/docker/mochis/betanin-slsk/beets/beets.log`, or the album's `owned` flag in coda. beets
skips quietly in two cases. With `duplicate_action: skip` keyed on albumartist and album, a
second MusicBrainz release group with the same name as an owned album is logged as
`duplicate-skip`. A match weaker than `strong_rec_thresh` falls to `quiet_fallback: skip`. In
both cases the folder stays under `/media/slsk/downloads/coda/` and betanin shows the job as
COMPLETED.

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

## Cutover from soularr, soulport and Lidarr (M5, issue #24)

The order is fixed: stop soularr, then soulport, run coda alone for a week, then stop
Lidarr. Each step removes one thing coda has to replace, and each can be undone with
`docker compose start <name>` from `~/docker/mochis` until Lidarr goes.

### Gates, all of them before step 1

- `docs/acceptance/m5.md` has a PASS from `scripts/acceptance/m5_compare.py` over the
  full two-week window.
- coda hands off for real: `journalctl --user -u coda | grep 'monitor started'` shows
  `importer="betanin"` (or wrtag), not `"none"`, and
  `sqlite3 -readonly ~/var/coda/coda.db "select count(*) from handoff where outcome = 'accepted'"`
  is above zero, with those albums visible in beets.
- soulport ignores coda's folders (see the soulport note in `docs/acceptance/m5.md`).
  Otherwise both send the same album to betanin while they overlap.

### 1. Stop soularr

    cd ~/docker/mochis && docker compose stop soularr

Nothing new is enqueued for Lidarr's list from here on. soularr's transfers already queued
in slskd keep downloading, which is why soulport stays up for now.

### 2. Stop soulport, once soularr's transfers have drained

soularr's transfers have no batch id. Wait until none are still in flight:

    sqlite3 "file:/kura/slskd-app/data/transfers.db?mode=ro" \
      "select count(*) from Transfers where BatchId is null and Direction = 'Download'
       and Removed = 0 and State not like 'Completed%'"

When that is 0 and `docker logs --tail 5 soulport` shows only `no new completed downloads`:

    docker compose stop soulport

A soularr transfer that finishes after this is never imported. Hand it to betanin yourself
or delete it.

### 3. coda alone for a week

In that week, check daily that coda's grabs reach beets (`handoff.outcome`) and that the
coda page shows no stuck `downloaded` grabs. A problem here sends you back to step 1's
rollback: `docker compose start soularr soulport`.

### 4. Stop Lidarr

    sqlite3 -readonly ~/docker/mochis/lidarr/lidarr.db ".backup ~/var/coda/m5/lidarr-final.db"
    docker compose stop lidarr

Keep the backup: it is the only record of Lidarr's monitored list. requestrr is wired to
Lidarr, so music requests through it stop here (issue #9, `docs/plan.md` open question 1).

### Keeping them stopped

All three are `restart: unless-stopped`, so a stopped container stays stopped across
reboots, but the next `docker compose up -d` in `~/docker/mochis` starts it again. Once
the cutover holds, comment the services out of `docker-compose.yml` (or give them
`profiles: [legacy]`).

## Installing the service

    scripts/install-service.sh

It links the units in `deploy/` into `~/.config/systemd/user`, enables lingering so they run with
nobody logged in, builds the release binary if there is none, and starts coda and the deploy
timer. Rerun it after changing a unit file. To verify:

    systemctl --user status coda coda-deploy.timer
    curl http://127.0.0.1:8770/api/health
