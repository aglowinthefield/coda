use std::path::Path;
use std::sync::Arc;

use sqlx::SqlitePool;
use sqlx::sqlite::{SqliteConnectOptions, SqliteJournalMode, SqlitePoolOptions};

use crate::Error;
use crate::clock::{Clock, SystemClock, to_iso};

mod acquire;
mod attempt;
mod grab;
mod handoff;
mod settings;
mod wanted;
mod watch;

pub use acquire::{ACTIVE_GRAB_STATES, CandidateContext};
pub use attempt::{AttemptResult, AttemptRow, CandidateRow, NO_DURATION_EVIDENCE, NewCandidate};
pub use grab::{ActivityGrab, Grab, Handoff};
pub use handoff::ImportRow;
pub use settings::{
    ACQUISITION_PAUSED_KEY, AUTO_GRAB_FLOOR_DEFAULT, AUTO_GRAB_FLOOR_KEY, MAX_ACTIVE_GRABS_KEY,
    MAX_AUTO_GRABS_PER_DAY_KEY, NO_LIMIT,
};
pub use wanted::{WantedItem, WantedRecord, WantedSource, WantedState, WantedStateHistoryRow};
pub use watch::{Watch, WatchKind};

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
}

#[cfg(test)]
pub(crate) async fn test_store() -> Store {
    // A file in a temp dir rather than :memory:, so migrations run against
    // the same journal mode and constraints as production.
    let dir = std::env::temp_dir().join(format!("coda-test-{}", uuid::Uuid::new_v4()));
    std::fs::create_dir_all(&dir).unwrap();
    Store::open(dir.join("coda.db")).await.expect("open store")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn migrations_apply_cleanly() {
        let s = test_store().await;
        let counts = s.count_wanted_by_state().await.expect("query");
        assert!(counts.is_empty());
    }
}
