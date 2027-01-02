//! Patch-window preparation helpers (issue #416).
//!
//! Pure window math shared by the `patchWindow.open` action, the worker
//! schedule expectations and the API reads: a scheduled run fires at its
//! typed cadence slot and opens the patch window `lead_time_hours` later in
//! the schedule/client timezone; a manual run supplies an ad-hoc RFC 3339
//! start (or a date in the timezone) and optional end. DST handling follows
//! `crate::cadence`: an ambiguous fall-back local time resolves to the
//! earlier occurrence and local times inside a spring-forward gap are refused
//! rather than shifted silently.

use chrono::{DateTime, LocalResult, NaiveDate, NaiveDateTime, TimeZone, Utc};
use chrono_tz::Tz;

/// Stable shipped template key for the default patch-window workflow.
pub const PATCH_WINDOW_TEMPLATE_KEY: &str = "patch-window-prep";

/// Outcome values the record step accepts.
pub const OUTCOMES: [&str; 3] = ["went_ahead", "blocked", "cancelled"];

/// The resolved window instants and identity for one run.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ResolvedWindow {
    pub window_key: String,
    pub slot: Option<DateTime<Utc>>,
    pub window_start: DateTime<Utc>,
    pub window_end: DateTime<Utc>,
    pub timezone: String,
    pub lead_time_hours: i64,
}

/// Parses an explicit window instant: RFC 3339 keeps its absolute instant,
/// while a bare local date/datetime uses the supplied IANA timezone.
pub fn parse_window_instant(raw: &str, timezone: &str) -> Result<DateTime<Utc>, String> {
    let trimmed = raw.trim();
    if let Ok(dt) = DateTime::parse_from_rfc3339(trimmed) {
        return Ok(dt.with_timezone(&Utc));
    }
    let tz: Tz = timezone
        .parse()
        .map_err(|_| format!("unknown IANA timezone {timezone:?}"))?;
    let local = if let Ok(dt) = NaiveDateTime::parse_from_str(trimmed, "%Y-%m-%dT%H:%M") {
        dt
    } else if let Ok(dt) = NaiveDateTime::parse_from_str(trimmed, "%Y-%m-%d %H:%M") {
        dt
    } else if let Ok(date) = NaiveDate::parse_from_str(trimmed, "%Y-%m-%d") {
        date.and_hms_opt(0, 0, 0)
            .ok_or_else(|| "invalid local date".to_string())?
    } else {
        return Err(format!(
            "window instant {raw:?} is not RFC 3339, YYYY-MM-DD or YYYY-MM-DD HH:MM"
        ));
    };
    match tz.from_local_datetime(&local) {
        LocalResult::Single(dt) => Ok(dt.with_timezone(&Utc)),
        LocalResult::Ambiguous(earliest, _) => Ok(earliest.with_timezone(&Utc)),
        LocalResult::None => Err(format!(
            "local time {trimmed:?} does not exist in {timezone} because of a daylight-saving change"
        )),
    }
}

/// Resolves the prep window for one run. A scheduled run with no explicit
/// start opens the window `lead_time_hours` after its schedule slot, so the
/// prep run always starts ahead of the window by the configured lead time.
#[allow(clippy::too_many_arguments)]
pub fn resolve_window(
    slot: Option<DateTime<Utc>>,
    window_start_raw: Option<&str>,
    window_end_raw: Option<&str>,
    lead_time_hours: i64,
    duration_hours: i64,
    timezone: &str,
    explicit_key: Option<&str>,
    now: DateTime<Utc>,
) -> Result<ResolvedWindow, String> {
    if !(0..=8_760).contains(&lead_time_hours) {
        return Err("lead_time_hours must be between 0 and 8760".into());
    }
    if !(1..=168).contains(&duration_hours) {
        return Err("duration_hours must be between 1 and 168".into());
    }
    let tz: Tz = timezone
        .parse()
        .map_err(|_| format!("unknown IANA timezone {timezone:?}"))?;
    let window_start = match window_start_raw.map(str::trim).filter(|s| !s.is_empty()) {
        Some(raw) => parse_window_instant(raw, timezone)?,
        None => match slot {
            Some(slot) => slot + chrono::Duration::hours(lead_time_hours),
            None => now + chrono::Duration::hours(lead_time_hours),
        },
    };
    let window_end = match window_end_raw.map(str::trim).filter(|s| !s.is_empty()) {
        Some(raw) => parse_window_instant(raw, timezone)?,
        None => window_start + chrono::Duration::hours(duration_hours),
    };
    if window_end <= window_start {
        return Err("window_end must be after window_start".into());
    }
    let key = explicit_key
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string)
        .unwrap_or_else(|| {
            let base = slot.unwrap_or(window_start);
            base.with_timezone(&tz).format("%Y-%m-%dT%H:%M").to_string()
        });
    if key.chars().count() > 80 {
        return Err("window_key may be at most 80 characters".into());
    }
    Ok(ResolvedWindow {
        window_key: key,
        slot,
        window_start,
        window_end,
        timezone: timezone.to_string(),
        lead_time_hours,
    })
}

/// The due instant for pre-window preparation tasks: before the window
/// starts, but never in the past for a window that starts within a day.
pub fn prep_due_at(window_start: DateTime<Utc>, now: DateTime<Utc>) -> DateTime<Utc> {
    if window_start > now {
        let day_before = window_start - chrono::Duration::hours(24);
        if day_before > now {
            day_before
        } else {
            now + (window_start - now) / 2
        }
    } else {
        now
    }
}

