//! Grab, hand-off and cursor queries for M4 acquisition (plan §Stage 4
//! Enqueue, §Stage 5).
//!
//! Every state write here is a compare-and-set on the state the caller read,
//! for the same reason `set_wanted_state_if` is: the monitor loops and the
//! grab endpoint run concurrently, and a plain write after a read lets one
//! undo the other.

use sqlx::Row;

use super::Store;
use super::attempt::{CandidateRow, NO_DURATION_EVIDENCE, NewCandidate};
use super::grab::{Grab, Handoff, grab_from_row, handoff_from_row};
use crate::Error;

/// Grab states that still need a loop's attention.
pub const ACTIVE_GRAB_STATES: &[&str] = &["pending", "enqueued", "downloading", "downloaded"];

/// A stored candidate with the wanted item and attempt it belongs to.
#[derive(Debug, Clone)]
pub struct CandidateContext {
    pub row: CandidateRow,
    pub wanted_id: i64,
    pub attempt_finished_at: Option<String>,
}

fn candidate_from_row(r: &sqlx::sqlite::SqliteRow) -> CandidateRow {
    CandidateRow {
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
    }
}

fn is_terminal_grab_state(state: &str) -> bool {
    matches!(state, "complete" | "stalled" | "failed" | "cancelled")
}

impl Store {
    // ----------------------------------------------------------- candidates

    pub async fn get_candidate(&self, id: i64) -> Result<Option<CandidateContext>, Error> {
        let row = sqlx::query(
            "SELECT c.*, a.wanted_id, a.finished_at AS attempt_finished_at
             FROM candidate c JOIN attempt a ON a.id = c.attempt_id
             WHERE c.id = ?1",
        )
        .bind(id)
        .fetch_optional(&self.pool)
        .await?;
        Ok(row.map(|r| CandidateContext {
            row: candidate_from_row(&r),
            wanted_id: r.get("wanted_id"),
            attempt_finished_at: r.get("attempt_finished_at"),
        }))
    }

    /// Downloads that have not finished (the states in `ACTIVE_GRAB_STATES`):
    /// what the simultaneous-grab cap counts.
    pub async fn active_grab_count(&self) -> Result<i64, Error> {
        Ok(sqlx::query_scalar(
            "SELECT count(*) FROM grab
             WHERE state IN ('pending', 'enqueued', 'downloading', 'downloaded')",
        )
        .fetch_one(&self.pool)
        .await?)
    }

    /// Full size of every download that may still write to the disk.
    ///
    /// - `pending` counts even when its POST got no answer: slskd may have the
    ///   batch.
    /// - Bytes already transferred are not subtracted, because slskd may have
    ///   put them on another filesystem.  They count twice until the download
    ///   finishes, which only delays the next grab.
    /// - Peers choose the sizes, so a negative one counts as 0: it must not
    ///   cancel out another download's space.
    pub async fn reserved_download_bytes(&self) -> Result<u64, Error> {
        let bytes: i64 = sqlx::query_scalar(
            "SELECT CAST(TOTAL(MAX(0, json_extract(f.value, '$.size'))) AS INTEGER)
             FROM grab g JOIN candidate c ON c.id = g.candidate_id, json_each(c.files) f
             WHERE g.state IN ('pending', 'enqueued', 'downloading')",
        )
        .fetch_one(&self.pool)
        .await?;
        Ok(u64::try_from(bytes).unwrap_or(0))
    }

    /// Auto-grabs started at or after `since` (ISO).  Read from the state
    /// history, whose reason names who chose the candidate, so it needs no
    /// column of its own.
    pub async fn auto_grabs_since(&self, since: &str) -> Result<i64, Error> {
        Ok(sqlx::query_scalar(
            "SELECT count(*) FROM wanted_state_history
             WHERE to_state = 'grabbing' AND reason LIKE 'auto grab of %' AND at >= ?1",
        )
        .bind(since)
        .fetch_one(&self.pool)
        .await?)
    }

