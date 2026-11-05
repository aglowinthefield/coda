//! Artist and library pages: the same batching rule as `hydrate_page`, one
//! MusicBrainz query and one beets query per page, keyed by MBID arrays.

use std::collections::{HashMap, HashSet};

use coda_beets::OwnedIds;
use coda_mb::{ArtistInfo, ArtistReleaseGroup};
use uuid::Uuid;

use super::MbHydrator;

/// An artist page's MusicBrainz data plus what beets holds of it.
pub struct ArtistPage {
    pub artist: ArtistInfo,
    /// The oldest [`ARTIST_PAGE_CAP`] groups at most.
    pub release_groups: Vec<ArtistReleaseGroup>,
    /// Every group the artist leads, before the cap.
    pub total_release_groups: i64,
    /// Release-group ids beets owns, by group or by one of its releases.
    pub owned: HashSet<Uuid>,
    /// False when beets could not be read: `owned` is then empty because
    /// nothing is known, not because nothing is held.
    pub library_available: bool,
}

/// The most release groups an artist page lists. Normal artists lead
/// tens to a few hundred; past this are the giants (Various Artists, Bach,
/// Mozart), whose full list nobody scrolls and whose release ids would make
/// one huge beets query.
pub const ARTIST_PAGE_CAP: i64 = 2000;

/// Artist search hits with each artist's beets album count.
pub struct ArtistHits {
    pub hits: Vec<(ArtistInfo, i64)>,
    /// False when beets could not be read and every count is 0 for that reason.
    pub library_available: bool,
}

/// Stable partition: hits with a library count above 0 first, each group in
/// its incoming (MB rank) order, then cut to `limit`.
fn owned_first<T>(hits: &mut Vec<(T, i64)>, limit: i64) {
    hits.sort_by_key(|(_, n)| *n == 0);
    hits.truncate(usize::try_from(limit).unwrap_or(0));
}

/// How many MusicBrainz hits artist search ranks before putting owned
/// artists first and cutting to the caller's limit. Owned artists further
/// down MB's ranking than this stay out. Measured against the live server:
/// "the", "nirvana" and "a" take the same 26-28 ms at limit 8, 40 and 100,
/// because each fuzzy branch of the MB query is already capped at 200.
const SEARCH_POOL: i64 = 50;

impl MbHydrator {
    /// Artist search results, each with how many albums beets holds by that
    /// artist (`mb_albumartistid`). One MB query, one beets query.
    ///
    /// Artists in the library come first, in MB's order, then the rest:
    /// someone typing "the" more likely means The Cure on their shelf than an
    /// artist literally named "The".
    ///
    /// beets degrades on its own, as in `hydrate_page`: an unreachable library
    /// reports 0 albums, flagged by `library_available`, rather than failing
    /// the search.
    pub async fn search_artists(
        &self,
        query: &str,
        limit: i64,
    ) -> Result<ArtistHits, coda_mb::Error> {
        let hits = self
            .mb
            .search_artists(query, limit.max(SEARCH_POOL))
            .await?;
        let ids: Vec<String> = hits.iter().map(|a| a.mbid.to_string()).collect();
        let (counts, library_available) = match self.beets.album_counts_by_artist(&ids).await {
            Ok(c) => (c, true),
            Err(e) => {
                tracing::warn!(error = %e, "beets library unavailable; library counts skipped");
                (HashMap::new(), false)
            }
        };
        let mut hits: Vec<(ArtistInfo, i64)> = hits
            .into_iter()
            .map(|a| {
                let n = counts.get(&a.mbid.to_string()).copied().unwrap_or(0);
                (a, n)
            })
            .collect();
        owned_first(&mut hits, limit);
        Ok(ArtistHits {
            hits,
            library_available,
        })
    }

