//! Schema guard: coda.db must never mirror an outside fact.
//!
//! Every column in every table must appear in ALLOWED_COLUMNS with a one-line
//! reason. An unlisted column fails the test, so adding a column that mirrors
//! MusicBrainz, beets or slskd state requires either justifying it here or
//! reading AGENTS.md ("Derived state lives at its source") and rethinking the
//! design.
//!
//! Categories this guard is designed to catch:
//!   owned / have / missing       — beets state; query beets at decision time
//!   artist / title / year / date — MB metadata; query MB at render time
//!   track lengths / file lists   — slskd response data; do not cache live state
//!   transfer progress / queue    — slskd poller state; keep it ephemeral

use coda_core::Store;
use sqlx::Row;
use uuid::Uuid;

/// Every column that belongs in coda.db, with a one-line reason.
///
/// To add a column to a migration: add it here first, justify it, then write
/// the migration. If the justification mentions MB, beets or slskd, read
/// AGENTS.md before committing.
const ALLOWED_COLUMNS: &[(&str, &str, &str)] = &[
    // ── watch ───────────────────────────────────────────────────────────────
    // Records what coda monitors. Only coda knows this; it is not in MB or beets.
    ("watch", "id", "coda pk"),
    ("watch", "kind", "watch type — coda's own decision"),
    (
        "watch",
        "mbid",
        "pointer to MB entity, not mirrored metadata",
    ),
    (
        "watch",
        "name",
        "display cache only; MB is authoritative (migration comment); accepted as a UI convenience for the watch-list page",
    ),
    ("watch", "enabled", "coda's own on/off toggle"),
    (
        "watch",
        "filters",
        "release-type filter config — coda's own preference",
    ),
    ("watch", "created_at", "coda-owned timestamp"),
    (
        "watch",
        "last_run_at",
        "coda scheduler state — when discovery last ran",
    ),
    // ── wanted ──────────────────────────────────────────────────────────────
    // What we want to acquire. Deliberately has NO artist, title, year or owned
    // column — those facts live in MB and beets respectively.
    ("wanted", "id", "coda pk"),
    (
        "wanted",
        "rg_mbid",
        "pointer to the MB release group, not mirrored metadata",
    ),
    (
        "wanted",
        "source_watch_id",
        "FK to watch — coda's own lineage record",
    ),
    (
        "wanted",
        "source",
        "how this item arrived (watch/manual/api/seed) — coda's own decision",
    ),
    (
        "wanted",
        "state",
        "acquisition state machine — coda's own progress",
    ),
    ("wanted", "priority", "coda's own queue priority"),
    ("wanted", "added_at", "coda-owned timestamp"),
    ("wanted", "state_changed_at", "coda-owned timestamp"),
    (
        "wanted",
        "last_searched_at",
        "coda scheduler state — when the last search ran",
    ),
    (
        "wanted",
        "search_attempts",
        "coda counter — how many searches have been issued",
    ),
    // ── attempt ─────────────────────────────────────────────────────────────
    // One search run against slskd. An append-only decision log.
    ("attempt", "id", "coda pk"),
    ("attempt", "wanted_id", "FK to wanted — coda's own linkage"),
    ("attempt", "started_at", "coda-owned timestamp"),
    ("attempt", "finished_at", "coda-owned timestamp"),
    (
        "attempt",
        "queries",
        "escalation queries coda issued — coda's own search log",
    ),
    (
        "attempt",
        "slskd_search_ids",
        "slskd search UUIDs coda minted — coda's own keys",
    ),
    (
        "attempt",
        "response_count",
        "aggregate coda measured at scoring time, not polled live",
    ),
    (
        "attempt",
        "file_count",
        "aggregate coda measured at scoring time, not polled live",
    ),
    ("attempt", "outcome", "coda's verdict on the attempt"),
    (
        "attempt",
        "reason",
        "why the attempt ended as it did — coda's decision record",
    ),
    // ── candidate ───────────────────────────────────────────────────────────
    // Every folder considered, including rejected ones. The anti-black-box table.
    ("candidate", "id", "coda pk"),
    (
        "candidate",
        "attempt_id",
        "FK to attempt — coda's own linkage",
    ),
    (
        "candidate",
        "username",
        "peer id needed to enqueue — captured at scoring time",
    ),
    (
        "candidate",
        "remote_folder",
        "peer path needed to enqueue — captured at scoring time",
    ),
    (
        "candidate",
        "files",
        "JSON snapshot of files seen during scoring — decision record, not a live slskd mirror",
    ),
    ("candidate", "score", "coda's computed score"),
    (
        "candidate",
        "score_breakdown",
        "per-component breakdown — coda's decision record",
    ),
    (
        "candidate",
        "reasons",
        "per-candidate reasons — coda's decision record",
    ),
    (
        "candidate",
        "matched_release_mbid",
        "which MB release the durations matched best — coda's own match result",
    ),
    (
        "candidate",
        "verdict",
        "coda's final verdict on the candidate",
    ),
    // ── grab ────────────────────────────────────────────────────────────────
    // What we enqueued. batch_id is our idempotency handle.
    ("grab", "id", "coda pk"),
    ("grab", "wanted_id", "FK to wanted — coda's own linkage"),
    (
        "grab",
        "candidate_id",
        "FK to candidate — coda's own linkage",
    ),
    (
        "grab",
        "batch_id",
        "UUID coda minted; slskd returns 409 on replay",
    ),
    (
        "grab",
        "destination",
        "coda-controlled download path — separates our events from soularr's",
    ),
    ("grab", "state", "coda's acquisition state machine"),
    ("grab", "enqueued_at", "coda-owned timestamp"),
    (
        "grab",
        "bytes_transferred",
        "progress counter for SSE feed and stall watchdog — polled from slskd, may lag 15 s by design",
    ),
    (
        "grab",
        "bytes_total",
        "total size for SSE feed — polled from slskd",
    ),
    (
        "grab",
        "last_progress_at",
        "stall anchor — coda's watchdog reference point (plan §Stage 5)",
    ),
    // ── handoff ─────────────────────────────────────────────────────────────
    // Records our POST to betanin. The UNIQUE on local_dir IS the idempotency lock.
    (
        "grab",
        "reason",
        "coda's own explanation of why a grab ended",
    ),
    (
        "grab",
        "album_dir",
        "hand-off target from a consumed event; the cursor moves past it, so it is the only copy",
    ),
    (
        "grab",
        "min_place_in_queue",
        "stall watchdog's last observation, compared to the next to detect an advancing queue",
    ),
    (
        "grab",
        "queue_progress_at",
        "stall watchdog anchor: when the queue position last dropped",
    ),
    ("grab", "finished_at", "coda-owned timestamp"),
    (
        "grab",
        "dismissed_at",
        "the user's own decision to clear it from Activity",
    ),
    ("handoff", "id", "coda pk"),
    ("handoff", "grab_id", "FK to grab — coda's own linkage"),
    (
        "handoff",
        "local_dir",
        "UNIQUE idempotency lock for the betanin POST",
    ),
    (
        "handoff",
        "betanin_status",
        "HTTP status from betanin — coda's record of its own POST",
    ),
    (
        "handoff",
        "betanin_body",
        "response body from betanin — coda's record of its own POST",
    ),
    ("handoff", "at", "coda-owned timestamp"),
    (
        "handoff",
        "importer",
        "which configured importer coda handed the folder to",
    ),
    (
        "handoff",
        "outcome",
        "coda's record of the importer's answer to its hand-off",
    ),
    (
        "handoff",
        "detail",
        "importer response or error, kept as the reason",
    ),
    (
        "handoff",
        "external_id",
        "importer's id for the job, for linking out",
    ),
    ("handoff", "finished_at", "coda-owned timestamp"),
    (
        "handoff",
        "release_mbid",
        "coda-owned decision: the release a person chose to import as",
    ),
    (
        "handoff",
        "duplicate_action",
        "coda-owned decision: keep or replace a same-named library album (ADR 0012)",
    ),
    // ── cursor ──────────────────────────────────────────────────────────────
    // Durable cursors, e.g. slskd event-log offset.
    ("cursor", "name", "cursor name pk"),
    (
        "cursor",
        "value",
        "cursor value — coda's own durable offset",
    ),
    // ── job ─────────────────────────────────────────────────────────────────
    // Background work queue. Not apalis: see plan §Stage 2.
    ("job", "id", "coda pk"),
    ("job", "kind", "job type — coda's own scheduler"),
    ("job", "payload", "job parameters — coda's own scheduler"),
    ("job", "status", "job lifecycle — coda's own scheduler"),
    (
        "job",
        "run_after",
        "scheduling timestamp — coda's own scheduler",
    ),
    ("job", "attempts", "retry counter — coda's own scheduler"),
    ("job", "locked_at", "lease timestamp — coda's own scheduler"),
    (
        "job",
        "last_error",
        "last error message — coda's own scheduler",
    ),
    ("job", "created_at", "coda-owned timestamp"),
    (
        "job",
        "claim_token",
        "compare-and-set token added by migration 0002",
    ),
    // ── wanted_state_history ────────────────────────────────────────────────
    ("wanted_state_history", "id", "surrogate pk"),
    (
        "wanted_state_history",
        "wanted_id",
        "fk to coda's wanted row",
    ),
    (
        "wanted_state_history",
        "from_state",
        "coda's lifecycle decision; NULL on the genesis row",
    ),
    (
        "wanted_state_history",
        "to_state",
        "coda's lifecycle decision",
    ),
    (
        "wanted_state_history",
        "reason",
        "why coda changed state — recorded nowhere else",
    ),
    ("wanted_state_history", "actor", "who made the change"),
    ("wanted_state_history", "at", "coda-owned timestamp"),
    // ── setting ─────────────────────────────────────────────────────────────
    ("setting", "key", "setting key pk — coda's own config"),
    ("setting", "value", "setting value — coda's own config"),
    // ── session ─────────────────────────────────────────────────────────────
    ("session", "token", "session token pk — coda's own auth"),
    ("session", "created_at", "coda-owned timestamp"),
    ("session", "expires_at", "session expiry — coda's own auth"),
];

