//! coda's HTTP API.
//!
//! Auth is on from the first route, not retrofitted. This process holds
//! credentials for slskd and betanin, which makes it a credential vault as much
//! as a music tool -- the failure mode to avoid is Huntarr's, where an
//! unauthenticated endpoint leaked every connected service's API key.
//!
//! Metadata never comes from coda's own database: the wanted list stores only
//! release-group MBIDs, hydrated per page from the MusicBrainz replica, with
//! ownership asked of beets. Both use batched lookups so a page costs two
//! queries rather than two per row.
//!
//! `MbHydrator` is the only path from handlers to external metadata. Handlers
//! do not hold references to `MbReplica` or `BeetsLibrary` directly, so N+1
//! patterns cannot appear without going through the hydrator's batch API.

mod hydrator;

mod discovery;

use std::collections::HashMap;
use std::net::{IpAddr, SocketAddr};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use anyhow::{Context, Result};
use secrecy::SecretString;
// OsRng via argon2's own re-export, not the `rand` crate: argon2 0.5 bounds on
// rand_core 0.6 while rand 0.9 ships rand_core 0.9, so the two OsRng types are
// unrelated and do not satisfy each other's traits.
use argon2::Argon2;
use argon2::password_hash::rand_core::OsRng;
use argon2::password_hash::{PasswordHash, PasswordHasher, PasswordVerifier, SaltString};
use axum::extract::{ConnectInfo, Extension, Path, Query, State};
use axum::http::{HeaderMap, StatusCode, header};
use axum::response::sse::{Event, KeepAlive, Sse};
use axum::response::{IntoResponse, Response};
use axum::routing::{delete, get, post};
use axum::{Json, Router};
use clap::Parser;
use coda_beets::BeetsLibrary;
use coda_core::job::{
    HandlerFuture, Job, JobEvent, JobHandler, JobQueue, JobRunner, JobRunnerConfig,
};
use coda_core::{Store, WantedSource, WatchKind};
use coda_mb::MbReplica;
use hydrator::MbHydrator;
use serde::{Deserialize, Serialize};
use std::convert::Infallible;
use tokio_stream::StreamExt as _;
use tokio_stream::wrappers::BroadcastStream;
use utoipa::OpenApi;
use uuid::Uuid;

#[derive(rust_embed::RustEmbed)]
#[folder = "../../ui/dist/"]
struct UiAssets;

const SESSION_COOKIE: &str = "coda_session";
const PASSWORD_HASH_KEY: &str = "auth.password_hash";
const SESSION_TTL_DAYS: i64 = 30;

/// An API key for an external service.
///
/// `Debug` and `Display` are intentionally absent or redacted so the value
/// cannot be emitted through tracing events, `{:?}` formatting, or
/// `serde::Serialize` (which `SecretString` does not implement by default).
/// Use `.expose_secret()` from the `secrecy::ExposeSecret` trait only at the
/// call site that constructs the HTTP request.
#[derive(Clone)]
struct ApiKey {
    /// Exposed to callers in M4 via `secrecy::ExposeSecret`.
    #[expect(dead_code, reason = "wired to HTTP clients in M4")]
    secret: SecretString,
}

impl std::fmt::Debug for ApiKey {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("[redacted]")
    }
}

impl std::str::FromStr for ApiKey {
    type Err = std::convert::Infallible;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        Ok(Self {
            secret: SecretString::from(s),
        })
    }
}

// -------------------------------------------------------------- login throttle

/// Throttle state keyed by source IP. A single Mutex is fine: the lock is held
/// only long enough to read/update a counter, never across an await point.
type LoginThrottle = Arc<Mutex<HashMap<IpAddr, (u32, Instant)>>>;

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

#[derive(Parser)]
struct Args {
    /// Bind address. Loopback by default: there is no firewall on this host, so
    /// a 0.0.0.0 bind is a LAN-wide bind.
    #[arg(long, env = "CODA_BIND", default_value = "127.0.0.1:8770")]
    bind: SocketAddr,

    #[arg(long, env = "CODA_DB", default_value = "coda.db")]
    db: std::path::PathBuf,

    #[arg(long, env = "CODA_MB_URL")]
    mb_url: Option<String>,

    #[arg(long, env = "CODA_BEETS_DB")]
    beets_db: Option<std::path::PathBuf>,

