//! Typed workflow schedules: cadence validation, deterministic next-slot
//! math and the missed-slot policy.
//!
//! Workflow schedules are deliberately NOT cron. A schedule is a typed
//! cadence (`daily` | `weekly` | `monthly`) at a wall-clock time in an IANA
//! timezone, optionally scoped to one subject (for example one client). The
//! same pure math is used by the API's `next_run_at` preview and by the
//! worker's claim sweep, so the two can never disagree.
//!
//! DST follows `crate::cadence`: a spring-forward gap skips that day's
//! non-existent wall time, and a fall-back ambiguity resolves to the earlier
//! occurrence. Monthly supports the last calendar day with `day_of_month = 0`
//! (documented equivalent to a `lastDay` flag) so a month-end close fires on
//! 28/29/30/31 correctly.
//!
//! Missed slots are SKIPPED, never replayed. When a schedule wakes after an
//! outage that crossed more than one slot, the sweep records the missed slot
//! and advances to the first future occurrence instead of firing a backlog.

use chrono::{DateTime, Datelike, NaiveTime, TimeZone as _, Utc};
use chrono_tz::Tz;
use serde::{Deserialize, Serialize};

use crate::automations::AutomationSubjectKind;
use crate::cadence::{self, Cadence, ScheduleShape};

/// The workflow trigger event string a scheduled workflow carries. Schedule
/// CRUD and the sweep both read this one constant.
pub const WORKFLOW_SCHEDULE_TRIGGER: &str = "trigger.schedule";

/// Why a schedule is refused.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum ScheduleSpecError {
    #[error("unknown cadence {0:?}; expected daily, weekly or monthly")]
    Cadence(String),
    #[error("schedule time of day {0:?} is not HH:MM")]
    TimeOfDay(String),
    #[error("unknown IANA timezone {0:?}")]
    Timezone(String),
    #[error("daily schedules carry no day_of_week or day_of_month")]
    DailyShape,
    #[error("weekly schedules require day_of_week 0..=6 and no day_of_month")]
    WeeklyShape,
    #[error("monthly schedules require day_of_month 0 (last day) or 1..=28 and no day_of_week")]
    MonthlyShape,
    #[error("scope {0:?} is not organization or subject")]
    ScopeKind(String),
    #[error("a subject-scoped schedule requires a subject kind (not organization) and subject_id")]
    SubjectShape,
    #[error("an organization-scoped schedule carries no subject")]
    OrganizationShape,
    #[error("cadence math failed: {0}")]
    CadenceMath(String),
}

/// What a schedule's scope is.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ScheduleScopeKind {
    Organization,
    Subject,
}

impl ScheduleScopeKind {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Organization => "organization",
            Self::Subject => "subject",
        }
    }

    pub fn parse(raw: &str) -> Option<Self> {
        match raw {
            "organization" => Some(Self::Organization),
            "subject" => Some(Self::Subject),
            _ => None,
        }
    }
}

/// The validated fields of one workflow schedule.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WorkflowScheduleSpec {
    pub cadence: Cadence,
    pub time_of_day: NaiveTime,
    pub day_of_week: Option<i16>,
    pub day_of_month: Option<i16>,
    pub timezone: String,
    pub scope_kind: ScheduleScopeKind,
    pub subject_kind: Option<AutomationSubjectKind>,
    pub subject_id: Option<uuid::Uuid>,
}

