//! Grabbing a candidate by hand, the auto-grab floor, and retrying a
//! hand-off the importer refused (plan §Stage 4 Enqueue, §Stage 5).

use axum::Json;
use axum::extract::{Path, State};
use axum::http::StatusCode;
use serde::{Deserialize, Serialize};
use utoipa_axum::router::OpenApiRouter;
use utoipa_axum::routes;

use crate::Shared;
use crate::error::{ApiError, ApiResult};
use crate::grab::{GrabMode, GrabOutcome};

pub(crate) fn router() -> OpenApiRouter<Shared> {
    OpenApiRouter::new()
        .routes(routes!(grab_candidate))
        .routes(routes!(retry_handoff))
        .routes(routes!(dismiss_grab))
        .routes(routes!(get_floor, set_floor))
        .routes(routes!(get_limits, set_limits))
}

/// What a grab request did.
#[derive(Serialize, utoipa::ToSchema)]
struct GrabResultOut {
    /// enqueued | pending | failed | owned
    outcome: String,
    grab_id: Option<i64>,
    reason: Option<String>,
}

/// Grab one stored candidate now, whatever its verdict.
///
/// Ownership is re-checked against beets first; if the album arrived since
/// the search the item becomes owned and nothing is downloaded.  A failed
/// enqueue supersedes the candidate and the answer says why.
#[utoipa::path(
    post,
    path = "/api/candidates/{id}/grab",
    params(("id" = i64, Path, description = "Candidate id")),
    responses(
        (status = 200, description = "Grab attempted", body = GrabResultOut),
        (status = 401, description = "Not signed in"),
        (status = 404, description = "No such candidate"),
        (status = 409, description = "Paused, already grabbing, no disk space, or the candidate was superseded"),
        (status = 503, description = "slskd is not configured")
    ),
    security(("cookieAuth" = [])),
    tag = "grabs"
)]
async fn grab_candidate(
    State(state): State<Shared>,
    Path(id): Path<i64>,
) -> ApiResult<Json<GrabResultOut>> {
    let Some(grabber) = &state.grabber else {
        return Err(ApiError(
            StatusCode::SERVICE_UNAVAILABLE,
            "slskd is not configured (CODA_SLSKD_API_KEY is unset)".into(),
        ));
    };
    let out = match grabber.grab(id, GrabMode::Manual).await? {
        GrabOutcome::Enqueued { grab_id } => GrabResultOut {
            outcome: "enqueued".into(),
            grab_id: Some(grab_id),
            reason: None,
        },
        GrabOutcome::Pending { grab_id, reason } => GrabResultOut {
            outcome: "pending".into(),
            grab_id: Some(grab_id),
            reason: Some(reason),
        },
        GrabOutcome::Failed {
            grab_id, reason, ..
        } => GrabResultOut {
            outcome: "failed".into(),
            grab_id: Some(grab_id),
            reason: Some(reason),
        },
        GrabOutcome::Owned(reason) => GrabResultOut {
            outcome: "owned".into(),
            grab_id: None,
            reason: Some(reason),
        },
        GrabOutcome::Refused(reason) => return Err(ApiError(StatusCode::CONFLICT, reason)),
        GrabOutcome::NotFound => {
            return Err(ApiError(StatusCode::NOT_FOUND, "no such candidate".into()));
        }
    };
    Ok(Json(out))
}

/// Which release to import as; absent keeps coda's match (or an earlier choice).
#[derive(Deserialize, utoipa::ToSchema)]
struct RetryIn {
    release_mbid: Option<String>,
    /// What to do about a same-named album the library already holds,
    /// instead of skipping this import as a duplicate (ADR 0012).
    duplicate_action: Option<DuplicateAction>,
}

#[derive(Deserialize, Clone, Copy, utoipa::ToSchema)]
#[serde(rename_all = "snake_case")]
enum DuplicateAction {
    /// Import beside it.
    Keep,
    /// Replace it: beets deletes the old album's files.
    Remove,
}

impl DuplicateAction {
    fn as_str(self) -> &'static str {
        match self {
            Self::Keep => "keep",
            Self::Remove => "remove",
        }
    }
}