    /// Sets the password on first run. Ignored once one is stored.
    #[arg(long, env = "CODA_PASSWORD")]
    password: Option<String>,

    /// API key for slskd. Never stored in coda.db.
    #[arg(long, env = "CODA_SLSKD_API_KEY")]
    slskd_api_key: Option<ApiKey>,

    /// API key for betanin. Never stored in coda.db.
    #[arg(long, env = "CODA_BETANIN_API_KEY")]
    betanin_api_key: Option<ApiKey>,

    /// Disable session authentication. Use only on a trusted network.
    #[arg(long)]
    no_auth: bool,

    /// Directory for nightly `VACUUM INTO` snapshots.
    #[arg(long, env = "CODA_BACKUP_DIR")]
    backup_dir: Option<std::path::PathBuf>,

    /// How many days of snapshots to keep. Default 7.
    #[arg(long, env = "CODA_BACKUP_RETENTION_DAYS", default_value = "7")]
    backup_retention_days: u32,

    /// Optional healthchecks.io URL to ping after a successful backup.
    #[arg(long, env = "CODA_HEALTHCHECK_URL")]
    healthcheck_url: Option<String>,

    /// Healthchecks ping URL (e.g. http://127.0.0.1:8000/ping/<uuid>).
    /// When set, the job loop sends a GET on every iteration. A wedged loop
    /// stops pinging and triggers an alert after the healthchecks grace period.
    #[arg(long, env = "CODA_HC_PING_URL")]
    hc_ping_url: Option<String>,
    /// Print the OpenAPI spec to stdout as JSON and exit. No database or
    /// network connections are made; all other flags are ignored.
    #[arg(long)]
    dump_openapi: bool,
}

struct AppState {
    store: Store,
    /// The only path from handlers to external metadata. Holding `mb` and
    /// `beets` here rather than as named fields would let handlers bypass the
    /// batch pattern; the hydrator prevents that.
    hydrator: MbHydrator,
    /// Broadcast sender for SSE subscribers. Each `GET /api/events` call
    /// calls `.subscribe()` to get its own receiver.
    event_tx: tokio::sync::broadcast::Sender<JobEvent>,
    /// slskd API key. Wired to the HTTP client in M4.
    #[expect(dead_code, reason = "used by the slskd client in M4")]
    slskd_api_key: Option<ApiKey>,
    /// betanin API key. Wired to the hand-off call in M4.
    #[expect(dead_code, reason = "used by the betanin hand-off in M4")]
    betanin_api_key: Option<ApiKey>,
    throttle: LoginThrottle,
}

type Shared = Arc<AppState>;

// ----------------------------------------------------------------- responses

#[derive(Debug)]
struct ApiError(StatusCode, String);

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
);

type ApiResult<T> = std::result::Result<T, ApiError>;

// ---------------------------------------------------------------------- auth

