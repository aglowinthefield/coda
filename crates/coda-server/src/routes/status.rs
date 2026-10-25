//! Search budget and the kill switch, read-only.

use axum::Json;
use axum::extract::State;
use coda_core::governor::GovernorConfig;
use serde::Serialize;
use utoipa_axum::router::OpenApiRouter;
use utoipa_axum::routes;

use crate::Shared;
use crate::error::ApiResult;

pub(crate) fn router() -> OpenApiRouter<Shared> {
    OpenApiRouter::new().routes(routes!(get_status))
}

/// Snapshot of search-budget consumption and the global kill switch.
///
/// Searches per hour is the primary signal that coda is not misbehaving on
/// the Soulseek network. The kill switch is read from the `setting` table key
/// `acquisition.paused`; the canonical management endpoint is
/// `POST /api/acquisition/pause` (implemented in the acquisition gate PR).
///
/// `kill_switch_active` also stops searching: the search governor refuses
/// every token while it is on. `search_rate_seconds` and `search_burst` are
/// the governor's configured limits (`search.rate_seconds`, `search.burst`).
///
/// `governor_tokens_available` is null until the governor lives in app state.
#[derive(Serialize, utoipa::ToSchema)]
struct StatusOut {
    /// slskd searches issued in the last hour (not attempts).
    searches_last_hour: i64,
    kill_switch_active: bool,
    search_rate_seconds: f64,
    search_burst: u32,
    governor_tokens_available: Option<u32>,
}

/// Search budget and kill-switch state.
#[utoipa::path(
    get,
    path = "/api/status",
    responses(
        (status = 200, description = "Acquisition status", body = StatusOut),
        (status = 401, description = "Not signed in")
    ),
    security(("cookieAuth" = [])),
    tag = "status"
)]
async fn get_status(State(state): State<Shared>) -> ApiResult<Json<StatusOut>> {
    let searches_last_hour = state.store.searches_last_hour().await?;
    let kill_switch_active = state.store.is_acquisition_paused().await?;
    let governor = GovernorConfig::load(&state.store).await?;
    Ok(Json(StatusOut {
        searches_last_hour,
        kill_switch_active,
        search_rate_seconds: governor.rate.as_secs_f64(),
        search_burst: governor.burst,
        governor_tokens_available: None,
    }))
}
