use super::Store;
use crate::Error;
use crate::disk_space;

/// The `setting` table key for the global acquisition kill switch.
///
/// When the stored value is `"true"`, `WriteGate::try_acquire` in `coda-slskd`
/// refuses to issue any write call to slskd. Search sweeps also check this key
/// via `WriteGate::is_paused` before submitting jobs.
pub const ACQUISITION_PAUSED_KEY: &str = "acquisition.paused";

impl Store {
    /// Minimum free bytes to keep on the download volume.
    ///
    /// Reads `grab.disk_floor_bytes` from the setting table; falls back to
    /// [`disk_space::DISK_FLOOR_DEFAULT`] (50 GiB) when the key is absent or
    /// the stored value is not a valid u64.
    pub async fn disk_floor_bytes(&self) -> Result<u64, Error> {
        let v: Option<String> = sqlx::query_scalar("SELECT value FROM setting WHERE key = ?1")
            .bind(disk_space::DISK_FLOOR_KEY)
            .fetch_optional(&self.pool)
            .await?;
        Ok(v.and_then(|s| s.parse().ok())
            .unwrap_or(disk_space::DISK_FLOOR_DEFAULT))
    }

    /// Whether auto-grab is currently paused, and why.
    ///
    /// Returns `None` when auto-grab is running normally, `Some(reason)` when
    /// it has been paused (typically by the disk-space guard).
    pub async fn auto_paused_reason(&self) -> Result<Option<String>, Error> {
        let v: Option<String> = sqlx::query_scalar("SELECT value FROM setting WHERE key = ?1")
            .bind(disk_space::AUTO_PAUSED_KEY)
            .fetch_optional(&self.pool)
            .await?;
        Ok(v)
    }

    /// Pause auto-grab, recording `reason` so the UI can show why.
    ///
    /// Idempotent: calling it twice with different reasons updates the reason.
    pub async fn set_auto_paused(&self, reason: &str) -> Result<(), Error> {
        sqlx::query(
            "INSERT INTO setting (key, value) VALUES (?1, ?2)
             ON CONFLICT (key) DO UPDATE SET value = ?2",
        )
        .bind(disk_space::AUTO_PAUSED_KEY)
        .bind(reason)
        .execute(&self.pool)
        .await?;
        Ok(())
    }

    /// Resume auto-grab by removing the pause flag.
    pub async fn clear_auto_paused(&self) -> Result<(), Error> {
        sqlx::query("DELETE FROM setting WHERE key = ?1")
            .bind(disk_space::AUTO_PAUSED_KEY)
            .execute(&self.pool)
            .await?;
        Ok(())
    }

    /// Read a value from the `setting` table. Returns `None` when absent.
    pub async fn get_setting(&self, key: &str) -> Result<Option<String>, Error> {
        let val: Option<String> = sqlx::query_scalar("SELECT value FROM setting WHERE key = ?1")
            .bind(key)
            .fetch_optional(&self.pool)
            .await?;
        Ok(val)
    }

    /// Write a value to the `setting` table, inserting or overwriting.
    pub async fn set_setting(&self, key: &str, value: &str) -> Result<(), Error> {
        sqlx::query(
            "INSERT INTO setting (key, value) VALUES (?1, ?2)
             ON CONFLICT (key) DO UPDATE SET value = ?2",
        )
        .bind(key)
        .bind(value)
        .execute(&self.pool)
        .await?;
        Ok(())
    }

    /// Write several settings in one transaction: `Some` sets, `None`
    /// deletes.  Settings that only make sense together (the importer's)
    /// must never be half-written.
    pub async fn put_settings(&self, values: &[(&str, Option<&str>)]) -> Result<(), Error> {
        let mut tx = self.pool.begin().await?;
        for (key, value) in values {
            match value {
                Some(v) => {
                    sqlx::query(
                        "INSERT INTO setting (key, value) VALUES (?1, ?2)
                         ON CONFLICT (key) DO UPDATE SET value = ?2",
                    )
                    .bind(key)
                    .bind(v)
                    .execute(&mut *tx)
                    .await?;
                }
                None => {
                    sqlx::query("DELETE FROM setting WHERE key = ?1")
                        .bind(key)
                        .execute(&mut *tx)
                        .await?;
                }
            }
        }
        tx.commit().await?;
        Ok(())
    }

    /// Remove a value from the `setting` table; absent is not an error.
    pub async fn delete_setting(&self, key: &str) -> Result<(), Error> {
        sqlx::query("DELETE FROM setting WHERE key = ?1")
            .bind(key)
            .execute(&self.pool)
            .await?;
        Ok(())
    }

