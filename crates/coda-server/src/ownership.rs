//! "Does beets already hold this?", answered one way for the whole server.
//!
//! The answer comes from two sources: beets' `library.db` (by release-group
//! id, or by the id of one of the group's releases) and the MusicBrainz
//! replica (which release ids belong to a group). Callers used to assemble
//! those steps themselves, five times over, each with its own failure
//! policy. Two sides now, because the questions differ:
//!
//! - [`Ownership::at_decision`]: before queueing, searching, grabbing or
//!   closing an item. Thorough (release-level fallback) and strict: a read
//!   that fails is an [`Error`], never "not owned", because acting on a
//!   guess is how duplicates get downloaded.
//! - [`Ownership::listing`] / [`Ownership::listing_with_releases`]: for pages.
//!   Cheap and lenient: an unreadable library reports nothing owned and
//!   `library_available: false`. Group-only for the plain form because a
//!   per-row decision check took 26 s for 2,219 items.
//!
//! Never cached: a cached answer is a stale window.

use std::collections::{HashMap, HashSet};
use std::fmt;

use coda_beets::{BeetsLibrary, OwnedBy};
use coda_mb::MbReplica;
use uuid::Uuid;

/// Group ids per beets query; the batch is one bound parameter per id, well
/// under SQLite's variable limit.
const CHUNK: usize = 500;

/// The one MusicBrainz question ownership asks. The replica is one adapter;
/// tests supply the other.
pub(crate) trait ReleaseIds {
    /// MB release ids of a release group (beets stores a *release* id).
    async fn release_mbids(&self, rg: Uuid) -> Result<Vec<String>, coda_mb::Error>;
}

impl ReleaseIds for MbReplica {
    async fn release_mbids(&self, rg: Uuid) -> Result<Vec<String>, coda_mb::Error> {
        MbReplica::release_mbids(self, rg).await
    }
}

/// Why a decision could not be made. Callers decline to act on either.
#[derive(Debug)]
pub(crate) enum Error {
    /// beets' library could not be read.
    Beets(coda_beets::Error),
    /// The replica could not say which releases belong to a group.
    Mb(coda_mb::Error),
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Error::Beets(e) => write!(f, "beets library unreadable: {e}"),
            Error::Mb(e) => write!(f, "MusicBrainz replica unreadable: {e}"),
        }
    }
}

impl std::error::Error for Error {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Error::Beets(e) => Some(e),
            Error::Mb(e) => Some(e),
        }
    }
}

impl From<coda_beets::Error> for Error {
    fn from(e: coda_beets::Error) -> Self {
        Error::Beets(e)
    }
}

impl From<coda_mb::Error> for Error {
    fn from(e: coda_mb::Error) -> Self {
        Error::Mb(e)
    }
}

/// A lenient answer for a page.
#[derive(Debug, Default, PartialEq, Eq)]
pub(crate) struct Listing {
    pub owned: HashSet<Uuid>,
    /// False when beets could not be read: `owned` is then empty.
    pub library_available: bool,
}

/// Clone is cheap: both handles are pooled connections.
#[derive(Clone)]
pub struct Ownership<M = MbReplica> {
    mb: M,
    beets: BeetsLibrary,
}

impl<M: ReleaseIds> Ownership<M> {
    pub(crate) fn new(mb: M, beets: BeetsLibrary) -> Self {
        Self { mb, beets }
    }

    /// Which of these groups beets holds, and by what, with the
    /// release-level fallback. One beets query per [`CHUNK`] groups; the
    /// fallback costs one MB query and one beets query only for the groups
    /// the first step missed (~0.5% of albums lack the group id). Groups
    /// that are not owned are absent from the map.
    pub(crate) async fn at_decision(&self, rgs: &[Uuid]) -> Result<HashMap<Uuid, OwnedBy>, Error> {
        let mut owned = HashMap::new();
        let mut missed = Vec::new();
        for chunk in rgs.chunks(CHUNK) {
            let ids: Vec<String> = chunk.iter().map(Uuid::to_string).collect();
            let held = self.beets.owned_release_groups(&ids).await?;
            for (rg, id) in chunk.iter().zip(&ids) {
                if held.contains(id) {
                    owned.insert(*rg, OwnedBy::ReleaseGroup);
                } else {
                    missed.push(*rg);
                }
            }
        }
        for rg in missed {
            let releases = self.mb.release_mbids(rg).await?;
            if let Some(by) = self
                .beets
                .owns_release_group(&rg.to_string(), &releases)
                .await?
            {
                owned.insert(rg, by);
            }
        }
        Ok(owned)
    }

    /// [`Ownership::at_decision`] for one group.
    pub(crate) async fn at_decision_one(&self, rg: Uuid) -> Result<Option<OwnedBy>, Error> {
        Ok(self.at_decision(&[rg]).await?.remove(&rg))
    }

    /// For list views: release-group match only, in one beets query.
    pub(crate) async fn listing(&self, rgs: &[Uuid]) -> Listing {
        if rgs.is_empty() {
            return Listing {
                library_available: true,
                ..Listing::default()
            };
        }
        let ids: Vec<String> = rgs.iter().map(Uuid::to_string).collect();
        match self.beets.owned_release_groups(&ids).await {
            Ok(held) => Listing {
                owned: rgs
                    .iter()
                    .filter(|g| held.contains(&g.to_string()))
                    .copied()
                    .collect(),
                library_available: true,
            },
            Err(e) => unavailable(e),
        }
    }

