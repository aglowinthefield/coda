//! Ownership checks against the real beets library.
//!
//! This is M1's ownership acceptance criterion: true for known-owned release
//! groups, false for known-wanted ones. Fixtures were drawn from the live
//! databases on 2026-09-15 and each was verified by direct SQL before being
//! pasted here -- the negatives are confirmed absent from beets, not merely
//! assumed absent because Lidarr wanted them.
//!
//! Fails when the library cannot be opened: a skip reports success, so an
//! agent without the path would see a green suite that checked nothing. On a
//! machine that is not this one, set CODA_SKIP_LIVE=1.

use coda_beets::{BeetsLibrary, OwnedBy};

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

/// Release groups beets holds. Verified present via
/// `SELECT count(*) FROM albums WHERE mb_releasegroupid = ?` -> 1.
const OWNED: &[(&str, &str)] = &[
    (
        "17a32a41-081a-4765-a09f-0b6ac16b86f9",
        "Ted Lucas - Ted Lucas",
    ),
    (
        "878978b4-2a78-4c12-b217-bce760771af1",
        "Loris S. Sarid - Music for Tomato Plants",
    ),
    (
        "c51b977d-65f2-4cc6-b997-736939059244",
        "Robert Curgenven - SIRENE",
    ),
    (
        "6b620afe-09ed-4723-a511-4c3b18a55b21",
        "ROSALIA - Los angeles",
    ),
    (
        "939f3449-6792-350c-98a6-86f286a424ff",
        "Simeon ten Holt - Meandres",
    ),
    (
        "cfd605fe-e3e8-4806-afc2-99ffba320291",
        "Takashi Kokubo - FOREST",
    ),
    (
        "e0243657-01ef-3516-b9aa-03d417d6e944",
        "Boards of Canada - Twoism",
    ),
    (
        "e5aa4ec3-603a-41e8-a515-41a2b6d321ad",
        "deathbrain - Trauma Collider",
    ),
    (
        "0cd00faa-6162-45ec-8c76-7739aec851bc",
        "Rhucle - Wonderland",
    ),
    (
        "e2993de7-ec4c-4e99-878f-c9d7f0f1777e",
        "Saphileaum - Exploring Together",
    ),
    (
        "d8bc35db-3862-37d6-baad-31ab6617317f",
        "Ryuichi Sakamoto - Bricolages",
    ),
    (
        "d289b3e2-96fe-49e0-8887-e0e7d7378d4a",
        "Akira Ito - Hopi Prophecies",
    ),
    (
        "7d921c83-fd48-4599-8411-d90c5509a549",
        "Peter Michael Hamel - Hamel",
    ),
    (
        "0c192e53-6b2c-4ece-bea5-624a44f40274",
        "Money - Suicide Songs",
    ),
    ("729b0710-6f23-4893-87a5-b47c06f9c8f3", "MO - I'm alive"),
    (
        "68b6d354-6ec3-497f-a781-b93e01f071d1",
        "Todd Barton & Ursula K. Le Guin - Kesh",
    ),
    (
        "c2030bca-b125-43e1-a406-a0fe67c784d8",
        "Lana Del Rey - Ocean Blvd",
    ),
    (
        "2b9fe133-f4e3-450c-bee1-8572e1e31da0",
        "Croatian Amor & Varg - Body of Carbon",
    ),
    (
        "38df4e8b-450a-3ad7-b58e-5045c57348a0",
        "Terre Thaemlitz - Soil",
    ),
    (
        "bd2bb727-4f77-315a-863e-3aa19b4ce3fe",
        "Magnum - Fully Loaded",
    ),
];

/// Release groups Lidarr wants and beets does NOT hold. Each verified absent
/// via `mb_releasegroupid = ? OR mb_albumid = ?` -> 0. Note only 14 of ~2,219
/// wanted items are actually owned, so a naive sample could easily have caught
/// one; these were filtered.
const WANTED_NOT_OWNED: &[&str] = &[
    "8ca13564-8bb6-460f-b2e8-4a0ad19e6c91",
    "04adf6ac-5fc8-4195-abca-3631fdc38485",
    "f3c3b382-a338-45a4-95dc-291775f62b45",
    "a7b1d943-0f6c-484f-9fcb-af7006c83907",
    "a68c1667-23a2-4012-b2a9-82b9b7e2d0a4",
    "f8e3c56f-bcf7-4fc7-aa32-dfad35243990",
    "e1bc639a-3105-4ac4-afef-b1e29aef2a12",
    "4251b111-f845-43dc-9ca8-e701d196fa84",
    "abec216c-242d-47ba-9248-06387e4d3f7e",
    "ff1763b1-ca5b-493e-bbe3-bfa5f7da7042",
    "04f17a32-7eba-4e5c-9b9d-2c67febec746",
    "a4ee2a92-d1ac-48ac-a9ea-542835af0bac",
    // Replaced 5e3a087b (Henning Schmiedt - Schlafen) on 2026-10-25: it was
    // acquired, so it is owned now. This list drifts as the library grows.
    "fa7f41b9-d475-4ab3-950c-0737c3d28b36",
    "2380ee33-4ffc-4d3e-b57c-8bb493c2b89f",
    "27450be9-1312-4999-b30c-236d336f4526",
    "45e0a1f6-e6b0-416b-a564-1ced7f90ed8c",
    "d5dacd86-ecce-46c1-ba74-6ca9c807e28b",
    "35b7009d-8d76-4c92-a32c-85d72c0d3aee",
    "2401347e-6ca6-49b8-83db-203ccb05cac0",
    "f02da3ff-1424-4b25-a055-802ddccd2259",
];