    /// Return `true` when `acquisition.paused` is set to `"true"`.
    pub async fn is_acquisition_paused(&self) -> Result<bool, Error> {
        Ok(self.get_setting(ACQUISITION_PAUSED_KEY).await?.as_deref() == Some("true"))
    }

    /// Set or clear the global acquisition kill switch.
    ///
    /// When `paused` is `true` the next `WriteGate::try_acquire` call will
    /// refuse with a recorded reason. Search sweeps check `WriteGate::is_paused`
    /// which reads the same row.
    pub async fn set_acquisition_paused(&self, paused: bool) -> Result<(), Error> {
        self.set_setting(
            ACQUISITION_PAUSED_KEY,
            if paused { "true" } else { "false" },
        )
        .await
    }
}

/// Score at or above which a candidate is grabbed without a person.
pub const AUTO_GRAB_FLOOR_KEY: &str = "acquisition.auto_grab_floor";
/// Scores are in 0..=1, so 2.0 is unreachable: M4 starts with manual grabs
/// only (plan §M4), and auto-grab is the user's decision to turn on by
/// lowering this row.
pub const AUTO_GRAB_FLOOR_DEFAULT: f64 = 2.0;

/// Most downloads in flight at once before auto-grab waits (manual grabs
/// ignore it).
pub const MAX_ACTIVE_GRABS_KEY: &str = "acquisition.max_active_grabs";
/// Stored in place of a number when a limit is switched off.
pub const NO_LIMIT: &str = "none";
pub const MAX_ACTIVE_GRABS_DEFAULT: i64 = 2;
/// Most auto-grabs started in any rolling 24 hours.
pub const MAX_AUTO_GRABS_PER_DAY_KEY: &str = "acquisition.max_auto_grabs_per_day";
pub const MAX_AUTO_GRABS_PER_DAY_DEFAULT: i64 = 6;

