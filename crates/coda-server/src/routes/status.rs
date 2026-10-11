//! Search budget and the kill switch, read-only.

use axum::Json;
use axum::extract::State;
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
/// `governor_tokens_available` is null until the rate-limiter is wired in M4.
#[derive(Serialize, utoipa::ToSchema)]
struct StatusOut {
    searches_last_hour: i64,
    kill_switch_active: bool,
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
    // Read the kill-switch directly; the write path belongs to the acquisition
    // gate (POST /api/acquisition/pause). Use the same key so both views agree.
    let paused_val: Option<String> =
        sqlx::query_scalar("SELECT value FROM setting WHERE key = 'acquisition.paused'")
            .fetch_optional(state.store.pool())
            .await?;
    let kill_switch_active = paused_val.as_deref() == Some("true");
    Ok(Json(StatusOut {
        searches_last_hour,
        kill_switch_active,
        governor_tokens_available: None,
    }))
}
