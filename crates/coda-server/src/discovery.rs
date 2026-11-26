//! Scheduled discovery: turn enabled watches into `wanted` rows.
//!
//! Each watch becomes a daily `discover_watch` job. The handler queries the
//! MusicBrainz replica for the watch's release groups, checks beets
//! ownership for each, and upserts any non-owned groups into the wanted
//! table (ON CONFLICT DO NOTHING, so a grab already in flight is never
//! disturbed). It then logs the counts and schedules the next run 24 hours
//! later.
//!
//! On server startup, `seed_discovery_jobs` ensures every enabled watch has
//! at least one pending job so a restart never silently drops scheduled work.

use std::collections::HashSet;

use crate::ownership::Ownership;
use anyhow::{Context, Result};
use coda_core::WantedSource;
use coda_core::job::{Job, JobQueue};
use coda_mb::{MbReplica, TypeFilter};
use uuid::Uuid;

/// Dispatch a `discover_watch` job to its handler.
pub async fn handle_job(
    queue: &JobQueue,
    mb: &MbReplica,
    ownership: &Ownership,
    job: Job,
) -> Result<()> {
    match job.kind.as_str() {
        "discover_watch" => run_discover_watch(queue, mb, ownership, &job).await,
        _ => anyhow::bail!("unknown job kind {:?}", job.kind),
    }
}

async fn run_discover_watch(
    queue: &JobQueue,
    mb: &MbReplica,
    ownership: &Ownership,
    job: &Job,
) -> Result<()> {
    let payload: serde_json::Value = serde_json::from_str(&job.payload)
        .with_context(|| format!("parsing discover_watch payload: {}", job.payload))?;
    let watch_id: i64 = payload["watch_id"]
        .as_i64()
        .context("missing watch_id in discover_watch payload")?;

    let store = queue.store();

    let watches = store.list_watches().await?;
    let Some(watch) = watches.into_iter().find(|w| w.id == watch_id) else {
        tracing::warn!(watch_id, "discover_watch: watch not found, skipping");
        return Ok(());
    };
    if !watch.enabled {
        tracing::info!(
            watch_id,
            name = watch.name,
            "discover_watch: watch disabled, skipping"
        );
        return Ok(());
    }

    let mbid = Uuid::parse_str(&watch.mbid)
        .with_context(|| format!("invalid mbid {:?} for watch {watch_id}", watch.mbid))?;
    let filter = type_filter_from_json(&watch.filters);

    let groups = match watch.kind.as_str() {
        "label" => mb.label_release_groups(mbid, &filter).await?,
        "series" => mb.series_release_groups(mbid).await?,
        "artist" => mb.artist_release_groups(mbid, &filter).await?,
        "release_group" => mb.release_groups_by_mbids(&[mbid]).await?,
        other => anyhow::bail!("unknown watch kind {other:?} for watch {watch_id}"),
    };

    let total = groups.len();
    let mut owned_count = 0usize;
    let mut added_count = 0usize;

    // One batched decision check for the whole watch. A read that fails
    // fails the job, which is retried: adding on a guess queues duplicates.
    let ids: Vec<Uuid> = groups.iter().map(|g| g.mbid).collect();
    let held = ownership.at_decision(&ids).await?;

    for g in &groups {
        let rg_mbid = g.mbid.to_string();
        if held.contains_key(&g.mbid) {
            owned_count += 1;
        } else {
            let was_new = store
                .add_wanted(&rg_mbid, WantedSource::Watch, Some(watch_id))
                .await?;
            if was_new {
                added_count += 1;
            }
        }
    }

    let wanted_count = total - owned_count;
    store.mark_watch_run(watch_id).await?;

    // This is the summary the UI shows; keep the format stable.
    tracing::info!(
        watch_id,
        name = watch.name,
        total,
        owned = owned_count,
        wanted = wanted_count,
        new = added_count,
        "{}: {} releases, {} owned, {} wanted",
        watch.name,
        total,
        owned_count,
        wanted_count,
    );

    // Schedule the next daily run, unless a run is already pending: saving
    // the watch while this one ran queues a fresh run, and that run schedules
    // the next day itself. Without the check each re-save would leave one
    // more daily job behind.
    if !has_pending_run(queue, watch_id).await? {
        let next_run =
            sqlx::query_scalar::<_, String>("SELECT strftime('%Y-%m-%dT%H:%M:%fZ','now','+1 day')")
                .fetch_one(store.pool())
                .await?;
        queue
            .enqueue_at("discover_watch", &job.payload, &next_run)
            .await?;
    }

    Ok(())
}

