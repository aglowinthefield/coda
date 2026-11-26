//! The HTTP surface: one module per feature, each returning an
//! `OpenApiRouter` that carries its own routes and spec entries.
//!
//! Adding an endpoint touches only its feature module. A new feature module
//! adds one line to `protected()` (or `public()`, which the route-coverage
//! test pins to health and login).

mod acquisition;
mod activity;
mod albums;
mod artists;
pub(crate) mod auth;
mod events;
pub(crate) mod grabs;
mod health;
mod imports;
mod labels;
mod library;
mod replica;
mod search;
mod settings;
mod status;
mod wanted;
mod watches;

use axum::http::{StatusCode, header};
use axum::response::{IntoResponse, Response};
use axum::routing::get;
use axum::{Json, Router};
use utoipa::OpenApi;
use utoipa::openapi::security::{ApiKey, ApiKeyValue, SecurityScheme};
use utoipa_axum::router::OpenApiRouter;

use crate::Shared;

#[derive(rust_embed::RustEmbed)]
#[folder = "../../ui/dist/"]
struct UiAssets;

/// Routes reachable without a session.
fn public() -> OpenApiRouter<Shared> {
    OpenApiRouter::new()
        .merge(health::router())
        .merge(auth::router())
}

/// Routes behind `require_session` and `require_csrf`.
fn protected() -> OpenApiRouter<Shared> {
    OpenApiRouter::new()
        .merge(watches::router())
        .merge(artists::router())
        .merge(activity::router())
        .merge(imports::router())
        .merge(labels::router())
        .merge(library::router())
        .merge(wanted::router())
        .merge(albums::router())
        .merge(search::router())
        .merge(acquisition::router())
        .merge(grabs::router())
        .merge(settings::router())
        .merge(replica::router())
        .merge(status::router())
        .merge(events::router())
}

#[derive(OpenApi)]
#[openapi(info(
    title = "coda",
    version = "0.1.0",
    description = "Music acquisition manager API"
))]
struct ApiDoc;

/// The full spec, assembled from every feature router.
pub(crate) fn openapi() -> utoipa::openapi::OpenApi {
    let mut spec = OpenApiRouter::<Shared>::with_openapi(ApiDoc::openapi())
        .merge(public())
        .merge(protected())
        .into_openapi();
    // Added after the merge: before it, `components` is still empty.
    spec.components
        .get_or_insert_with(Default::default)
        .add_security_scheme(
            "cookieAuth",
            SecurityScheme::ApiKey(ApiKey::Cookie(ApiKeyValue::new(auth::SESSION_COOKIE))),
        );
    spec
}

/// Build the application router for the given state.
///
/// Extracted from `main` so tests can call it with a test state. Protected
/// routes sit behind `require_session` (outermost) and `require_csrf` (inner,
/// for mutations only), so the auth check runs before the CSRF check and a
/// missing session never leaks information about what CSRF would have done.
///
/// A route added to `protected()` is covered by both layers automatically.
/// Adding one to `public()` is a security decision, and
/// `unauthenticated_requests_to_protected_routes_return_401` fails until the
/// exempt list there is updated to match.
pub(crate) fn build_app(state: Shared, auth_enabled: bool) -> Router {
    let spec = openapi();
    let mut protected = Router::from(protected()).route(
        "/api/openapi.json",
        get(move || std::future::ready(Json(spec.clone()))),
    );
    if auth_enabled {
        // require_csrf is inner: runs only when require_session passes.
        protected = protected.route_layer(axum::middleware::from_fn(auth::require_csrf));
        // require_session is outer: runs first on every request.
        protected = protected.route_layer(axum::middleware::from_fn_with_state(
            state.clone(),
            auth::require_session,
        ));
    }

    Router::from(public())
        .merge(protected)
        .fallback(serve_ui)
        // JSON and the SPA bundle shrink several-fold; on a slow link that is
        // most of the wait. The default predicate leaves SSE streams alone.
        .layer(tower_http::compression::CompressionLayer::new())
        .layer(tower_http::trace::TraceLayer::new_for_http())
        .with_state(state)
}