/// The due instant for follow-up work opened after an incomplete window.
pub fn followup_due_at(window_end: DateTime<Utc>, now: DateTime<Utc>) -> DateTime<Utc> {
    let base = if window_end > now { window_end } else { now };
    base + chrono::Duration::hours(24)
}

/// Formats an instant in the window's IANA timezone for notices and audit
/// text.
pub fn format_local(at: DateTime<Utc>, timezone: &str) -> String {
    match timezone.parse::<Tz>() {
        Ok(tz) => at
            .with_timezone(&tz)
            .format("%Y-%m-%d %H:%M %Z")
            .to_string(),
        Err(_) => at.format("%Y-%m-%d %H:%M UTC").to_string(),
    }
}

/// Validates the recorded outcome value.
pub fn validate_outcome(raw: &str) -> Result<&'static str, String> {
    OUTCOMES
        .into_iter()
        .find(|outcome| *outcome == raw.trim())
        .ok_or_else(|| format!("outcome {raw:?} must be went_ahead, blocked or cancelled"))
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::TimeZone;

    fn utc(y: i32, m: u32, d: u32, h: u32, min: u32) -> DateTime<Utc> {
        Utc.with_ymd_and_hms(y, m, d, h, min, 0).unwrap()
    }

    #[test]
    fn scheduled_run_opens_the_window_after_the_lead_time() {
        let slot = utc(2027, 3, 1, 8, 0);
        let resolved = resolve_window(
            Some(slot),
            None,
            None,
            72,
            2,
            "America/New_York",
            None,
            utc(2027, 2, 20, 0, 0),
        )
        .expect("window resolves");
        assert_eq!(resolved.window_start, utc(2027, 3, 4, 8, 0));
        assert_eq!(resolved.window_end, utc(2027, 3, 4, 10, 0));
        assert_eq!(resolved.window_key, "2027-03-01T03:00");
        assert_eq!(resolved.lead_time_hours, 72);
    }

    #[test]
    fn manual_start_accepts_an_adhoc_range_and_local_date() {
        let now = utc(2026, 12, 1, 12, 0);
        let range = resolve_window(
            None,
            Some("2027-01-10T02:00:00Z"),
            Some("2027-01-10T04:30:00Z"),
            0,
            2,
            "UTC",
            None,
            now,
        )
        .expect("explicit range");
        assert_eq!(range.window_key, "2027-01-10T02:00");
        assert_eq!(range.window_end, utc(2027, 1, 10, 4, 30));

        let local_date = resolve_window(
            None,
            Some("2027-01-10"),
            None,
            24,
            3,
            "America/New_York",
            Some("jan-window"),
            now,
        )
        .expect("local date in timezone");
        assert_eq!(local_date.window_start, utc(2027, 1, 10, 5, 0));
        assert_eq!(local_date.window_end, utc(2027, 1, 10, 8, 0));
        assert_eq!(local_date.window_key, "jan-window");
    }

    #[test]
    fn dst_gap_is_refused_and_ambiguity_uses_the_earlier_occurrence() {
        let gap = resolve_window(
            None,
            Some("2027-03-14 02:30"),
            None,
            0,
            2,
            "America/New_York",
            None,
            utc(2027, 3, 1, 0, 0),
        );
        assert!(gap.is_err(), "spring-forward gap is refused");

        let fall = resolve_window(
            None,
            Some("2027-11-07 01:30"),
            None,
            0,
            2,
            "America/New_York",
            None,
            utc(2027, 11, 1, 0, 0),
        )
        .expect("fall-back local time resolves");
        assert_eq!(fall.window_start, utc(2027, 11, 7, 5, 30));
    }

    #[test]
    fn invalid_shapes_and_outcomes_are_refused() {
        let now = utc(2027, 1, 1, 0, 0);
        assert!(resolve_window(
            None,
            Some("2027-01-02T00:00:00Z"),
            Some("2027-01-01T00:00:00Z"),
            0,
            2,
            "UTC",
            None,
            now
        )
        .is_err());
        assert!(resolve_window(None, None, None, -1, 2, "UTC", None, now).is_err());
        assert!(resolve_window(None, None, None, 0, 0, "UTC", None, now).is_err());
        assert!(resolve_window(None, None, None, 0, 2, "Not/AZone", None, now).is_err());
        assert!(validate_outcome("went_ahead").is_ok());
        assert!(validate_outcome("blocked").is_ok());
        assert!(validate_outcome("cancelled").is_ok());
        assert!(validate_outcome("skipped").is_err());
    }

    #[test]
    fn prep_and_followup_due_dates_stay_ordered() {
        let now = utc(2027, 1, 1, 9, 0);
        assert_eq!(
            prep_due_at(utc(2027, 1, 10, 9, 0), now),
            utc(2027, 1, 9, 9, 0)
        );
        let close = prep_due_at(utc(2027, 1, 1, 13, 0), now);
        assert!(close > now && close < utc(2027, 1, 1, 13, 0));
        assert_eq!(
            followup_due_at(utc(2027, 1, 10, 10, 0), now),
            utc(2027, 1, 11, 10, 0)
        );
        assert_eq!(
            format_local(utc(2027, 7, 1, 12, 0), "America/New_York"),
            "2027-07-01 08:00 EDT"
        );
    }
}
