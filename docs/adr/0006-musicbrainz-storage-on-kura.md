# MusicBrainz mirror storage on kura

Superseded by [ADR 0011](0011-musicbrainz-from-mb-mirror.md): coda no longer hosts a replica.

On 2026-10-14, move the reproducible MusicBrainz replica to `/kura/coda/pgdata`
and its dumps and resumable import state to `/kura/coda/mb` to recover about
51 GiB of NVMe space. Kura is online with no known ZFS data errors and 3.6 TiB
available; the earlier plan required NVMe when the pool had little free space
and the Thunderbolt enclosure was reporting PCIe errors.

Use explicit bind mounts with automatic directory creation disabled. Mount kura
and provision both directories before starting Postgres.

Keep the existing Postgres settings and read-only dump mount. `coda.db` and its backups remain on
NVMe because they hold coda's own decisions; the MB mirror can be rebuilt.

The migration stops Postgres, copies its data with ownership and permissions
preserved, and compares every file before starting from the new location.
Remove the NVMe copies only after the live tests pass. A future move follows
the same procedure in reverse.

Disk latency and enclosure availability now
affect metadata queries; this move does not establish that the historical PCIe
issue is resolved.
