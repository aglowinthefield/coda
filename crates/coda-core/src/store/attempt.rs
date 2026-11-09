use sqlx::Row;

use super::Store;
use crate::Error;
use crate::clock::to_iso;

/// How an attempt ended.  `outcome` is one of the attempt.outcome CHECK
/// values; `reason` says why when the outcome alone does not.
#[derive(Debug, Clone, Default)]
pub struct AttemptResult {
    pub outcome: String,
    pub reason: Option<String>,
    /// The ladder queries actually issued, in order.
    pub queries: Vec<String>,
    pub slskd_search_ids: Vec<String>,
    pub response_count: i64,
    pub file_count: i64,
}

/// One candidate folder as scored.  The JSON columns are opaque to the store:
/// the scorer owns their shape, and the store keeps them verbatim.
#[derive(Debug, Clone)]
pub struct NewCandidate {
    pub username: String,
    pub remote_folder: String,
    /// JSON array of the files scored.
    pub files: String,
    pub score: f64,
    /// JSON object: score components and per-track matches.
    pub score_breakdown: String,
    /// JSON array of reasons.
    pub reasons: String,
    pub matched_release_mbid: Option<String>,
    pub verdict: String,
}

/// Reason code the scorer gives a folder without usable track lengths.  Such
/// a folder is `below_floor` whatever it scores, so only a person grabs it.
pub const NO_DURATION_EVIDENCE: &str = "no_duration_evidence";

impl NewCandidate {
    /// Whether auto-grab may take this candidate under the current `floor`.
    ///
    /// The stored verdict compared the score with the floor at search time,
    /// and goes stale when the floor moves: a 0.989 stored as `below_floor`
    /// under 0.99 must qualify once the floor is 0.95, and nothing searches
    /// an item in `candidates` again to rescore it.  So the score is compared
    /// with today's floor, and the verdict only bars `rejected`, `superseded`
    /// and `manual_grab` rows and folders without duration evidence.
    /// Mirrored in SQL by `Store::wanted_awaiting_auto_grab`.
    pub fn auto_grab_eligible(&self, floor: f64) -> bool {
        matches!(self.verdict.as_str(), "auto_grab" | "below_floor")
            && self.score >= floor
            && !self.has_reason(NO_DURATION_EVIDENCE)
    }

    /// An unparsable reasons column counts as having the reason, which can
    /// only make auto-grab more cautious.
    fn has_reason(&self, code: &str) -> bool {
        #[derive(serde::Deserialize)]
        struct Reason {
            code: String,
        }
        serde_json::from_str::<Vec<Reason>>(&self.reasons)
            .map_or(true, |rs| rs.iter().any(|r| r.code == code))
    }
}

#[derive(Debug, Clone)]
pub struct AttemptRow {
    pub id: i64,
    pub started_at: String,
    pub finished_at: Option<String>,
    pub queries: Vec<String>,
    pub slskd_search_ids: Vec<String>,
    pub response_count: Option<i64>,
    pub file_count: Option<i64>,
    pub outcome: Option<String>,
    pub reason: Option<String>,
}

#[derive(Debug, Clone)]
pub struct CandidateRow {
    pub id: i64,
    pub attempt_id: i64,
    pub candidate: NewCandidate,
}

