//! The Imports page: what became of each hand-off, and the folders left in
//! slskd's downloads directory.
//!
//! Nothing here is stored.  Each request reads the folders on disk and asks
//! beets, so a folder deleted by hand or an album imported outside coda
//! shows as it is now.

use std::collections::HashSet;
use std::path::Path as FsPath;

use axum::Json;
use axum::extract::{Path, Query, State};
use axum::http::StatusCode;
use coda_beets::BeetsAlbum;
use coda_core::ImportRow;
use coda_slskd::DirectoryDelete;
use coda_slskd::grouper::is_audio;
use serde::{Deserialize, Serialize};
use utoipa_axum::router::OpenApiRouter;
use utoipa_axum::routes;
use uuid::Uuid;

use crate::Shared;
use crate::error::{ApiError, ApiResult};
use crate::monitor::is_grab_segment;
use crate::routes::albums::LibraryAlbumOut;

pub(crate) fn router() -> OpenApiRouter<Shared> {
    OpenApiRouter::new()
        .routes(routes!(list_imports))
        .routes(routes!(delete_tab))
        .routes(routes!(delete_folder))
}

/// What became of a hand-off, read from the disk and beets now.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, utoipa::ToSchema)]
#[serde(rename_all = "snake_case")]
enum ImportResult {
    /// The importer has not answered yet.
    Waiting,
    /// The importer took it and no audio is left in the folder.  A duplicate
    /// whose leftover folder was deleted also reads as this: either way the
    /// album is in beets and nothing is left to do.
    Imported,
    /// The importer took it, the audio is still there, and beets already
    /// holds the release group: a duplicate skip.
    Owned,
    /// Not imported, and fewer audio files reached the folder than the grab
    /// listed: a partial download no release will match.
    Incomplete,
    /// The importer took it, but beets holds an album with the same artist
    /// and title under other ids (often untagged), so its duplicate check
    /// skipped the import.  `library_albums` names the copy.
    Duplicate,
    /// The importer refused, or took it and beets holds nothing for the
    /// release group while the audio is still in the folder.
    Refused,
}

#[derive(Serialize, utoipa::ToSchema)]
struct ImportOut {
    handoff_id: i64,
    grab_id: i64,
    rg_mbid: String,
    /// From MusicBrainz; null when the replica no longer has the group.
    artist: Option<String>,
    title: Option<String>,
    result: ImportResult,
    /// The folder is still on disk with nothing left to import.
    leftover: bool,
    importer: Option<String>,
    /// accepted | failed: what the importer answered; null while waiting.
    outcome: Option<String>,
    /// The importer's answer: the tail of beets' output for `command`.
    detail: Option<String>,
    /// When the importer answered, or when the hand-off started.
    at: String,
    peer: String,
    /// The folder's name under `coda/`.
    folder: String,
    /// Bytes on disk now; null when the folder is gone.
    folder_bytes: Option<u64>,
    audio_files: u32,
    /// Audio files the grabbed candidate listed; null when its listing could
    /// not be read.
    listed_audio_files: Option<u32>,
    /// The audio files in the folder now, relative to it and sorted; empty
    /// when the folder is gone.  What actually arrived, which can be fewer
    /// than the grabbed candidate listed.
    audio_names: Vec<String>,
    /// For a duplicate: the same-named albums beets holds.
    library_albums: Vec<LibraryAlbumOut>,
    /// The release the next import uses.
    release_mbid: Option<String>,
    /// True when a person chose `release_mbid` here.
    release_chosen: bool,
}

#[derive(Serialize, utoipa::ToSchema)]
struct ImportCounts {
    all: usize,
    imported: usize,
    owned: usize,
    refused: usize,
    incomplete: usize,
    duplicate: usize,
    leftover: usize,
}

#[derive(Serialize, utoipa::ToSchema)]
struct ImportsOut {
    counts: ImportCounts,
    /// Bytes held by the leftover folders.
    leftover_bytes: u64,
    /// Rows in the chosen tab, before paging.
    total: usize,
    rows: Vec<ImportOut>,
}

#[derive(Deserialize, Clone, Copy, PartialEq, Eq, utoipa::ToSchema)]
#[serde(rename_all = "snake_case")]
enum ImportTab {
    All,
    Imported,
    Owned,
    Refused,
    Incomplete,
    Duplicate,
    Leftover,
}

