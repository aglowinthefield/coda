//! Library-artist queries against the real beets library.
//!
//! Values verified with sqlite3 against the live library.db. Fails when the
//! library cannot be opened; set CODA_SKIP_LIVE=1 to skip deliberately.

use coda_beets::BeetsLibrary;

const BOARDS_OF_CANADA: &str = "69158f97-4c07-4c4e-baf8-4e4ab1ed666e";
/// Hi Scores: release group held by beets.
const HI_SCORES: &str = "7600e51e-065c-39d2-bd0e-556a968cce02";

fn library_path() -> std::path::PathBuf {
    dotenvy::dotenv().ok();
    std::env::var("CODA_BEETS_DB")
        .map(std::path::PathBuf::from)
        .unwrap_or_else(|_| {
            let home = std::env::var("HOME").unwrap_or_default();
            std::path::PathBuf::from(home).join(".config/beets/library.db")
        })
}

fn skip_live() -> bool {
    std::env::var("CODA_SKIP_LIVE").is_ok_and(|v| v == "1")
}

macro_rules! require_library {
    () => {{
        let path = library_path();
        match BeetsLibrary::open(&path).await {
            Ok(lib) => lib,
            Err(e) if skip_live() => {
                eprintln!(
                    "skipping (CODA_SKIP_LIVE): cannot open {}: {e}",
                    path.display()
                );
                return;
            }
            Err(e) => panic!(
                "cannot open beets library at {}: {e}\n\
                 Set CODA_BEETS_DB in .env, or CODA_SKIP_LIVE=1 to skip.",
                path.display()
            ),
        }
    }};
}

#[tokio::test]
async fn library_artists_filters_by_name_case_insensitively() {
    let lib = require_library!();
    let page = lib
        .library_artists(Some("boards of can"), 10, 0)
        .await
        .unwrap();
    let boc = page
        .artists
        .iter()
        .find(|a| a.mbid.as_deref() == Some(BOARDS_OF_CANADA))
        .expect("Boards of Canada in library");
    assert_eq!(boc.name, "Boards of Canada");
    assert_eq!(boc.sort_name.as_deref(), Some("Boards of Canada"));
    assert!(boc.album_count >= 10, "BoC album count {}", boc.album_count);
}

#[tokio::test]
async fn library_artists_pages_in_sort_order() {
    let lib = require_library!();
    let first = lib.library_artists(None, 50, 0).await.unwrap();
    let second = lib.library_artists(None, 50, 50).await.unwrap();
    assert_eq!(first.total, second.total);
    assert!(first.total > 100);
    let key = |a: &coda_beets::LibraryArtist| {
        a.sort_name
            .clone()
            .unwrap_or_else(|| a.name.clone())
            .to_lowercase()
    };
    assert!(key(&first.artists[49]) <= key(&second.artists[0]));
    assert_ne!(first.artists[49], second.artists[0]);
}

#[tokio::test]
async fn album_counts_cover_held_artists_only() {
    let lib = require_library!();
    let ids = vec![
        BOARDS_OF_CANADA.to_string(),
        "00000000-0000-0000-0000-000000000000".to_string(),
    ];
    let counts = lib.album_counts_by_artist(&ids).await.unwrap();
    assert!(counts[BOARDS_OF_CANADA] >= 10);
    assert!(!counts.contains_key("00000000-0000-0000-0000-000000000000"));
}

#[tokio::test]
async fn owned_ids_reports_the_matching_column() {
    let lib = require_library!();
    let held = lib
        .owned_ids(
            &[
                HI_SCORES.to_string(),
                "00000000-0000-0000-0000-000000000000".to_string(),
            ],
            &["87157533-e85c-4f00-b2fd-902bec5c859c".to_string()],
        )
        .await
        .unwrap();
    assert!(held.release_groups.contains(HI_SCORES));
    assert_eq!(held.release_groups.len(), 1);
    // Hi Scores' release as beets tagged it (mb_albumid).
    assert!(
        held.releases
            .contains("87157533-e85c-4f00-b2fd-902bec5c859c")
    );
}
