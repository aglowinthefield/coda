# ADR 0007: The importer is pluggable; coda's boundary ends at hand-off to it

## Context

The plan (§Stage 5) had coda POST every finished album folder to betanin,
exactly as `soulport.py` does: `POST {betanin}/api/torrents/` with
`X-API-Key` and form `path=<parent dir>` + `name=<album dir>`. betanin is one
way to drive `beet import`. The operator may move to wrtag, and other users
run beets from a script or another web front end. Hard-wiring betanin would
put one importer's wire format into the schema (`handoff.betanin_status`,
`betanin_body`) and into the grab lifecycle.

What makes hand-off correct does not depend on the importer:

- the `handoff` row is inserted first, and its UNIQUE `local_dir` is the
  lock, so a restart never hands the same folder off twice;
- a row with no answer is retried by the next monitor pass;
- the folder is `localDirectoryName` verbatim, never rebuilt or normalised;
- a multi-disc album waits until every transfer in its batch is terminal,
  then the common parent goes, once;
- slskd's download directory is mapped to the importer's view of it.

## Decision

1. Hand-off goes through one trait, `Importer` in
   `crates/coda-server/src/importer.rs`, with one call: import this album
   folder, given its context (wanted id, release-group MBID, matched release
   MBID, artist and album names, slskd batch id). It answers `Accepted`
   (optional external id), `Failed` (the importer said no; kept for a person,
   who can retry), or `Retry` (the importer could not be reached; the next
   pass tries again).
2. Built-in kinds, chosen with `CODA_IMPORTER`:
   - `betanin`: soulport's contract unchanged.
   - `wrtag`: wrtagweb's `POST {url}/op/{copy|move|reflink}` with form
     `path=<absolute dir>` and `mbid=<release id>` when the scorer matched a
     release; the API key is the basic-auth password, as wrtagweb expects.
   - `command`: runs an executable with the folder as its argument and the
     context in `CODA_*` variables. Exit 0 is accepted, 75 (EX_TEMPFAIL) is
     retried, anything else fails with the stderr tail; it is killed after a
     timeout. This covers
     `wrtag move`, a `beet import` script, or anything else.
   - `webhook`: a JSON POST of the context.
   - `none` (the default): hand-off is off. Finished grabs wait as
     `downloaded` until an importer is configured.
3. Every handoff row records which importer took it (`handoff.importer`) and
   the generic outcome (`outcome`, `detail`, `external_id`, `finished_at`).
   Migration `20261026152831_grab_lifecycle.sql` adds these columns and
   backfills them from the old betanin ones, which stay for rows written
   before it (applied migrations are never edited).
4. The boundary is unchanged in substance: coda never imports, tags, renames
   or moves audio files, and never writes the library. Its job ends when the
   configured importer has the folder.

## Consequences

- Switching importer is a configuration change. Rows already handed off keep
  the name of the importer that took them.
- A refused hand-off is not retried on its own: the files are on disk and the
  next step is a judgement (fix the tags in the importer, or retry). The
  album page shows the importer's reason and a retry button.
- The `command` importer runs with coda's privileges. It is the operator's
  script; coda passes context only through arguments and environment, never
  through a shell.
