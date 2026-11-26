//! Score card: rates one candidate folder against a wanted release group.
//!
//! A breakdown, never a boolean (plan §Stage 4 "Score card").  Six components
//! each record a value and a reason, accepted candidates included, so the UI
//! can always answer "why this one".  The only hard rejections are
//! structural: no audio, a track count outside every release's, or durations
//! that fit no release at all.  Missing data never rejects; the component is
//! marked `insufficient_data` and its weight is shared among the others.
//!
//! The inputs are plain structs so this crate stays independent of coda-mb;
//! the orchestrator maps MB rows into `MatchTarget`.

use serde::{Deserialize, Serialize};
use unicode_normalization::UnicodeNormalization;

use crate::grouper::CandidateFolder;
use crate::types::SlskdFile;

// Durations dominate: they are the one signal a mislabelled folder cannot
// fake.  Peer health and title are tie-breakers.
const W_DURATION: f64 = 0.55;
const W_TRACK_COUNT: f64 = 0.10;
const W_FORMAT: f64 = 0.15;
const W_PEER: f64 = 0.10;
const W_TITLE: f64 = 0.10;
/// Subtracted per wrong-version token, after the weighted average.  A weight
/// inside the average would let a live recording with plausible durations
/// still clear the floor.
const NEGATIVE_TOKEN_PENALTY: f64 = 0.25;
const MAX_NEGATIVE_PENALTY: f64 = 0.5;

/// Wrong-version tokens, from yoink's WRONG_VERSION_TOKENS
/// (docs/salvage/yoink-token-lists.txt) plus `radio` from the plan.  yoink's
/// `cover` is left out: in folder names it is far more often the artwork
/// ("[FLAC+Covers]", "with covers") than a cover version, and a covers album
/// by another artist is caught by `tribute` or fails the durations anyway.
const NEGATIVE_TOKENS: &[&str] = &[
    "8d",
    "acapella",
    "acoustic",
    "bootleg",
    "demo",
    "instrumental",
    "karaoke",
    "live",
    "mashup",
    "medley",
    "megamix",
    "nightcore",
    "radio",
    "remix",
    "reverb",
    "slowed",
    "sped",
    "tribute",
    "unplugged",
];

// ─────────────────────────── Inputs ─────────────────────────────────────────

/// The wanted release group, as MB describes it.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct MatchTarget {
    pub artist: String,
    /// Release-group title.
    pub title: String,
    pub releases: Vec<TargetRelease>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TargetRelease {
    pub release_mbid: String,
    pub title: String,
    pub formats: Vec<String>,
    /// Per medium, per track: length in ms, `None` when MB has no length.
    pub media: Vec<Vec<Option<u32>>>,
}

#[derive(Debug, Clone)]
pub struct ScoreConfig {
    pub auto_grab_floor: f64,
    /// Max |file − MB| for a track to count as matched.
    pub duration_tolerance_s: f64,
    /// A release with more than this share of NULL lengths is not evidence.
    pub max_missing_length_ratio: f64,
    /// Jaro-Winkler similarity at which a folder name counts as the album.
    pub title_floor: f64,
}

impl Default for ScoreConfig {
    fn default() -> Self {
        Self {
            auto_grab_floor: 0.80,
            duration_tolerance_s: 5.0,
            max_missing_length_ratio: 0.30,
            title_floor: 0.87,
        }
    }
}

// ─────────────────────────── Outputs ────────────────────────────────────────

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ComponentName {
    Duration,
    TrackCount,
    Format,
    PeerHealth,
    Title,
    NegativeTokens,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ComponentStatus {
    Ok,
    InsufficientData,
}

/// One score component.  For the weighted components `value` is in 0..=1
/// and `weight` is the effective weight after redistributing the share of
/// `insufficient_data` components (0 for those), so `value * weight` is the
/// contribution.  `negative_tokens` is the exception: weight 1, value ≤ 0,
/// added directly.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Component {
    pub name: ComponentName,
    pub value: f64,
    pub weight: f64,
    pub status: ComponentStatus,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Reason {
    /// Stable snake_case code, e.g. `duration_match`, `negative_token_live`.
    pub code: String,
    pub detail: String,
    /// Signed contribution to `score`.
    pub delta: f64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Verdict {
    AutoGrab,
    BelowFloor,
    Rejected,
}

impl Verdict {
    /// Matches the `candidate.verdict` CHECK constraint.
    pub fn as_str(self) -> &'static str {
        match self {
            Verdict::AutoGrab => "auto_grab",
            Verdict::BelowFloor => "below_floor",
            Verdict::Rejected => "rejected",
        }
    }
}

/// One MB track of the best-fitting release and the file matched to it.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TrackMatch {
    /// 1-based.
    pub medium: u32,
    /// 1-based within the medium.
    pub position: u32,
    pub mb_length_ms: Option<u32>,
    /// Basename of the matched file.
    pub filename: Option<String>,
    pub file_length_s: Option<i32>,
    /// File minus MB, seconds.
    pub delta_s: Option<f64>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ScoreCard {
    /// 0..=1.  Forced to 0 for `Rejected` so a score-ordered list never puts
    /// a rejected folder on top; the components keep the detail.
    pub score: f64,
    pub components: Vec<Component>,
    pub reasons: Vec<Reason>,
    pub matched_release_mbid: Option<String>,
    pub verdict: Verdict,
    pub track_matches: Vec<TrackMatch>,
}

// ─────────────────────────── Scoring ────────────────────────────────────────

/// A component's raw result before weights are applied.
struct Part {
    name: ComponentName,
    weight: f64,
    value: f64,
    status: ComponentStatus,
    code: String,
    detail: String,
}

impl Part {
    fn ok(name: ComponentName, weight: f64, value: f64, code: &str, detail: String) -> Self {
        Self {
            name,
            weight,
            value,
            status: ComponentStatus::Ok,
            code: code.into(),
            detail,
        }
    }

    fn insufficient(name: ComponentName, weight: f64, code: &str, detail: String) -> Self {
        Self {
            status: ComponentStatus::InsufficientData,
            ..Self::ok(name, weight, 0.0, code, detail)
        }
    }
}

pub fn score_candidate(c: &CandidateFolder, t: &MatchTarget, cfg: &ScoreConfig) -> ScoreCard {
    // The grouper drops audio-less folders; this guards direct callers.
    if c.files.is_empty() {
        return ScoreCard {
            score: 0.0,
            components: vec![],
            reasons: vec![Reason {
                code: "no_audio".into(),
                detail: "folder contains no audio files".into(),
                delta: 0.0,
            }],
            matched_release_mbid: None,
            verdict: Verdict::Rejected,
            track_matches: vec![],
        };
    }

    let (duration, best) = duration_part(&c.files, t, cfg);
    let (count, count_rejects) = track_count_part(c.files.len(), t, best.as_ref());
    // Sufficient data and not one track fits any release: a different
    // release, not a worse copy of this one.
    let duration_ok = duration.status == ComponentStatus::Ok;
    let duration_rejects = duration_ok && duration.value == 0.0;
    let parts = [
        duration,
        count,
        format_part(&c.files),
        peer_part(c),
        title_part(&c.folder, t, cfg),
    ];

    let total_weight: f64 = parts
        .iter()
        .filter(|p| p.status == ComponentStatus::Ok)
        .map(|p| p.weight)
        .sum();
    let mut components = Vec::new();
    let mut reasons = Vec::new();
    let mut score = 0.0;
    for p in parts {
        let weight = if p.status == ComponentStatus::Ok && total_weight > 0.0 {
            p.weight / total_weight
        } else {
            0.0
        };
        let delta = weight * p.value;
        score += delta;
        components.push(Component {
            name: p.name,
            value: p.value,
            weight,
            status: p.status,
        });
        reasons.push(Reason {
            code: p.code,
            detail: p.detail,
            delta,
        });
    }

    let mut token_reasons = negative_token_reasons(&c.folder, t);
    token_reasons.extend(title_number_reason(&c.folder, t));
    let penalty: f64 = token_reasons.iter().map(|r| r.delta).sum();
    score += penalty;
    components.push(Component {
        name: ComponentName::NegativeTokens,
        value: penalty,
        weight: 1.0,
        status: ComponentStatus::Ok,
    });
    reasons.extend(token_reasons);

    // Track lengths are the only evidence that a folder is this release and
    // not a same-named other one, so without them no score earns AutoGrab.
    let verdict = if count_rejects || duration_rejects {
        Verdict::Rejected
    } else if !duration_ok {
        reasons.push(Reason {
            code: coda_core::NO_DURATION_EVIDENCE.into(),
            detail: "no usable track lengths; a person decides".into(),
            delta: 0.0,
        });
        Verdict::BelowFloor
    } else if score >= cfg.auto_grab_floor {
        Verdict::AutoGrab
    } else {
        Verdict::BelowFloor
    };
    // Penalties can push a weak card below 0.  Say so with a compensating
    // reason, so the deltas still add up to the score the UI shows.
    if verdict != Verdict::Rejected && score < 0.0 {
        reasons.push(Reason {
            code: "score_clamped".into(),
            detail: format!("score {score:.2} floored at 0"),
            delta: -score,
        });
        score = 0.0;
    }
    ScoreCard {
        score: if verdict == Verdict::Rejected {
            0.0
        } else {
            score.min(1.0)
        },
        components,
        reasons,
        matched_release_mbid: best.as_ref().map(|b| b.release.release_mbid.clone()),
        verdict,
        track_matches: best.map(|b| b.track_matches(&c.files)).unwrap_or_default(),
    }
}

// ─────────────────────────── 1. Duration vector ─────────────────────────────

struct ReleaseFit<'a> {
    release: &'a TargetRelease,
    value: f64,
    /// `(flat track index, file index, file − MB seconds)`.
    matches: Vec<(usize, usize, f64)>,
    tracks: usize,
}

