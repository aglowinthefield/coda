//! Session auth: the login route, the middleware that guards every other
//! route, and the jobs and startup checks that keep the session table sane.

use std::collections::HashMap;
use std::net::{IpAddr, SocketAddr};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use anyhow::{Context, Result};
// OsRng via argon2's own re-export, not the `rand` crate: argon2 0.5 bounds on
// rand_core 0.6 while rand 0.9 ships rand_core 0.9, so the two OsRng types are
// unrelated and do not satisfy each other's traits.
use argon2::Argon2;
use argon2::password_hash::rand_core::OsRng;
use argon2::password_hash::{PasswordHash, PasswordHasher, PasswordVerifier, SaltString};
use axum::Json;
use axum::extract::{ConnectInfo, Extension, State};
use axum::http::{HeaderMap, StatusCode, header};
use axum::response::IntoResponse;
use coda_core::Store;
use coda_core::job::JobQueue;
use serde::{Deserialize, Serialize};
use utoipa_axum::router::OpenApiRouter;
use utoipa_axum::routes;
use uuid::Uuid;

use crate::Shared;
use crate::error::{ApiError, ApiResult};

pub(crate) const SESSION_COOKIE: &str = "coda_session";
const PASSWORD_HASH_KEY: &str = "auth.password_hash";
const SESSION_TTL_DAYS: i64 = 30;

// -------------------------------------------------------------- login throttle

/// Throttle state keyed by source IP. A single Mutex is fine: the lock is held
/// only long enough to read/update a counter, never across an await point.
pub(crate) type LoginThrottle = Arc<Mutex<HashMap<IpAddr, (u32, Instant)>>>;

/// Throttle window: entries older than this are discarded.
const THROTTLE_WINDOW: Duration = Duration::from_secs(3600);

/// Exponential delay after N failed login attempts, capped at 30 s.
///
/// Argon2 itself costs ~100 ms on this hardware, which is not enough to stop
/// automated brute force. This adds cumulative delay on top of that cost.
fn throttle_delay(fail_count: u32) -> Duration {
    let ms = 500u64.saturating_mul(1u64 << fail_count.saturating_sub(1).min(15));
    Duration::from_millis(ms.min(30_000))
}

/// Public: the credential exchange itself cannot sit behind a session.
pub(crate) fn router() -> OpenApiRouter<Shared> {
    OpenApiRouter::new().routes(routes!(login))
}

/// Reject anything without a live session.
///
/// Deliberately a whole-router layer rather than a per-route opt-in: a new
/// handler is then protected by default, and forgetting to annotate it cannot
/// silently publish it.
pub(crate) async fn require_session(
    State(state): State<Shared>,
    headers: HeaderMap,
    request: axum::extract::Request,
    next: axum::middleware::Next,
) -> std::result::Result<axum::response::Response, ApiError> {
    let token = headers
        .get(header::COOKIE)
        .and_then(|v| v.to_str().ok())
        .and_then(|c| {
            c.split(';')
                .filter_map(|kv| kv.trim().split_once('='))
                .find(|(k, _)| *k == SESSION_COOKIE)
                .map(|(_, v)| v.to_string())
        })
        .ok_or(ApiError(StatusCode::UNAUTHORIZED, "not signed in".into()))?;

    let now = coda_core::clock::to_iso(std::time::SystemTime::now());
    let valid = sqlx::query_scalar::<_, i64>(
        "SELECT count(*) FROM session
          WHERE token = ?1 AND expires_at > ?2",
    )
    .bind(&token)
    .bind(&now)
    .fetch_one(state.store.pool())
    .await
    .map_err(ApiError::from)?;

    if valid == 0 {
        return Err(ApiError(StatusCode::UNAUTHORIZED, "session expired".into()));
    }
    Ok(next.run(request).await)
}

