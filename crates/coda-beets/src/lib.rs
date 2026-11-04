//! Read-only access to the beets library.
//!
//! beets is the sole authority on what is owned. coda never writes here, and
//! never caches the answer: a cache is a stale window, and a stale window is
//! the bug that produced 243 GiB of duplicate downloads under the previous
//! Lidarr/soularr setup. The query is ~6ms against 20,516 albums, so it is
//! cheap enough to ask at every decision point.
//!
//! Concurrency: beets defaults to `journal_mode=delete`, where betanin's 12
//! parallel import jobs and this reader block each other. We open read-only
//! with a busy timeout and retry a couple of times. WAL mode removes that
//! blocking, but switching to it writes to the user's database, so coda never
//! does it: the user runs `scripts/beets-wal.sh` (ADR 0005). This module only
//! reads the mode, to say so at start-up.

use std::path::Path;

mod album;

pub use album::BeetsAlbum;

use sqlx::sqlite::{SqliteConnectOptions, SqlitePoolOptions};
use sqlx::{Row, SqlitePool};
use unicode_normalization::UnicodeNormalization;
use unicode_normalization::char::is_combining_mark;

mod artists;

pub use artists::{
    LibraryArtist, LibraryArtistPage, LibrarySort, LibrarySortKey, OwnedIds, partial_date,
};

const BUSY_TIMEOUT_MS: u32 = 3_000;
const BUSY_RETRIES: usize = 2;

/// How ownership was established. Surfaced so the UI can always explain itself
/// rather than showing a bare boolean.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum OwnedBy {
    /// beets `mb_releasegroupid` matched. The strongest signal.
    ReleaseGroup,
    /// beets `mb_albumid` matched one of the release group's releases. beets
    /// stores the MB *release* id here, not the release-group id.
    Release(String),
    /// Normalised artist+title matched. Only consulted for the ~0.5% of albums
    /// carrying no MBID at all.
    Name { albumartist: String, album: String },
}

#[derive(Debug, thiserror::Error)]
pub enum Error {
    #[error("beets library not found at {0}")]
    NotFound(String),
    #[error(transparent)]
    Sqlx(#[from] sqlx::Error),
}

/// Clone is cheap: `SqlitePool` is internally reference-counted.
#[derive(Clone)]
pub struct BeetsLibrary {
    pool: SqlitePool,
}

impl BeetsLibrary {
    /// Test-only: returns a BeetsLibrary backed by an empty in-memory SQLite.
    ///
    /// Handlers that actually query it will fail on missing tables, which is the
    /// right failure mode: this exists so auth-layer tests can build the real
    /// router without a real beets file. Do not use in production code.
    pub async fn for_testing() -> Self {
        let pool = sqlx::sqlite::SqlitePool::connect(":memory:")
            .await
            .expect("in-memory SQLite must open");
        Self { pool }
    }

    /// Open `library.db` read-only. Fails if the file is missing rather than
    /// creating one -- an empty library would silently report "own nothing",
    /// which would flood the wanted list.
    pub async fn open(path: impl AsRef<Path>) -> Result<Self, Error> {
        let path = path.as_ref();
        if !path.exists() {
            return Err(Error::NotFound(path.display().to_string()));
        }
        let opts = SqliteConnectOptions::new()
            .filename(path)
            .read_only(true)
            .busy_timeout(std::time::Duration::from_millis(BUSY_TIMEOUT_MS as u64));

        // A small pool: this is a read-only sidecar, and betanin is the writer.
        let pool = SqlitePoolOptions::new()
            .max_connections(4)
            .connect_with(opts)
            .await?;
        Ok(Self { pool })
    }

    /// Does the library already contain this release group?
    ///
    /// `release_mbids` are the MB *release* ids belonging to the group, which
    /// the caller reads from the MusicBrainz replica. Pass an empty slice to
    /// skip the release-level check.
    ///
    /// Call this at decision time -- never cache the result.
    pub async fn owns_release_group(
        &self,
        rg_mbid: &str,
        release_mbids: &[String],
    ) -> Result<Option<OwnedBy>, Error> {
        if let Some(hit) = self.by_release_group(rg_mbid).await? {
            return Ok(Some(hit));
        }
        if !release_mbids.is_empty()
            && let Some(hit) = self.by_release(release_mbids).await?
        {
            return Ok(Some(hit));
        }
        Ok(None)
    }

    async fn by_release_group(&self, rg_mbid: &str) -> Result<Option<OwnedBy>, Error> {
        let found = retry_busy(|| async {
            sqlx::query("SELECT 1 FROM albums WHERE mb_releasegroupid = ?1 LIMIT 1")
                .bind(rg_mbid)
                .fetch_optional(&self.pool)
                .await
        })
        .await?;
        Ok(found.map(|_| OwnedBy::ReleaseGroup))
    }