#[derive(Deserialize, utoipa::IntoParams)]
struct ImportsQuery {
    /// Which rows: all (default), imported, owned, refused, incomplete,
    /// duplicate or leftover.
    #[param(inline)]
    tab: Option<ImportTab>,
    /// 1-based page (default 1).
    page: Option<usize>,
    /// Rows per page (default 50, at most 200).
    per_page: Option<usize>,
}

/// A folder's size and audio count, or None when it is gone.
#[derive(Clone, Copy)]
struct Folder {
    bytes: u64,
    audio: u32,
}

/// None for something that is gone: an importer or slskd can remove files
/// during a walk.  Every other failure is a 503 naming the path, because audio
/// that cannot be seen would read as imported and its folder as safe to delete.
fn unless_gone<T>(path: &FsPath, r: std::io::Result<T>) -> ApiResult<Option<T>> {
    match r {
        Ok(v) => Ok(Some(v)),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(ApiError(
            StatusCode::SERVICE_UNAVAILABLE,
            format!(
                "coda cannot read {}: {e}. Check that coda can read everything \
                 in CODA_DOWNLOAD_DIR.",
                path.display()
            ),
        )),
    }
}

/// Call `visit` with each file under `dir`, subfolders included.  False when
/// `dir` is gone.
fn walk(dir: &FsPath, mut visit: impl FnMut(&FsPath, u64)) -> ApiResult<bool> {
    if unless_gone(dir, std::fs::metadata(dir))?.is_none() {
        return Ok(false);
    }
    let mut stack = vec![dir.to_path_buf()];
    while let Some(d) = stack.pop() {
        let Some(entries) = unless_gone(&d, std::fs::read_dir(&d))? else {
            continue;
        };
        for e in entries {
            let Some(e) = unless_gone(&d, e)? else {
                continue;
            };
            let path = e.path();
            let Some(meta) = unless_gone(&path, e.metadata())? else {
                continue;
            };
            if meta.is_dir() {
                stack.push(path);
            } else {
                visit(&path, meta.len());
            }
        }
    }
    Ok(true)
}

fn is_audio_path(p: &FsPath) -> bool {
    p.file_name()
        .is_some_and(|n| is_audio(&n.to_string_lossy(), None))
}

fn scan(dir: &FsPath) -> ApiResult<Option<Folder>> {
    let mut f = Folder { bytes: 0, audio: 0 };
    let found = walk(dir, |p, len| {
        f.bytes += len;
        f.audio += u32::from(is_audio_path(p));
    })?;
    Ok(found.then_some(f))
}

/// The audio files under `dir`, relative to it, sorted.  Only the page's rows
/// need names, so `scan` keeps counting and this runs for at most 200 folders.
fn audio_names(dir: &FsPath) -> ApiResult<Vec<String>> {
    let mut names = Vec::new();
    walk(dir, |p, _| {
        if is_audio_path(p)
            && let Ok(rel) = p.strip_prefix(dir)
        {
            names.push(rel.to_string_lossy().into_owned());
        }
    })?;
    names.sort();
    Ok(names)
}

/// `short`: fewer audio files are in the folder than the grab listed.
fn result_of(outcome: Option<&str>, audio_left: bool, owned: bool, short: bool) -> ImportResult {
    let refused = || {
        if short {
            ImportResult::Incomplete
        } else {
            ImportResult::Refused
        }
    };
    match outcome {
        None => ImportResult::Waiting,
        Some("failed") => refused(),
        _ if !audio_left => ImportResult::Imported,
        _ if owned => ImportResult::Owned,
        _ => refused(),
    }
}

/// Audio files in a candidate's slskd listing, by the same test the folder
/// scan uses; None when the listing does not parse.
fn listed_audio(files: &str) -> Option<u32> {
    let files: Vec<coda_slskd::SlskdFile> = serde_json::from_str(files).ok()?;
    let n = files
        .iter()
        .filter(|f| is_audio(&f.filename, f.extension.as_deref()))
        .count();
    u32::try_from(n).ok()
}

struct Classified {
    row: ImportRow,
    folder: Option<Folder>,
    listed_audio: Option<u32>,
    result: ImportResult,
    leftover: bool,
    /// Same-named beets albums, for a Duplicate.
    library: Vec<BeetsAlbum>,
}

