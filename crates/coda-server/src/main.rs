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
use serde::{Deserialize, Serialize};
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
    mb_url: String,

    #[arg(long, env = "CODA_BEETS_DB")]
    beets_db: std::path::PathBuf,

    /// Sets the password on first run. Ignored once one is stored.
    #[arg(long, env = "CODA_PASSWORD")]
    password: Option<String>,

    /// API key for slskd. Never stored in coda.db.
    #[arg(long, env = "CODA_SLSKD_API_KEY")]
    slskd_api_key: Option<ApiKey>,

    /// API key for betanin. Never stored in coda.db.
    #[arg(long, env = "CODA_BETANIN_API_KEY")]
    betanin_api_key: Option<ApiKey>,
}

struct AppState {
    store: Store,
    mb: MbReplica,
    beets: BeetsLibrary,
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

    let valid = sqlx::query_scalar::<_, i64>(
        "SELECT count(*) FROM session
          WHERE token = ?1 AND expires_at > strftime('%Y-%m-%dT%H:%M:%fZ','now')",
    )
    .bind(&token)
    .fetch_one(state.store.pool())
    .await
    .map_err(ApiError::from)?;

    if valid == 0 {
        return Err(ApiError(StatusCode::UNAUTHORIZED, "session expired".into()));
    }
    Ok(next.run(request).await)
}

#[derive(Deserialize)]
struct LoginBody {
    password: String,
}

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
    sqlx::query(
        "INSERT INTO session (token, created_at, expires_at)
         VALUES (?1, strftime('%Y-%m-%dT%H:%M:%fZ','now'),
                 strftime('%Y-%m-%dT%H:%M:%fZ','now', ?2))",
    )
    .bind(&token)
    .bind(format!("+{SESSION_TTL_DAYS} days"))
    .execute(state.store.pool())
    .await?;

    // HttpOnly so the token is not reachable from page scripts. Not Secure:
    // this binds to loopback and may be fronted by a reverse proxy that
    // terminates TLS; set it there.
    let cookie = format!(
        "{SESSION_COOKIE}={token}; HttpOnly; SameSite=Lax; Path=/; Max-Age={}",
        SESSION_TTL_DAYS * 86_400
    );
    Ok((
        [(header::SET_COOKIE, cookie)],
        Json(serde_json::json!({"ok": true})),
    ))
}

// -------------------------------------------------------------------- routes

async fn health() -> impl IntoResponse {
    Json(serde_json::json!({ "status": "ok" }))
}

#[derive(Serialize)]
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

#[derive(Deserialize)]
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

#[derive(Serialize)]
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
    let meta = state.mb.release_groups_by_mbids(&mbids).await?;
    let by_mbid: std::collections::HashMap<String, &coda_mb::ReleaseGroupRef> =
        meta.iter().map(|g| (g.mbid.to_string(), g)).collect();

    let ids: Vec<String> = items.iter().map(|i| i.rg_mbid.clone()).collect();
    let owned = state.beets.owned_release_groups(&ids).await?;

    Ok(Json(
        items
            .into_iter()
            .map(|i| {
                let m = by_mbid.get(&i.rg_mbid);
                WantedOut {
                    owned: owned.contains(&i.rg_mbid),
                    artist: m.map(|g| g.artist.clone()),
                    title: m.map(|g| g.title.clone()),
                    first_year: m.and_then(|g| g.first_year),
                    primary_type: m.and_then(|g| g.primary_type.clone()),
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

#[derive(Deserialize)]
struct AddWantedBody {
    rg_mbid: Uuid,
}

/// Add a release group to the wanted list.
///
/// This is what keeps requestrr working after Lidarr is retired. Ownership is
/// checked here rather than trusted from the caller, so a request for something
/// already held is reported rather than queued.
async fn add_wanted(
    State(state): State<Shared>,
    Json(body): Json<AddWantedBody>,
) -> ApiResult<impl IntoResponse> {
    let mbid = body.rg_mbid.to_string();

    let known = state.mb.release_groups_by_mbids(&[body.rg_mbid]).await?;
    let Some(group) = known.into_iter().next() else {
        return Err(ApiError(
            StatusCode::NOT_FOUND,
            "no such release group in the MusicBrainz replica".into(),
        ));
    };

    if state.beets.owns_release_group(&mbid, &[]).await?.is_some() {
        return Ok((
            StatusCode::OK,
            Json(serde_json::json!({
                "added": false, "reason": "already owned",
                "artist": group.artist, "title": group.title
            })),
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
        Json(serde_json::json!({
            "added": added,
            "reason": if added { "queued" } else { "already tracked" },
            "artist": group.artist, "title": group.title
        })),
    ))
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

    let store = Store::open(&args.db).await.context("opening coda.db")?;
    ensure_password(&store, args.password.as_deref()).await?;

    let jobs = JobQueue::new(store.clone());
    let runner = JobRunner::new(
        jobs,
        |job: coda_core::job::Job| async move {
            anyhow::bail!("no handler registered for job kind {:?}", job.kind)
        },
        JobRunnerConfig::default(),
    );
    let (shutdown_tx, shutdown_rx) = tokio::sync::watch::channel(false);
    let runner_task = tokio::spawn(runner.run(shutdown_rx));

    let mb = MbReplica::connect(&args.mb_url)
        .await
        .context("connecting to the MusicBrainz replica")?;
    let beets = BeetsLibrary::open(&args.beets_db)
        .await
        .context("opening the beets library")?;

    let state: Shared = Arc::new(AppState {
        store,
        mb,
        beets,
        slskd_api_key: args.slskd_api_key,
        betanin_api_key: args.betanin_api_key,
    });

    // Everything except health and login sits behind the session layer.
    let protected = Router::new()
        .route("/api/watches", get(list_watches))
        .route("/api/wanted", get(list_wanted).post(add_wanted))
        .route_layer(axum::middleware::from_fn_with_state(
            state.clone(),
            require_session,
        ));

    let app = Router::new()
        .route("/api/health", get(health))
        .route("/api/login", post(login))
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
}
