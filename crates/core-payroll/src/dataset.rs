//! The canonical payroll export dataset: approved time only, integer
//! minutes, deterministic ordering and totals.

use crate::error::PayrollError;
use crate::period::PayPeriod;
use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};
use uuid::Uuid;

/// Version of the dataset snapshot shape written into export runs.
pub const DATASET_SCHEMA_VERSION: u32 = 1;

/// Standard non-time-category pay-code keys the mapping surface offers in
/// addition to the org's own work types. They are ordinary mapping keys —
/// nothing is ever substituted for them.
pub const STANDARD_PAY_CODE_KEYS: &[&str] = &["unclassified", "non_billable", "leave"];

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum EmployeeStatus {
    Employee,
    Contractor,
    Unknown,
}

impl EmployeeStatus {
    pub const fn as_str(self) -> &'static str {
        match self {
            EmployeeStatus::Employee => "employee",
            EmployeeStatus::Contractor => "contractor",
            EmployeeStatus::Unknown => "unknown",
        }
    }

    pub fn parse(raw: &str) -> Option<Self> {
        match raw {
            "employee" => Some(EmployeeStatus::Employee),
            "contractor" => Some(EmployeeStatus::Contractor),
            "unknown" => Some(EmployeeStatus::Unknown),
            _ => None,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ApprovalState {
    Draft,
    Submitted,
    Approved,
    Rejected,
}

impl ApprovalState {
    fn parse(raw: &str) -> Result<Self, PayrollError> {
        match raw {
            "draft" => Ok(ApprovalState::Draft),
            "submitted" => Ok(ApprovalState::Submitted),
            "approved" => Ok(ApprovalState::Approved),
            "rejected" => Ok(ApprovalState::Rejected),
            other => Err(PayrollError::UnknownApprovalStatus(other.to_string())),
        }
    }
}

/// One cross-section of approved time for one worker, sorted and
/// deduplicated. All quantities are exact minutes.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PayEntryInput {
    pub entry_id: Uuid,
    pub worker_id: Uuid,
    pub display_name: String,
    pub email: String,
    pub employee_status: Option<EmployeeStatus>,
    pub started_at: DateTime<Utc>,
    pub ended_at: DateTime<Utc>,
    pub minutes: i64,
    pub billable: bool,
    pub approval_status: String,
    pub work_type: Option<String>,
    pub time_category_slug: Option<String>,
    pub time_category_label: Option<String>,
    pub notes: Option<String>,
    pub reference: Option<String>,
}

/// Alias used by callers outside the crate.
pub type SourceTimeEntry = PayEntryInput;

/// One approved entry in the export dataset.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PayrollEntry {
    pub entry_id: Uuid,
    pub worker_id: Uuid,
    pub display_name: String,
    pub email: String,
    pub employee_status: EmployeeStatus,
    pub started_at: DateTime<Utc>,
    pub ended_at: DateTime<Utc>,
    pub minutes: i64,
    pub billable: bool,
    /// The Marula work type free-text / category slug, when present.
    pub work_type: Option<String>,
    pub time_category_slug: Option<String>,
    pub time_category_label: Option<String>,
    /// The mapping key this entry resolves to (`work_type` when present,
    /// else `non_billable` for unbillable time, else `unclassified`).
    pub pay_code_key: String,
    pub notes: Option<String>,
    pub reference: Option<String>,
    /// Local calendar date of `started_at` in the period timezone.
    pub work_date: chrono::NaiveDate,
}

