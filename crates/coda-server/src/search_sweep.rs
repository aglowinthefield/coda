//! Background search sweep: the Lidarr-style "look for what's missing" loop.
//!
//! Every few minutes it queues a small batch of background searches for the
//! wanted items most due (see `Store::wanted_due_for_search`), and only when
//! the previous batch has drained. The governor still paces each search, so
//! this bounds the queue, not the rate: a deep backlog of search jobs would
//! hold the job runner for hours while discovery, backups and pruning wait.
//! It starts searches only. Whether a result is grabbed is `auto_grab_floor`,
//! which stays at its unreachable default until someone lowers it.

use anyhow::Result;
use coda_core::job::JobQueue;

use crate::grab::Grabber;
use crate::hydrator::MbHydrator;
use crate::search::{self, Priority, SearchJob};

pub(crate) const JOB_KIND: &str = "search_sweep";
const INTERVAL_MINUTES: u32 = 10;
/// Searches queued per tick, and the backlog above which a tick queues none.
/// At the default 120 s governor rate a batch of 5 takes about 10 minutes, so
/// the queue is empty again by the next tick.
const BATCH: i64 = 5;

pub(crate) async fn seed(jobs: &JobQueue) -> Result<()> {
    if !jobs.has_pending_or_running(JOB_KIND).await? {
        jobs.enqueue(JOB_KIND, "{}").await?;
    }
    Ok(())
}

/// `slskd_configured` is false when there is no searcher: the job still
/// reschedules, so adding the key later needs no restart of the schedule.
pub(crate) async fn handle(
    queue: &JobQueue,
    slskd_configured: bool,
    grabber: Option<&Grabber<MbHydrator>>,
) -> Result<()> {
    if let Some(g) = grabber {
        match grab_deferred(queue, g).await {
            Ok(0) => {}
            Ok(n) => tracing::info!(grabbed = n, "search sweep started deferred auto-grabs"),
            Err(e) => tracing::warn!(error = %e, "deferred auto-grabs failed"),
        }
    }
    let result = tick(queue, slskd_configured).await;
    let next: String = sqlx::query_scalar("SELECT strftime('%Y-%m-%dT%H:%M:%fZ','now',?1)")
        .bind(format!("+{INTERVAL_MINUTES} minutes"))
        .fetch_one(queue.store().pool())
        .await?;
    queue.enqueue_at(JOB_KIND, "{}", &next).await?;
    match result {
        Ok(0) => {}
        Ok(queued) => tracing::info!(queued, "search sweep queued searches"),
        Err(e) => tracing::warn!(error = %e, "search sweep tick failed"),
    }
    Ok(())
}

/// Auto-grabs the limits deferred: an item whose search found an `auto_grab`
/// candidate while the simultaneous or daily cap was full stays in
/// `candidates`, and nothing else would pick it up again.  Also catches any
/// item searched before the floor was lowered, once its stored verdict
/// qualifies.
async fn grab_deferred(queue: &JobQueue, grabber: &Grabber<MbHydrator>) -> Result<usize> {
    let room = grabber.auto_capacity().await?;
    if room <= 0 {
        return Ok(0);
    }
    let floor = queue.store().auto_grab_floor().await?;
    let mut started = 0;
    for id in queue.store().wanted_awaiting_auto_grab(floor, room).await? {
        if grabber.auto_grab(id).await?.is_some() {
            started += 1;
        }
    }
    Ok(started)
}

async fn tick(queue: &JobQueue, slskd_configured: bool) -> Result<usize> {
    let store = queue.store();
    if !slskd_configured || store.is_acquisition_paused().await? {
        return Ok(0);
    }
    let backlog: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM job WHERE kind = ?1 AND status IN ('pending', 'running')",
    )
    .bind(search::JOB_KIND)
    .fetch_one(store.pool())
    .await?;
    if backlog >= BATCH {
        return Ok(0);
    }
    let due = store.wanted_due_for_search(BATCH - backlog).await?;
    for &wanted_id in &due {
        let payload = serde_json::to_string(&SearchJob {
            wanted_id,
            priority: Priority::Background,
        })?;
        queue.enqueue(search::JOB_KIND, &payload).await?;
    }
    Ok(due.len())
}

#[cfg(test)]
mod tests {
    use super::*;
    use coda_core::WantedSource;

    #[tokio::test]
    async fn queues_a_batch_then_waits_for_it_to_drain() {
        let state = crate::test_state().await;
        for i in 0..8 {
            state
                .store
                .add_wanted(&format!("rg-{i}"), WantedSource::Seed, None)
                .await
                .unwrap();
        }
        assert_eq!(tick(&state.jobs, true).await.unwrap(), 5);
        assert_eq!(tick(&state.jobs, true).await.unwrap(), 0, "backlog full");
    }

    #[tokio::test]
    async fn does_nothing_when_paused_or_without_slskd() {
        let state = crate::test_state().await;
        state
            .store
            .add_wanted("rg", WantedSource::Seed, None)
            .await
            .unwrap();
        assert_eq!(tick(&state.jobs, false).await.unwrap(), 0);
        state.store.set_acquisition_paused(true).await.unwrap();
        assert_eq!(tick(&state.jobs, true).await.unwrap(), 0);
    }
}
