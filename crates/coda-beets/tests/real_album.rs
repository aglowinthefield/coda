//! `BeetsLibrary::albums_for_release_group` against the real beets library.
//!
//! Fails when the library cannot be opened (see real_library.rs for why a
//! skip is worse); set CODA_SKIP_LIVE=1 on a machine that is not this one.
//! Values verified by direct SQL against library.db on 2026-10-25.

use coda_beets::BeetsLibrary;

/// Boards of Canada - Music Has the Right to Children, held as beets album
/// 3124: the US Matador CD (18 tracks, FLAC 16/44.1).
const MHTRTC: &str = "17d74d52-c92b-3b8d-9f87-218ab2d1c4a0";
const MATADOR_CD: &str = "6360f948-17d1-4135-a580-34dc200930d8";

fn library_path() -> std::path::PathBuf {
    dotenvy::dotenv().ok();
    std::env::var("CODA_BEETS_DB")
        .map(std::path::PathBuf::from)
        .unwrap_or_else(|_| {
            let home = std::env::var("HOME").unwrap_or_default();
            std::path::PathBuf::from(home).join(".config/beets/library.db")
        })
}

macro_rules! require_library {
    () => {{
        let path = library_path();
        match BeetsLibrary::open(&path).await {
            Ok(lib) => lib,
            Err(e) if std::env::var("CODA_SKIP_LIVE").is_ok_and(|v| v == "1") => {
                eprintln!(
                    "skipping (CODA_SKIP_LIVE): cannot open {}: {e}",
                    path.display()
                );
                return;
            }
            Err(e) => panic!("cannot open beets library at {}: {e}", path.display()),
        }
    }};
}

#[tokio::test]
async fn music_has_the_right_to_children_is_album_3124() {
    let lib = require_library!();
    let got = lib
        .albums_for_release_group(MHTRTC, &[])
        .await
        .expect("query");
    assert_eq!(got.len(), 1, "{got:?}");
    let a = &got[0];
    assert_eq!(a.id, 3124);
    assert_eq!(a.mb_albumid.as_deref(), Some(MATADOR_CD));
    assert_eq!(a.mb_releasegroupid.as_deref(), Some(MHTRTC));
    assert_eq!(a.albumartist, "Boards of Canada");
    assert_eq!(a.album, "Music Has the Right to Children");
    assert_eq!(
        a.path.as_deref(),
        Some("Boards of Canada/[1998] Music Has the Right to Children")
    );
    assert_eq!(a.track_count, 18);
    assert_eq!(a.formats, ["FLAC"]);
    assert_eq!(a.max_samplerate, Some(44100));
    assert_eq!(a.max_bitdepth, Some(16));
    assert!(a.min_bitrate.unwrap() > 300_000, "{:?}", a.min_bitrate);
}

/// The release-id rule finds the album with a release-group id that matches
/// nothing, which is the ~0.5% case it exists for.
#[tokio::test]
async fn release_id_alone_finds_it() {
    let lib = require_library!();
    let got = lib
        .albums_for_release_group("00000000-0000-0000-0000-000000000000", &[MATADOR_CD.into()])
        .await
        .expect("query");
    assert_eq!(got.iter().map(|a| a.id).collect::<Vec<_>>(), [3124]);
}
