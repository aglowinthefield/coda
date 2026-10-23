# coda operations runbook

## Service management

Start, stop, and restart with systemctl:

    sudo systemctl start coda
    sudo systemctl stop coda
    sudo systemctl restart coda
    systemctl status coda

The service restarts automatically on failure (`Restart=on-failure`, 5-second delay). A crash
caused by a locked database or a lost MusicBrainz connection recovers without intervention.

## Logs

All output goes to the systemd journal:

    journalctl -u coda -f            # follow live
    journalctl -u coda -n 200        # last 200 lines
    journalctl -u coda --since today

The log level is controlled by `RUST_LOG`. The default is `coda_server=info,warn`. To raise it:

    Environment=RUST_LOG=coda_server=debug,coda_core=debug,warn

Set that in `/etc/systemd/system/coda.service` under `[Service]`, then `systemctl daemon-reload`
and `systemctl restart coda`.

## Database location

`coda.db` is at `/home/redbean/var/coda/coda.db` (set by `CODA_DB` in the service file). It is a
SQLite WAL-mode database on the nvme. It holds only MBIDs and coda's own decisions — no audio
metadata, no `owned` column. All metadata comes from the MusicBrainz replica at query time; all
ownership from beets' `library.db`.

The MusicBrainz replica lives at `/kura/coda/pgdata`, with dumps and import state at
`/kura/coda/mb`. Mount kura before `docker compose up -d coda-mb` or running the
importer. See [ADR 0006](adr/0006-musicbrainz-storage-on-kura.md).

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

    sudo systemctl stop coda

The job queue persists in `coda.db`. Pending and in-progress jobs resume exactly where they left
off when the service restarts. Nothing re-derives intent from scratch; the `grab` rows record what
was already enqueued, so no album can be re-requested after restart.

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

## Building the release binary

After a code change, build and restart:

    cd /home/redbean/var/coda
    npm --prefix ui ci && npm --prefix ui run build
    cargo build --release -p coda-server
    sudo systemctl restart coda

The binary is at `target/release/coda-server`. The service reads it from that path on each start.

## Installing the service for the first time

    sudo cp /home/redbean/var/coda/deploy/coda.service /etc/systemd/system/coda.service
    # Edit WorkingDirectory and ExecStart if the checkout path differs.
    sudo systemctl daemon-reload
    sudo systemctl enable --now coda

To verify it came up:

    systemctl status coda
    curl http://127.0.0.1:8770/api/health
