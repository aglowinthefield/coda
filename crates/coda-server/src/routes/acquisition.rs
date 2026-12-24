//! The global acquisition kill switch.

use axum::Json;
use axum::extract::State;
use serde::Serialize;
use utoipa_axum::router::OpenApiRouter;
use utoipa_axum::routes;

use crate::Shared;
use crate::error::ApiResult;

pub(crate) fn router() -> OpenApiRouter<Shared> {
    OpenApiRouter::new()
        .routes(routes!(get_acquisition))
        .routes(routes!(pause_acquisition, resume_acquisition))
}

/// Whether acquisition is paused.
#[derive(Serialize, utoipa::ToSchema)]
struct AcquisitionOut {
    paused: bool,
    /// False when `CODA_DOWNLOAD_DIR` is unset: downloads start however full
    /// the disk is.
    disk_space_checked: bool,
}

fn acquisition_out(state: &Shared, paused: bool) -> Json<AcquisitionOut> {
    Json(AcquisitionOut {
        paused,
        disk_space_checked: state.download_dir.is_some(),
    })
}

/// Report whether acquisition is currently paused.
#[utoipa::path(
    get,
    path = "/api/acquisition",
    responses(
        (status = 200, description = "Kill switch state", body = AcquisitionOut),
        (status = 401, description = "Not signed in")
    ),
    security(("cookieAuth" = [])),
    tag = "acquisition"
)]
async fn get_acquisition(State(state): State<Shared>) -> ApiResult<Json<AcquisitionOut>> {
    let paused = state.store.is_acquisition_paused().await?;
    Ok(acquisition_out(&state, paused))
}

/// Pause all acquisition: no write calls to slskd until resumed.
///
/// This sets the `acquisition.paused` kill switch that `WriteGate::try_acquire`
/// checks on every enqueue attempt, and that search sweeps check via
/// `WriteGate::is_paused` before submitting jobs.
#[utoipa::path(
    post,
    path = "/api/acquisition/pause",
    responses(
        (status = 200, description = "Paused", body = AcquisitionOut),
        (status = 401, description = "Not signed in")
    ),
    security(("cookieAuth" = [])),
    tag = "acquisition"
)]
async fn pause_acquisition(State(state): State<Shared>) -> ApiResult<Json<AcquisitionOut>> {
    state.store.set_acquisition_paused(true).await?;
    Ok(acquisition_out(&state, true))
}

/// Resume acquisition after a pause.
#[utoipa::path(
    delete,
    path = "/api/acquisition/pause",
    responses(
        (status = 200, description = "Resumed", body = AcquisitionOut),
        (status = 401, description = "Not signed in")
    ),
    security(("cookieAuth" = [])),
    tag = "acquisition"
)]
async fn resume_acquisition(State(state): State<Shared>) -> ApiResult<Json<AcquisitionOut>> {
    state.store.set_acquisition_paused(false).await?;
    Ok(acquisition_out(&state, false))
}
