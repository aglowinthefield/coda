//! Grab -> monitor -> hand-off state machine.
//!
//! This is a deliberately minimal pipeline for proving crash-safety. The
//! full M4 implementation will replace it with richer orchestration.

use std::collections::HashMap;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use anyhow::Result;

use crate::Store;

// ------------------------------------------------------------------ clients

/// Result of enqueuing a batch with slskd.
#[derive(Debug)]
pub enum EnqueueResult {
    /// 201 Created.
    Created,
    /// 409 Conflict — batch id already known to slskd.
    AlreadyExists,
}

/// Current state of a batch as reported by slskd.
pub struct BatchStatus {
    pub state: BatchState,
    pub bytes_transferred: i64,
    pub bytes_total: i64,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum BatchState {
    Incomplete,
    Complete,
}

/// Abstract slskd client so tests can substitute a fake.
pub trait SlskdClient: Send + Sync + 'static {
    fn enqueue_batch(
        &self,
        batch_id: &str,
        destination: &str,
    ) -> impl std::future::Future<Output = Result<EnqueueResult>> + Send;

    fn get_batch(
        &self,
        batch_id: &str,
    ) -> impl std::future::Future<Output = Result<BatchStatus>> + Send;
}

/// Abstract betanin client so tests can substitute a fake.
pub trait BetaninClient: Send + Sync + 'static {
    fn hand_off(&self, local_dir: &str) -> impl std::future::Future<Output = Result<()>> + Send;
}

// ------------------------------------------------------------------ fakes

/// In-memory slskd for crash-safety tests.
#[derive(Debug, Default, Clone)]
pub struct FakeSlskd {
    batches: Arc<Mutex<HashMap<String, FakeBatch>>>,
}

#[derive(Debug, Clone)]
struct FakeBatch {
    #[allow(dead_code)]
    destination: String,
    state: BatchState,
    bytes_transferred: i64,
    bytes_total: i64,
}

impl FakeSlskd {
    pub fn new() -> Self {
        Self::default()
    }

    /// Cause the named batch to report as complete on the next poll.
    pub fn complete_batch(&self, batch_id: &str) {
        let mut b = self.batches.lock().unwrap();
        if let Some(batch) = b.get_mut(batch_id) {
            batch.state = BatchState::Complete;
            batch.bytes_transferred = batch.bytes_total;
        }
    }

    /// Set progress for a batch.
    pub fn set_progress(&self, batch_id: &str, transferred: i64, total: i64) {
        let mut b = self.batches.lock().unwrap();
        if let Some(batch) = b.get_mut(batch_id) {
            batch.bytes_transferred = transferred;
            batch.bytes_total = total;
        }
    }
}

impl SlskdClient for FakeSlskd {
    async fn enqueue_batch(&self, batch_id: &str, destination: &str) -> Result<EnqueueResult> {
        let mut b = self.batches.lock().unwrap();
        if b.contains_key(batch_id) {
            return Ok(EnqueueResult::AlreadyExists);
        }
        b.insert(
            batch_id.to_string(),
            FakeBatch {
                destination: destination.to_string(),
                state: BatchState::Incomplete,
                bytes_transferred: 0,
                bytes_total: 0,
            },
        );
        Ok(EnqueueResult::Created)
    }

    async fn get_batch(&self, batch_id: &str) -> Result<BatchStatus> {
        let b = self.batches.lock().unwrap();
        let batch = b.get(batch_id).cloned().unwrap_or_else(|| FakeBatch {
            destination: String::new(),
            state: BatchState::Incomplete,
            bytes_transferred: 0,
            bytes_total: 0,
        });
        Ok(BatchStatus {
            state: batch.state,
            bytes_transferred: batch.bytes_transferred,
            bytes_total: batch.bytes_total,
        })
    }
}

/// In-memory betanin for crash-safety tests.
#[derive(Debug, Default, Clone)]
pub struct FakeBetanin {
    handoffs: Arc<Mutex<Vec<String>>>,
}

impl FakeBetanin {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn handed_off(&self, local_dir: &str) -> bool {
        self.handoffs
            .lock()
            .unwrap()
            .contains(&local_dir.to_string())
    }

    pub fn handoff_count(&self) -> usize {
        self.handoffs.lock().unwrap().len()
    }
}

impl BetaninClient for FakeBetanin {
    async fn hand_off(&self, local_dir: &str) -> Result<()> {
        self.handoffs.lock().unwrap().push(local_dir.to_string());
        Ok(())
    }
}

// ---------------------------------------------------------------- pipeline