impl WorkflowScheduleSpec {
    /// Parses the setup-friendly shape the API accepts: `time_of_day` is
    /// `HH:MM` (or `HH:MM:SS`), cadence is the stored slug.
    #[allow(clippy::too_many_arguments)]
    pub fn new(
        cadence: &str,
        time_of_day: &str,
        day_of_week: Option<i16>,
        day_of_month: Option<i16>,
        timezone: &str,
        scope_kind: &str,
        subject_kind: Option<&str>,
        subject_id: Option<uuid::Uuid>,
    ) -> Result<Self, ScheduleSpecError> {
        let cadence = Cadence::parse(cadence.trim())
            .ok_or_else(|| ScheduleSpecError::Cadence(cadence.to_string()))?;
        let time = parse_time(time_of_day)?;
        let timezone = timezone.trim();
        timezone
            .parse::<Tz>()
            .map_err(|_| ScheduleSpecError::Timezone(timezone.to_string()))?;
        match cadence {
            Cadence::Daily => {
                if day_of_week.is_some() || day_of_month.is_some() {
                    return Err(ScheduleSpecError::DailyShape);
                }
            }
            Cadence::Weekly => {
                let ok =
                    day_of_week.is_some_and(|d| (0..=6).contains(&d)) && day_of_month.is_none();
                if !ok {
                    return Err(ScheduleSpecError::WeeklyShape);
                }
            }
            Cadence::Monthly => {
                let ok =
                    day_of_month.is_some_and(|d| (0..=28).contains(&d)) && day_of_week.is_none();
                if !ok {
                    return Err(ScheduleSpecError::MonthlyShape);
                }
            }
        }
        let scope_kind = ScheduleScopeKind::parse(scope_kind.trim())
            .ok_or_else(|| ScheduleSpecError::ScopeKind(scope_kind.to_string()))?;
        let subject_kind = match subject_kind.map(str::trim).filter(|s| !s.is_empty()) {
            Some(raw) => Some(
                AutomationSubjectKind::parse(raw)
                    .ok_or_else(|| ScheduleSpecError::ScopeKind(raw.to_string()))?,
            ),
            None => None,
        };
        match scope_kind {
            ScheduleScopeKind::Organization => {
                if subject_kind.is_some() || subject_id.is_some() {
                    return Err(ScheduleSpecError::OrganizationShape);
                }
            }
            ScheduleScopeKind::Subject => {
                let kind_ok =
                    subject_kind.is_some_and(|k| k != AutomationSubjectKind::Organization);
                if !kind_ok || subject_id.is_none() {
                    return Err(ScheduleSpecError::SubjectShape);
                }
            }
        }
        Ok(Self {
            cadence,
            time_of_day: time,
            day_of_week,
            day_of_month,
            timezone: timezone.to_string(),
            scope_kind,
            subject_kind,
            subject_id,
        })
    }

    /// The unique scope key stored beside the human columns: `org` for an
    /// org-wide schedule, `subject:<kind>:<id>` for one subject.
    pub fn scope_key(&self) -> String {
        match (self.scope_kind, self.subject_kind, self.subject_id) {
            (ScheduleScopeKind::Organization, _, _) => "org".to_string(),
            (ScheduleScopeKind::Subject, Some(kind), Some(id)) => {
                format!("subject:{}:{}", kind.as_str(), id)
            }
            _ => "invalid".to_string(),
        }
    }
}

fn parse_time(raw: &str) -> Result<NaiveTime, ScheduleSpecError> {
    let trimmed = raw.trim();
    NaiveTime::parse_from_str(trimmed, "%H:%M")
        .or_else(|_| NaiveTime::parse_from_str(trimmed, "%H:%M:%S"))
        .map_err(|_| ScheduleSpecError::TimeOfDay(raw.to_string()))
}

fn occurrence_at(tz: Tz, day: chrono::NaiveDate, time: NaiveTime) -> Option<DateTime<Utc>> {
    match tz.from_local_datetime(&day.and_time(time)) {
        chrono::LocalResult::Single(dt) => Some(dt.with_timezone(&Utc)),
        chrono::LocalResult::Ambiguous(earliest, _) => Some(earliest.with_timezone(&Utc)),
        chrono::LocalResult::None => None,
    }
}

fn last_day_of_month(year: i32, month: u32) -> Option<u32> {
    let (ny, nm) = if month == 12 {
        (year + 1, 1)
    } else {
        (year, month + 1)
    };
    chrono::NaiveDate::from_ymd_opt(ny, nm, 1)
        .and_then(|first| first.pred_opt())
        .map(|d| d.day())
}

/// The first scheduled occurrence strictly after `after`, in UTC. Pure and
/// deterministic. `day_of_month = 0` means the last calendar day of the
/// month; 1..=28 exists in every month by construction.
pub fn next_run_after(
    spec: &WorkflowScheduleSpec,
    after: DateTime<Utc>,
) -> Result<DateTime<Utc>, ScheduleSpecError> {
    if spec.cadence == Cadence::Monthly && spec.day_of_month == Some(0) {
        let tz: Tz = spec
            .timezone
            .parse()
            .map_err(|_| ScheduleSpecError::Timezone(spec.timezone.clone()))?;
        let local_after = after.with_timezone(&tz);
        let mut year = local_after.year();
        let mut month = local_after.month();
        for _ in 0..4000 {
            let last = last_day_of_month(year, month)
                .ok_or_else(|| ScheduleSpecError::CadenceMath("no last day".into()))?;
            if let Some(day) = chrono::NaiveDate::from_ymd_opt(year, month, last) {
                if let Some(at) = occurrence_at(tz, day, spec.time_of_day) {
                    if at > after {
                        return Ok(at);
                    }
                }
            }
            if month == 12 {
                year += 1;
                month = 1;
            } else {
                month += 1;
            }
        }
        return Err(ScheduleSpecError::CadenceMath(
            "no monthly last-day occurrence within the probe budget".into(),
        ));
    }
    let shape = ScheduleShape {
        cadence: spec.cadence,
        time_of_day: spec.time_of_day,
        day_of_week: spec.day_of_week,
        day_of_month: spec.day_of_month,
        timezone: spec.timezone.clone(),
    };
    cadence::next_run_after(&shape, after)
        .map_err(|e| ScheduleSpecError::CadenceMath(e.to_string()))
}

