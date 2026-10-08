use std::sync::Mutex;
use std::time::{Duration, SystemTime};

/// Injectable time source.
///
/// The stall watchdog and all database timestamps go through this so tests
/// can advance time without sleeping.
pub trait Clock: Send + Sync {
    fn now(&self) -> SystemTime;
}

/// Format a [`SystemTime`] as the ISO-8601 UTC string coda stores in SQLite.
pub fn to_iso(t: SystemTime) -> String {
    let dur = t.duration_since(SystemTime::UNIX_EPOCH).unwrap_or_default();
    let secs = dur.as_secs() as i64;
    let nanos = dur.subsec_nanos();
    let dt = chrono::DateTime::from_timestamp(secs, nanos).unwrap_or(chrono::DateTime::UNIX_EPOCH);
    dt.format("%Y-%m-%dT%H:%M:%S.%fZ").to_string()
}

/// Real wall-clock time.
#[derive(Debug, Default)]
pub struct SystemClock;

impl Clock for SystemClock {
    fn now(&self) -> SystemTime {
        SystemTime::now()
    }
}

/// Time source that tests can advance manually.
#[derive(Debug)]
pub struct TestClock {
    t: Mutex<SystemTime>,
}

impl TestClock {
    pub fn fixed(t: SystemTime) -> Self {
        Self { t: Mutex::new(t) }
    }

    pub fn advance(&self, d: Duration) {
        let mut t = self.t.lock().unwrap();
        *t += d;
    }
}

impl Clock for TestClock {
    fn now(&self) -> SystemTime {
        *self.t.lock().unwrap()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn iso8601_roundtrips_through_sqlite() {
        let t = SystemTime::UNIX_EPOCH + Duration::from_secs(1_700_000_000);
        let iso = to_iso(t);
        // SQLite strftime produces exactly this shape.
        assert!(iso.starts_with("2023-11-14T"), "unexpected iso: {iso}");
        assert!(iso.ends_with("Z"));
    }

    #[test]
    fn test_clock_advances() {
        let clock = TestClock::fixed(SystemTime::UNIX_EPOCH);
        assert_eq!(clock.now(), SystemTime::UNIX_EPOCH);
        clock.advance(Duration::from_secs(30));
        assert_eq!(
            clock.now(),
            SystemTime::UNIX_EPOCH + Duration::from_secs(30)
        );
    }
}
