# ADR 0004: Lay code out so parallel PRs touch different files

## Context

Most cards run as parallel agent PRs, and they conflicted constantly. In the 60
days before this change, `coda-server/src/main.rs` (1,705 lines) changed in 24
commits and `coda-core/src/lib.rs` (1,758 lines) in 16. The conflicts came from
lists that every feature had to append to:

- the route chain in `build_app`;
- the `paths(...)` and `components(schemas(...))` lists on `ApiDoc`;
- the route list in the 401 coverage test;
- one `impl Store` block for every table, with all of its tests at the bottom;
- migration numbers, since two parallel PRs both pick the next `000N`.

## Decision

- **One module per feature.** `coda-server/src/routes/<feature>.rs` returns a
  `utoipa_axum::router::OpenApiRouter`. `routes!(handler, ...)` registers the
  route and its spec entry together, and utoipa collects the schemas a path
  references, so no central list of paths or schemas exists. `routes/mod.rs`
  merges the feature routers into `public()` and `protected()`.
- **The 401 test reads the spec.** It checks every operation in `protected()`'s
  spec, and pins `public()` to exactly health and login. A new documented route
  is covered without editing the test, and a route added to `public()` fails it.
- **`Store` is split by table.** `coda-core/src/store/<table>.rs` each holds an
  `impl Store` block and its tests. The public API is unchanged (re-exported
  from `lib.rs`).
- **New migrations use timestamp versions** (`YYYYMMDDHHMMSS_name.sql`, the
  default of `sqlx migrate add`). `0001`–`0004` keep their names. sqlx 0.9
  applies every version missing from `_sqlx_migrations` regardless of order
  (`Migrator::run_direct`), so two such migrations land safely in either merge
  order.
- **Generated files are regenerated, not merged.** `ui/openapi.json`,
  `ui/src/api-schema.d.ts` and `Cargo.lock` are outputs; on conflict, take
  either side and regenerate.

## Consequences

- **Positive:** a new endpoint touches its feature file only; a new feature adds
  one `.merge(...)` line. A new table adds one file under `store/`.
- **Positive:** the spec is unchanged by the move: `--dump-openapi` output is
  byte-identical before and after.
- utoipa moved from 5 to 6, because utoipa-axum 0.3 requires it (0.2 depends
  on the unmaintained `paste`). The spec output is identical under both.
- **Negative:** two timestamped migrations from parallel PRs can apply in a
  different order on different databases. Parallel cards must not write
  migrations that depend on each other; a dependent migration waits for its
  parent to merge.
- Still shared: `jobs.rs` (one match arm per job kind) and `AppState` fields.
  Both change rarely and conflict as one-line additions.
