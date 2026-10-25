use sqlx::Row;

use super::Store;
use crate::Error;
use crate::clock::to_iso;

impl Store {
    /// Count slskd searches issued by attempts started in the last hour.
    ///
    /// Used by `GET /api/status` to show the search budget burn rate. Derived
    /// from the `attempt` table at request time — no counter to go stale. One
    /// attempt escalates through up to four queries, so this sums the length
    /// of `slskd_search_ids` rather than counting rows: the Soulseek server
    /// sees searches, not attempts.
    pub async fn searches_last_hour(&self) -> Result<i64, Error> {
        sqlx::query_scalar(
            "SELECT coalesce(sum(json_array_length(slskd_search_ids)), 0) FROM attempt
             WHERE started_at > strftime('%Y-%m-%dT%H:%M:%fZ','now','-1 hour')",
        )
        .fetch_one(&self.pool)
        .await
        .map_err(Into::into)
    }

    /// Start a search attempt for a wanted item.
    pub async fn add_attempt(&self, wanted_id: i64, started_at: &str) -> Result<i64, Error> {
        let row = sqlx::query(
            "INSERT INTO attempt (wanted_id, started_at, queries, slskd_search_ids)
             VALUES (?1, ?2, '[]', '[]')
             RETURNING id",
        )
        .bind(wanted_id)
        .bind(started_at)
        .fetch_one(&self.pool)
        .await?;
        Ok(row.get(0))
    }

    /// Close out an attempt with its outcome.
    pub async fn finish_attempt(
        &self,
        id: i64,
        finished_at: &str,
        outcome: &str,
        response_count: i64,
        file_count: i64,
    ) -> Result<(), Error> {
        sqlx::query(
            "UPDATE attempt
                SET finished_at = ?2,
                    outcome = ?3,
                    response_count = ?4,
                    file_count = ?5
              WHERE id = ?1",
        )
        .bind(id)
        .bind(finished_at)
        .bind(outcome)
        .bind(response_count)
        .bind(file_count)
        .execute(&self.pool)
        .await?;
        Ok(())
    }

    // -------------------------------------------------------------- candidate