impl ReleaseFit<'_> {
    fn track_matches(&self, files: &[SlskdFile]) -> Vec<TrackMatch> {
        let mut out = Vec::new();
        let mut flat = 0;
        for (m, medium) in self.release.media.iter().enumerate() {
            for (p, &mb_length_ms) in medium.iter().enumerate() {
                let hit = self.matches.iter().find(|(ti, _, _)| *ti == flat);
                let file = hit.map(|&(_, fi, _)| &files[fi]);
                out.push(TrackMatch {
                    medium: m as u32 + 1,
                    position: p as u32 + 1,
                    mb_length_ms,
                    filename: file.map(|f| basename(&f.filename).to_string()),
                    file_length_s: file.and_then(|f| f.length),
                    delta_s: hit.map(|&(_, _, d)| d),
                });
                flat += 1;
            }
        }
        out
    }
}

/// Optimal assignment of files to MB tracks within tolerance: the most
/// matches, then the smallest total |Δ|.  Greedy best-first lost matches on
/// albums of similar-length tracks (ambient, suites): with tracks 200/204 s
/// and files 202/198 s it paired 200↔202 and stranded the rest.
/// `None` when the release has too few known lengths to be evidence.
fn fit_release<'a>(
    files: &[SlskdFile],
    r: &'a TargetRelease,
    cfg: &ScoreConfig,
) -> Option<ReleaseFit<'a>> {
    let tracks: Vec<Option<u32>> = r.media.iter().flatten().copied().collect();
    let known = tracks.iter().filter(|l| l.is_some()).count();
    let missing = (tracks.len() - known) as f64;
    if known == 0 || missing > cfg.max_missing_length_ratio * tracks.len() as f64 {
        return None;
    }

    let tol = cfg.duration_tolerance_s;
    let track_ix: Vec<(usize, f64)> = tracks
        .iter()
        .enumerate()
        .filter_map(|(i, ms)| ms.map(|ms| (i, ms as f64 / 1000.0)))
        .collect();
    let file_ix: Vec<(usize, f64)> = files
        .iter()
        .enumerate()
        .filter_map(|(i, f)| f.length.map(|s| (i, s as f64)))
        .collect();
    let mut matches = Vec::new();
    if !file_ix.is_empty() {
        // A pair outside tolerance costs more than every in-tolerance pair
        // together, so the minimum cost first maximises the match count.
        let outside = tol * (track_ix.len().min(file_ix.len()) + 1) as f64 + 1.0;
        let cost = |t: f64, f: f64| {
            let d = (f - t).abs();
            if d <= tol { d } else { outside }
        };
        // The solver wants rows ≤ columns; put the shorter side in rows.
        let tracks_are_rows = track_ix.len() <= file_ix.len();
        let (rows, cols) = if tracks_are_rows {
            (&track_ix, &file_ix)
        } else {
            (&file_ix, &track_ix)
        };
        let matrix: Vec<Vec<f64>> = rows
            .iter()
            .map(|r| cols.iter().map(|c| cost(r.1, c.1)).collect())
            .collect();
        for (r, c) in min_cost_assignment(&matrix).into_iter().enumerate() {
            let (t, f) = if tracks_are_rows {
                (track_ix[r], file_ix[c])
            } else {
                (track_ix[c], file_ix[r])
            };
            let d = f.1 - t.1;
            if d.abs() <= tol {
                matches.push((t.0, f.0, d));
            }
        }
        matches.sort_by_key(|m| m.0);
    }

    // A NULL MB length or a file without one is no data, not a mismatch, so
    // coverage counts only pairs that could have matched.  Surplus files
    // (a 14-file deluxe folder against the 10-track standard release) and
    // missing ones are a separate factor on the plain counts.
    let coverage = if matches.is_empty() {
        0.0
    } else {
        matches.len() as f64 / known.min(file_ix.len()) as f64
    };
    let count_fit = tracks.len().min(files.len()) as f64 / tracks.len().max(files.len()) as f64;
    // 17 tracks within 1s beat 17 within 4.9s: the mean delta costs up to 20%.
    let mean = if matches.is_empty() {
        0.0
    } else {
        matches.iter().map(|m| m.2.abs()).sum::<f64>() / matches.len() as f64
    };
    Some(ReleaseFit {
        release: r,
        value: coverage * count_fit * (1.0 - 0.2 * mean / tol),
        matches,
        tracks: tracks.len(),
    })
}