/// Reject anything without a live session.
///
/// Deliberately a whole-router layer rather than a per-route opt-in: a new
/// handler is then protected by default, and forgetting to annotate it cannot
/// silently publish it.
async fn require_session(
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
async fn require_csrf(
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

// -------------------------------------------------------------------- schemas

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

/// A watch entry — one label, artist, or series being monitored.
#[derive(Serialize, utoipa::ToSchema)]
struct WatchOut {
    id: i64,
    kind: String,
    mbid: String,
    name: String,
    enabled: bool,
    filters: serde_json::Value,
    last_run_at: Option<String>,
    wanted_count: i64,
}

/// Query parameters for the wanted list.
#[derive(Deserialize, utoipa::IntoParams)]
struct WantedQuery {
    #[serde(default = "default_state")]
    state: String,
    #[serde(default = "default_limit")]
    limit: i64,
}

fn default_state() -> String {
    "wanted".into()
}
fn default_limit() -> i64 {
    50
}

/// A wanted release group with MusicBrainz metadata hydrated at request time.
#[derive(Serialize, utoipa::ToSchema)]
struct WantedOut {
    id: i64,
    rg_mbid: String,
    state: String,
    source: String,
    added_at: String,
    // Hydrated from MusicBrainz, never stored here.
    artist: Option<String>,
    title: Option<String>,
    first_year: Option<i32>,
    primary_type: Option<String>,
    /// Asked of beets at request time. Not a column anywhere.
    owned: bool,
}

/// POST body for adding a release group to the wanted list.
#[derive(Deserialize, utoipa::ToSchema)]
struct AddWantedBody {
    rg_mbid: Uuid,
}

/// Response from adding a wanted item.
#[derive(Serialize, utoipa::ToSchema)]
struct AddWantedOut {
    added: bool,
    reason: String,
    artist: String,
    title: String,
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
                error: Some(e.to_string()),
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
    /// slskd connectivity -- reported once the URL is configured (M4).
    slskd: DepHealth,
    /// betanin connectivity -- reported once the URL is configured (M4).
    betanin: DepHealth,
}

// --------------------------------------------------------------------- handlers

/// Report the health of each dependency independently. Always returns 200.
///
/// Unauthenticated so monitoring tools can check it. slskd and betanin are
/// not yet wired in (M4) and always return `not_configured`.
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
    let (mb, beets) = state.hydrator.ping().await;
    Json(HealthOut {
        mb: DepHealth::from_ping(mb),
        beets: DepHealth::from_ping(beets),
        slskd: DepHealth::not_configured(),
        betanin: DepHealth::not_configured(),
    })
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
/// `stale` is true when the snapshot is older than 45 days (monthly import
/// plus two weeks of buffer). The UI shows a warning when this is true.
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
    const STALE_THRESHOLD_DAYS: i64 = 45;
    Ok(Json(ReplicaOut {
        schema_name: info.schema_name.clone(),
        snapshot_date: info.snapshot_date.to_string(),
        age_days: info.age_days,
        stale: info.age_days > STALE_THRESHOLD_DAYS,
    }))
}

// ---------------------------------------------------------------------- status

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

/// List all watches.
#[utoipa::path(
    get,
    path = "/api/watches",
    responses(
        (status = 200, description = "Watch list", body = Vec<WatchOut>),
        (status = 401, description = "Not signed in")
    ),
    security(("cookieAuth" = [])),
    tag = "watches"
)]
async fn list_watches(State(state): State<Shared>) -> ApiResult<Json<Vec<WatchOut>>> {
    let watches = state.store.list_watches().await?;
    let wanted_counts = state.store.count_wanted_by_watch().await?;
    Ok(Json(
        watches
            .into_iter()
            .map(|w| WatchOut {
                id: w.id,
                kind: w.kind,
                mbid: w.mbid,
                name: w.name,
                enabled: w.enabled,
                filters: serde_json::from_str(&w.filters).unwrap_or(serde_json::Value::Null),
                last_run_at: w.last_run_at,
                wanted_count: wanted_counts.get(&w.id).copied().unwrap_or(0),
            })
            .collect(),
    ))
}

/// POST body for adding a watch.
#[derive(Deserialize, utoipa::ToSchema)]
struct AddWatchBody {
    kind: String,
    mbid: Uuid,
}

/// The watch that was added or refreshed.
#[derive(Serialize, utoipa::ToSchema)]
struct AddWatchOut {
    id: i64,
    name: String,
}

/// Add a watch for a label, artist, series, or release group.
///
/// The MBID is validated against the MusicBrainz replica, which also supplies
/// the canonical name. Posting the same (kind, mbid) pair again is idempotent:
/// the name is refreshed and the existing watch id is returned.
#[utoipa::path(
    post,
    path = "/api/watches",
    request_body = AddWatchBody,
    responses(
        (status = 201, description = "Watch added", body = AddWatchOut),
        (status = 401, description = "Not signed in"),
        (status = 404, description = "MBID not in the replica"),
        (status = 422, description = "Unknown watch kind")
    ),
    security(("cookieAuth" = [])),
    tag = "watches"
)]
async fn add_watch(
    State(state): State<Shared>,
    Json(body): Json<AddWatchBody>,
) -> ApiResult<impl IntoResponse> {
    let kind = WatchKind::parse(&body.kind).ok_or_else(|| {
        ApiError(
            StatusCode::UNPROCESSABLE_ENTITY,
            format!(
                "unknown watch kind {:?}; expected label|series|artist|release_group",
                body.kind
            ),
        )
    })?;

    let name = state
        .hydrator
        .entity_name(kind.as_str(), body.mbid)
        .await?
        .ok_or_else(|| {
            ApiError(
                StatusCode::NOT_FOUND,
                format!("MBID {} not found in the MusicBrainz replica", body.mbid),
            )
        })?;

    let id = state
        .store
        .upsert_watch(kind, &body.mbid.to_string(), &name, "{}")
        .await?;

    Ok((StatusCode::CREATED, Json(AddWatchOut { id, name })))
}

