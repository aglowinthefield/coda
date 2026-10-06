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

pub mod disk_space;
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
}
