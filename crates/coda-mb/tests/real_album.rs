//! `MbReplica::album` and `release_tracks` against the live replica.
//!
//! Fails when the replica is unreachable or empty; set CODA_SKIP_LIVE=1 to
//! skip deliberately (see real_replica.rs for why a silent skip is worse).
//! Values verified by direct SQL against mb_20261024.

use coda_mb::{MbReplica, ReleaseLabel};
use uuid::Uuid;

const MHTRTC: &str = "17d74d52-c92b-3b8d-9f87-218ab2d1c4a0";
const BOC: &str = "69158f97-4c07-4c4e-baf8-4e4ab1ed666e";
/// Warp/Skam UK CD, 1998-04-20: the earliest Official release, lowest row id.
const WARPCD55: &str = "c77121b6-4552-3127-9f19-685a7f8f090f";
/// UK 2×12" vinyl, same day.
const WARPLP55: &str = "3fdcf49c-e297-4c21-880d-dba4c40d98dd";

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
            Err(e) if std::env::var("CODA_SKIP_LIVE").is_ok_and(|v| v == "1") => {
                eprintln!("skipping (CODA_SKIP_LIVE): MusicBrainz replica unreachable: {e}");
                return;
            }
            Err(e) => panic!("MusicBrainz replica unreachable: {e}"),
        }
    };
}

fn id(s: &str) -> Uuid {
    Uuid::parse_str(s).expect("valid mbid")
}

#[tokio::test]
async fn music_has_the_right_to_children_header_and_releases() {
    let mb = replica!();
    let a = mb
        .album(id(MHTRTC))
        .await
        .expect("query")
        .expect("MHTRTC is in the replica");

    assert_eq!(a.title, "Music Has the Right to Children");
    assert_eq!(a.artist_credit, "Boards of Canada");
    assert_eq!(a.artists.len(), 1);
    assert_eq!(a.artists[0].mbid, id(BOC));
    assert_eq!(a.artists[0].name, "Boards of Canada");
    assert_eq!(a.artists[0].credited_as, "Boards of Canada");
    assert_eq!(a.artists[0].join_phrase, "");
    assert_eq!(a.primary_type.as_deref(), Some("Album"));
    assert!(a.secondary_types.is_empty(), "{:?}", a.secondary_types);
    assert_eq!(a.first_year, Some(1998));

    // Date order: the 1998-04-20 UK CD opens the list.
    let first = &a.releases[0];
    assert_eq!(first.mbid, id(WARPCD55));
    assert_eq!(first.status.as_deref(), Some("Official"));
    assert_eq!(first.country.as_deref(), Some("GB"));
    assert_eq!(first.date.as_deref(), Some("1998-04-20"));
    assert_eq!(first.format_summary().as_deref(), Some("CD"));
    assert_eq!(first.track_count, Some(17));
    let catnos: Vec<_> = first
        .labels
        .iter()
        .map(|l| (l.name.as_deref(), l.catalog_number.as_deref()))
        .collect();
    assert_eq!(
        catnos,
        [
            (Some("Warp"), Some("WARPCD55")),
            (Some("Skam"), Some("SKALD1"))
        ]
    );
    assert!(first.labels.iter().all(|l| l.mbid.is_some()));

    let vinyl = a
        .releases
        .iter()
        .find(|r| r.mbid == id(WARPLP55))
        .expect("UK vinyl present");
    assert_eq!(vinyl.format_summary().as_deref(), Some("2×12\" Vinyl"));

    // The US Matador CD carries the 18th track, "Happy Cycling".
    let matador = a
        .releases
        .iter()
        .find(|r| {
            r.labels
                .iter()
                .any(|l| l.catalog_number.as_deref() == Some("OLE 299-2"))
        })
        .expect("Matador CD present");
    assert_eq!(matador.date.as_deref(), Some("1998-08-20"));
    assert_eq!(matador.track_count, Some(18));
    assert!(matches!(
        &matador.labels[..],
        [ReleaseLabel { name: Some(n), .. }] if n == "Matador"
    ));

    // Every date is non-decreasing (undated would sort last).
    let dates: Vec<_> = a.releases.iter().filter_map(|r| r.date.clone()).collect();
    assert!(
        dates.windows(2).all(|w| w[0][..4] <= w[1][..4]),
        "{dates:?}"
    );

    assert_eq!(a.representative_release().unwrap().mbid, id(WARPCD55));
}

#[tokio::test]
async fn representative_release_matches_match_subject_order() {
    let mb = replica!();
    let a = mb.album(id(MHTRTC)).await.unwrap().unwrap();
    let s = mb.match_subject(id(MHTRTC)).await.unwrap().unwrap();
    assert_eq!(
        a.representative_release().unwrap().mbid,
        s.releases[0].release_mbid
    );
}

#[tokio::test]
async fn warpcd55_tracklist() {
    let mb = replica!();
    let t = mb.release_tracks(id(WARPCD55)).await.expect("query");
    assert_eq!(t.len(), 17);
    let first = &t[0];
    assert_eq!(
        (first.medium, first.position, first.number.as_str()),
        (1, 1, "1")
    );
    assert_eq!(first.medium_format, "CD");
    assert_eq!(first.title, "Wildlife Analysis");
    assert_eq!(first.length_ms, Some(77_426));
    assert_eq!(first.artist_credit, "Boards of Canada");
    let roygbiv = &t[9];
    assert_eq!(roygbiv.title, "Roygbiv");
    assert_eq!(roygbiv.length_ms, Some(151_360));
    assert_eq!(t[16].title, "One Very Important Thought");
}

#[tokio::test]
async fn unknown_group_and_release_are_empty() {
    let mb = replica!();
    assert!(mb.album(Uuid::nil()).await.unwrap().is_none());
    assert!(mb.release_tracks(Uuid::nil()).await.unwrap().is_empty());
}
