//! The wanted list, hydrated per page from MusicBrainz and beets.

use axum::Json;
use axum::extract::rejection::JsonRejection;
use axum::extract::{Path, Query, State};
use axum::http::StatusCode;
use axum::response::IntoResponse;
use coda_core::{WantedRecord, WantedSource, WantedState};
use serde::{Deserialize, Serialize};
use utoipa_axum::router::OpenApiRouter;
use utoipa_axum::routes;
use uuid::Uuid;

use crate::Shared;
use crate::error::{ApiError, ApiResult};

pub(crate) fn router() -> OpenApiRouter<Shared> {
    OpenApiRouter::new()
        .routes(routes!(list_wanted, add_wanted))
        .routes(routes!(patch_wanted))
}

/// Query parameters for the wanted list.
#[derive(Deserialize, utoipa::IntoParams)]
struct WantedQuery {
    #[serde(default = "default_state")]
    state: String,
    /// Omit for every row in the state. The UI loads the whole state and
    /// sorts and pages it in the browser, so a column header orders all of
    /// it, not one server page.
    limit: Option<i64>,
}

fn default_state() -> String {
    "wanted".into()
}

/// A wanted release group with MusicBrainz metadata hydrated at request time.
#[derive(Serialize, utoipa::ToSchema)]
struct WantedOut {
    id: i64,
    rg_mbid: String,
    state: String,
    source: String,
    added_at: String,
    // Hydrated from MusicBrainz, never stored here.
    artist: Option<String>,
    title: Option<String>,
    first_year: Option<i32>,
    primary_type: Option<String>,
    /// Asked of beets at request time. Not a column anywhere.
    owned: bool,
}

/// POST body for adding a release group to the wanted list.
#[derive(Deserialize, utoipa::ToSchema)]
struct AddWantedBody {
    rg_mbid: Uuid,
}

/// Response from adding a wanted item.
#[derive(Serialize, utoipa::ToSchema)]
struct AddWantedOut {
    /// The wanted row's id, new or existing. Null only when nothing was
    /// tracked because beets already holds the album.
    id: Option<i64>,
    added: bool,
    reason: String,
    artist: String,
    title: String,
}

/// PATCH body: the only states a user sets directly. `paused` unmonitors
/// (searches and discovery leave it alone), `wanted` monitors again.
#[derive(Deserialize, utoipa::ToSchema)]
struct PatchWantedBody {
    state: MonitorState,
}

#[derive(Deserialize, Clone, Copy, utoipa::ToSchema)]
#[serde(rename_all = "lowercase")]
enum MonitorState {
    Paused,
    Wanted,
}

/// A wanted row as coda stores it: its own decisions only, no MB or beets
/// facts. `watch_name` is coda's own label for the watch that added it.
#[derive(Serialize, utoipa::ToSchema)]
pub(crate) struct WantedRowOut {
    id: i64,
    rg_mbid: String,
    state: String,
    source: String,
    source_watch_id: Option<i64>,
    watch_name: Option<String>,
    added_at: String,
    state_changed_at: String,
    last_searched_at: Option<String>,
    search_attempts: i64,
}

impl From<WantedRecord> for WantedRowOut {
    fn from(w: WantedRecord) -> Self {
        Self {
            id: w.id,
            rg_mbid: w.rg_mbid,
            state: w.state,
            source: w.source,
            source_watch_id: w.source_watch_id,
            watch_name: w.watch_name,
            added_at: w.added_at,
            state_changed_at: w.state_changed_at,
            last_searched_at: w.last_searched_at,
            search_attempts: w.search_attempts,
        }
    }
}