#[tokio::test]
async fn opens_a_real_library() {
    let lib = require_library!();
    let n = lib.album_count().await.expect("count albums");
    // Measured 20,516. A far smaller number means we opened the wrong file or
    // an empty one -- which would report "own nothing" and flood the wanted list.
    assert!(n > 20_000, "expected a full library, got {n} albums");
}

#[tokio::test]
async fn reports_owned_release_groups() {
    let lib = require_library!();
    for (mbid, label) in OWNED {
        let got = lib.owns_release_group(mbid, &[]).await.expect("query");
        assert_eq!(
            got,
            Some(OwnedBy::ReleaseGroup),
            "should own {label} ({mbid})"
        );
    }
}

#[tokio::test]
async fn reports_wanted_release_groups_as_not_owned() {
    let lib = require_library!();
    for mbid in WANTED_NOT_OWNED {
        let got = lib.owns_release_group(mbid, &[]).await.expect("query");
        assert_eq!(got, None, "should NOT own {mbid}");
    }
}

/// The batched list-view check must agree exactly with the per-item check.
///
/// A divergence here would show up as a wanted list quietly disagreeing with
/// itself -- items shown as wanted that the grab path then refuses as owned.
#[tokio::test]
async fn batched_ownership_agrees_with_single_lookup() {
    let lib = require_library!();

    let owned: Vec<String> = OWNED.iter().map(|(m, _)| m.to_string()).collect();
    let wanted: Vec<String> = WANTED_NOT_OWNED.iter().map(|m| m.to_string()).collect();
    let mut all = owned.clone();
    all.extend(wanted.clone());

    let set = lib.owned_release_groups(&all).await.expect("batched query");

    for mbid in &owned {
        assert!(
            set.contains(mbid),
            "batched check must report {mbid} as owned"
        );
        assert!(
            lib.owns_release_group(mbid, &[]).await.unwrap().is_some(),
            "and the single check must agree"
        );
    }
    for mbid in &wanted {
        assert!(
            !set.contains(mbid),
            "batched check must not report {mbid} as owned"
        );
        assert!(lib.owns_release_group(mbid, &[]).await.unwrap().is_none());
    }
    assert_eq!(set.len(), owned.len());
    assert!(lib.owned_release_groups(&[]).await.unwrap().is_empty());
}

/// beets stores the MB *release* id in `mb_albumid`, so a release group we do
/// not match directly can still be owned via one of its releases. Pairs an
/// unowned release-group id with a release id beets does hold.
#[tokio::test]
async fn falls_back_to_release_level_match() {
    let lib = require_library!();
    let pool = raw_pool().await;

    let release: String = sqlx::query_scalar(
        "SELECT mb_albumid FROM albums \
         WHERE mb_albumid IS NOT NULL AND mb_albumid <> '' LIMIT 1",
    )
    .fetch_one(&pool)
    .await
    .expect("a release id");

    let unowned_rg = WANTED_NOT_OWNED[0];
    let got = lib
        .owns_release_group(unowned_rg, std::slice::from_ref(&release))
        .await
        .expect("query");
    assert_eq!(got, Some(OwnedBy::Release(release)));
}

/// The ~0.5% of albums (99 of 20,516) carrying no MBID at all are reachable
/// only by normalised name. Self-fixtures from the live data via raw SQL.
#[tokio::test]
async fn name_fallback_finds_mbid_less_albums() {
    let lib = require_library!();
    let pool = raw_pool().await;

    let row: Option<(String, String)> = sqlx::query_as(
        "SELECT albumartist, album FROM albums \
         WHERE (mb_albumid IS NULL OR mb_albumid = '') \
           AND albumartist <> '' AND album <> '' LIMIT 1",
    )
    .fetch_optional(&pool)
    .await
    .expect("query");

    let Some((artist, album)) = row else {
        eprintln!("skipping: no MBID-less albums in this library");
        return;
    };

    let got = lib.owns_by_name(&artist, &album).await.expect("query");
    assert!(
        matches!(got, Some(OwnedBy::Name { .. })),
        "should find {artist} - {album} by name, got {got:?}"
    );

    let absent = lib
        .owns_by_name("definitely not a real artist 8f3a", "nor a real album")
        .await
        .expect("query");
    assert_eq!(absent, None);
}

async fn raw_pool() -> sqlx::SqlitePool {
    let opts = sqlx::sqlite::SqliteConnectOptions::new()
        .filename(library_path())
        .read_only(true);
    sqlx::SqlitePool::connect_with(opts)
        .await
        .expect("open library")
}
