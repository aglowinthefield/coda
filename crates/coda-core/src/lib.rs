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

pub mod clock;
pub mod job;
pub mod pipeline;

use clock::{Clock, SystemClock, to_iso};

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
        let now = self.now_iso();
        let res = sqlx::query(
            "INSERT INTO wanted (rg_mbid, source, source_watch_id, added_at, state_changed_at)
             VALUES (?1, ?2, ?3, ?4, ?4)
             ON CONFLICT (rg_mbid) DO NOTHING",
        )
        .bind(rg_mbid)
        .bind(source.as_str())
        .bind(source_watch_id)
        .bind(&now)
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
        let now = self.now_iso();
        sqlx::query(
            "UPDATE wanted
                SET state = ?2, state_changed_at = ?3
              WHERE id = ?1",
        )
        .bind(id)
        .bind(state)
        .bind(&now)
        .execute(&self.pool)
        .await?;
        Ok(())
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
}
