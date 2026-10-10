//! coda's own state.
//!
//! Holds only what no other system knows: what we watch, what we want, and what
//! we did about it. Metadata lives in the MusicBrainz replica and ownership
//! lives in beets; neither is mirrored here.
//!
//! Unlike the beets library — which coda opens read-only and deliberately does
//! not reconfigure — this database is ours, so it runs in WAL mode.

use std::path::Path;
use std::sync::Arc;

use sqlx::sqlite::{SqliteConnectOptions, SqliteJournalMode, SqlitePoolOptions};
use sqlx::{Row, SqlitePool};

pub mod backup;
pub mod clock;
pub mod disk_space;
pub mod job;
pub mod path;
pub mod pipeline;

use clock::{Clock, SystemClock, to_iso};

/// The `setting` table key for the global acquisition kill switch.
///
/// When the stored value is `"true"`, `WriteGate::try_acquire` in `coda-slskd`
/// refuses to issue any write call to slskd. Search sweeps also check this key
/// via `WriteGate::is_paused` before submitting jobs.
pub const ACQUISITION_PAUSED_KEY: &str = "acquisition.paused";

#[derive(Debug, thiserror::Error)]
pub enum Error {
    #[error(transparent)]
    Sqlx(#[from] sqlx::Error),
    #[error(transparent)]
    Migrate(#[from] sqlx::migrate::MigrateError),
    /// Raised when set_wanted_state is called with a transition not in the
    /// explicit table. The DB CHECK is a last resort; this is the real guard.
    #[error("illegal wanted state transition: {from:?} → {to:?}")]
    IllegalTransition { from: WantedState, to: WantedState },
    /// The wanted item does not exist (id was wrong or row was deleted).
    #[error("wanted item {0} not found")]
    WantedNotFound(i64),
}

// ─────────────────────────────────────────────────── WantedState ────────────

/// Every value the `wanted.state` column is allowed to hold.
///
/// Converting to/from the DB string is via `as_str` / `parse`; the exhaustive
/// match in `parse` means adding a ninth value here forces a compile error on
/// every switch that forgot to handle it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WantedState {
    Wanted,
    Searching,
    Candidates,
    Grabbing,
    HandedOff,
    Owned,
    Unavailable,
    Paused,
}

impl WantedState {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Wanted => "wanted",
            Self::Searching => "searching",
            Self::Candidates => "candidates",
            Self::Grabbing => "grabbing",
            Self::HandedOff => "handed_off",
            Self::Owned => "owned",
            Self::Unavailable => "unavailable",
            Self::Paused => "paused",
        }
    }

    pub fn parse(s: &str) -> Option<Self> {
        match s {
            "wanted" => Some(Self::Wanted),
            "searching" => Some(Self::Searching),
            "candidates" => Some(Self::Candidates),
            "grabbing" => Some(Self::Grabbing),
            "handed_off" => Some(Self::HandedOff),
            "owned" => Some(Self::Owned),
            "unavailable" => Some(Self::Unavailable),
            "paused" => Some(Self::Paused),
            _ => None,
        }
    }

    /// Every legal (from, to) pair. This is the single source of truth; the DB
    /// CHECK constraint is only a last resort against direct SQL writes.
    ///
    /// Design notes (one line per edge, grouped by from-state):
    /// - Paused is reachable from any active state (wanted/searching/candidates/
    ///   grabbing); it always unpauses back to `wanted` because the previous
    ///   state is not stored.
    /// - `owned` is reachable from `wanted` (pre-search ownership check) and
    ///   from `handed_off` (betanin confirmed import).
    /// - `handed_off → wanted` covers the betanin-rejected / re-search path.
    fn is_valid_transition(from: WantedState, to: WantedState) -> bool {
        matches!(
            (from, to),
            // ── from wanted ─────────────────────────────────────────────────
            (Self::Wanted,     Self::Searching)   // search initiated
            | (Self::Wanted,   Self::Owned)        // pre-search ownership check
            | (Self::Wanted,   Self::Unavailable)  // immediate no-results
            | (Self::Wanted,   Self::Paused)       // user pauses
            // ── from searching ──────────────────────────────────────────────
            | (Self::Searching, Self::Candidates)  // search returned results
            | (Self::Searching, Self::Unavailable) // all escalations exhausted
            | (Self::Searching, Self::Wanted)      // error / timeout, back to queue
            | (Self::Searching, Self::Paused)      // user pauses
            // ── from candidates ─────────────────────────────────────────────
            | (Self::Candidates, Self::Grabbing)   // auto-grab or manual-grab
            | (Self::Candidates, Self::Unavailable)// all candidates rejected
            | (Self::Candidates, Self::Wanted)     // rejected, reset for retry
            | (Self::Candidates, Self::Paused)     // user pauses
            // ── from grabbing ────────────────────────────────────────────────
            | (Self::Grabbing, Self::HandedOff)    // download complete, betanin posted
            | (Self::Grabbing, Self::Candidates)   // stall re-source: more candidates
            | (Self::Grabbing, Self::Wanted)       // stall, all candidates tried
            | (Self::Grabbing, Self::Unavailable)  // stall, max attempts reached
            | (Self::Grabbing, Self::Paused)       // user pauses
            // ── from handed_off ──────────────────────────────────────────────
            | (Self::HandedOff, Self::Owned)       // betanin confirmed import
            | (Self::HandedOff, Self::Wanted)      // betanin rejected, re-search
            // ── from owned ───────────────────────────────────────────────────
            | (Self::Owned, Self::Wanted)          // user resets to re-acquire
            // ── from unavailable ─────────────────────────────────────────────
            | (Self::Unavailable, Self::Wanted)    // user resets
            // ── from paused ──────────────────────────────────────────────────
            | (Self::Paused, Self::Wanted) // user unpauses
        )
    }
}

// ─────────────────────────────────────────────── supporting types ────────────

/// What a watch follows. The string forms match the `kind` CHECK constraint.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WatchKind {
    Label,
    Series,
    Artist,
    ReleaseGroup,
}

impl WatchKind {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Label => "label",
            Self::Series => "series",
            Self::Artist => "artist",
            Self::ReleaseGroup => "release_group",
        }
    }

    pub fn parse(s: &str) -> Option<Self> {
        match s {
            "label" => Some(Self::Label),
            "series" => Some(Self::Series),
            "artist" => Some(Self::Artist),
            "release_group" => Some(Self::ReleaseGroup),
            _ => None,
        }
    }
}

/// How a wanted item came to be. Kept because "why is this in my list?" is a
/// question the UI must be able to answer.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WantedSource {
    Watch,
    Manual,
    Api,
    Seed,
}

impl WantedSource {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Watch => "watch",
            Self::Manual => "manual",
            Self::Api => "api",
            Self::Seed => "seed",
        }
    }
}

#[derive(Debug, Clone)]
pub struct Watch {
    pub id: i64,
    pub kind: String,
    pub mbid: String,
    pub name: String,
    pub enabled: bool,
    /// JSON. For label watches these are the fork's enum integers, mapped to
    /// MusicBrainz type names at query time by `coda_mb::TypeFilter`.
    pub filters: String,
    pub last_run_at: Option<String>,
}