    /// Record a candidate considered during an attempt.
    pub async fn add_candidate(
        &self,
        attempt_id: i64,
        username: &str,
        remote_folder: &str,
        files: &str,
        score: f64,
        verdict: &str,
    ) -> Result<i64, Error> {
        let row = sqlx::query(
            "INSERT INTO candidate
                (attempt_id, username, remote_folder, files, score, verdict)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6)
             RETURNING id",
        )
        .bind(attempt_id)
        .bind(username)
        .bind(remote_folder)
        .bind(files)
        .bind(score)
        .bind(verdict)
        .fetch_one(&self.pool)
        .await?;
        Ok(row.get(0))
    }

    // ------------------------------------------------------------------ prune

    /// Apply the retention rule: keep the latest attempt per wanted item and
    /// any attempt that led to a grab. Delete everything else older than the
    /// configured retention period (default 30 days).
    ///
    /// Returns the number of attempt rows deleted (candidates cascade).
    pub async fn prune_old_attempts(&self) -> Result<u64, Error> {
        let days: String = sqlx::query_scalar(
            "SELECT COALESCE(
                (SELECT value FROM setting WHERE key = 'retention.days'),
                '30'
            )",
        )
        .fetch_one(&self.pool)
        .await?;
        let days: u64 = days.parse().unwrap_or(30);
        let cutoff = to_iso(
            self.clock()
                .now()
                .checked_sub(std::time::Duration::from_secs(days * 86_400))
                .unwrap_or(std::time::SystemTime::UNIX_EPOCH),
        );

        let result = sqlx::query(
            "DELETE FROM attempt
              WHERE finished_at IS NOT NULL
                AND finished_at <= ?1
                AND id NOT IN (
                    SELECT id FROM (
                        SELECT id,
                            row_number() OVER (
                                PARTITION BY wanted_id ORDER BY started_at DESC
                            ) AS rn
                        FROM attempt
                    ) WHERE rn = 1
                )
                AND id NOT IN (
                    SELECT DISTINCT c.attempt_id
                    FROM candidate c
                    JOIN grab g ON g.candidate_id = c.id
                )",
        )
        .bind(&cutoff)
        .execute(&self.pool)
        .await?;

        Ok(result.rows_affected())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::store::WantedSource;
    use crate::store::test_store;

    #[tokio::test]
    async fn searches_last_hour_sums_slskd_searches_not_attempts() {
        let s = test_store().await;
        assert_eq!(s.searches_last_hour().await.unwrap(), 0);

        s.add_wanted("rg-count-test", WantedSource::Manual, None)
            .await
            .unwrap();
        let wanted_id = s.list_wanted("wanted", 10).await.unwrap()[0].id;
        let insert = |started: &'static str, ids: &'static str| {
            sqlx::query(
                "INSERT INTO attempt (wanted_id, started_at, queries, slskd_search_ids)
                 VALUES (?1, strftime('%Y-%m-%dT%H:%M:%fZ','now',?2), '[]', ?3)",
            )
            .bind(wanted_id)
            .bind(started)
            .bind(ids)
            .execute(s.pool())
        };
        // A fully escalated attempt issued three searches; one that never got
        // as far as searching issued none.
        insert("-1 minute", r#"["a","b","c"]"#).await.unwrap();
        insert("-2 minutes", "[]").await.unwrap();
        insert("-3 minutes", r#"["d"]"#).await.unwrap();
        assert_eq!(s.searches_last_hour().await.unwrap(), 4);

        // Two hours ago is outside the window.
        insert("-2 hours", r#"["e","f"]"#).await.unwrap();
        assert_eq!(
            s.searches_last_hour().await.unwrap(),
            4,
            "old attempt must not be counted"
        );
    }

    // ------------------------------------------------------- prune tests

    async fn seed_attempt(
        s: &Store,
        wanted_id: i64,
        started_at: &str,
        finished_at: Option<&str>,
        with_candidate: bool,
    ) -> i64 {
        let attempt_id = s.add_attempt(wanted_id, started_at).await.unwrap();
        if let Some(ts) = finished_at {
            s.finish_attempt(attempt_id, ts, "no_results", 0, 0)
                .await
                .unwrap();
        }
        if with_candidate {
            s.add_candidate(attempt_id, "peer", "/folder", "[]", 0.5, "rejected")
                .await
                .unwrap();
        }
        attempt_id
    }

    async fn attempt_exists(s: &Store, id: i64) -> bool {
        let n: i64 = sqlx::query_scalar("SELECT count(*) FROM attempt WHERE id = ?1")
            .bind(id)
            .fetch_one(s.pool())
            .await
            .unwrap();
        n > 0
    }

    async fn candidate_exists(s: &Store, attempt_id: i64) -> bool {
        let n: i64 = sqlx::query_scalar("SELECT count(*) FROM candidate WHERE attempt_id = ?1")
            .bind(attempt_id)
            .fetch_one(s.pool())
            .await
            .unwrap();
        n > 0
    }

    /// Stale attempts (finished, older than 30 days, not the latest for their
    /// wanted item and not tied to a grab) are deleted; candidates cascade.
    #[tokio::test]
    async fn prune_removes_stale_attempts_and_cascades_to_candidates() {
        let s = test_store().await;
        s.add_wanted("rg-a", WantedSource::Watch, None)
            .await
            .unwrap();
        let wanted_id = s.list_wanted("wanted", 10).await.unwrap()[0].id;

        // Old attempt with a candidate — pruneable.
        let old = seed_attempt(
            &s,
            wanted_id,
            "2025-01-01T00:00:00.000Z",
            Some("2025-01-01T01:00:00.000Z"),
            true,
        )
        .await;

        // Recent latest attempt — must be kept (latest-per-wanted rule).
        let recent = seed_attempt(
            &s,
            wanted_id,
            "2999-01-01T00:00:00.000Z",
            Some("2999-01-01T01:00:00.000Z"),
            false,
        )
        .await;

        let deleted = s.prune_old_attempts().await.unwrap();
        assert_eq!(deleted, 1, "exactly one stale attempt deleted");
        assert!(!attempt_exists(&s, old).await, "old attempt gone");
        assert!(!candidate_exists(&s, old).await, "candidate cascaded");
        assert!(attempt_exists(&s, recent).await, "latest attempt kept");
    }

    /// The latest attempt is always retained even when older than 30 days.
    #[tokio::test]
    async fn prune_keeps_latest_attempt_even_when_old() {
        let s = test_store().await;
        s.add_wanted("rg-b", WantedSource::Watch, None)
            .await
            .unwrap();
        let wanted_id = s.list_wanted("wanted", 10).await.unwrap()[0].id;

        let only = seed_attempt(
            &s,
            wanted_id,
            "2020-01-01T00:00:00.000Z",
            Some("2020-01-01T01:00:00.000Z"),
            false,
        )
        .await;

        let deleted = s.prune_old_attempts().await.unwrap();
        assert_eq!(deleted, 0, "latest-only attempt must not be pruned");
        assert!(attempt_exists(&s, only).await);
    }

    /// An attempt that produced a grab is retained even if it is not the latest
    /// and is older than 30 days.
    #[tokio::test]
    async fn prune_keeps_attempt_that_led_to_a_grab() {
        let s = test_store().await;
        s.add_wanted("rg-c", WantedSource::Watch, None)
            .await
            .unwrap();
        let wanted_id = s.list_wanted("wanted", 10).await.unwrap()[0].id;

        // Old attempt with a candidate and a grab.
        let grabbed_attempt = seed_attempt(
            &s,
            wanted_id,
            "2020-01-01T00:00:00.000Z",
            Some("2020-01-01T01:00:00.000Z"),
            true,
        )
        .await;
        // Fetch the candidate id so we can attach a grab to it.
        let candidate_id: i64 =
            sqlx::query_scalar("SELECT id FROM candidate WHERE attempt_id = ?1")
                .bind(grabbed_attempt)
                .fetch_one(s.pool())
                .await
                .unwrap();
        sqlx::query(
            "INSERT INTO grab (wanted_id, candidate_id, batch_id, destination,
                               enqueued_at, last_progress_at)
             VALUES (?1, ?2, 'batch-1', 'coda/test', '2020-01-01T01:00:00.000Z',
                     '2020-01-01T01:00:00.000Z')",
        )
        .bind(wanted_id)
        .bind(candidate_id)
        .execute(s.pool())
        .await
        .unwrap();

        // A newer latest attempt so the grabbed one is not "latest".
        let newer = seed_attempt(
            &s,
            wanted_id,
            "2999-01-01T00:00:00.000Z",
            Some("2999-01-01T01:00:00.000Z"),
            false,
        )
        .await;

        let deleted = s.prune_old_attempts().await.unwrap();
        assert_eq!(deleted, 0, "grabbed attempt must not be pruned");
        assert!(
            attempt_exists(&s, grabbed_attempt).await,
            "grabbed attempt kept"
        );
        assert!(attempt_exists(&s, newer).await, "newer attempt kept");
    }

    /// An in-flight attempt (finished_at IS NULL) is never pruned.
    #[tokio::test]
    async fn prune_skips_open_attempts() {
        let s = test_store().await;
        s.add_wanted("rg-d", WantedSource::Watch, None)
            .await
            .unwrap();
        let wanted_id = s.list_wanted("wanted", 10).await.unwrap()[0].id;

        let open = seed_attempt(
            &s,
            wanted_id,
            "2020-01-01T00:00:00.000Z",
            None, // still open
            false,
        )
        .await;

        let deleted = s.prune_old_attempts().await.unwrap();
        assert_eq!(deleted, 0, "open attempt must not be pruned");
        assert!(attempt_exists(&s, open).await);
    }

    /// prune_old_attempts is safe to call on an empty database.
    #[tokio::test]
    async fn prune_on_empty_database_returns_zero() {
        let s = test_store().await;
        assert_eq!(s.prune_old_attempts().await.unwrap(), 0);
    }

    /// After a successful prune, the handler re-enqueues the next prune so the
    /// rule runs recurringly.
    #[tokio::test]
    async fn prune_handler_reenqueues_next_prune() {
        use crate::job::{JobQueue, JobRunner, JobRunnerConfig};
        use std::time::Duration;

        let s = test_store().await;
        let queue = JobQueue::new(s.clone());

        s.add_wanted("rg-e", WantedSource::Watch, None)
            .await
            .unwrap();
        let wanted_id = s.list_wanted("wanted", 10).await.unwrap()[0].id;

        // Old finished attempt so prune has work to do.
        seed_attempt(
            &s,
            wanted_id,
            "2020-01-01T00:00:00.000Z",
            Some("2020-01-01T01:00:00.000Z"),
            true,
        )
        .await;

        let job_id = queue.enqueue("prune_attempts", "{}").await.unwrap();

        let runner = JobRunner::new(
            queue.clone(),
            {
                let store = s.clone();
                let queue = queue.clone();
                move |_job| {
                    let store = store.clone();
                    let queue = queue.clone();
                    async move {
                        store.prune_old_attempts().await?;
                        let next: String = sqlx::query_scalar(
                            "SELECT strftime('%Y-%m-%dT%H:%M:%fZ','now','+24 hours')",
                        )
                        .fetch_one(store.pool())
                        .await?;
                        queue.enqueue_at("prune_attempts", "{}", &next).await?;
                        Ok(())
                    }
                }
            },
            JobRunnerConfig {
                poll_interval: Duration::from_millis(25),
                lease_duration: Duration::from_millis(300),
                retry_base: Duration::from_millis(20),
                retry_max: Duration::from_millis(40),
                max_attempts: 3,
                healthcheck_url: None,
            },
        );

        let (stop_tx, stop_rx) = tokio::sync::watch::channel(false);
        let task = tokio::spawn(runner.run(stop_rx));

        tokio::time::timeout(Duration::from_secs(2), async {
            loop {
                let status: String = sqlx::query_scalar("SELECT status FROM job WHERE id = ?1")
                    .bind(job_id)
                    .fetch_one(s.pool())
                    .await
                    .unwrap();
                if status == "done" {
                    break;
                }
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        })
        .await
        .unwrap();

        let pending = sqlx::query(
            "SELECT run_after FROM job
              WHERE kind = 'prune_attempts' AND status = 'pending'
              ORDER BY id DESC LIMIT 1",
        )
        .fetch_optional(s.pool())
        .await
        .unwrap();

        assert!(
            pending.is_some(),
            "a pending follow-up prune job must exist"
        );
        let run_after: String = pending.unwrap().get(0);

        let now: String = sqlx::query_scalar("SELECT strftime('%Y-%m-%dT%H:%M:%fZ','now')")
            .fetch_one(s.pool())
            .await
            .unwrap();
        assert!(run_after > now, "follow-up run_after must be in the future");

        stop_tx.send(true).unwrap();
        task.await.unwrap();
    }
}