/// Send an answered hand-off through the importer again: a retry of a
/// refusal, or an import as another release from the Imports page.
#[utoipa::path(
    post,
    path = "/api/handoffs/{id}/retry",
    params(("id" = i64, Path, description = "Handoff id")),
    request_body(content = Option<RetryIn>, description = "Optional release to import as"),
    responses(
        (status = 204, description = "Queued for the next monitor pass"),
        (status = 401, description = "Not signed in"),
        (status = 409, description = "No answered hand-off with that id"),
        (status = 422, description = "release_mbid is not a UUID, or replacing as another group's release"),
        (status = 503, description = "MusicBrainz is unavailable to check a replace")
    ),
    security(("cookieAuth" = [])),
    tag = "grabs"
)]
async fn retry_handoff(
    State(state): State<Shared>,
    Path(id): Path<i64>,
    body: Option<Json<RetryIn>>,
) -> ApiResult<StatusCode> {
    let (release, duplicate) = body.map_or((None, None), |Json(b)| {
        (
            b.release_mbid,
            b.duplicate_action.map(DuplicateAction::as_str),
        )
    });
    // Stored canonical (lowercase), as MusicBrainz and beets write ids.
    let release = match release.as_deref().map(uuid::Uuid::parse_str) {
        None => None,
        Some(Ok(u)) => Some(u.to_string()),
        Some(Err(_)) => {
            return Err(ApiError(
                StatusCode::UNPROCESSABLE_ENTITY,
                format!("{:?} is not a release id", release.unwrap_or_default()),
            ));
        }
    };
    // beets finds the duplicate by the names of the release it imports as.
    // The page confirmed a copy found by this group's names, so a release
    // from another group could make beets remove an album nobody was shown.
    // That includes one stored by an earlier retry when this one names none,
    // so the checked release is the one written, not whatever is stored by
    // the time the update runs.
    let release = if duplicate == Some("remove") {
        let Some(row) = state
            .store
            .import_rows()
            .await?
            .into_iter()
            .find(|row| row.handoff_id == id)
        else {
            return Err(no_answered_handoff());
        };
        let canonical = |s: &str| uuid::Uuid::parse_str(s).ok().map(|u| u.to_string());
        let effective = release.or_else(|| row.release_mbid.as_deref().and_then(canonical));
        let ours = match (uuid::Uuid::parse_str(&row.rg_mbid).ok(), &effective) {
            (Some(rg), Some(r)) => state
                .hydrator
                .release_mbids(rg)
                .await
                .map_err(|e| ApiError(StatusCode::SERVICE_UNAVAILABLE, e.to_string()))?
                .contains(r),
            _ => false,
        };
        if !ours {
            return Err(ApiError(
                StatusCode::UNPROCESSABLE_ENTITY,
                "replacing needs one of this album's own releases".into(),
            ));
        }
        effective
    } else {
        release
    };
    if state
        .store
        .reset_handoff(id, release.as_deref(), duplicate)
        .await?
    {
        Ok(StatusCode::NO_CONTENT)
    } else {
        Err(no_answered_handoff())
    }
}

fn no_answered_handoff() -> ApiError {
    ApiError(
        StatusCode::CONFLICT,
        "no answered hand-off with that id".into(),
    )
}

/// Hide a stalled or failed grab from Activity.  The
/// grab and its reason stay on the album page.
#[utoipa::path(
    post,
    path = "/api/grabs/{id}/dismiss",
    params(("id" = i64, Path, description = "Grab id")),
    responses(
        (status = 204, description = "Dismissed (or already was)"),
        (status = 401, description = "Not signed in"),
        (status = 409, description = "No stalled or failed grab with that id")
    ),
    security(("cookieAuth" = [])),
    tag = "grabs"
)]
async fn dismiss_grab(State(state): State<Shared>, Path(id): Path<i64>) -> ApiResult<StatusCode> {
    if state.store.dismiss_grab(id).await? {
        Ok(StatusCode::NO_CONTENT)
    } else {
        Err(ApiError(
            StatusCode::CONFLICT,
            "no stalled or failed grab with that id".into(),
        ))
    }
}