#[derive(Debug, Clone)]
pub struct WantedItem {
    pub id: i64,
    pub rg_mbid: String,
    pub source: String,
    pub state: String,
    pub priority: i64,
    pub added_at: String,
}

/// One row from `wanted_state_history`. `from_state` is None only for the
/// initial "added as wanted" row; all transitions have both states.
#[derive(Debug, Clone)]
pub struct WantedStateHistoryRow {
    pub id: i64,
    pub wanted_id: i64,
    pub from_state: Option<String>,
    pub to_state: String,
    pub reason: String,
    pub actor: String,
    pub at: String,
}

// ──────────────────────────────────────────────────────────── Store ──────────

#[derive(Clone)]
pub struct Store {
    pool: SqlitePool,
    clock: Arc<dyn Clock>,
}

impl Store {
    /// Open (creating if absent) and migrate with the system clock.
    pub async fn open(path: impl AsRef<Path>) -> Result<Self, Error> {
        Self::open_with_clock(path, Arc::new(SystemClock)).await
    }

    /// Open with an explicit clock. Tests use this to control time.
    pub async fn open_with_clock(
        path: impl AsRef<Path>,
        clock: Arc<dyn Clock>,
    ) -> Result<Self, Error> {
        let opts = SqliteConnectOptions::new()
            .filename(path.as_ref())
            .create_if_missing(true)
            .journal_mode(SqliteJournalMode::Wal)
            .busy_timeout(std::time::Duration::from_secs(5))
            .foreign_keys(true);

        let pool = SqlitePoolOptions::new()
            .max_connections(5)
            .connect_with(opts)
            .await?;

        sqlx::migrate!("./migrations").run(&pool).await?;
        Ok(Self { pool, clock })
    }

    pub fn pool(&self) -> &SqlitePool {
        &self.pool
    }

    pub fn clock(&self) -> &dyn Clock {
        &*self.clock
    }

    pub fn now_iso(&self) -> String {
        to_iso(self.clock.now())
    }

    // ---------------------------------------------------------------- watches

    /// Insert or update a watch, keyed on (kind, mbid). Returns its id.
    pub async fn upsert_watch(
        &self,
        kind: WatchKind,
        mbid: &str,
        name: &str,
        filters: &str,
    ) -> Result<i64, Error> {
        let now = self.now_iso();
        let row = sqlx::query(
            "INSERT INTO watch (kind, mbid, name, filters, created_at)
             VALUES (?1, ?2, ?3, ?4, ?5)
             ON CONFLICT (kind, mbid) DO UPDATE SET name = ?3, filters = ?4
             RETURNING id",
        )
        .bind(kind.as_str())
        .bind(mbid)
        .bind(name)
        .bind(filters)
        .bind(&now)
        .fetch_one(&self.pool)
        .await?;
        Ok(row.get(0))
    }

    pub async fn list_watches(&self) -> Result<Vec<Watch>, Error> {
        let rows = sqlx::query(
            "SELECT id, kind, mbid, name, enabled, filters, last_run_at
             FROM watch ORDER BY kind, name",
        )
        .fetch_all(&self.pool)
        .await?;

        Ok(rows
            .into_iter()
            .map(|r| Watch {
                id: r.get("id"),
                kind: r.get("kind"),
                mbid: r.get("mbid"),
                name: r.get("name"),
                enabled: r.get::<i64, _>("enabled") != 0,
                filters: r.get("filters"),
                last_run_at: r.get("last_run_at"),
            })
            .collect())
    }

    /// Number of currently tracked wanted items for each watch.
    ///
    /// This is coda state rather than MusicBrainz metadata, so it can be
    /// collected for the entire watches page in one SQLite query.
    pub async fn count_wanted_by_watch(
        &self,
    ) -> Result<std::collections::HashMap<i64, i64>, Error> {
        let rows = sqlx::query(
            "SELECT source_watch_id, count(*) AS n
             FROM wanted
             WHERE source_watch_id IS NOT NULL
             GROUP BY source_watch_id",
        )
        .fetch_all(&self.pool)
        .await?;
        Ok(rows
            .into_iter()
            .map(|r| (r.get("source_watch_id"), r.get("n")))
            .collect())
    }

    /// Delete a watch by id. Returns true when a row was removed.
    ///
    /// Wanted items that came from this watch keep their data; their
    /// `source_watch_id` is set to NULL by the FK's ON DELETE SET NULL rule.
    pub async fn delete_watch(&self, id: i64) -> Result<bool, Error> {
        let res = sqlx::query("DELETE FROM watch WHERE id = ?1")
            .bind(id)
            .execute(&self.pool)
            .await?;
        Ok(res.rows_affected() > 0)
    }

    pub async fn mark_watch_run(&self, watch_id: i64) -> Result<(), Error> {
        let now = self.now_iso();
        sqlx::query("UPDATE watch SET last_run_at = ?2 WHERE id = ?1")
            .bind(watch_id)
            .bind(&now)
            .execute(&self.pool)
            .await?;
        Ok(())
    }

    // ----------------------------------------------------------------- wanted

    /// Add a wanted item if it is not already tracked. Appends a genesis row
    /// to `wanted_state_history` (from_state = NULL) so the full lifecycle is
    /// visible from day one.
    ///
    /// Returns true when a row was created. Existing rows are left untouched:
    /// re-running discovery must never reset state or lose a grab in flight.
    pub async fn add_wanted(
        &self,
        rg_mbid: &str,
        source: WantedSource,
        source_watch_id: Option<i64>,
    ) -> Result<bool, Error> {
        let now = self.now_iso();
        let mut tx = self.pool.begin().await?;

        let res = sqlx::query(
            "INSERT INTO wanted (rg_mbid, source, source_watch_id, added_at, state_changed_at)
             VALUES (?1, ?2, ?3, ?4, ?4)
             ON CONFLICT (rg_mbid) DO NOTHING",
        )
        .bind(rg_mbid)
        .bind(source.as_str())
        .bind(source_watch_id)
        .bind(&now)
        .execute(&mut *tx)
        .await?;

        if res.rows_affected() > 0 {
            let id: i64 = sqlx::query_scalar("SELECT last_insert_rowid()")
                .fetch_one(&mut *tx)
                .await?;

            sqlx::query(
                "INSERT INTO wanted_state_history
                     (wanted_id, from_state, to_state, reason, actor, at)
                 VALUES (?1, NULL, 'wanted', ?2, ?3, ?4)",
            )
            .bind(id)
            .bind(source.as_str())
            .bind("discovery")
            .bind(&now)
            .execute(&mut *tx)
            .await?;

            tx.commit().await?;
            Ok(true)
        } else {
            tx.rollback().await?;
            Ok(false)
        }
    }