/// `CODA_DOWNLOAD_DIR`, or a 503 that says to set it.
fn configured_downloads(state: &Shared) -> ApiResult<&FsPath> {
    state.download_dir.as_deref().ok_or_else(|| {
        ApiError(
            StatusCode::SERVICE_UNAVAILABLE,
            "CODA_DOWNLOAD_DIR is not set. Set it to slskd's downloads directory \
             as coda sees it, then restart coda."
                .into(),
        )
    })
}

/// Fail unless `downloads` can be read now.  Under a directory that cannot,
/// every folder looks gone, and an album the importer skipped would read as
/// Imported.
fn check_readable(downloads: &FsPath) -> ApiResult<()> {
    // The trailing `.` also needs search permission: a directory that can be
    // listed but not entered hides its folders just the same.
    std::fs::read_dir(downloads.join("."))
        .map(drop)
        .map_err(|e| {
            ApiError(
                StatusCode::SERVICE_UNAVAILABLE,
                format!(
                    "coda cannot read CODA_DOWNLOAD_DIR ({}): {e}. Check that the \
                     directory exists, is mounted, and is readable by coda.",
                    downloads.display()
                ),
            )
        })
}

/// Every hand-off with its result: one coda.db query, one walk of the
/// folders, and one batched beets check for the accepted folders that still
/// hold audio.  503 when `downloads` cannot be read.
async fn classify(state: &Shared, downloads: &FsPath) -> ApiResult<Vec<Classified>> {
    let rows = state.store.import_rows().await?;
    let dirs: Vec<_> = rows
        .iter()
        .map(|r| downloads.join(&r.destination))
        .collect();
    let downloads = downloads.to_path_buf();
    let folders: Vec<Option<Folder>> = tokio::task::spawn_blocking(move || {
        // On every request, since a mount can disappear while coda runs, and
        // again after the walk, in case it did so during it.
        check_readable(&downloads)?;
        let folders = dirs.iter().map(|d| scan(d)).collect::<ApiResult<_>>()?;
        check_readable(&downloads)?;
        Ok::<_, ApiError>(folders)
    })
    .await
    .map_err(|e| ApiError(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))??;

    let unsure: Vec<Uuid> = rows
        .iter()
        .zip(&folders)
        .filter(|(r, f)| r.outcome.as_deref() == Some("accepted") && f.is_some_and(|f| f.audio > 0))
        .filter_map(|(r, _)| Uuid::parse_str(&r.rg_mbid).ok())
        .collect::<HashSet<_>>()
        .into_iter()
        .collect();
    // The list-view check (release group only, one query). at_decision's
    // per-release fallback asks MusicBrainz once per group it misses, which
    // took 25 to 55 s for the ~540 groups beets did not hold.
    let owned = state.hydrator.ownership().listing(&unsure).await;
    if !owned.library_available {
        return Err(ApiError(
            StatusCode::SERVICE_UNAVAILABLE,
            "beets could not be read".into(),
        ));
    }
    let owned = owned.owned;

    let mut out: Vec<Classified> = rows
        .into_iter()
        .zip(folders)
        .map(|(row, folder)| {
            let is_owned = Uuid::parse_str(&row.rg_mbid).is_ok_and(|u| owned.contains(&u));
            let listed_audio = listed_audio(&row.candidate_files);
            let short = folder.zip(listed_audio).is_some_and(|(f, n)| f.audio < n);
            let result = result_of(
                row.outcome.as_deref(),
                folder.is_some_and(|f| f.audio > 0),
                is_owned,
                short,
            );
            let leftover =
                folder.is_some() && matches!(result, ImportResult::Imported | ImportResult::Owned);
            Classified {
                row,
                folder,
                listed_audio,
                result,
                leftover,
                library: Vec::new(),
            }
        })
        .collect();
    mark_duplicates(state, &mut out).await;
    Ok(out)
}