/// Minimal grab -> monitor -> hand-off driver.
pub struct Pipeline<S, B> {
    store: Store,
    slskd: S,
    betanin: B,
}

impl<S: SlskdClient, B: BetaninClient> Pipeline<S, B> {
    pub fn new(store: Store, slskd: S, betanin: B) -> Self {
        Self {
            store,
            slskd,
            betanin,
        }
    }

    pub fn store(&self) -> &Store {
        &self.store
    }

    /// Enqueue a grab, idempotently.
    ///
    /// 1. INSERT grab row (batch_id UNIQUE is the lock).
    /// 2. POST to slskd (409 on duplicate is fine).
    ///
    /// On restart after a crash, the grab row already exists so step 1
    /// is skipped; step 2 sees 409 and continues.
    pub async fn grab(
        &self,
        wanted_id: i64,
        candidate_id: i64,
        batch_id: &str,
        destination: &str,
    ) -> Result<i64> {
        if let Some(existing) = self.store.get_grab_by_batch_id(batch_id).await? {
            // Already recorded — make sure slskd knows about it too.
            self.slskd.enqueue_batch(batch_id, destination).await?;
            return Ok(existing.id);
        }

        let grab_id = self
            .store
            .insert_grab(wanted_id, candidate_id, batch_id, destination)
            .await?;

        let result = self.slskd.enqueue_batch(batch_id, destination).await?;
        tracing::info!(%batch_id, ?result, "enqueue result");

        Ok(grab_id)
    }

    /// Poll slskd for one grab and update progress.
    ///
    /// Returns `true` when the batch is complete.
    pub async fn poll(&self, grab_id: i64, batch_id: &str) -> Result<bool> {
        let status = self.slskd.get_batch(batch_id).await?;
        self.store
            .update_grab_progress(grab_id, status.bytes_transferred, status.bytes_total)
            .await?;

        if status.state == BatchState::Complete {
            self.store.set_grab_state(grab_id, "complete").await?;
            return Ok(true);
        }
        Ok(false)
    }

    /// Hand off a completed grab to betanin, idempotently.
    ///
    /// 1. INSERT handoff row (local_dir UNIQUE is the lock).
    /// 2. POST to betanin.
    /// 3. Record betanin_status.
    ///
    /// On restart after a crash at any point, the handoff row tells us
    /// whether we have already tried (betanin_status IS NULL => retry).
    pub async fn hand_off(&self, grab_id: i64, local_dir: &str) -> Result<()> {
        if let Some(existing) = self.store.get_handoff_by_local_dir(local_dir).await? {
            if existing.betanin_status.is_some() {
                // Fully recorded from a previous attempt.
                return Ok(());
            }
            // Crashed after insert but before recording status. Retry POST.
            self.betanin.hand_off(local_dir).await?;
            self.store
                .update_handoff_status(existing.id, 200, "ok")
                .await?;
            return Ok(());
        }

        let handoff_id = self.store.insert_handoff(grab_id, local_dir).await?;
        self.betanin.hand_off(local_dir).await?;
        self.store
            .update_handoff_status(handoff_id, 200, "ok")
            .await?;
        Ok(())
    }

    /// Reconcile any grabs that are stalled (no byte progress for the
    /// threshold duration).
    pub async fn reconcile_stalls(&self, threshold: Duration) -> Result<Vec<i64>> {
        let stalled = self.store.list_stalled_grabs(threshold).await?;
        let mut ids = Vec::with_capacity(stalled.len());
        for grab in stalled {
            self.store.set_grab_state(grab.id, "stalled").await?;
            ids.push(grab.id);
        }
        Ok(ids)
    }

