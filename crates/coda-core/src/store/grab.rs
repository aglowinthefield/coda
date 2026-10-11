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
        let row = sqlx::query(
            "SELECT id, wanted_id, candidate_id, batch_id, destination, state,
                    bytes_transferred, bytes_total, last_progress_at
             FROM grab WHERE batch_id = ?1",
        )
        .bind(batch_id)
        .fetch_optional(&self.pool)
        .await?;
        Ok(row.map(|r| Grab {
            id: r.get("id"),
            wanted_id: r.get("wanted_id"),
            candidate_id: r.get("candidate_id"),
            batch_id: r.get("batch_id"),
            destination: r.get("destination"),
            state: r.get("state"),
            bytes_transferred: r.get("bytes_transferred"),
            bytes_total: r.get("bytes_total"),
            last_progress_at: r.get("last_progress_at"),
        }))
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
            "SELECT id, wanted_id, candidate_id, batch_id, destination, state,
                    bytes_transferred, bytes_total, last_progress_at
             FROM grab
             WHERE state = 'downloading' AND last_progress_at <= ?1",
        )
        .bind(&threshold)
        .fetch_all(&self.pool)
        .await?;
        Ok(rows
            .into_iter()
            .map(|r| Grab {
                id: r.get("id"),
                wanted_id: r.get("wanted_id"),
                candidate_id: r.get("candidate_id"),
                batch_id: r.get("batch_id"),
                destination: r.get("destination"),
                state: r.get("state"),
                bytes_transferred: r.get("bytes_transferred"),
                bytes_total: r.get("bytes_total"),
                last_progress_at: r.get("last_progress_at"),
            })
            .collect())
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
        let row = sqlx::query(
            "SELECT id, grab_id, local_dir, betanin_status, betanin_body, at
             FROM handoff WHERE local_dir = ?1",
        )
        .bind(local_dir)
        .fetch_optional(&self.pool)
        .await?;
        Ok(row.map(|r| Handoff {
            id: r.get("id"),
            grab_id: r.get("grab_id"),
            local_dir: r.get("local_dir"),
            betanin_status: r.get("betanin_status"),
            betanin_body: r.get("betanin_body"),
            at: r.get("at"),
        }))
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
        let rows = sqlx::query(
            "SELECT id, grab_id, local_dir, betanin_status, betanin_body, at
             FROM handoff WHERE betanin_status IS NULL",
        )
        .fetch_all(&self.pool)
        .await?;
        Ok(rows
            .into_iter()
            .map(|r| Handoff {
                id: r.get("id"),
                grab_id: r.get("grab_id"),
                local_dir: r.get("local_dir"),
                betanin_status: r.get("betanin_status"),
                betanin_body: r.get("betanin_body"),
                at: r.get("at"),
            })
            .collect())
    }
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
}

#[derive(Debug, Clone)]
pub struct Handoff {
    pub id: i64,
    pub grab_id: i64,
    pub local_dir: String,
    pub betanin_status: Option<i32>,
    pub betanin_body: Option<String>,
    pub at: String,
}