fn duration_part<'a>(
    files: &[SlskdFile],
    t: &'a MatchTarget,
    cfg: &ScoreConfig,
) -> (Part, Option<ReleaseFit<'a>>) {
    let name = ComponentName::Duration;
    let code = "duration_insufficient_data";
    let with_length = files.iter().filter(|f| f.length.is_some()).count();
    if with_length * 2 < files.len() {
        let detail = format!(
            "peer reports a length for {with_length}/{} files",
            files.len()
        );
        return (Part::insufficient(name, W_DURATION, code, detail), None);
    }
    let fits: Vec<_> = t
        .releases
        .iter()
        .filter_map(|r| fit_release(files, r, cfg))
        .collect();
    let skipped = t.releases.len() - fits.len();
    let best = fits
        .into_iter()
        // First release wins ties, so the order MB lists them is stable.
        .reduce(|a, b| if b.value > a.value { b } else { a });
    let Some(best) = best else {
        let detail = format!(
            "none of {} MB releases has lengths for {:.0}% of its tracks",
            t.releases.len(),
            (1.0 - cfg.max_missing_length_ratio) * 100.0
        );
        return (Part::insufficient(name, W_DURATION, code, detail), None);
    };
    if best.matches.is_empty() && skipped > 0 {
        // The release without lengths may be the one this folder is; a miss
        // against the others says nothing, so it must not reject.
        let detail = format!(
            "no file within {}s of any track on {} MB releases with lengths; \
             {skipped} more lack lengths",
            cfg.duration_tolerance_s,
            t.releases.len() - skipped,
        );
        return (Part::insufficient(name, W_DURATION, code, detail), None);
    }
    if best.matches.is_empty() {
        let detail = format!(
            "no file within {}s of any track on {} MB releases",
            cfg.duration_tolerance_s,
            t.releases.len()
        );
        return (
            Part::ok(name, W_DURATION, 0.0, "duration_mismatch", detail),
            None,
        );
    }
    let worst = best.matches.iter().map(|m| m.2.abs()).fold(0.0, f64::max);
    let mean = best.matches.iter().map(|m| m.2.abs()).sum::<f64>() / best.matches.len() as f64;
    let detail = format!(
        "{}/{} tracks within {}s (mean {mean:.1}s, worst {worst:.1}s) of release \"{}\" {}",
        best.matches.len(),
        best.tracks,
        cfg.duration_tolerance_s,
        best.release.title,
        best.release.release_mbid,
    );
    let part = Part::ok(name, W_DURATION, best.value, "duration_match", detail);
    (part, Some(best))
}

/// Minimum-cost assignment (Hungarian algorithm, O(rows² · cols)) for a
/// `rows × cols` matrix with rows ≤ cols.  Returns each row's column.  At
/// ~100 tracks this is well under a millisecond, and keeps the crate free of
/// a solver dependency.
fn min_cost_assignment(cost: &[Vec<f64>]) -> Vec<usize> {
    let n = cost.len();
    let m = cost.first().map_or(0, Vec::len);
    assert!(n <= m, "rows must not outnumber columns");
    // 1-based potentials; column 0 is the virtual start of each search.
    let (mut u, mut v) = (vec![0.0; n + 1], vec![0.0; m + 1]);
    // `row_of[j]`: 1-based row assigned to column j, 0 for none.
    let mut row_of = vec![0usize; m + 1];
    let mut way = vec![0usize; m + 1];
    for i in 1..=n {
        row_of[0] = i;
        let mut j0 = 0;
        let mut minv = vec![f64::INFINITY; m + 1];
        let mut used = vec![false; m + 1];
        loop {
            used[j0] = true;
            let i0 = row_of[j0];
            let (mut delta, mut j1) = (f64::INFINITY, 0);
            for j in 1..=m {
                if used[j] {
                    continue;
                }
                let cur = cost[i0 - 1][j - 1] - u[i0] - v[j];
                if cur < minv[j] {
                    minv[j] = cur;
                    way[j] = j0;
                }
                if minv[j] < delta {
                    delta = minv[j];
                    j1 = j;
                }
            }
            for j in 0..=m {
                if used[j] {
                    u[row_of[j]] += delta;
                    v[j] -= delta;
                } else {
                    minv[j] -= delta;
                }
            }
            j0 = j1;
            if row_of[j0] == 0 {
                break;
            }
        }
        // Flip the augmenting path.
        while j0 != 0 {
            let j1 = way[j0];
            row_of[j0] = row_of[j1];
            j0 = j1;
        }
    }
    let mut col_of = vec![0; n];
    for j in 1..=m {
        if row_of[j] != 0 {
            col_of[row_of[j] - 1] = j - 1;
        }
    }
    col_of
}

// ─────────────────────────── 2. Track count ─────────────────────────────────

/// Returns the part and whether it rejects.  Only a count outside
/// [min, max] across releases rejects: exact-count matching refused 27% of
/// good folders (plan §Stage 4).
fn track_count_part(n: usize, t: &MatchTarget, best: Option<&ReleaseFit>) -> (Part, bool) {
    let name = ComponentName::TrackCount;
    let counts: Vec<usize> = t
        .releases
        .iter()
        .map(|r| r.media.iter().map(Vec::len).sum::<usize>())
        .filter(|&c| c > 0)
        .collect();
    let (Some(&min), Some(&max)) = (counts.iter().min(), counts.iter().max()) else {
        let detail = "no MB track counts to compare against".to_string();
        let part = Part::insufficient(name, W_TRACK_COUNT, "track_count_unknown", detail);
        return (part, false);
    };
    if n < min || n > max {
        let detail = format!("{n} audio files; releases have {min}–{max} tracks");
        let part = Part::ok(name, W_TRACK_COUNT, 0.0, "track_count_out_of_range", detail);
        return (part, true);
    }
    // Compare with the release the durations chose, else the nearest count.
    let reference = best.map(|b| b.tracks).unwrap_or_else(|| {
        *counts
            .iter()
            .min_by_key(|&&c| c.abs_diff(n))
            .expect("non-empty")
    });
    let part = if n == reference {
        let detail = format!("{n} audio files, as on the matched release");
        Part::ok(name, W_TRACK_COUNT, 1.0, "track_count_match", detail)
    } else {
        let detail =
            format!("{n} audio files; matched release has {reference} (range {min}–{max})");
        Part::ok(name, W_TRACK_COUNT, 0.8, "track_count_differs", detail)
    };
    (part, false)
}

