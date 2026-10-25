//! Search governor: a token bucket that keeps coda under the Soulseek
//! server's ban threshold.
//!
//! It exists for ban avoidance, not slskd concurrency: every slskd search goes
//! through [`SearchGovernor::acquire`] first. The rate and burst are read from
//! the `setting` table on every acquire so a change takes effect without a
//! restart, and the existing acquisition kill switch stops searching too.
//!
//! Time is `tokio::time::Instant`, not [`crate::clock::Clock`]: waiting needs
//! a sleep, and `Clock` only tells wall time. The bucket arithmetic is a pure
//! function of the instant passed in, so tests drive it without sleeping.
//! `tokio::time::pause` is no substitute: under paused time sqlx's pool
//! timeouts fire before SQLite answers, so `acquire` cannot run in it.

use std::sync::{Arc, Mutex};
use std::time::Duration;

use tokio::time::Instant;

use crate::{Error, Store};

/// Seconds per search token, sustained. Default 20.
pub const SEARCH_RATE_SECONDS_KEY: &str = "search.rate_seconds";
/// Bucket capacity. Default 3.
pub const SEARCH_BURST_KEY: &str = "search.burst";

const DEFAULT_RATE: Duration = Duration::from_secs(20);
const DEFAULT_BURST: u32 = 3;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SearchPriority {
    /// A user is waiting on the result.
    Interactive,
    /// Sweeps over the wanted list.
    Background,
}

#[derive(Debug, thiserror::Error)]
pub enum GovernorError {
    /// The acquisition kill switch is on. Returned immediately, never waited on.
    #[error("acquisition is paused")]
    Paused,
    #[error(transparent)]
    Store(#[from] Error),
}

/// Proof that a search token was taken. Records nothing: searches/hour is
/// derived from `attempt.slskd_search_ids`.
#[derive(Debug)]
#[non_exhaustive]
pub struct SearchPermit;

/// Rate and burst as currently configured in the `setting` table.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct GovernorConfig {
    /// Time to refill one token.
    pub rate: Duration,
    pub burst: u32,
}

impl Default for GovernorConfig {
    fn default() -> Self {
        Self {
            rate: DEFAULT_RATE,
            burst: DEFAULT_BURST,
        }
    }
}

impl GovernorConfig {
    /// Read the config; absent or invalid values fall back to the defaults.
    pub async fn load(store: &Store) -> Result<Self, Error> {
        let rate = store
            .get_setting(SEARCH_RATE_SECONDS_KEY)
            .await?
            .and_then(|s| s.parse::<f64>().ok())
            .filter(|s| s.is_finite() && *s > 0.0)
            .map_or(DEFAULT_RATE, Duration::from_secs_f64);
        let burst = store
            .get_setting(SEARCH_BURST_KEY)
            .await?
            .and_then(|s| s.parse::<u32>().ok())
            .filter(|b| *b > 0)
            .unwrap_or(DEFAULT_BURST);
        Ok(Self { rate, burst })
    }

    /// Tokens background may never take: a third of the burst, rounded down
    /// (1 of the default 3). With a burst under 3 there is no reserve and
    /// interactive relies on queue priority alone.
    pub fn interactive_reserve(&self) -> u32 {
        self.burst / 3
    }
}

#[derive(Debug)]
struct Bucket {
    tokens: f64,
    last: Instant,
    /// Interactive callers currently waiting; background yields while > 0.
    interactive_waiting: usize,
}

impl Bucket {
    fn full(cfg: &GovernorConfig, now: Instant) -> Self {
        Self {
            tokens: cfg.burst as f64,
            last: now,
            interactive_waiting: 0,
        }
    }

