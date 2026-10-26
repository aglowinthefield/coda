//! One album's search: start one, and the detail page that shows why every
//! candidate folder scored the way it did.

use axum::Json;
use axum::extract::{Path, Query, State};
use axum::http::StatusCode;
use serde::{Deserialize, Serialize};
use utoipa_axum::router::OpenApiRouter;
use utoipa_axum::routes;
use uuid::Uuid;

use crate::Shared;
use crate::error::{ApiError, ApiResult};
use crate::routes::grabs::{GrabOut, grabs_out};
use crate::search::{JOB_KIND, Priority, SearchJob};

pub(crate) fn router() -> OpenApiRouter<Shared> {
    OpenApiRouter::new()
        .routes(routes!(start_search))
        .routes(routes!(wanted_detail))
}

#[derive(Serialize, utoipa::ToSchema)]
struct SearchQueuedOut {
    job_id: i64,
}

/// Queue an interactive search for one wanted item.
///
/// The search runs in the job runner; progress arrives on `/api/events` as
/// `job.progress` events and the result on `GET /api/wanted/{id}`.
#[utoipa::path(
    post,
    path = "/api/wanted/{id}/search",
    params(("id" = i64, Path, description = "Wanted item id")),
    responses(
        (status = 202, description = "Search queued", body = SearchQueuedOut),
        (status = 401, description = "Not signed in"),
        (status = 404, description = "No such wanted item"),
        (status = 409, description = "Paused, already searching, or not searchable in its state"),
        (status = 503, description = "slskd is not configured")
    ),
    security(("cookieAuth" = [])),
    tag = "search"
)]
async fn start_search(
    State(state): State<Shared>,
    Path(id): Path<i64>,
) -> ApiResult<(StatusCode, Json<SearchQueuedOut>)> {
    if state.slskd.is_none() {
        return Err(ApiError(
            StatusCode::SERVICE_UNAVAILABLE,
            "slskd is not configured (CODA_SLSKD_API_KEY is unset)".into(),
        ));
    }
    let Some(item) = state.store.get_wanted(id).await? else {
        return Err(ApiError(
            StatusCode::NOT_FOUND,
            "no such wanted item".into(),
        ));
    };
    let conflict = |msg: String| Err(ApiError(StatusCode::CONFLICT, msg));
    if state.store.is_acquisition_paused().await? {
        return conflict("acquisition is paused".into());
    }
    match item.state.as_str() {
        "wanted" | "candidates" | "unavailable" => {}
        "searching" => return conflict("a search is already running".into()),
        other => return conflict(format!("not searchable while {other}")),
    }
    let payload = serde_json::to_string(&SearchJob {
        wanted_id: id,
        priority: Priority::Interactive,
    })?;
    let job_id = state.jobs.enqueue(JOB_KIND, &payload).await?;
    Ok((StatusCode::ACCEPTED, Json(SearchQueuedOut { job_id })))
}

#[derive(Deserialize, utoipa::IntoParams)]
struct DetailQuery {
    /// How many of the latest attempts to include. Default 3.
    #[serde(default = "default_attempts")]
    attempts: i64,
}

fn default_attempts() -> i64 {
    3
}

/// One wanted album: MB metadata and tracklists, ownership, state history and
/// the latest attempts with every candidate considered.
#[derive(Serialize, utoipa::ToSchema)]
struct WantedDetailOut {
    id: i64,
    rg_mbid: String,
    state: String,
    source: String,
    added_at: String,
    // From MusicBrainz at request time; None when the replica lacks the group.
    title: Option<String>,
    artist_credit: Option<String>,
    first_year: Option<i32>,
    primary_type: Option<String>,
    /// Asked of beets at request time.
    owned: bool,
    releases: Vec<ReleaseOut>,
    /// Newest first.
    history: Vec<HistoryOut>,
    /// Newest first.
    attempts: Vec<AttemptOut>,
    /// Every download of this album, newest first, with its hand-off.
    grabs: Vec<GrabOut>,
}

#[derive(Serialize, utoipa::ToSchema)]
struct ReleaseOut {
    release_mbid: String,
    title: String,
    status: Option<String>,
    country: Option<String>,
    date: Option<String>,
    formats: Vec<String>,
    /// Per medium, per track: length in milliseconds, null where MB has none.
    media: Vec<Vec<Option<u32>>>,
}

#[derive(Serialize, utoipa::ToSchema)]
pub(crate) struct HistoryOut {
    from_state: Option<String>,
    to_state: String,
    reason: String,
    actor: String,
    at: String,
}