// ─────────────────────────── 3. Format / quality ────────────────────────────

/// Per-file quality: flac > mp3 V0 > 320 > lower.  A preference only; a lone
/// mp3 rip still scores.
fn file_quality(f: &SlskdFile) -> (&'static str, f64) {
    let ext = f
        .extension
        .as_deref()
        .filter(|e| !e.is_empty())
        .or_else(|| f.filename.rsplit_once('.').map(|(_, e)| e))
        .unwrap_or("")
        .to_ascii_lowercase();
    match ext.as_str() {
        "flac" if f.bit_depth.unwrap_or(0) >= 24 || f.sample_rate.unwrap_or(0) > 48_000 => {
            ("format_flac_hires", 1.0)
        }
        "flac" => ("format_flac", 0.9),
        "alac" | "ape" | "wv" | "wav" | "aiff" | "dsf" | "dff" => ("format_lossless", 0.85),
        "mp3" => match (f.is_variable_bit_rate, f.bit_rate) {
            // slskd often omits the bitrate of VBR files; V0 is the common case.
            (Some(true), br) if br.is_none_or(|b| b >= 220) => ("format_mp3_v0", 0.7),
            (_, Some(br)) if br >= 320 => ("format_mp3_320", 0.6),
            (_, Some(br)) => ("format_mp3_low", 0.4 * br.min(256) as f64 / 256.0),
            (_, None) => ("format_mp3", 0.5),
        },
        "ogg" | "opus" | "m4a" | "aac" => ("format_lossy", 0.5),
        _ => ("format_unknown", 0.3),
    }
}

fn format_part(files: &[SlskdFile]) -> Part {
    let qualities: Vec<_> = files.iter().map(file_quality).collect();
    let value = qualities.iter().map(|q| q.1).sum::<f64>() / files.len() as f64;
    // Name the folder by its most common format; mixed folders say so.
    let mut code = qualities[0].0;
    let mut most = 0;
    for q in &qualities {
        let n = qualities.iter().filter(|o| o.0 == q.0).count();
        if n > most {
            (code, most) = (q.0, n);
        }
    }
    let mut detail = format!(
        "{most}/{} files {}",
        files.len(),
        code.trim_start_matches("format_")
    );
    let depth = files.iter().filter_map(|f| f.bit_depth).max();
    let rate = files.iter().filter_map(|f| f.sample_rate).max();
    if let (Some(d), Some(r)) = (depth, rate) {
        detail.push_str(&format!(", {d}-bit/{:.1} kHz", r as f64 / 1000.0));
    }
    Part::ok(ComponentName::Format, W_FORMAT, value, code, detail)
}

// ─────────────────────────── 4. Peer health ─────────────────────────────────

fn peer_part(c: &CandidateFolder) -> Part {
    let slot = if c.has_free_upload_slot { 1.0 } else { 0.0 };
    // Log scale: 10 kB/s → 0.15, 180 kB/s → 0.64, ≥1 MB/s → 1.
    let speed = ((1.0 + c.upload_speed.max(0) as f64 / 10_000.0).ln() / 101f64.ln()).min(1.0);
    let queue = 1.0 / (1.0 + c.queue_length.max(0) as f64 / 10.0);
    let value = 0.4 * slot + 0.3 * speed + 0.3 * queue;
    let code = if c.queue_length >= 50 {
        "peer_queue_long"
    } else if !c.has_free_upload_slot {
        "peer_no_free_slot"
    } else {
        "peer_free_slot"
    };
    let detail = format!(
        "free slot {}, queue {}, upload {} kB/s",
        if c.has_free_upload_slot { "yes" } else { "no" },
        c.queue_length,
        c.upload_speed / 1000
    );
    Part::ok(ComponentName::PeerHealth, W_PEER, value, code, detail)
}

// ─────────────────────────── 5. Negative tokens ─────────────────────────────

/// One reason per wrong-version token in the folder's last two path
/// components (album and artist directory) that the artist and RG title do
/// not contain themselves.
fn negative_token_reasons(folder: &str, t: &MatchTarget) -> Vec<Reason> {
    let tail: Vec<&str> = folder.rsplit('\\').take(2).collect();
    let folder_words = words(&tail.join(" "));
    let target_words = words(&format!("{} {}", t.artist, t.title));
    let hit = |w: &str, tok: &str| {
        w.strip_prefix(tok)
            .is_some_and(|rest| matches!(rest, "" | "s" | "es"))
    };
    let mut remaining = MAX_NEGATIVE_PENALTY;
    let mut out = Vec::new();
    for tok in NEGATIVE_TOKENS {
        let Some(word) = folder_words.iter().find(|w| hit(w, tok)) else {
            continue;
        };
        if target_words.iter().any(|w| hit(w, tok)) {
            continue;
        }
        let delta = NEGATIVE_TOKEN_PENALTY.min(remaining);
        remaining -= delta;
        out.push(Reason {
            code: format!("negative_token_{tok}"),
            detail: format!("folder name has \"{word}\"; the release group title does not"),
            delta: -delta,
        });
    }
    out
}

/// Words that put a sequence number after them: "Works Vol. 2".
const NUMBER_PREFIXES: &[&str] = &[
    "vol", "volume", "part", "pt", "no", "chapter", "book", "episode", "ep",
];

/// A wrong-version penalty for a folder that numbers the album differently:
/// "Texturen III" for "Texturen II" (#124).  Jaro-Winkler scores that pair
/// 0.95, and a sequel by the same artist can fit the durations, so the title
/// component alone cannot catch it.  The number is read after the title's
/// last word, in both names; a folder that never repeats that word, or
/// repeats it without a number, makes no claim.
fn title_number_reason(folder: &str, t: &MatchTarget) -> Option<Reason> {
    let mut parts: Vec<&str> = folder.rsplit('\\').collect();
    if parts.len() > 1 && crate::grouper::is_disc_folder(parts[0]) {
        parts.remove(0);
    }
    // A `_1` suffix is a second copy of the folder on the peer's disk
    // ("Weleer (2007)_1"), not a volume.
    let name = parts[0].trim_end_matches(|c: char| c.is_ascii_digit());
    let name = name.strip_suffix('_').unwrap_or(parts[0]);
    let name = norm(&strip_brackets(name));
    let title = norm(&strip_brackets(&t.title));
    let name: Vec<&str> = name.split(' ').collect();
    let title: Vec<&str> = title.split(' ').collect();

    let anchor = title
        .iter()
        .rposition(|w| sequence_number(w, false).is_none() && !NUMBER_PREFIXES.contains(w))?;
    // Every number the title puts after that word: "The Dead Man 2: Return
    // of the Dead Man" has a 2 after "man", though not at the end.
    let numbers_after = |words: &[&str]| -> Vec<u32> {
        (0..words.len())
            .filter(|&i| words[i] == title[anchor])
            .filter_map(|i| number_after(words, i))
            .collect()
    };
    let wanted = numbers_after(&title);
    let found = numbers_after(&name);
    if found.is_empty() || found.iter().any(|n| wanted.contains(n)) {
        return None;
    }
    let wanted = wanted.first().map_or("none".to_string(), |n| n.to_string());
    Some(Reason {
        code: "title_number_mismatch".into(),
        detail: format!(
            "folder numbers \"{}\" {}; the release group title has {wanted}",
            title[anchor], found[0]
        ),
        delta: -NEGATIVE_TOKEN_PENALTY,
    })
}