/// Excluded (non-approved) entries that fall inside the period.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ExcludedStatus {
    pub entries: i64,
    pub minutes: i64,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ExcludedCounts {
    pub draft: ExcludedStatus,
    pub submitted: ExcludedStatus,
    pub rejected: ExcludedStatus,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WorkerTotal {
    pub worker_id: Uuid,
    pub display_name: String,
    pub minutes: i64,
    pub entries: i64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PayCodeTotal {
    pub pay_code_key: String,
    pub minutes: i64,
    pub entries: i64,
}

/// The immutable snapshot of what an export run covered.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PayrollDataset {
    pub schema_version: u32,
    pub period: PayPeriod,
    pub period_start_utc: DateTime<Utc>,
    pub period_end_utc: DateTime<Utc>,
    /// Approved entries sorted by (worker_id, started_at, entry_id).
    pub entries: Vec<PayrollEntry>,
    pub excluded_counts: ExcludedCounts,
    pub worker_totals: Vec<WorkerTotal>,
    pub pay_code_totals: Vec<PayCodeTotal>,
    pub total_minutes: i64,
    pub total_entries: i64,
}

/// The mapping key an entry resolves to. Never invents a provider code: the
/// key is validated against the connection's pay-code mappings at export.
pub fn pay_code_key_for(work_type: Option<&str>, billable: bool) -> String {
    match work_type.map(str::trim).filter(|s| !s.is_empty()) {
        Some(wt) => wt.to_string(),
        None if !billable => "non_billable".to_string(),
        None => "unclassified".to_string(),
    }
}

/// Build the dataset from raw entries and a pay period.
///
/// Inclusion rule: an entry is considered for the period when its
/// `started_at` falls in `[start, end)`. Inside that window, entries with
/// `approval_status = "approved"` are included WHOLE (never split across a
/// boundary); drafts, submitted and rejected entries are counted in
/// `excluded_counts` by status and excluded. Entries outside the window are
/// ignored entirely and are not "excluded" counts.
pub fn assemble_dataset(
    period: &PayPeriod,
    inputs: Vec<PayEntryInput>,
) -> Result<PayrollDataset, PayrollError> {
    let tz = period.validate()?;
    let (start, end) = period.bounds_utc()?;

    let mut entries: Vec<PayrollEntry> = Vec::new();
    let mut excluded = ExcludedCounts::default();

    for input in inputs {
        if input.minutes < 0 {
            return Err(PayrollError::NegativeMinutes {
                entry_id: input.entry_id,
                minutes: input.minutes,
            });
        }
        if input.ended_at < input.started_at {
            return Err(PayrollError::InvertedEntry {
                entry_id: input.entry_id,
            });
        }
        if input.started_at < start || input.started_at >= end {
            continue;
        }
        let status = ApprovalState::parse(&input.approval_status)?;
        match status {
            ApprovalState::Draft => {
                excluded.draft.entries += 1;
                excluded.draft.minutes += input.minutes;
            }
            ApprovalState::Submitted => {
                excluded.submitted.entries += 1;
                excluded.submitted.minutes += input.minutes;
            }
            ApprovalState::Rejected => {
                excluded.rejected.entries += 1;
                excluded.rejected.minutes += input.minutes;
            }
            ApprovalState::Approved => {
                let employee_status = match input.employee_status {
                    Some(status) => status,
                    None => EmployeeStatus::Unknown,
                };
                let pay_code_key = pay_code_key_for(input.work_type.as_deref(), input.billable);
                entries.push(PayrollEntry {
                    entry_id: input.entry_id,
                    worker_id: input.worker_id,
                    display_name: input.display_name,
                    email: input.email,
                    employee_status,
                    started_at: input.started_at,
                    ended_at: input.ended_at,
                    minutes: input.minutes,
                    billable: input.billable,
                    work_type: input.work_type,
                    time_category_slug: input.time_category_slug,
                    time_category_label: input.time_category_label,
                    pay_code_key,
                    notes: input.notes,
                    reference: input.reference,
                    work_date: input.started_at.with_timezone(&tz).date_naive(),
                });
            }
        }
    }

    entries.sort_by_key(|e| (e.worker_id, e.started_at, e.entry_id));

    let mut worker_map: BTreeMap<Uuid, (String, i64, i64)> = BTreeMap::new();
    let mut pay_map: BTreeMap<String, (i64, i64)> = BTreeMap::new();
    let mut total_minutes: i64 = 0;
    for entry in &entries {
        total_minutes += entry.minutes;
        let worker =
            worker_map
                .entry(entry.worker_id)
                .or_insert((entry.display_name.clone(), 0, 0));
        worker.1 += entry.minutes;
        worker.2 += 1;
        let pay = pay_map.entry(entry.pay_code_key.clone()).or_insert((0, 0));
        pay.0 += entry.minutes;
        pay.1 += 1;
    }

    let worker_totals = worker_map
        .into_iter()
        .map(|(worker_id, (display_name, minutes, count))| WorkerTotal {
            worker_id,
            display_name,
            minutes,
            entries: count,
        })
        .collect();
    let pay_code_totals = pay_map
        .into_iter()
        .map(|(pay_code_key, (minutes, count))| PayCodeTotal {
            pay_code_key,
            minutes,
            entries: count,
        })
        .collect();

    Ok(PayrollDataset {
        schema_version: DATASET_SCHEMA_VERSION,
        period: period.clone(),
        period_start_utc: start,
        period_end_utc: end,
        entries: entries.clone(),
        excluded_counts: excluded,
        worker_totals,
        pay_code_totals,
        total_minutes,
        total_entries: entries.len() as i64,
    })
}

/// What changed between two dataset snapshots of the same period.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct EntryChange {
    pub entry_id: Uuid,
    /// `added` | `removed` | `changed`.
    pub kind: String,
    pub before_minutes: Option<i64>,
    pub after_minutes: Option<i64>,
    pub before_pay_code_key: Option<String>,
    pub after_pay_code_key: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DatasetDiff {
    pub added_entries: i64,
    pub removed_entries: i64,
    pub changed_entries: i64,
    pub minutes_delta: i64,
    pub before_total_minutes: i64,
    pub after_total_minutes: i64,
    pub changes: Vec<EntryChange>,
}

fn entry_changed(before: &PayrollEntry, after: &PayrollEntry) -> bool {
    before.worker_id != after.worker_id
        || before.display_name != after.display_name
        || before.email != after.email
        || before.employee_status != after.employee_status
        || before.minutes != after.minutes
        || before.billable != after.billable
        || before.pay_code_key != after.pay_code_key
        || before.work_type != after.work_type
        || before.time_category_slug != after.time_category_slug
        || before.time_category_label != after.time_category_label
        || before.notes != after.notes
        || before.reference != after.reference
        || before.started_at != after.started_at
        || before.ended_at != after.ended_at
}

/// Compare two snapshots for the same period/connection so a re-export can
/// show what changed. Ordering is deterministic by entry id.
pub fn dataset_diff(before: &PayrollDataset, after: &PayrollDataset) -> DatasetDiff {
    let before_map: BTreeMap<Uuid, &PayrollEntry> =
        before.entries.iter().map(|e| (e.entry_id, e)).collect();
    let after_map: BTreeMap<Uuid, &PayrollEntry> =
        after.entries.iter().map(|e| (e.entry_id, e)).collect();
    let ids: BTreeSet<Uuid> = before_map.keys().chain(after_map.keys()).copied().collect();
    let mut changes = Vec::new();
    let (mut added, mut removed, mut changed) = (0_i64, 0_i64, 0_i64);
    for id in ids {
        match (before_map.get(&id), after_map.get(&id)) {
            (None, Some(a)) => {
                added += 1;
                changes.push(EntryChange {
                    entry_id: id,
                    kind: "added".into(),
                    before_minutes: None,
                    after_minutes: Some(a.minutes),
                    before_pay_code_key: None,
                    after_pay_code_key: Some(a.pay_code_key.clone()),
                });
            }
            (Some(b), None) => {
                removed += 1;
                changes.push(EntryChange {
                    entry_id: id,
                    kind: "removed".into(),
                    before_minutes: Some(b.minutes),
                    after_minutes: None,
                    before_pay_code_key: Some(b.pay_code_key.clone()),
                    after_pay_code_key: None,
                });
            }
            (Some(b), Some(a)) if entry_changed(b, a) => {
                changed += 1;
                changes.push(EntryChange {
                    entry_id: id,
                    kind: "changed".into(),
                    before_minutes: Some(b.minutes),
                    after_minutes: Some(a.minutes),
                    before_pay_code_key: Some(b.pay_code_key.clone()),
                    after_pay_code_key: Some(a.pay_code_key.clone()),
                });
            }
            _ => {}
        }
    }
    DatasetDiff {
        added_entries: added,
        removed_entries: removed,
        changed_entries: changed,
        minutes_delta: after.total_minutes - before.total_minutes,
        before_total_minutes: before.total_minutes,
        after_total_minutes: after.total_minutes,
        changes,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::error::PayrollError;
    use chrono::{NaiveDate, TimeZone as _};

    fn period_from_to(from: (i32, u32, u32), to: (i32, u32, u32), tz: &str) -> PayPeriod {
        PayPeriod {
            from: NaiveDate::from_ymd_opt(from.0, from.1, from.2).unwrap(),
            to: NaiveDate::from_ymd_opt(to.0, to.1, to.2).unwrap(),
            timezone: tz.into(),
        }
    }

    fn entry(
        id: u128,
        worker: u128,
        started: DateTime<Utc>,
        minutes: i64,
        status: &str,
    ) -> PayEntryInput {
        PayEntryInput {
            entry_id: Uuid::from_u128(id),
            worker_id: Uuid::from_u128(worker),
            display_name: format!("Worker {worker}"),
            email: format!("worker{worker}@example.test"),
            employee_status: Some(EmployeeStatus::Employee),
            started_at: started,
            ended_at: started + chrono::Duration::minutes(minutes),
            minutes,
            billable: true,
            approval_status: status.into(),
            work_type: Some("remote".into()),
            time_category_slug: Some("remote".into()),
            time_category_label: Some("Remote".into()),
            notes: None,
            reference: Some("T-1".into()),
        }
    }

    #[test]
    fn includes_approved_entries_whole_and_counts_excluded_by_status() {
        let period = period_from_to((2026, 3, 8), (2026, 3, 14), "America/New_York");
        let edge_in = Utc.with_ymd_and_hms(2026, 3, 8, 5, 0, 0).unwrap();
        let just_before = Utc.with_ymd_and_hms(2026, 3, 8, 4, 59, 59).unwrap();
        let last_inside = Utc.with_ymd_and_hms(2026, 3, 15, 3, 59, 59).unwrap();
        let edge_out = Utc.with_ymd_and_hms(2026, 3, 15, 4, 0, 0).unwrap();

        let dataset = assemble_dataset(
            &period,
            vec![
                entry(1, 10, edge_in, 60, "approved"),
                entry(2, 10, just_before, 60, "approved"),
                entry(3, 10, last_inside, 90, "approved"),
                entry(4, 11, edge_out, 60, "approved"),
                entry(5, 12, edge_in, 30, "draft"),
                entry(6, 12, edge_in, 45, "submitted"),
                entry(7, 12, edge_in, 15, "rejected"),
            ],
        )
        .expect("dataset");

        assert_eq!(dataset.entries.len(), 2);
        assert_eq!(dataset.total_minutes, 150);
        assert_eq!(dataset.total_entries, 2);
        assert_eq!(
            dataset.excluded_counts,
            ExcludedCounts {
                draft: ExcludedStatus {
                    entries: 1,
                    minutes: 30
                },
                submitted: ExcludedStatus {
                    entries: 1,
                    minutes: 45
                },
                rejected: ExcludedStatus {
                    entries: 1,
                    minutes: 15
                },
            }
        );
        // Entry started at local midnight belongs to the first day.
        assert_eq!(
            dataset.entries[0].work_date,
            NaiveDate::from_ymd_opt(2026, 3, 8).unwrap()
        );
        assert_eq!(dataset.worker_totals.len(), 1);
        assert_eq!(dataset.worker_totals[0].minutes, 150);
        assert_eq!(dataset.pay_code_totals[0].pay_code_key, "remote");
    }

    #[test]
    fn fall_back_entries_at_each_edge_are_classified_deterministically() {
        let period = period_from_to((2026, 10, 25), (2026, 11, 1), "America/New_York");
        let start = Utc.with_ymd_and_hms(2026, 10, 25, 4, 0, 0).unwrap();
        let end = Utc.with_ymd_and_hms(2026, 11, 2, 5, 0, 0).unwrap();
        let dataset = assemble_dataset(
            &period,
            vec![
                entry(1, 1, start, 60, "approved"),
                entry(2, 1, end, 60, "approved"),
                entry(3, 1, end - chrono::Duration::seconds(1), 60, "approved"),
            ],
        )
        .expect("dataset");
        assert_eq!(dataset.entries.len(), 2);
        assert_eq!(dataset.total_minutes, 120);
    }

    #[test]
    fn whole_entry_is_never_split_when_it_crosses_the_period_end() {
        let period = period_from_to((2026, 3, 1), (2026, 3, 7), "UTC");
        let started = Utc.with_ymd_and_hms(2026, 3, 7, 23, 30, 0).unwrap();
        let dataset = assemble_dataset(
            &period,
            vec![PayEntryInput {
                ended_at: Utc.with_ymd_and_hms(2026, 3, 8, 1, 30, 0).unwrap(),
                ..entry(1, 1, started, 120, "approved")
            }],
        )
        .expect("dataset");
        assert_eq!(dataset.entries.len(), 1);
        assert_eq!(dataset.entries[0].minutes, 120);
    }

    #[test]
    fn every_entry_resolves_to_a_mapping_key_without_defaulting() {
        assert_eq!(pay_code_key_for(Some("remote"), true), "remote");
        assert_eq!(pay_code_key_for(Some("  "), false), "non_billable");
        assert_eq!(pay_code_key_for(None, false), "non_billable");
        assert_eq!(pay_code_key_for(None, true), "unclassified");
        assert_eq!(pay_code_key_for(Some("leave"), true), "leave");
    }

    #[test]
    fn invalid_entries_fail_closed() {
        let period = period_from_to((2026, 3, 1), (2026, 3, 7), "UTC");
        let started = Utc.with_ymd_and_hms(2026, 3, 2, 9, 0, 0).unwrap();
        let err = assemble_dataset(&period, vec![entry(1, 1, started, -1, "approved")])
            .expect_err("negative minutes");
        assert!(matches!(err, PayrollError::NegativeMinutes { .. }));
        let err = assemble_dataset(&period, vec![entry(1, 1, started, 10, "mystery")])
            .expect_err("unknown status");
        assert!(matches!(err, PayrollError::UnknownApprovalStatus(_)));
    }

    #[test]
    fn reexport_diff_reports_added_removed_and_changed_entries() {
        let period = period_from_to((2026, 3, 1), (2026, 3, 7), "UTC");
        let day = Utc.with_ymd_and_hms(2026, 3, 2, 9, 0, 0).unwrap();
        let before = assemble_dataset(
            &period,
            vec![
                entry(1, 1, day, 60, "approved"),
                entry(2, 1, day, 30, "approved"),
            ],
        )
        .unwrap();
        let after = assemble_dataset(
            &period,
            vec![
                entry(1, 1, day, 90, "approved"),
                entry(3, 1, day, 15, "approved"),
            ],
        )
        .unwrap();
        let diff = dataset_diff(&before, &after);
        assert_eq!(diff.added_entries, 1);
        assert_eq!(diff.removed_entries, 1);
        assert_eq!(diff.changed_entries, 1);
        assert_eq!(diff.minutes_delta, 15);
        assert_eq!(
            diff.changes
                .iter()
                .map(|c| c.kind.as_str())
                .collect::<Vec<_>>(),
            vec!["changed", "removed", "added"]
        );
    }
}
