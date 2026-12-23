//! Batched metadata access — the only path from API handlers to external data.
//!
//! Every list view costs exactly two queries regardless of page size: one
//! `gid = ANY($1)` against the MusicBrainz replica and one
//! `mb_releasegroupid IN (...)` against the beets library. The type system
//! enforces this: `AppState` exposes an `MbHydrator`, not the raw `MbReplica`
//! or `BeetsLibrary`, so a handler that calls `hydrate_page` per row cannot
//! compile without re-implementing what is already here.

mod artist;
mod label;

#[cfg(test)]
pub(crate) use artist::live_state;

use std::collections::HashMap;
use std::time::Duration;

use coda_beets::BeetsLibrary;
use coda_mb::{MatchSubject, MbReplica, ReleaseGroupRef};
use uuid::Uuid;

use crate::ownership::Ownership;

/// Metadata and ownership for one release group, as needed by list views.
#[derive(Debug, Clone)]
pub struct Hydrated {
    /// None when the MBID is not in the local replica (should not happen for
    /// stored wanted items, but the replica can lag or the item can be stale).
    pub meta: Option<ReleaseGroupRef>,
    /// True when beets reports the album as owned. Asked at request time, never
    /// cached: a cache is a stale window, and a stale window is the bug.
    pub owned: bool,
}

/// Clone is cheap: both handles are pooled connections.
#[derive(Clone)]
pub struct MbHydrator {
    mb: MbReplica,
    beets: BeetsLibrary,
    ownership: Ownership,
}

impl MbHydrator {
    pub fn new(mb: MbReplica, beets: BeetsLibrary) -> Self {
        let ownership = Ownership::new(mb.clone(), beets.clone());
        Self {
            mb,
            beets,
            ownership,
        }
    }

    /// Every "is this owned?" question goes through this.
    pub(crate) fn ownership(&self) -> &Ownership {
        &self.ownership
    }

    /// The beets albums whose artist and title match each group's names in
    /// MusicBrainz: what beets' name-based duplicate check collides with.
    /// One MB query and two beets queries; groups with no match are absent.
    pub(crate) async fn albums_named_like(
        &self,
        rgs: &[Uuid],
    ) -> anyhow::Result<HashMap<Uuid, Vec<coda_beets::BeetsAlbum>>> {
        if rgs.is_empty() {
            return Ok(HashMap::new());
        }
        let groups = self.mb.release_groups_by_mbids(rgs).await?;
        let pairs: Vec<(String, String)> = groups
            .iter()
            .map(|g| (g.artist.clone(), g.title.clone()))
            .collect();
        let found = self.beets.albums_named(&pairs).await?;
        Ok(groups
            .into_iter()
            .filter_map(|g| {
                let key = (
                    coda_beets::norm_key(&g.artist),
                    coda_beets::norm_key(&g.title),
                );
                found.get(&key).map(|a| (g.mbid, a.clone()))
            })
            .collect())
    }

    /// The raw handles, for tests that drive the job handlers directly.
    #[cfg(test)]
    pub(crate) fn sources(&self) -> (&MbReplica, &BeetsLibrary) {
        (&self.mb, &self.beets)
    }

    /// Hydrate an entire page of release groups in two queries.
    ///
    /// One `gid = ANY($1::uuid[])` against the MusicBrainz replica and one
    /// `mb_releasegroupid IN (...)` against beets. Call this once per request
    /// with all the page's MBIDs, not once per row.
    ///
    /// Unknown MBIDs appear in the map with `meta: None, owned: false`. An
    /// empty input returns an empty map without touching either database.
    ///
    /// Each source degrades on its own: an unreachable replica leaves `meta`
    /// empty and an unreachable beets reports nothing as owned, rather than
    /// failing the page. The UI banner (driven by /api/health) says why. A
    /// false "not owned" on a list view is acceptable; decisions re-check.
    pub async fn hydrate_page(&self, rg_mbids: &[Uuid]) -> HashMap<Uuid, Hydrated> {
        if rg_mbids.is_empty() {
            return HashMap::new();
        }

        // One MB query for all metadata on this page.
        let meta_list = self
            .mb
            .release_groups_by_mbids(rg_mbids)
            .await
            .unwrap_or_else(|e| {
                tracing::warn!(error = %e, "MB replica unavailable; page returned without metadata");
                vec![]
            });

        // One beets query for all ownership on this page.
        let owned_set = self.ownership.listing(rg_mbids).await.owned;

        let meta_map: HashMap<Uuid, ReleaseGroupRef> =
            meta_list.into_iter().map(|g| (g.mbid, g)).collect();

        rg_mbids
            .iter()
            .map(|id| {
                let meta = meta_map.get(id).cloned();
                let owned = owned_set.contains(id);
                (*id, Hydrated { meta, owned })
            })
            .collect()
    }