/// Parse the watch's `filters` JSON into a [`TypeFilter`].
///
/// Falls back to [`TypeFilter::default`] when the JSON is empty or malformed,
/// which matches the fork's label-watch defaults: albums and EPs, excluding
/// compilations, live albums, remixes, and DJ-mixes.
pub(crate) fn type_filter_from_json(json: &str) -> TypeFilter {
    let v: serde_json::Value = serde_json::from_str(json).unwrap_or_default();
    let strings = |key: &str| -> Vec<String> {
        v.get(key)
            .and_then(|a| a.as_array())
            .map(|arr| {
                arr.iter()
                    .filter_map(|x| x.as_str().map(str::to_string))
                    .collect()
            })
            .unwrap_or_default()
    };
    let primary = strings("primary");
    if primary.is_empty() {
        // Empty filters JSON (e.g. series watches) or malformed: use defaults.
        return TypeFilter::default();
    }
    TypeFilter {
        primary,
        excluded_secondary: strings("excluded_secondary"),
        official_only: v
            .get("official_only")
            .and_then(|b| b.as_bool())
            .unwrap_or(true),
        exclude_various_artists: v
            .get("exclude_various_artists")
            .and_then(|b| b.as_bool())
            .unwrap_or(true),
    }
}

/// Ensure every enabled watch has at least one pending discovery job.
///
/// Called on startup so a server restart never drops scheduled work. A watch
/// whose next daily run is already pending keeps it: a restart must not run
/// every label watch at once.
pub async fn seed_discovery_jobs(jobs: &JobQueue) -> Result<()> {
    let store = jobs.store();
    let watches = store.list_watches().await?;
    for watch in watches {
        if watch.enabled
            && !has_pending_run(jobs, watch.id).await?
            && !is_running(jobs, watch.id).await?
        {
            enqueue_now(jobs, watch.id, &watch.name).await?;
        }
    }
    Ok(())
}

/// Run discovery for a watch now: called when a watch is added or its filter
/// changes, so the new albums are wanted within seconds rather than at the
/// next daily run. A pending run, including tomorrow's, is replaced by an
/// immediate one, which schedules the following day itself. A run already
/// in progress may have read the old filter, so it does not count.
pub(crate) async fn discover_now(jobs: &JobQueue, watch_id: i64, name: &str) -> Result<()> {
    sqlx::query(
        "DELETE FROM job \
         WHERE kind = 'discover_watch' AND status = 'pending' \
           AND json_extract(payload, '$.watch_id') = ?1",
    )
    .bind(watch_id)
    .execute(jobs.store().pool())
    .await?;
    enqueue_now(jobs, watch_id, name).await
}

async fn enqueue_now(jobs: &JobQueue, watch_id: i64, name: &str) -> Result<()> {
    let payload = serde_json::json!({"watch_id": watch_id}).to_string();
    jobs.enqueue("discover_watch", &payload).await?;
    tracing::info!(watch_id, name, "scheduled immediate discovery");
    Ok(())
}

async fn has_pending_run(jobs: &JobQueue, watch_id: i64) -> Result<bool> {
    count_runs(jobs, watch_id, "status = 'pending'").await
}

async fn is_running(jobs: &JobQueue, watch_id: i64) -> Result<bool> {
    count_runs(jobs, watch_id, "status = 'running'").await
}

async fn count_runs(jobs: &JobQueue, watch_id: i64, status: &'static str) -> Result<bool> {
    // `json_extract` on the payload: cheap at a few dozen watches.
    let sql = format!(
        "SELECT count(*) FROM job WHERE kind = 'discover_watch' AND {status} \
           AND json_extract(payload, '$.watch_id') = ?1"
    );
    let n: i64 = sqlx::query_scalar(sqlx::AssertSqlSafe(sql))
        .bind(watch_id)
        .fetch_one(jobs.store().pool())
        .await?;
    Ok(n > 0)
}

/// Watches whose discovery is running or due now, so a page can show that
/// albums are still being added and poll until they are. Tomorrow's
/// scheduled run does not count.
pub(crate) async fn discovering_watch_ids(store: &coda_core::Store) -> Result<HashSet<i64>> {
    let ids: Vec<i64> = sqlx::query_scalar(
        "SELECT DISTINCT json_extract(payload, '$.watch_id') FROM job \
         WHERE kind = 'discover_watch' \
           AND (status = 'running' OR (status = 'pending' AND run_after <= ?1))",
    )
    .bind(store.now_iso())
    .fetch_all(store.pool())
    .await?;
    Ok(ids.into_iter().collect())
}

#[cfg(test)]
mod tests {
    use super::*;
    use coda_core::WatchKind;

