use sqlx::Row;

use super::Store;
use crate::Error;

/// What a watch follows. The string forms match the `kind` CHECK constraint.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WatchKind {
    Label,
    Series,
    Artist,
    ReleaseGroup,
}

impl WatchKind {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Label => "label",
            Self::Series => "series",
            Self::Artist => "artist",
            Self::ReleaseGroup => "release_group",
        }
    }

    pub fn parse(s: &str) -> Option<Self> {
        match s {
            "label" => Some(Self::Label),
            "series" => Some(Self::Series),
            "artist" => Some(Self::Artist),
            "release_group" => Some(Self::ReleaseGroup),
            _ => None,
        }
    }
}

#[derive(Debug, Clone)]
pub struct Watch {
    pub id: i64,
    pub kind: String,
    pub mbid: String,
    pub name: String,
    pub enabled: bool,
    /// JSON. For label watches these are the fork's enum integers, mapped to
    /// MusicBrainz type names at query time by `coda_mb::TypeFilter`.
    pub filters: String,
    pub last_run_at: Option<String>,
}

impl Store {
    /// Insert or update a watch, keyed on (kind, mbid). Returns its id.
    pub async fn upsert_watch(
        &self,
        kind: WatchKind,
        mbid: &str,
        name: &str,
        filters: &str,
    ) -> Result<i64, Error> {
        let now = self.now_iso();
        let row = sqlx::query(
            "INSERT INTO watch (kind, mbid, name, filters, created_at)
             VALUES (?1, ?2, ?3, ?4, ?5)
             ON CONFLICT (kind, mbid) DO UPDATE SET name = ?3, filters = ?4
             RETURNING id",
        )
        .bind(kind.as_str())
        .bind(mbid)
        .bind(name)
        .bind(filters)
        .bind(&now)
        .fetch_one(&self.pool)
        .await?;
        Ok(row.get(0))
    }

    pub async fn list_watches(&self) -> Result<Vec<Watch>, Error> {
        let rows = sqlx::query(
            "SELECT id, kind, mbid, name, enabled, filters, last_run_at
             FROM watch ORDER BY kind, name",
        )
        .fetch_all(&self.pool)
        .await?;

        Ok(rows
            .into_iter()
            .map(|r| Watch {
                id: r.get("id"),
                kind: r.get("kind"),
                mbid: r.get("mbid"),
                name: r.get("name"),
                enabled: r.get::<i64, _>("enabled") != 0,
                filters: r.get("filters"),
                last_run_at: r.get("last_run_at"),
            })
            .collect())
    }

    /// Number of currently tracked wanted items for each watch.
    ///
    /// This is coda state rather than MusicBrainz metadata, so it can be
    /// collected for the entire watches page in one SQLite query.
    pub async fn count_wanted_by_watch(
        &self,
    ) -> Result<std::collections::HashMap<i64, i64>, Error> {
        let rows = sqlx::query(
            "SELECT source_watch_id, count(*) AS n
             FROM wanted
             WHERE source_watch_id IS NOT NULL
             GROUP BY source_watch_id",
        )
        .fetch_all(&self.pool)
        .await?;
        Ok(rows
            .into_iter()
            .map(|r| (r.get("source_watch_id"), r.get("n")))
            .collect())
    }

    /// Delete a watch by id. Returns true when a row was removed.
    ///
    /// Wanted items that came from this watch keep their data; their
    /// `source_watch_id` is set to NULL by the FK's ON DELETE SET NULL rule.
    pub async fn delete_watch(&self, id: i64) -> Result<bool, Error> {
        let res = sqlx::query("DELETE FROM watch WHERE id = ?1")
            .bind(id)
            .execute(&self.pool)
            .await?;
        Ok(res.rows_affected() > 0)
    }

    pub async fn mark_watch_run(&self, watch_id: i64) -> Result<(), Error> {
        let now = self.now_iso();
        sqlx::query("UPDATE watch SET last_run_at = ?2 WHERE id = ?1")
            .bind(watch_id)
            .bind(&now)
            .execute(&self.pool)
            .await?;
        Ok(())
    }
}

impl Store {
    /// Artist watches for these MBIDs, keyed by MBID, in one query.
    ///
    /// For artist search and the Library page, which show whether each row
    /// is monitored.
    pub async fn artist_watches_by_mbids(
        &self,
        mbids: &[String],
    ) -> Result<std::collections::HashMap<String, Watch>, Error> {
        self.watches_by_mbids(WatchKind::Artist, mbids).await
    }