/// Remove a watch. Wanted items that came from this watch are not deleted;
/// their source_watch_id is set to NULL by the foreign key's ON DELETE SET NULL.
#[utoipa::path(
    delete,
    path = "/api/watches/{id}",
    params(("id" = i64, Path, description = "Watch id")),
    responses(
        (status = 204, description = "Watch removed"),
        (status = 401, description = "Not signed in"),
        (status = 404, description = "No such watch")
    ),
    security(("cookieAuth" = [])),
    tag = "watches"
)]
async fn remove_watch(
    State(state): State<Shared>,
    Path(id): Path<i64>,
) -> ApiResult<impl IntoResponse> {
    let deleted = state.store.delete_watch(id).await?;
    if deleted {
        Ok(StatusCode::NO_CONTENT)
    } else {
        Err(ApiError(StatusCode::NOT_FOUND, "watch not found".into()))
    }
}

/// List wanted release groups, filtered by state.
#[utoipa::path(
    get,
    path = "/api/wanted",
    params(WantedQuery),
    responses(
        (status = 200, description = "Wanted list", body = Vec<WantedOut>),
        (status = 401, description = "Not signed in")
    ),
    security(("cookieAuth" = [])),
    tag = "wanted"
)]
async fn list_wanted(
    State(state): State<Shared>,
    Query(q): Query<WantedQuery>,
) -> ApiResult<Json<Vec<WantedOut>>> {
    let limit = q.limit.clamp(1, 500);
    let items = state.store.list_wanted(&q.state, limit).await?;

    // Two batched lookups for the whole page, not two per row.
    let mbids: Vec<Uuid> = items
        .iter()
        .filter_map(|i| Uuid::parse_str(&i.rg_mbid).ok())
        .collect();
    let hydrated = state.hydrator.hydrate_page(&mbids).await;

    Ok(Json(
        items
            .into_iter()
            .map(|i| {
                let uuid = Uuid::parse_str(&i.rg_mbid).ok();
                let h = uuid.and_then(|u| hydrated.get(&u));
                WantedOut {
                    owned: h.map(|h| h.owned).unwrap_or(false),
                    artist: h.and_then(|h| h.meta.as_ref().map(|g| g.artist.clone())),
                    title: h.and_then(|h| h.meta.as_ref().map(|g| g.title.clone())),
                    first_year: h.and_then(|h| h.meta.as_ref().and_then(|g| g.first_year)),
                    primary_type: h
                        .and_then(|h| h.meta.as_ref().and_then(|g| g.primary_type.clone())),
                    id: i.id,
                    rg_mbid: i.rg_mbid,
                    state: i.state,
                    source: i.source,
                    added_at: i.added_at,
                }
            })
            .collect(),
    ))
}

/// Add a release group to the wanted list.
///
/// This is what keeps requestrr working after Lidarr is retired. Ownership is
/// checked here rather than trusted from the caller, so a request for something
/// already held is reported rather than queued.
#[utoipa::path(
    post,
    path = "/api/wanted",
    request_body = AddWantedBody,
    responses(
        (status = 201, description = "Added to wanted list", body = AddWantedOut),
        (status = 200, description = "Already tracked or already owned", body = AddWantedOut),
        (status = 401, description = "Not signed in"),
        (status = 404, description = "MBID not in replica")
    ),
    security(("cookieAuth" = [])),
    tag = "wanted"
)]
async fn add_wanted(
    State(state): State<Shared>,
    Json(body): Json<AddWantedBody>,
) -> ApiResult<impl IntoResponse> {
    let mbid = body.rg_mbid.to_string();

    let Some(group) = state.hydrator.lookup_release_group(body.rg_mbid).await? else {
        return Err(ApiError(
            StatusCode::NOT_FOUND,
            "no such release group in the MusicBrainz replica".into(),
        ));
    };

    // If beets is down, skip the ownership check and add the item. A false
    // "not owned" is safer than refusing to queue music the user wants.
    let is_owned = match state.hydrator.owns(&mbid, &[]).await {
        Ok(result) => result.is_some(),
        Err(e) => {
            tracing::warn!(error = %e, "beets library unavailable; ownership check skipped for add_wanted");
            false
        }
    };
    if is_owned {
        return Ok((
            StatusCode::OK,
            Json(AddWantedOut {
                added: false,
                reason: "already owned".into(),
                artist: group.artist,
                title: group.title,
            }),
        ));
    }

    let added = state
        .store
        .add_wanted(&mbid, WantedSource::Api, None)
        .await?;
    Ok((
        if added {
            StatusCode::CREATED
        } else {
            StatusCode::OK
        },
        Json(AddWantedOut {
            added,
            reason: if added {
                "queued".into()
            } else {
                "already tracked".into()
            },
            artist: group.artist,
            title: group.title,
        }),
    ))
}