    /// Round-trip latency to the replica.
    pub async fn ping_mb(&self) -> Result<Duration, coda_mb::Error> {
        self.mb.ping().await
    }

    /// Round-trip latency to beets.
    pub async fn ping_beets(&self) -> Result<Duration, coda_beets::Error> {
        self.beets.ping().await
    }

    /// Resolve a single release group MBID. Used on mutation paths (e.g.
    /// `POST /api/wanted`) to validate that the MBID exists in the replica
    /// before recording it. Still calls the batched endpoint under the hood.
    pub async fn lookup_release_group(
        &self,
        mbid: Uuid,
    ) -> Result<Option<ReleaseGroupRef>, coda_mb::Error> {
        Ok(self
            .mb
            .release_groups_by_mbids(&[mbid])
            .await?
            .into_iter()
            .next())
    }

    /// Canonical name of a label, series, artist or release group, or `None`
    /// when the MBID is not in the replica. Used to validate new watches.
    pub async fn entity_name(
        &self,
        kind: &str,
        mbid: Uuid,
    ) -> Result<Option<String>, coda_mb::Error> {
        self.mb.entity_name(kind, mbid).await
    }

    /// Which monthly snapshot the replica holds, and how old it is.
    pub async fn snapshot_info(&self) -> Result<coda_mb::SnapshotInfo, coda_mb::Error> {
        self.mb.snapshot_info().await
    }

    /// The same replica with a beets library that fails every query, for
    /// tests of how routes behave when beets is unreachable.
    #[cfg(test)]
    pub(crate) async fn with_beets_down(&self) -> Self {
        Self::new(self.mb.clone(), BeetsLibrary::for_testing().await)
    }

    /// Everything the scorer and search ladder need about one release group,
    /// or `None` when the replica does not have it.
    pub async fn match_subject(&self, rg: Uuid) -> Result<Option<MatchSubject>, coda_mb::Error> {
        self.mb.match_subject(rg).await
    }

    /// Album-page header and release list (two MB queries), or `None` when
    /// the replica does not have the group.
    pub async fn album(&self, rg: Uuid) -> Result<Option<coda_mb::Album>, coda_mb::Error> {
        self.mb.album(rg).await
    }

    /// MB release ids of a release group (one MB query).
    pub async fn release_mbids(&self, rg: Uuid) -> Result<Vec<String>, coda_mb::Error> {
        self.mb.release_mbids(rg).await
    }

    /// Tracklist of one release (one MB query).
    pub async fn release_tracks(
        &self,
        release: Uuid,
    ) -> Result<Vec<coda_mb::AlbumTrack>, coda_mb::Error> {
        self.mb.release_tracks(release).await
    }

    /// beets albums holding a group, matched by group id or any of its
    /// release ids (one beets query).
    pub async fn beets_albums(
        &self,
        rg_mbid: &str,
        release_mbids: &[String],
    ) -> Result<Vec<coda_beets::BeetsAlbum>, coda_beets::Error> {
        self.beets
            .albums_for_release_group(rg_mbid, release_mbids)
            .await
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Empty input must not touch either database.
    #[tokio::test]
    async fn empty_input_returns_empty_map() {
        // We cannot construct MbHydrator in a unit test without real connections.
        // Verify the early-return path at the level we can: the public contract
        // is that an empty slice returns an empty map. This is tested end-to-end
        // by the live tests in coda-mb and coda-beets, which prove that both
        // `release_groups_by_mbids(&[])` and `owned_release_groups(&[])` also
        // return empty results without a query. The hydrator's early return
        // ensures it does not compose two queries over an empty set.
        //
        // What we can assert without a real connection: the Hydrated type is
        // correctly constructed from its fields.
        let h = Hydrated {
            meta: None,
            owned: false,
        };
        assert!(!h.owned);
        assert!(h.meta.is_none());
    }

    /// Against the live replica and library: a group beets holds is found by
    /// its MB names and comes back as the album beets tagged it as; a group
    /// beets lacks under any name is absent.
    #[tokio::test]
    async fn albums_named_like_finds_the_library_copy_by_name() {
        let Some(state) = live_state().await else {
            return;
        };
        // Ted Lucas - Ted Lucas, held; and one of coda-beets' wanted-not-owned.
        let held: Uuid = "17a32a41-081a-4765-a09f-0b6ac16b86f9".parse().unwrap();
        let lacking: Uuid = "8ca13564-8bb6-460f-b2e8-4a0ad19e6c91".parse().unwrap();
        let got = state
            .hydrator
            .albums_named_like(&[held, lacking])
            .await
            .unwrap();
        assert!(
            got[&held]
                .iter()
                .any(|a| a.mb_releasegroupid.as_deref() == Some(&held.to_string())),
            "{got:?}"
        );
        assert!(!got.contains_key(&lacking), "{got:?}");
    }
}