/// List wanted release groups, filtered by state.
#[utoipa::path(
    get,
    path = "/api/wanted",
    params(WantedQuery),
    responses(
        (status = 200, description = "Wanted list", body = Vec<WantedOut>),
        (status = 401, description = "Not signed in")
    ),
    security(("cookieAuth" = [])),
    tag = "wanted"
)]
async fn list_wanted(
    State(state): State<Shared>,
    Query(q): Query<WantedQuery>,
) -> ApiResult<Json<Vec<WantedOut>>> {
    // SQLite reads a negative LIMIT as no limit. The whole `wanted` state
    // (2,871 rows on 2026-11-09) hydrates in about 330 ms against the replica:
    // 67 ms for the groups, 264 ms for first years, most of it Postgres JIT.
    let limit = q.limit.map_or(-1, |n| n.max(1));
    let items = state.store.list_wanted(&q.state, limit).await?;

    // Two batched lookups for the whole page, not two per row.
    let mbids: Vec<Uuid> = items
        .iter()
        .filter_map(|i| Uuid::parse_str(&i.rg_mbid).ok())
        .collect();
    let hydrated = state.hydrator.hydrate_page(&mbids).await;

    Ok(Json(
        items
            .into_iter()
            .map(|i| {
                let uuid = Uuid::parse_str(&i.rg_mbid).ok();
                let h = uuid.and_then(|u| hydrated.get(&u));
                WantedOut {
                    owned: h.map(|h| h.owned).unwrap_or(false),
                    artist: h.and_then(|h| h.meta.as_ref().map(|g| g.artist.clone())),
                    title: h.and_then(|h| h.meta.as_ref().map(|g| g.title.clone())),
                    first_year: h.and_then(|h| h.meta.as_ref().and_then(|g| g.first_year)),
                    primary_type: h
                        .and_then(|h| h.meta.as_ref().and_then(|g| g.primary_type.clone())),
                    id: i.id,
                    rg_mbid: i.rg_mbid,
                    state: i.state,
                    source: i.source,
                    added_at: i.added_at,
                }
            })
            .collect(),
    ))
}

/// Add a release group to the wanted list.
///
/// This is what keeps requestrr working after Lidarr is retired. Ownership is
/// checked here rather than trusted from the caller, so a request for something
/// already held is reported rather than queued.
#[utoipa::path(
    post,
    path = "/api/wanted",
    request_body = AddWantedBody,
    responses(
        (status = 201, description = "Added to wanted list", body = AddWantedOut),
        (status = 200, description = "Already tracked or already owned", body = AddWantedOut),
        (status = 401, description = "Not signed in"),
        (status = 404, description = "MBID not in replica"),
        (status = 503, description = "Ownership could not be checked (beets or the replica unreachable); nothing queued")
    ),
    security(("cookieAuth" = [])),
    tag = "wanted"
)]
async fn add_wanted(
    State(state): State<Shared>,
    Json(body): Json<AddWantedBody>,
) -> ApiResult<impl IntoResponse> {
    let mbid = body.rg_mbid.to_string();

    let Some(group) = state.hydrator.lookup_release_group(body.rg_mbid).await? else {
        return Err(ApiError(
            StatusCode::NOT_FOUND,
            "no such release group in the MusicBrainz replica".into(),
        ));
    };

    // Already tracked, in any state: return the row untouched. The UI calls
    // this as "monitor", so a repeat call must be a no-op that names the row,
    // and it must not resurrect a paused item (PATCH does that).
    if let Some(existing) = state.store.wanted_by_rg_mbid(&mbid).await? {
        return Ok((
            StatusCode::OK,
            Json(AddWantedOut {
                id: Some(existing.id),
                added: false,
                reason: "already tracked".into(),
                artist: group.artist,
                title: group.title,
            }),
        ));
    }

    // The same check the search job makes, release-id fallback included, so
    // an album the album and artist pages show as owned (beets tagged it
    // with a release of this group under an older group id) is not queued.
    // If ownership cannot be checked, refuse: queueing on a guess is how
    // duplicates get downloaded, and the user can retry once beets is back.
    let is_owned = match state
        .hydrator
        .ownership()
        .at_decision_one(body.rg_mbid)
        .await
    {
        Ok(by) => by.is_some(),
        Err(e) => {
            tracing::warn!(error = %e, "ownership check failed; not queueing");
            return Err(ApiError(
                StatusCode::SERVICE_UNAVAILABLE,
                "cannot check whether beets already holds this album; try again when the library is reachable".into(),
            ));
        }
    };
    if is_owned {
        return Ok((
            StatusCode::OK,
            Json(AddWantedOut {
                id: None,
                added: false,
                reason: "already owned".into(),
                artist: group.artist,
                title: group.title,
            }),
        ));
    }

    // A concurrent add can win between the lookup above and this insert;
    // either way the row now exists, so read its id back.
    let added = state
        .store
        .add_wanted(&mbid, WantedSource::Api, None)
        .await?;
    let id = state.store.wanted_by_rg_mbid(&mbid).await?.map(|w| w.id);
    Ok((
        if added {
            StatusCode::CREATED
        } else {
            StatusCode::OK
        },
        Json(AddWantedOut {
            id,
            added,
            reason: if added {
                "queued".into()
            } else {
                "already tracked".into()
            },
            artist: group.artist,
            title: group.title,
        }),
    ))
}