    /// Wanted items in a given state, highest priority first.
    pub async fn list_wanted(&self, state: &str, limit: i64) -> Result<Vec<WantedItem>, Error> {
        let rows = sqlx::query(
            "SELECT id, rg_mbid, source, state, priority, added_at
             FROM wanted WHERE state = ?1
             ORDER BY priority DESC, added_at
             LIMIT ?2",
        )
        .bind(state)
        .bind(limit)
        .fetch_all(&self.pool)
        .await?;

        Ok(rows
            .into_iter()
            .map(|r| WantedItem {
                id: r.get("id"),
                rg_mbid: r.get("rg_mbid"),
                source: r.get("source"),
                state: r.get("state"),
                priority: r.get("priority"),
                added_at: r.get("added_at"),
            })
            .collect())
    }

    pub async fn count_wanted_by_state(&self) -> Result<Vec<(String, i64)>, Error> {
        let rows =
            sqlx::query("SELECT state, count(*) AS n FROM wanted GROUP BY state ORDER BY n DESC")
                .fetch_all(&self.pool)
                .await?;
        Ok(rows
            .into_iter()
            .map(|r| (r.get("state"), r.get("n")))
            .collect())
    }

    /// Count search attempts started in the last hour.
    ///
    /// Used by `GET /api/status` to show the search budget burn rate. Derived
    /// from the `attempt` table at request time — no counter to go stale.
    pub async fn searches_last_hour(&self) -> Result<i64, Error> {
        sqlx::query_scalar(
            "SELECT count(*) FROM attempt
             WHERE started_at > strftime('%Y-%m-%dT%H:%M:%fZ','now','-1 hour')",
        )
        .fetch_one(&self.pool)
        .await
        .map_err(Into::into)
    }

    /// Move a wanted item to a new state, recording the reason and actor.
    ///
    /// This is the ONLY writer of `wanted.state`. Every caller — discovery,
    /// the search loop, the grab watchdog, the stall watchdog, and the user API
    /// — must go through here. The transition table in `WantedState` is the
    /// enforcement point; the DB CHECK is a last-resort guard against direct
    /// SQL writes.
    ///
    /// On success, a row is appended to `wanted_state_history` before the
    /// column is updated, so the history is always at least as current as the
    /// state column.
    pub async fn set_wanted_state(
        &self,
        id: i64,
        to: WantedState,
        reason: &str,
        actor: &str,
    ) -> Result<(), Error> {
        let now = self.now_iso();
        let mut tx = self.pool.begin().await?;

        // Read the current state inside the transaction so the check and the
        // write are a single unit (SQLite serialises all writers).
        let current_str: Option<String> =
            sqlx::query_scalar("SELECT state FROM wanted WHERE id = ?1")
                .bind(id)
                .fetch_optional(&mut *tx)
                .await?;

        let current_str = current_str.ok_or(Error::WantedNotFound(id))?;

        // The DB CHECK guarantees the stored value is one we know; unwrap is safe.
        let from = WantedState::parse(&current_str).unwrap_or_else(|| {
            panic!("wanted.state {current_str:?} in DB is not a known WantedState value");
        });

        if !WantedState::is_valid_transition(from, to) {
            return Err(Error::IllegalTransition { from, to });
        }

        sqlx::query(
            "INSERT INTO wanted_state_history
                 (wanted_id, from_state, to_state, reason, actor, at)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
        )
        .bind(id)
        .bind(from.as_str())
        .bind(to.as_str())
        .bind(reason)
        .bind(actor)
        .bind(&now)
        .execute(&mut *tx)
        .await?;

        sqlx::query(
            "UPDATE wanted
                SET state = ?2, state_changed_at = ?3
              WHERE id = ?1",
        )
        .bind(id)
        .bind(to.as_str())
        .bind(&now)
        .execute(&mut *tx)
        .await?;

        tx.commit().await?;
        Ok(())
    }

    // ----------------------------------------------------------- disk-space guard

    /// Minimum free bytes to keep on the download volume.
    ///
    /// Reads `grab.disk_floor_bytes` from the setting table; falls back to
    /// [`disk_space::DISK_FLOOR_DEFAULT`] (50 GiB) when the key is absent or
    /// the stored value is not a valid u64.
    pub async fn disk_floor_bytes(&self) -> Result<u64, Error> {
        let v: Option<String> = sqlx::query_scalar("SELECT value FROM setting WHERE key = ?1")
            .bind(disk_space::DISK_FLOOR_KEY)
            .fetch_optional(&self.pool)
            .await?;
        Ok(v.and_then(|s| s.parse().ok())
            .unwrap_or(disk_space::DISK_FLOOR_DEFAULT))
    }

    /// Whether auto-grab is currently paused, and why.
    ///
    /// Returns `None` when auto-grab is running normally, `Some(reason)` when
    /// it has been paused (typically by the disk-space guard).
    pub async fn auto_paused_reason(&self) -> Result<Option<String>, Error> {
        let v: Option<String> = sqlx::query_scalar("SELECT value FROM setting WHERE key = ?1")
            .bind(disk_space::AUTO_PAUSED_KEY)
            .fetch_optional(&self.pool)
            .await?;
        Ok(v)
    }

    /// Pause auto-grab, recording `reason` so the UI can show why.
    ///
    /// Idempotent: calling it twice with different reasons updates the reason.
    pub async fn set_auto_paused(&self, reason: &str) -> Result<(), Error> {
        sqlx::query(
            "INSERT INTO setting (key, value) VALUES (?1, ?2)
             ON CONFLICT (key) DO UPDATE SET value = ?2",
        )
        .bind(disk_space::AUTO_PAUSED_KEY)
        .bind(reason)
        .execute(&self.pool)
        .await?;
        Ok(())
    }

    /// Resume auto-grab by removing the pause flag.
    pub async fn clear_auto_paused(&self) -> Result<(), Error> {
        sqlx::query("DELETE FROM setting WHERE key = ?1")
            .bind(disk_space::AUTO_PAUSED_KEY)
            .execute(&self.pool)
            .await?;
        Ok(())
    }

    // ---------------------------------------------------------------- attempt

    /// Start a search attempt for a wanted item.
    pub async fn add_attempt(&self, wanted_id: i64, started_at: &str) -> Result<i64, Error> {
        let row = sqlx::query(
            "INSERT INTO attempt (wanted_id, started_at, queries, slskd_search_ids)
             VALUES (?1, ?2, '[]', '[]')
             RETURNING id",
        )
        .bind(wanted_id)
        .bind(started_at)
        .fetch_one(&self.pool)
        .await?;
        Ok(row.get(0))
    }

    /// Close out an attempt with its outcome.
    pub async fn finish_attempt(
        &self,
        id: i64,
        finished_at: &str,
        outcome: &str,
        response_count: i64,
        file_count: i64,
    ) -> Result<(), Error> {
        sqlx::query(
            "UPDATE attempt
                SET finished_at = ?2,
                    outcome = ?3,
                    response_count = ?4,
                    file_count = ?5
              WHERE id = ?1",
        )
        .bind(id)
        .bind(finished_at)
        .bind(outcome)
        .bind(response_count)
        .bind(file_count)
        .execute(&self.pool)
        .await?;
        Ok(())
    }

    // -------------------------------------------------------------- candidate

