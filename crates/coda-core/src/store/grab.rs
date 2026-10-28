//! The M3 crash-safety pipeline (`crate::pipeline`) uses the first block of
//! functions; M4 acquisition uses `store/acquire.rs`.

use sqlx::Row;

use super::Store;
use crate::Error;

impl Store {
    pub async fn insert_grab(
        &self,
        wanted_id: i64,
        candidate_id: i64,
        batch_id: &str,
        destination: &str,
    ) -> Result<i64, Error> {
        let now = self.now_iso();
        let row = sqlx::query(
            "INSERT INTO grab (wanted_id, candidate_id, batch_id, destination, state, enqueued_at, last_progress_at)
             VALUES (?1, ?2, ?3, ?4, 'enqueued', ?5, ?5)
             RETURNING id",
        )
        .bind(wanted_id)
        .bind(candidate_id)
        .bind(batch_id)
        .bind(destination)
        .bind(&now)
        .fetch_one(&self.pool)
        .await?;
        Ok(row.get(0))
    }

    pub async fn get_grab_by_batch_id(&self, batch_id: &str) -> Result<Option<Grab>, Error> {
        let row = sqlx::query("SELECT * FROM grab WHERE batch_id = ?1")
            .bind(batch_id)
            .fetch_optional(&self.pool)
            .await?;
        Ok(row.as_ref().map(grab_from_row))
    }

    pub async fn update_grab_progress(
        &self,
        id: i64,
        bytes_transferred: i64,
        bytes_total: i64,
    ) -> Result<(), Error> {
        let now = self.now_iso();
        sqlx::query(
            "UPDATE grab
                SET bytes_transferred = ?2, bytes_total = ?3, last_progress_at = ?4,
                    state = CASE WHEN state = 'enqueued' THEN 'downloading' ELSE state END
              WHERE id = ?1",
        )
        .bind(id)
        .bind(bytes_transferred)
        .bind(bytes_total)
        .bind(&now)
        .execute(&self.pool)
        .await?;
        Ok(())
    }

    pub async fn set_grab_state(&self, id: i64, state: &str) -> Result<(), Error> {
        sqlx::query("UPDATE grab SET state = ?2 WHERE id = ?1")
            .bind(id)
            .bind(state)
            .execute(&self.pool)
            .await?;
        Ok(())
    }

    /// Every grab still in motion or waiting on a person, plus the `recent`
    /// most recently finished ones, newest first.
    ///
    /// "Waiting on a person" is every `downloaded` grab (on disk, not yet
    /// taken by an importer) and every `stalled` or `failed` grab that no
    /// newer grab for its wanted item has replaced. Superseded ones count as
    /// finished, so the list does not grow with every re-source.
    pub async fn activity_grabs(&self, recent: i64) -> Result<Vec<ActivityGrab>, Error> {
        let rows = sqlx::query(
            "WITH g AS (
                 SELECT grab.*,
                        EXISTS (SELECT 1 FROM grab n
                                 WHERE n.wanted_id = grab.wanted_id AND n.id > grab.id)
                            AS superseded
                   FROM grab
             )
             SELECT g.*, w.rg_mbid, c.username, c.remote_folder,
                    json_array_length(c.files) AS file_count
               FROM g
               JOIN wanted w ON w.id = g.wanted_id
               JOIN candidate c ON c.id = g.candidate_id
              WHERE g.state IN ('pending', 'enqueued', 'downloading', 'downloaded')
                 OR (g.state IN ('stalled', 'failed') AND NOT g.superseded)
                 OR g.id IN (SELECT id FROM g
                              WHERE state IN ('complete', 'cancelled')
                                 OR (state IN ('stalled', 'failed') AND superseded)
                              ORDER BY COALESCE(finished_at, last_progress_at) DESC
                              LIMIT ?1)
              ORDER BY g.id DESC",
        )
        .bind(recent)
        .fetch_all(&self.pool)
        .await?;
        Ok(rows
            .iter()
            .map(|r| ActivityGrab {
                grab: grab_from_row(r),
                rg_mbid: r.get("rg_mbid"),
                peer: r.get("username"),
                remote_folder: r.get("remote_folder"),
                file_count: r.get("file_count"),
                superseded: r.get("superseded"),
            })
            .collect())
    }

    pub async fn list_stalled_grabs(
        &self,
        stall_threshold: std::time::Duration,
    ) -> Result<Vec<Grab>, Error> {
        let threshold = crate::clock::to_iso(
            self.clock()
                .now()
                .checked_sub(stall_threshold)
                .unwrap_or(std::time::SystemTime::UNIX_EPOCH),
        );
        let rows = sqlx::query(
            "SELECT * FROM grab
             WHERE state = 'downloading' AND last_progress_at <= ?1",
        )
        .bind(&threshold)
        .fetch_all(&self.pool)
        .await?;
        Ok(rows.into_iter().map(|r| grab_from_row(&r)).collect())
    }

    // ---------------------------------------------------------------- handoff

    pub async fn insert_handoff(&self, grab_id: i64, local_dir: &str) -> Result<i64, Error> {
        let now = self.now_iso();
        let row = sqlx::query(
            "INSERT INTO handoff (grab_id, local_dir, at)
             VALUES (?1, ?2, ?3)
             RETURNING id",
        )
        .bind(grab_id)
        .bind(local_dir)
        .bind(&now)
        .fetch_one(&self.pool)
        .await?;
        Ok(row.get(0))
    }

    pub async fn get_handoff_by_local_dir(
        &self,
        local_dir: &str,
    ) -> Result<Option<Handoff>, Error> {
        let row = sqlx::query("SELECT * FROM handoff WHERE local_dir = ?1")
            .bind(local_dir)
            .fetch_optional(&self.pool)
            .await?;
        Ok(row.as_ref().map(handoff_from_row))
    }

    pub async fn update_handoff_status(
        &self,
        id: i64,
        status: i32,
        body: &str,
    ) -> Result<(), Error> {
        sqlx::query("UPDATE handoff SET betanin_status = ?2, betanin_body = ?3 WHERE id = ?1")
            .bind(id)
            .bind(status)
            .bind(body)
            .execute(&self.pool)
            .await?;
        Ok(())
    }

    pub async fn list_incomplete_handoffs(&self) -> Result<Vec<Handoff>, Error> {
        let rows = sqlx::query("SELECT * FROM handoff WHERE betanin_status IS NULL")
            .fetch_all(&self.pool)
            .await?;
        Ok(rows.into_iter().map(|r| handoff_from_row(&r)).collect())
    }
}

