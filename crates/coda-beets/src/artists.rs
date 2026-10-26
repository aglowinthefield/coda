//! The library seen by artist: the Library page, per-artist album counts for
//! search results, and ownership across an artist's whole discography.
//!
//! MBID lists are bound as one JSON array and expanded with `json_each`,
//! rather than as a generated `?1,?2,...` list: an artist page can carry a few
//! thousand release ids, and one bound parameter keeps the SQL string static.

use std::collections::{HashMap, HashSet};

use sqlx::Row;

use crate::{BeetsLibrary, Error, retry_busy};

/// One artist as the library knows it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LibraryArtist {
    /// beets `mb_albumartistid`. `None` for albums tagged without one, which
    /// are grouped by their `albumartist` name instead.
    pub mbid: Option<String>,
    /// beets `albumartist`, taken from the artist's solo albums when there are
    /// any, so "Philip Glass" wins over "Philip Glass; Nicolas Horvath".
    pub name: String,
    pub sort_name: Option<String>,
    pub album_count: i64,
}

/// A page of [`LibraryArtist`]s and the total matching the filter.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LibraryArtistPage {
    pub total: i64,
    pub artists: Vec<LibraryArtist>,
}

/// Which of the queried ids beets holds, by the column that matched.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct OwnedIds {
    /// Matched `mb_releasegroupid`.
    pub release_groups: HashSet<String>,
    /// Matched `mb_albumid` (a *release* id).
    pub releases: HashSet<String>,
}

impl BeetsLibrary {
    /// Artists in the library, sorted by sort name then name.
    ///
    /// Albums are grouped by `mb_albumartistid`, which beets fills with the
    /// first credited artist, so a collaboration counts towards its lead.
    /// `query` matches any albumartist variant in the group, not just its
    /// display name (ASCII case only:
    /// SQLite's LIKE does not fold other scripts, and CJK has no case).
    ///
    /// The display name is SQLite's bare-column-with-`max()` pick: the row
    /// with the highest score, where a solo album (`mb_albumartistids` holds
    /// only the lead) outweighs any number of collaborations.
    ///
    /// Measured against the live library (20,807 albums, 5,092 artists):
    /// 25 ms CPU unfiltered, 14 ms filtered. There is no index to use; the
    /// cost is one scan of `albums`.
    pub async fn library_artists(
        &self,
        query: Option<&str>,
        limit: i64,
        offset: i64,
    ) -> Result<LibraryArtistPage, Error> {
        let pattern = query
            .map(str::trim)
            .filter(|q| !q.is_empty())
            .map(|q| format!("%{}%", escape_like(q)));
        let rows = retry_busy(|| async {
            sqlx::query(LIBRARY_ARTISTS_SQL)
                .bind(pattern.as_deref())
                .bind(limit)
                .bind(offset)
                .fetch_all(&self.pool)
                .await
        })
        .await?;

        let total = match rows.first() {
            Some(r) => r.get("total"),
            // An offset past the end returns no rows, and so no window total.
            None if offset > 0 => self.library_artist_total(pattern.as_deref()).await?,
            None => 0,
        };
        let artists = rows
            .into_iter()
            .map(|r| LibraryArtist {
                mbid: r.get("mbid"),
                name: r.get("name"),
                sort_name: r.get("sort_name"),
                album_count: r.get("album_count"),
            })
            .collect();
        Ok(LibraryArtistPage { total, artists })
    }

    async fn library_artist_total(&self, pattern: Option<&str>) -> Result<i64, Error> {
        let row = retry_busy(|| async {
            sqlx::query(LIBRARY_ARTISTS_SQL)
                .bind(pattern)
                .bind(1_i64)
                .bind(0_i64)
                .fetch_optional(&self.pool)
                .await
        })
        .await?;
        Ok(row.map(|r| r.get("total")).unwrap_or(0))
    }

    /// Albums per artist MBID (`mb_albumartistid`), for search results.
    /// Artists the library does not hold are absent from the map.
    ///
    /// Measured: 9 ms for 25 ids against the live library (one scan of `albums`).
    pub async fn album_counts_by_artist(
        &self,
        artist_mbids: &[String],
    ) -> Result<HashMap<String, i64>, Error> {
        if artist_mbids.is_empty() {
            return Ok(HashMap::new());
        }
        let ids = serde_json::to_string(artist_mbids).expect("strings serialise");
        let rows = retry_busy(|| async {
            sqlx::query(
                "SELECT mb_albumartistid, count(*) FROM albums \
                 WHERE mb_albumartistid IN (SELECT value FROM json_each(?1)) \
                 GROUP BY mb_albumartistid",
            )
            .bind(&ids)
            .fetch_all(&self.pool)
            .await
        })
        .await?;
        Ok(rows
            .into_iter()
            .map(|r| (r.get::<String, _>(0), r.get::<i64, _>(1)))
            .collect())
    }

