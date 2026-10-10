//! Nightly snapshot and restore verification for `coda.db`.
//!
//! `coda.db` is the only irreplaceable state in the system. The MusicBrainz
//! replica can be rebuilt from `mbdump.tar.bz2` and beets owns the library;
//! this module protects watches, wanted items, attempts and history.
//!
//! Snapshots are taken with `VACUUM INTO`, which produces a clean, compact
//! copy without disturbing the running database. After a successful snapshot
//! old files are pruned by age and an optional healthcheck URL is pinged.

use std::path::{Path, PathBuf};

use anyhow::{Context, Result};
use sqlx::{Row, SqlitePool};
use tracing::{info, warn};

/// Backup behaviour configured at server startup.
#[derive(Debug, Clone)]
pub struct BackupConfig {
    /// Directory to write `coda-YYYYMMDD_HHMMSS.db` snapshots into.
    pub dir: PathBuf,
    /// Files older than this many days are deleted after a successful backup.
    pub retention_days: u32,
    /// Optional healthchecks.io (or compatible) URL to GET on success.
    pub healthcheck_url: Option<String>,
}

/// Take a `VACUUM INTO` snapshot, prune old backups, and ping healthchecks.
///
/// Returns the path of the newly created snapshot.
pub async fn run_backup(pool: &SqlitePool, config: &BackupConfig) -> Result<PathBuf> {
    let timestamp = chrono::Utc::now().format("%Y%m%d_%H%M%S_%3f");
    let filename = format!("coda-{timestamp}.db");
    let path = config.dir.join(&filename);

    tokio::fs::create_dir_all(&config.dir)
        .await
        .with_context(|| format!("creating backup dir {}", config.dir.display()))?;

    // VACUUM INTO requires the path as a SQL literal; sqlite does not support
    // parameterising it. The path is constructed locally from a safe timestamp,
    // but we still escape single quotes to avoid accidental syntax errors.
    let escaped = path.to_string_lossy().replace('\'', "''");
    let query = format!("VACUUM INTO '{escaped}'");
    // Audited for injection: the path is constructed locally from a safe
    // timestamp and the parent directory is already validated; single quotes
    // are escaped above.
    sqlx::query(sqlx::AssertSqlSafe(query))
        .execute(pool)
        .await
        .with_context(|| format!("VACUUM INTO {}", path.display()))?;

    let meta = tokio::fs::metadata(&path)
        .await
        .with_context(|| format!("reading backup metadata {}", path.display()))?;
    info!(path = %path.display(), bytes = meta.len(), "backup completed");

    if let Err(e) = cleanup_old_backups(&config.dir, config.retention_days).await {
        warn!(error = %e, "backup retention cleanup failed");
    }

    if let Some(url) = &config.healthcheck_url
        && let Err(e) = ping_healthcheck(url).await
    {
        warn!(error = %e, url, "healthcheck ping failed");
    }

    Ok(path)
}

/// Return the most recently modified `coda-*.db` file in `dir`.
pub async fn find_latest_backup(dir: &Path) -> Result<PathBuf> {
    let mut entries = tokio::fs::read_dir(dir)
        .await
        .with_context(|| format!("reading backup dir {}", dir.display()))?;

    let mut latest: Option<(PathBuf, std::time::SystemTime)> = None;
    while let Some(entry) = entries.next_entry().await? {
        let name = entry.file_name();
        let name = name.to_string_lossy();
        if name.starts_with("coda-") && name.ends_with(".db") {
            let meta = entry.metadata().await?;
            let modified = meta.modified()?;
            match latest {
                Some((_, t)) if modified > t => latest = Some((entry.path(), modified)),
                None => latest = Some((entry.path(), modified)),
                _ => {}
            }
        }
    }

    latest
        .map(|(p, _)| p)
        .with_context(|| format!("no backup found in {}", dir.display()))
}

/// Open `backup_path` read-only and assert that wanted counts match the live DB.
pub async fn verify_restore(live_pool: &SqlitePool, backup_path: &Path) -> Result<()> {
    use sqlx::sqlite::{SqliteConnectOptions, SqlitePoolOptions};

    let opts = SqliteConnectOptions::new()
        .filename(backup_path)
        .read_only(true);
    let backup_pool = SqlitePoolOptions::new()
        .max_connections(1)
        .connect_with(opts)
        .await
        .with_context(|| format!("opening backup {}", backup_path.display()))?;

    let live_counts = count_wanted_by_state(live_pool).await?;
    let backup_counts = count_wanted_by_state(&backup_pool).await?;

    anyhow::ensure!(
        live_counts == backup_counts,
        "wanted counts mismatch: live={live_counts:?} backup={backup_counts:?}"
    );

    info!("restore verified: wanted counts match");
    Ok(())
}

async fn count_wanted_by_state(pool: &SqlitePool) -> Result<Vec<(String, i64)>> {
    let rows = sqlx::query("SELECT state, count(*) AS n FROM wanted GROUP BY state ORDER BY state")
        .fetch_all(pool)
        .await?;
    Ok(rows
        .into_iter()
        .map(|r| (r.get("state"), r.get("n")))
        .collect())
}

async fn cleanup_old_backups(dir: &Path, retention_days: u32) -> Result<()> {
    let cutoff = chrono::Utc::now() - chrono::Duration::try_days(retention_days as i64).unwrap();
    let mut entries = tokio::fs::read_dir(dir).await?;

    while let Some(entry) = entries.next_entry().await? {
        let name = entry.file_name();
        let name = name.to_string_lossy();
        if name.starts_with("coda-") && name.ends_with(".db") {
            let meta = entry.metadata().await?;
            if let Ok(modified) = meta.modified() {
                let modified = modified
                    .duration_since(std::time::UNIX_EPOCH)
                    .unwrap_or_default();
                let modified_dt = chrono::DateTime::UNIX_EPOCH
                    + chrono::Duration::try_seconds(modified.as_secs() as i64).unwrap();
                if modified_dt < cutoff {
                    tokio::fs::remove_file(entry.path()).await?;
                    info!(path = %entry.path().display(), "removed old backup");
                }
            }
        }
    }
    Ok(())
}

async fn ping_healthcheck(url: &str) -> Result<()> {
    let client = reqwest::Client::builder()
        .timeout(std::time::Duration::from_secs(30))
        .build()?;
    let response = client.get(url).send().await?;
    if !response.status().is_success() {
        anyhow::bail!("healthcheck returned {}", response.status());
    }
    Ok(())
}
