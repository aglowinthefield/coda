//! Artist search and artist-page queries against the live MusicBrainz replica.
//!
//! Expected values were checked by hand in psql. Fails when the replica is
//! unreachable; set CODA_SKIP_LIVE=1 to skip deliberately.

use coda_mb::{MbReplica, TypeFilter};
use uuid::Uuid;

const BOARDS_OF_CANADA: &str = "69158f97-4c07-4c4e-baf8-4e4ab1ed666e";
const MHTRTC: &str = "17d74d52-c92b-3b8d-9f87-218ab2d1c4a0";
const GEOGADDI: &str = "8183834a-6c8a-39ef-a7bc-a82f79b929e9";
const HI_SCORES: &str = "7600e51e-065c-39d2-bd0e-556a968cce02";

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

#[tokio::test]
async fn exact_name_ranks_first() {
    let mb = replica!();
    let hits = mb.search_artists("Boards of Canada", 5).await.unwrap();
    let top = &hits[0];
    assert_eq!(top.mbid, id(BOARDS_OF_CANADA));
    assert_eq!(top.name, "Boards of Canada");
    assert_eq!(top.artist_type.as_deref(), Some("Group"));
    assert_eq!(top.area.as_deref(), Some("United Kingdom"));
    assert_eq!(top.begin_year, Some(1986));
}

#[tokio::test]
async fn common_word_search_keeps_exact_matches_first() {
    let mb = replica!();
    let hits = mb.search_artists("the", 5).await.unwrap();
    assert_eq!(hits[0].name.to_lowercase(), "the");
    let hits = mb.search_artists("the the", 5).await.unwrap();
    assert_eq!(hits[0].mbid, id("a7409219-a681-4072-adb2-5285106ce6f2"));
    assert_eq!(hits[0].name, "The The");
}

#[tokio::test]
async fn search_is_case_insensitive() {
    let mb = replica!();
    let hits = mb.search_artists("boards of canada", 5).await.unwrap();
    assert_eq!(hits[0].mbid, id(BOARDS_OF_CANADA));
}

#[tokio::test]
async fn cjk_name_and_latin_alias_both_find_faye_wong() {
    let mb = replica!();
    let cjk = mb.search_artists("王菲", 5).await.unwrap();
    assert_eq!(cjk[0].name, "王菲");
    let latin = mb.search_artists("Faye Wong", 5).await.unwrap();
    assert_eq!(
        latin[0].mbid, cjk[0].mbid,
        "the alias must reach the same artist as the native name"
    );
}

/// The mirror's database is C-collated, where lower() and ILIKE fold ASCII
/// only. Typed lowercase, and without the accent, these must still land.
#[tokio::test]
async fn search_folds_non_ascii_case_and_accents() {
    let mb = replica!();
    let hits = mb.search_artists("ólafur arnalds", 5).await.unwrap();
    assert_eq!(hits[0].mbid, id("6655955b-1c1e-4bcb-84e4-81bcd9efab30"));
    assert_eq!(hits[0].name, "Ólafur Arnalds");
    let hits = mb.search_artists("sigur ros", 5).await.unwrap();
    assert_eq!(hits[0].mbid, id("f6f2326f-6b25-4170-b89d-e235b25508e8"));
    assert_eq!(hits[0].name, "Sigur Rós");
}

/// pg_trgm finds no trigrams in CJK under C, so CJK reaches a name through
/// the exact and prefix branches. Both must hold.
#[tokio::test]
async fn cjk_full_name_and_prefix_find_the_artist() {
    let mb = replica!();
    const SUZUKI_AKIO: &str = "71e2ac3d-21b1-447c-8482-09a1ad666f4b";
    let full = mb.search_artists("鈴木昭男", 5).await.unwrap();
    assert_eq!(full[0].mbid, id(SUZUKI_AKIO));
    // "鈴木" alone prefixes 637 names, past the branch's cap of 200.
    let prefix = mb.search_artists("鈴木昭", 5).await.unwrap();
    assert!(
        prefix.iter().any(|a| a.mbid == id(SUZUKI_AKIO)),
        "{:?}",
        prefix.iter().map(|a| &a.name).collect::<Vec<_>>()
    );
}

#[tokio::test]
async fn empty_query_returns_nothing() {
    let mb = replica!();
    assert!(mb.search_artists("   ", 5).await.unwrap().is_empty());
}

#[tokio::test]
async fn artist_info_reads_the_header_and_misses_cleanly() {
    let mb = replica!();
    let a = mb
        .artist_info(id(BOARDS_OF_CANADA))
        .await
        .unwrap()
        .expect("BoC in replica");
    assert_eq!(a.sort_name, "Boards of Canada");
    assert_eq!(a.artist_type.as_deref(), Some("Group"));
    assert!(mb.artist_info(Uuid::nil()).await.unwrap().is_none());
}

#[tokio::test]
async fn all_release_groups_are_unfiltered_with_years_and_releases() {
    let mb = replica!();
    let page = mb
        .artist_all_release_groups(id(BOARDS_OF_CANADA), 2000)
        .await
        .unwrap();
    assert_eq!(page.total, page.groups.len() as i64);
    let groups = page.groups;
    let find = |m: &str| {
        groups
            .iter()
            .find(|g| g.mbid == id(m))
            .unwrap_or_else(|| panic!("{m} missing"))
    };

    let mhtrtc = find(MHTRTC);
    assert_eq!(mhtrtc.title, "Music Has the Right to Children");
    assert_eq!(mhtrtc.primary_type.as_deref(), Some("Album"));
    assert_eq!(mhtrtc.first_year, Some(1998));
    assert!(!mhtrtc.release_mbids.is_empty());
    assert!(TypeFilter::default().accepts(mhtrtc));

    assert_eq!(find(GEOGADDI).first_year, Some(2002));
    let hi_scores = find(HI_SCORES);
    assert_eq!(hi_scores.primary_type.as_deref(), Some("EP"));

    // Unfiltered: a group the default filter rejects is still listed.
    assert!(
        groups.iter().any(|g| !TypeFilter::default().accepts(g)),
        "expected compilations/singles/live groups the default filter rejects"
    );
}

/// The cap keeps the oldest groups, in the same order as the uncapped list,
/// and `total` still counts every group.
#[tokio::test]
async fn release_groups_cap_keeps_the_oldest_and_reports_the_total() {
    let mb = replica!();
    let all = mb
        .artist_all_release_groups(id(BOARDS_OF_CANADA), 2000)
        .await
        .unwrap();
    let cut = mb
        .artist_all_release_groups(id(BOARDS_OF_CANADA), 3)
        .await
        .unwrap();
    assert_eq!(cut.total, all.total);
    assert_eq!(cut.groups, all.groups[..3]);
    // Oldest first: BoC's earliest groups predate Music Has the Right to
    // Children (1998).
    assert!(cut.groups.iter().all(|g| g.first_year.unwrap() < 1998));
}

/// Boards of Canada's newest group in mb_20261024 is Inferno, first released
/// 2026-05-28 (checked in psql against release_country). Later imports can
/// only move it forward. An artist the table has never heard of is absent.
#[tokio::test]
async fn artist_latest_release_reads_the_derived_table() {
    let mb = replica!();
    let unknown = id("00000000-0000-4000-8000-000000000000");
    let got = mb
        .artist_latest_releases(&[id(BOARDS_OF_CANADA), unknown])
        .await
        .unwrap();
    assert!(got[&id(BOARDS_OF_CANADA)] >= 20_260_528, "{got:?}");
    assert!(!got.contains_key(&unknown));
    assert!(mb.artist_latest_releases(&[]).await.unwrap().is_empty());
}