/// Monitor or unmonitor a wanted item.
///
/// `{"state":"paused"}` unmonitors; `{"state":"wanted"}` monitors a paused item
/// again. Rows are never deleted, so attempt and candidate history survives.
/// Setting the current state is a no-op. Pausing mid-search or mid-grab is
/// refused: the running job would otherwise overwrite the pause.
#[utoipa::path(
    patch,
    path = "/api/wanted/{id}",
    params(("id" = i64, Path, description = "Wanted item id")),
    request_body = PatchWantedBody,
    responses(
        (status = 200, description = "State after the change", body = WantedRowOut),
        (status = 400, description = "Body is not {state: paused|wanted}"),
        (status = 401, description = "Not signed in"),
        (status = 404, description = "No such wanted item"),
        (status = 409, description = "Transition not allowed from the current state, or the state changed between the read and the write")
    ),
    security(("cookieAuth" = [])),
    tag = "wanted"
)]
async fn patch_wanted(
    State(state): State<Shared>,
    Path(id): Path<i64>,
    body: Result<Json<PatchWantedBody>, JsonRejection>,
) -> ApiResult<Json<WantedRowOut>> {
    let Json(body) = body.map_err(|e| {
        ApiError(
            StatusCode::BAD_REQUEST,
            format!(
                "expected {{\"state\": \"paused\" | \"wanted\"}}: {}",
                e.body_text()
            ),
        )
    })?;
    let Some(item) = state.store.get_wanted(id).await? else {
        return Err(ApiError(
            StatusCode::NOT_FOUND,
            "no such wanted item".into(),
        ));
    };
    // The DB CHECK admits only known states.
    let from = WantedState::parse(&item.state).ok_or_else(|| {
        tracing::error!(id, state = %item.state, "unknown wanted.state");
        ApiError(StatusCode::INTERNAL_SERVER_ERROR, "internal error".into())
    })?;
    if let Some((to, reason)) = decide_patch(from, body.state)? {
        apply_patch(&state.store, id, from, to, reason).await?;
    }

    let row = state
        .store
        .wanted_by_rg_mbid(&item.rg_mbid)
        .await?
        .ok_or_else(|| ApiError(StatusCode::NOT_FOUND, "no such wanted item".into()))?;
    Ok(Json(row.into()))
}

/// The transition a PATCH asks for from `from`: `None` when the item is
/// already there (a no-op), 409 with the reason when it is refused.
fn decide_patch(
    from: WantedState,
    want: MonitorState,
) -> ApiResult<Option<(WantedState, &'static str)>> {
    let (to, reason) = match want {
        MonitorState::Paused => (WantedState::Paused, "unmonitored"),
        MonitorState::Wanted => (WantedState::Wanted, "monitored"),
    };
    if from == to {
        return Ok(None);
    }
    let refusal = match (from, to) {
        (WantedState::Searching, WantedState::Paused) => {
            Some("a search is running; unmonitor after it finishes".to_string())
        }
        (WantedState::Grabbing, WantedState::Paused) => {
            Some("a download is in progress; unmonitor after it finishes".to_string())
        }
        // Re-monitoring is only for paused items: owned, handed-off and
        // unavailable items have their own ways back to wanted.
        (WantedState::Paused, WantedState::Wanted) => None,
        (_, WantedState::Wanted) => Some(format!(
            "only a paused item can be monitored again; this one is {}",
            from.as_str()
        )),
        // Unavailable items are re-searched by the sweep, so they must be
        // unmonitorable like any other item the jobs act on.
        (
            WantedState::Wanted | WantedState::Candidates | WantedState::Unavailable,
            WantedState::Paused,
        ) => None,
        _ => Some(format!(
            "cannot unmonitor an item that is {}",
            from.as_str()
        )),
    };
    match refusal {
        Some(msg) => Err(ApiError(StatusCode::CONFLICT, msg)),
        None => Ok(Some((to, reason))),
    }
}