#[derive(Serialize, utoipa::ToSchema)]
pub(crate) struct AttemptOut {
    id: i64,
    started_at: String,
    finished_at: Option<String>,
    /// The ladder queries actually issued, in order.
    queries: Vec<String>,
    slskd_search_ids: Vec<String>,
    response_count: Option<i64>,
    file_count: Option<i64>,
    /// grabbed | candidates | no_results | all_rejected | error; null while running.
    outcome: Option<String>,
    reason: Option<String>,
    /// Every candidate, rejected ones included, best score first.
    candidates: Vec<CandidateOut>,
}

#[derive(Serialize, utoipa::ToSchema)]
pub(crate) struct CandidateOut {
    id: i64,
    username: String,
    /// Verbatim Soulseek path, `\`-separated.
    remote_folder: String,
    files: Vec<FileOut>,
    score: f64,
    /// auto_grab | below_floor | rejected
    verdict: String,
    components: Vec<ComponentOut>,
    reasons: Vec<ReasonOut>,
    matched_release_mbid: Option<String>,
    track_matches: Vec<TrackMatchOut>,
}

#[derive(Serialize, utoipa::ToSchema)]
pub(crate) struct FileOut {
    /// Full verbatim Soulseek path.
    filename: String,
    size: i64,
    /// Seconds.
    length: Option<i32>,
    bit_rate: Option<i32>,
    bit_depth: Option<i32>,
    sample_rate: Option<i32>,
}

// The next three mirror the scorer's JSON, which the candidate row stores
// verbatim.  Parsing is strict: a shape drift is a 500, not an empty list.

#[derive(Serialize, Deserialize, utoipa::ToSchema)]
pub(crate) struct ComponentOut {
    /// duration | track_count | format | peer | title | negative_tokens
    name: String,
    value: f64,
    /// Effective weight; `value * weight` is the contribution.
    weight: f64,
    /// ok | insufficient_data
    status: String,
}

#[derive(Serialize, Deserialize, utoipa::ToSchema)]
pub(crate) struct ReasonOut {
    code: String,
    detail: String,
    delta: f64,
}

#[derive(Serialize, Deserialize, utoipa::ToSchema)]
pub(crate) struct TrackMatchOut {
    medium: u32,
    position: u32,
    mb_length_ms: Option<u32>,
    filename: Option<String>,
    file_length_s: Option<i32>,
    delta_s: Option<f64>,
}

#[derive(Deserialize)]
struct Breakdown {
    components: Vec<ComponentOut>,
    track_matches: Vec<TrackMatchOut>,
}

/// Everything the album page needs about one wanted item.
#[utoipa::path(
    get,
    path = "/api/wanted/{id}",
    params(("id" = i64, Path, description = "Wanted item id"), DetailQuery),
    responses(
        (status = 200, description = "Album detail", body = WantedDetailOut),
        (status = 401, description = "Not signed in"),
        (status = 404, description = "No such wanted item")
    ),
    security(("cookieAuth" = [])),
    tag = "search"
)]
async fn wanted_detail(
    State(state): State<Shared>,
    Path(id): Path<i64>,
    Query(q): Query<DetailQuery>,
) -> ApiResult<Json<WantedDetailOut>> {
    let Some(item) = state.store.get_wanted(id).await? else {
        return Err(ApiError(
            StatusCode::NOT_FOUND,
            "no such wanted item".into(),
        ));
    };
    let rg = Uuid::parse_str(&item.rg_mbid).ok();
    let (hydrated, subject) = match rg {
        Some(rg) => {
            let rgs = [rg];
            let (mut page, subject) = tokio::join!(
                state.hydrator.hydrate_page(&rgs),
                state.hydrator.match_subject(rg)
            );
            // Like the list views, an MB outage degrades the page rather
            // than failing it; the health banner says why.
            let subject = subject.unwrap_or_else(|e| {
                tracing::warn!(error = %e, "MB replica unavailable; detail without releases");
                None
            });
            (page.remove(&rg), subject)
        }
        None => (None, None),
    };
    let meta = hydrated.as_ref().and_then(|h| h.meta.as_ref());

    let attempts_out = attempts_out(&state.store, id, q.attempts).await?;
    let history = history_out(&state.store, id).await?;
    let grabs = grabs_out(&state.store, id).await?;

    Ok(Json(WantedDetailOut {
        grabs,
        title: meta.map(|m| m.title.clone()),
        artist_credit: subject
            .as_ref()
            .map(|s| s.artist_credit.clone())
            .or_else(|| meta.map(|m| m.artist.clone())),
        first_year: meta.and_then(|m| m.first_year),
        primary_type: meta.and_then(|m| m.primary_type.clone()),
        owned: hydrated.is_some_and(|h| h.owned),
        releases: subject
            .map(|s| s.releases)
            .unwrap_or_default()
            .into_iter()
            .map(|r| ReleaseOut {
                release_mbid: r.release_mbid.to_string(),
                title: r.title,
                status: r.status,
                country: r.country,
                date: r.date,
                formats: r.formats,
                media: r.media,
            })
            .collect(),
        history,
        attempts: attempts_out,
        id: item.id,
        rg_mbid: item.rg_mbid,
        state: item.state,
        source: item.source,
        added_at: item.added_at,
    }))
}

