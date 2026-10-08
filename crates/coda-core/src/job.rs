use std::future::Future;
use std::pin::Pin;
use std::sync::Arc;
use std::time::Duration;

use anyhow::Result;
use sqlx::Row;
use tokio::sync::{Notify, broadcast, watch};
use tokio::time::{MissedTickBehavior, interval};
use uuid::Uuid;

use crate::{Error, Store};

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Job {
    pub id: i64,
    pub kind: String,
    pub payload: String,
    /// The attempt number currently executing, starting at one.
    pub attempts: u32,
}

/// The kind of SSE event emitted when a job changes state.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum JobEventKind {
    Queued,
    Started,
    Completed,
    Failed,
}

impl JobEventKind {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Queued => "job.queued",
            Self::Started => "job.started",
            Self::Completed => "job.completed",
            Self::Failed => "job.failed",
        }
    }
}

/// Broadcast to SSE subscribers on every job state transition.
///
/// `event_kind` is the SSE `event:` field and is not part of the JSON payload
/// so subscribers can distinguish event types without parsing the data.
#[derive(Debug, Clone, serde::Serialize)]
pub struct JobEvent {
    #[serde(skip)]
    pub event_kind: JobEventKind,
    pub id: i64,
    /// The job kind, e.g. "discover".
    pub job_kind: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub attempt: Option<u32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
    /// `true` when a failure exhausts the retry budget.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub is_terminal: Option<bool>,
}

#[derive(Debug, Clone)]
struct ClaimedJob {
    job: Job,
    token: String,
}

/// Timing and retry policy for a runner.
#[derive(Debug, Clone)]
pub struct JobRunnerConfig {
    pub poll_interval: Duration,
    pub lease_duration: Duration,
    pub retry_base: Duration,
    pub retry_max: Duration,
    pub max_attempts: u32,
}

impl Default for JobRunnerConfig {
    fn default() -> Self {
        Self {
            poll_interval: Duration::from_secs(15),
            lease_duration: Duration::from_secs(5 * 60),
            retry_base: Duration::from_secs(30),
            retry_max: Duration::from_secs(60 * 60),
            max_attempts: 5,
        }
    }
}

pub type HandlerFuture = Pin<Box<dyn Future<Output = Result<()>> + Send + 'static>>;

/// A job handler is deliberately independent of claim and retry mechanics.
/// Implementations must be idempotent because a crash after a side effect but
/// before `done` is recorded causes the attempt to be replayed.
pub trait JobHandler: Send + Sync + 'static {
    fn handle(&self, job: Job) -> HandlerFuture;
}

impl<F, Fut> JobHandler for F
where
    F: Fn(Job) -> Fut + Send + Sync + 'static,
    Fut: Future<Output = Result<()>> + Send + 'static,
{
    fn handle(&self, job: Job) -> HandlerFuture {
        Box::pin((self)(job))
    }
}

/// Durable queue writes plus the in-process latency wakeup.
///
/// The notification is never the correctness path: runners also poll, so jobs
/// inserted by another connection and jobs left behind by a crash are found.
#[derive(Clone)]
pub struct JobQueue {
    store: Store,
    notify: Arc<Notify>,
    /// Job state-change events for SSE subscribers.
    ///
    /// `send` returns `Err` when there are no receivers, which is fine — it
    /// means nobody is watching right now and the event is intentionally lost.
    events: broadcast::Sender<JobEvent>,
}

impl JobQueue {
    pub fn new(store: Store) -> Self {
        let (events, _) = broadcast::channel(256);
        Self {
            store,
            notify: Arc::new(Notify::new()),
            events,
        }
    }

    pub fn store(&self) -> &Store {
        &self.store
    }

    /// Clone the sender so the SSE endpoint can subscribe to job events.
    pub fn event_sender(&self) -> broadcast::Sender<JobEvent> {
        self.events.clone()
    }

    fn emit(&self, event: JobEvent) {
        // Err means no active receivers — intentionally ignored.
        let _ = self.events.send(event);
    }