/// Stream job state-change events as Server-Sent Events.
///
/// Each `event:` field names the transition ("job.queued", "job.started",
/// "job.completed", "job.failed"). `data:` is JSON with `id`, `job_kind`,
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

// ---------------------------------------------------------- acquisition routes

/// Whether acquisition is paused.
#[derive(Serialize, utoipa::ToSchema)]
struct AcquisitionOut {
    paused: bool,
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
    Ok(Json(AcquisitionOut { paused }))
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
    Ok(Json(AcquisitionOut { paused: true }))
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
    Ok(Json(AcquisitionOut { paused: false }))
}

// ---------------------------------------------------------------- OpenAPI spec

/// Adds the cookieAuth security scheme to the generated spec. utoipa 5 does
/// not expose security-scheme registration in the `#[openapi]` attribute
/// directly; the `Modify` trait is the supported extension point.
struct SecurityAddon;

impl utoipa::Modify for SecurityAddon {
    fn modify(&self, openapi: &mut utoipa::openapi::OpenApi) {
        use utoipa::openapi::security::{ApiKey, ApiKeyValue, SecurityScheme};
        if let Some(components) = openapi.components.as_mut() {
            components.add_security_scheme(
                "cookieAuth",
                SecurityScheme::ApiKey(ApiKey::Cookie(ApiKeyValue::new(SESSION_COOKIE))),
            );
        }
    }
}

#[derive(OpenApi)]
#[openapi(
    paths(
        health,
        login,
        list_watches,
        add_watch,
        remove_watch,
        list_wanted,
        add_wanted,
        get_acquisition,
        pause_acquisition,
        resume_acquisition,
        get_replica,
        get_status,
    ),
    components(schemas(
        HealthOut,
        LoginBody,
        LoginOk,
        WatchOut,
        AddWatchBody,
        AddWatchOut,
        WantedOut,
        AddWantedBody,
        AddWantedOut,
        AcquisitionOut,
        ReplicaOut,
        StatusOut,
    )),
    modifiers(&SecurityAddon),
    info(
        title = "coda",
        version = "0.1.0",
        description = "Music acquisition manager API"
    )
)]
struct ApiDoc;

/// Serve the OpenAPI spec as JSON. `build_app` protects this route alongside
/// the other API endpoints.
async fn openapi_spec() -> impl IntoResponse {
    let spec = ApiDoc::openapi();
    Json(spec)
}

// --------------------------------------------------------------------- UI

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

// ----------------------------------------------------------------------- app

/// Build the application router for the given state.
///
/// Extracted from `main` so tests can call it with a test state. Protected
/// routes sit behind `require_session` (outermost) and `require_csrf` (inner,
/// for mutations only), so the auth check runs before the CSRF check and a
/// missing session never leaks information about what CSRF would have done.
///
/// Add new routes to the `protected` sub-router; they are then covered by
/// both layers automatically. Adding a route outside `protected` and outside
/// the explicit exempt list (`/api/health`, `/api/login`) is a security bug
/// caught by `unauthenticated_requests_to_protected_routes_return_401`.
pub(crate) fn build_app(state: Shared, auth_enabled: bool) -> Router {
    let mut protected = Router::new()
        .route("/api/openapi.json", get(openapi_spec))
        .route("/api/watches", get(list_watches).post(add_watch))
        .route("/api/watches/{id}", delete(remove_watch))
        .route("/api/wanted", get(list_wanted).post(add_wanted))
        .route("/api/acquisition", get(get_acquisition))
        .route(
            "/api/acquisition/pause",
            post(pause_acquisition).delete(resume_acquisition),
        )
        .route("/api/replica", get(get_replica))
        .route("/api/status", get(get_status))
        .route("/api/events", get(stream_events));
    if auth_enabled {
        // require_csrf is inner: runs only when require_session passes.
        protected = protected.route_layer(axum::middleware::from_fn(require_csrf));
        // require_session is outer: runs first on every request.
        protected = protected.route_layer(axum::middleware::from_fn_with_state(
            state.clone(),
            require_session,
        ));
    }

    Router::new()
        .route("/api/health", get(health))
        .route("/api/login", post(login))
        .merge(protected)
        .fallback(serve_ui)
        .layer(tower_http::trace::TraceLayer::new_for_http())
        .with_state(state)
}

