//! Label-page queries against the live MusicBrainz replica.
//!
//! The label page lists every group and applies the watch's filter in Rust,
//! so the test that matters is that the Rust filter picks exactly the groups
//! discovery's `LABEL_SQL` picks. Fails when the replica is unreachable; set
//! CODA_SKIP_LIVE=1 to skip deliberately.

use std::collections::BTreeSet;

use coda_mb::{MbReplica, TypeFilter};
use uuid::Uuid;

const WARP: &str = "46f0f4cd-8aab-4b33-b698-f459faf64190";
const MUSIC_FROM_MEMORY: &str = "ad86a666-43d7-41b8-8328-8b2b3497a781";
const POSH_ISOLATION: &str = "363bb584-238a-4011-8898-73cea8115c5c";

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

/// For each label and filter, the label page's in-filter rows are exactly
/// the groups discovery wants, so the page never shows a switch discovery
/// disagrees with.
#[tokio::test]
async fn page_filter_matches_discovery() {
    let mb = replica!();
    let mfm_own = TypeFilter::from_fork_enums(&[0, 1], &[1, 4]);
    let cases = [
        (MUSIC_FROM_MEMORY, TypeFilter::default(), 53),
        (MUSIC_FROM_MEMORY, mfm_own, 68),
        (POSH_ISOLATION, TypeFilter::default(), 145),
        (WARP, TypeFilter::default(), 0),
    ];
    for (label, filter, expected) in cases {
        let discovery: BTreeSet<Uuid> = mb
            .label_release_groups(id(label), &filter)
            .await
            .unwrap()
            .into_iter()
            .map(|g| g.mbid)
            .collect();
        let page = mb.label_all_release_groups(id(label), 5000).await.unwrap();
        assert_eq!(page.groups.len() as i64, page.total, "{label} not capped");
        let shown: BTreeSet<Uuid> = page
            .groups
            .iter()
            .filter(|g| filter.accepts_label(g))
            .map(|g| g.group.mbid)
            .collect();
        // Floors from mb_20261024; the live mirror only adds to them.
        if expected > 0 {
            assert!(
                discovery.len() >= expected,
                "{label} discovery count {} below {expected}",
                discovery.len()
            );
        }
        assert_eq!(shown, discovery, "{label}: page filter vs LABEL_SQL");
    }
}

#[tokio::test]
async fn release_groups_are_newest_first_and_the_cap_reports_the_total() {
    let mb = replica!();
    let all = mb.label_all_release_groups(id(WARP), 5000).await.unwrap();
    let cut = mb.label_all_release_groups(id(WARP), 5).await.unwrap();
    assert!(all.total > 1000, "Warp has over a thousand groups");
    assert_eq!(cut.total, all.total);
    assert_eq!(cut.groups, all.groups[..5]);
    let years: Vec<i32> = all
        .groups
        .iter()
        .filter_map(|g| g.group.first_year)
        .collect();
    assert!(years.windows(2).all(|w| w[0] >= w[1]), "newest first");
    // Music Has the Right to Children is on Warp, credited to Boards of Canada.
    let mhtrtc = all
        .groups
        .iter()
        .find(|g| g.group.mbid == id("17d74d52-c92b-3b8d-9f87-218ab2d1c4a0"))
        .expect("MHTRTC on Warp");
    assert_eq!(mhtrtc.artist, "Boards of Canada");
    assert_eq!(
        mhtrtc.artist_mbid,
        Some(id("69158f97-4c07-4c4e-baf8-4e4ab1ed666e"))
    );
    assert!(!mhtrtc.various_artists);
    assert_eq!(mhtrtc.group.first_year, Some(1998));
    assert!(mhtrtc.group.has_official_release);
    assert!(!mhtrtc.group.release_mbids.is_empty());
}

#[tokio::test]
async fn search_puts_the_busier_exact_match_first() {
    let mb = replica!();
    let hits = mb.search_labels("warp", 10).await.unwrap();
    assert_eq!(hits[0].mbid, id(WARP));
    assert_eq!(
        hits[0].disambiguation.as_deref(),
        Some("UK independent label")
    );
    assert!(hits[..2].iter().all(|h| h.name == "Warp"));
    assert!(hits[0].release_count > hits[1].release_count);
    assert!(mb.search_labels("  ", 10).await.unwrap().is_empty());
    // `%` is literal, not a wildcard.
    assert!(
        mb.search_labels("%", 10)
            .await
            .unwrap()
            .iter()
            .all(|h| h.name.contains('%'))
    );
}

#[tokio::test]
async fn label_info_reads_the_header_and_misses_cleanly() {
    let mb = replica!();
    let warp = mb.label_info(id(WARP)).await.unwrap().expect("Warp");
    assert_eq!(warp.name, "Warp");
    assert_eq!(warp.area.as_deref(), Some("United Kingdom"));
    assert_eq!(warp.begin_year, Some(1989));
    assert!(warp.release_count > 1000);
    assert!(mb.label_info(Uuid::nil()).await.unwrap().is_none());
}

/// The batched query behind the watched-labels list agrees with the
/// single-label page query on every group and its filter inputs.
#[tokio::test]
async fn batched_groups_match_the_page_query() {
    let mb = replica!();
    let labels = [id(MUSIC_FROM_MEMORY), id(POSH_ISOLATION)];
    let mut batched = mb.labels_release_groups(&labels).await.unwrap();
    for label in labels {
        let page = mb.label_all_release_groups(label, 5000).await.unwrap();
        let mut got = batched.remove(&label).expect("label in batch");
        got.sort_by_key(|g| g.group.mbid);
        let mut want = page.groups;
        want.sort_by_key(|g| g.group.mbid);
        assert_eq!(got.len(), want.len(), "{label}");
        for (g, w) in got.iter().zip(&want) {
            assert_eq!(g.group.mbid, w.group.mbid);
            assert_eq!(g.group.primary_type, w.group.primary_type);
            assert_eq!(g.group.secondary_types, w.group.secondary_types);
            assert_eq!(g.group.has_official_release, w.group.has_official_release);
            assert_eq!(g.various_artists, w.various_artists);
            assert_eq!(g.artist, w.artist);
            let (mut a, mut b) = (g.group.release_mbids.clone(), w.group.release_mbids.clone());
            a.sort();
            b.sort();
            assert_eq!(a, b);
        }
    }
    assert!(batched.is_empty());
}

/// The mirror is C-collated, where ILIKE folds ASCII only: typed in lower
/// case, "échos singuliers" must still find Échos Singuliers.
#[tokio::test]
async fn search_folds_non_ascii_case() {
    let mb = replica!();
    let hits = mb.search_labels("échos singuliers", 5).await.unwrap();
    assert_eq!(hits[0].mbid, id("caa4eb80-a077-4ba4-ad27-04e14cc03e19"));
    assert_eq!(hits[0].name, "Échos Singuliers");
}
