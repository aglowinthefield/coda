# ADR 0003: Nightly coda.db backup with VACUUM INTO

## Context

`coda.db` is the only irreplaceable state in the system. The MusicBrainz replica
can be rebuilt from `mbdump.tar.bz2` in a few hours; beets owns the library;
slskd state is transient. If `coda.db` is lost, the watches, wanted list,
attempt history, and hand-off cursors are gone.

The host runs on a single nvme (ext4, 429 GB free). The ZFS mirror `kura` is on
an external Thunderbolt enclosure at 98.9% full with ~3k correctable PCIe
errors/day, so backups also belong on the nvme, with off-site replication left
to the host's existing backup tooling (restic to S3).

## Decision

A nightly job takes a snapshot with SQLite's `VACUUM INTO` and stores it in a
configurable directory with a `coda-YYYYMMDD_HHMMSS.db` filename. Old snapshots
are pruned by age (default 7 days). On success an optional healthchecks.io URL
is pinged.

`VACUUM INTO` was chosen over `cp` or filesystem snapshots because it produces a
compact, defragmented copy without locking the running database for more than a
brief moment. WAL mode means the live database continues uninterrupted.

## Consequences

- **Positive:** The snapshot is a single file that can be opened directly, moved
to another host, or inspected with `sqlite3` without any restore procedure.
- **Positive:** Retention and healthcheck are built-in; no external cron script
is required.
- **Negative:** `VACUUM INTO` requires enough free disk space for a second copy
of the database. At the time of writing `coda.db` is < 1 MB; even at M5 scale it
will be < 100 MB, so this is not a practical constraint on this host.
- **Negative:** The backup is local-only. Host-level replication (restic, rclone,
etc.) must still be configured separately.

## Verification performed

A test in `crates/coda-core/tests/backup_restore.rs` seeds a database with five
wanted items across two states, takes a snapshot, and asserts that opening the
snapshot read-only yields identical wanted counts. The snapshot header is also
checked for the SQLite magic bytes.

Run: `cargo test --test backup_restore -p coda-core`

## Configuration

| Variable | Default | Purpose |
|---|---|---|
| `CODA_BACKUP_DIR` | none | Where snapshots are written. If unset, backups are disabled. |
| `CODA_BACKUP_RETENTION_DAYS` | 7 | Snapshots older than this are deleted after a successful backup. |
| `CODA_HEALTHCHECK_URL` | none | Pinged with a GET after each successful backup. |

The first backup is scheduled for the next occurrence of 02:00 UTC. On success
the job reschedules itself for +24 hours.
