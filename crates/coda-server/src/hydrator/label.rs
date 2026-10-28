//! Label pages and the watched-labels list: one MusicBrainz query and one
//! beets query each, as with artist pages.

use std::collections::{HashMap, HashSet};

use coda_mb::{LabelInfo, LabelReleaseGroup};
use uuid::Uuid;

use super::MbHydrator;

/// A label page's MusicBrainz data plus what beets holds of it.
pub struct LabelPage {
    pub label: LabelInfo,
    /// The newest [`LABEL_PAGE_CAP`] groups at most.
    pub release_groups: Vec<LabelReleaseGroup>,
    /// Every group on the label, before the cap.
    pub total_release_groups: i64,
    /// Release-group ids beets owns, by group or by one of its releases.
    pub owned: HashSet<Uuid>,
    /// False when beets could not be read: `owned` is then empty because
    /// nothing is known, not because nothing is held.
    pub library_available: bool,
}

/// The most release groups a label page lists. Every watched label has
/// under 300; the cap is for the majors (Columbia has about 20,000 groups,
/// and its page takes about a second because every group is dated before
/// the cut).
pub const LABEL_PAGE_CAP: i64 = 2000;

/// The groups on each watched label, with ownership across all of them.
pub struct LabelGroups {
    pub groups: HashMap<Uuid, Vec<LabelReleaseGroup>>,
    pub owned: HashSet<Uuid>,
    pub library_available: bool,
}

impl MbHydrator {
    /// Label search, best match first.
    pub async fn search_labels(
        &self,
        query: &str,
        limit: i64,
    ) -> Result<Vec<LabelInfo>, coda_mb::Error> {
        self.mb.search_labels(query, limit).await
    }

    /// The label header and its newest [`LABEL_PAGE_CAP`] release groups,
    /// with ownership. `None` when the label is not in the replica.
    pub async fn label_page(&self, mbid: Uuid) -> Result<Option<LabelPage>, coda_mb::Error> {
        let Some(label) = self.mb.label_info(mbid).await? else {
            return Ok(None);
        };
        let coda_mb::LabelReleaseGroups { groups, total } = self
            .mb
            .label_all_release_groups(mbid, LABEL_PAGE_CAP)
            .await?;
        let refs: Vec<_> = groups.iter().map(|g| &g.group).collect();
        let (owned, library_available) = self.owned_groups(&refs).await;
        Ok(Some(LabelPage {
            label,
            release_groups: groups,
            total_release_groups: total,
            owned,
            library_available,
        }))
    }

    /// Every group on each of these labels, for the watched-labels list.
    pub async fn labels_groups(&self, labels: &[Uuid]) -> Result<LabelGroups, coda_mb::Error> {
        let groups = self.mb.labels_release_groups(labels).await?;
        let refs: Vec<_> = groups.values().flatten().map(|g| &g.group).collect();
        let (owned, library_available) = self.owned_groups(&refs).await;
        Ok(LabelGroups {
            groups,
            owned,
            library_available,
        })
    }
}