// ----------------------------------------------------------------------- run

/// Job handler that routes `discover_watch` jobs to the discovery module.
///
/// Clone is cheap: all three inner types are reference-counted.
#[derive(Clone)]
struct CodaJobHandler {
    queue: JobQueue,
    mb: MbReplica,
    beets: BeetsLibrary,
    backup_config: Option<coda_core::backup::BackupConfig>,
}

impl JobHandler for CodaJobHandler {
    fn handle(&self, job: Job) -> HandlerFuture {
        let queue = self.queue.clone();
        let mb = self.mb.clone();
        let beets = self.beets.clone();
        let backup_config = self.backup_config.clone();
        Box::pin(async move {
            match job.kind.as_str() {
                "prune_attempts" => prune_attempts(&queue).await,
                "purge_sessions" => purge_sessions(&queue).await,
                "backup" => {
                    let Some(config) = backup_config else {
                        anyhow::bail!("backup job scheduled but CODA_BACKUP_DIR not set");
                    };
                    coda_core::backup::run_backup(queue.store().pool(), &config).await?;
                    let next = chrono::Utc::now() + chrono::Duration::try_hours(24).unwrap();
                    let next_str = next.to_rfc3339_opts(chrono::SecondsFormat::Millis, true);
                    queue.enqueue_at("backup", "{}", &next_str).await?;
                    Ok(())
                }
                _ => discovery::handle_job(&queue, &mb, &beets, job).await,
            }
        })
    }
}

/// Apply the attempt retention rule, then schedule the next run in 24 hours.
async fn prune_attempts(queue: &JobQueue) -> Result<()> {
    let store = queue.store();
    let deleted = store.prune_old_attempts().await?;
    tracing::info!(deleted, "pruned stale attempt rows");
    let next: String =
        sqlx::query_scalar("SELECT strftime('%Y-%m-%dT%H:%M:%fZ','now','+24 hours')")
            .fetch_one(store.pool())
            .await?;
    queue.enqueue_at("prune_attempts", "{}", &next).await?;
    Ok(())
}