    /// Enqueue a job at an ISO-8601 UTC timestamp.
    pub async fn enqueue_at(
        &self,
        kind: &str,
        payload: &str,
        run_after: &str,
    ) -> Result<i64, Error> {
        let row = sqlx::query(
            "INSERT INTO job (kind, payload, run_after, created_at)
             VALUES (?1, ?2, ?3, strftime('%Y-%m-%dT%H:%M:%fZ','now'))
             RETURNING id",
        )
        .bind(kind)
        .bind(payload)
        .bind(run_after)
        .fetch_one(self.store.pool())
        .await?;
        let id = row.get(0);
        self.emit(JobEvent {
            event_kind: JobEventKind::Queued,
            id,
            job_kind: kind.to_owned(),
            attempt: None,
            error: None,
            is_terminal: None,
        });
        self.notify.notify_one();
        Ok(id)
    }

    pub async fn enqueue(&self, kind: &str, payload: &str) -> Result<i64, Error> {
        self.enqueue_at(kind, payload, "1970-01-01T00:00:00.000Z")
            .await
    }

    /// True if at least one job of this kind is pending or running.
    pub async fn has_pending_or_running(&self, kind: &str) -> Result<bool, Error> {
        let count: i64 = sqlx::query_scalar(
            "SELECT count(*) FROM job WHERE kind = ?1 AND status IN ('pending', 'running')",
        )
        .bind(kind)
        .fetch_one(self.store.pool())
        .await?;
        Ok(count > 0)
    }

    async fn claim(&self, lease_duration: Duration) -> Result<Option<ClaimedJob>, Error> {
        let token = Uuid::new_v4().to_string();
        let lease_modifier = negative_modifier(lease_duration);
        let row = sqlx::query(
            "UPDATE job
                SET status = 'running',
                    attempts = attempts + 1,
                    locked_at = strftime('%Y-%m-%dT%H:%M:%fZ','now'),
                    claim_token = ?1
              WHERE id = (
                    SELECT id FROM job
                     WHERE (status = 'pending'
                            AND run_after <= strftime('%Y-%m-%dT%H:%M:%fZ','now'))
                        OR (status = 'running'
                            AND locked_at <= strftime('%Y-%m-%dT%H:%M:%fZ','now', ?2))
                     ORDER BY run_after, id
                     LIMIT 1
              )
                AND ((status = 'pending'
                      AND run_after <= strftime('%Y-%m-%dT%H:%M:%fZ','now'))
                  OR (status = 'running'
                      AND locked_at <= strftime('%Y-%m-%dT%H:%M:%fZ','now', ?2)))
          RETURNING id, kind, payload, attempts",
        )
        .bind(&token)
        .bind(lease_modifier)
        .fetch_optional(self.store.pool())
        .await?;

        let claimed = row.map(|row| ClaimedJob {
            job: Job {
                id: row.get("id"),
                kind: row.get("kind"),
                payload: row.get("payload"),
                attempts: row.get::<i64, _>("attempts") as u32,
            },
            token,
        });
        if let Some(ref c) = claimed {
            self.emit(JobEvent {
                event_kind: JobEventKind::Started,
                id: c.job.id,
                job_kind: c.job.kind.clone(),
                attempt: Some(c.job.attempts),
                error: None,
                is_terminal: None,
            });
        }
        Ok(claimed)
    }

    async fn renew(&self, claim: &ClaimedJob) -> Result<bool, Error> {
        let result = sqlx::query(
            "UPDATE job
                SET locked_at = strftime('%Y-%m-%dT%H:%M:%fZ','now')
              WHERE id = ?1 AND status = 'running' AND claim_token = ?2",
        )
        .bind(claim.job.id)
        .bind(&claim.token)
        .execute(self.store.pool())
        .await?;
        Ok(result.rows_affected() == 1)
    }

    async fn complete(&self, claim: &ClaimedJob) -> Result<bool, Error> {
        let result = sqlx::query(
            "UPDATE job
                SET status = 'done', locked_at = NULL, claim_token = NULL
              WHERE id = ?1 AND status = 'running' AND claim_token = ?2",
        )
        .bind(claim.job.id)
        .bind(&claim.token)
        .execute(self.store.pool())
        .await?;
        if result.rows_affected() == 1 {
            self.emit(JobEvent {
                event_kind: JobEventKind::Completed,
                id: claim.job.id,
                job_kind: claim.job.kind.clone(),
                attempt: Some(claim.job.attempts),
                error: None,
                is_terminal: None,
            });
        }
        Ok(result.rows_affected() == 1)
    }

