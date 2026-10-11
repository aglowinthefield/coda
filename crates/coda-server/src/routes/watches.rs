//! Watches: the labels, artists and series that discovery expands into
//! wanted items.

use axum::Json;
use axum::extract::{Path, State};
use axum::http::StatusCode;
use axum::response::IntoResponse;
use coda_core::WatchKind;
use serde::{Deserialize, Serialize};
use utoipa_axum::router::OpenApiRouter;
use utoipa_axum::routes;
use uuid::Uuid;

use crate::Shared;
use crate::error::{ApiError, ApiResult};

pub(crate) fn router() -> OpenApiRouter<Shared> {
    OpenApiRouter::new()
        .routes(routes!(list_watches, add_watch))
        .routes(routes!(remove_watch))
}

/// A watch entry — one label, artist, or series being monitored.
#[derive(Serialize, utoipa::ToSchema)]
struct WatchOut {
    id: i64,
    kind: String,
    mbid: String,
    name: String,
    enabled: bool,
    filters: serde_json::Value,
    last_run_at: Option<String>,
    wanted_count: i64,
}

/// List all watches.
#[utoipa::path(
    get,
    path = "/api/watches",
    responses(
        (status = 200, description = "Watch list", body = Vec<WatchOut>),
        (status = 401, description = "Not signed in")
    ),
    security(("cookieAuth" = [])),
    tag = "watches"
)]
async fn list_watches(State(state): State<Shared>) -> ApiResult<Json<Vec<WatchOut>>> {
    let watches = state.store.list_watches().await?;
    let wanted_counts = state.store.count_wanted_by_watch().await?;
    Ok(Json(
        watches
            .into_iter()
            .map(|w| WatchOut {
                id: w.id,
                kind: w.kind,
                mbid: w.mbid,
                name: w.name,
                enabled: w.enabled,
                filters: serde_json::from_str(&w.filters).unwrap_or(serde_json::Value::Null),
                last_run_at: w.last_run_at,
                wanted_count: wanted_counts.get(&w.id).copied().unwrap_or(0),
            })
            .collect(),
    ))
}

/// POST body for adding a watch.
#[derive(Deserialize, utoipa::ToSchema)]
struct AddWatchBody {
    kind: String,
    mbid: Uuid,
}

/// The watch that was added or refreshed.
#[derive(Serialize, utoipa::ToSchema)]
struct AddWatchOut {
    id: i64,
    name: String,
}

/// Add a watch for a label, artist, series, or release group.
///
/// The MBID is validated against the MusicBrainz replica, which also supplies
/// the canonical name. Posting the same (kind, mbid) pair again is idempotent:
/// the name is refreshed and the existing watch id is returned.
#[utoipa::path(
    post,
    path = "/api/watches",
    request_body = AddWatchBody,
    responses(
        (status = 201, description = "Watch added", body = AddWatchOut),
        (status = 401, description = "Not signed in"),
        (status = 404, description = "MBID not in the replica"),
        (status = 422, description = "Unknown watch kind")
    ),
    security(("cookieAuth" = [])),
    tag = "watches"
)]
async fn add_watch(
    State(state): State<Shared>,
    Json(body): Json<AddWatchBody>,
) -> ApiResult<impl IntoResponse> {
    let kind = WatchKind::parse(&body.kind).ok_or_else(|| {
        ApiError(
            StatusCode::UNPROCESSABLE_ENTITY,
            format!(
                "unknown watch kind {:?}; expected label|series|artist|release_group",
                body.kind
            ),
        )
    })?;

    let name = state
        .hydrator
        .entity_name(kind.as_str(), body.mbid)
        .await?
        .ok_or_else(|| {
            ApiError(
                StatusCode::NOT_FOUND,
                format!("MBID {} not found in the MusicBrainz replica", body.mbid),
            )
        })?;

    let id = state
        .store
        .upsert_watch(kind, &body.mbid.to_string(), &name, "{}")
        .await?;

    Ok((StatusCode::CREATED, Json(AddWatchOut { id, name })))
}

/// Remove a watch. Wanted items that came from this watch are not deleted;
/// their source_watch_id is set to NULL by the foreign key's ON DELETE SET NULL.
#[utoipa::path(
    delete,
    path = "/api/watches/{id}",
    params(("id" = i64, Path, description = "Watch id")),
    responses(
        (status = 204, description = "Watch removed"),
        (status = 401, description = "Not signed in"),
        (status = 404, description = "No such watch")
    ),
    security(("cookieAuth" = [])),
    tag = "watches"
)]
async fn remove_watch(
    State(state): State<Shared>,
    Path(id): Path<i64>,
) -> ApiResult<impl IntoResponse> {
    let deleted = state.store.delete_watch(id).await?;
    if deleted {
        Ok(StatusCode::NO_CONTENT)
    } else {
        Err(ApiError(StatusCode::NOT_FOUND, "watch not found".into()))
    }
}