    /// Items in `candidates` whose latest attempt with candidates (the one
    /// [`Self::untried_candidates`] reads) holds an untried one auto-grab may take at `floor` ([`NewCandidate::auto_grab_eligible`]):
    /// grabs that a cap deferred, and items searched before the floor was
    /// lowered.  Each comes with the size in bytes of the candidate it would
    /// take, the best one.
    pub async fn wanted_awaiting_auto_grab(&self, floor: f64) -> Result<Vec<(i64, i64)>, Error> {
        Ok(sqlx::query_as(
            "SELECT w.id, (SELECT CAST(TOTAL(MAX(0, json_extract(f.value, '$.size'))) AS INTEGER)
                           FROM json_each(best.files) f)
             FROM wanted w JOIN candidate best ON best.id = (
                   SELECT c.id FROM candidate c
                   WHERE c.attempt_id = (SELECT a.id FROM attempt a
                                         WHERE a.wanted_id = w.id AND a.finished_at IS NOT NULL
                                           AND EXISTS (SELECT 1 FROM candidate x
                                                       WHERE x.attempt_id = a.id)
                                         ORDER BY a.started_at DESC, a.id DESC LIMIT 1)
                     AND c.verdict IN ('auto_grab', 'below_floor') AND c.score >= ?1
                     AND NOT EXISTS (SELECT 1 FROM json_each(c.reasons) r
                                     WHERE json_extract(r.value, '$.code') = ?2)
                     AND NOT EXISTS (SELECT 1 FROM grab g WHERE g.candidate_id = c.id)
                   ORDER BY c.score DESC, c.id LIMIT 1)
             WHERE w.state = 'candidates'
             ORDER BY w.priority DESC, w.id",
        )
        .bind(floor)
        .bind(NO_DURATION_EVIDENCE)
        .fetch_all(&self.pool)
        .await?)
    }

    /// The candidates a re-source may still try: the newest finished attempt
    /// that stored any, minus rejected and superseded ones and any already
    /// grabbed, best first.  Also returns that attempt's `finished_at`, which
    /// the 24-hour no-research rule reads.
    pub async fn untried_candidates(
        &self,
        wanted_id: i64,
    ) -> Result<(Vec<CandidateRow>, Option<String>), Error> {
        let latest: Option<(i64, Option<String>)> = sqlx::query_as(
            "SELECT a.id, a.finished_at FROM attempt a
             WHERE a.wanted_id = ?1 AND a.finished_at IS NOT NULL
               AND EXISTS (SELECT 1 FROM candidate c WHERE c.attempt_id = a.id)
             ORDER BY a.started_at DESC, a.id DESC LIMIT 1",
        )
        .bind(wanted_id)
        .fetch_optional(&self.pool)
        .await?;
        let Some((attempt_id, finished_at)) = latest else {
            return Ok((vec![], None));
        };
        let rows = sqlx::query(
            "SELECT c.* FROM candidate c
             WHERE c.attempt_id = ?1
               AND c.verdict NOT IN ('rejected', 'superseded')
               AND NOT EXISTS (SELECT 1 FROM grab g WHERE g.candidate_id = c.id)
             ORDER BY c.score DESC, c.id",
        )
        .bind(attempt_id)
        .fetch_all(&self.pool)
        .await?;
        Ok((rows.iter().map(candidate_from_row).collect(), finished_at))
    }

    pub async fn set_candidate_verdict(&self, id: i64, verdict: &str) -> Result<(), Error> {
        sqlx::query("UPDATE candidate SET verdict = ?2 WHERE id = ?1")
            .bind(id)
            .bind(verdict)
            .execute(&self.pool)
            .await?;
        Ok(())
    }

    /// Mark a candidate superseded and append why to its reasons, so the
    /// album page shows the scorer's reasons and the acquisition's together.
    pub async fn supersede_candidate(&self, id: i64, detail: &str) -> Result<(), Error> {
        let reason = serde_json::json!({"code": "superseded", "detail": detail, "delta": 0.0});
        sqlx::query(
            "UPDATE candidate SET verdict = 'superseded',
                    reasons = json_insert(reasons, '$[#]', json(?2))
             WHERE id = ?1",
        )
        .bind(id)
        .bind(reason.to_string())
        .execute(&self.pool)
        .await?;
        Ok(())
    }

    pub async fn mark_attempt_grabbed(&self, attempt_id: i64) -> Result<(), Error> {
        sqlx::query("UPDATE attempt SET outcome = 'grabbed' WHERE id = ?1")
            .bind(attempt_id)
            .execute(&self.pool)
            .await?;
        Ok(())
    }

    // ---------------------------------------------------------------- grabs

    /// Record a grab before its POST: the row and its batch id exist first,
    /// so a crash mid-call leaves something to reconcile.
    pub async fn insert_pending_grab(
        &self,
        wanted_id: i64,
        candidate_id: i64,
        batch_id: &str,
        destination: &str,
    ) -> Result<i64, Error> {
        let now = self.now_iso();
        Ok(sqlx::query_scalar(
            "INSERT INTO grab (wanted_id, candidate_id, batch_id, destination, state,
                               enqueued_at, last_progress_at)
             VALUES (?1, ?2, ?3, ?4, 'pending', ?5, ?5)
             RETURNING id",
        )
        .bind(wanted_id)
        .bind(candidate_id)
        .bind(batch_id)
        .bind(destination)
        .bind(&now)
        .fetch_one(&self.pool)
        .await?)
    }

    pub async fn get_grab(&self, id: i64) -> Result<Option<Grab>, Error> {
        let row = sqlx::query("SELECT * FROM grab WHERE id = ?1")
            .bind(id)
            .fetch_optional(&self.pool)
            .await?;
        Ok(row.as_ref().map(grab_from_row))
    }

    pub async fn get_grab_by_destination(&self, destination: &str) -> Result<Option<Grab>, Error> {
        let row = sqlx::query("SELECT * FROM grab WHERE destination = ?1")
            .bind(destination)
            .fetch_optional(&self.pool)
            .await?;
        Ok(row.as_ref().map(grab_from_row))
    }

    /// Newest first.
    pub async fn grabs_for_wanted(&self, wanted_id: i64) -> Result<Vec<Grab>, Error> {
        let rows = sqlx::query("SELECT * FROM grab WHERE wanted_id = ?1 ORDER BY id DESC")
            .bind(wanted_id)
            .fetch_all(&self.pool)
            .await?;
        Ok(rows.iter().map(grab_from_row).collect())
    }

    pub async fn grabs_in_states(&self, states: &[&str]) -> Result<Vec<Grab>, Error> {
        let states = serde_json::to_string(states).expect("strings serialize");
        let rows = sqlx::query(
            "SELECT * FROM grab WHERE state IN (SELECT value FROM json_each(?1)) ORDER BY id",
        )
        .bind(states)
        .fetch_all(&self.pool)
        .await?;
        Ok(rows.iter().map(grab_from_row).collect())
    }

    /// Move a grab from `from` to `to` only if it is still in `from`.
    /// `reason` overwrites the stored one when given.
    pub async fn set_grab_state_if(
        &self,
        id: i64,
        from: &str,
        to: &str,
        reason: Option<&str>,
    ) -> Result<bool, Error> {
        let finished = is_terminal_grab_state(to).then(|| self.now_iso());
        let res = sqlx::query(
            "UPDATE grab SET state = ?3, reason = COALESCE(?4, reason),
                    finished_at = COALESCE(?5, finished_at)
             WHERE id = ?1 AND state = ?2",
        )
        .bind(id)
        .bind(from)
        .bind(to)
        .bind(reason)
        .bind(finished)
        .execute(&self.pool)
        .await?;
        Ok(res.rows_affected() == 1)
    }

    /// Fold one poll of slskd into the grab.  `last_progress_at` moves only
    /// when bytes grew and `queue_progress_at` only when the best queue
    /// position dropped: those two timestamps are the stall watchdog's
    /// evidence, so they must mean "something advanced", not "we looked".
    pub async fn record_grab_progress(
        &self,
        id: i64,
        bytes_transferred: i64,
        bytes_total: i64,
        min_place_in_queue: Option<i64>,
    ) -> Result<(), Error> {
        let now = self.now_iso();
        sqlx::query(
            "UPDATE grab SET
                last_progress_at = CASE WHEN ?2 > bytes_transferred THEN ?5
                                        ELSE last_progress_at END,
                queue_progress_at = CASE
                    WHEN ?4 IS NOT NULL AND (min_place_in_queue IS NULL OR ?4 < min_place_in_queue)
                    THEN ?5 ELSE queue_progress_at END,
                bytes_transferred = MAX(bytes_transferred, ?2),
                bytes_total = ?3,
                min_place_in_queue = ?4,
                state = CASE WHEN state = 'enqueued' AND ?2 > 0 THEN 'downloading' ELSE state END
             WHERE id = ?1 AND state IN ('enqueued', 'downloading')",
        )
        .bind(id)
        .bind(bytes_transferred)
        .bind(bytes_total)
        .bind(min_place_in_queue)
        .bind(&now)
        .execute(&self.pool)
        .await?;
        Ok(())
    }

    /// Remember the hand-off folder; the first event wins and later ones (the
    /// other discs of the same album) leave it alone.  Returns what is stored.
    pub async fn set_grab_album_dir(&self, id: i64, dir: &str) -> Result<Option<String>, Error> {
        sqlx::query("UPDATE grab SET album_dir = ?2 WHERE id = ?1 AND album_dir IS NULL")
            .bind(id)
            .bind(dir)
            .execute(&self.pool)
            .await?;
        Ok(
            sqlx::query_scalar("SELECT album_dir FROM grab WHERE id = ?1")
                .bind(id)
                .fetch_optional(&self.pool)
                .await?
                .flatten(),
        )
    }

    // -------------------------------------------------------------- handoff

    /// Take the hand-off lock for `local_dir`: `Some(id)` when this call
    /// inserted the row, `None` when a row already exists, which means
    /// another pass already owns this folder and the caller must stop.
    pub async fn claim_handoff(
        &self,
        grab_id: i64,
        local_dir: &str,
        importer: &str,
    ) -> Result<Option<i64>, Error> {
        Ok(sqlx::query_scalar(
            "INSERT INTO handoff (grab_id, local_dir, importer, at)
             VALUES (?1, ?2, ?3, ?4)
             ON CONFLICT (local_dir) DO NOTHING
             RETURNING id",
        )
        .bind(grab_id)
        .bind(local_dir)
        .bind(importer)
        .bind(self.now_iso())
        .fetch_optional(&self.pool)
        .await?)
    }

    pub async fn record_handoff_outcome(
        &self,
        id: i64,
        outcome: &str,
        detail: &str,
        external_id: Option<&str>,
    ) -> Result<(), Error> {
        sqlx::query(
            "UPDATE handoff SET outcome = ?2, detail = ?3, external_id = ?4, finished_at = ?5
             WHERE id = ?1",
        )
        .bind(id)
        .bind(outcome)
        .bind(detail)
        .bind(external_id)
        .bind(self.now_iso())
        .execute(&self.pool)
        .await?;
        Ok(())
    }

    /// Record that an unanswered hand-off is about to go to `importer`.  The
    /// importer can change between attempts (the settings page swaps it
    /// live), and the row should name the one that answered.
    ///
    /// Also consumes a person's `duplicate_action`: the caller already holds
    /// it, and a crash or an importer retry after this point must not replay
    /// a `remove` nobody confirmed again (ADR 0012).
    pub async fn dispatch_handoff(&self, id: i64, importer: &str) -> Result<(), Error> {
        sqlx::query(
            "UPDATE handoff SET importer = ?2, duplicate_action = NULL
             WHERE id = ?1 AND outcome IS NULL",
        )
        .bind(id)
        .bind(importer)
        .execute(&self.pool)
        .await?;
        Ok(())
    }

    /// Keep a hand-off on the reconciler's list with the latest error.
    pub async fn note_handoff_retry(&self, id: i64, detail: &str) -> Result<(), Error> {
        sqlx::query("UPDATE handoff SET detail = ?2 WHERE id = ?1 AND outcome IS NULL")
            .bind(id)
            .bind(detail)
            .execute(&self.pool)
            .await?;
        Ok(())
    }

    /// Hand-offs the importer has not answered: inserted, then a crash, an
    /// importer outage, or an importer that was not configured yet.
    pub async fn unanswered_handoffs(&self) -> Result<Vec<Handoff>, Error> {
        let rows = sqlx::query(
            "SELECT * FROM handoff WHERE outcome IS NULL AND betanin_status IS NULL ORDER BY id",
        )
        .fetch_all(&self.pool)
        .await?;
        Ok(rows.iter().map(handoff_from_row).collect())
    }

    pub async fn handoff_for_grab(&self, grab_id: i64) -> Result<Option<Handoff>, Error> {
        let row = sqlx::query("SELECT * FROM handoff WHERE grab_id = ?1 ORDER BY id DESC LIMIT 1")
            .bind(grab_id)
            .fetch_optional(&self.pool)
            .await?;
        Ok(row.as_ref().map(handoff_from_row))
    }

    /// Put an answered hand-off back on the reconciler's list: a retry of
    /// one the importer refused, or an import as `release_mbid` from the
    /// Imports page.  A `None` release keeps any earlier choice;
    /// `duplicate_action` (keep | remove) applies to this import only.
    pub async fn reset_handoff(
        &self,
        id: i64,
        release_mbid: Option<&str>,
        duplicate_action: Option<&str>,
    ) -> Result<bool, Error> {
        let res = sqlx::query(
            "UPDATE handoff SET outcome = NULL, finished_at = NULL,
                    release_mbid = coalesce(?2, release_mbid),
                    duplicate_action = ?3
             WHERE id = ?1 AND outcome IS NOT NULL",
        )
        .bind(id)
        .bind(release_mbid)
        .bind(duplicate_action)
        .execute(&self.pool)
        .await?;
        Ok(res.rows_affected() == 1)
    }

    // --------------------------------------------------------------- cursor

    pub async fn get_cursor(&self, name: &str) -> Result<Option<String>, Error> {
        Ok(
            sqlx::query_scalar("SELECT value FROM cursor WHERE name = ?1")
                .bind(name)
                .fetch_optional(&self.pool)
                .await?,
        )
    }

    pub async fn set_cursor(&self, name: &str, value: &str) -> Result<(), Error> {
        sqlx::query(
            "INSERT INTO cursor (name, value) VALUES (?1, ?2)
             ON CONFLICT (name) DO UPDATE SET value = ?2",
        )
        .bind(name)
        .bind(value)
        .execute(&self.pool)
        .await?;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use crate::store::test_store;
    use crate::{AttemptResult, NewCandidate, WantedSource};

    async fn seed(store: &crate::Store) -> (i64, Vec<i64>) {
        store
            .add_wanted(
                "0d1b9a5e-0000-4000-8000-000000000001",
                WantedSource::Manual,
                None,
            )
            .await
            .unwrap();
        let wanted = store
            .wanted_by_rg_mbid("0d1b9a5e-0000-4000-8000-000000000001")
            .await
            .unwrap()
            .unwrap()
            .id;
        let attempt = store.add_attempt(wanted, &store.now_iso()).await.unwrap();
        let cand = |user: &str, score: f64, verdict: &str| NewCandidate {
            username: user.into(),
            remote_folder: format!("@@{user}\\Music\\Album"),
            files: "[]".into(),
            score,
            score_breakdown: "{}".into(),
            reasons: "[]".into(),
            matched_release_mbid: None,
            verdict: verdict.into(),
        };
        let result = AttemptResult {
            outcome: "candidates".into(),
            reason: None,
            queries: vec![],
            slskd_search_ids: vec![],
            response_count: 0,
            file_count: 0,
        };
        store
            .finish_attempt(
                attempt,
                &store.now_iso(),
                &result,
                &[
                    cand("a", 0.9, "below_floor"),
                    cand("b", 0.7, "below_floor"),
                    cand("c", 0.95, "rejected"),
                ],
            )
            .await
            .unwrap();
        let (rows, _) = store.untried_candidates(wanted).await.unwrap();
        (wanted, rows.iter().map(|r| r.id).collect())
    }

    #[tokio::test]
    async fn untried_candidates_skip_rejected_superseded_and_grabbed() {
        let store = test_store().await;
        let (wanted, ids) = seed(&store).await;
        assert_eq!(ids.len(), 2, "rejected one is never tried");
        let first = store.get_candidate(ids[0]).await.unwrap().unwrap();
        assert_eq!(first.row.candidate.username, "a");
        assert_eq!(first.wanted_id, wanted);

        store
            .insert_pending_grab(wanted, ids[0], "batch-1", "coda/1-a")
            .await
            .unwrap();
        let (rows, finished) = store.untried_candidates(wanted).await.unwrap();
        assert_eq!(
            rows.iter()
                .map(|r| r.candidate.username.as_str())
                .collect::<Vec<_>>(),
            ["b"]
        );
        assert!(finished.is_some());

        store.supersede_candidate(ids[1], "stalled").await.unwrap();
        let (rows, _) = store.untried_candidates(wanted).await.unwrap();
        assert!(rows.is_empty());
        let b = store.get_candidate(ids[1]).await.unwrap().unwrap();
        assert_eq!(b.row.candidate.verdict, "superseded");
        let reasons: serde_json::Value = serde_json::from_str(&b.row.candidate.reasons).unwrap();
        assert_eq!(reasons[0]["code"], "superseded");
        assert_eq!(reasons[0]["detail"], "stalled");
    }

    #[tokio::test]
    async fn grab_state_is_compare_and_set() {
        let store = test_store().await;
        let (wanted, ids) = seed(&store).await;
        let id = store
            .insert_pending_grab(wanted, ids[0], "batch-1", "coda/1-a")
            .await
            .unwrap();
        assert!(
            store
                .set_grab_state_if(id, "pending", "enqueued", None)
                .await
                .unwrap()
        );
        assert!(
            !store
                .set_grab_state_if(id, "pending", "failed", Some("x"))
                .await
                .unwrap()
        );
        let g = store.get_grab(id).await.unwrap().unwrap();
        assert_eq!(g.state, "enqueued");
        assert_eq!(g.reason, None);
        assert!(
            store
                .set_grab_state_if(id, "enqueued", "cancelled", Some("partial"))
                .await
                .unwrap()
        );
        let g = store.get_grab(id).await.unwrap().unwrap();
        assert_eq!(g.reason.as_deref(), Some("partial"));
        assert!(g.finished_at.is_some());
    }

    #[tokio::test]
    async fn progress_moves_timestamps_only_on_advance() {
        let store = test_store().await;
        let (wanted, ids) = seed(&store).await;
        let id = store
            .insert_pending_grab(wanted, ids[0], "batch-1", "coda/1-a")
            .await
            .unwrap();
        store
            .set_grab_state_if(id, "pending", "enqueued", None)
            .await
            .unwrap();
        store
            .record_grab_progress(id, 0, 100, Some(5))
            .await
            .unwrap();
        let g = store.get_grab(id).await.unwrap().unwrap();
        assert_eq!(g.state, "enqueued");
        assert_eq!(g.min_place_in_queue, Some(5));
        let first_queue = g.queue_progress_at.clone().unwrap();

        // Same position: no queue progress recorded.
        store
            .record_grab_progress(id, 0, 100, Some(5))
            .await
            .unwrap();
        let g = store.get_grab(id).await.unwrap().unwrap();
        assert_eq!(g.queue_progress_at.as_deref(), Some(first_queue.as_str()));
        assert_eq!(g.last_progress_at, g.enqueued_at);

        store.record_grab_progress(id, 40, 100, None).await.unwrap();
        let g = store.get_grab(id).await.unwrap().unwrap();
        assert_eq!(g.state, "downloading");
        assert_eq!(g.bytes_transferred, 40);
        assert_eq!(g.min_place_in_queue, None);
    }

    #[tokio::test]
    async fn handoff_claim_is_the_lock() {
        let store = test_store().await;
        let (wanted, ids) = seed(&store).await;
        let g = store
            .insert_pending_grab(wanted, ids[0], "batch-1", "coda/1-a")
            .await
            .unwrap();
        let dir = "/downloads/coda/1-a/Music/Pepo Galán";
        let h = store.claim_handoff(g, dir, "command").await.unwrap();
        assert!(h.is_some());
        assert_eq!(store.claim_handoff(g, dir, "command").await.unwrap(), None);
        let pending = store.unanswered_handoffs().await.unwrap();
        assert_eq!(pending.len(), 1);
        assert_eq!(pending[0].local_dir, dir);
        assert_eq!(pending[0].importer.as_deref(), Some("command"));

        store
            .record_handoff_outcome(h.unwrap(), "failed", "exit 1", None)
            .await
            .unwrap();
        assert!(store.unanswered_handoffs().await.unwrap().is_empty());
        assert!(
            store
                .reset_handoff(h.unwrap(), None, Some("remove"))
                .await
                .unwrap()
        );
        let pending = store.unanswered_handoffs().await.unwrap();
        assert_eq!(pending.len(), 1);
        assert_eq!(pending[0].duplicate_action.as_deref(), Some("remove"));
        store.dispatch_handoff(h.unwrap(), "command").await.unwrap();
        assert_eq!(
            store.unanswered_handoffs().await.unwrap()[0].duplicate_action,
            None,
            "dispatch consumes it: an importer retry must not remove again"
        );
        assert!(
            !store.reset_handoff(h.unwrap(), None, None).await.unwrap(),
            "an unanswered hand-off is already queued"
        );

        // Import as another release: the choice sticks through a plain retry.
        store
            .record_handoff_outcome(h.unwrap(), "accepted", "ok", None)
            .await
            .unwrap();
        assert!(
            store
                .reset_handoff(h.unwrap(), Some("rel-2"), None)
                .await
                .unwrap()
        );
        store
            .record_handoff_outcome(h.unwrap(), "failed", "exit 1", None)
            .await
            .unwrap();
        assert!(store.reset_handoff(h.unwrap(), None, None).await.unwrap());
        assert!(
            store.unanswered_handoffs().await.unwrap()[0]
                .duplicate_action
                .is_none(),
            "replacing applies to one import, not every retry after it"
        );
        let row = &store.import_rows().await.unwrap()[0];
        assert_eq!(row.release_mbid.as_deref(), Some("rel-2"));
        assert!(row.release_chosen);
        assert_eq!(row.destination, "coda/1-a");
        assert_eq!(row.outcome, None);
    }

    #[tokio::test]
    async fn album_dir_first_event_wins_and_cursor_round_trips() {
        let store = test_store().await;
        let (wanted, ids) = seed(&store).await;
        let g = store
            .insert_pending_grab(wanted, ids[0], "batch-1", "coda/1-a")
            .await
            .unwrap();
        assert_eq!(
            store.set_grab_album_dir(g, "/d/one").await.unwrap(),
            Some("/d/one".into())
        );
        assert_eq!(
            store.set_grab_album_dir(g, "/d/two").await.unwrap(),
            Some("/d/one".into())
        );
        assert_eq!(store.get_cursor("x").await.unwrap(), None);
        store.set_cursor("x", "1").await.unwrap();
        store.set_cursor("x", "2").await.unwrap();
        assert_eq!(store.get_cursor("x").await.unwrap().as_deref(), Some("2"));
    }

    #[tokio::test]
    async fn unfinished_downloads_reserve_their_full_size() {
        let store = test_store().await;
        let (wanted, ids) = seed(&store).await;
        // The second size is more than SUM can add up; peers choose them.
        for (id, files) in [
            (
                ids[0],
                r#"[{"size":600},{"size":400},{"size":-900}]"#.to_string(),
            ),
            (
                ids[1],
                format!(r#"[{{"size":{0}}},{{"size":{0}}}]"#, i64::MAX),
            ),
        ] {
            sqlx::query("UPDATE candidate SET files = ?2 WHERE id = ?1")
                .bind(id)
                .bind(files)
                .execute(store.pool())
                .await
                .unwrap();
        }
        let reserved = async || store.reserved_download_bytes().await.unwrap();
        assert_eq!(reserved().await, 0);
        let id = store
            .insert_pending_grab(wanted, ids[0], "batch-1", "coda/1-a")
            .await
            .unwrap();
        assert_eq!(reserved().await, 1000);
        store
            .set_grab_state_if(id, "pending", "enqueued", None)
            .await
            .unwrap();
        assert_eq!(reserved().await, 1000);
        store
            .record_grab_progress(id, 250, 1000, None)
            .await
            .unwrap();
        assert_eq!(reserved().await, 1000, "downloading");
        store
            .set_grab_state_if(id, "downloading", "downloaded", None)
            .await
            .unwrap();
        assert_eq!(reserved().await, 0, "all of it is on the disk");
        store
            .insert_pending_grab(wanted, ids[1], "batch-2", "coda/1-b")
            .await
            .unwrap();
        assert_eq!(reserved().await, i64::MAX as u64);
    }
}