    async fn fail(
        &self,
        claim: &ClaimedJob,
        message: &str,
        config: &JobRunnerConfig,
    ) -> Result<bool, Error> {
        let terminal = claim.job.attempts >= config.max_attempts;
        let retry = retry_delay(config, claim.job.attempts);
        let retry_modifier = positive_modifier(retry);
        let result = sqlx::query(
            "UPDATE job
                SET status = ?3,
                    run_after = CASE WHEN ?3 = 'pending'
                                     THEN strftime('%Y-%m-%dT%H:%M:%fZ','now', ?4)
                                     ELSE run_after END,
                    locked_at = NULL,
                    claim_token = NULL,
                    last_error = ?5
              WHERE id = ?1 AND status = 'running' AND claim_token = ?2",
        )
        .bind(claim.job.id)
        .bind(&claim.token)
        .bind(if terminal { "failed" } else { "pending" })
        .bind(retry_modifier)
        .bind(message)
        .execute(self.store.pool())
        .await?;
        if result.rows_affected() == 1 {
            self.emit(JobEvent {
                event_kind: JobEventKind::Failed,
                id: claim.job.id,
                job_kind: claim.job.kind.clone(),
                attempt: Some(claim.job.attempts),
                error: Some(message.to_owned()),
                is_terminal: Some(terminal),
            });
        }
        Ok(result.rows_affected() == 1)
    }
}

pub struct JobRunner<H> {
    queue: JobQueue,
    handler: Arc<H>,
    config: JobRunnerConfig,
}

impl<H: JobHandler> JobRunner<H> {
    pub fn new(queue: JobQueue, handler: H, config: JobRunnerConfig) -> Self {
        assert!(config.poll_interval > Duration::ZERO);
        assert!(config.lease_duration > Duration::ZERO);
        assert!(config.max_attempts > 0);
        Self {
            queue,
            handler: Arc::new(handler),
            config,
        }
    }

    pub async fn run(self, mut shutdown: watch::Receiver<bool>) {
        let mut poll = interval(self.config.poll_interval);
        poll.set_missed_tick_behavior(MissedTickBehavior::Delay);

        loop {
            if *shutdown.borrow() {
                return;
            }

            match self.queue.claim(self.config.lease_duration).await {
                Ok(Some(claim)) => {
                    if !self.execute(claim, &mut shutdown).await {
                        return;
                    }
                    continue;
                }
                Ok(None) => {}
                Err(error) => tracing::error!(%error, "claiming job failed"),
            }

            tokio::select! {
                _ = poll.tick() => {}
                _ = self.queue.notify.notified() => {}
                changed = shutdown.changed() => {
                    if changed.is_err() || *shutdown.borrow() {
                        return;
                    }
                }
            }
        }
    }