    const HEAVENSOULS: &str = "de15ecbf-aee4-42e5-97c6-b538087a87dd";
    /// heavensouls' 13 release groups that pass FILTER, of 15. The other two
    /// are "mixtape 1" (Other) and "cantu of the sower" (DJ-mix). coda keeps
    /// grabbing these, so the test expects them minus what beets holds now.
    const HEAVENSOULS_MATCHING: [&str; 13] = [
        "0d1be85f-6d81-4c07-ab40-d408eb012684",
        "49fb8143-dcc6-475d-9956-a608892abc3f",
        "511f70fc-f4cd-449b-bb73-05c526332386",
        "60f74b78-d8df-429a-b083-9e42b19063d4",
        "991a5fd6-a202-4a86-993c-7d0d06c97aa1",
        "aa320b48-b487-4485-82ba-b9bcad256b15",
        "aba09952-8a11-492f-91b7-9cb6db43cf50",
        "aea2b89a-2e7f-4594-a155-b8f752fbadf6",
        "aef0d1df-4f99-4f7f-a803-c707d81087d1",
        "b8450175-9873-49c1-b65e-a4600cde1c62",
        "c405b73b-586a-41fa-b44a-fe9e0264f281",
        "e8203ca9-83fd-48d4-b669-c0aea15c9b67",
        "fc907b91-0ec5-4ae3-9acc-07e9d7814b41",
    ];
    const FILTER: &str = r#"{"primary":["Album","EP","Single"],
        "excluded_secondary":["Compilation","Live","Remix","DJ-mix"],"official_only":true}"#;

    async fn jobs_for(jobs: &JobQueue, watch_id: i64) -> Vec<(String, String)> {
        sqlx::query_as(
            "SELECT status, run_after FROM job WHERE kind = 'discover_watch' \
               AND json_extract(payload, '$.watch_id') = ?1 ORDER BY id",
        )
        .bind(watch_id)
        .fetch_all(jobs.store().pool())
        .await
        .unwrap()
    }

    /// Saving a watch whose next run is tomorrow runs it now, and the run
    /// leaves exactly one daily job behind.
    #[tokio::test]
    async fn saving_a_watch_runs_discovery_now_and_keeps_one_daily_job() {
        let Some(state) = crate::hydrator::live_state().await else {
            return;
        };
        let (mb, _) = state.hydrator.sources();
        let ownership = state.hydrator.ownership();
        let jobs = &state.jobs;
        let id = state
            .store
            .upsert_watch(WatchKind::Artist, HEAVENSOULS, "heavensouls", FILTER)
            .await
            .unwrap();
        // As after a finished run: only tomorrow's job is pending.
        jobs.enqueue_at(
            "discover_watch",
            &format!(r#"{{"watch_id":{id}}}"#),
            "2999-01-01T00:00:00.000Z",
        )
        .await
        .unwrap();
        assert!(
            !discovering_watch_ids(&state.store)
                .await
                .unwrap()
                .contains(&id)
        );

        discover_now(jobs, id, "heavensouls").await.unwrap();
        let pending = jobs_for(jobs, id).await;
        assert_eq!(
            pending,
            vec![("pending".into(), "1970-01-01T00:00:00.000Z".into())]
        );
        assert!(
            discovering_watch_ids(&state.store)
                .await
                .unwrap()
                .contains(&id)
        );

        let job_id: i64 = sqlx::query_scalar("SELECT id FROM job WHERE status = 'pending'")
            .fetch_one(state.store.pool())
            .await
            .unwrap();
        sqlx::query("UPDATE job SET status = 'done' WHERE id = ?1")
            .bind(job_id)
            .execute(state.store.pool())
            .await
            .unwrap();
        let job = Job {
            id: job_id,
            kind: "discover_watch".into(),
            payload: format!(r#"{{"watch_id":{id}}}"#),
            attempts: 1,
        };
        handle_job(jobs, mb, ownership, job.clone()).await.unwrap();

        let wanted: Vec<String> = sqlx::query_scalar(
            "SELECT rg_mbid FROM wanted WHERE source_watch_id = ?1 ORDER BY rg_mbid",
        )
        .bind(id)
        .fetch_all(state.store.pool())
        .await
        .unwrap();
        let ids: Vec<Uuid> = HEAVENSOULS_MATCHING
            .iter()
            .map(|m| Uuid::parse_str(m).unwrap())
            .collect();
        let held = ownership.at_decision(&ids).await.unwrap();
        let expected: Vec<String> = ids
            .iter()
            .filter(|m| !held.contains_key(m))
            .map(Uuid::to_string)
            .collect();
        assert_eq!(wanted, expected);

        let after: Vec<String> = jobs_for(jobs, id).await.into_iter().map(|j| j.0).collect();
        assert_eq!(after, vec!["done", "pending"], "one daily run scheduled");
        assert!(
            !discovering_watch_ids(&state.store)
                .await
                .unwrap()
                .contains(&id)
        );

        // A save during that run queued another: the run must not add a second.
        discover_now(jobs, id, "heavensouls").await.unwrap();
        handle_job(jobs, mb, ownership, job).await.unwrap();
        let pending = jobs_for(jobs, id)
            .await
            .into_iter()
            .filter(|j| j.0 == "pending")
            .count();
        assert_eq!(pending, 1);
    }
}
