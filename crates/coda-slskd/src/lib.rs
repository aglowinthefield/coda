//! slskd HTTP client, split into read-only and gated-write surfaces.
//!
//! The two surfaces map to two milestones:
//!
//! - **M3 (dry-run only):** code uses `SlskdClient` for read-only operations
//!   (searches, directory enumeration, transfer status, event log). No writes
//!   possible: the `SlskdWriter` constructor is not public and the type is
//!   never imported by M3 modules.
//!
//! - **M4 (enqueue + monitor):** code calls `WriteGate::try_acquire` to obtain
//!   a `SlskdWriter`. The gate reads the `acquisition.paused` kill switch from
//!   the `setting` table on every call — not once at startup — so toggling the
//!   switch in the UI takes effect on the next acquisition attempt without a
//!   restart.
//!
//! The compile-time boundary: `SlskdWriter::new` is `pub(crate)`. A module
//! that only imports `SlskdClient` cannot construct a writer by mistake; a
//! future `use coda_slskd::SlskdWriter` that skips the gate will fail to
//! compile.

use sqlx::SqlitePool;

/// The `setting` table key for the global acquisition kill switch.
pub const ACQUISITION_PAUSED_KEY: &str = "acquisition.paused";

// ------------------------------------------------------------------- errors

#[derive(Debug, thiserror::Error)]
pub enum WriteGateError {
    /// Acquisition is currently paused. The `reason` field is safe to surface
    /// in the API and UI so the operator knows why the attempt was refused.
    #[error("acquisition paused: {reason}")]
    Paused { reason: String },

    #[error(transparent)]
    Db(#[from] sqlx::Error),
}

// ----------------------------------------------------------- read-only client

/// Read-only view of slskd. M3 code uses this exclusively.
///
/// Safe to clone and share: no writes are reachable through this type.
#[derive(Clone, Debug)]
pub struct SlskdClient {
    base_url: String,
    // M3 adds HTTP methods that use this; it is intentionally unused until then.
    #[allow(dead_code)]
    http: reqwest::Client,
}

impl SlskdClient {
    /// Create a client pointed at `base_url` (e.g. `http://localhost:5030`).
    pub fn new(base_url: impl Into<String>) -> Self {
        Self {
            base_url: base_url.into(),
            http: reqwest::Client::new(),
        }
    }

    pub fn base_url(&self) -> &str {
        &self.base_url
    }

    // M3 adds: search_start, search_status, search_responses, browse_directory,
    // transfer_list, event_log — all GET / read-only.
}

// --------------------------------------------------------------- write client

/// Gated write access to slskd. Only constructable via `WriteGate::try_acquire`.
///
/// The constructor is `pub(crate)`, not `pub`, so this type cannot be built
/// outside this crate. M3 code importing only `SlskdClient` therefore cannot
/// reach a write path even by accident, and the compiler enforces it.
#[derive(Debug)]
pub struct SlskdWriter {
    inner: SlskdClient,
}

impl SlskdWriter {
    /// Not public — `WriteGate::try_acquire` is the only entrance.
    pub(crate) fn new(client: SlskdClient) -> Self {
        Self { inner: client }
    }

    pub fn client(&self) -> &SlskdClient {
        &self.inner
    }

    // M4 adds: batch_enqueue, cancel_transfer, delete_transfer.
}

// ----------------------------------------------------------------------- gate

/// Checks the `acquisition.paused` kill switch before issuing any write call.
///
/// The check reads from the `setting` table on every `try_acquire` invocation.
/// This means:
///
/// - Pausing takes effect on the *next* acquisition attempt, not the next
///   restart.
/// - Re-enabling works the same way: no restart required.
/// - Search sweeps should call `is_paused` before submitting a search job so
///   the kill switch halts discovery as well as enqueueing.
#[derive(Clone)]
pub struct WriteGate {
    pool: SqlitePool,
    client: SlskdClient,
}

impl WriteGate {
    pub fn new(pool: SqlitePool, client: SlskdClient) -> Self {
        Self { pool, client }
    }

    /// Return `true` when acquisition is currently paused.
    ///
    /// Search sweep jobs call this to respect the same kill switch as the
    /// enqueue path.
    pub async fn is_paused(&self) -> Result<bool, sqlx::Error> {
        let val: Option<String> = sqlx::query_scalar("SELECT value FROM setting WHERE key = ?1")
            .bind(ACQUISITION_PAUSED_KEY)
            .fetch_optional(&self.pool)
            .await?;
        Ok(val.as_deref() == Some("true"))
    }