    /// The artist header and the release groups the artist leads (oldest
    /// [`ARTIST_PAGE_CAP`]), with ownership. `None` when the artist is not in the replica.
    ///
    /// Two MB queries (header, groups) and one beets query covering both the
    /// release-group ids and every release id, so the release-level fallback
    /// of `owns_release_group` applies here without a query per group.
    pub async fn artist_page(&self, mbid: Uuid) -> Result<Option<ArtistPage>, coda_mb::Error> {
        let Some(artist) = self.mb.artist_info(mbid).await? else {
            return Ok(None);
        };
        let coda_mb::ArtistReleaseGroups {
            groups: release_groups,
            total: total_release_groups,
        } = self
            .mb
            .artist_all_release_groups(mbid, ARTIST_PAGE_CAP)
            .await?;

        let (owned, library_available) = self
            .owned_groups(&release_groups.iter().collect::<Vec<_>>())
            .await;

        Ok(Some(ArtistPage {
            artist,
            release_groups,
            total_release_groups,
            owned,
            library_available,
        }))
    }

    /// Which of these groups beets holds, by group id or by one of its
    /// release ids, in one beets query. beets degrades as in `hydrate_page`:
    /// unreadable means an empty set and `false`.
    pub(crate) async fn owned_groups(
        &self,
        groups: &[&ArtistReleaseGroup],
    ) -> (HashSet<Uuid>, bool) {
        let rg_ids: Vec<String> = groups.iter().map(|g| g.mbid.to_string()).collect();
        let release_ids: Vec<String> = groups
            .iter()
            .flat_map(|g| g.release_mbids.iter().map(Uuid::to_string))
            .collect();
        let (held, library_available) = match self.beets.owned_ids(&rg_ids, &release_ids).await {
            Ok(h) => (h, true),
            Err(e) => {
                tracing::warn!(error = %e, "beets library unavailable; ownership check skipped");
                (OwnedIds::default(), false)
            }
        };
        let owned = groups
            .iter()
            .filter(|g| {
                held.release_groups.contains(&g.mbid.to_string())
                    || g.release_mbids
                        .iter()
                        .any(|r| held.releases.contains(&r.to_string()))
            })
            .map(|g| g.mbid)
            .collect();
        (owned, library_available)
    }

    /// One page of the artists beets holds, each with the date of the artist's
    /// newest release group in MusicBrainz. The names shown are beets' own,
    /// which is what the user tagged.
    ///
    /// `mb_newest` sorts by that MusicBrainz date instead of a beets column:
    /// `Some(descending)`. beets cannot order by a Postgres value, so this
    /// reads every matching artist from beets (one scan, ~75 ms for 5,000),
    /// looks all their dates up in one primary-key query on the precomputed
    /// `coda_artist_latest_release` table, and orders and pages here. Artists
    /// with no date sort last either way, then by name as beets ordered them.
    ///
    /// The date column is decoration on the other sorts: if the table cannot
    /// be read it is left blank with a warning. Sorting by it has nothing to
    /// fall back to, so there the error is returned.
    pub async fn library_artists(
        &self,
        query: Option<&str>,
        sort: coda_beets::LibrarySort,
        mb_newest: Option<bool>,
        limit: i64,
        offset: i64,
    ) -> anyhow::Result<LibraryPage> {
        let Some(descending) = mb_newest else {
            let page = self
                .beets
                .library_artists(query, sort, limit, offset)
                .await?;
            let dates = self.mb_latest_releases(&page.artists, false).await?;
            return Ok(LibraryPage::new(page.total, page.artists, &dates));
        };

        let all = self
            .beets
            .library_artists(query, coda_beets::LibrarySort::default(), i64::MAX, 0)
            .await?;
        let mut artists = all.artists;
        let dates = self.mb_latest_releases(&artists, true).await?;
        // Stable, so ties and undated artists keep beets' name order.
        artists.sort_by_key(|a| {
            let d = a.mbid.as_deref().and_then(|m| dates.get(m)).copied();
            (d.is_none(), d.map(|d| if descending { -d } else { d }))
        });
        let page = artists
            .into_iter()
            .skip(usize::try_from(offset).unwrap_or(0))
            .take(usize::try_from(limit).unwrap_or(0))
            .collect();
        Ok(LibraryPage::new(all.total, page, &dates))
    }