#[tokio::test]
async fn no_column_mirrors_an_outside_fact() {
    let dir = std::env::temp_dir().join(format!("coda-schema-guard-{}", Uuid::new_v4()));
    std::fs::create_dir_all(&dir).unwrap();

    let store = Store::open(dir.join("coda.db"))
        .await
        .expect("Store::open failed");
    let pool = store.pool();

    // Enumerate all user tables, skipping sqlx's own migration tracking table.
    let tables: Vec<String> = sqlx::query_scalar(
        "SELECT name FROM sqlite_master \
         WHERE type = 'table' AND name NOT LIKE '\\_sqlx%' ESCAPE '\\' \
         ORDER BY name",
    )
    .fetch_all(pool)
    .await
    .expect("list tables");

    let allowed: std::collections::HashSet<(&str, &str)> =
        ALLOWED_COLUMNS.iter().map(|(t, c, _)| (*t, *c)).collect();

    let mut violations: Vec<String> = Vec::new();

    for table in &tables {
        let cols: Vec<String> = sqlx::query("SELECT name FROM pragma_table_info(?1)")
            .bind(table)
            .map(|row: sqlx::sqlite::SqliteRow| row.get::<String, _>("name"))
            .fetch_all(pool)
            .await
            .expect("pragma_table_info");

        for col in &cols {
            if !allowed.contains(&(table.as_str(), col.as_str())) {
                violations.push(format!("{table}.{col}"));
            }
        }
    }

    assert!(
        violations.is_empty(),
        "\
Columns not in the ALLOWED_COLUMNS allowlist in tests/schema_guard.rs:\n\
  {}\n\
\n\
Before adding a column, read AGENTS.md (\"Derived state lives at its source\") \
and docs/plan.md §Stage 2. Columns that mirror MusicBrainz metadata, beets \
ownership state, or live slskd state belong in those systems, not here. \
If the column is genuinely coda-owned, add it to ALLOWED_COLUMNS with a \
one-line reason.",
        violations.join(", ")
    );
}