    /// Which of these release groups and releases the library holds, in one
    /// query.
    ///
    /// The batched form of [`BeetsLibrary::owns_release_group`]: the
    /// release-group match plus the release-level fallback, for a page that
    /// already has every group's release ids (the artist page gets them from
    /// the same MB query as the groups).
    ///
    /// Measured: 10 ms for Philip Glass (330 groups, 534 releases; 150 owned).
    pub async fn owned_ids(
        &self,
        rg_mbids: &[String],
        release_mbids: &[String],
    ) -> Result<OwnedIds, Error> {
        if rg_mbids.is_empty() && release_mbids.is_empty() {
            return Ok(OwnedIds::default());
        }
        let rgs = serde_json::to_string(rg_mbids).expect("strings serialise");
        let rels = serde_json::to_string(release_mbids).expect("strings serialise");
        let rows = retry_busy(|| async {
            sqlx::query(
                "SELECT mb_releasegroupid, mb_albumid FROM albums \
                 WHERE mb_releasegroupid IN (SELECT value FROM json_each(?1)) \
                    OR mb_albumid IN (SELECT value FROM json_each(?2))",
            )
            .bind(&rgs)
            .bind(&rels)
            .fetch_all(&self.pool)
            .await
        })
        .await?;

        let wanted_rgs: HashSet<&str> = rg_mbids.iter().map(String::as_str).collect();
        let wanted_rels: HashSet<&str> = release_mbids.iter().map(String::as_str).collect();
        let mut out = OwnedIds::default();
        for r in rows {
            let rg: Option<String> = r.get(0);
            let rel: Option<String> = r.get(1);
            // A row can match on either column; record only the side that did.
            if let Some(rg) = rg.filter(|v| wanted_rgs.contains(v.as_str())) {
                out.release_groups.insert(rg);
            }
            if let Some(rel) = rel.filter(|v| wanted_rels.contains(v.as_str())) {
                out.releases.insert(rel);
            }
        }
        Ok(out)
    }
}

/// Escape LIKE wildcards; the SQL declares `ESCAPE '\'`.
fn escape_like(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for c in s.chars() {
        if matches!(c, '\\' | '%' | '_') {
            out.push('\\');
        }
        out.push(c);
    }
    out
}