    /// Retry incomplete handoffs (crashed after insert, before status update).
    pub async fn retry_incomplete_handoffs(&self) -> Result<()> {
        let pending = self.store.list_incomplete_handoffs().await?;
        for h in pending {
            self.betanin.hand_off(&h.local_dir).await?;
            self.store.update_handoff_status(h.id, 200, "ok").await?;
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::clock::TestClock;
    use std::sync::Arc;

    async fn pipeline() -> (Pipeline<FakeSlskd, FakeBetanin>, Arc<TestClock>) {
        let dir = std::env::temp_dir().join(format!("coda-pipe-test-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();
        let clock = Arc::new(TestClock::fixed(
            std::time::SystemTime::UNIX_EPOCH + std::time::Duration::from_secs(1_700_000_000),
        ));
        let store = crate::Store::open_with_clock(dir.join("coda.db"), clock.clone())
            .await
            .unwrap();
        (
            Pipeline::new(store, FakeSlskd::new(), FakeBetanin::new()),
            clock,
        )
    }

    async fn seed_wanted(store: &crate::Store) -> (i64, i64) {
        use crate::WantedSource;
        store
            .add_wanted("rg-1", WantedSource::Watch, None)
            .await
            .unwrap();
        let wanted_id = store.list_wanted("wanted", 1).await.unwrap()[0].id;
        let attempt_id: i64 = sqlx::query_scalar(
            "INSERT INTO attempt (wanted_id, started_at)
             VALUES (?1, '2024-01-01T00:00:00.000Z')
             RETURNING id",
        )
        .bind(wanted_id)
        .fetch_one(store.pool())
        .await
        .unwrap();
        let candidate_id: i64 = sqlx::query_scalar(
            "INSERT INTO candidate (attempt_id, username, remote_folder, files, score, verdict)
             VALUES (?1, 'user', '\\\\folder', '[]', 1.0, 'auto_grab')
             RETURNING id",
        )
        .bind(attempt_id)
        .fetch_one(store.pool())
        .await
        .unwrap();
        (wanted_id, candidate_id)
    }

    #[tokio::test]
    async fn grab_is_idempotent_by_batch_id() {
        let (pipe, _clock) = pipeline().await;
        let (wanted_id, candidate_id) = seed_wanted(&pipe.store).await;
        let id1 = pipe
            .grab(wanted_id, candidate_id, "batch-a", "dest-a")
            .await
            .unwrap();
        let id2 = pipe
            .grab(wanted_id, candidate_id, "batch-a", "dest-a")
            .await
            .unwrap();
        assert_eq!(id1, id2, "duplicate grab must return same id");
    }

    #[tokio::test]
    async fn slskd_sees_409_on_duplicate_batch_id() {
        let (pipe, _clock) = pipeline().await;
        let (wanted_id, candidate_id) = seed_wanted(&pipe.store).await;
        pipe.grab(wanted_id, candidate_id, "batch-b", "dest-b")
            .await
            .unwrap();
        let result = pipe.slskd.enqueue_batch("batch-b", "dest-b").await.unwrap();
        assert!(
            matches!(result, EnqueueResult::AlreadyExists),
            "fake slskd must remember the batch"
        );
    }

    #[tokio::test]
    async fn hand_off_is_idempotent_by_local_dir() {
        let (pipe, _clock) = pipeline().await;
        let (wanted_id, candidate_id) = seed_wanted(&pipe.store).await;
        let grab_id = pipe
            .grab(wanted_id, candidate_id, "batch-handoff", "dest-handoff")
            .await
            .unwrap();
        pipe.hand_off(grab_id, "/local/a").await.unwrap();
        pipe.hand_off(grab_id, "/local/a").await.unwrap();
        assert_eq!(pipe.betanin.handoff_count(), 1);
    }

    #[tokio::test]
    async fn stalled_grab_detected_when_clock_advanced() {
        let (pipe, clock) = pipeline().await;
        let (wanted_id, candidate_id) = seed_wanted(&pipe.store).await;
        let grab_id = pipe
            .grab(wanted_id, candidate_id, "batch-c", "dest-c")
            .await
            .unwrap();
        // Simulate some progress.
        pipe.slskd.set_progress("batch-c", 100, 1000);
        pipe.poll(grab_id, "batch-c").await.unwrap();

        // Advance past the 30-minute stall threshold.
        clock.advance(Duration::from_secs(31 * 60));
        let stalled = pipe
            .reconcile_stalls(Duration::from_secs(30 * 60))
            .await
            .unwrap();
        assert_eq!(stalled, vec![grab_id]);
    }

    #[tokio::test]
    async fn retry_incomplete_handoffs_posts_betanin_again() {
        let (pipe, _clock) = pipeline().await;
        let (wanted_id, candidate_id) = seed_wanted(&pipe.store).await;
        let grab_id = pipe
            .grab(wanted_id, candidate_id, "batch-retry", "dest-retry")
            .await
            .unwrap();
        let _handoff_id = pipe
            .store
            .insert_handoff(grab_id, "/local/b")
            .await
            .unwrap();
        assert_eq!(pipe.betanin.handoff_count(), 0);

        pipe.retry_incomplete_handoffs().await.unwrap();
        assert_eq!(pipe.betanin.handoff_count(), 1);

        let h = pipe
            .store
            .get_handoff_by_local_dir("/local/b")
            .await
            .unwrap()
            .unwrap();
        assert_eq!(h.betanin_status, Some(200));
    }
}