/// Write the decided transition only if the item is still in `from`. A job
/// can move it (wanted -> searching) between the read and this write, and
/// the decision made for `from` says nothing about the new state.
async fn apply_patch(
    store: &coda_core::Store,
    id: i64,
    from: WantedState,
    to: WantedState,
    reason: &str,
) -> ApiResult<()> {
    if store
        .set_wanted_state_if(id, from, to, reason, "user")
        .await?
    {
        return Ok(());
    }
    let now = store
        .get_wanted(id)
        .await?
        .map_or_else(|| "deleted".to_string(), |w| w.state);
    Err(ApiError(
        StatusCode::CONFLICT,
        format!(
            "the item changed from {} to {now} meanwhile; reload and retry",
            from.as_str()
        ),
    ))
}

#[cfg(test)]
mod tests {
    use axum::body::Body;
    use axum::http::{Request, StatusCode};
    use coda_core::{WantedSource, WantedState};
    use serde_json::Value;
    use tower::ServiceExt;

    use super::{MonitorState, apply_patch, decide_patch};
    use crate::routes::build_app;
    use crate::test_state;

    async fn patch(state: crate::Shared, id: i64, body: &str) -> (StatusCode, Value) {
        let req = Request::builder()
            .method("PATCH")
            .uri(format!("/api/wanted/{id}"))
            .header("content-type", "application/json")
            .body(Body::from(body.to_string()))
            .unwrap();
        let resp = build_app(state, false).oneshot(req).await.unwrap();
        let status = resp.status();
        let bytes = axum::body::to_bytes(resp.into_body(), usize::MAX)
            .await
            .unwrap();
        (status, serde_json::from_slice(&bytes).unwrap())
    }

    async fn wanted(state: &crate::Shared, rg: &str) -> i64 {
        state
            .store
            .add_wanted(rg, WantedSource::Manual, None)
            .await
            .unwrap();
        state.store.wanted_by_rg_mbid(rg).await.unwrap().unwrap().id
    }