/// A grab as the Activity page lists it: the grab, what it is for, and who
/// it is from.
#[derive(Debug, Clone)]
pub struct ActivityGrab {
    pub grab: Grab,
    pub rg_mbid: String,
    /// The Soulseek user the folder comes from.
    pub peer: String,
    /// Raw, backslash-separated, as the peer shares it.
    pub remote_folder: String,
    pub file_count: i64,
    /// A newer grab exists for the same wanted item: coda re-sourced it or
    /// the user grabbed again, so this one needs no one.
    pub superseded: bool,
}

#[derive(Debug, Clone)]
pub struct Grab {
    pub id: i64,
    pub wanted_id: i64,
    pub candidate_id: i64,
    pub batch_id: String,
    pub destination: String,
    pub state: String,
    pub bytes_transferred: i64,
    pub bytes_total: i64,
    pub last_progress_at: String,
    pub enqueued_at: String,
    pub reason: Option<String>,
    pub album_dir: Option<String>,
    pub min_place_in_queue: Option<i64>,
    pub queue_progress_at: Option<String>,
    pub finished_at: Option<String>,
}

pub(crate) fn grab_from_row(r: &sqlx::sqlite::SqliteRow) -> Grab {
    Grab {
        id: r.get("id"),
        wanted_id: r.get("wanted_id"),
        candidate_id: r.get("candidate_id"),
        batch_id: r.get("batch_id"),
        destination: r.get("destination"),
        state: r.get("state"),
        bytes_transferred: r.get("bytes_transferred"),
        bytes_total: r.get("bytes_total"),
        last_progress_at: r.get("last_progress_at"),
        enqueued_at: r.get("enqueued_at"),
        reason: r.get("reason"),
        album_dir: r.get("album_dir"),
        min_place_in_queue: r.get("min_place_in_queue"),
        queue_progress_at: r.get("queue_progress_at"),
        finished_at: r.get("finished_at"),
    }
}

#[derive(Debug, Clone)]
pub struct Handoff {
    pub id: i64,
    pub grab_id: i64,
    pub local_dir: String,
    pub betanin_status: Option<i32>,
    pub betanin_body: Option<String>,
    pub at: String,
    pub importer: Option<String>,
    /// accepted | failed; None until the importer has answered.
    pub outcome: Option<String>,
    pub detail: Option<String>,
    pub external_id: Option<String>,
    pub finished_at: Option<String>,
}