/// Turn Refused into Duplicate where the importer took the folder and beets
/// holds an album of the same names: beets' duplicate check compares names,
/// and its skip exits 0.  One MusicBrainz query for the names and two beets
/// queries.  Either source failing leaves the rows Refused, which is what
/// they were before this check existed.
async fn mark_duplicates(state: &Shared, rows: &mut [Classified]) {
    let taken_not_held = |c: &Classified| {
        c.result == ImportResult::Refused && c.row.outcome.as_deref() == Some("accepted")
    };
    let groups: Vec<Uuid> = rows
        .iter()
        .filter(|c| taken_not_held(c))
        .filter_map(|c| Uuid::parse_str(&c.row.rg_mbid).ok())
        .collect::<HashSet<_>>()
        .into_iter()
        .collect();
    if groups.is_empty() {
        return;
    }
    let found = match state.hydrator.albums_named_like(&groups).await {
        Ok(f) => f,
        Err(e) => {
            tracing::warn!(error = %e, "duplicates not checked");
            return;
        }
    };
    for c in rows.iter_mut().filter(|c| taken_not_held(c)) {
        if let Some(albums) = Uuid::parse_str(&c.row.rg_mbid)
            .ok()
            .and_then(|u| found.get(&u))
        {
            // The group-only ownership check misses an album tagged with
            // this very release but no group id; that is owned, and
            // replacing it would only re-import the same release.
            if albums
                .iter()
                .any(|a| a.mb_albumid.is_some() && a.mb_albumid == c.row.release_mbid)
            {
                c.result = ImportResult::Owned;
                c.leftover = c.folder.is_some();
            } else {
                c.library = albums.clone();
                c.result = ImportResult::Duplicate;
            }
        }
    }
}

/// Every hand-off and what became of it, by tab, newest first.
///
/// One coda.db query, a walk of the download folders (about 0.1 s warm for
/// 1,200), one batched beets check, and one MusicBrainz query for the page.
#[utoipa::path(
    get,
    path = "/api/imports",
    params(ImportsQuery),
    responses(
        (status = 200, description = "Hand-offs by result", body = ImportsOut),
        (status = 401, description = "Not signed in"),
        (status = 503, description = "The downloads directory is not set or cannot be read, or beets could not be read")
    ),
    security(("cookieAuth" = [])),
    tag = "imports"
)]
async fn list_imports(
    State(state): State<Shared>,
    Query(q): Query<ImportsQuery>,
) -> ApiResult<Json<ImportsOut>> {
    let downloads = configured_downloads(&state)?;
    let all = classify(&state, downloads).await?;
    let count = |r: ImportResult| all.iter().filter(|c| c.result == r).count();
    let counts = ImportCounts {
        all: all.len(),
        imported: count(ImportResult::Imported),
        owned: count(ImportResult::Owned),
        refused: count(ImportResult::Refused),
        incomplete: count(ImportResult::Incomplete),
        duplicate: count(ImportResult::Duplicate),
        leftover: all.iter().filter(|c| c.leftover).count(),
    };
    let leftover_bytes = all
        .iter()
        .filter(|c| c.leftover)
        .filter_map(|c| c.folder.map(|f| f.bytes))
        .sum();

    let tab = q.tab.unwrap_or(ImportTab::All);
    let in_tab: Vec<Classified> = all
        .into_iter()
        .filter(|c| match tab {
            ImportTab::All => true,
            ImportTab::Imported => c.result == ImportResult::Imported,
            ImportTab::Owned => c.result == ImportResult::Owned,
            ImportTab::Refused => c.result == ImportResult::Refused,
            ImportTab::Incomplete => c.result == ImportResult::Incomplete,
            ImportTab::Duplicate => c.result == ImportResult::Duplicate,
            ImportTab::Leftover => c.leftover,
        })
        .collect();
    let total = in_tab.len();
    let per_page = q.per_page.unwrap_or(50).clamp(1, 200);
    let page: Vec<Classified> = in_tab
        .into_iter()
        .skip((q.page.unwrap_or(1).max(1) - 1) * per_page)
        .take(per_page)
        .collect();

    let ids: Vec<Uuid> = page
        .iter()
        .filter_map(|c| Uuid::parse_str(&c.row.rg_mbid).ok())
        .collect();
    let meta = state.hydrator.hydrate_page(&ids).await;
    let dirs: Vec<_> = page
        .iter()
        .map(|c| downloads.join(&c.row.destination))
        .collect();
    let downloads = downloads.to_path_buf();
    let names: Vec<Vec<String>> = tokio::task::spawn_blocking(move || {
        let names = dirs
            .iter()
            .map(|d| audio_names(d))
            .collect::<ApiResult<_>>()?;
        check_readable(&downloads)?;
        Ok::<_, ApiError>(names)
    })
    .await
    .map_err(|e| ApiError(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))??;
    let rows = page
        .into_iter()
        .zip(names)
        .map(|(c, audio_names)| {
            let m = Uuid::parse_str(&c.row.rg_mbid)
                .ok()
                .and_then(|u| meta.get(&u))
                .and_then(|h| h.meta.as_ref());
            let r = c.row;
            ImportOut {
                handoff_id: r.handoff_id,
                grab_id: r.grab_id,
                artist: m.map(|m| m.artist.clone()),
                title: m.map(|m| m.title.clone()),
                result: c.result,
                leftover: c.leftover,
                importer: r.importer,
                outcome: r.outcome,
                detail: r.detail,
                at: r.at,
                peer: r.peer,
                folder: r
                    .destination
                    .strip_prefix("coda/")
                    .unwrap_or(&r.destination)
                    .to_string(),
                folder_bytes: c.folder.map(|f| f.bytes),
                audio_files: c.folder.map_or(0, |f| f.audio),
                audio_names,
                listed_audio_files: c.listed_audio,
                library_albums: c.library.into_iter().map(Into::into).collect(),
                release_mbid: r.release_mbid,
                release_chosen: r.release_chosen,
                rg_mbid: r.rg_mbid,
            }
        })
        .collect();
    Ok(Json(ImportsOut {
        counts,
        leftover_bytes,
        total,
        rows,
    }))
}

