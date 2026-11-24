//! Background jobs: dispatch by kind, and the startup seeding that makes sure
//! every recurring job has a pending row.
//!
//! A new job kind adds one arm to `CodaJobHandler::handle` and, if it
//! recurs, one block to `seed`.

use anyhow::{Context, Result};
use coda_core::job::{HandlerFuture, Job, JobHandler, JobQueue};
use coda_mb::MbReplica;

use crate::discovery;
use crate::hydrator::MbHydrator;
use crate::owned_sweep;
use crate::ownership::Ownership;
use crate::routes::auth;
use crate::search::{self, Searcher};
use crate::search_sweep;

///
/// Clone is cheap: every inner type is reference-counted.
#[derive(Clone)]
pub(crate) struct CodaJobHandler {
    pub(crate) queue: JobQueue,
    pub(crate) mb: MbReplica,
    pub(crate) ownership: Ownership,
    pub(crate) backup_config: Option<coda_core::backup::BackupConfig>,
    /// None when slskd is not configured.
    pub(crate) searcher: Option<Searcher<MbHydrator>>,
}

impl JobHandler for CodaJobHandler {
    fn handle(&self, job: Job) -> HandlerFuture {
        let queue = self.queue.clone();
        let mb = self.mb.clone();
        let ownership = self.ownership.clone();
        let backup_config = self.backup_config.clone();
        let searcher = self.searcher.clone();
        Box::pin(async move {
            match job.kind.as_str() {
                "prune_attempts" => prune_attempts(&queue).await,
                MB_DERIVE => mb_derive(&queue, &mb).await,
                search_sweep::JOB_KIND => {
                    let grabber = searcher.as_ref().and_then(|s| s.grabber.as_ref());
                    search_sweep::handle(&queue, searcher.is_some(), grabber).await
                }
                owned_sweep::JOB_KIND => owned_sweep::handle(&queue, &ownership).await,
                "purge_sessions" => auth::purge_sessions(&queue).await,
                "backup" => {
                    let Some(config) = backup_config else {
                        anyhow::bail!("backup job scheduled but CODA_BACKUP_DIR not set");
                    };
                    coda_core::backup::run_backup(queue.store().pool(), &config).await?;
                    let next = time::OffsetDateTime::now_utc() + time::Duration::hours(24);
                    let next_str = coda_core::clock::to_rfc3339_millis(next);
                    queue.enqueue_at("backup", "{}", &next_str).await?;
                    Ok(())
                }
                search::JOB_KIND => match searcher {
                    Some(s) => s.handle(job).await,
                    None => anyhow::bail!("search job queued but CODA_SLSKD_API_KEY is not set"),
                },
                _ => discovery::handle_job(&queue, &mb, &ownership, job).await,
            }
        })
    }
}

/// Apply the attempt retention rule, then schedule the next run in 24 hours.
async fn prune_attempts(queue: &JobQueue) -> Result<()> {
    let store = queue.store();
    let deleted = store.prune_old_attempts().await?;
    tracing::info!(deleted, "pruned stale attempt rows");
    let next: String =
        sqlx::query_scalar("SELECT strftime('%Y-%m-%dT%H:%M:%fZ','now','+24 hours')")
            .fetch_one(store.pool())
            .await?;
    queue.enqueue_at("prune_attempts", "{}", &next).await?;
    Ok(())
}

const MB_DERIVE: &str = "mb_derive";

/// Rebuild coda's derived MusicBrainz tables (ADR 0009) on the mirror, daily.
///
/// The mirror replicates hourly, so a daily rebuild keeps "newest in
/// MusicBrainz" within a day of MusicBrainz itself. The next run is queued
/// first so a failed rebuild still leaves one scheduled.
async fn mb_derive(queue: &JobQueue, mb: &MbReplica) -> Result<()> {
    let next = time::OffsetDateTime::now_utc() + time::Duration::hours(24);
    queue
        .enqueue_at(MB_DERIVE, "{}", &coda_core::clock::to_rfc3339_millis(next))
        .await?;
    let started = std::time::Instant::now();
    mb.refresh_derived()
        .await
        .context("rebuilding derived MusicBrainz tables")?;
    tracing::info!(elapsed = ?started.elapsed(), "rebuilt derived MusicBrainz tables");
    Ok(())
}

/// Make sure every recurring job has a pending row before the runner starts,
/// so a restart never silently drops scheduled work.
pub(crate) async fn seed(
    jobs: &JobQueue,
    backup_config: Option<&coda_core::backup::BackupConfig>,
) -> Result<()> {
    auth::ensure_purge_scheduled(jobs).await?;

    // Before starting the runner: ensure every enabled watch has a pending job
    // so a server restart never silently drops scheduled work.
    discovery::seed_discovery_jobs(jobs)
        .await
        .context("seeding discovery jobs")?;

    // Schedule the first snapshot for the next 02:00 UTC when backups are configured.
    if let Some(config) = backup_config {
        let has_pending: i64 = sqlx::query_scalar(
            "SELECT count(*) FROM job WHERE kind = 'backup' AND status IN ('pending','running')",
        )
        .fetch_one(jobs.store().pool())
        .await?;
        if has_pending == 0 {
            let now = time::OffsetDateTime::now_utc();
            let mut next = now.replace_time(time::macros::time!(02:00));
            if next <= now {
                next += time::Duration::days(1);
            }
            let next_str = coda_core::clock::to_rfc3339_millis(next);
            jobs.enqueue_at("backup", "{}", &next_str).await?;
            tracing::info!(dir = %config.dir.display(), next = %next_str, "scheduled nightly backup");
        }
    }

    // Enqueue the first prune at startup, unless one is already pending or
    // running (e.g. after a restart while the job was in flight).
    if !jobs.has_pending_or_running("prune_attempts").await? {
        jobs.enqueue("prune_attempts", "{}").await?;
    }
    if !jobs.has_pending_or_running(MB_DERIVE).await? {
        jobs.enqueue(MB_DERIVE, "{}").await?;
    }
    owned_sweep::seed(jobs).await?;
    search_sweep::seed(jobs).await?;
    Ok(())
}