    /// For pages that already hold each group's release ids (the artist and
    /// label pages get them in the same MB query as the groups): group match
    /// or any release match, in one beets query.
    pub(crate) async fn listing_with_releases(&self, groups: &[(Uuid, &[Uuid])]) -> Listing {
        let rg_ids: Vec<String> = groups.iter().map(|(g, _)| g.to_string()).collect();
        let release_ids: Vec<String> = groups
            .iter()
            .flat_map(|(_, r)| r.iter().map(Uuid::to_string))
            .collect();
        match self.beets.owned_ids(&rg_ids, &release_ids).await {
            Ok(held) => Listing {
                owned: groups
                    .iter()
                    .filter(|(g, releases)| {
                        held.release_groups.contains(&g.to_string())
                            || releases
                                .iter()
                                .any(|r| held.releases.contains(&r.to_string()))
                    })
                    .map(|(g, _)| *g)
                    .collect(),
                library_available: true,
            },
            Err(e) => unavailable(e),
        }
    }
}

fn unavailable(e: coda_beets::Error) -> Listing {
    tracing::warn!(error = %e, "beets library unavailable; ownership check skipped");
    Listing::default()
}

#[cfg(test)]
mod tests {
    use std::cell::RefCell;

    use sqlx::sqlite::{SqliteConnectOptions, SqlitePoolOptions};

    use super::*;

    /// Removes the library file when the test ends.
    struct TempFile(std::path::PathBuf);

    impl Drop for TempFile {
        fn drop(&mut self) {
            let _ = std::fs::remove_file(&self.0);
        }
    }

    /// MB stand-in: release ids per group, plus a log of the groups asked
    /// about, so tests can see that only misses cost an MB query.
    #[derive(Default)]
    struct FakeMb {
        releases: HashMap<Uuid, Vec<String>>,
        asked: RefCell<Vec<Uuid>>,
        down: bool,
    }

    impl ReleaseIds for FakeMb {
        async fn release_mbids(&self, rg: Uuid) -> Result<Vec<String>, coda_mb::Error> {
            self.asked.borrow_mut().push(rg);
            if self.down {
                return Err(coda_mb::Error::Sqlx(sqlx::Error::PoolTimedOut));
            }
            Ok(self.releases.get(&rg).cloned().unwrap_or_default())
        }
    }

    /// A real SQLite file shaped like beets' `albums`, opened read-only
    /// through `BeetsLibrary::open` as in production.
    async fn library(rows: &[(&str, &str)]) -> (BeetsLibrary, TempFile) {
        let path = std::env::temp_dir().join(format!("coda-ownership-{}.db", Uuid::new_v4()));
        let file = TempFile(path.clone());
        let pool = SqlitePoolOptions::new()
            .connect_with(
                SqliteConnectOptions::new()
                    .filename(&path)
                    .create_if_missing(true),
            )
            .await
            .unwrap();
        sqlx::query(
            "CREATE TABLE albums (id INTEGER PRIMARY KEY, mb_releasegroupid TEXT, mb_albumid TEXT)",
        )
        .execute(&pool)
        .await
        .unwrap();
        for (rg, rel) in rows {
            sqlx::query("INSERT INTO albums (mb_releasegroupid, mb_albumid) VALUES (?1, ?2)")
                .bind(rg)
                .bind(rel)
                .execute(&pool)
                .await
                .unwrap();
        }
        pool.close().await;
        (BeetsLibrary::open(&path).await.unwrap(), file)
    }

    fn id(n: u128) -> Uuid {
        Uuid::from_u128(n)
    }

    #[tokio::test]
    async fn decision_finds_by_group_then_by_release_and_asks_mb_only_for_misses() {
        let (a, b, c) = (id(1), id(2), id(3));
        let release_of_b = id(20).to_string();
        let (beets, _dir) = library(&[(&a.to_string(), "x"), ("other-group", &release_of_b)]).await;
        let mb = FakeMb {
            releases: HashMap::from([
                (b, vec![release_of_b.clone()]),
                (c, vec![id(30).to_string()]),
            ]),
            ..FakeMb::default()
        };
        let own = Ownership::new(mb, beets);

        let got = own.at_decision(&[a, b, c]).await.unwrap();

        assert_eq!(
            got,
            HashMap::from([
                (a, OwnedBy::ReleaseGroup),
                (b, OwnedBy::Release(release_of_b))
            ])
        );
        assert_eq!(
            *own.mb.asked.borrow(),
            vec![b, c],
            "a group hit costs no MB query"
        );
    }

    #[tokio::test]
    async fn a_failed_read_is_an_error_not_unowned() {
        let (beets, _dir) = library(&[]).await;
        let own = Ownership::new(
            FakeMb {
                down: true,
                ..FakeMb::default()
            },
            beets,
        );
        assert!(matches!(
            own.at_decision_one(id(1)).await,
            Err(Error::Mb(_))
        ));

        let own = Ownership::new(FakeMb::default(), BeetsLibrary::for_testing().await);
        assert!(matches!(
            own.at_decision_one(id(1)).await,
            Err(Error::Beets(_))
        ));
    }

    #[tokio::test]
    async fn listing_is_group_only_and_lenient() {
        let (a, b) = (id(1), id(2));
        let (beets, _dir) = library(&[(&a.to_string(), "x"), ("g", &id(20).to_string())]).await;
        let own = Ownership::new(FakeMb::default(), beets);

        let got = own.listing(&[a, b]).await;
        assert_eq!(got.owned, HashSet::from([a]));
        assert!(got.library_available);
        assert!(own.mb.asked.borrow().is_empty());

        let with = own
            .listing_with_releases(&[(a, &[]), (b, &[id(20)]), (id(3), &[id(99)])])
            .await;
        assert_eq!(with.owned, HashSet::from([a, b]));

        let down = Ownership::new(FakeMb::default(), BeetsLibrary::for_testing().await);
        assert_eq!(down.listing(&[a]).await, Listing::default());
        assert_eq!(
            down.listing_with_releases(&[(a, &[])]).await,
            Listing::default()
        );
    }
}