#[derive(Serialize, utoipa::ToSchema)]
struct DeletedOut {
    deleted: usize,
    /// Folders slskd could not delete, with why.
    failed: Vec<String>,
}

/// Delete `destinations` through slskd, which owns the downloads directory.
/// Only coda's own `coda/<wanted>-<batch8>` folders are ever sent.
async fn delete_through_slskd(state: &Shared, destinations: &[String]) -> ApiResult<DeletedOut> {
    let Some(grabber) = &state.grabber else {
        return Err(ApiError(
            StatusCode::SERVICE_UNAVAILABLE,
            "slskd is not configured (CODA_SLSKD_API_KEY is unset)".into(),
        ));
    };
    let writer = grabber
        .gate
        .try_acquire()
        .await
        .map_err(|e| ApiError(StatusCode::CONFLICT, e.to_string()))?;
    let mut out = DeletedOut {
        deleted: 0,
        failed: Vec::new(),
    };
    for d in destinations {
        let ours = d
            .strip_prefix("coda/")
            .is_some_and(|seg| !seg.contains('/') && is_grab_segment(seg));
        if !ours {
            out.failed.push(format!("{d}: not a coda folder"));
            continue;
        }
        match writer.delete_download_directory(d).await {
            Ok(DirectoryDelete::Deleted | DirectoryDelete::Missing) => out.deleted += 1,
            Ok(DirectoryDelete::Forbidden) => out.failed.push(format!(
                "{d}: slskd refused (is remote_file_management on?)"
            )),
            Err(e) => out.failed.push(format!("{d}: {e:#}")),
        }
    }
    tracing::info!(
        deleted = out.deleted,
        failed = out.failed.len(),
        "deleted import folders"
    );
    Ok(out)
}

#[derive(Deserialize, Clone, Copy, PartialEq, Eq, utoipa::ToSchema)]
#[serde(rename_all = "snake_case")]
enum BulkTab {
    Leftover,
    Incomplete,
}

#[derive(Deserialize, utoipa::IntoParams)]
struct BulkDeleteQuery {
    /// leftover: imported or already owned, still on disk.  incomplete:
    /// partial downloads beets did not import.
    #[param(inline)]
    tab: BulkTab,
}

/// Delete every folder in one tab.
#[utoipa::path(
    post,
    path = "/api/imports/delete",
    params(BulkDeleteQuery),
    responses(
        (status = 200, description = "What was deleted", body = DeletedOut),
        (status = 401, description = "Not signed in"),
        (status = 409, description = "Acquisition is paused"),
        (status = 503, description = "The downloads directory is not set or cannot be read, or slskd or beets is unavailable")
    ),
    security(("cookieAuth" = [])),
    tag = "imports"
)]
async fn delete_tab(
    State(state): State<Shared>,
    Query(q): Query<BulkDeleteQuery>,
) -> ApiResult<Json<DeletedOut>> {
    // Recomputed here, not taken from the page: a folder that gained audio
    // or a hand-off that was requeued since leaves the tab.
    let dirs: Vec<String> = classify(&state, configured_downloads(&state)?)
        .await?
        .into_iter()
        .filter(|c| match q.tab {
            BulkTab::Leftover => c.leftover,
            BulkTab::Incomplete => c.result == ImportResult::Incomplete && c.folder.is_some(),
        })
        .map(|c| c.row.destination)
        .collect();
    Ok(Json(delete_through_slskd(&state, &dirs).await?))
}

