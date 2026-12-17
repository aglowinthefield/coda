//! Which beets albums hold a release group, with enough detail for the album
//! page to say what is on disk. Read-only, asked at request time.

use std::collections::{HashMap, HashSet};

use sqlx::Row;

use crate::{BeetsLibrary, Error, norm_key, retry_busy};

/// One beets album matching a release group.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BeetsAlbum {
    /// beets' `albums.id`.
    pub id: i64,
    /// The MB release beets tagged it as.
    pub mb_albumid: Option<String>,
    pub mb_releasegroupid: Option<String>,
    pub albumartist: String,
    pub album: String,
    /// Directory of the album's first track, as beets stores it (relative to
    /// beets' `directory` when beets writes relative paths). None when the
    /// album has no items.
    pub path: Option<String>,
    pub track_count: i64,
    /// Distinct item formats, alphabetical, e.g. ["FLAC"].
    pub formats: Vec<String>,
    /// Item bitrate range in bits per second.
    pub min_bitrate: Option<i64>,
    pub max_bitrate: Option<i64>,
    pub max_samplerate: Option<i64>,
    pub max_bitdepth: Option<i64>,
}

impl BeetsLibrary {
    /// Every beets album whose release-group id is `rg_mbid` or whose release
    /// id is one of `release_mbids`, with its items summarised.
    ///
    /// Two matching rules because beets stores the MB *release* id in
    /// `mb_albumid`, and ~0.5% of albums lack the release-group id; see
    /// [`BeetsLibrary::owns_release_group`]. One query: albums is scanned
    /// (20,807 rows, no index on either MBID column, and coda may not add one)
    /// and items are joined through beets' own `idx_item_album_id`.
    ///
    /// EXPLAIN QUERY PLAN: `SCAN a`, `SEARCH i USING INDEX idx_item_album_id`.
    /// 7.5 ms against the live library (20,807 albums, 176,673 items) for
    /// Music Has the Right to Children with one release id.
    pub async fn albums_for_release_group(
        &self,
        rg_mbid: &str,
        release_mbids: &[String],
    ) -> Result<Vec<BeetsAlbum>, Error> {
        // ?1 is the group; ?2.. the releases. Values are always bound.
        let placeholders = (2..release_mbids.len() + 2)
            .map(|i| format!("?{i}"))
            .collect::<Vec<_>>()
            .join(",");
        let release_clause = if release_mbids.is_empty() {
            String::new()
        } else {
            format!(" OR a.mb_albumid IN ({placeholders})")
        };
        let sql = format!("WHERE a.mb_releasegroupid = ?1{release_clause}");
        let mut binds = vec![rg_mbid.to_string()];
        binds.extend(release_mbids.iter().cloned());
        self.albums_where(&sql, &binds).await
    }

    /// The beets albums whose album artist and title match one of `names`
    /// (artist, title) after [`norm_key`], by the folded name pair.
    ///
    /// beets' duplicate check (`duplicate_keys: albumartist album`) compares
    /// names, not ids, so an untagged copy blocks the import of a tagged one
    /// and coda's id-based ownership check never sees it. This answers "what
    /// did beets collide with?".
    ///
    /// One query: SQL narrows to the titles, ignoring ASCII case, and the
    /// fold is applied here, since norm_key has no SQL equivalent. beets
    /// itself compares exactly, so a title that differs by more than ASCII
    /// case is not a collision either. 9 ms warm for 261 titles against
    /// 22,542 albums (a scan: beets has no index on `album`); folding every
    /// album's names here instead took 47 ms.
    pub async fn albums_named(
        &self,
        names: &[(String, String)],
    ) -> Result<HashMap<(String, String), Vec<BeetsAlbum>>, Error> {
        let wanted: HashSet<(String, String)> = names
            .iter()
            .map(|(a, t)| (norm_key(a), norm_key(t)))
            .collect();
        let titles: Vec<String> = names
            .iter()
            .map(|(_, t)| t.clone())
            .collect::<HashSet<_>>()
            .into_iter()
            .collect();
        if titles.is_empty() {
            return Ok(HashMap::new());
        }
        let placeholders = (1..=titles.len())
            .map(|i| format!("?{i}"))
            .collect::<Vec<_>>()
            .join(",");
        let found = self
            .albums_where(
                &format!("WHERE a.album COLLATE NOCASE IN ({placeholders})"),
                &titles,
            )
            .await?;
        let mut out: HashMap<(String, String), Vec<BeetsAlbum>> = HashMap::new();
        for album in found {
            let key = (norm_key(&album.albumartist), norm_key(&album.album));
            if wanted.contains(&key) {
                out.entry(key).or_default().push(album);
            }
        }
        Ok(out)
    }

