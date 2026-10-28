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
    /// Discovery is running or due now; the wanted count is still growing.
    discovering: bool,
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
    let discovering = crate::discovery::discovering_watch_ids(&state.store).await?;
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
                discovering: discovering.contains(&w.id),
            })
            .collect(),
    ))
}

/// POST body for adding a watch.
#[derive(Deserialize, utoipa::ToSchema)]
struct AddWatchBody {
    kind: String,
    mbid: Uuid,
    /// Discovery's type filter, e.g. `{"primary":["Album","EP"]}`; the same
    /// keys as an artist page's `filter`. Omitted means discovery's default.
    /// Posting again replaces the stored filter, so this is also how the
    /// artist page changes which types a monitored artist queues.
    #[schema(value_type = Option<std::collections::HashMap<String, serde_json::Value>>)]
    filters: Option<serde_json::Value>,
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
        (status = 422, description = "Unknown watch kind, or filters not a JSON object")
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

    let filters = match body.filters {
        None | Some(serde_json::Value::Null) => "{}".to_string(),
        Some(f @ serde_json::Value::Object(_)) => f.to_string(),
        Some(_) => {
            return Err(ApiError(
                StatusCode::UNPROCESSABLE_ENTITY,
                "filters must be a JSON object".into(),
            ));
        }
    };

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
        .upsert_watch(kind, &body.mbid.to_string(), &name, &filters)
        .await?;
    // Now, not at the next daily run: the page polls `discovering` until the
    // albums are wanted, and a changed filter applies at once.
    crate::discovery::discover_now(&state.jobs, id, &name).await?;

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

#[cfg(test)]
mod tests {
    use axum::body::Body;
    use axum::http::Request;
    use serde_json::{Value, json};
    use tower::ServiceExt;

    use crate::hydrator::live_state;
    use crate::routes::build_app;

    const BOC: &str = "69158f97-4c07-4c4e-baf8-4e4ab1ed666e";

    async fn call(state: crate::Shared, method: &str, uri: &str, body: Value) -> (u16, Value) {
        let req = Request::builder()
            .method(method)
            .uri(uri)
            .header("content-type", "application/json")
            .body(Body::from(body.to_string()))
            .unwrap();
        let resp = build_app(state, false).oneshot(req).await.unwrap();
        let status = resp.status().as_u16();
        let bytes = axum::body::to_bytes(resp.into_body(), usize::MAX)
            .await
            .unwrap();
        (
            status,
            serde_json::from_slice(&bytes).unwrap_or(Value::Null),
        )
    }

    #[tokio::test]
    async fn artist_watch_stores_filters_and_reposting_replaces_them() {
        let Some(state) = live_state().await else {
            return;
        };
        let body = json!({"kind": "artist", "mbid": BOC, "filters": {"primary": ["Album"]}});
        let (status, added) = call(state.clone(), "POST", "/api/watches", body).await;
        assert_eq!(status, 201, "{added}");
        assert_eq!(added["name"], "Boards of Canada");
        let pending: i64 = sqlx::query_scalar(
            "SELECT count(*) FROM job WHERE kind = 'discover_watch' AND status = 'pending' \
             AND json_extract(payload, '$.watch_id') = ?1",
        )
        .bind(added["id"].as_i64().unwrap())
        .fetch_one(state.store.pool())
        .await
        .unwrap();
        assert_eq!(pending, 1, "adding a watch schedules its discovery once");

        let (_, page) = call(
            state.clone(),
            "GET",
            &format!("/api/artists/{BOC}"),
            Value::Null,
        )
        .await;
        assert_eq!(page["watch"]["id"], added["id"]);
        assert_eq!(page["filter"]["primary"], json!(["Album"]));

        let body =
            json!({"kind": "artist", "mbid": BOC, "filters": {"primary": ["Album", "Single"]}});
        let (_, again) = call(state.clone(), "POST", "/api/watches", body).await;
        assert_eq!(again["id"], added["id"]);
        let jobs: i64 =
            sqlx::query_scalar("SELECT count(*) FROM job WHERE kind = 'discover_watch'")
                .fetch_one(state.store.pool())
                .await
                .unwrap();
        assert_eq!(jobs, 1, "re-posting does not stack discovery jobs");
        let (_, page) = call(state, "GET", &format!("/api/artists/{BOC}"), Value::Null).await;
        assert_eq!(page["filter"]["primary"], json!(["Album", "Single"]));
    }

    #[tokio::test]
    async fn non_object_filters_are_422() {
        let Some(state) = live_state().await else {
            return;
        };
        let body = json!({"kind": "artist", "mbid": BOC, "filters": ["Album"]});
        let (status, _) = call(state, "POST", "/api/watches", body).await;
        assert_eq!(status, 422);
    }
}