/// Delete one hand-off's folder, whatever is in it.
#[utoipa::path(
    post,
    path = "/api/handoffs/{id}/folder/delete",
    params(("id" = i64, Path, description = "Handoff id")),
    responses(
        (status = 200, description = "What was deleted", body = DeletedOut),
        (status = 401, description = "Not signed in"),
        (status = 404, description = "No such hand-off"),
        (status = 409, description = "The importer has not answered yet, or acquisition is paused"),
        (status = 503, description = "slskd or beets is unavailable")
    ),
    security(("cookieAuth" = [])),
    tag = "imports"
)]
async fn delete_folder(
    State(state): State<Shared>,
    Path(id): Path<i64>,
) -> ApiResult<Json<DeletedOut>> {
    let row = state
        .store
        .import_rows()
        .await?
        .into_iter()
        .find(|r| r.handoff_id == id)
        .ok_or_else(|| ApiError(StatusCode::NOT_FOUND, "no such hand-off".into()))?;
    // An unanswered hand-off may be importing from this folder right now.
    if row.outcome.is_none() {
        return Err(ApiError(
            StatusCode::CONFLICT,
            "the importer has not answered yet".into(),
        ));
    }
    Ok(Json(
        delete_through_slskd(&state, &[row.destination]).await?,
    ))
}

#[cfg(test)]
mod tests {
    use std::os::unix::fs::PermissionsExt;
    use std::sync::Arc;

    use axum::body::Body;
    use axum::http::Request;
    use coda_core::{AttemptResult, NewCandidate, WantedSource};
    use serde_json::Value;
    use tower::ServiceExt;

    use super::*;
    use crate::routes::build_app;

    #[test]
    fn result_reads_the_answer_then_the_disk_then_beets() {
        use ImportResult::*;
        assert_eq!(result_of(None, true, false, true), Waiting);
        assert_eq!(result_of(Some("failed"), false, true, false), Refused);
        assert_eq!(result_of(Some("failed"), true, false, true), Incomplete);
        assert_eq!(result_of(Some("accepted"), false, false, true), Imported);
        assert_eq!(result_of(Some("accepted"), true, true, true), Owned);
        assert_eq!(
            result_of(Some("accepted"), true, false, false),
            Refused,
            "taken, audio still there, beets has nothing: beets skipped it"
        );
        assert_eq!(
            result_of(Some("accepted"), true, false, true),
            Incomplete,
            "and fewer files than the grab listed: a partial download"
        );
    }

    #[test]
    fn audio_names_lists_what_arrived_under_subfolders() {
        let dir = std::env::temp_dir().join(format!("coda-names-{}", Uuid::new_v4()));
        std::fs::create_dir_all(dir.join("CD2")).unwrap();
        for f in ["03.flac", "CD2/01.flac", "cover.jpg"] {
            std::fs::write(dir.join(f), b"x").unwrap();
        }
        assert_eq!(audio_names(&dir).unwrap(), ["03.flac", "CD2/01.flac"]);
        assert!(audio_names(&dir.join("gone")).unwrap().is_empty());
        std::fs::remove_dir_all(&dir).unwrap();
    }