/// Reject state-mutating requests that lack a same-origin Origin header or
/// the correct Content-Type.
///
/// This layers on top of SameSite=Lax for defence in depth: a CSRF request
/// cannot carry the session cookie (SameSite blocks it), AND the Origin check
/// here means a same-site attacker cannot spoof the API by omitting the header.
pub(crate) async fn require_csrf(
    headers: HeaderMap,
    request: axum::extract::Request,
    next: axum::middleware::Next,
) -> std::result::Result<axum::response::Response, ApiError> {
    let method = request.method();

    // Safe methods cannot mutate state; CSRF does not apply.
    if matches!(
        method,
        &axum::http::Method::GET | &axum::http::Method::HEAD | &axum::http::Method::OPTIONS
    ) {
        return Ok(next.run(request).await);
    }

    // Mutations must carry application/json so browsers cannot submit them
    // as a form (form data cannot set a custom Content-Type).
    let ct = headers
        .get(header::CONTENT_TYPE)
        .and_then(|v| v.to_str().ok())
        .unwrap_or("");
    if !ct.starts_with("application/json") {
        return Err(ApiError(
            StatusCode::UNSUPPORTED_MEDIA_TYPE,
            "Content-Type must be application/json".into(),
        ));
    }

    // Origin must be present and match our Host.
    let origin = headers
        .get(header::ORIGIN)
        .and_then(|v| v.to_str().ok())
        .ok_or_else(|| {
            ApiError(
                StatusCode::FORBIDDEN,
                "Origin header required for mutations".into(),
            )
        })?;

    let host = headers
        .get(header::HOST)
        .and_then(|v| v.to_str().ok())
        .ok_or_else(|| ApiError(StatusCode::BAD_REQUEST, "Host header required".into()))?;

    // Strip scheme from origin: "https://host:port" -> "host:port".
    let origin_host = origin
        .find("://")
        .map(|i| &origin[i + 3..])
        .unwrap_or(origin);

    if origin_host != host {
        return Err(ApiError(
            StatusCode::FORBIDDEN,
            "cross-origin request rejected".into(),
        ));
    }

    Ok(next.run(request).await)
}

/// POST body for login.
#[derive(Deserialize, utoipa::ToSchema)]
struct LoginBody {
    password: String,
}

/// Successful login response.
#[derive(Serialize, utoipa::ToSchema)]
struct LoginOk {
    ok: bool,
}

/// Sign in and receive a session cookie.
#[utoipa::path(
    post,
    path = "/api/login",
    request_body = LoginBody,
    responses(
        (status = 200, description = "Signed in", body = LoginOk),
        (status = 401, description = "Wrong password"),
        (status = 503, description = "No password configured")
    ),
    tag = "auth"
)]
async fn login(
    State(state): State<Shared>,
    // ConnectInfo is set when the server uses into_make_service_with_connect_info.
    // Wrapping in Option<Extension<_>> avoids a panic when ConnectInfo is absent
    // (unit tests, direct oneshot calls).
    peer: Option<Extension<ConnectInfo<SocketAddr>>>,
    Json(body): Json<LoginBody>,
) -> ApiResult<impl IntoResponse> {
    let stored: Option<String> = sqlx::query_scalar("SELECT value FROM setting WHERE key = ?1")
        .bind(PASSWORD_HASH_KEY)
        .fetch_optional(state.store.pool())
        .await?;

    let Some(stored) = stored else {
        return Err(ApiError(
            StatusCode::SERVICE_UNAVAILABLE,
            "no password configured; start once with CODA_PASSWORD".into(),
        ));
    };

    let parsed = PasswordHash::new(&stored)
        .map_err(|_| ApiError(StatusCode::INTERNAL_SERVER_ERROR, "bad stored hash".into()))?;

    if Argon2::default()
        .verify_password(body.password.as_bytes(), &parsed)
        .is_err()
    {
        // Apply exponential delay before responding, then return a generic
        // error. The delay is per source IP and resets after THROTTLE_WINDOW.
        // Argon2 alone (~100 ms work factor) is not enough to stop automated
        // brute force; the throttle adds cumulative time.
        let ip = peer
            .map(|e| e.0.0.ip())
            .unwrap_or(IpAddr::from([127, 0, 0, 1]));
        let delay = {
            let mut map = state.throttle.lock().unwrap();
            // Evict expired entries first so the map stays small.
            map.retain(|_, (_, last)| last.elapsed() < THROTTLE_WINDOW);
            let entry = map.entry(ip).or_insert((0, Instant::now()));
            entry.0 += 1;
            entry.1 = Instant::now();
            throttle_delay(entry.0)
        };
        // Lock is released; sleep without holding it.
        tokio::time::sleep(delay).await;

        // Same shape and timing class as any other failure; no hint about
        // whether a password is configured.
        return Err(ApiError(
            StatusCode::UNAUTHORIZED,
            "invalid password".into(),
        ));
    }

    // Successful login: clear the throttle entry for this IP.
    if let Some(ip) = peer.map(|e| e.0.0.ip()) {
        state.throttle.lock().unwrap().remove(&ip);
    }

    let token = Uuid::new_v4().simple().to_string() + &Uuid::new_v4().simple().to_string();
    let now = coda_core::clock::to_iso(std::time::SystemTime::now());
    let expires = coda_core::clock::to_iso(
        std::time::SystemTime::now()
            + std::time::Duration::from_secs(SESSION_TTL_DAYS as u64 * 86_400),
    );
    sqlx::query(
        "INSERT INTO session (token, created_at, expires_at)
         VALUES (?1, ?2, ?3)",
    )
    .bind(&token)
    .bind(&now)
    .bind(&expires)
    .execute(state.store.pool())
    .await?;

    // HttpOnly so the token is not reachable from page scripts. Not Secure:
    // this binds to loopback and may be fronted by a reverse proxy that
    // terminates TLS; set it there.
    let cookie = format!(
        "{SESSION_COOKIE}={token}; HttpOnly; SameSite=Lax; Path=/; Max-Age={}",
        SESSION_TTL_DAYS * 86_400
    );
    Ok(([(header::SET_COOKIE, cookie)], Json(LoginOk { ok: true })))
}

