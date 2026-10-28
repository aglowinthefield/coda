//! Artist and library pages: the same batching rule as `hydrate_page`, one
//! MusicBrainz query and one beets query per page, keyed by MBID arrays.

use std::collections::{HashMap, HashSet};

use coda_beets::{LibraryArtistPage, OwnedIds};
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

impl MbHydrator {
    /// Artist search results, each with how many albums beets holds by that
    /// artist (`mb_albumartistid`). One MB query, one beets query.
    ///
    /// beets degrades on its own, as in `hydrate_page`: an unreachable library
    /// reports 0 albums, flagged by `library_available`, rather than failing
    /// the search.
    pub async fn search_artists(
        &self,
        query: &str,
        limit: i64,
    ) -> Result<ArtistHits, coda_mb::Error> {
        let hits = self.mb.search_artists(query, limit).await?;
        let ids: Vec<String> = hits.iter().map(|a| a.mbid.to_string()).collect();
        let (counts, library_available) = match self.beets.album_counts_by_artist(&ids).await {
            Ok(c) => (c, true),
            Err(e) => {
                tracing::warn!(error = %e, "beets library unavailable; library counts skipped");
                (HashMap::new(), false)
            }
        };
        Ok(ArtistHits {
            hits: hits
                .into_iter()
                .map(|a| {
                    let n = counts.get(&a.mbid.to_string()).copied().unwrap_or(0);
                    (a, n)
                })
                .collect(),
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

    /// One page of the artists beets holds. Entirely a beets read: the names
    /// shown are beets' own, which is what the user tagged.
    pub async fn library_artists(
        &self,
        query: Option<&str>,
        sort: coda_beets::LibrarySort,
        limit: i64,
        offset: i64,
    ) -> Result<LibraryArtistPage, coda_beets::Error> {
        self.beets.library_artists(query, sort, limit, offset).await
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
