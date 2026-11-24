//! MusicBrainz replica snapshot freshness.

use axum::Json;
use axum::extract::State;
use serde::Serialize;
use utoipa_axum::router::OpenApiRouter;
use utoipa_axum::routes;

use crate::Shared;
use crate::error::ApiResult;

pub(crate) fn router() -> OpenApiRouter<Shared> {
    OpenApiRouter::new().routes(routes!(get_replica))
}

/// MusicBrainz replica snapshot freshness.
#[derive(Serialize, utoipa::ToSchema)]
struct ReplicaOut {
    schema_name: String,
    snapshot_date: String,
    age_days: i64,
    stale: bool,
}

/// Return the MusicBrainz replica's snapshot date and freshness.
///
/// `snapshot_date` is the day the mirror last applied a replication packet.
/// `stale` is true when that is more than 2 days ago: the mirror replicates
/// hourly, so a day's gap is already an outage worth showing. The UI shows a
/// warning when this is true.
#[utoipa::path(
    get,
    path = "/api/replica",
    responses(
        (status = 200, description = "Replica snapshot age", body = ReplicaOut),
        (status = 401, description = "Not signed in")
    ),
    security(("cookieAuth" = [])),
    tag = "replica"
)]
async fn get_replica(State(state): State<Shared>) -> ApiResult<Json<ReplicaOut>> {
    let info = state.hydrator.snapshot_info().await?;
    const STALE_THRESHOLD_DAYS: i64 = 2;
    Ok(Json(ReplicaOut {
        schema_name: info.schema_name.clone(),
        snapshot_date: info.snapshot_date.to_string(),
        age_days: info.age_days,
        stale: info.age_days > STALE_THRESHOLD_DAYS,
    }))
}