/// Return a built SPA asset, falling back to the entry point for client-side
/// routes. API routes are registered before this fallback.
async fn serve_ui(uri: axum::http::Uri) -> Response {
    let path = uri.path().trim_start_matches('/');
    let requested_path = if path.is_empty() { "index.html" } else { path };
    let (asset_path, asset) = match UiAssets::get(requested_path) {
        Some(asset) => (requested_path, asset),
        None => {
            let Some(index) = UiAssets::get("index.html") else {
                return StatusCode::NOT_FOUND.into_response();
            };
            ("index.html", index)
        }
    };
    let mime = mime_guess::from_path(asset_path)
        .first_or_octet_stream()
        .as_ref()
        .to_owned();
    ([(header::CONTENT_TYPE, mime)], asset.data.into_owned()).into_response()
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::body::Body;
    use axum::http::Request;
    use tower::ServiceExt;

    use crate::test_state;

    /// `(METHOD, path)` for every operation in a spec, path parameters
    /// filled with `1`.
    fn operations(spec: utoipa::openapi::OpenApi) -> Vec<(String, String)> {
        let spec = serde_json::to_value(spec).unwrap();
        let mut ops = Vec::new();
        for (path, item) in spec["paths"].as_object().unwrap() {
            let path: String = path
                .split('/')
                .map(|seg| if seg.starts_with('{') { "1" } else { seg })
                .collect::<Vec<_>>()
                .join("/");
            for method in item.as_object().unwrap().keys() {
                ops.push((method.to_uppercase(), path.clone()));
            }
        }
        ops.sort();
        ops
    }

    /// The compression layer covers API JSON.
    #[tokio::test]
    async fn json_is_gzipped_on_request() {
        let app = build_app(test_state().await, false);
        let req = Request::builder()
            .uri("/api/openapi.json")
            .header("accept-encoding", "gzip")
            .body(Body::empty())
            .unwrap();
        let resp = app.oneshot(req).await.unwrap();
        assert_eq!(resp.headers()["content-encoding"], "gzip");
    }

    /// Every API route except /api/health and /api/login must return 401 when
    /// no session cookie is present.
    ///
    /// Cases come from the spec, so a documented route is covered as soon as
    /// it exists. Routes the spec cannot describe are listed by hand.
    ///
    /// Deliberately exempt (accessible without a session):
    ///   GET  /api/health   -- liveness check, no state
    ///   POST /api/login    -- the credential exchange itself
    #[tokio::test]
    async fn unauthenticated_requests_to_protected_routes_return_401() {
        assert_eq!(
            operations(public().into_openapi()),
            [
                ("GET".to_string(), "/api/health".to_string()),
                ("POST".to_string(), "/api/login".to_string()),
            ],
            "a public route is a security decision; update this list deliberately"
        );

        let app = build_app(test_state().await, true);
        let mut cases = operations(protected().into_openapi());
        // Undocumented: the spec itself, and the SSE stream.
        cases.push(("GET".into(), "/api/openapi.json".into()));
        cases.push(("GET".into(), "/api/events".into()));

        for (method, path) in cases {
            let req = Request::builder()
                .method(method.as_str())
                .uri(&path)
                .body(Body::empty())
                .unwrap();

            let resp = app.clone().oneshot(req).await.unwrap();
            assert_eq!(
                resp.status(),
                StatusCode::UNAUTHORIZED,
                "{method} {path} without session must return 401"
            );
        }
    }

    /// GET /api/health must be reachable without any authentication.
    #[tokio::test]
    async fn health_route_is_publicly_accessible() {
        let app = build_app(test_state().await, true);

        let req = Request::builder()
            .uri("/api/health")
            .body(Body::empty())
            .unwrap();

        let resp = app.oneshot(req).await.unwrap();
        assert_eq!(resp.status(), StatusCode::OK);
    }

    #[tokio::test]
    async fn root_ui_response_is_html() {
        let response = serve_ui("/".parse().unwrap()).await;

        assert_eq!(
            response.headers().get(header::CONTENT_TYPE).unwrap(),
            "text/html"
        );
    }

    #[test]
    fn openapi_spec_is_valid_json() {
        let spec = openapi();
        let json = serde_json::to_string(&spec).expect("spec serialises");
        let parsed: serde_json::Value =
            serde_json::from_str(&json).expect("serialised spec parses back");
        assert_eq!(parsed["info"]["title"], "coda");
        assert!(parsed["paths"].is_object());
    }
}
