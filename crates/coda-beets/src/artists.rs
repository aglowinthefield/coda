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
    /// Newest original release date among the albums held, as `YYYY`,
    /// `YYYY-MM` or `YYYY-MM-DD` to the precision beets has it. Original
    /// date first, so a 2024 reissue of a 1994 record counts as 1994.
    pub latest_release: Option<String>,
    /// When beets last imported one of this artist's albums (`added`), as
    /// RFC 3339 UTC.
    pub last_added: Option<String>,
    /// The first-listed genre that most of this artist's albums carry.
    pub top_genre: Option<String>,
}

/// The column a library page is ordered by.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum LibrarySortKey {
    /// Sort name, then name.
    #[default]
    Name,
    AlbumCount,
    LatestRelease,
    LastAdded,
}

/// A library ordering. Artists without a value for the key sort last in
/// either direction, then by name.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct LibrarySort {
    pub key: LibrarySortKey,
    pub descending: bool,
}

impl LibrarySort {
    /// The ORDER BY clause. Built from a closed set of fragments, never from
    /// input, so formatting it into the SQL cannot inject anything.
    fn order_by(self) -> String {
        let dir = if self.descending { "DESC" } else { "ASC" };
        let name = "coalesce(sort_name, name) COLLATE NOCASE, name COLLATE NOCASE, mbid";
        match self.key {
            LibrarySortKey::Name => format!(
                "coalesce(sort_name, name) COLLATE NOCASE {dir}, name COLLATE NOCASE {dir}, mbid"
            ),
            LibrarySortKey::AlbumCount => format!("album_count {dir}, {name}"),
            LibrarySortKey::LatestRelease => {
                format!("released IS NULL, released {dir}, {name}")
            }
            LibrarySortKey::LastAdded => format!("added IS NULL, added {dir}, {name}"),
        }
    }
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
        sort: LibrarySort,
        limit: i64,
        offset: i64,
    ) -> Result<LibraryArtistPage, Error> {
        let pattern = query
            .map(str::trim)
            .filter(|q| !q.is_empty())
            .map(|q| format!("%{}%", escape_like(q)));
        let sql = format!(
            "{LIBRARY_ARTISTS_SQL} ORDER BY {} LIMIT ?2 OFFSET ?3",
            sort.order_by()
        );
        let rows = retry_busy(|| async {
            sqlx::query(sqlx::AssertSqlSafe(sql.as_str()))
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
                latest_release: r.get::<Option<i64>, _>("released").map(partial_date),
                last_added: r.get("added_at"),
                top_genre: r.get("genre"),
            })
            .collect();
        Ok(LibraryArtistPage { total, artists })
    }

    async fn library_artist_total(&self, pattern: Option<&str>) -> Result<i64, Error> {
        let sql = format!("{LIBRARY_ARTISTS_SQL} LIMIT ?2 OFFSET ?3");
        let row = retry_busy(|| async {
            sqlx::query(sqlx::AssertSqlSafe(sql.as_str()))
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

/// `YYYYMMDD` with zeroes for unknown month or day, as the SQL packs it, to
/// `YYYY`, `YYYY-MM` or `YYYY-MM-DD`.
pub fn partial_date(key: i64) -> String {
    let (y, m, d) = (key / 10_000, key / 100 % 100, key % 100);
    match (m, d) {
        (0, _) => format!("{y:04}"),
        (_, 0) => format!("{y:04}-{m:02}"),
        _ => format!("{y:04}-{m:02}-{d:02}"),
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

// ?1 LIKE pattern or NULL; the caller appends ORDER BY and `LIMIT ?2 OFFSET ?3`.
//
// Variants are (artist id, name, sort name) triples; the outer GROUP BY folds
// them into one row per artist. Albums without an artist id group by name,
// prefixed so a name can never collide with an MBID. A ranked window
// (row_number over the variants) gave the same answer at ~40 ms CPU, against
// ~25 ms for the bare-column form.
//
// Each max() pick lives in its own CTE: with two max() aggregates in one
// SELECT, SQLite leaves undefined which one picks the bare columns, and the
// display name would stop being the solo album's.
//
// `released` packs the date as YYYYMMDD so max() orders it, preferring the
// original date over the edition's; beets stores 0 for an unknown part.
// `genres` is beets' multi-value field, joined with `\␀`; the legacy `genre`
// is the fallback for albums tagged before beets 2. The top genre is again a
// bare-column-with-max() pick. Measured against the live library (20,812
// albums, 5,094 artists): ~75 ms wall, of which the genre pass is ~30 ms.
const LIBRARY_ARTISTS_SQL: &str = r#"
WITH dated AS (
    SELECT *,
           coalesce(nullif(mb_albumartistid, ''), '~' || coalesce(albumartist, '')) AS k,
           nullif(CASE WHEN original_year > 0
                       THEN original_year * 10000 + max(original_month, 0) * 100 + max(original_day, 0)
                       ELSE max(year, 0) * 10000 + max(month, 0) * 100 + max(day, 0) END, 0) AS released,
           coalesce(nullif(CASE WHEN instr(genres, '\␀') > 0
                                THEN substr(genres, 1, instr(genres, '\␀') - 1)
                                ELSE genres END, ''),
                    nullif(genre, '')) AS first_genre
    FROM albums
), variants AS (
    SELECT k, nullif(mb_albumartistid, '') AS mbid,
           coalesce(albumartist, '') AS name,
           nullif(albumartist_sort, '') AS sort_name,
           count(*) AS n,
           count(*) + 1000000 * (coalesce(mb_albumartistids, '') IN ('', mb_albumartistid)) AS score
    FROM dated
    GROUP BY 2, 3, 4
), artists AS (
    SELECT k, mbid, name, sort_name, max(score) AS score, sum(n) AS album_count,
           sum(name LIKE ?1 ESCAPE '\') AS matching_variants
    FROM variants
    GROUP BY k
), dates AS (
    SELECT k, max(released) AS released, max(added) AS added FROM dated GROUP BY k
), genres AS (
    SELECT k, genre, max(n) FROM (
        SELECT k, first_genre AS genre, count(*) AS n
        FROM dated
        WHERE first_genre IS NOT NULL
        GROUP BY 1, 2
    )
    GROUP BY k
)
SELECT mbid, name, sort_name, album_count, released, added, genres.genre,
       strftime('%Y-%m-%dT%H:%M:%SZ', added, 'unixepoch') AS added_at,
       count(*) OVER () AS total
FROM artists
JOIN dates USING (k)
LEFT JOIN genres USING (k)
WHERE ?1 IS NULL OR matching_variants > 0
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
                mb_releasegroupid TEXT, mb_albumid TEXT, added REAL,
                year INTEGER DEFAULT 0, month INTEGER DEFAULT 0, day INTEGER DEFAULT 0,
                original_year INTEGER DEFAULT 0, original_month INTEGER DEFAULT 0,
                original_day INTEGER DEFAULT 0, genre TEXT DEFAULT '', genres TEXT DEFAULT '')",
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
        // Dates and genres, set apart so the rows above stay readable.
        // Philip Glass: a 2019 reissue of a 1983 record must count as 1983,
        // so his newest is rg2 (2001-05). Aphex Twin has only a year.
        for sql in [
            "UPDATE albums SET year = 2019, month = 3, day = 1, original_year = 1983,
                original_month = 9, original_day = 2, added = 1700000000,
                genres = 'minimalism\\␀classical' WHERE mb_albumid = 'r1'",
            "UPDATE albums SET year = 2001, month = 5, added = 1600000000,
                genres = 'minimalism' WHERE mb_albumid = 'r2'",
            "UPDATE albums SET original_year = 1990, genre = 'opera' WHERE mb_albumid = 'r3'",
            "UPDATE albums SET year = 2014, added = 1750000000 WHERE mb_albumid = 'r9'",
        ] {
            sqlx::query(sql).execute(&pool).await.unwrap();
        }
        BeetsLibrary { pool }
    }

    fn sorted(key: LibrarySortKey, descending: bool) -> LibrarySort {
        LibrarySort { key, descending }
    }

    async fn names(sort: LibrarySort) -> Vec<String> {
        let page = lib()
            .await
            .library_artists(None, sort, 10, 0)
            .await
            .unwrap();
        page.artists.into_iter().map(|a| a.name).collect()
    }

    #[tokio::test]
    async fn sorts_by_each_key_with_missing_values_last_both_ways() {
        use LibrarySortKey::*;
        let s = |v: &[&str]| v.iter().map(|n| n.to_string()).collect::<Vec<_>>();
        assert_eq!(
            names(sorted(LatestRelease, true)).await,
            s(&["Aphex Twin", "Philip Glass", "Light%"])
        );
        assert_eq!(
            names(sorted(LatestRelease, false)).await,
            s(&["Philip Glass", "Aphex Twin", "Light%"])
        );
        assert_eq!(
            names(sorted(LastAdded, true)).await,
            s(&["Aphex Twin", "Philip Glass", "Light%"])
        );
        assert_eq!(
            names(sorted(AlbumCount, true)).await,
            s(&["Philip Glass", "Aphex Twin", "Light%"])
        );
        assert_eq!(
            names(sorted(Name, true)).await,
            s(&["Light%", "Philip Glass", "Aphex Twin"])
        );
    }

    #[test]
    fn partial_dates_keep_their_precision() {
        assert_eq!(partial_date(19_830_902), "1983-09-02");
        assert_eq!(partial_date(20_010_500), "2001-05");
        assert_eq!(partial_date(20_140_000), "2014");
    }

    #[tokio::test]
    async fn library_artists_groups_by_mbid_and_prefers_the_solo_name() {
        let page = lib()
            .await
            .library_artists(None, LibrarySort::default(), 10, 0)
            .await
            .unwrap();
        assert_eq!(page.total, 3);
        assert_eq!(
            page.artists,
            vec![
                LibraryArtist {
                    mbid: Some("at".into()),
                    name: "Aphex Twin".into(),
                    sort_name: Some("Aphex Twin".into()),
                    album_count: 1,
                    latest_release: Some("2014".into()),
                    last_added: Some("2025-06-15T15:06:40Z".into()),
                    top_genre: None,
                },
                LibraryArtist {
                    mbid: Some("pg".into()),
                    name: "Philip Glass".into(),
                    sort_name: Some("Glass, Philip".into()),
                    album_count: 5,
                    latest_release: Some("2001-05".into()),
                    last_added: Some("2023-11-14T22:13:20Z".into()),
                    top_genre: Some("minimalism".into()),
                },
                LibraryArtist {
                    mbid: None,
                    name: "Light%".into(),
                    sort_name: None,
                    album_count: 1,
                    latest_release: None,
                    last_added: None,
                    top_genre: None,
                },
            ]
        );
    }

    #[tokio::test]
    async fn library_artists_filters_and_pages() {
        let l = lib().await;
        let page = l
            .library_artists(Some("GLASS"), LibrarySort::default(), 10, 0)
            .await
            .unwrap();
        assert_eq!(page.total, 1);
        assert_eq!(page.artists[0].name, "Philip Glass");

        // `%` and `_` match literally after escaping.
        let page = l
            .library_artists(Some("t%"), LibrarySort::default(), 10, 0)
            .await
            .unwrap();
        assert_eq!(page.artists[0].name, "Light%");
        assert_eq!(
            l.library_artists(Some("_"), LibrarySort::default(), 10, 0)
                .await
                .unwrap()
                .total,
            0
        );

        let page = l
            .library_artists(None, LibrarySort::default(), 1, 1)
            .await
            .unwrap();
        assert_eq!(page.total, 3);
        assert_eq!(page.artists[0].name, "Philip Glass");

        // Past the end: no rows, but the total still reported.
        let page = l
            .library_artists(None, LibrarySort::default(), 10, 50)
            .await
            .unwrap();
        assert_eq!(page.total, 3);
        assert!(page.artists.is_empty());
    }

    #[tokio::test]
    async fn filter_matches_collaborations_without_changing_the_display_name_or_count() {
        let page = lib()
            .await
            .library_artists(Some("Alter Ego"), LibrarySort::default(), 10, 0)
            .await
            .unwrap();
        assert_eq!(
            page.artists,
            vec![LibraryArtist {
                mbid: Some("pg".into()),
                name: "Philip Glass".into(),
                sort_name: Some("Glass, Philip".into()),
                album_count: 5,
                latest_release: Some("2001-05".into()),
                last_added: Some("2023-11-14T22:13:20Z".into()),
                top_genre: Some("minimalism".into()),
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