/// Remove expired sessions and schedule the next daily purge.
pub(crate) async fn purge_sessions(queue: &JobQueue) -> Result<()> {
    let store = queue.store();
    let deleted = sqlx::query_scalar::<_, i64>(
        "DELETE FROM session
          WHERE expires_at < strftime('%Y-%m-%dT%H:%M:%fZ','now')
          RETURNING 1",
    )
    .fetch_all(store.pool())
    .await?
    .len();
    tracing::info!(deleted, "purged expired sessions");

    let next: String = sqlx::query_scalar("SELECT strftime('%Y-%m-%dT%H:%M:%fZ', 'now', '+1 day')")
        .fetch_one(store.pool())
        .await?;
    queue.enqueue_at("purge_sessions", "{}", &next).await?;
    Ok(())
}

/// Store a password hash on first run. Refuses to invent a default: a
/// self-hosted tool with a known default password is a published tool.
pub(crate) async fn ensure_password(store: &Store, supplied: Option<&str>) -> Result<()> {
    let existing: Option<String> = sqlx::query_scalar("SELECT value FROM setting WHERE key = ?1")
        .bind(PASSWORD_HASH_KEY)
        .fetch_optional(store.pool())
        .await?;

    if existing.is_some() {
        if supplied.is_some() {
            tracing::warn!("CODA_PASSWORD ignored: a password is already configured");
        }
        return Ok(());
    }

    let password = supplied
        .context("no password configured. Start once with CODA_PASSWORD set to choose one.")?;
    anyhow::ensure!(
        password.len() >= 12,
        "password must be at least 12 characters"
    );

    let salt = SaltString::generate(&mut OsRng);
    let hash = Argon2::default()
        .hash_password(password.as_bytes(), &salt)
        .map_err(|e| anyhow::anyhow!("hashing password: {e}"))?
        .to_string();

    sqlx::query("INSERT INTO setting (key, value) VALUES (?1, ?2)")
        .bind(PASSWORD_HASH_KEY)
        .bind(hash)
        .execute(store.pool())
        .await?;
    tracing::info!("password configured");
    Ok(())
}