/// The score at or above which coda grabs without asking.  Above 1.0 (the
/// default) nothing qualifies: every grab is manual.
#[derive(Serialize, Deserialize, utoipa::ToSchema)]
struct FloorBody {
    auto_grab_floor: f64,
}

/// Read the auto-grab floor.
#[utoipa::path(
    get,
    path = "/api/acquisition/auto-grab-floor",
    responses(
        (status = 200, description = "Current floor", body = FloorBody),
        (status = 401, description = "Not signed in")
    ),
    security(("cookieAuth" = [])),
    tag = "acquisition"
)]
async fn get_floor(State(state): State<Shared>) -> ApiResult<Json<FloorBody>> {
    Ok(Json(FloorBody {
        auto_grab_floor: state.store.auto_grab_floor().await?,
    }))
}

/// Set the auto-grab floor.  Applies to the next search; stored verdicts
/// keep the floor they were scored under.
#[utoipa::path(
    put,
    path = "/api/acquisition/auto-grab-floor",
    request_body = FloorBody,
    responses(
        (status = 200, description = "New floor", body = FloorBody),
        (status = 400, description = "Not a finite non-negative number"),
        (status = 401, description = "Not signed in")
    ),
    security(("cookieAuth" = [])),
    tag = "acquisition"
)]
async fn set_floor(
    State(state): State<Shared>,
    Json(body): Json<FloorBody>,
) -> ApiResult<Json<FloorBody>> {
    if !body.auto_grab_floor.is_finite() || body.auto_grab_floor < 0.0 {
        return Err(ApiError(
            StatusCode::BAD_REQUEST,
            "auto_grab_floor must be a finite number >= 0".into(),
        ));
    }
    state
        .store
        .set_setting(
            coda_core::AUTO_GRAB_FLOOR_KEY,
            &body.auto_grab_floor.to_string(),
        )
        .await?;
    Ok(Json(body))
}

/// How much auto-grab may download.
#[derive(Serialize, Deserialize, utoipa::ToSchema)]
struct LimitsBody {
    /// Downloads in flight at once before auto-grab waits; null is no limit.
    max_active_grabs: Option<i64>,
    /// Auto-grabs started in any rolling 24 hours; null is no limit.
    max_auto_grabs_per_day: Option<i64>,
}

/// Read the auto-grab limits.
#[utoipa::path(
    get,
    path = "/api/acquisition/auto-grab-limits",
    responses(
        (status = 200, description = "Current limits", body = LimitsBody),
        (status = 401, description = "Not signed in")
    ),
    security(("cookieAuth" = [])),
    tag = "acquisition"
)]
async fn get_limits(State(state): State<Shared>) -> ApiResult<Json<LimitsBody>> {
    let (max_active_grabs, max_auto_grabs_per_day) = state.store.auto_grab_limits().await?;
    Ok(Json(LimitsBody {
        max_active_grabs,
        max_auto_grabs_per_day,
    }))
}

/// Set the auto-grab limits.  0 stops auto-grab without touching the floor;
/// null removes that limit.
#[utoipa::path(
    put,
    path = "/api/acquisition/auto-grab-limits",
    request_body = LimitsBody,
    responses(
        (status = 200, description = "New limits", body = LimitsBody),
        (status = 400, description = "Negative"),
        (status = 401, description = "Not signed in")
    ),
    security(("cookieAuth" = [])),
    tag = "acquisition"
)]
async fn set_limits(
    State(state): State<Shared>,
    Json(body): Json<LimitsBody>,
) -> ApiResult<Json<LimitsBody>> {
    if body.max_active_grabs.is_some_and(|n| n < 0)
        || body.max_auto_grabs_per_day.is_some_and(|n| n < 0)
    {
        return Err(ApiError(
            StatusCode::BAD_REQUEST,
            "limits must be >= 0".into(),
        ));
    }
    state
        .store
        .set_setting(
            coda_core::MAX_ACTIVE_GRABS_KEY,
            &limit_value(body.max_active_grabs),
        )
        .await?;
    state
        .store
        .set_setting(
            coda_core::MAX_AUTO_GRABS_PER_DAY_KEY,
            &limit_value(body.max_auto_grabs_per_day),
        )
        .await?;
    Ok(Json(body))
}