/// The newest `limit` search attempts for a wanted item (clamped to 1..=50),
/// each with its scored candidates best first. Shared by the wanted detail
/// and album pages so both render the same shape.
pub(crate) async fn attempts_out(
    store: &coda_core::Store,
    wanted_id: i64,
    limit: i64,
) -> ApiResult<Vec<AttemptOut>> {
    let attempts = store.latest_attempts(wanted_id, limit.clamp(1, 50)).await?;
    let ids: Vec<i64> = attempts.iter().map(|a| a.id).collect();
    let mut candidates = store.candidates_for_attempts(&ids).await?;
    let mut attempts_out = Vec::with_capacity(attempts.len());
    for a in attempts {
        // Rows come grouped by attempt, best score first.
        let (mine, rest) = candidates.into_iter().partition(|c| c.attempt_id == a.id);
        candidates = rest;
        attempts_out.push(AttemptOut {
            candidates: mine
                .into_iter()
                .map(candidate_out)
                .collect::<Result<_, _>>()?,
            id: a.id,
            started_at: a.started_at,
            finished_at: a.finished_at,
            queries: a.queries,
            slskd_search_ids: a.slskd_search_ids,
            response_count: a.response_count,
            file_count: a.file_count,
            outcome: a.outcome,
            reason: a.reason,
        });
    }
    Ok(attempts_out)
}

/// A wanted item's state transitions, newest first.
pub(crate) async fn history_out(
    store: &coda_core::Store,
    wanted_id: i64,
) -> ApiResult<Vec<HistoryOut>> {
    Ok(store
        .wanted_state_history(wanted_id)
        .await?
        .into_iter()
        .map(|h| HistoryOut {
            from_state: h.from_state,
            to_state: h.to_state,
            reason: h.reason,
            actor: h.actor,
            at: h.at,
        })
        .collect())
}