    /// Record a candidate considered during an attempt.
    pub async fn add_candidate(
        &self,
        attempt_id: i64,
        username: &str,
        remote_folder: &str,
        files: &str,
        score: f64,
        verdict: &str,
    ) -> Result<i64, Error> {
        let row = sqlx::query(
            "INSERT INTO candidate
                (attempt_id, username, remote_folder, files, score, verdict)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6)
             RETURNING id",
        )
        .bind(attempt_id)
        .bind(username)
        .bind(remote_folder)
        .bind(files)
        .bind(score)
        .bind(verdict)
        .fetch_one(&self.pool)
        .await?;
        Ok(row.get(0))
    }

    // ------------------------------------------------------------------ prune

    /// Apply the retention rule: keep the latest attempt per wanted item and
    /// any attempt that led to a grab. Delete everything else older than the
    /// configured retention period (default 30 days).
    ///
    /// Returns the number of attempt rows deleted (candidates cascade).
    pub async fn prune_old_attempts(&self) -> Result<u64, Error> {
        let days: String = sqlx::query_scalar(
            "SELECT COALESCE(
                (SELECT value FROM setting WHERE key = 'retention.days'),
                '30'
            )",
        )
        .fetch_one(&self.pool)
        .await?;
        let days: u64 = days.parse().unwrap_or(30);
        let cutoff = to_iso(
            self.clock()
                .now()
                .checked_sub(std::time::Duration::from_secs(days * 86_400))
                .unwrap_or(std::time::SystemTime::UNIX_EPOCH),
        );

        let result = sqlx::query(
            "DELETE FROM attempt
              WHERE finished_at IS NOT NULL
                AND finished_at <= ?1
                AND id NOT IN (
                    SELECT id FROM (
                        SELECT id,
                            row_number() OVER (
                                PARTITION BY wanted_id ORDER BY started_at DESC
                            ) AS rn
                        FROM attempt
                    ) WHERE rn = 1
                )
                AND id NOT IN (
                    SELECT DISTINCT c.attempt_id
                    FROM candidate c
                    JOIN grab g ON g.candidate_id = c.id
                )",
        )
        .bind(&cutoff)
        .execute(&self.pool)
        .await?;

        Ok(result.rows_affected())
    }

    // ------------------------------------------------------------------ grab

    pub async fn insert_grab(
        &self,
        wanted_id: i64,
        candidate_id: i64,
        batch_id: &str,
        destination: &str,
    ) -> Result<i64, Error> {
        let now = self.now_iso();
        let row = sqlx::query(
            "INSERT INTO grab (wanted_id, candidate_id, batch_id, destination, state, enqueued_at, last_progress_at)
             VALUES (?1, ?2, ?3, ?4, 'enqueued', ?5, ?5)
             RETURNING id",
        )
        .bind(wanted_id)
        .bind(candidate_id)
        .bind(batch_id)
        .bind(destination)
        .bind(&now)
        .fetch_one(&self.pool)
        .await?;
        Ok(row.get(0))
    }

    pub async fn get_grab_by_batch_id(&self, batch_id: &str) -> Result<Option<Grab>, Error> {
        let row = sqlx::query(
            "SELECT id, wanted_id, candidate_id, batch_id, destination, state,
                    bytes_transferred, bytes_total, last_progress_at
             FROM grab WHERE batch_id = ?1",
        )
        .bind(batch_id)
        .fetch_optional(&self.pool)
        .await?;
        Ok(row.map(|r| Grab {
            id: r.get("id"),
            wanted_id: r.get("wanted_id"),
            candidate_id: r.get("candidate_id"),
            batch_id: r.get("batch_id"),
            destination: r.get("destination"),
            state: r.get("state"),
            bytes_transferred: r.get("bytes_transferred"),
            bytes_total: r.get("bytes_total"),
            last_progress_at: r.get("last_progress_at"),
        }))
    }

    pub async fn update_grab_progress(
        &self,
        id: i64,
        bytes_transferred: i64,
        bytes_total: i64,
    ) -> Result<(), Error> {
        let now = self.now_iso();
        sqlx::query(
            "UPDATE grab
                SET bytes_transferred = ?2, bytes_total = ?3, last_progress_at = ?4,
                    state = CASE WHEN state = 'enqueued' THEN 'downloading' ELSE state END
              WHERE id = ?1",
        )
        .bind(id)
        .bind(bytes_transferred)
        .bind(bytes_total)
        .bind(&now)
        .execute(&self.pool)
        .await?;
        Ok(())
    }

    pub async fn set_grab_state(&self, id: i64, state: &str) -> Result<(), Error> {
        sqlx::query("UPDATE grab SET state = ?2 WHERE id = ?1")
            .bind(id)
            .bind(state)
            .execute(&self.pool)
            .await?;
        Ok(())
    }

    pub async fn list_stalled_grabs(
        &self,
        stall_threshold: std::time::Duration,
    ) -> Result<Vec<Grab>, Error> {
        let threshold = crate::clock::to_iso(
            self.clock()
                .now()
                .checked_sub(stall_threshold)
                .unwrap_or(std::time::SystemTime::UNIX_EPOCH),
        );
        let rows = sqlx::query(
            "SELECT id, wanted_id, candidate_id, batch_id, destination, state,
                    bytes_transferred, bytes_total, last_progress_at
             FROM grab
             WHERE state = 'downloading' AND last_progress_at <= ?1",
        )
        .bind(&threshold)
        .fetch_all(&self.pool)
        .await?;
        Ok(rows
            .into_iter()
            .map(|r| Grab {
                id: r.get("id"),
                wanted_id: r.get("wanted_id"),
                candidate_id: r.get("candidate_id"),
                batch_id: r.get("batch_id"),
                destination: r.get("destination"),
                state: r.get("state"),
                bytes_transferred: r.get("bytes_transferred"),
                bytes_total: r.get("bytes_total"),
                last_progress_at: r.get("last_progress_at"),
            })
            .collect())
    }

    // ---------------------------------------------------------------- handoff

    pub async fn insert_handoff(&self, grab_id: i64, local_dir: &str) -> Result<i64, Error> {
        let now = self.now_iso();
        let row = sqlx::query(
            "INSERT INTO handoff (grab_id, local_dir, at)
             VALUES (?1, ?2, ?3)
             RETURNING id",
        )
        .bind(grab_id)
        .bind(local_dir)
        .bind(&now)
        .fetch_one(&self.pool)
        .await?;
        Ok(row.get(0))
    }

    pub async fn get_handoff_by_local_dir(
        &self,
        local_dir: &str,
    ) -> Result<Option<Handoff>, Error> {
        let row = sqlx::query(
            "SELECT id, grab_id, local_dir, betanin_status, betanin_body, at
             FROM handoff WHERE local_dir = ?1",
        )
        .bind(local_dir)
        .fetch_optional(&self.pool)
        .await?;
        Ok(row.map(|r| Handoff {
            id: r.get("id"),
            grab_id: r.get("grab_id"),
            local_dir: r.get("local_dir"),
            betanin_status: r.get("betanin_status"),
            betanin_body: r.get("betanin_body"),
            at: r.get("at"),
        }))
    }

    pub async fn update_handoff_status(
        &self,
        id: i64,
        status: i32,
        body: &str,
    ) -> Result<(), Error> {
        sqlx::query("UPDATE handoff SET betanin_status = ?2, betanin_body = ?3 WHERE id = ?1")
            .bind(id)
            .bind(status)
            .bind(body)
            .execute(&self.pool)
            .await?;
        Ok(())
    }

    pub async fn list_incomplete_handoffs(&self) -> Result<Vec<Handoff>, Error> {
        let rows = sqlx::query(
            "SELECT id, grab_id, local_dir, betanin_status, betanin_body, at
             FROM handoff WHERE betanin_status IS NULL",
        )
        .fetch_all(&self.pool)
        .await?;
        Ok(rows
            .into_iter()
            .map(|r| Handoff {
                id: r.get("id"),
                grab_id: r.get("grab_id"),
                local_dir: r.get("local_dir"),
                betanin_status: r.get("betanin_status"),
                betanin_body: r.get("betanin_body"),
                at: r.get("at"),
            })
            .collect())
    }

    // --------------------------------------------------------------- settings

    /// Read a value from the `setting` table. Returns `None` when absent.
    pub async fn get_setting(&self, key: &str) -> Result<Option<String>, Error> {
        let val: Option<String> = sqlx::query_scalar("SELECT value FROM setting WHERE key = ?1")
            .bind(key)
            .fetch_optional(&self.pool)
            .await?;
        Ok(val)
    }

    /// Write a value to the `setting` table, inserting or overwriting.
    pub async fn set_setting(&self, key: &str, value: &str) -> Result<(), Error> {
        sqlx::query(
            "INSERT INTO setting (key, value) VALUES (?1, ?2)
             ON CONFLICT (key) DO UPDATE SET value = ?2",
        )
        .bind(key)
        .bind(value)
        .execute(&self.pool)
        .await?;
        Ok(())
    }

    /// Return `true` when `acquisition.paused` is set to `"true"`.
    pub async fn is_acquisition_paused(&self) -> Result<bool, Error> {
        Ok(self.get_setting(ACQUISITION_PAUSED_KEY).await?.as_deref() == Some("true"))
    }

    /// Set or clear the global acquisition kill switch.
    ///
    /// When `paused` is `true` the next `WriteGate::try_acquire` call will
    /// refuse with a recorded reason. Search sweeps check `WriteGate::is_paused`
    /// which reads the same row.
    pub async fn set_acquisition_paused(&self, paused: bool) -> Result<(), Error> {
        self.set_setting(
            ACQUISITION_PAUSED_KEY,
            if paused { "true" } else { "false" },
        )
        .await
    }

    /// Full state history for one wanted item, newest first.
    pub async fn wanted_state_history(
        &self,
        wanted_id: i64,
    ) -> Result<Vec<WantedStateHistoryRow>, Error> {
        let rows = sqlx::query(
            "SELECT id, wanted_id, from_state, to_state, reason, actor, at
             FROM wanted_state_history
             WHERE wanted_id = ?1
             ORDER BY at DESC, id DESC",
        )
        .bind(wanted_id)
        .fetch_all(&self.pool)
        .await?;

        Ok(rows
            .into_iter()
            .map(|r| WantedStateHistoryRow {
                id: r.get("id"),
                wanted_id: r.get("wanted_id"),
                from_state: r.get("from_state"),
                to_state: r.get("to_state"),
                reason: r.get("reason"),
                actor: r.get("actor"),
                at: r.get("at"),
            })
            .collect())
    }
}