// ?1 LIKE pattern or NULL, ?2 limit, ?3 offset.
//
// Variants are (artist id, name, sort name) triples; the outer GROUP BY folds
// them into one row per artist. Albums without an artist id group by name,
// prefixed so a name can never collide with an MBID. A ranked window
// (row_number over the variants) gave the same answer at ~40 ms CPU, against
// ~25 ms for the bare-column form.
const LIBRARY_ARTISTS_SQL: &str = r#"
WITH variants AS (
    SELECT nullif(mb_albumartistid, '') AS mbid,
           coalesce(albumartist, '') AS name,
           nullif(albumartist_sort, '') AS sort_name,
           count(*) AS n,
           count(*) + 1000000 * (coalesce(mb_albumartistids, '') IN ('', mb_albumartistid)) AS score
    FROM albums
    GROUP BY 1, 2, 3
), artists AS (
    SELECT mbid, name, sort_name, max(score) AS score, sum(n) AS album_count,
           sum(name LIKE ?1 ESCAPE '\') AS matching_variants
    FROM variants
    GROUP BY coalesce(mbid, '~' || name)
)
SELECT mbid, name, sort_name, album_count, count(*) OVER () AS total
FROM artists
WHERE ?1 IS NULL OR matching_variants > 0
ORDER BY coalesce(sort_name, name) COLLATE NOCASE, name COLLATE NOCASE, mbid
LIMIT ?2 OFFSET ?3
"#;

#[cfg(test)]
mod tests {
    use super::*;

    /// A tiny in-memory library with just the columns these queries touch.
    async fn lib() -> BeetsLibrary {
        let pool = sqlx::sqlite::SqlitePoolOptions::new()
            .max_connections(1)
            .connect(":memory:")
            .await
            .unwrap();
        sqlx::query(
            "CREATE TABLE albums (id INTEGER PRIMARY KEY, albumartist TEXT,
                albumartist_sort TEXT, mb_albumartistid TEXT, mb_albumartistids TEXT,
                mb_releasegroupid TEXT, mb_albumid TEXT)",
        )
        .execute(&pool)
        .await
        .unwrap();
        let rows: &[(&str, &str, &str, &str, &str, &str)] = &[
            ("Philip Glass", "Glass, Philip", "pg", "pg", "rg1", "r1"),
            ("Philip Glass", "Glass, Philip", "pg", "pg", "rg2", "r2"),
            (
                "Philip Glass; Alter Ego",
                "Glass, Philip; Alter Ego",
                "pg",
                "pg\\␀ae",
                "rg3",
                "r3",
            ),
            ("Philip Glass; Alter Ego", "x", "pg", "pg\\␀ae", "rg4", "r4"),
            ("Philip Glass; Alter Ego", "x", "pg", "pg\\␀ae", "rg5", "r5"),
            ("Light%", "", "", "", "", ""),
            ("Aphex Twin", "Aphex Twin", "at", "", "", "r9"),
        ];
        for r in rows {
            sqlx::query(
                "INSERT INTO albums (albumartist, albumartist_sort, mb_albumartistid,
                    mb_albumartistids, mb_releasegroupid, mb_albumid)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
            )
            .bind(r.0)
            .bind(r.1)
            .bind(r.2)
            .bind(r.3)
            .bind(r.4)
            .bind(r.5)
            .execute(&pool)
            .await
            .unwrap();
        }
        BeetsLibrary { pool }
    }

    #[tokio::test]
    async fn library_artists_groups_by_mbid_and_prefers_the_solo_name() {
        let page = lib().await.library_artists(None, 10, 0).await.unwrap();
        assert_eq!(page.total, 3);
        assert_eq!(
            page.artists,
            vec![
                LibraryArtist {
                    mbid: Some("at".into()),
                    name: "Aphex Twin".into(),
                    sort_name: Some("Aphex Twin".into()),
                    album_count: 1,
                },
                LibraryArtist {
                    mbid: Some("pg".into()),
                    name: "Philip Glass".into(),
                    sort_name: Some("Glass, Philip".into()),
                    album_count: 5,
                },
                LibraryArtist {
                    mbid: None,
                    name: "Light%".into(),
                    sort_name: None,
                    album_count: 1,
                },
            ]
        );
    }

    #[tokio::test]
    async fn library_artists_filters_and_pages() {
        let l = lib().await;
        let page = l.library_artists(Some("GLASS"), 10, 0).await.unwrap();
        assert_eq!(page.total, 1);
        assert_eq!(page.artists[0].name, "Philip Glass");

        // `%` and `_` match literally after escaping.
        let page = l.library_artists(Some("t%"), 10, 0).await.unwrap();
        assert_eq!(page.artists[0].name, "Light%");
        assert_eq!(l.library_artists(Some("_"), 10, 0).await.unwrap().total, 0);

        let page = l.library_artists(None, 1, 1).await.unwrap();
        assert_eq!(page.total, 3);
        assert_eq!(page.artists[0].name, "Philip Glass");

        // Past the end: no rows, but the total still reported.
        let page = l.library_artists(None, 10, 50).await.unwrap();
        assert_eq!(page.total, 3);
        assert!(page.artists.is_empty());
    }

    #[tokio::test]
    async fn filter_matches_collaborations_without_changing_the_display_name_or_count() {
        let page = lib()
            .await
            .library_artists(Some("Alter Ego"), 10, 0)
            .await
            .unwrap();
        assert_eq!(
            page.artists,
            vec![LibraryArtist {
                mbid: Some("pg".into()),
                name: "Philip Glass".into(),
                sort_name: Some("Glass, Philip".into()),
                album_count: 5,
            }]
        );
    }

    #[tokio::test]
    async fn album_counts_cover_only_held_artists() {
        let counts = lib()
            .await
            .album_counts_by_artist(&["pg".into(), "at".into(), "nobody".into()])
            .await
            .unwrap();
        assert_eq!(counts.get("pg"), Some(&5));
        assert_eq!(counts.get("at"), Some(&1));
        assert_eq!(counts.get("nobody"), None);
    }

    #[tokio::test]
    async fn owned_ids_reports_the_column_that_matched() {
        let owned = lib()
            .await
            .owned_ids(&["rg1".into(), "rg9".into()], &["r9".into(), "r1".into()])
            .await
            .unwrap();
        assert_eq!(owned.release_groups, HashSet::from(["rg1".to_string()]));
        assert_eq!(
            owned.releases,
            HashSet::from(["r9".to_string(), "r1".to_string()])
        );
    }
}