/// Remove expired sessions and schedule the next daily purge.
async fn purge_sessions(queue: &JobQueue) -> Result<()> {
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
async fn ensure_password(store: &Store, supplied: Option<&str>) -> Result<()> {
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
async fn ensure_purge_scheduled(jobs: &JobQueue) -> Result<()> {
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

#[tokio::main]
async fn main() -> Result<()> {
    tracing_subscriber::fmt()
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_default_env()
                .unwrap_or_else(|_| "coda_server=info,warn".into()),
        )
        .init();

    // Before parsing: clap reads CODA_* from the environment.
    dotenvy::dotenv().ok();
    let args = Args::parse();

    // --dump-openapi: print spec and exit without touching the database or
    // any network connections. Useful for build-time TS type generation.
    if args.dump_openapi {
        let spec = ApiDoc::openapi();
        println!("{}", serde_json::to_string_pretty(&spec)?);
        return Ok(());
    }

    let mb_url = args
        .mb_url
        .context("CODA_MB_URL is required (use --dump-openapi to skip)")?;
    let beets_db = args
        .beets_db
        .context("CODA_BEETS_DB is required (use --dump-openapi to skip)")?;
    let no_auth = args.no_auth;

    let store = Store::open(&args.db).await.context("opening coda.db")?;
    if no_auth {
        tracing::warn!("session authentication disabled by --no-auth");
    } else {
        ensure_password(&store, args.password.as_deref()).await?;
    }

    let mb = MbReplica::connect(&mb_url)
        .await
        .context("connecting to the MusicBrainz replica")?;
    let beets = BeetsLibrary::open(&beets_db)
        .await
        .context("opening the beets library")?;

    let jobs = JobQueue::new(store.clone());
    let event_tx = jobs.event_sender();
    let backup_config = args.backup_dir.map(|dir| coda_core::backup::BackupConfig {
        dir,
        retention_days: args.backup_retention_days,
        healthcheck_url: args.healthcheck_url,
    });

    ensure_purge_scheduled(&jobs).await?;

    // Before starting the runner: ensure every enabled watch has a pending job
    // so a server restart never silently drops scheduled work.
    discovery::seed_discovery_jobs(&jobs)
        .await
        .context("seeding discovery jobs")?;

    // Schedule the first snapshot for the next 02:00 UTC when backups are configured.
    if let Some(config) = &backup_config {
        let has_pending: i64 = sqlx::query_scalar(
            "SELECT count(*) FROM job WHERE kind = 'backup' AND status IN ('pending','running')",
        )
        .fetch_one(store.pool())
        .await?;
        if has_pending == 0 {
            let now = chrono::Utc::now();
            let mut next = now
                .date_naive()
                .and_hms_opt(2, 0, 0)
                .unwrap()
                .and_local_timezone(chrono::Utc)
                .unwrap();
            if next <= now {
                next += chrono::Duration::try_days(1).unwrap();
            }
            let next_str = next.to_rfc3339_opts(chrono::SecondsFormat::Millis, true);
            jobs.enqueue_at("backup", "{}", &next_str).await?;
            tracing::info!(dir = %config.dir.display(), next = %next_str, "scheduled nightly backup");
        }
    }

    // Enqueue the first prune at startup, unless one is already pending or
    // running (e.g. after a restart while the job was in flight).
    if !jobs.has_pending_or_running("prune_attempts").await? {
        jobs.enqueue("prune_attempts", "{}").await?;
    }

    let handler = CodaJobHandler {
        queue: jobs.clone(),
        mb: mb.clone(),
        beets: beets.clone(),
        backup_config,
    };
    let runner = JobRunner::new(
        jobs,
        handler,
        JobRunnerConfig {
            healthcheck_url: args.hc_ping_url,
            ..JobRunnerConfig::default()
        },
    );
    let (shutdown_tx, shutdown_rx) = tokio::sync::watch::channel(false);
    let runner_task = tokio::spawn(runner.run(shutdown_rx));

    let hydrator = MbHydrator::new(mb, beets);
    let state: Shared = Arc::new(AppState {
        store,
        hydrator,
        event_tx,
        slskd_api_key: args.slskd_api_key,
        betanin_api_key: args.betanin_api_key,
        throttle: Arc::new(Mutex::new(HashMap::new())),
    });

    let app = build_app(state, !args.no_auth);

    let listener = tokio::net::TcpListener::bind(args.bind).await?;
    tracing::info!("listening on http://{}", args.bind);
    let signal_tx = shutdown_tx.clone();
    let server_result = axum::serve(
        listener,
        // ConnectInfo supplies the client IP to login throttling.
        app.into_make_service_with_connect_info::<SocketAddr>(),
    )
    .with_graceful_shutdown(async move {
        let _ = tokio::signal::ctrl_c().await;
        let _ = signal_tx.send(true);
    })
    .await;
    let _ = shutdown_tx.send(true);
    runner_task.await.context("joining job runner")?;
    server_result?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::body::Body;
    use axum::http::{Request, StatusCode};
    use tower::ServiceExt;

    async fn test_state() -> Shared {
        let dir = std::env::temp_dir().join(format!("coda-auth-test-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();
        let store = coda_core::Store::open(dir.join("coda.db"))
            .await
            .expect("open test store");
        let event_tx = JobQueue::new(store.clone()).event_sender();
        Arc::new(AppState {
            store,
            hydrator: MbHydrator::new(
                coda_mb::MbReplica::for_testing(),
                coda_beets::BeetsLibrary::for_testing().await,
            ),
            event_tx,
            slskd_api_key: None,
            betanin_api_key: None,
            throttle: Arc::new(Mutex::new(HashMap::new())),
        })
    }

    /// Every API route except /api/health and /api/login must return 401 when
    /// no session cookie is present.
    ///
    /// When adding a new API route, add it here first and confirm it returns
    /// 401. If the route belongs outside `protected` by design, document why
    /// and list it in the comment below.
    ///
    /// Deliberately exempt (accessible without a session):
    ///   GET  /api/health   -- liveness check, no state
    ///   POST /api/login    -- the credential exchange itself
    #[tokio::test]
    async fn unauthenticated_requests_to_protected_routes_return_401() {
        let app = build_app(test_state().await, true);

        let cases = [
            ("GET", "/api/openapi.json"),
            ("GET", "/api/watches"),
            ("POST", "/api/watches"),
            ("DELETE", "/api/watches/1"),
            ("GET", "/api/wanted"),
            ("POST", "/api/wanted"),
            ("GET", "/api/acquisition"),
            ("POST", "/api/acquisition/pause"),
            ("DELETE", "/api/acquisition/pause"),
            ("GET", "/api/replica"),
            ("GET", "/api/events"),
            ("GET", "/api/status"),
        ];

        for (method, path) in cases {
            let req = Request::builder()
                .method(method)
                .uri(path)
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

    #[tokio::test]
    async fn root_ui_response_is_html() {
        let response = serve_ui("/".parse().unwrap()).await;

        assert_eq!(
            response.headers().get(header::CONTENT_TYPE).unwrap(),
            "text/html"
        );
    }

    // ----------------------------------------------------------------- secrets

    /// `ApiKey` debug output must never contain the key value.
    ///
    /// Tracing events formatted with `?field` use `Debug`, so this is the
    /// primary log-leak surface.
    #[test]
    fn api_key_debug_is_redacted() {
        let key: ApiKey = "super-secret-slskd-token".parse().unwrap();
        let repr = format!("{key:?}");
        assert!(
            !repr.contains("super-secret-slskd-token"),
            "key value leaked in Debug output: {repr}"
        );
        assert!(
            repr.contains("redacted"),
            "expected '[redacted]' marker, got: {repr}"
        );
    }

    /// A struct that holds an `ApiKey` must not leak the key through its own
    /// `Debug` formatting — covering the case where the whole `AppState` or a
    /// request struct is traced.
    #[test]
    fn api_key_in_struct_debug_is_redacted() {
        #[derive(Debug)]
        #[allow(dead_code)]
        struct Ctx {
            key: ApiKey,
            name: &'static str,
        }
        let ctx = Ctx {
            key: "super-secret-betanin-token".parse().unwrap(),
            name: "betanin",
        };
        let repr = format!("{ctx:?}");
        assert!(
            !repr.contains("super-secret-betanin-token"),
            "key value leaked in struct Debug: {repr}"
        );
    }

    /// A tracing event that includes an `ApiKey` field must not emit the key
    /// value to the subscriber's output.
    ///
    /// This covers the `tracing::info!(key = ?key, ...)` pattern used when
    /// initialising HTTP clients.
    #[test]
    fn api_key_not_emitted_to_tracing() {
        use std::io;
        use std::sync::{Arc, Mutex};
        use tracing_subscriber::fmt::MakeWriter;

        let key_value = "SECRET_SHOULD_NOT_APPEAR";
        let key: ApiKey = key_value.parse().unwrap();

        // A shared buffer that captures every byte the subscriber writes.
        struct BufWriter(Arc<Mutex<Vec<u8>>>);

        impl io::Write for BufWriter {
            fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
                self.0.lock().unwrap().extend_from_slice(bytes);
                Ok(bytes.len())
            }

            fn flush(&mut self) -> io::Result<()> {
                Ok(())
            }
        }

        impl<'a> MakeWriter<'a> for BufWriter {
            type Writer = BufWriter;

            fn make_writer(&'a self) -> Self::Writer {
                BufWriter(Arc::clone(&self.0))
            }
        }

        let buf: Arc<Mutex<Vec<u8>>> = Arc::new(Mutex::new(Vec::new()));
        let subscriber = tracing_subscriber::fmt()
            .with_writer(BufWriter(Arc::clone(&buf)))
            .finish();

        tracing::subscriber::with_default(subscriber, || {
            tracing::info!(key = ?key, "would connect to slskd");
        });

        let buf_locked = buf.lock().unwrap();
        let logged = String::from_utf8_lossy(&buf_locked);
        assert!(
            !logged.contains(key_value),
            "key value appeared in tracing output: {logged}"
        );
    }

    #[test]
    fn openapi_spec_is_valid_json() {
        let spec = ApiDoc::openapi();
        let json = serde_json::to_string(&spec).expect("spec serialises");
        let parsed: serde_json::Value =
            serde_json::from_str(&json).expect("serialised spec parses back");
        assert_eq!(parsed["info"]["title"], "coda");
        assert!(parsed["paths"].is_object());
    }
}