async fn insert_candidate(
    conn: &mut sqlx::SqliteConnection,
    attempt_id: i64,
    c: &NewCandidate,
) -> Result<i64, Error> {
    let row = sqlx::query(
        "INSERT INTO candidate
            (attempt_id, username, remote_folder, files, score, score_breakdown,
             reasons, matched_release_mbid, verdict)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9)
         RETURNING id",
    )
    .bind(attempt_id)
    .bind(&c.username)
    .bind(&c.remote_folder)
    .bind(&c.files)
    .bind(c.score)
    .bind(&c.score_breakdown)
    .bind(&c.reasons)
    .bind(&c.matched_release_mbid)
    .bind(&c.verdict)
    .fetch_one(conn)
    .await?;
    Ok(row.get(0))
}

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

    /// Close out an attempt and store every candidate it considered, in one
    /// transaction: a crash mid-write must not leave an attempt that claims
    /// an outcome but lost some of the candidates behind it.
    pub async fn finish_attempt(
        &self,
        id: i64,
        finished_at: &str,
        result: &AttemptResult,
        candidates: &[NewCandidate],
    ) -> Result<(), Error> {
        let mut tx = self.pool.begin().await?;
        sqlx::query(
            "UPDATE attempt
                SET finished_at = ?2,
                    outcome = ?3,
                    reason = ?4,
                    queries = ?5,
                    slskd_search_ids = ?6,
                    response_count = ?7,
                    file_count = ?8
              WHERE id = ?1",
        )
        .bind(id)
        .bind(finished_at)
        .bind(&result.outcome)
        .bind(&result.reason)
        .bind(serde_json::to_string(&result.queries).expect("strings serialize"))
        .bind(serde_json::to_string(&result.slskd_search_ids).expect("strings serialize"))
        .bind(result.response_count)
        .bind(result.file_count)
        .execute(&mut *tx)
        .await?;
        for c in candidates {
            insert_candidate(&mut tx, id, c).await?;
        }
        tx.commit().await?;
        Ok(())
    }

    /// The latest `limit` attempts for a wanted item, newest first.
    pub async fn latest_attempts(
        &self,
        wanted_id: i64,
        limit: i64,
    ) -> Result<Vec<AttemptRow>, Error> {
        let rows = sqlx::query(
            "SELECT id, started_at, finished_at, queries, slskd_search_ids,
                    response_count, file_count, outcome, reason
             FROM attempt WHERE wanted_id = ?1
             ORDER BY started_at DESC, id DESC
             LIMIT ?2",
        )
        .bind(wanted_id)
        .bind(limit)
        .fetch_all(&self.pool)
        .await?;
        // Both JSON columns are written only by finish_attempt from Vec<String>.
        let strings = |s: String| serde_json::from_str(&s).unwrap_or_default();
        Ok(rows
            .into_iter()
            .map(|r| AttemptRow {
                id: r.get("id"),
                started_at: r.get("started_at"),
                finished_at: r.get("finished_at"),
                queries: strings(r.get("queries")),
                slskd_search_ids: strings(r.get("slskd_search_ids")),
                response_count: r.get("response_count"),
                file_count: r.get("file_count"),
                outcome: r.get("outcome"),
                reason: r.get("reason"),
            })
            .collect())
    }

    // -------------------------------------------------------------- candidate

    /// Record one candidate considered during an attempt.
    pub async fn add_candidate(&self, attempt_id: i64, c: &NewCandidate) -> Result<i64, Error> {
        let mut conn = self.pool.acquire().await?;
        insert_candidate(&mut conn, attempt_id, c).await
    }

    /// Every candidate of the given attempts, best score first within each.
    pub async fn candidates_for_attempts(
        &self,
        attempt_ids: &[i64],
    ) -> Result<Vec<CandidateRow>, Error> {
        let ids = serde_json::to_string(attempt_ids).expect("ints serialize");
        let rows = sqlx::query(
            "SELECT id, attempt_id, username, remote_folder, files, score,
                    score_breakdown, reasons, matched_release_mbid, verdict
             FROM candidate
             WHERE attempt_id IN (SELECT value FROM json_each(?1))
             -- Verdict before score; mirrors coda-server's search::rank.
             ORDER BY attempt_id,
                      CASE verdict WHEN 'auto_grab' THEN 0 WHEN 'manual_grab' THEN 0
                                   WHEN 'below_floor' THEN 1 WHEN 'superseded' THEN 2
                                   ELSE 3 END,
                      score DESC, id",
        )
        .bind(ids)
        .fetch_all(&self.pool)
        .await?;
        Ok(rows
            .into_iter()
            .map(|r| CandidateRow {
                id: r.get("id"),
                attempt_id: r.get("attempt_id"),
                candidate: NewCandidate {
                    username: r.get("username"),
                    remote_folder: r.get("remote_folder"),
                    files: r.get("files"),
                    score: r.get("score"),
                    score_breakdown: r.get("score_breakdown"),
                    reasons: r.get("reasons"),
                    matched_release_mbid: r.get("matched_release_mbid"),
                    verdict: r.get("verdict"),
                },
            })
            .collect())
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

    #[test]
    fn auto_grab_eligibility_uses_the_current_floor() {
        let c = |score: f64, verdict: &str, reasons: &str| NewCandidate {
            username: "u".into(),
            remote_folder: "@@u\\Album".into(),
            files: "[]".into(),
            score,
            score_breakdown: "{}".into(),
            reasons: reasons.into(),
            matched_release_mbid: None,
            verdict: verdict.into(),
        };
        let ok = r#"[{"code":"duration_match","detail":"","delta":0.5}]"#;
        let no_lengths = r#"[{"code":"no_duration_evidence","detail":"","delta":0.0}]"#;
        // Stored under a 0.99 floor, judged under 0.95.
        assert!(c(0.989, "below_floor", ok).auto_grab_eligible(0.95));
        assert!(!c(0.989, "below_floor", ok).auto_grab_eligible(0.99));
        // A raised floor holds back an old auto_grab verdict too.
        assert!(!c(0.96, "auto_grab", ok).auto_grab_eligible(0.99));
        assert!(!c(0.99, "below_floor", no_lengths).auto_grab_eligible(0.5));
        assert!(!c(0.99, "below_floor", "not json").auto_grab_eligible(0.5));
        for verdict in ["rejected", "superseded", "manual_grab"] {
            assert!(!c(0.99, verdict, ok).auto_grab_eligible(0.5), "{verdict}");
        }
    }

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

    fn candidate(username: &str, score: f64, verdict: &str) -> NewCandidate {
        NewCandidate {
            username: username.into(),
            remote_folder: r"@@x\Album".into(),
            files: "[]".into(),
            score,
            score_breakdown: r#"{"components":[]}"#.into(),
            reasons: r#"[{"code":"title_match"}]"#.into(),
            matched_release_mbid: Some("rel-1".into()),
            verdict: verdict.into(),
        }
    }

    /// The candidates and the attempt's facts round-trip verbatim, and the
    /// new `candidates` outcome is accepted by the rebuilt CHECK.
    #[tokio::test]
    async fn finish_attempt_stores_result_and_every_candidate() {
        let s = test_store().await;
        s.add_wanted("rg-finish", WantedSource::Manual, None)
            .await
            .unwrap();
        let wanted_id = s.list_wanted("wanted", 10).await.unwrap()[0].id;
        let id = s
            .add_attempt(wanted_id, "2026-01-01T00:00:00Z")
            .await
            .unwrap();
        let result = AttemptResult {
            outcome: "candidates".into(),
            reason: Some("2 acceptable".into()),
            queries: vec!["a b".into(), "b".into()],
            slskd_search_ids: vec!["id-1".into(), "id-2".into()],
            response_count: 7,
            file_count: 30,
        };
        let cands = [
            candidate("low", 0.2, "rejected"),
            candidate("high", 0.9, "auto_grab"),
        ];
        s.finish_attempt(id, "2026-01-01T00:01:00Z", &result, &cands)
            .await
            .unwrap();

        let a = &s.latest_attempts(wanted_id, 3).await.unwrap()[0];
        assert_eq!(a.id, id);
        assert_eq!(a.outcome.as_deref(), Some("candidates"));
        assert_eq!(a.reason.as_deref(), Some("2 acceptable"));
        assert_eq!(a.queries, ["a b", "b"]);
        assert_eq!(a.slskd_search_ids, ["id-1", "id-2"]);
        assert_eq!((a.response_count, a.file_count), (Some(7), Some(30)));

        let stored = s.candidates_for_attempts(&[id]).await.unwrap();
        let got: Vec<_> = stored
            .iter()
            .map(|c| (c.candidate.username.as_str(), c.candidate.verdict.as_str()))
            .collect();
        assert_eq!(got, [("high", "auto_grab"), ("low", "rejected")]);
        let c = &stored[0].candidate;
        assert_eq!(c.score_breakdown, r#"{"components":[]}"#);
        assert_eq!(c.reasons, r#"[{"code":"title_match"}]"#);
        assert_eq!(c.matched_release_mbid.as_deref(), Some("rel-1"));
        assert_eq!(c.remote_folder, r"@@x\Album");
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
            let result = AttemptResult {
                outcome: "no_results".into(),
                ..Default::default()
            };
            s.finish_attempt(attempt_id, ts, &result, &[])
                .await
                .unwrap();
        }
        if with_candidate {
            s.add_candidate(attempt_id, &candidate("peer", 0.5, "rejected"))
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