    /// Albums matching `filter` (a WHERE clause over `albums a` using `?N`
    /// placeholders only), with their items summarised.
    async fn albums_where(&self, filter: &str, binds: &[String]) -> Result<Vec<BeetsAlbum>, Error> {
        let sql = format!(
            "SELECT a.id, a.mb_albumid, a.mb_releasegroupid,
                    coalesce(a.albumartist, '') AS albumartist, coalesce(a.album, '') AS album,
                    min(i.path) AS first_path, count(i.id) AS track_count,
                    group_concat(DISTINCT i.format) AS formats,
                    min(i.bitrate), max(i.bitrate), max(i.samplerate), max(i.bitdepth)
             FROM albums a
             LEFT JOIN items i ON i.album_id = a.id
             {filter}
             GROUP BY a.id
             ORDER BY a.id"
        );

        let rows = retry_busy(|| async {
            // Audited for injection as sqlx 0.9 requires: the generated
            // portion is only `?N` placeholders, sized from slice lengths.
            // Every value is bound below.
            let mut q = sqlx::query(sqlx::AssertSqlSafe(sql.clone()));
            for b in binds {
                q = q.bind(b);
            }
            q.fetch_all(&self.pool).await
        })
        .await?;
        Ok(rows
            .into_iter()
            .map(|r| {
                // beets stores paths as BLOBs of OS bytes; non-UTF-8 bytes
                // become U+FFFD, which is fine for display.
                let first: Option<Vec<u8>> = r.get("first_path");
                let path = first.map(|p| parent_dir(&String::from_utf8_lossy(&p)));
                let mut formats: Vec<String> = r
                    .get::<Option<String>, _>("formats")
                    .map(|f| f.split(',').map(str::to_string).collect())
                    .unwrap_or_default();
                formats.sort();
                BeetsAlbum {
                    id: r.get("id"),
                    mb_albumid: r.get("mb_albumid"),
                    mb_releasegroupid: r.get("mb_releasegroupid"),
                    albumartist: r.get("albumartist"),
                    album: r.get("album"),
                    path,
                    track_count: r.get("track_count"),
                    formats,
                    min_bitrate: r.get(8),
                    max_bitrate: r.get(9),
                    max_samplerate: r.get(10),
                    max_bitdepth: r.get(11),
                }
            })
            .collect())
    }
}

