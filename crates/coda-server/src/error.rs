//! The API's error type. Every handler returns `ApiResult`.

use axum::Json;
use axum::http::StatusCode;
use axum::response::IntoResponse;

#[derive(Debug)]
pub(crate) struct ApiError(pub(crate) StatusCode, pub(crate) String);

impl IntoResponse for ApiError {
    fn into_response(self) -> axum::response::Response {
        (self.0, Json(serde_json::json!({ "error": self.1 }))).into_response()
    }
}

/// Errors are logged in full and reported generically, so internal detail --
/// including database structure -- does not leak through the API.
///
/// Spelled out per type rather than as a blanket `impl<E: Display>`, which
/// collides with core's reflexive `impl From<T> for T`.
macro_rules! internal_error_from {
    ($($ty:ty),* $(,)?) => { $(
        impl From<$ty> for ApiError {
            fn from(e: $ty) -> Self {
                tracing::error!(error = %e, "request failed");
                ApiError(StatusCode::INTERNAL_SERVER_ERROR, "internal error".into())
            }
        }
    )* };
}

internal_error_from!(
    sqlx::Error,
    coda_core::Error,
    coda_mb::Error,
    coda_beets::Error,
    serde_json::Error,
    anyhow::Error,
);

pub(crate) type ApiResult<T> = std::result::Result<T, ApiError>;