/// The sequence number right after `words[i]`, past one prefix word.
fn number_after(words: &[&str], i: usize) -> Option<u32> {
    let mut j = i + 1;
    let prefixed = words.get(j).is_some_and(|w| NUMBER_PREFIXES.contains(w));
    if prefixed {
        j += 1;
    }
    let n = sequence_number(words.get(j)?, prefixed)?;
    // A number followed by more digits or a unit is a date or a format:
    // "Public Records 12-10-2022", "24-bit".
    let next = words.get(j + 1).copied().unwrap_or("");
    let part_of_something = next.starts_with(|c: char| c.is_ascii_digit())
        || ["bit", "khz", "hz", "kbps"].contains(&next);
    (!part_of_something).then_some(n)
}

/// 1 to 99, or a Roman numeral.  Four-digit years and bitrates are not
/// sequence numbers.  A lone `i`, `v` or `x` counts only after a prefix
/// word: on its own it is more often a word or a letter ("I Still Love You").
fn sequence_number(w: &str, prefixed: bool) -> Option<u32> {
    if let Ok(n) = w.parse::<u32>() {
        return (w.len() <= 2 && n > 0).then_some(n);
    }
    if w.len() < 2 && !prefixed {
        return None;
    }
    let value = |c| match c {
        'i' => Some(1),
        'v' => Some(5),
        'x' => Some(10),
        'l' => Some(50),
        _ => None,
    };
    let digits: Vec<u32> = w.chars().map(value).collect::<Option<_>>()?;
    let n = digits.iter().enumerate().fold(0i64, |n, (k, &d)| {
        if digits.get(k + 1).is_some_and(|&next| next > d) {
            n - d as i64
        } else {
            n + d as i64
        }
    });
    // Only the canonical spelling counts, so a word like "lil" is not 49.
    (n > 0 && to_roman(n as u32) == w).then_some(n as u32)
}

fn to_roman(mut n: u32) -> String {
    let mut s = String::new();
    for (v, r) in [
        (50, "l"),
        (40, "xl"),
        (10, "x"),
        (9, "ix"),
        (5, "v"),
        (4, "iv"),
        (1, "i"),
    ] {
        while n >= v {
            s.push_str(r);
            n -= v;
        }
    }
    s
}

// ─────────────────────────── 6. Title plausibility ──────────────────────────

/// Weak by weight; it carries the ranking when durations are unavailable.
fn title_part(folder: &str, t: &MatchTarget, cfg: &ScoreConfig) -> Part {
    let mut parts: Vec<&str> = folder.rsplit('\\').collect();
    // A `CD1` directory names a disc, not the album; look one level up.
    if parts.len() > 1 && crate::grouper::is_disc_folder(parts[0]) {
        parts.remove(0);
    }
    let name = norm(&strip_brackets(parts[0]));
    let parent = norm(&strip_brackets(parts.get(1).copied().unwrap_or("")));
    let title = norm(&strip_brackets(&t.title));
    // jaro_winkler("", "") is 1.0: a "[FLAC]" folder would fully match an
    // all-bracket title like "[Untitled]".
    if name.is_empty() || title.is_empty() {
        let detail =
            format!("folder \"{name}\" or title \"{title}\" is empty once brackets are stripped");
        return Part::insufficient(
            ComponentName::Title,
            W_TITLE,
            "title_insufficient_data",
            detail,
        );
    }
    let artist_title = format!("{} {title}", norm(&t.artist));
    let sim = [
        strsim::jaro_winkler(&name, &title),
        strsim::jaro_winkler(&name, &artist_title),
        strsim::jaro_winkler(&format!("{parent} {name}"), &artist_title),
    ]
    .into_iter()
    .fold(0.0, f64::max);
    let code = if sim >= cfg.title_floor {
        "title_match"
    } else {
        "title_mismatch"
    };
    let detail = format!("folder \"{name}\" vs \"{artist_title}\": similarity {sim:.2}");
    Part::ok(ComponentName::Title, W_TITLE, sim, code, detail)
}

/// Drops `[...]`, `(...)` and `{...}`: release tags like `[WEB FLAC]` or
/// `(2003)` are not part of the title.
fn strip_brackets(s: &str) -> String {
    let mut depth = 0usize;
    s.chars()
        .filter(|&c| match c {
            '[' | '(' | '{' => {
                depth += 1;
                false
            }
            ']' | ')' | '}' => {
                depth = depth.saturating_sub(1);
                false
            }
            _ => depth == 0,
        })
        .collect()
}

/// Comparison-only normaliser: NFKC, lowercase, Latin diacritics stripped,
/// punctuation to spaces, whitespace collapsed.  Never transliterates: CJK
/// compares as CJK.  Only U+0300–U+036F is stripped because the kana voicing
/// marks (U+3099/U+309A) are combining too, and dropping them would turn が
/// into か.
fn norm(s: &str) -> String {
    let lowered: String = s.nfkc().flat_map(char::to_lowercase).collect();
    let stripped: String = lowered
        .nfd()
        .filter(|c| !('\u{300}'..='\u{36f}').contains(c))
        .nfc()
        .map(|c| if c.is_alphanumeric() { c } else { ' ' })
        .collect();
    stripped.split_whitespace().collect::<Vec<_>>().join(" ")
}

fn words(s: &str) -> Vec<String> {
    norm(s).split(' ').map(str::to_string).collect()
}

