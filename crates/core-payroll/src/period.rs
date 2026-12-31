//! Pay-period boundaries in an explicit IANA timezone.
//!
//! Doctrine: a period is a half-open range of UTC instants,
//! `[from 00:00 local, (to + 1 day) 00:00 local)`. The local dates are read
//! through the period's timezone so a DST transition inside the period never
//! shifts a boundary. A local midnight that falls in a spring-forward gap
//! (some zones transition at midnight) resolves to the first valid local
//! instant on that date; a fall-back ambiguity resolves to the earlier
//! instant, matching `core-domain::cadence`.

use crate::error::PayrollError;
use chrono::{DateTime, Duration, NaiveDate, TimeZone as _, Utc};
use chrono_tz::Tz;
use serde::{Deserialize, Serialize};

/// A pay period: inclusive local dates `from..=to` in one IANA timezone.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PayPeriod {
    pub from: NaiveDate,
    pub to: NaiveDate,
    pub timezone: String,
}

impl PayPeriod {
    /// Structural validation: real IANA timezone and `from <= to`.
    pub fn validate(&self) -> Result<Tz, PayrollError> {
        let tz: Tz = self
            .timezone
            .parse()
            .map_err(|_| PayrollError::UnknownTimezone(self.timezone.clone()))?;
        if self.from > self.to {
            return Err(PayrollError::InvertedPeriod);
        }
        Ok(tz)
    }

    /// The period as half-open UTC instants `[start, end)`.
    pub fn bounds_utc(&self) -> Result<(DateTime<Utc>, DateTime<Utc>), PayrollError> {
        let tz = self.validate()?;
        let start = local_midnight_utc(tz, self.from)?;
        let day_after = self.to.succ_opt().ok_or_else(|| {
            PayrollError::Validation("period_to is on the last representable day".into())
        })?;
        let end = local_midnight_utc(tz, day_after)?;
        Ok((start, end))
    }

    /// True when `instant` falls in `[start, end)` — the inclusion rule for
    /// entries: an entry is included whole when its `started_at` is inside.
    pub fn contains(&self, instant: DateTime<Utc>) -> Result<bool, PayrollError> {
        let (start, end) = self.bounds_utc()?;
        Ok(instant >= start && instant < end)
    }
}

