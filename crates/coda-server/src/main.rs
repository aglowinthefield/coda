//! coda's HTTP API.
//!
//! Auth is on from the first route, not retrofitted. This process holds
//! credentials for slskd and the importer, which makes it a credential vault as much
//! as a music tool -- the failure mode to avoid is Huntarr's, where an
//! unauthenticated endpoint leaked every connected service's API key. An
//! importer key saved from the settings page is accepted and never returned
//! (ADR 0008).
//!
//! Metadata never comes from coda's own database: the wanted list stores only
//! release-group MBIDs, hydrated per page from the MusicBrainz replica, with
//! ownership asked of beets. Both use batched lookups so a page costs two
//! queries rather than two per row.
//!
//! `MbHydrator` is the only path from handlers to external metadata. Handlers
//! do not hold references to `MbReplica` or `BeetsLibrary` directly, so N+1
//! patterns cannot appear without going through the hydrator's batch API.

mod discovery;
mod error;
mod grab;
mod hydrator;
mod importer;
mod importer_settings;
mod jobs;
mod monitor;
mod owned_sweep;
mod ownership;
mod routes;
mod search;
mod search_sweep;

use std::collections::HashMap;
use std::net::SocketAddr;
use std::sync::{Arc, Mutex};

use anyhow::{Context, Result};
use clap::Parser;
use coda_beets::BeetsLibrary;
use coda_core::Store;
use coda_core::job::{JobEvent, JobQueue, JobRunner, JobRunnerConfig};
use coda_mb::MbReplica;
use hydrator::MbHydrator;
use secrecy::{ExposeSecret, SecretString};

/// An API key for an external service.
///
/// `Debug` and `Display` are intentionally absent or redacted so the value
/// cannot be emitted through tracing events, `{:?}` formatting, or
/// `serde::Serialize` (which `SecretString` does not implement by default).
/// Use `.expose_secret()` from the `secrecy::ExposeSecret` trait only at the
/// call site that constructs the HTTP request.
#[derive(Clone)]
struct ApiKey {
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

    /// slskd base URL.
    #[arg(long, env = "CODA_SLSKD_URL", default_value = "http://localhost:5030")]
    slskd_url: String,

    /// API key for slskd. Never stored in coda.db. Without it, searching is
    /// off and the search endpoints answer 503.
    #[arg(long, env = "CODA_SLSKD_API_KEY")]
    slskd_api_key: Option<ApiKey>,

    /// slskd's downloads directory as coda sees it. The Imports page reads
    /// it, and a download starts only if its filesystem has room. Without it,
    /// that page answers 503 and downloads start however full the disk is.
    #[arg(long, env = "CODA_DOWNLOAD_DIR")]
    download_dir: Option<std::path::PathBuf>,

    /// Who takes a finished album folder: none | betanin | wrtag | command |
    /// webhook. `none` (the default) turns hand-off off: finished grabs wait
    /// as `downloaded` until an importer is configured (ADR 0007).
    #[arg(long, env = "CODA_IMPORTER", default_value = "none")]
    importer: String,

    /// betanin, wrtag or webhook base URL.
    #[arg(long, env = "CODA_IMPORTER_URL")]
    importer_url: Option<String>,

    /// betanin X-API-Key, wrtag basic-auth password, or webhook X-API-Key.
    /// A key saved from the settings page overrides it (ADR 0008).
    #[arg(long, env = "CODA_IMPORTER_API_KEY")]
    importer_api_key: Option<ApiKey>,

    /// Executable for `CODA_IMPORTER=command`: called with the album folder
    /// as its argument and the context in CODA_* variables.
    #[arg(long, env = "CODA_IMPORTER_COMMAND")]
    importer_command: Option<std::path::PathBuf>,

    /// wrtag operation: copy (default), move or reflink.
    #[arg(long, env = "CODA_IMPORTER_OPERATION")]
    importer_operation: Option<String>,

