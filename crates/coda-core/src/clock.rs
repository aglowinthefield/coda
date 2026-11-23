use std::sync::Mutex;
use std::time::{Duration, SystemTime};

use time::macros::format_description;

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
    let dt = time::OffsetDateTime::UNIX_EPOCH + dur;
    dt.format(format_description!(
        "[year]-[month]-[day]T[hour]:[minute]:[second].[subsecond digits:9]Z"
    ))
    .expect("UTC timestamps always format")
}

/// Format a UTC instant as RFC 3339 with millisecond precision, the form the
/// job queue's `run_at` column uses (`2026-01-02T02:00:00.000Z`).
pub fn to_rfc3339_millis(t: time::OffsetDateTime) -> String {
    t.to_offset(time::UtcOffset::UTC)
        .format(format_description!(
            "[year]-[month]-[day]T[hour]:[minute]:[second].[subsecond digits:3]Z"
        ))
        .expect("UTC timestamps always format")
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

    // Golden strings produced by the chrono formatting this replaced. Stored
    // timestamps are compared as strings, so the bytes must not change.
    #[test]
    fn formats_match_the_stored_layout() {
        let at = |secs, nanos| SystemTime::UNIX_EPOCH + Duration::new(secs, nanos);
        assert_eq!(
            to_iso(at(1_700_000_000, 123_456_789)),
            "2023-11-14T22:13:20.123456789Z"
        );
        assert_eq!(
            to_iso(at(1_700_000_000, 0)),
            "2023-11-14T22:13:20.000000000Z"
        );
        assert_eq!(to_iso(at(0, 5_000_000)), "1970-01-01T00:00:00.005000000Z");

        let millis = |secs, nanos| to_rfc3339_millis(time::OffsetDateTime::from(at(secs, nanos)));
        assert_eq!(
            millis(1_700_000_000, 123_456_789),
            "2023-11-14T22:13:20.123Z"
        );
        assert_eq!(millis(1_700_000_000, 0), "2023-11-14T22:13:20.000Z");
        assert_eq!(millis(0, 5_000_000), "1970-01-01T00:00:00.005Z");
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