fn candidate_out(row: coda_core::CandidateRow) -> Result<CandidateOut, serde_json::Error> {
    let c = row.candidate;
    let files: Vec<coda_slskd::SlskdFile> = serde_json::from_str(&c.files)?;
    let breakdown: Breakdown = serde_json::from_str(&c.score_breakdown)?;
    Ok(CandidateOut {
        id: row.id,
        files: files
            .into_iter()
            .map(|f| FileOut {
                filename: f.filename,
                size: f.size,
                length: f.length,
                bit_rate: f.bit_rate,
                bit_depth: f.bit_depth,
                sample_rate: f.sample_rate,
            })
            .collect(),
        reasons: serde_json::from_str(&c.reasons)?,
        components: breakdown.components,
        track_matches: breakdown.track_matches,
        username: c.username,
        remote_folder: c.remote_folder,
        score: c.score,
        verdict: c.verdict,
        matched_release_mbid: c.matched_release_mbid,
    })
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use axum::body::Body;
    use axum::http::Request;
    use axum::http::StatusCode;
    use coda_core::{AttemptResult, NewCandidate, WantedSource};
    use serde_json::{Value, json};
    use tower::ServiceExt;

    use crate::routes::build_app;
    use crate::test_state;

    const RG: &str = "0b0e1a3c-1111-4222-8333-444455556666";

    async fn call(state: crate::Shared, method: &str, uri: &str) -> (StatusCode, Value) {
        let req = Request::builder()
            .method(method)
            .uri(uri)
            .body(Body::empty())
            .unwrap();
        let resp = build_app(state, false).oneshot(req).await.unwrap();
        let status = resp.status();
        let body = axum::body::to_bytes(resp.into_body(), usize::MAX)
            .await
            .unwrap();
        (status, serde_json::from_slice(&body).unwrap())
    }

    async fn wanted(state: &crate::Shared) -> i64 {
        state
            .store
            .add_wanted(RG, WantedSource::Manual, None)
            .await
            .unwrap();
        state.store.list_wanted("wanted", 1).await.unwrap()[0].id
    }

    #[tokio::test]
    async fn search_without_slskd_is_503_not_a_panic() {
        let state = test_state().await;
        let id = wanted(&state).await;
        let (status, body) = call(state, "POST", &format!("/api/wanted/{id}/search")).await;
        assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE);
        assert_eq!(
            body["error"],
            "slskd is not configured (CODA_SLSKD_API_KEY is unset)"
        );
    }

    #[tokio::test]
    async fn search_queues_an_interactive_job() {
        let mut inner = Arc::into_inner(test_state().await).unwrap();
        // Never contacted: the handler only queues.
        inner.slskd = Some(coda_slskd::SlskdClient::new("http://127.0.0.1:9", "k"));
        let state = Arc::new(inner);
        let id = wanted(&state).await;

        let (status, body) = call(state.clone(), "POST", &format!("/api/wanted/{id}/search")).await;
        assert_eq!(status, StatusCode::ACCEPTED);
        let job_id = body["job_id"].as_i64().unwrap();
        let (kind, payload): (String, String) =
            sqlx::query_as("SELECT kind, payload FROM job WHERE id = ?")
                .bind(job_id)
                .fetch_one(state.store.pool())
                .await
                .unwrap();
        assert_eq!(kind, "search");
        let payload: Value = serde_json::from_str(&payload).unwrap();
        assert_eq!(payload, json!({"wanted_id": id, "priority": "interactive"}));

        state.store.set_acquisition_paused(true).await.unwrap();
        let (status, body) = call(state, "POST", &format!("/api/wanted/{id}/search")).await;
        assert_eq!(status, StatusCode::CONFLICT);
        assert_eq!(body["error"], "acquisition is paused");
    }

    #[tokio::test]
    async fn detail_returns_attempts_with_every_candidate_ranked() {
        let state = test_state().await;
        let id = wanted(&state).await;
        let store = &state.store;
        let attempt = store.add_attempt(id, "2026-01-01T00:00:00Z").await.unwrap();
        let candidate = |user: &str, score: f64, verdict: &str| NewCandidate {
            username: user.into(),
            remote_folder: format!(r"@@{user}\Album"),
            files: json!([{"code": 1, "filename": format!(r"@@{user}\Album\01.flac"),
                "size": 9, "extension": "flac", "attributeCount": 0, "attributes": [],
                "length": 200, "bitRate": 900, "sampleRate": 44100, "bitDepth": 16}])
            .to_string(),
            score,
            score_breakdown: json!({
                "components": [{"name": "duration", "value": 1.0, "weight": 0.4, "status": "ok"}],
                "track_matches": [{"medium": 1, "position": 1, "mb_length_ms": 200000,
                    "filename": "01.flac", "file_length_s": 200, "delta_s": 0.0}],
            })
            .to_string(),
            reasons: json!([{"code": "duration_match", "detail": "1/1", "delta": 0.4}]).to_string(),
            matched_release_mbid: Some("rel".into()),
            verdict: verdict.into(),
        };
        let result = AttemptResult {
            outcome: "candidates".into(),
            reason: Some("1 of 2 acceptable".into()),
            queries: vec!["Artist Album".into()],
            slskd_search_ids: vec!["s1".into()],
            response_count: 2,
            file_count: 2,
        };
        store
            .finish_attempt(
                attempt,
                "2026-01-01T00:01:00Z",
                &result,
                &[
                    candidate("low", 0.0, "rejected"),
                    candidate("high", 0.9, "auto_grab"),
                ],
            )
            .await
            .unwrap();

        let (status, body) = call(state, "GET", &format!("/api/wanted/{id}")).await;
        assert_eq!(status, StatusCode::OK, "{body}");
        assert_eq!(body["rg_mbid"], RG);
        assert_eq!(body["state"], "wanted");
        let a = &body["attempts"][0];
        assert_eq!(a["outcome"], "candidates");
        assert_eq!(a["reason"], "1 of 2 acceptable");
        assert_eq!(a["queries"], json!(["Artist Album"]));
        let users: Vec<_> = a["candidates"]
            .as_array()
            .unwrap()
            .iter()
            .map(|c| c["username"].as_str().unwrap())
            .collect();
        assert_eq!(users, ["high", "low"]);
        let top = &a["candidates"][0];
        assert_eq!(top["verdict"], "auto_grab");
        assert_eq!(top["remote_folder"], r"@@high\Album");
        assert_eq!(
            top["files"][0],
            json!({"filename": r"@@high\Album\01.flac", "size": 9, "length": 200,
                   "bit_rate": 900, "bit_depth": 16, "sample_rate": 44100})
        );
        assert_eq!(top["components"][0]["status"], "ok");
        assert_eq!(top["reasons"][0]["code"], "duration_match");
        assert_eq!(top["track_matches"][0]["mb_length_ms"], 200000);
        assert_eq!(top["matched_release_mbid"], "rel");
        assert_eq!(body["history"][0]["to_state"], "wanted");
    }
}
