//! Background jobs: dispatch by kind, and the startup seeding that makes sure
//! every recurring job has a pending row.
//!
//! A new job kind adds one arm to `CodaJobHandler::handle` and, if it
//! recurs, one row to `RECURRING`.

use std::time::Duration;

use anyhow::{Context, Result};
use coda_core::Store;
use coda_core::job::{HandlerFuture, Job, JobHandler, JobQueue};
use coda_mb::MbReplica;

use crate::discovery;
use crate::hydrator::MbHydrator;
use crate::owned_sweep;
use crate::ownership::Ownership;
use crate::routes::auth;
use crate::search::{self, Searcher};
use crate::search_sweep;

pub(crate) const DAY: Duration = Duration::from_hours(24);
const PRUNE_ATTEMPTS: &str = "prune_attempts";
const PURGE_SESSIONS: &str = "purge_sessions";
const MB_DERIVE: &str = "mb_derive";
const BACKUP: &str = "backup";

/// Jobs that always recur, with an empty payload. `seed` starts each one and
/// `handle` queues its successor. `backup` and `discover_watch` are not here
/// because they stop when backups are unconfigured or the watch is gone.
const RECURRING: [(&str, Duration); 5] = [
    (PURGE_SESSIONS, DAY),
    (PRUNE_ATTEMPTS, DAY),
    (MB_DERIVE, DAY),
    (owned_sweep::JOB_KIND, owned_sweep::INTERVAL),
    (search_sweep::JOB_KIND, search_sweep::INTERVAL),
];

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
            if let Some((kind, every)) = RECURRING.iter().find(|(kind, _)| *kind == job.kind) {
                queue.schedule_next(kind, "{}", *every).await?;
            }
            match job.kind.as_str() {
                PRUNE_ATTEMPTS => prune_attempts(queue.store()).await,
                MB_DERIVE => mb_derive(&mb).await,
                search_sweep::JOB_KIND => {
                    let grabber = searcher.as_ref().and_then(|s| s.grabber.as_ref());
                    search_sweep::handle(&queue, searcher.is_some(), grabber).await;
                    Ok(())
                }
                owned_sweep::JOB_KIND => {
                    owned_sweep::handle(queue.store(), &ownership).await;
                    Ok(())
                }
                PURGE_SESSIONS => auth::purge_sessions(queue.store()).await,
                BACKUP => {
                    let Some(config) = backup_config else {
                        anyhow::bail!("backup job scheduled but CODA_BACKUP_DIR not set");
                    };
                    queue.schedule_next(BACKUP, "{}", DAY).await?;
                    coda_core::backup::run_backup(queue.store().pool(), &config).await?;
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

async fn prune_attempts(store: &Store) -> Result<()> {
    let deleted = store.prune_old_attempts().await?;
    tracing::info!(deleted, "pruned stale attempt rows");
    Ok(())
}

/// Rebuild coda's derived MusicBrainz tables (ADR 0009) on the mirror, daily.
///
/// The mirror replicates hourly, so a daily rebuild keeps "newest in
/// MusicBrainz" within a day of MusicBrainz itself.
async fn mb_derive(mb: &MbReplica) -> Result<()> {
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
    // Before starting the runner: ensure every enabled watch has a pending job
    // so a server restart never silently drops scheduled work.
    discovery::seed_discovery_jobs(jobs)
        .await
        .context("seeding discovery jobs")?;

    // Schedule the first snapshot for the next 02:00 UTC when backups are configured.
    if let Some(config) = backup_config
        && !jobs.has_pending_or_running(BACKUP, "{}").await?
    {
        let now = time::OffsetDateTime::now_utc();
        let mut next = now.replace_time(time::macros::time!(02:00));
        if next <= now {
            next += time::Duration::days(1);
        }
        let next_str = coda_core::clock::to_rfc3339_millis(next);
        jobs.enqueue_at(BACKUP, "{}", &next_str).await?;
        tracing::info!(dir = %config.dir.display(), next = %next_str, "scheduled nightly backup");
    }

    for (kind, _) in RECURRING {
        if !jobs.has_pending_or_running(kind, "{}").await? {
            jobs.enqueue(kind, "{}").await?;
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use coda_core::WatchKind;
    use coda_core::job::{JobRunner, JobRunnerConfig};

    use super::*;

    /// (kind, payload) of every pending job, and whether it is due later.
    async fn pending(jobs: &JobQueue) -> Vec<(String, String, bool)> {
        sqlx::query_as(
            "SELECT kind, payload, run_after > ?1 FROM job
              WHERE status = 'pending' ORDER BY kind, payload",
        )
        .bind(jobs.store().now_iso())
        .fetch_all(jobs.store().pool())
        .await
        .unwrap()
    }

    /// An outage outlasts every retry. Queuing the next run per attempt left
    /// production 11,636 `mb_derive` rows; queuing it only on success ended
    /// all 864 watches (#141). `test_state`'s replica is unreachable, and
    /// each local job is broken its own way.
    #[tokio::test]
    async fn a_recurring_job_that_fails_every_attempt_leaves_one_future_run() {
        let state = crate::test_state().await;
        let jobs = state.jobs.clone();
        let pool = state.store.pool();
        let mut watches = Vec::new();
        for mbid in [uuid::Uuid::new_v4(), uuid::Uuid::new_v4()] {
            let id = state
                .store
                .upsert_watch(WatchKind::Artist, &mbid.to_string(), "w", "{}")
                .await
                .unwrap();
            watches.push(format!(r#"{{"watch_id":{id}}}"#));
        }
        // Not a directory, so no snapshot can be written into it.
        let not_a_dir = std::env::temp_dir().join(format!("coda-nodir-{}", uuid::Uuid::new_v4()));
        std::fs::write(&not_a_dir, "").unwrap();
        let backup = coda_core::backup::BackupConfig {
            dir: not_a_dir.clone(),
            retention_days: 1,
            healthcheck_url: None,
        };
        seed(&jobs, Some(&backup)).await.unwrap();
        // The first backup is seeded for 02:00; run it with the rest.
        sqlx::query("UPDATE job SET run_after = '1970-01-01T00:00:00.000Z'")
            .execute(pool)
            .await
            .unwrap();
        sqlx::raw_sql("DROP TABLE session; ALTER TABLE attempt RENAME TO attempt_gone;")
            .execute(pool)
            .await
            .unwrap();

        let (mb, _) = state.hydrator.sources();
        let handler = CodaJobHandler {
            queue: jobs.clone(),
            mb: mb.clone(),
            ownership: state.hydrator.ownership().clone(),
            backup_config: Some(backup),
            searcher: None,
        };
        let config = JobRunnerConfig {
            retry_base: Duration::from_millis(1),
            max_attempts: 2,
            poll_interval: Duration::from_millis(5),
            ..JobRunnerConfig::default()
        };
        let (stop, stopped) = tokio::sync::watch::channel(false);
        let runner = tokio::spawn(JobRunner::new(jobs.clone(), handler, config).run(stopped));
        // Eight jobs seeded; the two sweeps swallow their errors and finish.
        tokio::time::timeout(Duration::from_secs(30), async {
            while sqlx::query_scalar::<_, i64>(
                "SELECT count(*) FROM job WHERE status IN ('done', 'failed')",
            )
            .fetch_one(pool)
            .await
            .unwrap()
                < 8
            {
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        })
        .await
        .unwrap();
        stop.send(true).unwrap();
        runner.await.unwrap();
        std::fs::remove_file(not_a_dir).unwrap();

        let failed: Vec<(String, i64)> = sqlx::query_as(
            "SELECT kind, attempts FROM job WHERE status = 'failed' ORDER BY kind, id",
        )
        .fetch_all(pool)
        .await
        .unwrap();
        let expected = [
            "backup",
            "discover_watch",
            "discover_watch",
            "mb_derive",
            "prune_attempts",
            "purge_sessions",
        ];
        assert_eq!(failed, expected.map(|k| (k.to_string(), 2)));

        let next = |kind: &str, payload: &str| (kind.to_string(), payload.to_string(), true);
        assert_eq!(
            pending(&jobs).await,
            [
                next("backup", "{}"),
                next("discover_watch", &watches[0]),
                next("discover_watch", &watches[1]),
                next("mb_derive", "{}"),
                next("owned_sweep", "{}"),
                next("prune_attempts", "{}"),
                next("purge_sessions", "{}"),
                next("search_sweep", "{}"),
            ]
        );
    }

    /// Start-up revives a watch whose last job failed, once.
    #[tokio::test]
    async fn seeding_resumes_a_watch_whose_chain_ended() {
        let state = crate::test_state().await;
        let id = state
            .store
            .upsert_watch(WatchKind::Label, "abc", "12th Isle", "{}")
            .await
            .unwrap();
        let payload = format!(r#"{{"watch_id":{id}}}"#);
        state
            .jobs
            .enqueue("discover_watch", &payload)
            .await
            .unwrap();
        sqlx::query("UPDATE job SET status = 'failed', attempts = 5")
            .execute(state.store.pool())
            .await
            .unwrap();

        seed(&state.jobs, None).await.unwrap();
        seed(&state.jobs, None).await.unwrap();
        let mut watch_jobs = pending(&state.jobs).await;
        watch_jobs.retain(|j| j.0 == "discover_watch");
        assert_eq!(watch_jobs, [("discover_watch".into(), payload, false)]);
    }

    /// A removed or disabled watch ends its chain.
    #[tokio::test]
    async fn a_deleted_watch_is_not_rescheduled() {
        let state = crate::test_state().await;
        let (mb, _) = state.hydrator.sources();
        let job = Job {
            id: 1,
            kind: "discover_watch".into(),
            payload: r#"{"watch_id":7}"#.into(),
            attempts: 1,
        };
        discovery::handle_job(&state.jobs, mb, state.hydrator.ownership(), job)
            .await
            .unwrap();
        assert_eq!(pending(&state.jobs).await, []);
    }
}