    /// Returns false when shutdown was requested while the handler was alive.
    async fn execute(&self, claim: ClaimedJob, shutdown: &mut watch::Receiver<bool>) -> bool {
        let mut renew = interval(renew_interval(self.config.lease_duration));
        renew.set_missed_tick_behavior(MissedTickBehavior::Delay);
        // Consume interval's immediate first tick; the claim itself just wrote the lease.
        renew.tick().await;

        let handler = self.handler.handle(claim.job.clone());
        tokio::pin!(handler);

        let outcome = loop {
            tokio::select! {
                result = &mut handler => break Some(result),
                _ = renew.tick() => {
                    match self.queue.renew(&claim).await {
                        Ok(true) => {}
                        Ok(false) => {
                            tracing::warn!(job_id = claim.job.id, "job lease was lost");
                            return true;
                        }
                        Err(error) => {
                            // Stop the handler rather than risk executing after the lease expires.
                            tracing::error!(job_id = claim.job.id, %error, "renewing job lease failed");
                            return true;
                        }
                    }
                }
                changed = shutdown.changed() => {
                    if changed.is_err() || *shutdown.borrow() {
                        return false;
                    }
                }
            }
        };

        match outcome.expect("handler branch always supplies an outcome") {
            Ok(()) => match self.queue.complete(&claim).await {
                Ok(true) => tracing::info!(job_id = claim.job.id, "job completed"),
                Ok(false) => tracing::warn!(job_id = claim.job.id, "job completion lost its claim"),
                Err(error) => {
                    tracing::error!(job_id = claim.job.id, %error, "recording job completion failed")
                }
            },
            Err(error) => match self
                .queue
                .fail(&claim, &format!("{error:#}"), &self.config)
                .await
            {
                Ok(true) => {
                    tracing::warn!(job_id = claim.job.id, attempt = claim.job.attempts, %error, "job failed")
                }
                Ok(false) => tracing::warn!(job_id = claim.job.id, "job failure lost its claim"),
                Err(store_error) => {
                    tracing::error!(job_id = claim.job.id, %store_error, "recording job failure failed")
                }
            },
        }
        true
    }
}

fn renew_interval(lease: Duration) -> Duration {
    std::cmp::max(lease / 3, Duration::from_millis(1))
}

fn retry_delay(config: &JobRunnerConfig, attempts: u32) -> Duration {
    let shift = attempts.saturating_sub(1).min(31);
    let multiple = 1u32 << shift;
    config
        .retry_base
        .checked_mul(multiple)
        .unwrap_or(config.retry_max)
        .min(config.retry_max)
}

fn negative_modifier(duration: Duration) -> String {
    format!("-{} seconds", duration.as_secs_f64())
}