    /// Watches of one kind for these MBIDs, keyed by MBID, in one query.
    /// MBIDs are bound as one JSON array.
    pub async fn watches_by_mbids(
        &self,
        kind: WatchKind,
        mbids: &[String],
    ) -> Result<std::collections::HashMap<String, Watch>, Error> {
        if mbids.is_empty() {
            return Ok(Default::default());
        }
        let ids = serde_json::to_string(mbids).expect("strings serialise");
        let rows = sqlx::query(
            "SELECT id, kind, mbid, name, enabled, filters, last_run_at
             FROM watch
             WHERE kind = ?2 AND mbid IN (SELECT value FROM json_each(?1))",
        )
        .bind(ids)
        .bind(kind.as_str())
        .fetch_all(&self.pool)
        .await?;

        Ok(rows
            .into_iter()
            .map(|r| {
                let w = Watch {
                    id: r.get("id"),
                    kind: r.get("kind"),
                    mbid: r.get("mbid"),
                    name: r.get("name"),
                    enabled: r.get::<i64, _>("enabled") != 0,
                    filters: r.get("filters"),
                    last_run_at: r.get("last_run_at"),
                };
                (w.mbid.clone(), w)
            })
            .collect())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::store::WantedSource;
    use crate::store::test_store;

    #[tokio::test]
    async fn watches_are_keyed_on_kind_and_mbid() {
        let s = test_store().await;
        let a = s
            .upsert_watch(WatchKind::Label, "abc", "12th Isle", "{}")
            .await
            .unwrap();
        let b = s
            .upsert_watch(WatchKind::Label, "abc", "12th Isle (renamed)", "{}")
            .await
            .unwrap();
        assert_eq!(a, b, "same kind+mbid must update, not duplicate");

        let all = s.list_watches().await.unwrap();
        assert_eq!(all.len(), 1);
        assert_eq!(all[0].name, "12th Isle (renamed)");
    }

    #[tokio::test]
    async fn counts_wanted_items_for_each_watch_in_one_result() {
        let s = test_store().await;
        let watch = s
            .upsert_watch(WatchKind::Label, "watch-1", "12th Isle", "{}")
            .await
            .unwrap();
        s.add_wanted("rg-from-watch", WantedSource::Watch, Some(watch))
            .await
            .unwrap();
        s.add_wanted("rg-manual", WantedSource::Manual, None)
            .await
            .unwrap();

        assert_eq!(
            s.count_wanted_by_watch().await.unwrap().get(&watch),
            Some(&1)
        );
    }

    #[tokio::test]
    async fn delete_watch_removes_the_row() {
        let s = test_store().await;
        let id = s
            .upsert_watch(WatchKind::Label, "delete-test", "12th Isle", "{}")
            .await
            .unwrap();

        assert_eq!(s.list_watches().await.unwrap().len(), 1);
        assert!(
            s.delete_watch(id).await.unwrap(),
            "first delete returns true"
        );
        assert!(s.list_watches().await.unwrap().is_empty());
        assert!(
            !s.delete_watch(id).await.unwrap(),
            "second delete returns false"
        );
    }

    #[tokio::test]
    async fn delete_watch_nulls_source_on_wanted_items() {
        let s = test_store().await;
        let watch_id = s
            .upsert_watch(WatchKind::Label, "nullify-test", "Test Label", "{}")
            .await
            .unwrap();
        s.add_wanted("rg-from-watch", WantedSource::Watch, Some(watch_id))
            .await
            .unwrap();

        s.delete_watch(watch_id).await.unwrap();

        // The wanted item survives; source_watch_id goes NULL via ON DELETE SET NULL.
        let items = s.list_wanted("wanted", 10).await.unwrap();
        assert_eq!(items.len(), 1, "wanted item must survive watch deletion");
        assert_eq!(items[0].rg_mbid, "rg-from-watch");

        // Directly assert that source_watch_id was set NULL, not left stale.
        let source_watch_id: Option<i64> = sqlx::query_scalar(
            "SELECT source_watch_id FROM wanted WHERE rg_mbid = 'rg-from-watch'",
        )
        .fetch_one(s.pool())
        .await
        .unwrap();
        assert!(
            source_watch_id.is_none(),
            "source_watch_id must be NULL after watch deleted, got {:?}",
            source_watch_id
        );
    }

    #[tokio::test]
    async fn artist_watches_by_mbids_ignores_other_kinds() {
        let s = test_store().await;
        let artist = s
            .upsert_watch(WatchKind::Artist, "boc", "Boards of Canada", "{}")
            .await
            .unwrap();
        // Same MBID string under another kind must not leak in.
        s.upsert_watch(WatchKind::Label, "warp", "Warp", "{}")
            .await
            .unwrap();
        s.upsert_watch(WatchKind::Label, "boc", "not an artist", "{}")
            .await
            .unwrap();

        let got = s
            .artist_watches_by_mbids(&["boc".into(), "warp".into(), "none".into()])
            .await
            .unwrap();
        assert_eq!(got.len(), 1);
        assert_eq!(got["boc"].id, artist);
        assert_eq!(got["boc"].name, "Boards of Canada");

        let labels = s
            .watches_by_mbids(WatchKind::Label, &["boc".into(), "warp".into()])
            .await
            .unwrap();
        assert_eq!(labels["warp"].name, "Warp");
        assert_eq!(labels["boc"].name, "not an artist");
    }
}