    /// Take a token for `p`, or return how long to wait before asking again.
    ///
    /// Interactive needs one token. Background needs one more than the
    /// interactive reserve and yields to any waiting interactive caller, so an
    /// interactive waiter is always served first.
    fn try_take(
        &mut self,
        cfg: &GovernorConfig,
        p: SearchPriority,
        now: Instant,
    ) -> Result<(), Duration> {
        let elapsed = now.saturating_duration_since(self.last);
        self.tokens =
            (self.tokens + elapsed.as_secs_f64() / cfg.rate.as_secs_f64()).min(cfg.burst as f64);
        self.last = now;
        let need = match p {
            SearchPriority::Interactive => 1.0,
            // The waiting interactive caller wakes on its own timer; recheck
            // once it has had a token's worth of time.
            SearchPriority::Background if self.interactive_waiting > 0 => return Err(cfg.rate),
            SearchPriority::Background => 1.0 + cfg.interactive_reserve() as f64,
        };
        if self.tokens >= need {
            self.tokens -= 1.0;
            Ok(())
        } else {
            Err(cfg.rate.mul_f64(need - self.tokens))
        }
    }
}

/// Shared by every caller that issues slskd searches; clone freely.
#[derive(Clone)]
pub struct SearchGovernor {
    store: Store,
    bucket: Arc<Mutex<Option<Bucket>>>,
}

impl SearchGovernor {
    pub fn new(store: Store) -> Self {
        Self {
            store,
            bucket: Arc::new(Mutex::new(None)),
        }
    }

    /// Wait for a search token.
    ///
    /// The kill switch is checked before every attempt to take a token, so a
    /// waiter that is paused mid-wait returns [`GovernorError::Paused`] when it
    /// next wakes rather than searching.
    pub async fn acquire(&self, p: SearchPriority) -> Result<SearchPermit, GovernorError> {
        let mut waiting = None;
        loop {
            if self.store.is_acquisition_paused().await? {
                return Err(GovernorError::Paused);
            }
            let cfg = GovernorConfig::load(&self.store).await?;
            let wait = {
                let now = Instant::now();
                let mut guard = self.bucket.lock().unwrap();
                let bucket = guard.get_or_insert_with(|| Bucket::full(&cfg, now));
                match bucket.try_take(&cfg, p, now) {
                    Ok(()) => return Ok(SearchPermit),
                    Err(wait) => wait,
                }
            };
            if p == SearchPriority::Interactive && waiting.is_none() {
                waiting = Some(InteractiveWaiting::new(&self.bucket));
            }
            tokio::time::sleep(wait).await;
        }
    }
}

/// Counts an interactive caller as waiting until it is served or dropped, so a
/// cancelled request does not starve background forever.
struct InteractiveWaiting(Arc<Mutex<Option<Bucket>>>);

impl InteractiveWaiting {
    fn new(bucket: &Arc<Mutex<Option<Bucket>>>) -> Self {
        if let Some(b) = bucket.lock().unwrap().as_mut() {
            b.interactive_waiting += 1;
        }
        Self(bucket.clone())
    }
}