    /// Attempt to acquire write access to slskd.
    ///
    /// Returns `Err(WriteGateError::Paused)` when the kill switch is on. The
    /// error carries a human-readable `reason` that the API can surface to the
    /// operator.
    ///
    /// Only M4 code calls this. M3 modules never import `SlskdWriter`, so they
    /// cannot reach this path even if they somehow obtained a `WriteGate`.
    pub async fn try_acquire(&self) -> Result<SlskdWriter, WriteGateError> {
        let val: Option<String> = sqlx::query_scalar("SELECT value FROM setting WHERE key = ?1")
            .bind(ACQUISITION_PAUSED_KEY)
            .fetch_optional(&self.pool)
            .await?;

        if val.as_deref() == Some("true") {
            return Err(WriteGateError::Paused {
                reason: "acquisition is paused; resume via the API or UI before enqueueing".into(),
            });
        }

        Ok(SlskdWriter::new(self.client.clone()))
    }
}

// ----------------------------------------------------------------------- tests

#[cfg(test)]
mod tests {
    use super::*;
    use sqlx::SqlitePool;

    /// Open a temporary SQLite DB that has the `setting` table (via coda-core
    /// migrations), return its pool. The `SlskdWriter` gate checks that table.
    async fn test_pool() -> SqlitePool {
        let dir = std::env::temp_dir().join(format!("coda-slskd-test-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();
        let store = coda_core::Store::open(dir.join("coda.db"))
            .await
            .expect("open store");
        store.pool().clone()
    }

    fn gate(pool: SqlitePool) -> WriteGate {
        WriteGate::new(pool, SlskdClient::new("http://localhost:5030"))
    }

    // ---------------------------------------------------------------- gate tests

    /// Baseline: when the kill switch is absent the gate allows writes.
    #[tokio::test]
    async fn gate_allows_write_when_not_paused() {
        let pool = test_pool().await;
        let gate = gate(pool);
        assert!(
            gate.try_acquire().await.is_ok(),
            "gate must open when acquisition.paused is absent"
        );
    }

    /// Flipping the switch mid-run refuses the next write with a recorded reason.
    ///
    /// This is the acceptance test from the card: the gate re-reads the setting
    /// on every call, so a pause that was set *after* the gate was constructed
    /// takes effect immediately.
    #[tokio::test]
    async fn gate_refuses_write_after_switch_flipped_records_reason() {
        let pool = test_pool().await;
        let gate = gate(pool.clone());

        // Gate is open before the switch is flipped.
        assert!(gate.try_acquire().await.is_ok());

        // Flip the kill switch — simulates an operator hitting "Pause all
        // acquisition" in the UI while a sweep is in progress.
        sqlx::query(
            "INSERT INTO setting (key, value) VALUES (?1, ?2)
             ON CONFLICT (key) DO UPDATE SET value = ?2",
        )
        .bind(ACQUISITION_PAUSED_KEY)
        .bind("true")
        .execute(&pool)
        .await
        .unwrap();

        // The very next try_acquire must fail.
        let err = gate
            .try_acquire()
            .await
            .expect_err("gate must refuse after kill switch is set");

        assert!(
            matches!(err, WriteGateError::Paused { .. }),
            "expected Paused error, got: {err:?}"
        );

        // The reason must be non-empty so the API can surface it.
        let WriteGateError::Paused { reason } = err else {
            unreachable!()
        };
        assert!(
            !reason.is_empty(),
            "Paused error must carry a non-empty reason"
        );
    }

    /// Unpausing after a pause re-opens the gate.
    #[tokio::test]
    async fn gate_reopens_after_resume() {
        let pool = test_pool().await;
        let gate = gate(pool.clone());

        // Pause.
        sqlx::query(
            "INSERT INTO setting (key, value) VALUES (?1, 'true')
             ON CONFLICT (key) DO UPDATE SET value = 'true'",
        )
        .bind(ACQUISITION_PAUSED_KEY)
        .execute(&pool)
        .await
        .unwrap();

        assert!(gate.try_acquire().await.is_err());

        // Resume.
        sqlx::query(
            "INSERT INTO setting (key, value) VALUES (?1, 'false')
             ON CONFLICT (key) DO UPDATE SET value = 'false'",
        )
        .bind(ACQUISITION_PAUSED_KEY)
        .execute(&pool)
        .await
        .unwrap();

        assert!(
            gate.try_acquire().await.is_ok(),
            "gate must reopen after kill switch is cleared"
        );
    }

    /// `is_paused` is the sweep-job check; it must agree with `try_acquire`.
    #[tokio::test]
    async fn is_paused_agrees_with_try_acquire() {
        let pool = test_pool().await;
        let gate = gate(pool.clone());

        assert!(!gate.is_paused().await.unwrap());

        sqlx::query(
            "INSERT INTO setting (key, value) VALUES (?1, 'true')
             ON CONFLICT (key) DO UPDATE SET value = 'true'",
        )
        .bind(ACQUISITION_PAUSED_KEY)
        .execute(&pool)
        .await
        .unwrap();

        assert!(gate.is_paused().await.unwrap());
    }
}
