//! Per-dependency health. Public, so monitoring can reach it.

use std::time::{Duration, Instant};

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
    fn from_ping<E: std::fmt::Display>(result: Result<Duration, E>) -> Self {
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

    fn redacted(mut self) -> Self {
        self.error = self.error.map(|_| "unreachable".into());
        self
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

/// How long one dependency may take to answer. One that accepts a connection and
/// then hangs would otherwise hold back the whole response, and monitoring could
/// not tell which dependency failed. Longer than the replica pool's 10 s acquire
/// timeout, so that error is the one reported.
const CHECK_LIMIT: Duration = Duration::from_secs(15);

async fn within(limit: Duration, check: impl Future<Output = DepHealth>) -> DepHealth {
    tokio::time::timeout(limit, check)
        .await
        .unwrap_or_else(|_| DepHealth {
            status: DepStatus::Down,
            latency_ms: None,
            error: Some(format!("no answer in {} s", limit.as_secs())),
        })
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
    Json(check_all(&state, CHECK_LIMIT).await)
}

async fn check_all(state: &crate::AppState, limit: Duration) -> HealthOut {
    // This endpoint is public, so slskd and the importer report up or down
    // only: their error text names hosts and URLs, and the settings page's
    // Test button gives the detail to a signed-in user.
    let slskd = async {
        let Some(client) = &state.slskd else {
            return DepHealth::not_configured();
        };
        let t = Instant::now();
        DepHealth::from_ping(client.server_state().await.map(|_| t.elapsed())).redacted()
    };
    let mb = async { DepHealth::from_ping(state.hydrator.ping_mb().await) };
    let beets = async { DepHealth::from_ping(state.hydrator.ping_beets().await) };
    let (mb, beets, slskd, importer) = tokio::join!(
        within(limit, mb),
        within(limit, beets),
        within(limit, slskd),
        within(limit, importer_health(state)),
    );
    HealthOut {
        mb,
        beets,
        slskd,
        importer,
    }
}

/// How long one importer check answers for.  Health is polled by every open
/// page and by monitoring, and each check is a request carrying the key.
const IMPORTER_CHECK_TTL: Duration = Duration::from_secs(30);

/// The last importer check, and which importer it was for: a save swaps
/// the `Active`, which makes the cached answer stale at once.
static IMPORTER_CHECK: std::sync::Mutex<Option<(usize, Instant, bool, u64)>> =
    std::sync::Mutex::new(None);

async fn importer_health(state: &crate::AppState) -> DepHealth {
    let active = state.importer.get();
    let Some(importer) = &active.importer else {
        return match &active.error {
            Some(_) => DepHealth {
                status: DepStatus::Down,
                latency_ms: None,
                error: Some("saved settings are invalid".into()),
            },
            None => DepHealth::not_configured(),
        };
    };
    let id = std::sync::Arc::as_ptr(&active) as usize;
    let cached = *IMPORTER_CHECK.lock().unwrap_or_else(|e| e.into_inner());
    let (up, ms) = match cached {
        Some((at_id, at, up, ms)) if at_id == id && at.elapsed() < IMPORTER_CHECK_TTL => (up, ms),
        _ => {
            let t = Instant::now();
            let up = !matches!(importer.check().await, Check::Failed(_));
            let ms = t.elapsed().as_millis() as u64;
            *IMPORTER_CHECK.lock().unwrap_or_else(|e| e.into_inner()) =
                Some((id, Instant::now(), up, ms));
            (up, ms)
        }
    };
    DepHealth {
        status: if up { DepStatus::Ok } else { DepStatus::Down },
        latency_ms: up.then_some(ms),
        error: (!up).then(|| "unreachable or refused the key".into()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A dependency that accepts the connection and never answers is reported
    /// down by name, and the others still get their own answer.
    #[tokio::test]
    async fn a_hung_dependency_does_not_hold_back_the_others() {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}", listener.local_addr().unwrap());
        let mut state = std::sync::Arc::into_inner(crate::test_state().await).unwrap();
        state.slskd = Some(coda_slskd::SlskdClient::new(url, "test-key"));

        let checks = check_all(&state, Duration::from_secs(3));
        let out = tokio::time::timeout(Duration::from_secs(10), checks)
            .await
            .expect("health answers although slskd hangs");
        let out = serde_json::to_value(out).unwrap();
        assert_eq!(out["slskd"]["status"], "down");
        assert_eq!(out["slskd"]["error"], "no answer in 3 s");
        // The test library has no tables, so beets answers with its own error.
        let beets = out["beets"]["error"].as_str().unwrap();
        assert!(beets.contains("no such table"), "{beets}");
        assert_eq!(out["importer"]["status"], "not_configured");
    }
}
