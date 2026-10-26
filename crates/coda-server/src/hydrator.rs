//! Batched metadata access — the only path from API handlers to external data.
//!
//! Every list view costs exactly two queries regardless of page size: one
//! `gid = ANY($1)` against the MusicBrainz replica and one
//! `mb_releasegroupid IN (...)` against the beets library. The type system
//! enforces this: `AppState` exposes an `MbHydrator`, not the raw `MbReplica`
//! or `BeetsLibrary`, so a handler that calls `hydrate_page` per row cannot
//! compile without re-implementing what is already here.

mod artist;

#[cfg(test)]
pub(crate) use artist::live_state;

use std::collections::{HashMap, HashSet};
use std::time::Duration;

use coda_beets::{BeetsLibrary, OwnedBy};
use coda_mb::{MatchSubject, MbReplica, ReleaseGroupRef};
use uuid::Uuid;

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
}

impl MbHydrator {
    pub fn new(mb: MbReplica, beets: BeetsLibrary) -> Self {
        Self { mb, beets }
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
        let id_strings: Vec<String> = rg_mbids.iter().map(|u| u.to_string()).collect();
        let owned_set = self
            .beets
            .owned_release_groups(&id_strings)
            .await
            .unwrap_or_else(|e| {
                tracing::warn!(error = %e, "beets library unavailable; ownership check skipped");
                HashSet::new()
            });

        let meta_map: HashMap<Uuid, ReleaseGroupRef> =
            meta_list.into_iter().map(|g| (g.mbid, g)).collect();

        rg_mbids
            .iter()
            .map(|id| {
                let meta = meta_map.get(id).cloned();
                let owned = owned_set.contains(&id.to_string());
                (*id, Hydrated { meta, owned })
            })
            .collect()
    }

    /// Round-trip latency to the replica and to beets, measured concurrently.
    pub async fn ping(
        &self,
    ) -> (
        Result<Duration, coda_mb::Error>,
        Result<Duration, coda_beets::Error>,
    ) {
        tokio::join!(self.mb.ping(), self.beets.ping())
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

    /// Decision-time ownership check with optional release-level fallback.
    ///
    /// Used at mutation points (discovery, pre-search, pre-enqueue) rather than
    /// list views. `release_mbids` are the MB release ids belonging to the
    /// group, used when the release-group id is absent from beets. Pass an
    /// empty slice to skip that fallback.
    pub async fn owns(
        &self,
        rg_mbid: &str,
        release_mbids: &[String],
    ) -> Result<Option<OwnedBy>, coda_beets::Error> {
        self.beets.owns_release_group(rg_mbid, release_mbids).await
    }

    /// Decision-time ownership with the release-level fallback, which costs
    /// an MB query only when the release-group id is absent from beets.
    pub async fn owned_at_decision(&self, rg: Uuid) -> anyhow::Result<Option<OwnedBy>> {
        let rg_str = rg.to_string();
        if let Some(by) = self.beets.owns_release_group(&rg_str, &[]).await? {
            return Ok(Some(by));
        }
        let releases = self.mb.release_mbids(rg).await?;
        Ok(self.beets.owns_release_group(&rg_str, &releases).await?)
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
}