    async fn by_release(&self, release_mbids: &[String]) -> Result<Option<OwnedBy>, Error> {
        // Built at runtime, so the placeholder list is generated rather than
        // literal. Values are still bound, never interpolated.
        let placeholders = (1..=release_mbids.len())
            .map(|i| format!("?{i}"))
            .collect::<Vec<_>>()
            .join(",");
        let sql =
            format!("SELECT mb_albumid FROM albums WHERE mb_albumid IN ({placeholders}) LIMIT 1");

        let row = retry_busy(|| async {
            // Audited for injection, as sqlx 0.9's SqlSafeStr requires: the only
            // runtime-generated part of this string is the `?1,?2,...` placeholder
            // list, whose length comes from `release_mbids.len()`. Every MBID is
            // bound below, never interpolated. Cloned because AssertSqlSafe takes
            // ownership and this closure may run again on SQLITE_BUSY.
            let mut q = sqlx::query(sqlx::AssertSqlSafe(sql.clone()));
            for id in release_mbids {
                q = q.bind(id);
            }
            q.fetch_optional(&self.pool).await
        })
        .await?;

        Ok(row.map(|r| OwnedBy::Release(r.get::<String, _>(0))))
    }

    /// Fallback for albums beets holds with no MBID at all (measured: 99 of
    /// 20,516, i.e. 0.5%). Loads just those rows and compares normalised keys
    /// in Rust, because beets' SQLite has no normalisation function.
    ///
    /// Deliberately separate from [`owns_release_group`]: it is a weaker signal
    /// and the caller should be able to see which one fired.
    pub async fn owns_by_name(
        &self,
        albumartist: &str,
        album: &str,
    ) -> Result<Option<OwnedBy>, Error> {
        let want = (norm_key(albumartist), norm_key(album));
        let rows = retry_busy(|| async {
            sqlx::query(
                "SELECT albumartist, album FROM albums \
                 WHERE mb_albumid IS NULL OR mb_albumid = ''",
            )
            .fetch_all(&self.pool)
            .await
        })
        .await?;

        for row in rows {
            let a: String = row.get(0);
            let b: String = row.get(1);
            if (norm_key(&a), norm_key(&b)) == want {
                return Ok(Some(OwnedBy::Name {
                    albumartist: a,
                    album: b,
                }));
            }
        }
        Ok(None)
    }

    /// Which of these release groups are already owned, in one query.
    ///
    /// For list views. A single-album check costs ~6ms, which is fine at a
    /// decision point but not per row: seeding 2,219 items one at a time took
    /// 26 seconds, nearly all of it here.
    ///
    /// Deliberately release-group only. The per-release fallback in
    /// [`owns_release_group`] needs the group's release list from MusicBrainz,
    /// which would reintroduce a query per row; at 20,413 of 20,516 albums
    /// carrying a release-group MBID, the group check alone is right for a
    /// list. Decision points still use the thorough check.
    pub async fn owned_release_groups(
        &self,
        rg_mbids: &[String],
    ) -> Result<std::collections::HashSet<String>, Error> {
        if rg_mbids.is_empty() {
            return Ok(Default::default());
        }
        let placeholders = (1..=rg_mbids.len())
            .map(|i| format!("?{i}"))
            .collect::<Vec<_>>()
            .join(",");
        let sql = format!(
            "SELECT mb_releasegroupid FROM albums WHERE mb_releasegroupid IN ({placeholders})"
        );

        let rows = retry_busy(|| async {
            // Audited for injection as sqlx 0.9 requires: the generated portion
            // is only the `?N` placeholder list, sized from the slice length.
            // Every MBID is bound below.
            let mut q = sqlx::query(sqlx::AssertSqlSafe(sql.clone()));
            for id in rg_mbids {
                q = q.bind(id);
            }
            q.fetch_all(&self.pool).await
        })
        .await?;

        Ok(rows.into_iter().map(|r| r.get::<String, _>(0)).collect())
    }

    /// Total album count -- a cheap sanity check that we opened a real library
    /// and not an empty file.
    pub async fn album_count(&self) -> Result<i64, Error> {
        let row = sqlx::query("SELECT count(*) FROM albums")
            .fetch_one(&self.pool)
            .await?;
        Ok(row.get(0))
    }

    /// The library's journal mode, lower-cased (`delete`, `wal`, ...).
    ///
    /// The bare `PRAGMA journal_mode` form only reads the mode. Never add an
    /// `=`: assigning it rewrites the database header, and that is the user's
    /// call, made through `scripts/beets-wal.sh`.
    pub async fn journal_mode(&self) -> Result<String, Error> {
        let row = retry_busy(|| async {
            sqlx::query("PRAGMA journal_mode")
                .fetch_one(&self.pool)
                .await
        })
        .await?;
        Ok(row.get::<String, _>(0).to_ascii_lowercase())
    }

