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

use anyhow::{Context, Result};
use coda_beets::BeetsLibrary;
use coda_core::WantedSource;
use coda_core::job::{Job, JobQueue};
use coda_mb::{MbReplica, TypeFilter};
use uuid::Uuid;

/// Dispatch a `discover_watch` job to its handler.
pub async fn handle_job(
    queue: &JobQueue,
    mb: &MbReplica,
    beets: &BeetsLibrary,
    job: Job,
) -> Result<()> {
    match job.kind.as_str() {
        "discover_watch" => run_discover_watch(queue, mb, beets, &job).await,
        _ => anyhow::bail!("unknown job kind {:?}", job.kind),
    }
}

async fn run_discover_watch(
    queue: &JobQueue,
    mb: &MbReplica,
    beets: &BeetsLibrary,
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

    for g in &groups {
        let rg_mbid = g.mbid.to_string();

        // Two-step ownership check per AGENTS.md §Stage 3: fast release-group
        // lookup first (covers 99.5% of beets albums), then the per-release
        // fallback for the ~0.5% that carry no release-group MBID.
        let is_owned = if beets.owns_release_group(&rg_mbid, &[]).await?.is_some() {
            true
        } else {
            let releases = mb.release_mbids(g.mbid).await?;
            beets
                .owns_release_group(&rg_mbid, &releases)
                .await?
                .is_some()
        };

        if is_owned {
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

    // Schedule the next daily run. The payload is the same so the next job
    // carries the same watch_id.
    let next_run =
        sqlx::query_scalar::<_, String>("SELECT strftime('%Y-%m-%dT%H:%M:%fZ','now','+1 day')")
            .fetch_one(store.pool())
            .await?;
    queue
        .enqueue_at("discover_watch", &job.payload, &next_run)
        .await?;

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
/// Called on startup so a server restart never drops scheduled work.
pub async fn seed_discovery_jobs(jobs: &JobQueue) -> Result<()> {
    let store = jobs.store();
    let watches = store.list_watches().await?;
    for watch in watches {
        if watch.enabled {
            ensure_discovery_job(jobs, watch.id, &watch.name).await?;
        }
    }
    Ok(())
}

/// Enqueue an immediate discovery run for one watch unless one is already
/// pending or running. Also called when a watch is added, so monitoring an
/// artist queues its missing albums now rather than at the next restart.
/// Uses `json_extract` on the job payload; cheap at a few dozen watches.
pub(crate) async fn ensure_discovery_job(jobs: &JobQueue, watch_id: i64, name: &str) -> Result<()> {
    let pending: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM job \
         WHERE kind = 'discover_watch' \
           AND status IN ('pending','running') \
           AND json_extract(payload, '$.watch_id') = ?1",
    )
    .bind(watch_id)
    .fetch_one(jobs.store().pool())
    .await?;
    if pending == 0 {
        let payload = serde_json::json!({"watch_id": watch_id}).to_string();
        jobs.enqueue("discover_watch", &payload).await?;
        tracing::info!(watch_id, name, "scheduled immediate discovery");
    }
    Ok(())
}