    /// Album `i` handed off from `downloads`, holding `files`; no `files`
    /// means no folder.  `listing` is the slskd listing it was grabbed from.
    async fn handoff(
        s: &coda_core::Store,
        downloads: &FsPath,
        i: usize,
        outcome: Option<&str>,
        listing: &str,
        files: &[&str],
    ) -> i64 {
        let rg = format!("0d1b9a5e-0000-4000-8000-00000000000{i}");
        s.add_wanted(&rg, WantedSource::Manual, None).await.unwrap();
        let w = s.wanted_by_rg_mbid(&rg).await.unwrap().unwrap().id;
        let attempt = s.add_attempt(w, &s.now_iso()).await.unwrap();
        let cand = NewCandidate {
            username: "peer".into(),
            remote_folder: "@@peer\\Album".into(),
            files: listing.into(),
            score: 0.99,
            score_breakdown: "{}".into(),
            reasons: "[]".into(),
            matched_release_mbid: Some(format!("11111111-0000-4000-8000-00000000000{i}")),
            verdict: "auto_grab".into(),
        };
        let result = AttemptResult {
            outcome: "candidates".into(),
            reason: None,
            queries: vec![],
            slskd_search_ids: vec![],
            response_count: 0,
            file_count: 0,
        };
        s.finish_attempt(attempt, &s.now_iso(), &result, &[cand])
            .await
            .unwrap();
        let (rows, _) = s.untried_candidates(w).await.unwrap();
        let dest = format!("coda/{w}-0000000{i} Album");
        let g = s
            .insert_grab(w, rows[0].id, &format!("b{i}"), &dest)
            .await
            .unwrap();
        if !files.is_empty() {
            let dir = downloads.join(&dest).join("CD1");
            std::fs::create_dir_all(&dir).unwrap();
            for f in files {
                std::fs::write(dir.join(f), b"12345").unwrap();
            }
        }
        let h = s
            .claim_handoff(g, &format!("/downloads/{dest}"), "command")
            .await
            .unwrap()
            .unwrap();
        if let Some(o) = outcome {
            s.record_handoff_outcome(h, o, "beets said so", None)
                .await
                .unwrap();
        }
        h
    }

    async fn call(state: &Shared, method: &str, uri: &str) -> (u16, Value) {
        let req = Request::builder()
            .method(method)
            .uri(uri)
            .body(Body::empty())
            .unwrap();
        let resp = build_app(state.clone(), false).oneshot(req).await.unwrap();
        let status = resp.status().as_u16();
        let bytes = axum::body::to_bytes(resp.into_body(), usize::MAX)
            .await
            .unwrap();
        (status, serde_json::from_slice(&bytes).unwrap())
    }

    /// An unset or unreadable downloads directory is a 503 that says what to
    /// fix, not a list where an accepted hand-off whose folder cannot be seen
    /// reads as imported.
    #[tokio::test]
    async fn no_downloads_directory_is_a_503_not_an_import() {
        const LIST: (&str, &str) = ("GET", "/api/imports");
        const DELETE: (&str, &str) = ("POST", "/api/imports/delete?tab=leftover");
        let mut state = crate::test_state().await;
        let downloads = std::env::temp_dir().join(format!("coda-imports-{}", Uuid::new_v4()));
        handoff(&state.store, &downloads, 0, Some("accepted"), "[]", &[]).await;
        handoff(
            &state.store,
            &downloads,
            1,
            Some("failed"),
            "[]",
            &["01.flac"],
        )
        .await;

        for (method, uri) in [LIST, DELETE] {
            let (status, body) = call(&state, method, uri).await;
            assert_eq!(status, 503, "{uri}: {body}");
            assert_eq!(
                body["error"],
                "CODA_DOWNLOAD_DIR is not set. Set it to slskd's downloads directory \
                 as coda sees it, then restart coda."
            );
        }

        // Missing, a file, and a directory that lists but cannot be entered.
        let missing = downloads.join("missing");
        let file = downloads.join("file");
        std::fs::write(&file, b"x").unwrap();
        let closed = downloads.join("closed");
        std::fs::create_dir(&closed).unwrap();
        std::fs::set_permissions(&closed, std::fs::Permissions::from_mode(0o600)).unwrap();
        for (dir, why) in [
            (&missing, "No such file or directory"),
            (&file, "Not a directory"),
            (&closed, "Permission denied"),
        ] {
            Arc::get_mut(&mut state).unwrap().download_dir = Some(dir.clone());
            for (method, uri) in [LIST, DELETE] {
                let (status, body) = call(&state, method, uri).await;
                assert_eq!(status, 503, "{uri}: {body}");
                let error = body["error"].as_str().unwrap();
                let named = format!("CODA_DOWNLOAD_DIR ({}): {why}", dir.display());
                assert!(error.contains(&named), "{uri}: {error}");
            }
        }

        Arc::get_mut(&mut state).unwrap().download_dir = Some(downloads.clone());
        let (status, body) = call(&state, LIST.0, LIST.1).await;
        assert_eq!(status, 200, "{body}");
        let rows = body["rows"].as_array().unwrap();
        let by = |result: &str| rows.iter().find(|r| r["result"] == result).unwrap();
        assert_eq!(by("imported")["folder_bytes"], Value::Null);
        assert_eq!(by("refused")["folder_bytes"], 5);
        assert_eq!(by("refused")["audio_names"][0], "CD1/01.flac");
        std::fs::remove_dir_all(&downloads).unwrap();
    }

