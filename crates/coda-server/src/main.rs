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

use std::net::SocketAddr;
use std::sync::Arc;

use anyhow::{Context, Result};
use secrecy::SecretString;
// OsRng via argon2's own re-export, not the `rand` crate: argon2 0.5 bounds on
// rand_core 0.6 while rand 0.9 ships rand_core 0.9, so the two OsRng types are
// unrelated and do not satisfy each other's traits.
use argon2::Argon2;
use argon2::password_hash::rand_core::OsRng;
use argon2::password_hash::{PasswordHash, PasswordHasher, PasswordVerifier, SaltString};
use axum::extract::{Query, State};
use axum::http::{HeaderMap, StatusCode, header};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use axum::{Json, Router};
use clap::Parser;
use coda_beets::BeetsLibrary;
use coda_core::job::{JobQueue, JobRunner, JobRunnerConfig};
use coda_core::{Store, WantedSource};
use coda_mb::MbReplica;
use hydrator::MbHydrator;
use serde::{Deserialize, Serialize};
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
    /// slskd API key. Wired to the HTTP client in M4.
    #[expect(dead_code, reason = "used by the slskd client in M4")]
    slskd_api_key: Option<ApiKey>,
    /// betanin API key. Wired to the hand-off call in M4.
    #[expect(dead_code, reason = "used by the betanin hand-off in M4")]
    betanin_api_key: Option<ApiKey>,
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
        // Same shape and timing class as any other failure; no hint about
        // whether a password is configured.
        return Err(ApiError(
            StatusCode::UNAUTHORIZED,
            "invalid password".into(),
        ));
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
    paths(health, login, list_watches, list_wanted, add_wanted),
    components(schemas(
        HealthOut,
        LoginBody,
        LoginOk,
        WatchOut,
        WantedOut,
        AddWantedBody,
        AddWantedOut,
    )),
    modifiers(&SecurityAddon),
    info(
        title = "coda",
        version = "0.1.0",
        description = "Music acquisition manager API"
    )
)]
struct ApiDoc;

/// Serve the OpenAPI spec as JSON. Public endpoint — no auth required: the
/// spec describes the API shape, not any data.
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

// ----------------------------------------------------------------------- run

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

    let jobs = JobQueue::new(store.clone());
    let prune_store = store.clone();
    let prune_jobs = jobs.clone();
    let runner = JobRunner::new(
        jobs.clone(),
        move |job: coda_core::job::Job| {
            let store = prune_store.clone();
            let jobs = prune_jobs.clone();
            async move {
                match job.kind.as_str() {
                    "prune_attempts" => {
                        let deleted = store.prune_old_attempts().await?;
                        tracing::info!(deleted, "pruned stale attempt rows");
                        let next: String = sqlx::query_scalar(
                            "SELECT strftime('%Y-%m-%dT%H:%M:%fZ','now','+24 hours')",
                        )
                        .fetch_one(store.pool())
                        .await?;
                        jobs.enqueue_at("prune_attempts", "{}", &next).await?;
                        Ok(())
                    }
                    other => anyhow::bail!("no handler registered for job kind {:?}", other),
                }
            }
        },
        JobRunnerConfig {
            healthcheck_url: args.hc_ping_url,
            ..JobRunnerConfig::default()
        },
    );
    // Enqueue the first prune at startup, unless one is already pending or
    // running (e.g. after a restart while the job was in flight).
    if !jobs.has_pending_or_running("prune_attempts").await? {
        jobs.enqueue("prune_attempts", "{}").await?;
    }
    let (shutdown_tx, shutdown_rx) = tokio::sync::watch::channel(false);
    let runner_task = tokio::spawn(runner.run(shutdown_rx));

    let mb = MbReplica::connect(&mb_url)
        .await
        .context("connecting to the MusicBrainz replica")?;
    let beets = BeetsLibrary::open(&beets_db)
        .await
        .context("opening the beets library")?;
    let hydrator = MbHydrator::new(mb, beets);

    let state: Shared = Arc::new(AppState {
        store,
        hydrator,
        slskd_api_key: args.slskd_api_key,
        betanin_api_key: args.betanin_api_key,
    });

    // Keep new handlers protected by default. --no-auth is an explicit
    // development override for a trusted, tailnet-only deployment.
    let mut protected = Router::new()
        .route("/api/watches", get(list_watches))
        .route("/api/wanted", get(list_wanted).post(add_wanted));
    if !no_auth {
        protected = protected.route_layer(axum::middleware::from_fn_with_state(
            state.clone(),
            require_session,
        ));
    }

    let app = Router::new()
        .route("/api/health", get(health))
        .route("/api/login", post(login))
        .route("/api/openapi.json", get(openapi_spec))
        .merge(protected)
        .fallback(serve_ui)
        .layer(tower_http::trace::TraceLayer::new_for_http())
        .with_state(state);

    let listener = tokio::net::TcpListener::bind(args.bind).await?;
    tracing::info!("listening on http://{}", args.bind);
    let signal_tx = shutdown_tx.clone();
    let server_result = axum::serve(listener, app)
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