    /// Seconds a `command` importer may run before it is killed. Default 600.
    #[arg(long, env = "CODA_IMPORTER_TIMEOUT_SECS")]
    importer_timeout_secs: Option<u64>,

    /// `from:to`: slskd's download dir and the same dir as the importer sees
    /// it, e.g. `/downloads:/slsk-downloads`. Unset passes paths through.
    #[arg(long, env = "CODA_IMPORTER_PATH_MAP")]
    importer_path_map: Option<String>,

    /// Disable session authentication. Use only on a trusted network.
    /// `CODA_NO_AUTH=1` in `.env` turns it on for dev without editing scripts.
    #[arg(long, env = "CODA_NO_AUTH", value_parser = clap::builder::BoolishValueParser::new())]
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
    /// Seconds without byte progress before a grab counts as stalled.
    /// Default 1800 (plan §Stage 5).  Lowered only to exercise the stall
    /// path in acceptance runs (M4, issue #22) without a 30-minute wait.
    #[arg(long, env = "CODA_STALL_AFTER_SECS")]
    stall_after_secs: Option<u64>,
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
    /// The runner's own queue, so an enqueue wakes it at once.
    jobs: JobQueue,
    /// None when CODA_SLSKD_API_KEY is unset. The search itself runs in the
    /// job runner; handlers only need to know whether it can.
    slskd: Option<coda_slskd::SlskdClient>,
    /// None when slskd is not configured: grabbing answers 503.
    grabber: Option<grab::Grabber<MbHydrator>>,
    /// slskd's downloads directory as coda sees it; slskd may know it by
    /// another path. None when CODA_DOWNLOAD_DIR is unset: the Imports page
    /// answers 503. Folders are read here directly because slskd's recursive
    /// listing leaves out the files of subfolders, and listing 1,168 folders
    /// one call at a time takes about a minute.
    download_dir: Option<std::path::PathBuf>,
    /// The live importer; the settings page swaps it.
    importer: importer_settings::ImporterSlot,
    /// `CODA_IMPORTER*` as coda started: the fallback for every field the
    /// settings page has not saved.
    importer_env: importer_settings::EnvImporter,
    throttle: routes::auth::LoginThrottle,
}