/// The UTC instant of local midnight on `date` in `tz`.
///
/// * `Single(dt)` — the ordinary case.
/// * `Ambiguous(a, b)` — fall-back at midnight: the earlier instant wins.
/// * `None` — midnight does not exist (spring-forward gap at or across
///   midnight): probe forward minute by minute for the first local instant
///   that resolves on that date. Real-world gaps are at most two hours; the
///   probe bound is three hours and the function fails closed past it.
pub fn local_midnight_utc(tz: Tz, date: NaiveDate) -> Result<DateTime<Utc>, PayrollError> {
    let midnight = date
        .and_hms_opt(0, 0, 0)
        .ok_or_else(|| PayrollError::Validation(format!("invalid date {date}")))?;
    match tz.from_local_datetime(&midnight) {
        chrono::LocalResult::Single(dt) => Ok(dt.with_timezone(&Utc)),
        chrono::LocalResult::Ambiguous(a, b) => Ok(a.min(b).with_timezone(&Utc)),
        chrono::LocalResult::None => {
            for minute in 1..=180 {
                let Some(local) = midnight.checked_add_signed(Duration::minutes(minute)) else {
                    break;
                };
                match tz.from_local_datetime(&local) {
                    chrono::LocalResult::Single(dt) => return Ok(dt.with_timezone(&Utc)),
                    chrono::LocalResult::Ambiguous(a, b) => {
                        return Ok(a.min(b).with_timezone(&Utc))
                    }
                    chrono::LocalResult::None => {}
                }
            }
            Err(PayrollError::Validation(format!(
                "no valid local midnight boundary for {date} in {}",
                tz.name()
            )))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn date(y: i32, m: u32, d: u32) -> NaiveDate {
        NaiveDate::from_ymd_opt(y, m, d).expect("valid date")
    }

    #[test]
    fn half_open_bounds_are_local_midnight_to_day_after_midnight() {
        let period = PayPeriod {
            from: date(2026, 3, 1),
            to: date(2026, 3, 7),
            timezone: "America/New_York".into(),
        };
        let (start, end) = period.bounds_utc().expect("bounds");
        // EST is UTC-5 before the 8 March transition.
        assert_eq!(start, Utc.with_ymd_and_hms(2026, 3, 1, 5, 0, 0).unwrap());
        assert_eq!(end, Utc.with_ymd_and_hms(2026, 3, 8, 5, 0, 0).unwrap());
    }

    #[test]
    fn spring_forward_boundary_is_deterministic() {
        // 8 March 2026: New York springs forward at 02:00 local (07:00 UTC).
        let period = PayPeriod {
            from: date(2026, 3, 8),
            to: date(2026, 3, 14),
            timezone: "America/New_York".into(),
        };
        let (start, end) = period.bounds_utc().expect("bounds");
        assert_eq!(start, Utc.with_ymd_and_hms(2026, 3, 8, 5, 0, 0).unwrap());
        // Day after 14 March is EDT (UTC-4), so the exclusive end is 04:00 UTC.
        assert_eq!(end, Utc.with_ymd_and_hms(2026, 3, 15, 4, 0, 0).unwrap());

        // The instant of the spring-forward transition belongs to the 8th.
        let inside = Utc.with_ymd_and_hms(2026, 3, 8, 7, 0, 0).unwrap();
        assert!(period.contains(inside).unwrap());
        // One second before local midnight on the 8th is outside.
        let before = Utc.with_ymd_and_hms(2026, 3, 8, 4, 59, 59).unwrap();
        assert!(!period.contains(before).unwrap());
        // Local midnight starting the day after `to` is outside (half-open).
        assert!(!period.contains(end).unwrap());
    }

    #[test]
    fn fall_back_boundary_is_deterministic() {
        // 1 November 2026: New York falls back at 02:00 local (06:00 UTC).
        let period = PayPeriod {
            from: date(2026, 10, 25),
            to: date(2026, 11, 1),
            timezone: "America/New_York".into(),
        };
        let (start, end) = period.bounds_utc().expect("bounds");
        assert_eq!(start, Utc.with_ymd_and_hms(2026, 10, 25, 4, 0, 0).unwrap());
        // Day after 1 November is EST (UTC-5), so exclusive end is 05:00 UTC.
        assert_eq!(end, Utc.with_ymd_and_hms(2026, 11, 2, 5, 0, 0).unwrap());

        // 01:30 EDT and 01:30 EST both fall on 1 November and both belong.
        let first_one_thirty = Utc.with_ymd_and_hms(2026, 11, 1, 5, 30, 0).unwrap();
        let second_one_thirty = Utc.with_ymd_and_hms(2026, 11, 1, 6, 30, 0).unwrap();
        assert!(period.contains(first_one_thirty).unwrap());
        assert!(period.contains(second_one_thirty).unwrap());
        // Local midnight starting 2 November is exclusive.
        assert!(!period.contains(end).unwrap());
        let just_before = Utc.with_ymd_and_hms(2026, 11, 2, 4, 59, 59).unwrap();
        assert!(period.contains(just_before).unwrap());
    }

    #[test]
    fn midnight_gap_resolves_to_first_valid_instant_after_the_transition() {
        // America/Santiago 2026-09-06: clocks jump 00:00 -> 01:00 local.
        let tz: Tz = "America/Santiago".parse().expect("tz");
        let boundary = local_midnight_utc(tz, date(2026, 9, 6)).expect("boundary");
        // 01:00 local at UTC-3 is 04:00 UTC.
        assert_eq!(boundary, Utc.with_ymd_and_hms(2026, 9, 6, 4, 0, 0).unwrap());
        assert_eq!(
            boundary.with_timezone(&tz).date_naive(),
            date(2026, 9, 6),
            "boundary must still fall on the requested local date"
        );
    }

    #[test]
    fn invalid_period_and_timezone_are_typed_errors() {
        let inverted = PayPeriod {
            from: date(2026, 3, 8),
            to: date(2026, 3, 1),
            timezone: "UTC".into(),
        };
        assert_eq!(inverted.validate(), Err(PayrollError::InvertedPeriod));
        let bad_tz = PayPeriod {
            from: date(2026, 3, 1),
            to: date(2026, 3, 2),
            timezone: "Mars/Olympus".into(),
        };
        assert!(matches!(
            bad_tz.validate(),
            Err(PayrollError::UnknownTimezone(_))
        ));
    }
}
