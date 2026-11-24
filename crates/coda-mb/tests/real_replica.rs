//! Discovery queries against the live MusicBrainz replica.
//!
//! Every expected count was verified by hand in psql before being written here
//! (see docs/adr/0002-musicbrainz-subset.md). They will drift when the replica
//! is re-imported from a newer dump -- that is expected, and a small drift is
//! the signal to re-verify rather than to widen the assertion.
//!
//! Re-verified against the 2026-10-24 dump: Constellation Tatsu 108 -> 111 and
//! 12th Isle 24 -> 25, Posh Isolation 144 -> 145, each matching an independent
//! hand-written count.
//!
//! Fails when the replica is unreachable. A skip reports success, and a suite
//! that passes without touching the data is how ADR 0002's wrong turns
//! looked green. Set CODA_SKIP_LIVE=1 to skip deliberately.

use coda_mb::{MbReplica, TypeFilter};
use uuid::Uuid;

const CONSTELLATION_TATSU: &str = "74a634d2-6de7-4809-8ee2-459b7c61e23f";
const TWELFTH_ISLE: &str = "ecc8fe9d-6181-4dee-9f29-04de760bf5d1";
const COSMIC_WINNETOU: &str = "bbcff2ba-71c6-4bc1-ad33-147b136ea90b";
const RECITAL: &str = "0c4c47e5-63ff-47e1-b51f-64f8b3400dab";
const POSH_ISOLATION: &str = "363bb584-238a-4011-8898-73cea8115c5c";
const MUSIC_FROM_MEMORY: &str = "ad86a666-43d7-41b8-8328-8b2b3497a781";
const MUJI_BGM_SERIES: &str = "028dc7a9-a73f-478a-a409-9d50d4e7c6dd";

fn url() -> String {
    dotenvy::dotenv().ok();
    std::env::var("CODA_MB_URL").unwrap_or_else(|_| {
        let pass = std::env::var("CODA_DBPASS").unwrap_or_default();
        format!("postgres://coda:{pass}@mb-mirror:5432/musicbrainz_db")
    })
}

macro_rules! replica {
    () => {
        match MbReplica::connect_within(&url(), std::time::Duration::from_secs(2)).await {
            Ok(r) => r,
            Err(e) if skip_live() => {
                eprintln!("skipping (CODA_SKIP_LIVE): MusicBrainz replica unreachable: {e}");
                return;
            }
            Err(e) => panic!(
                "MusicBrainz replica unreachable: {e}\n\
                 Is mb-mirror reachable over Tailscale, and is CODA_DBPASS in .env? \
                 Set CODA_SKIP_LIVE=1 to skip."
            ),
        }
    };
}

fn skip_live() -> bool {
    std::env::var("CODA_SKIP_LIVE").is_ok_and(|v| v == "1")
}

fn id(s: &str) -> Uuid {
    Uuid::parse_str(s).expect("valid mbid")
}

/// The counts were hand-verified against the mb_20261024 dump. The mirror
/// replicates hourly and labels gain releases, so each is now a floor: a
/// filter or join bug that drops rows still falls below it.
#[tokio::test]
async fn label_counts_match_hand_verified_sql() {
    let mb = replica!();
    let f = TypeFilter::default();
    for (label, name, expected) in [
        (CONSTELLATION_TATSU, "Constellation Tatsu", 111),
        (TWELFTH_ISLE, "12th Isle", 25),
        (COSMIC_WINNETOU, "Cosmic Winnetou", 33),
        (RECITAL, "Recital", 44),
        (POSH_ISOLATION, "Posh Isolation", 145),
    ] {
        let got = mb.label_release_groups(id(label), &f).await.expect("query");
        assert!(
            got.len() >= expected,
            "{name}: {} release groups, fewer than mb_20261024's {expected}",
            got.len()
        );
    }
}

