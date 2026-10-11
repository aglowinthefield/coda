//! The wanted list, hydrated per page from MusicBrainz and beets.

use axum::Json;
use axum::extract::{Query, State};
use axum::http::StatusCode;
use axum::response::IntoResponse;
use coda_core::WantedSource;
use serde::{Deserialize, Serialize};
use utoipa_axum::router::OpenApiRouter;
use utoipa_axum::routes;
use uuid::Uuid;

use crate::Shared;
use crate::error::{ApiError, ApiResult};

pub(crate) fn router() -> OpenApiRouter<Shared> {
    OpenApiRouter::new().routes(routes!(list_wanted, add_wanted))
}

/// Query parameters for the wanted list.
#[derive(Deserialize, utoipa::IntoParams)]
struct WantedQuery {
    #[serde(default = "default_state")]
    state: String,
    #[serde(default = "default_limit")]
    limit: i64,
}

fn default_state() -> String {
    "wanted".into()
}
fn default_limit() -> i64 {
    50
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
    added: bool,
    reason: String,
    artist: String,
    title: String,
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
    let limit = q.limit.clamp(1, 500);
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
        (status = 404, description = "MBID not in replica")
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

    // If beets is down, skip the ownership check and add the item. A false
    // "not owned" is safer than refusing to queue music the user wants.
    let is_owned = match state.hydrator.owns(&mbid, &[]).await {
        Ok(result) => result.is_some(),
        Err(e) => {
            tracing::warn!(error = %e, "beets library unavailable; ownership check skipped for add_wanted");
            false
        }
    };
    if is_owned {
        return Ok((
            StatusCode::OK,
            Json(AddWantedOut {
                added: false,
                reason: "already owned".into(),
                artist: group.artist,
                title: group.title,
            }),
        ));
    }

    let added = state
        .store
        .add_wanted(&mbid, WantedSource::Api, None)
        .await?;
    Ok((
        if added {
            StatusCode::CREATED
        } else {
            StatusCode::OK
        },
        Json(AddWantedOut {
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