/// The missed-slot policy: whether a due slot stored as `scheduled_for`
/// should fire when the sweep runs at `now`, or be skipped because at least
/// one later slot has also come due during an outage.
///
/// Returns `Ok(Some(next_future))` when the stored slot should fire once and
/// the schedule should advance to `next_future`; `Ok(None)` when the slot is
/// missed and the caller records it without firing.
pub fn slot_is_current_or_missed(
    spec: &WorkflowScheduleSpec,
    scheduled_for: DateTime<Utc>,
    now: DateTime<Utc>,
) -> Result<(bool, DateTime<Utc>), ScheduleSpecError> {
    let next_future = next_run_after(spec, now)?;
    if scheduled_for > now {
        return Ok((false, scheduled_for));
    }
    let following = next_run_after(spec, scheduled_for)?;
    let missed = following <= now;
    Ok((!missed, next_future))
}

/// Deep-immutable slot identity for the schedule ledger: SQL timestamps use
/// UTC; Postgres `timestamptz` equality is exact for these whole seconds.
pub fn slot_key(scheduled_for: DateTime<Utc>) -> DateTime<Utc> {
    // Normalise sub-second noise so a preview value and a claimed value
    // address the same slot.
    let secs = scheduled_for.timestamp();
    Utc.timestamp_opt(secs, 0).single().unwrap_or(scheduled_for)
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::TimeZone;
    use uuid::Uuid;

    fn utc(y: i32, m: u32, d: u32, h: u32, min: u32) -> DateTime<Utc> {
        Utc.with_ymd_and_hms(y, m, d, h, min, 0).unwrap()
    }

    fn spec(
        cadence: &str,
        time: &str,
        dow: Option<i16>,
        dom: Option<i16>,
        tz: &str,
    ) -> WorkflowScheduleSpec {
        WorkflowScheduleSpec::new(cadence, time, dow, dom, tz, "organization", None, None)
            .expect("spec")
    }

    #[test]
    fn daily_weekly_and_monthly_advance_deterministically() {
        let daily = spec("daily", "08:00", None, None, "UTC");
        assert_eq!(
            next_run_after(&daily, utc(2026, 1, 15, 8, 0)).unwrap(),
            utc(2026, 1, 16, 8, 0)
        );
        let weekly = spec("weekly", "09:30", Some(0), None, "UTC");
        // 2026-01-15 is a Thursday → next Monday 2026-01-19.
        assert_eq!(
            next_run_after(&weekly, utc(2026, 1, 15, 12, 0)).unwrap(),
            utc(2026, 1, 19, 9, 30)
        );
        let monthly = spec("monthly", "06:00", None, Some(28), "UTC");
        assert_eq!(
            next_run_after(&monthly, utc(2026, 2, 28, 7, 0)).unwrap(),
            utc(2026, 3, 28, 6, 0)
        );
    }

    #[test]
    fn month_end_last_day_handles_short_and_long_months() {
        let last = spec("monthly", "18:00", None, Some(0), "UTC");
        // Just after Jan 30's last-day slot (Jan 31 18:00 UTC) → Feb 28.
        assert_eq!(
            next_run_after(&last, utc(2026, 1, 31, 19, 0)).unwrap(),
            utc(2026, 2, 28, 18, 0)
        );
        // Before Jan 31's slot → still January's last day.
        assert_eq!(
            next_run_after(&last, utc(2026, 1, 30, 19, 0)).unwrap(),
            utc(2026, 1, 31, 18, 0)
        );
        // Leap year: Feb 29 2028.
        assert_eq!(
            next_run_after(&last, utc(2028, 2, 1, 0, 0)).unwrap(),
            utc(2028, 2, 29, 18, 0)
        );
        // 30-day month: Apr 30.
        assert_eq!(
            next_run_after(&last, utc(2026, 4, 1, 0, 0)).unwrap(),
            utc(2026, 4, 30, 18, 0)
        );
    }

    #[test]
    fn timezone_and_dst_rules_hold() {
        let ny = spec("daily", "02:30", None, None, "America/New_York");
        // 2026-03-08 02:30 does not exist; next slot is 2026-03-09 02:30 EDT = 06:30 UTC.
        assert_eq!(
            next_run_after(&ny, utc(2026, 3, 8, 6, 0)).unwrap(),
            utc(2026, 3, 9, 6, 30)
        );
        let shifted = spec("daily", "08:00", None, None, "America/New_York");
        assert_eq!(
            next_run_after(&shifted, utc(2026, 1, 15, 12, 0)).unwrap(),
            utc(2026, 1, 15, 13, 0)
        );
    }

    #[test]
    fn missed_policy_skips_a_backlog_and_fires_a_current_slot_once() {
        let daily = spec("daily", "08:00", None, None, "UTC");
        // Outage from Jan 1 to Jan 4: Jan 1 slot is missed (Jan 2 also due), skip.
        let (fires, next) =
            slot_is_current_or_missed(&daily, utc(2026, 1, 1, 8, 0), utc(2026, 1, 4, 9, 0))
                .unwrap();
        assert!(!fires);
        assert_eq!(next, utc(2026, 1, 5, 8, 0));
        // Just late for the same day's slot (next slot not due yet): fire once.
        let (fires, next) =
            slot_is_current_or_missed(&daily, utc(2026, 1, 1, 8, 0), utc(2026, 1, 1, 23, 0))
                .unwrap();
        assert!(fires);
        assert_eq!(next, utc(2026, 1, 2, 8, 0));
    }

    #[test]
    fn schedule_shape_validation_is_closed() {
        assert!(WorkflowScheduleSpec::new(
            "hourly",
            "08:00",
            None,
            None,
            "UTC",
            "organization",
            None,
            None
        )
        .is_err());
        assert!(WorkflowScheduleSpec::new(
            "daily",
            "8am",
            None,
            None,
            "UTC",
            "organization",
            None,
            None
        )
        .is_err());
        assert!(WorkflowScheduleSpec::new(
            "daily",
            "08:00",
            None,
            None,
            "Mars/Base",
            "organization",
            None,
            None
        )
        .is_err());
        assert!(WorkflowScheduleSpec::new(
            "daily",
            "08:00",
            Some(1),
            None,
            "UTC",
            "organization",
            None,
            None
        )
        .is_err());
        assert!(WorkflowScheduleSpec::new(
            "weekly",
            "08:00",
            None,
            None,
            "UTC",
            "organization",
            None,
            None
        )
        .is_err());
        assert!(WorkflowScheduleSpec::new(
            "monthly",
            "08:00",
            None,
            Some(31),
            "UTC",
            "organization",
            None,
            None
        )
        .is_err());
        assert!(WorkflowScheduleSpec::new(
            "monthly",
            "08:00",
            None,
            Some(0),
            "UTC",
            "organization",
            None,
            None
        )
        .is_ok());
        assert!(WorkflowScheduleSpec::new(
            "daily",
            "08:00",
            None,
            None,
            "UTC",
            "subject",
            Some("organization"),
            Some(Uuid::nil())
        )
        .is_err());
        assert!(WorkflowScheduleSpec::new(
            "daily",
            "08:00",
            None,
            None,
            "UTC",
            "subject",
            Some("client"),
            None
        )
        .is_err());
        assert!(WorkflowScheduleSpec::new(
            "daily",
            "08:00",
            None,
            None,
            "UTC",
            "organization",
            None,
            Some(Uuid::nil())
        )
        .is_err());
        let sub = WorkflowScheduleSpec::new(
            "daily",
            "08:00",
            None,
            None,
            "UTC",
            "subject",
            Some("client"),
            Some(Uuid::nil()),
        )
        .unwrap();
        assert_eq!(sub.scope_key(), format!("subject:client:{}", Uuid::nil()));
        assert_eq!(daily_scope_key(), "org");
    }

    fn daily_scope_key() -> String {
        spec("daily", "08:00", None, None, "UTC").scope_key()
    }
}
