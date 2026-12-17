//! Hand-offs as the Imports page lists them: each with the grab, album and
//! release it was for.  What became of the folder is not stored: the route
//! reads the disk and beets for that, every time.

use sqlx::Row;

use super::{Error, Store};

/// One hand-off with what the Imports page shows next to it.
#[derive(Debug, Clone)]
pub struct ImportRow {
    pub handoff_id: i64,
    pub grab_id: i64,
    pub grab_state: String,
    /// `coda/<wanted>-<batch8>`, the folder under slskd's downloads directory.
    pub destination: String,
    pub rg_mbid: String,
    pub peer: String,
    pub importer: Option<String>,
    /// accepted | failed; None while the importer has not answered.
    pub outcome: Option<String>,
    pub detail: Option<String>,
    /// When the importer answered, or when the hand-off started.
    pub at: String,
    /// The release the next import uses: a person's choice, else the
    /// candidate's duration match.
    pub release_mbid: Option<String>,
    /// True when `release_mbid` is a person's choice.
    pub release_chosen: bool,
    /// The grabbed candidate's file listing: slskd's JSON, as enqueued.
    pub candidate_files: String,
}

impl Store {
    /// Every hand-off, most recent first.  One query; about 2,000 rows here.
    pub async fn import_rows(&self) -> Result<Vec<ImportRow>, Error> {
        let rows = sqlx::query(
            "SELECT h.id, h.grab_id, g.state, g.destination, w.rg_mbid, c.username,
                    h.importer, h.outcome, h.detail, coalesce(h.finished_at, h.at) AS at,
                    coalesce(h.release_mbid, c.matched_release_mbid) AS release_mbid,
                    h.release_mbid IS NOT NULL AS release_chosen, c.files
             FROM handoff h
             JOIN grab g ON g.id = h.grab_id
             JOIN wanted w ON w.id = g.wanted_id
             JOIN candidate c ON c.id = g.candidate_id
             ORDER BY coalesce(h.finished_at, h.at) DESC, h.id DESC",
        )
        .fetch_all(&self.pool)
        .await?;
        Ok(rows
            .iter()
            .map(|r| ImportRow {
                handoff_id: r.get("id"),
                grab_id: r.get("grab_id"),
                grab_state: r.get("state"),
                destination: r.get("destination"),
                rg_mbid: r.get("rg_mbid"),
                peer: r.get("username"),
                importer: r.get("importer"),
                outcome: r.get("outcome"),
                detail: r.get("detail"),
                at: r.get("at"),
                release_mbid: r.get("release_mbid"),
                release_chosen: r.get("release_chosen"),
                candidate_files: r.get("files"),
            })
            .collect())
    }
}
