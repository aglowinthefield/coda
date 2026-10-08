//! Precision@1 test against the golden fixture set.
//!
//! Loads every file from `tests/fixtures/golden/`, groups each search response
//! into `(username, folder)` candidates, runs the scorer, and checks whether
//! the top-ranked candidate matches the annotated `correct` folder.
//!
//! Failing threshold (0 % currently): precision@1 must be ≥ this value.
//! Raise it in an M3 card once the real scorer is wired in.
//! MEASURED: stub scorer (always 0.0) gives the baseline shown in the output.

use std::path::Path;

use coda_slskd::grouper::{CandidateFolder, group_candidates};
use coda_slskd::types::GoldenFixture;

/// Stub scorer.  Returns the same score for every candidate so results
/// depend only on iteration order.  Replace with the real scorer in M3.
fn score_stub(_candidate: &CandidateFolder, _rg_mbid: &str) -> f64 {
    0.0
}

/// Top-ranked candidate from `candidates` according to `scorer`.
///
/// Tie-breaks deterministically (alphabetical by username then folder) so the
/// baseline precision@1 is reproducible and does not change between runs.
fn top_candidate<'a>(
    candidates: &'a [CandidateFolder],
    rg_mbid: &str,
) -> Option<&'a CandidateFolder> {
    candidates.iter().max_by(|a, b| {
        score_stub(a, rg_mbid)
            .partial_cmp(&score_stub(b, rg_mbid))
            .unwrap_or(std::cmp::Ordering::Equal)
            // Stable tie-break so the baseline is reproducible.
            .then_with(|| {
                a.username
                    .cmp(&b.username)
                    .then_with(|| a.folder.cmp(&b.folder))
                    .reverse() // descending
            })
    })
}

fn load_fixtures(dir: &Path) -> Vec<GoldenFixture> {
    let mut fixtures = Vec::new();
    let mut entries: Vec<_> = std::fs::read_dir(dir)
        .expect("fixtures/golden dir must exist")
        .filter_map(|e| e.ok())
        .filter(|e| e.path().extension().and_then(|s| s.to_str()) == Some("json"))
        .collect();
    entries.sort_by_key(|e| e.path());

    for entry in entries {
        let path = entry.path();
        let raw = std::fs::read_to_string(&path)
            .unwrap_or_else(|e| panic!("read {}: {e}", path.display()));
        let fixture: GoldenFixture =
            serde_json::from_str(&raw).unwrap_or_else(|e| panic!("parse {}: {e}", path.display()));
        fixtures.push(fixture);
    }
    fixtures
}

#[test]
fn precision_at_1_golden_50() {
    // Locate the fixtures directory relative to this source file.
    let fixtures_dir = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("tests")
        .join("fixtures")
        .join("golden");

    let fixtures = load_fixtures(&fixtures_dir);
    assert_eq!(
        fixtures.len(),
        50,
        "golden set must contain exactly 50 fixtures; found {}",
        fixtures.len()
    );

    let mut hits = 0usize;
    let mut misses = Vec::<String>::new();

    for fixture in &fixtures {
        // Group all files from all peer responses into candidate folders.
        let candidates = group_candidates(&fixture.responses);

        assert!(
            !candidates.is_empty(),
            "fixture {} ({} - {}) produced zero candidates",
            fixture.rg_mbid,
            fixture.artist,
            fixture.album,
        );

        // Verify the annotated correct folder is in the candidate set.
        let correct_in_set = candidates
            .iter()
            .any(|c| c.username == fixture.correct.username && c.folder == fixture.correct.folder);
        assert!(
            correct_in_set,
            "correct folder '{}' by '{}' not in candidates for {} ({} - {})",
            fixture.correct.folder,
            fixture.correct.username,
            fixture.rg_mbid,
            fixture.artist,
            fixture.album,
        );

        // Score and pick the top candidate.
        let top = top_candidate(&candidates, &fixture.rg_mbid).expect("non-empty set");

        if top.username == fixture.correct.username && top.folder == fixture.correct.folder {
            hits += 1;
        } else {
            misses.push(format!(
                "  {} - {} : picked '{}' by '{}', wanted '{}' by '{}'",
                fixture.artist,
                fixture.album,
                top.folder,
                top.username,
                fixture.correct.folder,
                fixture.correct.username,
            ));
        }
    }

    let total = fixtures.len();
    let precision = hits as f64 / total as f64 * 100.0;

    // Print the result unconditionally so it appears in `cargo test -- --nocapture`.
    println!("\nprecision@1: {hits}/{total} = {precision:.1}% (stub scorer)");
    if !misses.is_empty() {
        println!("misses ({}):", misses.len());
        for m in &misses {
            println!("{m}");
        }
    }

    // Threshold: 0 % with the stub scorer.  Raise this in an M3 card once the
    // real duration-vector scorer is wired in.
    const THRESHOLD: f64 = 0.0;
    assert!(
        precision >= THRESHOLD,
        "precision@1 {precision:.1}% is below threshold {THRESHOLD:.1}%"
    );
}