pub(crate) fn handoff_from_row(r: &sqlx::sqlite::SqliteRow) -> Handoff {
    Handoff {
        id: r.get("id"),
        grab_id: r.get("grab_id"),
        local_dir: r.get("local_dir"),
        betanin_status: r.get("betanin_status"),
        betanin_body: r.get("betanin_body"),
        at: r.get("at"),
        importer: r.get("importer"),
        outcome: r.get("outcome"),
        detail: r.get("detail"),
        external_id: r.get("external_id"),
        finished_at: r.get("finished_at"),
    }
}

#[cfg(test)]
mod tests {
    use crate::store::test_store;
    use crate::{AttemptResult, NewCandidate, Store, WantedSource};

    /// A wanted item with one candidate per user; returns (wanted, candidates).
    async fn wanted_with_candidates(store: &Store, rg: &str, users: &[&str]) -> (i64, Vec<i64>) {
        store
            .add_wanted(rg, WantedSource::Manual, None)
            .await
            .unwrap();
        let wanted = store.wanted_by_rg_mbid(rg).await.unwrap().unwrap().id;
        let attempt = store.add_attempt(wanted, &store.now_iso()).await.unwrap();
        let cands: Vec<NewCandidate> = users
            .iter()
            .map(|u| NewCandidate {
                username: (*u).into(),
                remote_folder: format!("@@{u}\\Music\\Album"),
                files: r#"[{"filename":"01.flac"},{"filename":"02.flac"}]"#.into(),
                score: 0.8,
                score_breakdown: "{}".into(),
                reasons: "[]".into(),
                matched_release_mbid: None,
                verdict: "below_floor".into(),
            })
            .collect();
        let result = AttemptResult {
            outcome: "candidates".into(),
            reason: None,
            queries: vec![],
            slskd_search_ids: vec![],
            response_count: 0,
            file_count: 0,
        };
        store
            .finish_attempt(attempt, &store.now_iso(), &result, &cands)
            .await
            .unwrap();
        let (rows, _) = store.untried_candidates(wanted).await.unwrap();
        let mut ids: Vec<(String, i64)> = rows
            .iter()
            .map(|r| (r.candidate.username.clone(), r.id))
            .collect();
        ids.sort();
        (wanted, ids.into_iter().map(|(_, id)| id).collect())
    }

    #[tokio::test]
    async fn activity_keeps_live_and_unresolved_grabs_and_caps_the_finished() {
        let store = test_store().await;
        let rg_a = "0d1b9a5e-0000-4000-8000-00000000000a";
        let rg_b = "0d1b9a5e-0000-4000-8000-00000000000b";
        // Album A: the first source stalled, the second downloaded and waits
        // for an importer.  Album B: one source stalled, nothing replaced it.
        let (wa, ca) = wanted_with_candidates(&store, rg_a, &["alice", "bob"]).await;
        let (wb, cb) = wanted_with_candidates(&store, rg_b, &["carol"]).await;
        let a1 = store
            .insert_grab(wa, ca[0], "batch-a1", "coda/a1")
            .await
            .unwrap();
        store
            .set_grab_state_if(a1, "enqueued", "stalled", Some("no bytes"))
            .await
            .unwrap();
        let a2 = store
            .insert_grab(wa, ca[1], "batch-a2", "coda/a2")
            .await
            .unwrap();
        store
            .set_grab_state_if(a2, "enqueued", "downloaded", None)
            .await
            .unwrap();
        let b1 = store
            .insert_grab(wb, cb[0], "batch-b1", "coda/b1")
            .await
            .unwrap();
        store
            .set_grab_state_if(b1, "enqueued", "stalled", Some("queue stuck"))
            .await
            .unwrap();

        let all = store.activity_grabs(10).await.unwrap();
        let by_id = |id: i64| all.iter().find(|g| g.grab.id == id).unwrap();
        assert_eq!(
            all.iter().map(|g| g.grab.id).collect::<Vec<_>>(),
            vec![b1, a2, a1],
            "newest first"
        );
        assert!(by_id(a1).superseded, "a2 replaced a1");
        assert!(!by_id(a2).superseded);
        assert!(!by_id(b1).superseded, "nothing replaced b1");
        assert_eq!(by_id(a2).peer, "bob");
        assert_eq!(by_id(a2).remote_folder, "@@bob\\Music\\Album");
        assert_eq!(by_id(a2).rg_mbid, rg_a);
        assert_eq!(by_id(a2).file_count, 2);
        assert_eq!(by_id(b1).grab.reason.as_deref(), Some("queue stuck"));

        // With no room for finished grabs, the superseded stall drops out but
        // the unresolved stall and the download waiting for import stay.
        let live = store.activity_grabs(0).await.unwrap();
        assert_eq!(
            live.iter().map(|g| g.grab.id).collect::<Vec<_>>(),
            vec![b1, a2]
        );
    }
}
