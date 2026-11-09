//! Keeps the wanted list honest: an item beets already holds is closed as
//! `owned`, whatever put it there.
//!
//! Ownership was only checked at search and grab time, so anything not being
//! searched (2,200 items seeded from Lidarr, albums imported by hand, a
//! rediscovered group) sat in `wanted` forever. This job re-checks every open
//! item against beets on a timer. It never writes beets and never closes an
//! item on a beets error: unreadable means unknown, not missing.

use std::collections::HashSet;

use crate::ownership::Ownership;
use anyhow::Result;
use coda_core::job::JobQueue;
use coda_core::{Store, WantedState};
use uuid::Uuid;

pub(crate) const JOB_KIND: &str = "owned_sweep";
const ACTOR: &str = "owned-sweep";
/// Beets is read at the sweep, not cached, so the interval only bounds how
/// long an imported album stays listed as wanted.
const INTERVAL_HOURS: u32 = 6;

pub(crate) async fn seed(jobs: &JobQueue) -> Result<()> {
    if !jobs.has_pending_or_running(JOB_KIND).await? {
        jobs.enqueue(JOB_KIND, "{}").await?;
    }
    Ok(())
}

pub(crate) async fn handle(queue: &JobQueue, ownership: &Ownership) -> Result<()> {
    // Reschedule whatever happens, or one beets outage would end the sweep
    // until the next restart.
    let result = sweep(queue.store(), ownership).await;
    let next: String = sqlx::query_scalar("SELECT strftime('%Y-%m-%dT%H:%M:%fZ','now',?1)")
        .bind(format!("+{INTERVAL_HOURS} hours"))
        .fetch_one(queue.store().pool())
        .await?;
    queue.enqueue_at(JOB_KIND, "{}", &next).await?;
    match result {
        Ok(closed) => tracing::info!(closed, "owned sweep done"),
        Err(e) => {
            tracing::warn!(error = %e, "owned sweep skipped; nothing was closed on a failed read")
        }
    }
    Ok(())
}

/// Returns how many items were closed.
async fn sweep(store: &Store, ownership: &Ownership) -> Result<usize> {
    let open = store.wanted_open_for_ownership().await?;
    let ids: Vec<Uuid> = open
        .iter()
        .filter_map(|(_, rg, _)| Uuid::parse_str(rg).ok())
        .collect();
    let owned: HashSet<String> = ownership
        .at_decision(&ids)
        .await?
        .into_keys()
        .map(|g| g.to_string())
        .collect();
    close_owned(store, &open, &owned).await
}

/// Close each open item whose group is in `owned`. An item that moved on
/// since the read (a search claimed it, the user paused it) is left alone.
async fn close_owned(
    store: &Store,
    open: &[(i64, String, WantedState)],
    owned: &HashSet<String>,
) -> Result<usize> {
    let mut closed = 0;
    for (id, rg, from) in open {
        if owned.contains(rg)
            && store
                .set_wanted_state_if(
                    *id,
                    *from,
                    WantedState::Owned,
                    "already in the beets library",
                    ACTOR,
                )
                .await?
        {
            closed += 1;
        }
    }
    Ok(closed)
}

#[cfg(test)]
mod tests {
    use super::*;
    use coda_core::WantedSource;

    #[tokio::test]
    async fn owned_items_close_and_the_rest_stay_open() {
        let state = crate::test_state().await;
        let s = &state.store;
        for rg in ["rg-owned", "rg-missing", "rg-unavailable", "rg-paused"] {
            s.add_wanted(rg, WantedSource::Seed, None).await.unwrap();
        }
        let id_of =
            |rg: &'static str| async move { s.wanted_by_rg_mbid(rg).await.unwrap().unwrap().id };
        s.set_wanted_state(
            id_of("rg-unavailable").await,
            WantedState::Unavailable,
            "t",
            "t",
        )
        .await
        .unwrap();
        s.set_wanted_state(id_of("rg-paused").await, WantedState::Paused, "t", "t")
            .await
            .unwrap();

        let open = s.wanted_open_for_ownership().await.unwrap();
        assert_eq!(open.len(), 3, "paused items are not swept");

        let owned: HashSet<String> = ["rg-owned", "rg-unavailable", "rg-paused"]
            .map(String::from)
            .into();
        assert_eq!(close_owned(s, &open, &owned).await.unwrap(), 2);

        let state_of =
            |rg: &'static str| async move { s.wanted_by_rg_mbid(rg).await.unwrap().unwrap().state };
        assert_eq!(state_of("rg-owned").await, "owned");
        assert_eq!(state_of("rg-unavailable").await, "owned");
        assert_eq!(state_of("rg-missing").await, "wanted");
        assert_eq!(state_of("rg-paused").await, "paused");
    }

    /// Against the real beets library and replica: a group beets holds is
    /// closed, a made-up one stays wanted. Values, not counts.
    #[tokio::test]
    async fn live_sweep_closes_a_real_owned_group_only() {
        let Some(state) = crate::hydrator::live_state().await else {
            return;
        };
        let db = std::env::var("CODA_BEETS_DB").unwrap_or_else(|_| {
            format!(
                "{}/.config/beets/library.db",
                std::env::var("HOME").unwrap()
            )
        });
        let beets_pool = sqlx::sqlite::SqlitePoolOptions::new()
            .connect_with(
                sqlx::sqlite::SqliteConnectOptions::new()
                    .filename(&db)
                    .read_only(true),
            )
            .await
            .unwrap();
        let real: String = sqlx::query_scalar(
            "SELECT mb_releasegroupid FROM albums WHERE mb_releasegroupid != '' LIMIT 1",
        )
        .fetch_one(&beets_pool)
        .await
        .unwrap();
        let fake = Uuid::new_v4().to_string();

        for rg in [&real, &fake] {
            state
                .store
                .add_wanted(rg, WantedSource::Seed, None)
                .await
                .unwrap();
        }
        assert_eq!(
            sweep(&state.store, state.hydrator.ownership())
                .await
                .unwrap(),
            1
        );
        let st = |rg: String| {
            let s = state.store.clone();
            async move { s.wanted_by_rg_mbid(&rg).await.unwrap().unwrap().state }
        };
        assert_eq!(st(real).await, "owned");
        assert_eq!(st(fake).await, "wanted");
    }
}