fn limit_value(limit: Option<i64>) -> String {
    limit.map_or_else(|| coda_core::NO_LIMIT.to_string(), |n| n.to_string())
}

/// One grab with its hand-off, for the album and wanted pages.
#[derive(Serialize, utoipa::ToSchema)]
pub(crate) struct GrabOut {
    id: i64,
    candidate_id: i64,
    batch_id: String,
    destination: String,
    /// pending | enqueued | downloading | downloaded | complete | stalled |
    /// failed | cancelled
    state: String,
    reason: Option<String>,
    bytes_transferred: i64,
    bytes_total: i64,
    min_place_in_queue: Option<i64>,
    enqueued_at: String,
    pub(crate) last_progress_at: String,
    pub(crate) finished_at: Option<String>,
    /// When the user cleared it from Activity; null if never.
    dismissed_at: Option<String>,
    album_dir: Option<String>,
    handoff: Option<HandoffOut>,
}

#[derive(Serialize, utoipa::ToSchema)]
pub(crate) struct HandoffOut {
    id: i64,
    importer: Option<String>,
    local_dir: String,
    /// accepted | failed; null while waiting for an answer.
    outcome: Option<String>,
    detail: Option<String>,
    external_id: Option<String>,
    at: String,
    finished_at: Option<String>,
}

/// Every grab for a wanted item, newest first.
pub(crate) async fn grabs_out(
    store: &coda_core::Store,
    wanted_id: i64,
) -> Result<Vec<GrabOut>, coda_core::Error> {
    let mut out = Vec::new();
    for g in store.grabs_for_wanted(wanted_id).await? {
        out.push(grab_out(store, g).await?);
    }
    Ok(out)
}

/// One grab with its latest hand-off.
pub(crate) async fn grab_out(
    store: &coda_core::Store,
    g: coda_core::Grab,
) -> Result<GrabOut, coda_core::Error> {
    let handoff = store.handoff_for_grab(g.id).await?.map(|h| HandoffOut {
        id: h.id,
        importer: h.importer,
        local_dir: h.local_dir,
        // Rows from before ADR 0007 carry only betanin_status.
        outcome: h.outcome.or_else(|| {
            h.betanin_status.map(|s| {
                if (200..300).contains(&s) {
                    "accepted".to_string()
                } else {
                    "failed".to_string()
                }
            })
        }),
        detail: h.detail.or(h.betanin_body),
        external_id: h.external_id,
        at: h.at,
        finished_at: h.finished_at,
    });
    Ok(GrabOut {
        id: g.id,
        candidate_id: g.candidate_id,
        batch_id: g.batch_id,
        destination: g.destination,
        state: g.state,
        reason: g.reason,
        bytes_transferred: g.bytes_transferred,
        bytes_total: g.bytes_total,
        min_place_in_queue: g.min_place_in_queue,
        enqueued_at: g.enqueued_at,
        last_progress_at: g.last_progress_at,
        finished_at: g.finished_at,
        dismissed_at: g.dismissed_at,
        album_dir: g.album_dir,
        handoff,
    })
}

#[cfg(test)]
mod tests {
    use axum::body::Body;
    use axum::http::Request;
    use tower::ServiceExt;

    use super::*;

