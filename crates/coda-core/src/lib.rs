//! coda's own state.
//!
//! Holds only what no other system knows: what we watch, what we want, and what
//! we did about it. Metadata lives in the MusicBrainz replica and ownership
//! lives in beets; neither is mirrored here.
//!
//! Unlike the beets library — which coda opens read-only and deliberately does
//! not reconfigure — this database is ours, so it runs in WAL mode.

use std::path::Path;

use sqlx::sqlite::{SqliteConnectOptions, SqliteJournalMode, SqlitePoolOptions};
use sqlx::{Row, SqlitePool};

pub mod job;

#[derive(Debug, thiserror::Error)]
pub enum Error {
    #[error(transparent)]
    Sqlx(#[from] sqlx::Error),
    #[error(transparent)]
    Migrate(#[from] sqlx::migrate::MigrateError),
}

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

#[derive(Clone)]
pub struct Store {
    pool: SqlitePool,
}

impl Store {
    /// Open (creating if absent) and migrate.
    pub async fn open(path: impl AsRef<Path>) -> Result<Self, Error> {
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
        Ok(Self { pool })
    }

    pub fn pool(&self) -> &SqlitePool {
        &self.pool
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
        let row = sqlx::query(
            "INSERT INTO watch (kind, mbid, name, filters, created_at)
             VALUES (?1, ?2, ?3, ?4, strftime('%Y-%m-%dT%H:%M:%fZ','now'))
             ON CONFLICT (kind, mbid) DO UPDATE SET name = ?3, filters = ?4
             RETURNING id",
        )
        .bind(kind.as_str())
        .bind(mbid)
        .bind(name)
        .bind(filters)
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

    pub async fn mark_watch_run(&self, watch_id: i64) -> Result<(), Error> {
        sqlx::query(
            "UPDATE watch SET last_run_at = strftime('%Y-%m-%dT%H:%M:%fZ','now') WHERE id = ?1",
        )
        .bind(watch_id)
        .execute(&self.pool)
        .await?;
        Ok(())
    }

    // ----------------------------------------------------------------- wanted

    /// Add a wanted item if it is not already tracked.
    ///
    /// Returns true when a row was created. Existing rows are left untouched:
    /// re-running discovery must never reset state or lose a grab in flight.
    pub async fn add_wanted(
        &self,
        rg_mbid: &str,
        source: WantedSource,
        source_watch_id: Option<i64>,
    ) -> Result<bool, Error> {
        let res = sqlx::query(
            "INSERT INTO wanted (rg_mbid, source, source_watch_id, added_at, state_changed_at)
             VALUES (?1, ?2, ?3,
                     strftime('%Y-%m-%dT%H:%M:%fZ','now'),
                     strftime('%Y-%m-%dT%H:%M:%fZ','now'))
             ON CONFLICT (rg_mbid) DO NOTHING",
        )
        .bind(rg_mbid)
        .bind(source.as_str())
        .bind(source_watch_id)
        .execute(&self.pool)
        .await?;
        Ok(res.rows_affected() > 0)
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

    /// Move a wanted item to a new state, stamping when it changed.
    pub async fn set_wanted_state(&self, id: i64, state: &str) -> Result<(), Error> {
        sqlx::query(
            "UPDATE wanted
                SET state = ?2, state_changed_at = strftime('%Y-%m-%dT%H:%M:%fZ','now')
              WHERE id = ?1",
        )
        .bind(id)
        .bind(state)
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
        let days: i64 = days.parse().unwrap_or(30);
        let modifier = format!("-{} days", days);

        let result = sqlx::query(
            "DELETE FROM attempt
              WHERE finished_at IS NOT NULL
                AND finished_at <= strftime('%Y-%m-%dT%H:%M:%fZ','now', ?1)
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
        .bind(modifier)
        .execute(&self.pool)
        .await?;

        Ok(result.rows_affected())
    }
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
        s.set_wanted_state(id, "grabbing").await.unwrap();

        // Discovery runs again and sees the same release group.
        assert!(
            !s.add_wanted("rg-1", WantedSource::Watch, None)
                .await
                .unwrap(),
            "second add must be a no-op"
        );

        assert!(s.list_wanted("wanted", 10).await.unwrap().is_empty());
        assert_eq!(s.list_wanted("grabbing", 10).await.unwrap().len(), 1);
    }

    #[tokio::test]
    async fn rejects_unknown_states_and_kinds() {
        let s = store().await;
        s.add_wanted("rg-2", WantedSource::Seed, None)
            .await
            .unwrap();
        let id = s.list_wanted("wanted", 10).await.unwrap()[0].id;
        // The CHECK constraint is the guard; a typo'd state must not silently
        // land in the table.
        assert!(
            s.set_wanted_state(id, "definitely-not-a-state")
                .await
                .is_err()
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
}