    /// Verify connectivity and return the round-trip latency.
    ///
    /// Counting albums (rather than SELECT 1) confirms the `albums` table
    /// exists and is reachable, which is the check that actually matters.
    /// Job handlers call this before doing work so a library outage is
    /// recorded as a transient error rather than a data-not-found result.
    pub async fn ping(&self) -> Result<std::time::Duration, Error> {
        let start = std::time::Instant::now();
        sqlx::query("SELECT count(*) FROM albums")
            .execute(&self.pool)
            .await?;
        Ok(start.elapsed())
    }
}

async fn retry_busy<T, F, Fut>(mut f: F) -> Result<T, sqlx::Error>
where
    F: FnMut() -> Fut,
    Fut: Future<Output = Result<T, sqlx::Error>>,
{
    let mut attempt = 0;
    loop {
        match f().await {
            Err(e) if is_busy(&e) && attempt < BUSY_RETRIES => {
                attempt += 1;
                tracing::debug!(attempt, "beets library busy, retrying");
                tokio::time::sleep(std::time::Duration::from_millis(100 * attempt as u64)).await;
            }
            other => return other,
        }
    }
}

fn is_busy(e: &sqlx::Error) -> bool {
    matches!(e, sqlx::Error::Database(db) if matches!(db.code().as_deref(), Some("5") | Some("517")))
}

/// Normalise a string for **comparison only**.
///
/// The output must never reach a filesystem path, a filename, a Soulseek query
/// or the UI. It exists solely to decide whether two names refer to the same
/// thing.
///
/// Deliberately does NOT transliterate. An ASCII-folding pass such as
/// `deunicode` turns 深草彰 into "Shen Cao Zhang" and the library's directory
/// named `=` into the empty string. This library has 6,463 artist directories
/// including Korean, Japanese and zalgo, so transliteration is data loss.
///
/// Also deliberately does not strip to alphanumerics, which is how the previous
/// soularr guard destroyed `=` and similar names.
///
/// Steps: NFKD, drop combining marks, recompose NFKC, case-fold, collapse
/// whitespace, drop a leading English article.
pub fn norm_key(s: &str) -> String {
    let stripped: String = s.nfkd().filter(|c| !is_combining_mark(*c)).collect();
    let recomposed: String = stripped.nfkc().collect();
    let folded = caseless::default_case_fold_str(&recomposed);
    let collapsed = folded.split_whitespace().collect::<Vec<_>>().join(" ");
    collapsed
        .strip_prefix("the ")
        .map(str::to_string)
        .unwrap_or(collapsed)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn folds_case_and_diacritics() {
        assert_eq!(norm_key("Pepo Galán"), "pepo galan");
        assert_eq!(norm_key("MÉTRON  Records"), "metron records");
    }

    #[test]
    fn drops_leading_article() {
        assert_eq!(norm_key("The Microphones"), "microphones");
        // Not a leading article -- must survive.
        assert_eq!(norm_key("Theatre of Tragedy"), "theatre of tragedy");
    }

    /// The whole reason this is not `deunicode`.
    #[test]
    fn preserves_cjk_and_punctuation_names() {
        assert_eq!(norm_key("深草彰"), "深草彰");
        assert_eq!(norm_key("鈴木昭男"), "鈴木昭男");
        assert_eq!(norm_key("王菲"), "王菲");
        // A real directory in this library.
        assert_eq!(norm_key("="), "=");
    }

    #[test]
    fn nfkc_unifies_width_variants() {
        // Half- and full-width forms of the same name must collide.
        assert_eq!(norm_key("ＦＬＡＵ"), norm_key("FLAU"));
    }
}

/// Property tests: these run with many randomly generated inputs and catch
/// invariants that hand-picked examples cannot reliably cover.
///
/// The three properties together guard the core contract of Stage 3:
/// `norm_key` is a comparison tool, never a transformation applied to paths.
#[cfg(test)]
mod prop_tests {
    use super::norm_key;
    use proptest::prelude::*;
    use unicode_normalization::UnicodeNormalization;

    proptest! {
        /// Applying `norm_key` twice returns the same result as applying it
        /// once. Idempotency is required because comparison is: if
        /// `norm_key(a) == norm_key(b)`, then `norm_key(norm_key(a))` must
        /// also equal `norm_key(b)`.
        #[test]
        fn norm_key_is_idempotent(s in "\\PC*") {
            let once = norm_key(&s);
            let twice = norm_key(&once);
            prop_assert_eq!(once, twice);
        }

        /// NFC and NFD representations of the same text must compare equal.
        /// macOS peers send NFD paths; Linux peers send NFC. Both must match
        /// the same beets row when ownership is checked by name.
        #[test]
        fn norm_key_equates_nfc_and_nfd(s in "\\PC*") {
            let nfc: String = s.nfc().collect();
            let nfd: String = s.nfd().collect();
            prop_assert_eq!(norm_key(&nfc), norm_key(&nfd));
        }

        /// A string composed entirely of CJK Unified Ideographs (U+4E00–U+9FFF)
        /// must survive `norm_key` unchanged. These characters are not
        /// decomposable under NFKD, carry no combining marks, and have no case.
        /// This is why `norm_key` does not use `deunicode` or any ASCII-folding
        /// transliterator: transliteration turns 深草彰 into "Shen Cao Zhang",
        /// losing the identity of 6,463 artist directories.
        #[test]
        fn norm_key_preserves_basic_cjk(s in "[\\u{4E00}-\\u{9FFF}]+") {
            let result = norm_key(&s);
            prop_assert_eq!(
                result.as_str(),
                s.as_str(),
                "basic CJK string {:?} was changed by norm_key",
                s,
            );
        }
    }
}
