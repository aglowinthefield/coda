//! `MbReplica::match_subject` against the live replica.
//!
//! Fails when the replica is unreachable or empty; set CODA_SKIP_LIVE=1 to
//! skip deliberately (see real_replica.rs for why a silent skip is worse).

use coda_mb::{MbReplica, max_track_count, min_track_count, search_ladder};
use uuid::Uuid;

const OK_COMPUTER: &str = "b1392450-e666-3926-a536-22c65f834433";
const RADIOHEAD: &str = "a74b1b7f-71a5-4011-9441-d0b5e4122711";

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
async fn ok_computer_subject_carries_credit_and_tracklists() {
    let mb = replica!();
    let s = mb
        .match_subject(id(OK_COMPUTER))
        .await
        .expect("query")
        .expect("OK Computer is in the replica");

    assert_eq!(s.rg_mbid, id(OK_COMPUTER));
    assert_eq!(s.title, "OK Computer");
    assert_eq!(s.artist_credit, "Radiohead");
    assert_eq!(s.artist_mbids, [id(RADIOHEAD)]);
    assert!(s.aliases.iter().all(|a| a.artist_mbid == id(RADIOHEAD)));

    // Official releases sort first, and the earliest is the 1997 original.
    let first = &s.releases[0];
    assert_eq!(first.status.as_deref(), Some("Official"));
    assert_eq!(first.date.as_deref().map(|d| &d[..4]), Some("1997"));
    assert_eq!(first.formats.len(), first.media.len());

    // The standard 12-track pressing, every length known and plausible (the
    // shortest track, "Fitter Happier", is ~1:57; the longest ~6:24).
    let twelve = s
        .releases
        .iter()
        .find(|r| {
            r.media.len() == 1 && r.media[0].len() == 12 && r.media[0].iter().all(Option::is_some)
        })
        .expect("a single-medium 12-track release with lengths");
    assert!(
        twelve.media[0]
            .iter()
            .all(|l| (100_000..400_000).contains(&l.unwrap()))
    );

    // Not == 12: promos and singles-as-releases may sit in the group too.
    assert!(min_track_count(&s) <= Some(12));
    assert!(max_track_count(&s) > Some(12), "deluxe editions add tracks");
    assert_eq!(search_ladder(&s), ["Radiohead OK Computer", "OK Computer"]);
}

#[tokio::test]
async fn unknown_release_group_is_none() {
    let mb = replica!();
    assert_eq!(mb.match_subject(Uuid::nil()).await.expect("query"), None);
}