type Shared = Arc<AppState>;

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
        let spec = routes::openapi();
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
        routes::auth::ensure_password(&store, args.password.as_deref()).await?;
    }

    let mb = MbReplica::connect_lazy(&mb_url).context("parsing CODA_MB_URL")?;
    let beets = BeetsLibrary::open(&beets_db)
        .await
        .context("opening the beets library")?;
    // Informational only: coda never changes the mode itself (ADR 0005).
    match beets.journal_mode().await {
        Ok(mode) if mode == "wal" => tracing::info!("beets library.db journal_mode=wal"),
        Ok(mode) => tracing::info!(
            journal_mode = %mode,
            "beets library.db is not in WAL mode, so betanin imports can block ownership \
             checks; to opt in, run scripts/beets-wal.sh enable while no import is running"
        ),
        Err(e) => tracing::warn!(error = %e, "could not read beets library.db journal_mode"),
    }

    let jobs = JobQueue::new(store.clone());
    let event_tx = jobs.event_sender();
    let backup_config = args.backup_dir.map(|dir| coda_core::backup::BackupConfig {
        dir,
        retention_days: args.backup_retention_days,
        healthcheck_url: args.healthcheck_url,
    });

    jobs::seed(&jobs, backup_config.as_ref()).await?;

    // The key leaves its wrapper here and only into the client's header.
    let slskd = args
        .slskd_api_key
        .map(|key| coda_slskd::SlskdClient::new(&args.slskd_url, key.secret.expose_secret()));
    if slskd.is_none() {
        tracing::warn!("CODA_SLSKD_API_KEY not set; searching is disabled");
    }
    if args.download_dir.is_none() {
        tracing::warn!(
            "CODA_DOWNLOAD_DIR not set; the Imports page is disabled, and downloads start \
             without a free-space check"
        );
    }
    let hydrator = MbHydrator::new(mb.clone(), beets.clone());
    let importer_env = importer_settings::EnvImporter {
        cfg: importer::ImporterConfig {
            kind: args.importer.clone(),
            url: args.importer_url.clone(),
            api_key: args.importer_api_key.map(|k| k.secret),
            command: args.importer_command.clone(),
            operation: args.importer_operation.clone(),
            timeout: args
                .importer_timeout_secs
                .map(std::time::Duration::from_secs),
        },
        path_map: args.importer_path_map.clone(),
    };
    let importer = importer_settings::ImporterSlot::new(
        importer_settings::startup(&store, &importer_env).await?,
    );
    if importer.get().importer.is_none() {
        tracing::warn!("no importer configured; finished downloads wait as 'downloaded'");
    }
    let grabber = slskd.clone().map(|slskd| grab::Grabber {
        store: store.clone(),
        gate: coda_slskd::WriteGate::new(store.pool().clone(), slskd.clone()),
        slskd,
        catalog: hydrator.clone(),
        jobs: Some(jobs.clone()),
        events: event_tx.clone(),
        in_flight: grab::InFlight::default(),
        download_dir: args.download_dir.clone(),
        starting: Arc::default(),
    });
    let handler = jobs::CodaJobHandler {
        queue: jobs.clone(),
        mb,
        ownership: hydrator.ownership().clone(),
        backup_config,
        searcher: slskd.clone().map(|slskd| search::Searcher {
            store: store.clone(),
            // One governor for every search: its bucket is in memory.
            governor: coda_core::governor::SearchGovernor::new(store.clone()),
            slskd,
            catalog: hydrator.clone(),
            events: event_tx.clone(),
            grabber: grabber.clone(),
        }),
    };
    let runner = JobRunner::new(
        jobs.clone(),
        handler,
        JobRunnerConfig {
            healthcheck_url: args.hc_ping_url,
            ..JobRunnerConfig::default()
        },
    );
    let (shutdown_tx, shutdown_rx) = tokio::sync::watch::channel(false);
    let monitor_task = grabber.clone().map(|grabber| {
        let monitor = monitor::Monitor {
            grabber,
            importer: importer.clone(),
            stall_after: args
                .stall_after_secs
                .map_or(monitor::STALL_AFTER, std::time::Duration::from_secs),
        };
        tokio::spawn(monitor.run(shutdown_rx.clone()))
    });
    let runner_task = tokio::spawn(runner.run(shutdown_rx));

    let state: Shared = Arc::new(AppState {
        store,
        hydrator,
        event_tx,
        jobs,
        slskd,
        grabber,
        download_dir: args.download_dir,
        importer,
        importer_env,
        throttle: Arc::new(Mutex::new(HashMap::new())),
    });

    let app = routes::build_app(state, !args.no_auth);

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
    if let Some(task) = monitor_task {
        task.await.context("joining acquisition monitor")?;
    }
    server_result?;
    Ok(())
}

#[cfg(test)]
pub(crate) async fn test_state() -> Shared {
    let dir = std::env::temp_dir().join(format!("coda-auth-test-{}", uuid::Uuid::new_v4()));
    std::fs::create_dir_all(&dir).unwrap();
    let store = coda_core::Store::open(dir.join("coda.db"))
        .await
        .expect("open test store");
    let jobs = JobQueue::new(store.clone());
    let event_tx = jobs.event_sender();
    Arc::new(AppState {
        store,
        hydrator: MbHydrator::new(
            coda_mb::MbReplica::for_testing(),
            coda_beets::BeetsLibrary::for_testing().await,
        ),
        event_tx,
        jobs,
        slskd: None,
        grabber: None,
        download_dir: None,
        importer: Default::default(),
        importer_env: Default::default(),
        throttle: Arc::new(Mutex::new(HashMap::new())),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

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