    /// Newest MusicBrainz release date per artist MBID. `strict` makes a
    /// failed lookup an error; otherwise it is logged and the map is empty.
    async fn mb_latest_releases(
        &self,
        artists: &[coda_beets::LibraryArtist],
        strict: bool,
    ) -> anyhow::Result<HashMap<String, i32>> {
        let ids: Vec<Uuid> = artists
            .iter()
            .filter_map(|a| a.mbid.as_deref()?.parse().ok())
            .collect();
        match self.mb.artist_latest_releases(&ids).await {
            Ok(m) => Ok(m.into_iter().map(|(k, v)| (k.to_string(), v)).collect()),
            Err(e) if strict => Err(e.into()),
            Err(e) => {
                tracing::warn!(error = %e, "artist latest-release table unavailable; column left blank");
                Ok(HashMap::new())
            }
        }
    }
}

/// A page of library artists with their MusicBrainz newest-release dates.
pub struct LibraryPage {
    pub total: i64,
    pub artists: Vec<(coda_beets::LibraryArtist, Option<String>)>,
}

impl LibraryPage {
    fn new(
        total: i64,
        artists: Vec<coda_beets::LibraryArtist>,
        dates: &HashMap<String, i32>,
    ) -> Self {
        let artists = artists
            .into_iter()
            .map(|a| {
                let d = a
                    .mbid
                    .as_ref()
                    .and_then(|m| dates.get(m))
                    .map(|d| coda_beets::partial_date(i64::from(*d)));
                (a, d)
            })
            .collect();
        Self { total, artists }
    }
}

/// A test state whose hydrator reads the live replica and library, for route
/// tests that assert on real values. `None` only under CODA_SKIP_LIVE=1; an
/// unreachable source otherwise fails the test, as in the crates' live tests.
#[cfg(test)]
pub(crate) async fn live_state() -> Option<crate::Shared> {
    let skip = std::env::var("CODA_SKIP_LIVE").is_ok_and(|v| v == "1");
    dotenvy::dotenv().ok();
    let mb_url = std::env::var("CODA_MB_URL").unwrap_or_else(|_| {
        let pass = std::env::var("CODA_DBPASS").unwrap_or_default();
        format!("postgres://coda:{pass}@localhost:5433/coda_mb")
    });
    let beets_db = std::env::var("CODA_BEETS_DB").unwrap_or_else(|_| {
        format!(
            "{}/.config/beets/library.db",
            std::env::var("HOME").unwrap_or_default()
        )
    });
    let sources = async {
        let mb = coda_mb::MbReplica::connect_within(&mb_url, std::time::Duration::from_secs(2))
            .await
            .map_err(|e| format!("MusicBrainz replica unreachable: {e}"))?;
        let beets = coda_beets::BeetsLibrary::open(&beets_db)
            .await
            .map_err(|e| format!("cannot open beets library {beets_db}: {e}"))?;
        Ok::<_, String>((mb, beets))
    };
    let (mb, beets) = match sources.await {
        Ok(s) => s,
        Err(e) if skip => {
            eprintln!("skipping (CODA_SKIP_LIVE): {e}");
            return None;
        }
        Err(e) => panic!("{e}\nSet CODA_SKIP_LIVE=1 to skip."),
    };
    let mut inner = std::sync::Arc::into_inner(crate::test_state().await).unwrap();
    inner.hydrator = MbHydrator::new(mb, beets);
    Some(std::sync::Arc::new(inner))
}

#[cfg(test)]
mod owned_first_tests {
    use super::owned_first;

    #[test]
    fn owned_lead_each_group_keeps_mb_order_and_limit_cuts_after() {
        let mut hits = vec![("a", 0), ("b", 3), ("c", 0), ("d", 1), ("e", 0)];
        owned_first(&mut hits, 4);
        assert_eq!(hits, vec![("b", 3), ("d", 1), ("a", 0), ("c", 0)]);
    }
}