    #[tokio::test]
    async fn grab_without_slskd_is_503_and_floor_round_trips() {
        let state = crate::test_state().await;
        let app = crate::routes::build_app(state.clone(), false);
        let res = app
            .clone()
            .oneshot(
                Request::post("/api/candidates/1/grab")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(res.status(), StatusCode::SERVICE_UNAVAILABLE);

        assert_eq!(state.store.auto_grab_floor().await.unwrap(), 2.0);
        let res = app
            .clone()
            .oneshot(
                Request::put("/api/acquisition/auto-grab-floor")
                    .header("content-type", "application/json")
                    .body(Body::from(r#"{"auto_grab_floor":0.85}"#))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(res.status(), StatusCode::OK);
        assert_eq!(state.store.auto_grab_floor().await.unwrap(), 0.85);
        let res = app
            .oneshot(
                Request::put("/api/acquisition/auto-grab-floor")
                    .header("content-type", "application/json")
                    .body(Body::from(r#"{"auto_grab_floor":-1}"#))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(res.status(), StatusCode::BAD_REQUEST);
    }

    /// Replace is refused as another group's release, since beets would look
    /// for a duplicate by names nobody confirmed, and stored as the group's
    /// own. Live: the release check asks the replica.
    #[tokio::test]
    async fn replace_needs_one_of_the_groups_own_releases() {
        use coda_core::{AttemptResult, NewCandidate, WantedSource};
        let Some(state) = crate::hydrator::live_state().await else {
            return;
        };
        let s = &state.store;
        // The Rosebuds - Night of the Furies, and its 2007 US CD.
        let rg = "06ba53e5-8b83-39e2-93c6-dab87e545e50";
        let own = "25a7cd44-8e6e-498f-a4e2-fa158b678317";
        s.add_wanted(rg, WantedSource::Manual, None).await.unwrap();
        let w = s.wanted_by_rg_mbid(rg).await.unwrap().unwrap().id;
        let attempt = s.add_attempt(w, &s.now_iso()).await.unwrap();
        let cand = NewCandidate {
            username: "peer".into(),
            remote_folder: "@@peer\\Album".into(),
            files: "[]".into(),
            score: 0.99,
            score_breakdown: "{}".into(),
            reasons: "[]".into(),
            matched_release_mbid: Some(own.into()),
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
        let dest = format!("coda/{w}-00000000 Album");
        let g = s.insert_grab(w, rows[0].id, "b", &dest).await.unwrap();
        let h = s
            .claim_handoff(g, &format!("/downloads/{dest}"), "command")
            .await
            .unwrap()
            .unwrap();
        s.record_handoff_outcome(h, "accepted", "duplicate-skip", None)
            .await
            .unwrap();

        let app = crate::routes::build_app(state.clone(), false);
        let retry = |release: &str| {
            Request::post(format!("/api/handoffs/{h}/retry"))
                .header("content-type", "application/json")
                .body(Body::from(format!(
                    r#"{{"release_mbid":"{release}","duplicate_action":"remove"}}"#
                )))
                .unwrap()
        };
        // Ted Lucas's release: a real id, another group's.
        let foreign = app
            .clone()
            .oneshot(retry("f70e09fc-99b7-4fee-b712-af16723f7458"))
            .await
            .unwrap();
        assert_eq!(foreign.status(), StatusCode::UNPROCESSABLE_ENTITY);
        assert!(s.unanswered_handoffs().await.unwrap().is_empty());

        // A foreign release stored by a plain retry is not a way around it.
        s.reset_handoff(h, Some("f70e09fc-99b7-4fee-b712-af16723f7458"), None)
            .await
            .unwrap();
        s.record_handoff_outcome(h, "accepted", "duplicate-skip", None)
            .await
            .unwrap();
        let omitted = app
            .clone()
            .oneshot(
                Request::post(format!("/api/handoffs/{h}/retry"))
                    .header("content-type", "application/json")
                    .body(Body::from(r#"{"duplicate_action":"remove"}"#))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(omitted.status(), StatusCode::UNPROCESSABLE_ENTITY);
        assert!(s.unanswered_handoffs().await.unwrap().is_empty());

        // Uppercase is the same id, stored as MusicBrainz writes it.
        let res = app.oneshot(retry(&own.to_uppercase())).await.unwrap();
        assert_eq!(res.status(), StatusCode::NO_CONTENT);
        let pending = s.unanswered_handoffs().await.unwrap();
        assert_eq!(pending[0].duplicate_action.as_deref(), Some("remove"));
        assert_eq!(pending[0].release_mbid.as_deref(), Some(own));

        // An unknown hand-off is a 409, whatever the body asks.
        let missing = crate::routes::build_app(state.clone(), false)
            .oneshot(
                Request::post("/api/handoffs/999999/retry")
                    .header("content-type", "application/json")
                    .body(Body::from(r#"{"duplicate_action":"remove"}"#))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(missing.status(), StatusCode::CONFLICT);
    }
}