#[derive(Debug, Clone)]
pub struct Grab {
    pub id: i64,
    pub wanted_id: i64,
    pub candidate_id: i64,
    pub batch_id: String,
    pub destination: String,
    pub state: String,
    pub bytes_transferred: i64,
    pub bytes_total: i64,
    pub last_progress_at: String,
}

#[derive(Debug, Clone)]
pub struct Handoff {
    pub id: i64,
    pub grab_id: i64,
    pub local_dir: String,
    pub betanin_status: Option<i32>,
    pub betanin_body: Option<String>,
    pub at: String,
}

#[cfg(test)]
mod tests {
    use super::*;

    async fn store() -> Store {
        // A file in a temp dir rather than :memory:, so migrations run against
        // the same journal mode and constraints as production.
        let dir = std::env::temp_dir().join(format!("coda-test-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();
        Store::open(dir.join("coda.db")).await.expect("open store")
    }

    #[tokio::test]
    async fn migrations_apply_cleanly() {
        let s = store().await;
        let counts = s.count_wanted_by_state().await.expect("query");
        assert!(counts.is_empty());
    }

    #[tokio::test]
    async fn watches_are_keyed_on_kind_and_mbid() {
        let s = store().await;
        let a = s
            .upsert_watch(WatchKind::Label, "abc", "12th Isle", "{}")
            .await
            .unwrap();
        let b = s
            .upsert_watch(WatchKind::Label, "abc", "12th Isle (renamed)", "{}")
            .await
            .unwrap();
        assert_eq!(a, b, "same kind+mbid must update, not duplicate");

        let all = s.list_watches().await.unwrap();
        assert_eq!(all.len(), 1);
        assert_eq!(all[0].name, "12th Isle (renamed)");
    }

    #[tokio::test]
    async fn counts_wanted_items_for_each_watch_in_one_result() {
        let s = store().await;
        let watch = s
            .upsert_watch(WatchKind::Label, "watch-1", "12th Isle", "{}")
            .await
            .unwrap();
        s.add_wanted("rg-from-watch", WantedSource::Watch, Some(watch))
            .await
            .unwrap();
        s.add_wanted("rg-manual", WantedSource::Manual, None)
            .await
            .unwrap();

        assert_eq!(
            s.count_wanted_by_watch().await.unwrap().get(&watch),
            Some(&1)
        );
    }

    /// Re-running discovery must not disturb items already in flight -- this is
    /// the property that stops the re-request loop.
    #[tokio::test]
    async fn adding_a_wanted_item_twice_does_not_reset_it() {
        let s = store().await;
        assert!(
            s.add_wanted("rg-1", WantedSource::Watch, None)
                .await
                .unwrap()
        );

        let id = s.list_wanted("wanted", 10).await.unwrap()[0].id;
        // Advance through a valid path to get the item in-flight.
        // (The exact intermediate states are not what this test cares about.)
        s.set_wanted_state(id, WantedState::Searching, "search started", "system")
            .await
            .unwrap();
        s.set_wanted_state(id, WantedState::Candidates, "3 folders found", "system")
            .await
            .unwrap();
        s.set_wanted_state(id, WantedState::Grabbing, "auto-grab score 0.9", "system")
            .await
            .unwrap();

        // Discovery runs again and sees the same release group.
        assert!(
            !s.add_wanted("rg-1", WantedSource::Watch, None)
                .await
                .unwrap(),
            "second add must be a no-op"
        );

        assert!(s.list_wanted("wanted", 10).await.unwrap().is_empty());
    }

    #[tokio::test]
    async fn delete_watch_removes_the_row() {
        let s = store().await;
        let id = s
            .upsert_watch(WatchKind::Label, "delete-test", "12th Isle", "{}")
            .await
            .unwrap();

        assert_eq!(s.list_watches().await.unwrap().len(), 1);
        assert!(
            s.delete_watch(id).await.unwrap(),
            "first delete returns true"
        );
        assert!(s.list_watches().await.unwrap().is_empty());
        assert!(
            !s.delete_watch(id).await.unwrap(),
            "second delete returns false"
        );
    }

    #[tokio::test]
    async fn delete_watch_nulls_source_on_wanted_items() {
        let s = store().await;
        let watch_id = s
            .upsert_watch(WatchKind::Label, "nullify-test", "Test Label", "{}")
            .await
            .unwrap();
        s.add_wanted("rg-from-watch", WantedSource::Watch, Some(watch_id))
            .await
            .unwrap();

        s.delete_watch(watch_id).await.unwrap();

        // The wanted item survives; source_watch_id goes NULL via ON DELETE SET NULL.
        let items = s.list_wanted("wanted", 10).await.unwrap();
        assert_eq!(items.len(), 1, "wanted item must survive watch deletion");
        assert_eq!(items[0].rg_mbid, "rg-from-watch");

        // Directly assert that source_watch_id was set NULL, not left stale.
        let source_watch_id: Option<i64> = sqlx::query_scalar(
            "SELECT source_watch_id FROM wanted WHERE rg_mbid = 'rg-from-watch'",
        )
        .fetch_one(s.pool())
        .await
        .unwrap();
        assert!(
            source_watch_id.is_none(),
            "source_watch_id must be NULL after watch deleted, got {:?}",
            source_watch_id
        );
    }

    #[tokio::test]
    async fn rejects_illegal_transition() {
        let s = store().await;
        s.add_wanted("rg-2", WantedSource::Seed, None)
            .await
            .unwrap();
        let id = s.list_wanted("wanted", 10).await.unwrap()[0].id;

        // wanted → handed_off skips the whole search+grab pipeline.
        let err = s
            .set_wanted_state(id, WantedState::HandedOff, "test", "test")
            .await
            .unwrap_err();
        assert!(
            matches!(err, Error::IllegalTransition { .. }),
            "expected IllegalTransition, got {err}"
        );

        // State must not have changed.
        let items = s.list_wanted("wanted", 10).await.unwrap();
        assert_eq!(items.len(), 1, "item must still be in 'wanted'");
    }

    /// The history table records genesis + every subsequent transition; the UI
    /// can reconstruct the full lifecycle from it.
    #[tokio::test]
    async fn history_is_recorded_for_each_transition() {
        let s = store().await;
        s.add_wanted("rg-3", WantedSource::Watch, None)
            .await
            .unwrap();
        let id = s.list_wanted("wanted", 10).await.unwrap()[0].id;

        s.set_wanted_state(id, WantedState::Searching, "search loop started", "system")
            .await
            .unwrap();
        s.set_wanted_state(
            id,
            WantedState::Candidates,
            "search returned 3 folders",
            "system",
        )
        .await
        .unwrap();
        s.set_wanted_state(id, WantedState::Grabbing, "auto-grab score 0.92", "system")
            .await
            .unwrap();

        let history = s.wanted_state_history(id).await.unwrap();
        // 1 genesis row + 3 transition rows
        assert_eq!(
            history.len(),
            4,
            "expected 4 history rows, got {}",
            history.len()
        );

        // Newest first: last transition is at index 0.
        let newest = &history[0];
        assert_eq!(newest.from_state.as_deref(), Some("candidates"));
        assert_eq!(newest.to_state, "grabbing");
        assert_eq!(newest.reason, "auto-grab score 0.92");

        // Genesis row is last; from_state is NULL.
        let genesis = history.last().unwrap();
        assert!(
            genesis.from_state.is_none(),
            "genesis from_state must be NULL"
        );
        assert_eq!(genesis.to_state, "wanted");
    }

    /// set_wanted_state returns WantedNotFound for a non-existent id, and
    /// does not write any history row.
    #[tokio::test]
    async fn set_wanted_state_rejects_unknown_id() {
        let s = store().await;
        let err = s
            .set_wanted_state(9999, WantedState::Searching, "test", "test")
            .await
            .unwrap_err();
        assert!(
            matches!(err, Error::WantedNotFound(9999)),
            "expected WantedNotFound, got {err}"
        );
    }

    #[tokio::test]
    async fn searches_last_hour_counts_recent_attempts() {
        let s = store().await;

        // No attempts yet.
        assert_eq!(s.searches_last_hour().await.unwrap(), 0);

        // Insert one attempt started now.
        sqlx::query(
            "INSERT INTO wanted (rg_mbid, source, added_at, state_changed_at)
             VALUES ('rg-count-test', 'manual', strftime('%Y-%m-%dT%H:%M:%fZ','now'),
                     strftime('%Y-%m-%dT%H:%M:%fZ','now'))",
        )
        .execute(s.pool())
        .await
        .unwrap();

        let wanted_id: i64 =
            sqlx::query_scalar("SELECT id FROM wanted WHERE rg_mbid = 'rg-count-test'")
                .fetch_one(s.pool())
                .await
                .unwrap();

        sqlx::query(
            "INSERT INTO attempt (wanted_id, started_at, queries, slskd_search_ids)
             VALUES (?1, strftime('%Y-%m-%dT%H:%M:%fZ','now'), '[]', '[]')",
        )
        .bind(wanted_id)
        .execute(s.pool())
        .await
        .unwrap();

        assert_eq!(s.searches_last_hour().await.unwrap(), 1);

        // An attempt from two hours ago is outside the window.
        sqlx::query(
            "INSERT INTO attempt (wanted_id, started_at, queries, slskd_search_ids)
             VALUES (?1, strftime('%Y-%m-%dT%H:%M:%fZ','now','-2 hours'), '[]', '[]')",
        )
        .bind(wanted_id)
        .execute(s.pool())
        .await
        .unwrap();

        assert_eq!(
            s.searches_last_hour().await.unwrap(),
            1,
            "old attempt must not be counted"
        );
    }

    // ----------------------------------------------------- disk-space guard

    #[tokio::test]
    async fn disk_floor_defaults_to_50_gib_when_key_absent() {
        let s = store().await;
        assert_eq!(
            s.disk_floor_bytes().await.unwrap(),
            disk_space::DISK_FLOOR_DEFAULT,
            "absent key must return the 50 GiB default"
        );
    }

    #[tokio::test]
    async fn disk_floor_reads_value_from_setting() {
        let s = store().await;
        sqlx::query("INSERT INTO setting (key, value) VALUES (?1, ?2)")
            .bind(disk_space::DISK_FLOOR_KEY)
            .bind("123456789")
            .execute(s.pool())
            .await
            .unwrap();
        assert_eq!(
            s.disk_floor_bytes().await.unwrap(),
            123_456_789,
            "should read the stored value, not the default"
        );
    }

    #[tokio::test]
    async fn disk_floor_falls_back_to_default_when_stored_value_is_invalid() {
        let s = store().await;
        sqlx::query("INSERT INTO setting (key, value) VALUES (?1, ?2)")
            .bind(disk_space::DISK_FLOOR_KEY)
            .bind("not-a-number")
            .execute(s.pool())
            .await
            .unwrap();
        assert_eq!(
            s.disk_floor_bytes().await.unwrap(),
            disk_space::DISK_FLOOR_DEFAULT,
            "parse failure must fall back to default, not crash"
        );
    }

    #[tokio::test]
    async fn auto_paused_starts_clear() {
        let s = store().await;
        assert!(
            s.auto_paused_reason().await.unwrap().is_none(),
            "fresh store must not be paused"
        );
    }

    #[tokio::test]
    async fn auto_paused_round_trips_reason() {
        let s = store().await;
        s.set_auto_paused("disk full: 10 B free, need 50 GiB")
            .await
            .unwrap();
        assert_eq!(
            s.auto_paused_reason().await.unwrap().as_deref(),
            Some("disk full: 10 B free, need 50 GiB"),
            "reason must survive the round-trip"
        );
    }

    #[tokio::test]
    async fn set_auto_paused_updates_reason_on_repeat_call() {
        let s = store().await;
        s.set_auto_paused("first reason").await.unwrap();
        s.set_auto_paused("updated reason").await.unwrap();
        assert_eq!(
            s.auto_paused_reason().await.unwrap().as_deref(),
            Some("updated reason"),
            "second call must overwrite, not duplicate"
        );
    }

    #[tokio::test]
    async fn clear_auto_paused_removes_the_flag() {
        let s = store().await;
        s.set_auto_paused("some reason").await.unwrap();
        s.clear_auto_paused().await.unwrap();
        assert!(
            s.auto_paused_reason().await.unwrap().is_none(),
            "clear must remove the pause flag"
        );
    }

    // ------------------------------------------------------- prune tests

    async fn seed_attempt(
        s: &Store,
        wanted_id: i64,
        started_at: &str,
        finished_at: Option<&str>,
        with_candidate: bool,
    ) -> i64 {
        let attempt_id = s.add_attempt(wanted_id, started_at).await.unwrap();
        if let Some(ts) = finished_at {
            s.finish_attempt(attempt_id, ts, "no_results", 0, 0)
                .await
                .unwrap();
        }
        if with_candidate {
            s.add_candidate(attempt_id, "peer", "/folder", "[]", 0.5, "rejected")
                .await
                .unwrap();
        }
        attempt_id
    }

    async fn attempt_exists(s: &Store, id: i64) -> bool {
        let n: i64 = sqlx::query_scalar("SELECT count(*) FROM attempt WHERE id = ?1")
            .bind(id)
            .fetch_one(s.pool())
            .await
            .unwrap();
        n > 0
    }

    async fn candidate_exists(s: &Store, attempt_id: i64) -> bool {
        let n: i64 = sqlx::query_scalar("SELECT count(*) FROM candidate WHERE attempt_id = ?1")
            .bind(attempt_id)
            .fetch_one(s.pool())
            .await
            .unwrap();
        n > 0
    }

    /// Stale attempts (finished, older than 30 days, not the latest for their
    /// wanted item and not tied to a grab) are deleted; candidates cascade.
    #[tokio::test]
    async fn prune_removes_stale_attempts_and_cascades_to_candidates() {
        let s = store().await;
        s.add_wanted("rg-a", WantedSource::Watch, None)
            .await
            .unwrap();
        let wanted_id = s.list_wanted("wanted", 10).await.unwrap()[0].id;

        // Old attempt with a candidate — pruneable.
        let old = seed_attempt(
            &s,
            wanted_id,
            "2025-01-01T00:00:00.000Z",
            Some("2025-01-01T01:00:00.000Z"),
            true,
        )
        .await;

        // Recent latest attempt — must be kept (latest-per-wanted rule).
        let recent = seed_attempt(
            &s,
            wanted_id,
            "2999-01-01T00:00:00.000Z",
            Some("2999-01-01T01:00:00.000Z"),
            false,
        )
        .await;

        let deleted = s.prune_old_attempts().await.unwrap();
        assert_eq!(deleted, 1, "exactly one stale attempt deleted");
        assert!(!attempt_exists(&s, old).await, "old attempt gone");
        assert!(!candidate_exists(&s, old).await, "candidate cascaded");
        assert!(attempt_exists(&s, recent).await, "latest attempt kept");
    }

    /// The latest attempt is always retained even when older than 30 days.
    #[tokio::test]
    async fn prune_keeps_latest_attempt_even_when_old() {
        let s = store().await;
        s.add_wanted("rg-b", WantedSource::Watch, None)
            .await
            .unwrap();
        let wanted_id = s.list_wanted("wanted", 10).await.unwrap()[0].id;

        let only = seed_attempt(
            &s,
            wanted_id,
            "2020-01-01T00:00:00.000Z",
            Some("2020-01-01T01:00:00.000Z"),
            false,
        )
        .await;

        let deleted = s.prune_old_attempts().await.unwrap();
        assert_eq!(deleted, 0, "latest-only attempt must not be pruned");
        assert!(attempt_exists(&s, only).await);
    }

    /// An attempt that produced a grab is retained even if it is not the latest
    /// and is older than 30 days.
    #[tokio::test]
    async fn prune_keeps_attempt_that_led_to_a_grab() {
        let s = store().await;
        s.add_wanted("rg-c", WantedSource::Watch, None)
            .await
            .unwrap();
        let wanted_id = s.list_wanted("wanted", 10).await.unwrap()[0].id;

        // Old attempt with a candidate and a grab.
        let grabbed_attempt = seed_attempt(
            &s,
            wanted_id,
            "2020-01-01T00:00:00.000Z",
            Some("2020-01-01T01:00:00.000Z"),
            true,
        )
        .await;
        // Fetch the candidate id so we can attach a grab to it.
        let candidate_id: i64 =
            sqlx::query_scalar("SELECT id FROM candidate WHERE attempt_id = ?1")
                .bind(grabbed_attempt)
                .fetch_one(s.pool())
                .await
                .unwrap();
        sqlx::query(
            "INSERT INTO grab (wanted_id, candidate_id, batch_id, destination,
                               enqueued_at, last_progress_at)
             VALUES (?1, ?2, 'batch-1', 'coda/test', '2020-01-01T01:00:00.000Z',
                     '2020-01-01T01:00:00.000Z')",
        )
        .bind(wanted_id)
        .bind(candidate_id)
        .execute(s.pool())
        .await
        .unwrap();

        // A newer latest attempt so the grabbed one is not "latest".
        let newer = seed_attempt(
            &s,
            wanted_id,
            "2999-01-01T00:00:00.000Z",
            Some("2999-01-01T01:00:00.000Z"),
            false,
        )
        .await;

        let deleted = s.prune_old_attempts().await.unwrap();
        assert_eq!(deleted, 0, "grabbed attempt must not be pruned");
        assert!(
            attempt_exists(&s, grabbed_attempt).await,
            "grabbed attempt kept"
        );
        assert!(attempt_exists(&s, newer).await, "newer attempt kept");
    }

    /// An in-flight attempt (finished_at IS NULL) is never pruned.
    #[tokio::test]
    async fn prune_skips_open_attempts() {
        let s = store().await;
        s.add_wanted("rg-d", WantedSource::Watch, None)
            .await
            .unwrap();
        let wanted_id = s.list_wanted("wanted", 10).await.unwrap()[0].id;

        let open = seed_attempt(
            &s,
            wanted_id,
            "2020-01-01T00:00:00.000Z",
            None, // still open
            false,
        )
        .await;

        let deleted = s.prune_old_attempts().await.unwrap();
        assert_eq!(deleted, 0, "open attempt must not be pruned");
        assert!(attempt_exists(&s, open).await);
    }

    /// prune_old_attempts is safe to call on an empty database.
    #[tokio::test]
    async fn prune_on_empty_database_returns_zero() {
        let s = store().await;
        assert_eq!(s.prune_old_attempts().await.unwrap(), 0);
    }

    /// After a successful prune, the handler re-enqueues the next prune so the
    /// rule runs recurringly.
    #[tokio::test]
    async fn prune_handler_reenqueues_next_prune() {
        use crate::job::{JobQueue, JobRunner, JobRunnerConfig};
        use std::time::Duration;

        let s = store().await;
        let queue = JobQueue::new(s.clone());

        s.add_wanted("rg-e", WantedSource::Watch, None)
            .await
            .unwrap();
        let wanted_id = s.list_wanted("wanted", 10).await.unwrap()[0].id;

        // Old finished attempt so prune has work to do.
        seed_attempt(
            &s,
            wanted_id,
            "2020-01-01T00:00:00.000Z",
            Some("2020-01-01T01:00:00.000Z"),
            true,
        )
        .await;

        let job_id = queue.enqueue("prune_attempts", "{}").await.unwrap();

        let runner = JobRunner::new(
            queue.clone(),
            {
                let store = s.clone();
                let queue = queue.clone();
                move |_job| {
                    let store = store.clone();
                    let queue = queue.clone();
                    async move {
                        store.prune_old_attempts().await?;
                        let next: String = sqlx::query_scalar(
                            "SELECT strftime('%Y-%m-%dT%H:%M:%fZ','now','+24 hours')",
                        )
                        .fetch_one(store.pool())
                        .await?;
                        queue.enqueue_at("prune_attempts", "{}", &next).await?;
                        Ok(())
                    }
                }
            },
            JobRunnerConfig {
                poll_interval: Duration::from_millis(25),
                lease_duration: Duration::from_millis(300),
                retry_base: Duration::from_millis(20),
                retry_max: Duration::from_millis(40),
                max_attempts: 3,
                healthcheck_url: None,
            },
        );

        let (stop_tx, stop_rx) = tokio::sync::watch::channel(false);
        let task = tokio::spawn(runner.run(stop_rx));

        tokio::time::timeout(Duration::from_secs(2), async {
            loop {
                let status: String = sqlx::query_scalar("SELECT status FROM job WHERE id = ?1")
                    .bind(job_id)
                    .fetch_one(s.pool())
                    .await
                    .unwrap();
                if status == "done" {
                    break;
                }
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        })
        .await
        .unwrap();

        let pending = sqlx::query(
            "SELECT run_after FROM job
              WHERE kind = 'prune_attempts' AND status = 'pending'
              ORDER BY id DESC LIMIT 1",
        )
        .fetch_optional(s.pool())
        .await
        .unwrap();

        assert!(
            pending.is_some(),
            "a pending follow-up prune job must exist"
        );
        let run_after: String = pending.unwrap().get(0);

        let now: String = sqlx::query_scalar("SELECT strftime('%Y-%m-%dT%H:%M:%fZ','now')")
            .fetch_one(s.pool())
            .await
            .unwrap();
        assert!(run_after > now, "follow-up run_after must be in the future");

        stop_tx.send(true).unwrap();
        task.await.unwrap();
    }

    #[tokio::test]
    async fn setting_round_trips() {
        let s = store().await;
        assert_eq!(s.get_setting("some.key").await.unwrap(), None);
        s.set_setting("some.key", "hello").await.unwrap();
        assert_eq!(
            s.get_setting("some.key").await.unwrap(),
            Some("hello".into())
        );
        // Overwrite.
        s.set_setting("some.key", "world").await.unwrap();
        assert_eq!(
            s.get_setting("some.key").await.unwrap(),
            Some("world".into())
        );
    }

    #[tokio::test]
    async fn acquisition_paused_defaults_to_false() {
        let s = store().await;
        assert!(!s.is_acquisition_paused().await.unwrap());
    }

    #[tokio::test]
    async fn acquisition_paused_toggle() {
        let s = store().await;
        s.set_acquisition_paused(true).await.unwrap();
        assert!(s.is_acquisition_paused().await.unwrap());
        s.set_acquisition_paused(false).await.unwrap();
        assert!(!s.is_acquisition_paused().await.unwrap());
    }

    /// Every state in the WantedState enum is reachable from at least one
    /// other state. This guards against accidentally deleting or forgetting a
    /// state from the transition table.
    #[tokio::test]
    async fn every_state_is_reachable_from_at_least_one_predecessor() {
        use WantedState::*;
        let all = [
            Wanted,
            Searching,
            Candidates,
            Grabbing,
            HandedOff,
            Owned,
            Unavailable,
            Paused,
        ];
        for target in all {
            let has_predecessor = all
                .iter()
                .any(|&from| WantedState::is_valid_transition(from, target));
            assert!(
                has_predecessor || target == Wanted,
                "{:?} has no predecessor in the transition table",
                target
            );
        }
    }

    /// Every state that has at least one successor can actually be left.
    /// Combined with the predecessor test above, this catches isolated states.
    #[tokio::test]
    async fn every_non_terminal_state_has_at_least_one_successor() {
        use WantedState::*;
        // Owned and Unavailable are terminal unless the user resets them.
        // Both have `→ Wanted` as their single outgoing edge, so they are not
        // truly terminal. Only a deliberately dead state would have zero
        // successors and that would be a bug.
        let all = [
            Wanted,
            Searching,
            Candidates,
            Grabbing,
            HandedOff,
            Owned,
            Unavailable,
            Paused,
        ];
        for from in all {
            let has_successor = all
                .iter()
                .any(|&to| WantedState::is_valid_transition(from, to));
            assert!(
                has_successor,
                "{:?} has no successor in the transition table — is it deliberately terminal?",
                from
            );
        }
    }

    /// wanted → grabbing is not a valid direct transition; it must go through
    /// searching → candidates → grabbing.
    #[tokio::test]
    async fn wanted_to_grabbing_is_not_direct() {
        assert!(!WantedState::is_valid_transition(
            WantedState::Wanted,
            WantedState::Grabbing
        ));
    }
}