impl Drop for InteractiveWaiting {
    fn drop(&mut self) {
        if let Some(b) = self.0.lock().unwrap().as_mut() {
            b.interactive_waiting -= 1;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::store::test_store;
    use SearchPriority::{Background, Interactive};

    const SECS: fn(u64) -> Duration = Duration::from_secs;

    fn defaults() -> (GovernorConfig, Bucket, Instant) {
        let cfg = GovernorConfig::default();
        let t0 = Instant::now();
        (cfg, Bucket::full(&cfg, t0), t0)
    }

    #[test]
    fn burst_of_three_then_fourth_waits_twenty_seconds() {
        let (cfg, mut b, t0) = defaults();
        for _ in 0..3 {
            assert_eq!(b.try_take(&cfg, Interactive, t0), Ok(()));
        }
        assert_eq!(b.try_take(&cfg, Interactive, t0), Err(SECS(20)));
        assert_eq!(
            b.try_take(&cfg, Interactive, t0 + SECS(19)),
            Err(SECS(1)),
            "19 s in, one second of refill is left"
        );
        assert_eq!(b.try_take(&cfg, Interactive, t0 + SECS(20)), Ok(()));
    }

    #[test]
    fn background_cannot_drain_the_reserve() {
        let (cfg, mut b, t0) = defaults();
        assert_eq!(b.try_take(&cfg, Background, t0), Ok(()));
        assert_eq!(b.try_take(&cfg, Background, t0), Ok(()));
        // One token left, and it is the interactive reserve.
        assert_eq!(b.try_take(&cfg, Background, t0), Err(SECS(20)));
        assert_eq!(b.try_take(&cfg, Interactive, t0), Ok(()));
        // Bucket empty: background must wait for two tokens, interactive one.
        assert_eq!(b.try_take(&cfg, Background, t0), Err(SECS(40)));
        assert_eq!(b.try_take(&cfg, Interactive, t0), Err(SECS(20)));
    }

    #[test]
    fn waiting_interactive_is_served_before_background() {
        // Burst 1 has no reserve, so only queue priority separates the classes.
        let cfg = GovernorConfig {
            rate: SECS(20),
            burst: 1,
        };
        let t0 = Instant::now();
        let mut b = Bucket::full(&cfg, t0);
        assert_eq!(b.try_take(&cfg, Background, t0), Ok(()));
        assert_eq!(b.try_take(&cfg, Background, t0), Err(SECS(20)));
        b.interactive_waiting = 1;
        let t1 = t0 + SECS(20);
        assert_eq!(
            b.try_take(&cfg, Background, t1),
            Err(SECS(20)),
            "background waited first but must yield to the interactive waiter"
        );
        assert_eq!(b.try_take(&cfg, Interactive, t1), Ok(()));
    }

    #[test]
    fn refill_is_capped_at_burst() {
        let (cfg, mut b, t0) = defaults();
        let later = t0 + SECS(3600);
        for _ in 0..3 {
            assert_eq!(b.try_take(&cfg, Interactive, later), Ok(()));
        }
        assert_eq!(b.try_take(&cfg, Interactive, later), Err(SECS(20)));
    }

    #[tokio::test]
    async fn config_reads_settings_and_falls_back_on_garbage() {
        let s = test_store().await;
        assert_eq!(
            GovernorConfig::load(&s).await.unwrap(),
            GovernorConfig {
                rate: SECS(20),
                burst: 3
            }
        );
        s.set_setting(SEARCH_RATE_SECONDS_KEY, "45").await.unwrap();
        s.set_setting(SEARCH_BURST_KEY, "6").await.unwrap();
        let cfg = GovernorConfig::load(&s).await.unwrap();
        assert_eq!(
            cfg,
            GovernorConfig {
                rate: SECS(45),
                burst: 6
            }
        );
        assert_eq!(cfg.interactive_reserve(), 2);
        s.set_setting(SEARCH_RATE_SECONDS_KEY, "0").await.unwrap();
        s.set_setting(SEARCH_BURST_KEY, "lots").await.unwrap();
        assert_eq!(
            GovernorConfig::load(&s).await.unwrap(),
            GovernorConfig::default()
        );
    }

    #[tokio::test]
    async fn settings_change_the_rate() {
        let s = test_store().await;
        s.set_setting(SEARCH_RATE_SECONDS_KEY, "5").await.unwrap();
        let cfg = GovernorConfig::load(&s).await.unwrap();
        let t0 = Instant::now();
        let mut b = Bucket::full(&cfg, t0);
        for _ in 0..3 {
            b.try_take(&cfg, Interactive, t0).unwrap();
        }
        assert_eq!(b.try_take(&cfg, Interactive, t0), Err(SECS(5)));
    }

    #[tokio::test]
    async fn acquire_serves_the_burst_without_waiting() {
        let g = SearchGovernor::new(test_store().await);
        let start = std::time::Instant::now();
        // The third token is the interactive reserve.
        g.acquire(Background).await.unwrap();
        g.acquire(Background).await.unwrap();
        g.acquire(Interactive).await.unwrap();
        assert!(start.elapsed() < SECS(1));
    }

    #[tokio::test]
    async fn paused_returns_paused_without_waiting() {
        let s = test_store().await;
        let g = SearchGovernor::new(s.clone());
        s.set_acquisition_paused(true).await.unwrap();
        let start = std::time::Instant::now();
        assert!(matches!(
            g.acquire(Interactive).await,
            Err(GovernorError::Paused)
        ));
        assert!(start.elapsed() < SECS(1));
    }
}