    #[tokio::test]
    async fn unmonitor_and_remonitor_record_history() {
        let state = test_state().await;
        let id = wanted(&state, "rg-1").await;

        let (status, row) = patch(state.clone(), id, r#"{"state":"paused"}"#).await;
        assert_eq!(status, StatusCode::OK, "{row}");
        assert_eq!(row["id"], id);
        assert_eq!(row["rg_mbid"], "rg-1");
        assert_eq!(row["state"], "paused");
        assert_eq!(row["source"], "manual");

        // Same state again: no-op, no extra history row.
        let (status, row) = patch(state.clone(), id, r#"{"state":"paused"}"#).await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(row["state"], "paused");

        let (status, row) = patch(state.clone(), id, r#"{"state":"wanted"}"#).await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(row["state"], "wanted");

        let h = state.store.wanted_state_history(id).await.unwrap();
        let got: Vec<_> = h
            .iter()
            .map(|h| {
                (
                    h.from_state.as_deref(),
                    h.to_state.as_str(),
                    h.reason.as_str(),
                    h.actor.as_str(),
                )
            })
            .collect();
        assert_eq!(
            got,
            [
                (Some("paused"), "wanted", "monitored", "user"),
                (Some("wanted"), "paused", "unmonitored", "user"),
                (None, "wanted", "manual", "discovery"),
            ]
        );
    }

    #[tokio::test]
    async fn refuses_transitions_with_a_reason() {
        let state = test_state().await;
        let store = &state.store;

        let searching = wanted(&state, "rg-s").await;
        store
            .set_wanted_state(searching, WantedState::Searching, "test", "test")
            .await
            .unwrap();
        let (status, body) = patch(state.clone(), searching, r#"{"state":"paused"}"#).await;
        assert_eq!(status, StatusCode::CONFLICT);
        assert_eq!(
            body["error"],
            "a search is running; unmonitor after it finishes"
        );

        // Only a paused item can be re-monitored through PATCH.
        let (status, body) = patch(state.clone(), searching, r#"{"state":"wanted"}"#).await;
        assert_eq!(status, StatusCode::CONFLICT);
        assert_eq!(
            body["error"],
            "only a paused item can be monitored again; this one is searching"
        );

        let id = wanted(&state, "rg-b").await;
        let (status, body) = patch(state.clone(), id, r#"{"state":"owned"}"#).await;
        assert_eq!(status, StatusCode::BAD_REQUEST);
        assert!(
            body["error"]
                .as_str()
                .unwrap()
                .starts_with(r#"expected {"state": "paused" | "wanted"}"#),
            "{body}"
        );
        let (status, _) = patch(state.clone(), id, "not json").await;
        assert_eq!(status, StatusCode::BAD_REQUEST);

        // An owned item is done: nothing to unmonitor.
        let owned = wanted(&state, "rg-o").await;
        store
            .set_wanted_state(owned, WantedState::Owned, "test", "test")
            .await
            .unwrap();
        let (status, body) = patch(state.clone(), owned, r#"{"state":"paused"}"#).await;
        assert_eq!(status, StatusCode::CONFLICT);
        assert_eq!(body["error"], "cannot unmonitor an item that is owned");

        let (status, body) = patch(state.clone(), 999_999, r#"{"state":"paused"}"#).await;
        assert_eq!(status, StatusCode::NOT_FOUND);
        assert_eq!(body["error"], "no such wanted item");

        // Nothing was written by the refusals.
        assert_eq!(store.wanted_state_history(id).await.unwrap().len(), 1);
        assert_eq!(
            store.get_wanted(searching).await.unwrap().unwrap().state,
            "searching"
        );
    }

    /// A job moves the item between the handler's decision and its write:
    /// the write is refused with 409 and nothing is recorded.
    #[tokio::test]
    async fn a_state_change_between_decision_and_write_is_a_conflict() {
        let state = test_state().await;
        let store = &state.store;
        let id = wanted(&state, "rg-race").await;

        // Handler read `wanted` and decided to pause.
        let (to, reason) = decide_patch(WantedState::Wanted, MonitorState::Paused)
            .unwrap()
            .unwrap();
        // The search job claims the item before the write.
        store
            .set_wanted_state(id, WantedState::Searching, "search started", "search")
            .await
            .unwrap();
        let err = apply_patch(store, id, WantedState::Wanted, to, reason)
            .await
            .unwrap_err();
        assert_eq!(err.0, StatusCode::CONFLICT);
        assert_eq!(
            err.1,
            "the item changed from wanted to searching meanwhile; reload and retry"
        );
        assert_eq!(
            store.get_wanted(id).await.unwrap().unwrap().state,
            "searching"
        );
        let to: Vec<_> = store
            .wanted_state_history(id)
            .await
            .unwrap()
            .into_iter()
            .map(|h| h.to_state)
            .collect();
        assert_eq!(to, ["searching", "wanted"]);

        // Re-monitor race: decided from paused, a reset moved it on.
        let p = wanted(&state, "rg-race-2").await;
        store
            .set_wanted_state(p, WantedState::Paused, "unmonitored", "user")
            .await
            .unwrap();
        let (to, reason) = decide_patch(WantedState::Paused, MonitorState::Wanted)
            .unwrap()
            .unwrap();
        store
            .set_wanted_state(p, WantedState::Wanted, "monitored", "user")
            .await
            .unwrap();
        let err = apply_patch(store, p, WantedState::Paused, to, reason)
            .await
            .unwrap_err();
        assert_eq!(err.0, StatusCode::CONFLICT);
        assert_eq!(
            err.1,
            "the item changed from paused to wanted meanwhile; reload and retry"
        );
        assert_eq!(store.wanted_state_history(p).await.unwrap().len(), 3);
    }

    /// The sweep re-searches unavailable items; unmonitoring stops that.
    #[tokio::test]
    async fn unavailable_items_can_be_unmonitored() {
        let state = test_state().await;
        let id = wanted(&state, "rg-u").await;
        state
            .store
            .set_wanted_state(id, WantedState::Unavailable, "no results", "search")
            .await
            .unwrap();
        let (status, row) = patch(state.clone(), id, r#"{"state":"paused"}"#).await;
        assert_eq!(status, StatusCode::OK, "{row}");
        assert_eq!(row["state"], "paused");
        let h = &state.store.wanted_state_history(id).await.unwrap()[0];
        assert_eq!(
            (
                h.from_state.as_deref(),
                h.to_state.as_str(),
                h.actor.as_str()
            ),
            (Some("unavailable"), "paused", "user")
        );
    }
}