    /// Audio coda cannot see is not audio that was imported: neither listed as
    /// such nor offered for deletion.
    #[tokio::test]
    async fn an_unreadable_album_folder_is_a_503_not_an_import() {
        let mut state = crate::test_state().await;
        let downloads = std::env::temp_dir().join(format!("coda-imports-{}", Uuid::new_v4()));
        handoff(
            &state.store,
            &downloads,
            0,
            Some("accepted"),
            "[]",
            &["01.flac"],
        )
        .await;
        let album = std::fs::read_dir(downloads.join("coda"))
            .unwrap()
            .next()
            .unwrap()
            .unwrap()
            .path();
        let cd = album.join("CD1");
        std::fs::set_permissions(&cd, std::fs::Permissions::from_mode(0o000)).unwrap();
        Arc::get_mut(&mut state).unwrap().download_dir = Some(downloads.clone());

        for (method, uri) in [
            ("GET", "/api/imports"),
            ("POST", "/api/imports/delete?tab=leftover"),
        ] {
            let (status, body) = call(&state, method, uri).await;
            assert_eq!(status, 503, "{uri}: {body}");
            let named = format!("cannot read {}: Permission denied", cd.display());
            assert!(body["error"].as_str().unwrap().contains(&named), "{body}");
        }
        std::fs::set_permissions(&cd, std::fs::Permissions::from_mode(0o700)).unwrap();
        std::fs::remove_dir_all(&downloads).unwrap();
    }

    /// Five hand-offs against real folders: refused with its audio, imported
    /// with only artwork left, imported and cleaned up, unanswered, and one
    /// of the two listed tracks arrived.
    #[tokio::test]
    async fn classify_reads_each_folder() {
        // The last grab listed two tracks; one arrived.
        const TWO_TRACKS: &str = r#"[{"code":1,"filename":"@@peer\\Album\\01.flac","size":5},
            {"code":1,"filename":"@@peer\\Album\\02.flac","size":5},
            {"code":1,"filename":"@@peer\\Album\\cover.jpg","size":5}]"#;
        let state = crate::test_state().await;
        let downloads = std::env::temp_dir().join(format!("coda-imports-{}", Uuid::new_v4()));
        let mut handoffs = Vec::new();
        for (i, (outcome, listing, files)) in [
            (
                Some("failed"),
                "[]",
                &["01.flac", "02.flac", "cover.jpg"][..],
            ),
            (Some("accepted"), "[]", &["cover.jpg"][..]),
            (Some("accepted"), "[]", &[][..]),
            (None, "[]", &["01.flac"][..]),
            // "failed", not "accepted": the test state has no beets to ask.
            (Some("failed"), TWO_TRACKS, &["01.flac"][..]),
        ]
        .into_iter()
        .enumerate()
        {
            handoffs.push(handoff(&state.store, &downloads, i, outcome, listing, files).await);
        }

        let got = classify(&state, &downloads).await.unwrap();
        let by = |h: i64| got.iter().find(|c| c.row.handoff_id == h).unwrap();
        let refused = by(handoffs[0]);
        assert!(refused.result == ImportResult::Refused && !refused.leftover);
        let f = refused.folder.unwrap();
        assert_eq!((f.bytes, f.audio), (15, 2), "subfolders count");

        let artwork = by(handoffs[1]);
        assert!(artwork.result == ImportResult::Imported && artwork.leftover);
        assert_eq!(artwork.folder.unwrap().audio, 0);

        let gone = by(handoffs[2]);
        assert!(gone.result == ImportResult::Imported && !gone.leftover);
        assert!(gone.folder.is_none());

        let partial = by(handoffs[4]);
        assert!(partial.result == ImportResult::Incomplete && !partial.leftover);
        assert_eq!(partial.listed_audio, Some(2), "the cover is not audio");

        let waiting = by(handoffs[3]);
        assert!(waiting.result == ImportResult::Waiting && !waiting.leftover);
        assert_eq!(
            waiting.row.release_mbid.as_deref(),
            Some("11111111-0000-4000-8000-000000000003")
        );
        std::fs::remove_dir_all(&downloads).unwrap();
    }
}