/// Schedule the session-purge job on startup if none is already pending.
///
/// The purge job re-enqueues itself after each run, so this only fires once
/// per fresh database (or after the job is manually cleared).
pub(crate) async fn ensure_purge_scheduled(jobs: &JobQueue) -> Result<()> {
    let exists: Option<i64> = sqlx::query_scalar(
        "SELECT id FROM job
          WHERE kind = 'purge_sessions'
            AND status NOT IN ('done', 'failed')
          LIMIT 1",
    )
    .fetch_optional(jobs.store().pool())
    .await?;

    if exists.is_none() {
        jobs.enqueue("purge_sessions", "{}").await?;
        tracing::info!("scheduled initial session purge");
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use axum::body::Body;
    use axum::http::{Request, StatusCode, header};
    use tower::ServiceExt;

    use crate::routes::build_app;
    use crate::test_state;

    /// Mutating requests that have a valid session but no same-origin Origin
    /// must be rejected with 403, not 401.
    ///
    /// (require_session passes first, then require_csrf runs.)
    #[tokio::test]
    async fn mutations_without_origin_are_rejected_with_403() {
        let state = test_state().await;

        // Insert a session directly so require_session passes.
        let token = "test-csrf-token-aabbccddeeff";
        sqlx::query(
            "INSERT INTO session (token, created_at, expires_at)
             VALUES (?1,
                     '2026-01-01T00:00:00.000Z',
                     '2099-01-01T00:00:00.000Z')",
        )
        .bind(token)
        .execute(state.store.pool())
        .await
        .unwrap();

        let app = build_app(state, true);

        // POST with session but no Origin: expect 403 (CSRF rejection).
        let req = Request::builder()
            .method("POST")
            .uri("/api/wanted")
            .header(header::COOKIE, format!("coda_session={token}"))
            .header(header::CONTENT_TYPE, "application/json")
            .body(Body::empty())
            .unwrap();

        let resp = app.oneshot(req).await.unwrap();
        assert_eq!(
            resp.status(),
            StatusCode::FORBIDDEN,
            "POST without Origin must return 403"
        );
    }

    /// Mutating requests with a cross-origin Origin must be rejected with 403.
    #[tokio::test]
    async fn mutations_with_cross_origin_are_rejected_with_403() {
        let state = test_state().await;

        let token = "test-csrf-token-112233445566";
        sqlx::query(
            "INSERT INTO session (token, created_at, expires_at)
             VALUES (?1,
                     '2026-01-01T00:00:00.000Z',
                     '2099-01-01T00:00:00.000Z')",
        )
        .bind(token)
        .execute(state.store.pool())
        .await
        .unwrap();

        let app = build_app(state, true);

        let req = Request::builder()
            .method("POST")
            .uri("/api/wanted")
            .header(header::COOKIE, format!("coda_session={token}"))
            .header(header::CONTENT_TYPE, "application/json")
            .header(header::HOST, "localhost:8770")
            .header(header::ORIGIN, "http://evil.example.com")
            .body(Body::empty())
            .unwrap();

        let resp = app.oneshot(req).await.unwrap();
        assert_eq!(
            resp.status(),
            StatusCode::FORBIDDEN,
            "POST with cross-origin Origin must return 403"
        );
    }

    /// Mutating requests with wrong Content-Type must be rejected with 415.
    #[tokio::test]
    async fn mutations_without_json_content_type_are_rejected_with_415() {
        let state = test_state().await;

        let token = "test-csrf-token-aabbccddeeff99";
        sqlx::query(
            "INSERT INTO session (token, created_at, expires_at)
             VALUES (?1,
                     '2026-01-01T00:00:00.000Z',
                     '2099-01-01T00:00:00.000Z')",
        )
        .bind(token)
        .execute(state.store.pool())
        .await
        .unwrap();

        let app = build_app(state, true);

        let req = Request::builder()
            .method("POST")
            .uri("/api/wanted")
            .header(header::COOKIE, format!("coda_session={token}"))
            .header(header::CONTENT_TYPE, "application/x-www-form-urlencoded")
            .header(header::HOST, "localhost:8770")
            .header(header::ORIGIN, "http://localhost:8770")
            .body(Body::empty())
            .unwrap();

        let resp = app.oneshot(req).await.unwrap();
        assert_eq!(
            resp.status(),
            StatusCode::UNSUPPORTED_MEDIA_TYPE,
            "POST with form content-type must return 415"
        );
    }
}