/// The reason the fork-enum mapping has to be right.
///
/// Music From Memory is a reissue label, and its watch excludes only Live and
/// DJ-mix -- so it *keeps* compilations, which the default filter drops. If the
/// enum mapping were wrong these two numbers would be identical, or the wrong
/// way round.
#[tokio::test]
async fn filter_actually_filters() {
    let mb = replica!();

    let default_count = mb
        .label_release_groups(id(MUSIC_FROM_MEMORY), &TypeFilter::default())
        .await
        .expect("query")
        .len();

    // [0,1] = Album+EP, [1,4] = Live, DJ-mix -- exactly what the seed file holds.
    let own = TypeFilter::from_fork_enums(&[0, 1], &[1, 4]);
    let own_count = mb
        .label_release_groups(id(MUSIC_FROM_MEMORY), &own)
        .await
        .expect("query")
        .len();

    // Floors from mb_20261024; the live mirror only adds to them.
    assert!(
        default_count >= 53,
        "MFM under the default filter: {default_count}"
    );
    assert!(own_count >= 68, "MFM under its own filter: {own_count}");
    assert!(
        own_count > default_count,
        "allowing compilations must widen the list"
    );
}

#[tokio::test]
async fn series_membership_spans_group_and_release_links() {
    let mb = replica!();
    let got = mb
        .series_release_groups(id(MUJI_BGM_SERIES))
        .await
        .expect("query");
    // MusicBrainz attaches series membership at either the release-group or the
    // release level; this series uses both, so a query covering only one link
    // table would under-report.
    assert_eq!(got.len(), 16, "Muji BGM series release groups");
    assert!(got.iter().all(|g| !g.title.is_empty()));
    assert!(got.iter().all(|g| !g.artist.is_empty()));
}

/// The series import list carries no type settings at all, so -- unlike label
/// watches -- Various Artists releases are kept. Muji BGM is almost entirely VA.
#[tokio::test]
async fn series_keeps_various_artists() {
    let mb = replica!();
    let got = mb
        .series_release_groups(id(MUJI_BGM_SERIES))
        .await
        .expect("query");
    assert!(
        got.iter().any(|g| g.artist.contains("Various")),
        "expected Various Artists entries in the Muji BGM series"
    );
}

/// beets stores the MB *release* id in `mb_albumid`, so ownership needs these.
#[tokio::test]
async fn release_mbids_resolve_for_a_group() {
    let mb = replica!();
    let groups = mb
        .label_release_groups(id(TWELFTH_ISLE), &TypeFilter::default())
        .await
        .expect("query");
    let first = groups.first().expect("12th Isle has releases");

    let releases = mb.release_mbids(first.mbid).await.expect("query");
    assert!(!releases.is_empty(), "{} should have releases", first.title);
    assert!(releases.iter().all(|r| Uuid::parse_str(r).is_ok()));
}

/// `first_year` must actually carry values, not merely exist.
///
/// This test exists because an earlier "optimisation" joined
/// `release_group_meta` -- a table absent from the CC0 core dump, so created
/// empty. Every row silently got NULL, the query got faster, and the whole
/// suite still passed, because every other assertion here counts rows and a
/// LEFT JOIN cannot change a count. Assert on values, not just shape.
#[tokio::test]
async fn first_year_is_populated() {
    let mb = replica!();
    let got = mb
        .label_release_groups(id(TWELFTH_ISLE), &TypeFilter::default())
        .await
        .expect("query");
    assert_eq!(got.len(), 25);

    let dated = got.iter().filter(|g| g.first_year.is_some()).count();
    assert_eq!(
        dated,
        got.len(),
        "every 12th Isle release group has a dated release; \
         a NULL here means hydrate_first_years stopped working"
    );
    assert!(
        got.iter()
            .all(|g| matches!(g.first_year, Some(y) if (1950..=2030).contains(&y))),
        "years must be plausible, not zero or garbage: {:?}",
        got.iter().map(|g| g.first_year).collect::<Vec<_>>()
    );
}

/// The replica must report its own snapshot date so the UI can show freshness.
#[tokio::test]
async fn snapshot_info_is_present_and_plausible() {
    let mb = replica!();
    let info = mb.snapshot_info().await.expect("snapshot_info");

    assert_eq!(info.schema_name, "musicbrainz");
    // The mirror replicates hourly; a week means replication has stopped.
    assert!(
        (0..=7).contains(&info.age_days),
        "mirror last replicated {} days ago",
        info.age_days
    );
    assert!(
        info.snapshot_date.year() >= 2024 && info.snapshot_date.year() <= 2030,
        "snapshot year must be plausible: {:?}",
        info.snapshot_date
    );
}