fn basename(filename: &str) -> &str {
    filename.rsplit('\\').next().unwrap_or(filename)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn file(path: &str, length: Option<i32>, ext: &str) -> SlskdFile {
        SlskdFile {
            code: 1,
            filename: format!("{path}.{ext}"),
            size: 1,
            extension: Some(ext.into()),
            attribute_count: 0,
            attributes: vec![],
            bit_rate: None,
            length,
            is_variable_bit_rate: None,
            sample_rate: Some(44_100),
            bit_depth: if ext == "flac" { Some(16) } else { None },
        }
    }

    /// A folder with one file per length, all the same format.
    fn folder(path: &str, lengths: &[Option<i32>], ext: &str) -> CandidateFolder {
        CandidateFolder {
            username: "peer".into(),
            folder: path.into(),
            files: lengths
                .iter()
                .enumerate()
                .map(|(i, &l)| file(&format!("{path}\\{:02} t", i + 1), l, ext))
                .collect(),
            has_free_upload_slot: true,
            upload_speed: 500_000,
            queue_length: 0,
        }
    }

    fn release(mbid: &str, lengths_s: &[Option<u32>]) -> TargetRelease {
        TargetRelease {
            release_mbid: mbid.into(),
            title: "Album".into(),
            formats: vec!["CD".into()],
            media: vec![lengths_s.iter().map(|l| l.map(|s| s * 1000)).collect()],
        }
    }

    fn target(releases: Vec<TargetRelease>) -> MatchTarget {
        MatchTarget {
            artist: "Artist".into(),
            title: "Album".into(),
            releases,
        }
    }

    fn some(v: &[u32]) -> Vec<Option<u32>> {
        v.iter().copied().map(Some).collect()
    }

    fn component(card: &ScoreCard, name: ComponentName) -> &Component {
        card.components.iter().find(|c| c.name == name).unwrap()
    }

    fn codes(card: &ScoreCard) -> Vec<&str> {
        card.reasons.iter().map(|r| r.code.as_str()).collect()
    }

    const LENGTHS: [u32; 4] = [200, 250, 300, 180];

    #[test]
    fn perfect_flac_picks_the_release_whose_durations_fit() {
        let t = target(vec![
            release("other", &some(&[400, 120, 330, 90])),
            release("right", &some(&LENGTHS)),
        ]);
        let lengths: Vec<_> = LENGTHS.iter().map(|&l| Some(l as i32)).collect();
        let c = folder(r"@@peer\Music\Artist\Album", &lengths, "flac");
        let card = score_candidate(&c, &t, &ScoreConfig::default());

        assert_eq!(card.verdict, Verdict::AutoGrab);
        assert_eq!(card.matched_release_mbid.as_deref(), Some("right"));
        assert_eq!(component(&card, ComponentName::Duration).value, 1.0);
        assert_eq!(
            codes(&card),
            [
                "duration_match",
                "track_count_match",
                "format_flac",
                "peer_free_slot",
                "title_match"
            ]
        );
        assert_eq!(card.track_matches[1].filename.as_deref(), Some("02 t.flac"));
        assert_eq!(card.track_matches[1].delta_s, Some(0.0));
        // Deltas account for the whole score.
        let sum: f64 = card.reasons.iter().map(|r| r.delta).sum();
        assert!((sum - card.score).abs() < 1e-9);
    }

    #[test]
    fn tight_deltas_beat_loose_ones() {
        let t = target(vec![release("r", &some(&LENGTHS))]);
        let tight: Vec<_> = LENGTHS.iter().map(|&l| Some(l as i32 + 1)).collect();
        let loose: Vec<_> = LENGTHS.iter().map(|&l| Some(l as i32 - 4)).collect();
        let cfg = ScoreConfig::default();
        let tight = score_candidate(&folder(r"a\Album", &tight, "flac"), &t, &cfg);
        let loose = score_candidate(&folder(r"a\Album", &loose, "flac"), &t, &cfg);
        let d = |c: &ScoreCard| component(c, ComponentName::Duration).value;
        assert!((d(&tight) - 0.96).abs() < 1e-9, "{}", d(&tight));
        assert!((d(&loose) - 0.84).abs() < 1e-9, "{}", d(&loose));
    }

    #[test]
    fn flac_outranks_v0_outranks_320() {
        let t = target(vec![release("r", &some(&LENGTHS))]);
        let lengths: Vec<_> = LENGTHS.iter().map(|&l| Some(l as i32)).collect();
        let cfg = ScoreConfig::default();
        let flac = folder(r"a\Album", &lengths, "flac");
        let mut v0 = folder(r"a\Album", &lengths, "mp3");
        v0.files
            .iter_mut()
            .for_each(|f| f.is_variable_bit_rate = Some(true));
        let mut cbr = folder(r"a\Album", &lengths, "mp3");
        cbr.files.iter_mut().for_each(|f| f.bit_rate = Some(320));

        let [flac, v0, cbr] = [flac, v0, cbr].map(|c| score_candidate(&c, &t, &cfg));
        assert_eq!(codes(&v0)[2], "format_mp3_v0");
        assert_eq!(codes(&cbr)[2], "format_mp3_320");
        assert!(flac.score > v0.score && v0.score > cbr.score);
        assert_ne!(
            cbr.verdict,
            Verdict::Rejected,
            "format is never a hard filter"
        );
    }

    #[test]
    fn live_folder_is_penalised_with_a_reason() {
        let t = target(vec![release("r", &some(&LENGTHS))]);
        let lengths: Vec<_> = LENGTHS.iter().map(|&l| Some(l as i32)).collect();
        let cfg = ScoreConfig::default();
        let studio = score_candidate(&folder(r"a\Artist\Album", &lengths, "flac"), &t, &cfg);
        let live = score_candidate(
            &folder(r"a\Artist\Album [Live 2003]", &lengths, "flac"),
            &t,
            &cfg,
        );
        let reason = live
            .reasons
            .iter()
            .find(|r| r.code == "negative_token_live")
            .expect("negative_token_live reason");
        assert_eq!(reason.delta, -NEGATIVE_TOKEN_PENALTY);
        assert!((studio.score - live.score - NEGATIVE_TOKEN_PENALTY).abs() < 1e-9);
        assert_eq!(live.verdict, Verdict::BelowFloor);
    }

    /// Grab 429 (#124): a Texturen III folder whose one track fit Texturen II
    /// within 0.2 s auto-grabbed at 0.987.
    #[test]
    fn a_different_sequel_number_is_penalised() {
        let lengths: Vec<_> = LENGTHS.iter().map(|&l| Some(l as i32)).collect();
        let score = |title: &str, folder_name: &str| {
            let mut t = target(vec![release("r", &some(&LENGTHS))]);
            t.title = title.into();
            let path = format!(r"@@cectz\Amb\{folder_name}");
            score_candidate(
                &folder(&path, &lengths, "flac"),
                &t,
                &ScoreConfig::default(),
            )
        };
        let mismatch = |title: &str, folder_name: &str| {
            codes(&score(title, folder_name)).contains(&"title_number_mismatch")
        };

        let card = score("Texturen II", "Atom™ - Texturen III [Series 900 2018] flac");
        let reason = card
            .reasons
            .iter()
            .find(|r| r.code == "title_number_mismatch");
        assert_eq!(reason.map(|r| r.delta), Some(-NEGATIVE_TOKEN_PENALTY));
        assert_eq!(card.verdict, Verdict::BelowFloor);

        assert!(!mismatch("Selected Ambient Works Volume II", "SAW Vol. 3"));
        assert!(mismatch(
            "Selected Ambient Works Volume II",
            "Selected Ambient Works Vol. 3"
        ));
        assert!(mismatch("Texturen", "Atom - Texturen 2"));
        assert!(
            !mismatch("Part 1", "Artist - Part 2"),
            "no word to anchor on"
        );

        for (title, folder_name) in [
            ("Texturen II", "Atom - Texturen II (2016)"),
            (
                "Selected Ambient Works Volume II",
                "Aphex Twin - Selected Ambient Works Vol. 2",
            ),
            (
                "Selected Ambient Works 85-92",
                "Selected Ambient Works 85-92",
            ),
            ("Album", "Artist - Album 2003"),
            (
                "Live at Public Records",
                "Live at Public Records 12-10-2022",
            ),
            (
                "Live at Public Records",
                "Live at Public Records 24-bit-48000-Hz flac",
            ),
            ("Led Zeppelin II", "Led Zeppelin - Led Zeppelin II"),
            ("I Still Love You", "#ff85f7 - I still love you"),
            ("Album", "Artist - Album"),
            ("Weleer", "Machinefabriek - Weleer (2007)_1"),
            (
                "Music for ‘The Dead Man 2: Return of the Dead Man’",
                "Merzbow - Music for ‘The Dead Man 2 Return of the Dead Man’ (1994)",
            ),
        ] {
            assert!(!mismatch(title, folder_name), "{title} vs {folder_name}");
        }
    }

    #[test]
    fn token_in_the_title_is_not_penalised() {
        let mut t = target(vec![release("r", &some(&LENGTHS))]);
        t.title = "Live at Leeds".into();
        let lengths: Vec<_> = LENGTHS.iter().map(|&l| Some(l as i32)).collect();
        let card = score_candidate(
            &folder(r"a\Artist\Live at Leeds", &lengths, "flac"),
            &t,
            &ScoreConfig::default(),
        );
        assert!(!codes(&card).contains(&"negative_token_live"));
    }

    #[test]
    fn mostly_missing_mb_lengths_is_insufficient_not_rejected() {
        let t = target(vec![release("r", &[Some(200), None, None, None])]);
        let lengths: Vec<_> = LENGTHS.iter().map(|&l| Some(l as i32)).collect();
        let card = score_candidate(
            &folder(r"a\Artist\Album", &lengths, "flac"),
            &t,
            &ScoreConfig::default(),
        );
        let d = component(&card, ComponentName::Duration);
        assert_eq!(d.status, ComponentStatus::InsufficientData);
        assert_eq!(d.weight, 0.0);
        assert_eq!(codes(&card)[0], "duration_insufficient_data");
        // Everything else matches, so only the missing evidence holds it back.
        assert!(
            card.score >= ScoreConfig::default().auto_grab_floor,
            "{}",
            card.score
        );
        assert_eq!(card.verdict, Verdict::BelowFloor);
        assert_eq!(codes(&card).last(), Some(&"no_duration_evidence"));
        assert_eq!(card.matched_release_mbid, None);
        // The other components' weights are renormalised to 1.
        let w: f64 = card.components[..5].iter().map(|c| c.weight).sum();
        assert!((w - 1.0).abs() < 1e-9);
    }

    #[test]
    fn peer_without_lengths_is_insufficient_not_rejected() {
        let t = target(vec![release("r", &some(&LENGTHS))]);
        let card = score_candidate(
            &folder(r"a\Artist\Album", &[None, None, None, Some(180)], "flac"),
            &t,
            &ScoreConfig::default(),
        );
        let d = component(&card, ComponentName::Duration);
        assert_eq!(d.status, ComponentStatus::InsufficientData);
        assert_eq!(card.verdict, Verdict::BelowFloor);
        assert_eq!(codes(&card).last(), Some(&"no_duration_evidence"));
    }

    #[test]
    fn track_count_outside_every_release_rejects() {
        let t = target(vec![
            release("ten", &some(&[200; 10])),
            release("twelve", &some(&[200; 12])),
        ]);
        let card = score_candidate(
            &folder(r"a\Artist\Album", &[Some(200); 5], "flac"),
            &t,
            &ScoreConfig::default(),
        );
        assert_eq!(card.verdict, Verdict::Rejected);
        assert_eq!(card.score, 0.0);
        let r = &card.reasons[1];
        assert_eq!(r.code, "track_count_out_of_range");
        assert_eq!(r.detail, "5 audio files; releases have 10–12 tracks");
    }

    #[test]
    fn track_count_within_range_is_a_small_penalty() {
        let t = target(vec![
            release("ten", &some(&[200; 10])),
            release("twelve", &some(&[200; 12])),
        ]);
        let card = score_candidate(
            &folder(r"a\Artist\Album", &[Some(300); 11], "flac"),
            &t,
            &ScoreConfig::default(),
        );
        // Durations fit nothing, so this one is rejected for that instead.
        assert_eq!(
            codes(&card)[..2],
            ["duration_mismatch", "track_count_differs"]
        );
        assert_eq!(component(&card, ComponentName::TrackCount).value, 0.8);
        assert_eq!(card.verdict, Verdict::Rejected);
    }

    #[test]
    fn no_audio_rejects() {
        let c = folder(r"a\Album", &[], "flac");
        let card = score_candidate(&c, &target(vec![]), &ScoreConfig::default());
        assert_eq!(card.verdict, Verdict::Rejected);
        assert_eq!(codes(&card), ["no_audio"]);
    }

    #[test]
    fn cjk_title_compares_as_cjk() {
        let t = MatchTarget {
            artist: "深草彰".into(),
            title: "地平線".into(),
            releases: vec![],
        };
        let c = folder(r"@@p\Music\深草彰 - 地平線", &[Some(200)], "flac");
        let card = score_candidate(&c, &t, &ScoreConfig::default());
        assert_eq!(component(&card, ComponentName::Title).value, 1.0);
        assert_eq!(codes(&card)[4], "title_match");

        let other = MatchTarget {
            title: "水平線".into(),
            artist: "別人".into(),
            ..t
        };
        let card = score_candidate(&c, &other, &ScoreConfig::default());
        assert_eq!(codes(&card)[4], "title_mismatch");
    }

    #[test]
    fn norm_keeps_kana_voicing_and_strips_latin_accents() {
        assert_eq!(norm("Éliane  Radigue!"), "eliane radigue");
        assert_eq!(norm("がぎ"), "がぎ");
        assert_eq!(norm("ＡＢＣ"), "abc");
    }

    #[test]
    fn disc_directory_is_titled_by_its_parent() {
        let lengths: Vec<_> = LENGTHS.iter().map(|&l| Some(l as i32)).collect();
        let card = score_candidate(
            &folder(r"a\Artist\Album\CD1", &lengths, "flac"),
            &target(vec![]),
            &ScoreConfig::default(),
        );
        assert_eq!(component(&card, ComponentName::Title).value, 1.0);
    }

    #[test]
    fn similar_lengths_are_all_matched() {
        // Greedy took A↔x first and left B and y unmatched: 1/2.
        let t = target(vec![release("r", &some(&[200, 204]))]);
        let c = folder(r"a\Artist\Album", &[Some(202), Some(198)], "flac");
        let card = score_candidate(&c, &t, &ScoreConfig::default());
        let m: Vec<_> = card
            .track_matches
            .iter()
            .map(|m| (m.filename.as_deref(), m.delta_s))
            .collect();
        assert_eq!(
            m,
            [
                (Some("02 t.flac"), Some(-2.0)),
                (Some("01 t.flac"), Some(-2.0))
            ]
        );
        assert!(codes(&card).contains(&"duration_match"));
        let d = component(&card, ComponentName::Duration).value;
        assert!((d - 0.92).abs() < 1e-9, "2/2 at mean 2s: {d}");
    }

    #[test]
    fn assignment_prefers_the_smaller_total_delta() {
        // Row 0 alone would take column 0 (cost 1), but 0→2 plus 1→1 totals
        // 1 against 0→0 plus 1→1's 2.
        assert_eq!(
            min_cost_assignment(&[vec![1.0, 3.0, 0.0], vec![3.0, 1.0, 4.0]]),
            [2, 1]
        );
        // Taking the cheapest cell first (0) would force 9: 0+9 > 2+2.
        assert_eq!(
            min_cost_assignment(&[vec![0.0, 2.0], vec![2.0, 9.0]]),
            [1, 0]
        );
    }

    fn fit_value(lengths: &[Option<i32>], mb: &[Option<u32>]) -> f64 {
        let c = folder(r"a\Album", lengths, "flac");
        fit_release(&c.files, &release("r", mb), &ScoreConfig::default())
            .unwrap()
            .value
    }

    #[test]
    fn missing_lengths_are_no_data_but_surplus_files_cost() {
        let ten: Vec<u32> = (0..10).map(|i| 200 + 10 * i).collect();
        let files: Vec<_> = ten.iter().map(|&l| Some(l as i32)).collect();
        // Two NULL MB lengths: was capped at 8/10.
        let mut mb = some(&ten);
        mb[3] = None;
        mb[7] = None;
        assert_eq!(fit_value(&files, &mb), 1.0);
        // Four files without a length: was capped at 6/10.
        let mut sparse = files.clone();
        for i in [0, 2, 4, 6] {
            sparse[i] = None;
        }
        assert_eq!(fit_value(&sparse, &some(&ten)), 1.0);
        // Four surplus files on a 10-track release.
        let mut deluxe = files.clone();
        deluxe.extend([Some(999), Some(1999), Some(2999), Some(3999)]);
        assert!((fit_value(&deluxe, &some(&ten)) - 10.0 / 14.0).abs() < 1e-9);
        // Four files short of the release.
        assert!((fit_value(&files[..6], &some(&ten)) - 0.6).abs() < 1e-9);
    }

    #[test]
    fn release_without_lengths_keeps_duration_from_rejecting() {
        // The folder is the release MB has no lengths for; the one release
        // with lengths is a different edition.
        let t = target(vec![
            release("other", &some(&[400, 120, 330, 90])),
            release("real", &[None; 4]),
        ]);
        let lengths: Vec<_> = LENGTHS.iter().map(|&l| Some(l as i32)).collect();
        let card = score_candidate(
            &folder(r"a\Artist\Album", &lengths, "flac"),
            &t,
            &ScoreConfig::default(),
        );
        let d = component(&card, ComponentName::Duration);
        assert_eq!(d.status, ComponentStatus::InsufficientData);
        assert_eq!(
            card.reasons[0].detail,
            "no file within 5s of any track on 1 MB releases with lengths; 1 more lack lengths"
        );
        assert_ne!(card.verdict, Verdict::Rejected);
    }

    #[test]
    fn artwork_covers_are_not_a_cover_version() {
        let t = target(vec![release("r", &some(&LENGTHS))]);
        let lengths: Vec<_> = LENGTHS.iter().map(|&l| Some(l as i32)).collect();
        for name in [
            r"a\Artist\Album [FLAC+Covers]",
            r"a\Artist\Album (with covers)",
            r"a\Artist\Album + cover art",
        ] {
            let card =
                score_candidate(&folder(name, &lengths, "flac"), &t, &ScoreConfig::default());
            assert_eq!(
                component(&card, ComponentName::NegativeTokens).value,
                0.0,
                "{name}"
            );
            assert_eq!(card.verdict, Verdict::AutoGrab, "{name}");
        }
    }

    #[test]
    fn empty_title_is_insufficient_not_a_perfect_match() {
        let mut t = target(vec![]);
        t.title = "[Untitled]".into();
        let card = score_candidate(
            &folder(r"a\Artist\[FLAC]", &[Some(200)], "flac"),
            &t,
            &ScoreConfig::default(),
        );
        let title = component(&card, ComponentName::Title);
        assert_eq!(title.status, ComponentStatus::InsufficientData);
        assert_eq!(title.weight, 0.0);
        assert_eq!(codes(&card)[4], "title_insufficient_data");
    }

    #[test]
    fn clamped_score_keeps_deltas_summing_to_it() {
        // Unknown format, no slot, long queue, two wrong-version tokens.
        let mut c = folder(r"a\Someone\live remix", &[None], "xyz");
        c.has_free_upload_slot = false;
        c.upload_speed = 0;
        c.queue_length = 1000;
        let card = score_candidate(&c, &target(vec![]), &ScoreConfig::default());
        assert_eq!(card.score, 0.0);
        let clamp = card.reasons.last().unwrap();
        assert_eq!(clamp.code, "score_clamped");
        assert!(clamp.delta > 0.0);
        let sum: f64 = card.reasons.iter().map(|r| r.delta).sum();
        assert!(sum.abs() < 1e-9, "{sum}");
    }

    #[test]
    fn verdict_strings_match_the_schema() {
        assert_eq!(Verdict::AutoGrab.as_str(), "auto_grab");
        assert_eq!(Verdict::BelowFloor.as_str(), "below_floor");
        assert_eq!(Verdict::Rejected.as_str(), "rejected");
        assert_eq!(
            serde_json::to_string(&Verdict::BelowFloor).unwrap(),
            "\"below_floor\""
        );
    }
}
