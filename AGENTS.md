# coda

A music acquisition manager: it decides what to want, finds it on Soulseek, grabs it,
and hands the finished folder to the configured importer (betanin, wrtag, or a command). Read `README.md` for the boundary and
`docs/plan.md` for the milestone your task belongs to before writing code.

## Philosophy

Design decisions here follow [Tom's philosophy](https://github.com/aglowinthefield/skills/blob/main/philosophy/PHILOSOPHY.md), also at `~/code/PHILOSOPHY.md` on mochi. Read it before adding a module, a seam with another project, a loop, a schema change or a test strategy. A `## Departures` section in this file lists where this repo breaks it on purpose.

## The boundary

coda's job ends when it hands a directory to the configured importer (betanin, wrtag,
or a command; ADR 0007). coda never writes the library itself. beets owns it, so coda
reads audio metadata and ownership from the MusicBrainz replica and beets' `library.db`,
at the moment of each decision, every time.

- **Derived state lives at its source.** Any fact derivable from MB, beets or slskd is
  queried, never stored: `coda.db` holds MBIDs and coda's own decisions only. A cached
  copy is a stale window, and a stale window caused 243 GiB of duplicate downloads.
  Rules like "no `owned` column" follow from this; a new column that mirrors an outside
  fact is the same bug.
- **Metadata reaches the API through batched hydration**: one MB query and one beets
  query per page, keyed by MBID arrays.
- **Every rejection carries a reason.** Candidates are scored and stored with their
  verdict and reasons, accepted ones included. The only hard filters are structural:
  no audio, a track count outside every release's, or track lengths that fit no
  release. Missing data never rejects.
- **slskd is read-only until M4.** Searches, responses and directory browsing are
  fine; enqueue, cancel and delete calls belong to M4 cards only.
- **beets' `library.db` is opened read-only.** Anything that writes to it, including
  pragmas, is the user's call.

## Verification

The live tests (`crates/*/tests/real_*.rs`) run against the real replica and the real
beets library, and fail when either is unreachable. `.env` in the main checkout
supplies the connection; worktrees find it by upward search. A live-test failure is a
signal to fix the connection, and the only sanctioned skip is `CODA_SKIP_LIVE=1`
set by the user.

Assert on **values**, not counts. ADR 0002 records a join onto an empty table that
passed every count-based test while returning NULL for every row. When you change a
query, re-run `EXPLAIN ANALYZE` on it after the change and keep new query shapes
under 100 ms against the replica.

Done means `cargo fmt`, `cargo clippy --workspace --all-targets` with zero warnings,
and `cargo test --workspace` green, with the acceptance proof from the card or
`docs/plan.md` §Verification shown in your hand-off.

## Layout

Parallel PRs are the norm, so code is laid out so they touch different files
(ADR 0004):

- An endpoint lives in `coda-server/src/routes/<feature>.rs`, registered with
  `routes!(...)` in that module's `router()`. Don't add central lists.
- `Store` queries live in `coda-core/src/store/<table>.rs`, tests alongside.
- `ui/openapi.json`, `ui/src/api-schema.d.ts` and `Cargo.lock` are generated.
  Resolve a conflict in them by regenerating (`coda-server --dump-openapi >
  ui/openapi.json && npm --prefix ui run generate`, `cargo check`), never by
  hand.

## Migrations

- **Name new migrations with a timestamp** (`sqlx migrate add <name>`, giving
  `YYYYMMDDHHMMSS_<name>.sql`), so parallel PRs cannot collide on a number.
- **Never edit an applied migration.** sqlx checksums every migration; changing one
  that has already run causes a start-up failure. Fix forward with a new migration.
- **Before any deploy that includes a new migration, run `scripts/test-migration.sh`.**
  It copies the production `coda.db`, applies pending migrations, and runs smoke
  checks. A failure there is a blocker, not a warning.

## Records

- At session start and after a PR merges, run
  `python3 scripts/clean-worktrees.py --apply` from the main checkout.
  It removes only clean worktrees merged into local
  `main`, preserving locked worktrees and those with active processes or local changes.
  Update local `main` before cleanup when it is behind. Use `git worktree lock` for
  an idle worktree that must stay available. Keep worktrees under `.worktrees/` or
  `.claude/worktrees/`; both directories are ignored.

- Decisions with a lasting "why" become an ADR in `docs/adr/`, numbered in sequence.
- Work is tracked in Bakery (the board for this repo) and GitHub issues on
  `aglowinthefield/coda`. PRs say `Closes #<n>`.
- Comments explain *why*, at the density of the surrounding code: the gotcha, the
  measurement, the rejected alternative.
