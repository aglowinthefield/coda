//! Per-dependency health. Public, so monitoring can reach it.

use axum::Json;
use axum::extract::State;
use serde::Serialize;
use utoipa_axum::router::OpenApiRouter;
use utoipa_axum::routes;

use crate::Shared;
use crate::importer::Check;
use axum::response::IntoResponse;

/// Public: monitoring tools call this without a session.
pub(crate) fn router() -> OpenApiRouter<Shared> {
    OpenApiRouter::new().routes(routes!(health))
}

/// Health check response.
/// Per-dependency health status.
#[derive(Serialize, utoipa::ToSchema)]
#[serde(rename_all = "snake_case")]
enum DepStatus {
    Ok,
    Down,
    NotConfigured,
}

#[derive(Serialize, utoipa::ToSchema)]
struct DepHealth {
    status: DepStatus,
    #[serde(skip_serializing_if = "Option::is_none")]
    latency_ms: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    error: Option<String>,
}

impl DepHealth {
    fn from_ping<E: std::fmt::Display>(result: Result<std::time::Duration, E>) -> Self {
        match result {
            Ok(latency) => Self {
                status: DepStatus::Ok,
                latency_ms: Some(latency.as_millis() as u64),
                error: None,
            },
            Err(e) => Self {
                status: DepStatus::Down,
                latency_ms: None,
                // `#` adds anyhow's context chain; other errors ignore it.
                error: Some(format!("{e:#}")),
            },
        }
    }

    fn not_configured() -> Self {
        Self {
            status: DepStatus::NotConfigured,
            latency_ms: None,
            error: None,
        }
    }
}

#[derive(Serialize, utoipa::ToSchema)]
struct HealthOut {
    mb: DepHealth,
    beets: DepHealth,
    slskd: DepHealth,
    /// The importer in force: reached and took its key, without being
    /// handed anything.  A webhook cannot be checked and reports `ok`.
    importer: DepHealth,
}

/// Report the health of each dependency independently. Always returns 200.
///
/// Unauthenticated so monitoring tools can check it.
///
/// Invariant: the status here is what job handlers must check before acting.
/// A dependency being `down` is a signal to back off and retry, never to
/// record `no_results` or move a wanted item to `unavailable`.
#[utoipa::path(
    get,
    path = "/api/health",
    responses(
        (status = 200, description = "Per-dependency status", body = HealthOut)
    ),
    tag = "health"
)]
async fn health(State(state): State<Shared>) -> impl IntoResponse {
    let slskd = async {
        let Some(client) = &state.slskd else {
            return DepHealth::not_configured();
        };
        let t = std::time::Instant::now();
        DepHealth::from_ping(client.server_state().await.map(|_| t.elapsed()))
    };
    let importer = async {
        let active = state.importer.get();
        let Some(importer) = &active.importer else {
            return match &active.error {
                Some(e) => DepHealth::from_ping(Err::<std::time::Duration, _>(e)),
                None => DepHealth::not_configured(),
            };
        };
        let t = std::time::Instant::now();
        match importer.check().await {
            Check::Failed(e) => DepHealth::from_ping(Err::<std::time::Duration, _>(e)),
            Check::Ok(_) | Check::Unchecked(_) => {
                DepHealth::from_ping(Ok::<_, String>(t.elapsed()))
            }
        }
    };
    let ((mb, beets), slskd, importer) = tokio::join!(state.hydrator.ping(), slskd, importer);
    Json(HealthOut {
        mb: DepHealth::from_ping(mb),
        beets: DepHealth::from_ping(beets),
        slskd,
        importer,
    })
}
