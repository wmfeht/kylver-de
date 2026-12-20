// SPDX-License-Identifier: MIT

//! Local wall-clock snapshot formatting and aligned tick helpers for shell bars and panels.

use std::time::{Duration, SystemTime, UNIX_EPOCH};

use chrono::{DateTime, Local, TimeZone};

/// Minimum tick delay guarding against tight zero-duration sleeps.
const MIN_TICK_DELAY: Duration = Duration::from_millis(1);

/// Formatted local clock values updated reactively by [`crate::ServiceHub`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ClockSnapshot {
    /// Compact 24-hour time (`HH:MM`).
    pub time_short: String,
    /// Full 24-hour time with seconds (`HH:MM:SS`).
    pub time_seconds: String,
    /// Compact weekday + date (`Thu Dec 3`).
    pub date_short: String,
    /// ISO-8601 local calendar date (`YYYY-MM-DD`).
    pub date_iso: String,
    /// Unix timestamp in whole seconds.
    pub unix_seconds: i64,
}

impl Default for ClockSnapshot {
    fn default() -> Self {
        Self::now()
    }
}

impl ClockSnapshot {
    /// Captures the current local wall-clock time.
    #[must_use]
    pub fn now() -> Self {
        Self::from_datetime(&Local::now())
    }

    /// Formats a deterministic [`ClockSnapshot`] from an explicit [`DateTime`].
    #[must_use]
    pub fn from_datetime<Tz: TimeZone>(dt: &DateTime<Tz>) -> Self
    where
        Tz::Offset: std::fmt::Display,
    {
        Self {
            time_short: dt.format("%H:%M").to_string(),
            time_seconds: dt.format("%H:%M:%S").to_string(),
            date_short: dt.format("%a %b %-d").to_string(),
            date_iso: dt.format("%Y-%m-%d").to_string(),
            unix_seconds: dt.timestamp(),
        }
    }
}

/// Returns the duration until the next whole-second wall-clock boundary.
#[must_use]
pub fn duration_until_next_second() -> Duration {
    duration_until_next_second_from(SystemTime::now())
}

/// Computes the duration from `now` until the next whole-second wall-clock boundary.
#[must_use]
pub fn duration_until_next_second_from(now: SystemTime) -> Duration {
    let elapsed = now.duration_since(UNIX_EPOCH).unwrap_or(Duration::ZERO);
    let subsec_nanos = elapsed.subsec_nanos();
    let remaining_nanos = 1_000_000_000_u32.saturating_sub(subsec_nanos);
    Duration::from_nanos(u64::from(remaining_nanos)).max(MIN_TICK_DELAY)
}

/// Returns the duration until the next whole-minute wall-clock boundary.
#[must_use]
pub fn duration_until_next_minute() -> Duration {
    duration_until_next_minute_from(SystemTime::now())
}

/// Computes the duration from `now` until the next whole-minute wall-clock boundary.
#[must_use]
pub fn duration_until_next_minute_from(now: SystemTime) -> Duration {
    let elapsed = now.duration_since(UNIX_EPOCH).unwrap_or(Duration::ZERO);
    let secs_in_minute = elapsed.as_secs() % 60;
    let subsec_nanos = elapsed.subsec_nanos();
    let total_nanos_in_minute = secs_in_minute * 1_000_000_000 + u64::from(subsec_nanos);
    let remaining_nanos = 60_000_000_000_u64.saturating_sub(total_nanos_in_minute);
    Duration::from_nanos(remaining_nanos).max(MIN_TICK_DELAY)
}

#[cfg(test)]
mod tests {
    use chrono::Utc;

    use super::*;

    #[test]
    fn formats_datetime_cleanly() {
        let dt = Utc
            .with_ymd_and_hms(2026, 12, 3, 9, 5, 7)
            .single()
            .expect("valid datetime");
        let snap = ClockSnapshot::from_datetime(&dt);
        assert_eq!(snap.time_short, "09:05");
        assert_eq!(snap.time_seconds, "09:05:07");
        assert_eq!(snap.date_short, "Thu Dec 3");
        assert_eq!(snap.date_iso, "2026-12-03");
        assert_eq!(snap.unix_seconds, dt.timestamp());
    }

    #[test]
    fn tick_durations_align_to_second_and_minute_boundaries() {
        let base = UNIX_EPOCH + Duration::from_secs(125) + Duration::from_millis(250);
        assert_eq!(
            duration_until_next_second_from(base),
            Duration::from_millis(750)
        );
        assert_eq!(
            duration_until_next_minute_from(base),
            Duration::from_secs(54) + Duration::from_millis(750)
        );

        let exact = UNIX_EPOCH + Duration::from_secs(120);
        assert_eq!(
            duration_until_next_second_from(exact),
            Duration::from_secs(1)
        );
        assert_eq!(
            duration_until_next_minute_from(exact),
            Duration::from_secs(60)
        );
    }
}
