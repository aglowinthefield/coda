# ADR 0005: WAL mode on beets library.db is opt-in, run by the user

## Context

beets creates `library.db` in `journal_mode=delete`. In that mode a writer
takes an exclusive lock to commit, and every reader waits for it. betanin-slsk
writes the library with 12 parallel import jobs, and coda reads it at every
ownership decision. `docs/plan.md` lists `SQLITE_BUSY` on the ownership check
as the first symptom of this contention.

WAL mode lets readers run while a writer holds its transaction, and lets
betanin's own import jobs read while another one commits. It is a persistent
property of the database file, so setting it is a write to the user's beets
library. AGENTS.md says coda opens that file read-only and that any write,
pragmas included, is the user's call (issue #10).

The operator chose to enable it on this host, with the condition that other
users can do the same later without reconstructing the steps.

## Decision

1. WAL mode is recommended and opt-in. The user runs
   `scripts/beets-wal.sh enable [path]`. coda never sets the mode: the
   `BeetsLibrary` connection stays `read_only(true)` and issues only the bare
   `PRAGMA journal_mode` read.
2. `enable` takes an online backup first with `sqlite3 .backup` to
   `library.db.pre-wal-<timestamp>`, runs `PRAGMA quick_check` on the copy,
   and switches the mode only when the check returns `ok`. It is idempotent.
3. `disable` switches back to `delete`. `status` prints the current mode.
4. On start-up, coda-server logs the library's journal mode. When it is not
   `wal`, the log line names the script, so another user finds the option
   from coda's own output.

The script is a separate command, not a coda flag, so no coda code path can
reach a write to `library.db`.

## Consequences

- An exclusive writer no longer blocks an ownership check. Measured in
  `crates/coda-beets/tests/wal_mode.rs`: with a `BEGIN EXCLUSIVE` transaction
  open, two checks in WAL mode return in under 500 ms and see committed rows
  only. The same test with the library in `delete` mode fails with
  "database is locked" after 9.3 s (3 s busy timeout, two retries).
- `cp library.db` is no longer a complete backup. Recent commits can sit in
  `library.db-wal` until a checkpoint. Use `sqlite3 library.db ".backup <dest>"`.
  The operator's existing `cp` habit (the `library.db.pre-*` files) has to change.
- Every process that opens the library must run on the same host. WAL uses a
  shared-memory file (`library.db-shm`) and does not work over NFS or SMB.
  Docker bind mounts on a local filesystem are fine.
- The directory holding `library.db` must be writable by beets and betanin,
  because SQLite creates `-wal` and `-shm` beside the database.
- Switching back with `disable` needs every other connection closed, so betanin
  must be stopped first. `enable` needs only a brief exclusive lock; if an
  import holds one longer than 30 s, the script fails and leaves the library
  unchanged.

## Applied on this host

2026-10-11, with betanin and betanin-slsk idle:

    scripts/beets-wal.sh enable ~/.config/beets/library.db

Backup: `~/.config/beets/library.db.pre-wal-20261011-124159` (quick_check ok,
20,843 albums). Both betanin containers then read the library as uid 1000 and
reported `journal_mode=wal` with 20,843 albums. Rollback is
`scripts/beets-wal.sh disable` with betanin stopped.