fn positive_modifier(duration: Duration) -> String {
    format!("+{} seconds", duration.as_secs_f64())
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::{AtomicUsize, Ordering};

    use super::*;

    async fn queue() -> JobQueue {
        let dir = std::env::temp_dir().join(format!("coda-job-test-{}", Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();
        JobQueue::new(Store::open(dir.join("coda.db")).await.unwrap())
    }

    fn config() -> JobRunnerConfig {
        JobRunnerConfig {
            poll_interval: Duration::from_millis(25),
            lease_duration: Duration::from_millis(300),
            retry_base: Duration::from_millis(20),
            retry_max: Duration::from_millis(40),
            max_attempts: 3,
        }
    }

    async fn status(queue: &JobQueue, id: i64) -> (String, i64, Option<String>) {
        let row = sqlx::query("SELECT status, attempts, last_error FROM job WHERE id = ?1")
            .bind(id)
            .fetch_one(queue.store().pool())
            .await
            .unwrap();
        (row.get(0), row.get(1), row.get(2))
    }

    #[tokio::test]
    async fn claims_are_atomic_across_connections() {
        let queue = queue().await;
        queue.enqueue("test", "{}").await.unwrap();
        let (a, b) = tokio::join!(
            queue.claim(Duration::from_secs(1)),
            queue.claim(Duration::from_secs(1))
        );
        assert_eq!(
            usize::from(a.unwrap().is_some()) + usize::from(b.unwrap().is_some()),
            1
        );
    }

    #[tokio::test]
    async fn future_jobs_do_not_run_early() {
        let queue = queue().await;
        let calls = Arc::new(AtomicUsize::new(0));
        let handler_calls = calls.clone();
        let runner = JobRunner::new(
            queue.clone(),
            move |_job| {
                let calls = handler_calls.clone();
                async move {
                    calls.fetch_add(1, Ordering::SeqCst);
                    Ok(())
                }
            },
            config(),
        );
        let (stop_tx, stop_rx) = watch::channel(false);
        let task = tokio::spawn(runner.run(stop_rx));

        let future = sqlx::query_scalar::<_, String>(
            "SELECT strftime('%Y-%m-%dT%H:%M:%fZ','now','+0.25 seconds')",
        )
        .fetch_one(queue.store().pool())
        .await
        .unwrap();
        queue.enqueue_at("test", "{}", &future).await.unwrap();
        tokio::time::sleep(Duration::from_millis(100)).await;
        assert_eq!(calls.load(Ordering::SeqCst), 0);
        tokio::time::sleep(Duration::from_millis(250)).await;
        assert_eq!(calls.load(Ordering::SeqCst), 1);

        stop_tx.send(true).unwrap();
        task.await.unwrap();
    }

    #[tokio::test]
    async fn enqueue_notification_wakes_a_sleeping_runner() {
        let queue = queue().await;
        let calls = Arc::new(AtomicUsize::new(0));
        let handler_calls = calls.clone();
        let runner = JobRunner::new(
            queue.clone(),
            move |_job| {
                let calls = handler_calls.clone();
                async move {
                    calls.fetch_add(1, Ordering::SeqCst);
                    Ok(())
                }
            },
            JobRunnerConfig {
                poll_interval: Duration::from_secs(30),
                ..config()
            },
        );
        let (stop_tx, stop_rx) = watch::channel(false);
        let task = tokio::spawn(runner.run(stop_rx));
        // Let the interval's immediate first tick pass so only Notify can wake it.
        tokio::time::sleep(Duration::from_millis(20)).await;
        let id = queue.enqueue("test", "{}").await.unwrap();
        tokio::time::timeout(Duration::from_millis(200), async {
            while status(&queue, id).await.0 != "done" {
                tokio::time::sleep(Duration::from_millis(5)).await;
            }
        })
        .await
        .unwrap();
        assert_eq!(calls.load(Ordering::SeqCst), 1);
        assert_eq!(status(&queue, id).await.0, "done");

        stop_tx.send(true).unwrap();
        task.await.unwrap();
    }

    #[tokio::test]
    async fn polling_finds_jobs_inserted_by_another_connection() {
        let queue = queue().await;
        let calls = Arc::new(AtomicUsize::new(0));
        let handler_calls = calls.clone();
        let runner = JobRunner::new(
            queue.clone(),
            move |_job| {
                let calls = handler_calls.clone();
                async move {
                    calls.fetch_add(1, Ordering::SeqCst);
                    Ok(())
                }
            },
            config(),
        );
        let (stop_tx, stop_rx) = watch::channel(false);
        let task = tokio::spawn(runner.run(stop_rx));
        tokio::time::sleep(Duration::from_millis(20)).await;

        sqlx::query(
            "INSERT INTO job (kind, payload, run_after, created_at)
             VALUES ('external', '{}',
                     strftime('%Y-%m-%dT%H:%M:%fZ','now'),
                     strftime('%Y-%m-%dT%H:%M:%fZ','now'))",
        )
        .execute(queue.store().pool())
        .await
        .unwrap();
        tokio::time::timeout(Duration::from_millis(200), async {
            while calls.load(Ordering::SeqCst) == 0 {
                tokio::time::sleep(Duration::from_millis(5)).await;
            }
        })
        .await
        .unwrap();

        stop_tx.send(true).unwrap();
        task.await.unwrap();
    }

    #[tokio::test]
    async fn errors_back_off_and_reach_the_attempt_limit() {
        let queue = queue().await;
        let id = queue.enqueue("fail", "{}").await.unwrap();
        let runner = JobRunner::new(
            queue.clone(),
            |_job| async { anyhow::bail!("deliberate failure") },
            config(),
        );
        let (stop_tx, stop_rx) = watch::channel(false);
        let task = tokio::spawn(runner.run(stop_rx));

        tokio::time::timeout(Duration::from_secs(2), async {
            loop {
                if status(&queue, id).await.0 == "failed" {
                    break;
                }
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        })
        .await
        .unwrap();
        let row = status(&queue, id).await;
        assert_eq!(row.1, 3);
        assert_eq!(row.2.as_deref(), Some("deliberate failure"));

        stop_tx.send(true).unwrap();
        task.await.unwrap();
    }

    #[tokio::test]
    async fn renewal_prevents_a_live_job_from_being_reclaimed() {
        let queue = queue().await;
        let id = queue.enqueue("slow", "{}").await.unwrap();
        let calls = Arc::new(AtomicUsize::new(0));
        let handler_calls = calls.clone();
        let handler = move |_job| {
            let calls = handler_calls.clone();
            async move {
                calls.fetch_add(1, Ordering::SeqCst);
                tokio::time::sleep(Duration::from_millis(500)).await;
                Ok(())
            }
        };
        let (stop_tx, stop_rx) = watch::channel(false);
        let first =
            tokio::spawn(JobRunner::new(queue.clone(), handler, config()).run(stop_rx.clone()));
        let second_calls = calls.clone();
        let second = tokio::spawn(
            JobRunner::new(
                queue.clone(),
                move |_job| {
                    let calls = second_calls.clone();
                    async move {
                        calls.fetch_add(1, Ordering::SeqCst);
                        Ok(())
                    }
                },
                config(),
            )
            .run(stop_rx),
        );

        tokio::time::timeout(Duration::from_secs(2), async {
            loop {
                if status(&queue, id).await.0 == "done" {
                    break;
                }
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        })
        .await
        .unwrap();
        assert_eq!(calls.load(Ordering::SeqCst), 1);
        assert_eq!(status(&queue, id).await.1, 1);

        stop_tx.send(true).unwrap();
        first.await.unwrap();
        second.await.unwrap();
    }

    #[tokio::test]
    async fn an_expired_running_job_is_reclaimed() {
        let queue = queue().await;
        let id = queue.enqueue("orphan", "{}").await.unwrap();
        sqlx::query(
            "UPDATE job
                SET status = 'running', attempts = 1,
                    locked_at = '2000-01-01T00:00:00.000Z', claim_token = 'dead-worker'
              WHERE id = ?1",
        )
        .bind(id)
        .execute(queue.store().pool())
        .await
        .unwrap();

        let claim = queue.claim(Duration::from_secs(1)).await.unwrap().unwrap();
        assert_eq!(claim.job.id, id);
        assert_eq!(claim.job.attempts, 2);
        assert_ne!(claim.token, "dead-worker");
    }

    #[tokio::test]
    async fn a_stale_worker_cannot_complete_a_reclaimed_attempt() {
        let queue = queue().await;
        let id = queue.enqueue("orphan", "{}").await.unwrap();
        let stale = queue
            .claim(Duration::from_millis(1))
            .await
            .unwrap()
            .unwrap();
        sqlx::query("UPDATE job SET locked_at = '2000-01-01T00:00:00.000Z' WHERE id = ?1")
            .bind(id)
            .execute(queue.store().pool())
            .await
            .unwrap();
        let current = queue
            .claim(Duration::from_millis(1))
            .await
            .unwrap()
            .unwrap();

        assert!(!queue.complete(&stale).await.unwrap());
        assert!(queue.complete(&current).await.unwrap());
        assert_eq!(status(&queue, id).await.0, "done");
        assert_eq!(status(&queue, id).await.1, 2);
    }

    #[tokio::test]
    async fn enqueue_emits_queued_event() {
        let queue = queue().await;
        let mut rx = queue.event_sender().subscribe();
        let id = queue.enqueue("discover", "{}").await.unwrap();

        let event = tokio::time::timeout(Duration::from_millis(50), rx.recv())
            .await
            .expect("timed out waiting for event")
            .expect("channel closed");
        assert_eq!(event.id, id);
        assert_eq!(event.event_kind, JobEventKind::Queued);
        assert_eq!(event.job_kind, "discover");
        assert!(event.attempt.is_none());
    }

    #[tokio::test]
    async fn claim_emits_started_event() {
        let queue = queue().await;
        let id = queue.enqueue("discover", "{}").await.unwrap();
        let mut rx = queue.event_sender().subscribe();

        queue.claim(Duration::from_secs(5)).await.unwrap();

        // The Queued event fired before we subscribed; the Started event
        // fires after, so it must arrive.
        let event = tokio::time::timeout(Duration::from_millis(50), rx.recv())
            .await
            .expect("timed out waiting for started event")
            .expect("channel closed");
        assert_eq!(event.id, id);
        assert_eq!(event.event_kind, JobEventKind::Started);
        assert_eq!(event.attempt, Some(1));
    }
}
