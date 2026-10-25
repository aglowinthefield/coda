//! Job events as Server-Sent Events.

use std::convert::Infallible;

use axum::extract::State;
use axum::response::IntoResponse;
use axum::response::sse::{Event, KeepAlive, Sse};
use axum::routing::get;
use tokio_stream::StreamExt as _;
use tokio_stream::wrappers::BroadcastStream;
use utoipa_axum::router::OpenApiRouter;

use crate::Shared;

/// Not in the OpenAPI spec: an SSE stream has no response schema to describe.
pub(crate) fn router() -> OpenApiRouter<Shared> {
    OpenApiRouter::new().route("/api/events", get(stream_events))
}

/// Stream job state-change events as Server-Sent Events.
///
/// Each `event:` field names the transition ("job.queued", "job.started",
/// "job.completed", "job.failed", "job.progress"). `data:` is JSON with `id`, `job_kind`,
/// and any fields relevant to the event kind. A 15-second keepalive comment
/// fires between events so proxies and browsers do not close idle connections.
///
/// Events are best-effort: a subscriber that falls more than 256 messages
/// behind receives a `Lagged` error and those messages are dropped rather than
/// buffered. At M2 job throughput this is impossible in practice.
async fn stream_events(State(state): State<Shared>) -> impl IntoResponse {
    let rx = state.event_tx.subscribe();
    let stream = BroadcastStream::new(rx).filter_map(|result| {
        let event = result.ok()?; // Lagged — skip
        let data = serde_json::to_string(&event).ok()?;
        Some(Ok::<_, Infallible>(
            Event::default().event(event.event_kind.as_str()).data(data),
        ))
    });
    Sse::new(stream).keep_alive(KeepAlive::default())
}