/// Everything before the last `/`. beets runs on Linux here, so `/` is the
/// separator; a bare filename has no directory and maps to "".
fn parent_dir(path: &str) -> String {
    path.rsplit_once('/')
        .map(|(dir, _)| dir.to_string())
        .unwrap_or_default()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parent_dir_strips_the_filename() {
        assert_eq!(
            parent_dir(
                "Boards of Canada/[1998] Music Has the Right to Children/01 Wildlife Analysis.flac"
            ),
            "Boards of Canada/[1998] Music Has the Right to Children"
        );
        assert_eq!(parent_dir("/media/sakura/A/B/01.flac"), "/media/sakura/A/B");
        assert_eq!(parent_dir("01.flac"), "");
    }

    /// Against an in-memory library shaped like beets', so the SQL and the
    /// release-id fallback are exercised without the real file.
    #[tokio::test]
    async fn matches_by_group_or_release_and_summarises_items() {
        // One connection: every `:memory:` connection is its own database.
        let pool = sqlx::sqlite::SqlitePoolOptions::new()
            .max_connections(1)
            .connect(":memory:")
            .await
            .unwrap();
        let lib = BeetsLibrary { pool };
        for stmt in [
            "CREATE TABLE albums (id INTEGER PRIMARY KEY, mb_albumid TEXT, \
             mb_releasegroupid TEXT, albumartist TEXT, album TEXT)",
            "CREATE TABLE items (id INTEGER PRIMARY KEY, album_id INTEGER, path BLOB, \
             format TEXT, bitrate INTEGER, samplerate INTEGER, bitdepth INTEGER)",
            "INSERT INTO albums VALUES (1, 'rel-a', 'rg', 'BoC', 'MHTRTC'), \
             (2, 'rel-b', '', 'BoC', 'MHTRTC (US)'), (3, 'rel-z', 'other', 'X', 'Y')",
            "INSERT INTO items VALUES \
             (1, 1, CAST('BoC/MHTRTC/01.flac' AS BLOB), 'FLAC', 900000, 44100, 16), \
             (2, 1, CAST('BoC/MHTRTC/02.flac' AS BLOB), 'FLAC', 400000, 48000, 24), \
             (3, 2, CAST('BoC/US/01.mp3' AS BLOB), 'MP3', 320000, 44100, 0), \
             (4, 3, CAST('X/Y/01.flac' AS BLOB), 'FLAC', 1, 1, 1)",
        ] {
            sqlx::query(stmt).execute(&lib.pool).await.unwrap();
        }

        sqlx::query("INSERT INTO albums VALUES (4, 'rel-null', 'rg-null', NULL, NULL)")
            .execute(&lib.pool)
            .await
            .unwrap();
        let nulls = lib.albums_for_release_group("rg-null", &[]).await.unwrap();
        assert_eq!(nulls[0].albumartist, "");
        assert_eq!(nulls[0].album, "");

        let got = lib
            .albums_for_release_group("rg", &["rel-b".into()])
            .await
            .unwrap();
        assert_eq!(
            got,
            [
                BeetsAlbum {
                    id: 1,
                    mb_albumid: Some("rel-a".into()),
                    mb_releasegroupid: Some("rg".into()),
                    albumartist: "BoC".into(),
                    album: "MHTRTC".into(),
                    path: Some("BoC/MHTRTC".into()),
                    track_count: 2,
                    formats: vec!["FLAC".into()],
                    min_bitrate: Some(400000),
                    max_bitrate: Some(900000),
                    max_samplerate: Some(48000),
                    max_bitdepth: Some(24),
                },
                BeetsAlbum {
                    id: 2,
                    mb_albumid: Some("rel-b".into()),
                    mb_releasegroupid: Some("".into()),
                    albumartist: "BoC".into(),
                    album: "MHTRTC (US)".into(),
                    path: Some("BoC/US".into()),
                    track_count: 1,
                    formats: vec!["MP3".into()],
                    min_bitrate: Some(320000),
                    max_bitrate: Some(320000),
                    max_samplerate: Some(44100),
                    max_bitdepth: Some(0),
                },
            ]
        );

        // No release ids: group match only.
        let got = lib.albums_for_release_group("rg", &[]).await.unwrap();
        assert_eq!(got.iter().map(|a| a.id).collect::<Vec<_>>(), [1]);

        // By name: folded the way norm_key folds, keyed by the folded pair.
        // Album 2's title differs, so only album 1 collides; album 4 has no
        // names and matches nothing.
        let got = lib
            .albums_named(&[
                ("boc".into(), "mhtrtc".into()),
                ("Nobody".into(), "Nothing".into()),
            ])
            .await
            .unwrap();
        let ids: Vec<_> = got[&("boc".into(), "mhtrtc".into())]
            .iter()
            .map(|a| (a.id, a.path.clone()))
            .collect();
        assert_eq!(ids, [(1, Some("BoC/MHTRTC".into()))]);
        assert_eq!(got.len(), 1);
        assert!(lib.albums_named(&[]).await.unwrap().is_empty());
    }
}