/// Batched hydration is the only way route handlers may turn stored `rg_mbid`
/// values into something displayable, so it must agree with the discovery query
/// and honour the caller's ordering.
#[tokio::test]
async fn batched_hydration_agrees_and_preserves_order() {
    let mb = replica!();
    let groups = mb
        .label_release_groups(id(TWELFTH_ISLE), &TypeFilter::default())
        .await
        .expect("query");
    assert_eq!(groups.len(), 25);

    // Reversed, so passing the caller's order through is actually tested rather
    // than coincidentally satisfied by the database's own ordering.
    let mut ids: Vec<Uuid> = groups.iter().map(|g| g.mbid).collect();
    ids.reverse();

    let hydrated = mb.release_groups_by_mbids(&ids).await.expect("hydrate");
    assert_eq!(hydrated.len(), ids.len());
    assert_eq!(
        hydrated.iter().map(|g| g.mbid).collect::<Vec<_>>(),
        ids,
        "hydration must follow the caller's order"
    );

    for h in &hydrated {
        let original = groups
            .iter()
            .find(|g| g.mbid == h.mbid)
            .expect("same group");
        assert_eq!(h.title, original.title);
        assert_eq!(h.artist, original.artist);
        assert_eq!(
            h.first_year, original.first_year,
            "first_year must survive batched hydration, not silently go NULL"
        );
    }

    // An unknown MBID is simply absent, not an error.
    let unknown = Uuid::parse_str("00000000-0000-0000-0000-000000000000").unwrap();
    assert!(
        mb.release_groups_by_mbids(&[unknown])
            .await
            .unwrap()
            .is_empty()
    );
    assert!(mb.release_groups_by_mbids(&[]).await.unwrap().is_empty());
}

/// Artist watch: release groups where Boards of Canada is the lead credit.
/// Verified by hand in psql: 11 groups under the default filter (official_only,
/// exclude compilations/live/remix/DJ-mix). The count excludes 2 groups that
/// have no Official release and 3 compilation/live appearances.
#[tokio::test]
async fn artist_release_groups_match_hand_verified_count() {
    let mb = replica!();
    // MBID: 69158f97-4c07-4c4e-baf8-4e4ab1ed666e (Boards of Canada, the
    // primary one with 13 groups before official_only filtering)
    let artist = id("69158f97-4c07-4c4e-baf8-4e4ab1ed666e");
    let f = TypeFilter::default();
    let got = mb
        .artist_release_groups(artist, &f)
        .await
        .expect("artist query");
    assert_eq!(
        got.len(),
        11,
        "Boards of Canada release-group count under default filter"
    );
    assert!(
        got.iter().all(|g| g.primary_type.is_some()),
        "artist watch must exclude null-typed groups (inner join on primary type)"
    );
    assert!(
        got.iter()
            .all(|g| matches!(g.primary_type.as_deref(), Some("Album") | Some("EP"))),
        "only the requested primary types may appear"
    );
}

/// Without official_only the count rises, confirming the filter actually runs.
/// Verified in psql: 13 groups total, 11 with official_only=true.
#[tokio::test]
async fn artist_official_only_filter_actually_filters() {
    let mb = replica!();
    let artist = id("69158f97-4c07-4c4e-baf8-4e4ab1ed666e");

    let with_official = mb
        .artist_release_groups(artist, &TypeFilter::default())
        .await
        .expect("query")
        .len();

    let without_official = mb
        .artist_release_groups(
            artist,
            &TypeFilter {
                official_only: false,
                ..TypeFilter::default()
            },
        )
        .await
        .expect("query")
        .len();

    assert_eq!(with_official, 11);
    assert_eq!(without_official, 13);
    assert!(
        without_official > with_official,
        "disabling official_only must widen the list"
    );
}

#[tokio::test]
async fn null_typed_groups_are_excluded() {
    let mb = replica!();
    let got = mb
        .label_release_groups(id(CONSTELLATION_TATSU), &TypeFilter::default())
        .await
        .expect("query");
    // The parser compares `PrimaryType ?? string.Empty` against the allowed set,
    // so untyped groups never match. 13 of Constellation Tatsu's 135 groups are
    // untyped and must not appear.
    assert!(
        got.iter().all(|g| g.primary_type.is_some()),
        "null-typed release groups must be excluded"
    );
    assert!(
        got.iter()
            .all(|g| matches!(g.primary_type.as_deref(), Some("Album") | Some("EP"))),
        "only the requested primary types may appear"
    );
}