impl Store {
    /// `(max in flight, max auto-grabs per 24h)`; `None` is no limit.  An
    /// unset, unparsable or negative value falls back to the default, which
    /// is the cautious one; no limit has to be asked for with
    /// [`NO_LIMIT`].
    pub async fn auto_grab_limits(&self) -> Result<(Option<i64>, Option<i64>), Error> {
        let read = |key: &'static str, default: i64| async move {
            Ok::<_, Error>(match self.get_setting(key).await?.as_deref() {
                Some(NO_LIMIT) => None,
                Some(v) => Some(v.parse::<i64>().ok().filter(|v| *v >= 0).unwrap_or(default)),
                None => Some(default),
            })
        };
        Ok((
            read(MAX_ACTIVE_GRABS_KEY, MAX_ACTIVE_GRABS_DEFAULT).await?,
            read(MAX_AUTO_GRABS_PER_DAY_KEY, MAX_AUTO_GRABS_PER_DAY_DEFAULT).await?,
        ))
    }

    /// The auto-grab floor, read on every decision.  An unparsable value is
    /// treated as the default, which can only make coda more cautious.
    pub async fn auto_grab_floor(&self) -> Result<f64, Error> {
        Ok(self
            .get_setting(AUTO_GRAB_FLOOR_KEY)
            .await?
            .and_then(|v| v.parse::<f64>().ok())
            .filter(|v| v.is_finite())
            .unwrap_or(AUTO_GRAB_FLOOR_DEFAULT))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::store::test_store;

    #[tokio::test]
    async fn auto_grab_limits_default_and_ignore_garbage() {
        let s = test_store().await;
        assert_eq!(s.auto_grab_limits().await.unwrap(), (Some(2), Some(6)));
        s.set_setting(MAX_ACTIVE_GRABS_KEY, "5").await.unwrap();
        s.set_setting(MAX_AUTO_GRABS_PER_DAY_KEY, "-1")
            .await
            .unwrap();
        assert_eq!(s.auto_grab_limits().await.unwrap(), (Some(5), Some(6)));
        s.set_setting(MAX_AUTO_GRABS_PER_DAY_KEY, NO_LIMIT)
            .await
            .unwrap();
        assert_eq!(s.auto_grab_limits().await.unwrap(), (Some(5), None));
    }

    #[tokio::test]
    async fn auto_grab_floor_defaults_to_unreachable() {
        let s = test_store().await;
        assert_eq!(s.auto_grab_floor().await.unwrap(), 2.0);
        s.set_setting(AUTO_GRAB_FLOOR_KEY, "nonsense")
            .await
            .unwrap();
        assert_eq!(s.auto_grab_floor().await.unwrap(), 2.0);
        s.set_setting(AUTO_GRAB_FLOOR_KEY, "0.85").await.unwrap();
        assert_eq!(s.auto_grab_floor().await.unwrap(), 0.85);
    }

    #[tokio::test]
    async fn delete_setting_removes_only_that_key() {
        let s = test_store().await;
        s.set_setting("a", "1").await.unwrap();
        s.set_setting("b", "2").await.unwrap();
        s.delete_setting("a").await.unwrap();
        s.delete_setting("never-set").await.unwrap();
        assert_eq!(s.get_setting("a").await.unwrap(), None);
        assert_eq!(s.get_setting("b").await.unwrap().as_deref(), Some("2"));
    }

    #[tokio::test]
    async fn put_settings_sets_and_deletes_together() {
        let s = test_store().await;
        s.set_setting("a", "1").await.unwrap();
        s.put_settings(&[("a", None), ("b", Some("2"))])
            .await
            .unwrap();
        assert_eq!(s.get_setting("a").await.unwrap(), None);
        assert_eq!(s.get_setting("b").await.unwrap().as_deref(), Some("2"));
    }

    // ----------------------------------------------------- disk-space guard

    #[tokio::test]
    async fn disk_floor_defaults_to_50_gib_when_key_absent() {
        let s = test_store().await;
        assert_eq!(
            s.disk_floor_bytes().await.unwrap(),
            disk_space::DISK_FLOOR_DEFAULT,
            "absent key must return the 50 GiB default"
        );
    }

    #[tokio::test]
    async fn disk_floor_reads_value_from_setting() {
        let s = test_store().await;
        sqlx::query("INSERT INTO setting (key, value) VALUES (?1, ?2)")
            .bind(disk_space::DISK_FLOOR_KEY)
            .bind("123456789")
            .execute(s.pool())
            .await
            .unwrap();
        assert_eq!(
            s.disk_floor_bytes().await.unwrap(),
            123_456_789,
            "should read the stored value, not the default"
        );
    }

    #[tokio::test]
    async fn disk_floor_falls_back_to_default_when_stored_value_is_invalid() {
        let s = test_store().await;
        sqlx::query("INSERT INTO setting (key, value) VALUES (?1, ?2)")
            .bind(disk_space::DISK_FLOOR_KEY)
            .bind("not-a-number")
            .execute(s.pool())
            .await
            .unwrap();
        assert_eq!(
            s.disk_floor_bytes().await.unwrap(),
            disk_space::DISK_FLOOR_DEFAULT,
            "parse failure must fall back to default, not crash"
        );
    }

    #[tokio::test]
    async fn auto_paused_starts_clear() {
        let s = test_store().await;
        assert!(
            s.auto_paused_reason().await.unwrap().is_none(),
            "fresh store must not be paused"
        );
    }

    #[tokio::test]
    async fn auto_paused_round_trips_reason() {
        let s = test_store().await;
        s.set_auto_paused("disk full: 10 B free, need 50 GiB")
            .await
            .unwrap();
        assert_eq!(
            s.auto_paused_reason().await.unwrap().as_deref(),
            Some("disk full: 10 B free, need 50 GiB"),
            "reason must survive the round-trip"
        );
    }

    #[tokio::test]
    async fn set_auto_paused_updates_reason_on_repeat_call() {
        let s = test_store().await;
        s.set_auto_paused("first reason").await.unwrap();
        s.set_auto_paused("updated reason").await.unwrap();
        assert_eq!(
            s.auto_paused_reason().await.unwrap().as_deref(),
            Some("updated reason"),
            "second call must overwrite, not duplicate"
        );
    }

    #[tokio::test]
    async fn clear_auto_paused_removes_the_flag() {
        let s = test_store().await;
        s.set_auto_paused("some reason").await.unwrap();
        s.clear_auto_paused().await.unwrap();
        assert!(
            s.auto_paused_reason().await.unwrap().is_none(),
            "clear must remove the pause flag"
        );
    }

    #[tokio::test]
    async fn setting_round_trips() {
        let s = test_store().await;
        assert_eq!(s.get_setting("some.key").await.unwrap(), None);
        s.set_setting("some.key", "hello").await.unwrap();
        assert_eq!(
            s.get_setting("some.key").await.unwrap(),
            Some("hello".into())
        );
        // Overwrite.
        s.set_setting("some.key", "world").await.unwrap();
        assert_eq!(
            s.get_setting("some.key").await.unwrap(),
            Some("world".into())
        );
    }

    #[tokio::test]
    async fn acquisition_paused_defaults_to_false() {
        let s = test_store().await;
        assert!(!s.is_acquisition_paused().await.unwrap());
    }

    #[tokio::test]
    async fn acquisition_paused_toggle() {
        let s = test_store().await;
        s.set_acquisition_paused(true).await.unwrap();
        assert!(s.is_acquisition_paused().await.unwrap());
        s.set_acquisition_paused(false).await.unwrap();
        assert!(!s.is_acquisition_paused().await.unwrap());
    }
}
