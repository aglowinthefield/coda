//! Background search sweep: the Lidarr-style "look for what's missing" loop.
//!
//! Every few minutes it queues a small batch of background searches for the
//! wanted items most due (see `Store::wanted_due_for_search`), and only when
//! the previous batch has drained. The governor still paces each search, so
//! this bounds the queue, not the rate: a deep backlog of search jobs would
//! hold the job runner for hours while discovery, backups and pruning wait.
//! It starts searches only. Whether a result is grabbed is `auto_grab_floor`,
//! which stays at its unreachable default until someone lowers it.

use std::time::Duration;

use anyhow::Result;
use coda_core::job::JobQueue;

use crate::grab::{GrabOutcome, Grabber};
use crate::hydrator::MbHydrator;
use crate::search::{self, Catalog, Priority, SearchJob};

pub(crate) const JOB_KIND: &str = "search_sweep";
pub(crate) const INTERVAL: Duration = Duration::from_mins(10);
/// Searches queued per tick, and the backlog above which a tick queues none.
/// At the default 120 s governor rate a batch of 5 takes about 10 minutes, so
/// the queue is empty again by the next tick.
const BATCH: i64 = 5;

/// `slskd_configured` is false when there is no searcher.
pub(crate) async fn handle(
    queue: &JobQueue,
    slskd_configured: bool,
    grabber: Option<&Grabber<MbHydrator>>,
) {
    if let Some(g) = grabber {
        match grab_deferred(g).await {
            Ok(0) => {}
            Ok(n) => tracing::info!(grabbed = n, "search sweep started deferred auto-grabs"),
            Err(e) => tracing::warn!(error = %e, "deferred auto-grabs failed"),
        }
    }
    match tick(queue, slskd_configured).await {
        Ok(0) => {}
        Ok(queued) => tracing::info!(queued, "search sweep queued searches"),
        Err(e) => tracing::warn!(error = %e, "search sweep tick failed"),
    }
}

/// Auto-grabs the limits or a full disk deferred: an item whose search found
/// an `auto_grab` candidate at such a time stays in
/// `candidates`, and nothing else would pick it up again.  Also catches any
/// item searched before the floor was lowered, once its stored verdict
/// qualifies.
async fn grab_deferred<C: Catalog>(grabber: &Grabber<C>) -> Result<i64> {
    let room = grabber.auto_capacity().await?;
    if room <= 0 || grabber.store.is_acquisition_paused().await? {
        return Ok(0);
    }
    let floor = grabber.store.auto_grab_floor().await?;
    let mut started = 0;
    // The smallest size that did not fit.  A full disk can defer thousands of
    // albums, so ask about the disk only for one smaller than that.
    let mut too_big = i64::MAX;
    for (id, size) in grabber.store.wanted_awaiting_auto_grab(floor).await? {
        if started >= room {
            break;
        }
        if size >= too_big {
            continue;
        }
        if grabber.space_shortage(size).await?.is_some() {
            too_big = size;
            continue;
        }
        match grabber.auto_grab(id).await? {
            // Takes no room: an album too big for the disk must not keep the
            // smaller ones behind it waiting.
            None | Some(GrabOutcome::Refused(_)) => {}
            Some(_) => started += 1,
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

    /// Neither limit lets an album that cannot fit block the ones behind it,
    /// and the limit still holds for those.
    #[tokio::test]
    async fn an_oversized_album_does_not_starve_smaller_ones() {
        use crate::grab::tests::{add_album, sized, space_checked, state};
        for limit in [1, 2] {
            let fx = space_checked(vec![sized("big", 1 << 60)]).await;
            let store = &fx.g.store;
            store
                .set_setting(coda_core::MAX_ACTIVE_GRABS_KEY, &limit.to_string())
                .await
                .unwrap();
            store
                .set_setting(coda_core::MAX_AUTO_GRABS_PER_DAY_KEY, "2")
                .await
                .unwrap();
            let mut small = Vec::new();
            for i in 0..3 {
                small.push(add_album(store, &format!("{i:032x}"), &[sized("small", 1000)]).await);
            }
            assert_eq!(grab_deferred(&fx.g).await.unwrap(), limit);
            assert_eq!(state(&fx.g, fx.wanted).await, "candidates");
            for (i, id) in (0..).zip(small) {
                let want = if i < limit { "grabbing" } else { "candidates" };
                assert_eq!(state(&fx.g, id).await, want, "limit {limit}, album {i}");
            }
        }
    }

    /// slskd refusing every request leaves the slots free; the sweep must
    /// still not send it one request per waiting album.
    #[tokio::test]
    async fn failed_grabs_use_up_the_room_of_a_sweep() {
        use crate::grab::tests::{add_album, sized, space_checked};
        let fx = space_checked(vec![sized("a", 1000)]).await;
        let store = &fx.g.store;
        store
            .set_setting(coda_core::MAX_ACTIVE_GRABS_KEY, "1")
            .await
            .unwrap();
        add_album(store, &format!("{:032x}", 1), &[sized("b", 1000)]).await;
        *fx.mock.enqueue.lock().unwrap() = 403;
        grab_deferred(&fx.g).await.unwrap();
        assert_eq!(fx.mock.log().len(), 1, "{:?}", fx.mock.log());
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

    /// An unreadable beets or replica fails a search at its ownership check,
    /// before it is stamped as searched, so the item stays due and the next
    /// tick retries it (#141).
    #[tokio::test]
    async fn a_search_failed_by_an_outage_is_queued_again() {
        let state = crate::test_state().await;
        let store = &state.store;
        let rg = uuid::Uuid::new_v4().to_string();
        store
            .add_wanted(&rg, WantedSource::Seed, None)
            .await
            .unwrap();
        let id = store.wanted_by_rg_mbid(&rg).await.unwrap().unwrap().id;
        assert_eq!(tick(&state.jobs, true).await.unwrap(), 1);

        let searcher = search::Searcher {
            store: store.clone(),
            governor: coda_core::governor::SearchGovernor::new(store.clone()),
            slskd: coda_slskd::SlskdClient::new("http://127.0.0.1:1", "test-key"),
            catalog: state.hydrator.clone(),
            events: state.event_tx.clone(),
            grabber: None,
        };
        let payload: String = sqlx::query_scalar("SELECT payload FROM job")
            .fetch_one(store.pool())
            .await
            .unwrap();
        let job = coda_core::job::Job {
            id: 1,
            kind: search::JOB_KIND.into(),
            payload,
            attempts: 5,
        };
        let err = searcher.handle(job).await.unwrap_err();
        // The test beets has no tables, so it is the source that fails here.
        assert!(format!("{err:#}").contains("unreadable"), "{err:#}");
        sqlx::query("UPDATE job SET status = 'failed', attempts = 5")
            .execute(store.pool())
            .await
            .unwrap();

        assert_eq!(tick(&state.jobs, true).await.unwrap(), 1);
        let queued: Vec<i64> = sqlx::query_scalar(
            "SELECT json_extract(payload, '$.wanted_id') FROM job WHERE status = 'pending'",
        )
        .fetch_all(store.pool())
        .await
        .unwrap();
        assert_eq!(queued, [id]);
    }
}
