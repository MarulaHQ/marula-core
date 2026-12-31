//! Worker and pay-code mappings, their validation, and the itemised refusal
//! an export returns when anything is unmapped.

use crate::dataset::{PayrollDataset, STANDARD_PAY_CODE_KEYS};
use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};
use uuid::Uuid;

/// One Marula user → provider worker/employee/contractor id, for one
/// connection. `mapping_version` is the connection's version at the time
/// this row was written; every change bumps the connection version.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WorkerMapping {
    pub user_id: Uuid,
    pub provider_worker_id: String,
    pub provider_display_name: Option<String>,
    pub provider_status: Option<String>,
    pub mapping_version: i64,
    pub updated_at: Option<DateTime<Utc>>,
}

/// One Marula pay-code key (a work type/time category, or one of
/// [`STANDARD_PAY_CODE_KEYS`]) → provider pay code/pay item, for one
/// connection.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PayCodeMapping {
    pub source_key: String,
    pub provider_pay_code: String,
    pub provider_label: Option<String>,
    pub mapping_version: i64,
    pub updated_at: Option<DateTime<Utc>>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct UnmappedWorker {
    pub user_id: Uuid,
    pub display_name: String,
    pub email: String,
    pub entry_ids: Vec<Uuid>,
    pub minutes: i64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct UnmappedPayCode {
    pub source_key: String,
    pub entry_ids: Vec<Uuid>,
    pub minutes: i64,
}

/// The typed, itemised refusal. Empty vectors mean the export may proceed.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct MappingRefusal {
    pub unmapped_workers: Vec<UnmappedWorker>,
    pub unmapped_pay_codes: Vec<UnmappedPayCode>,
}

impl MappingRefusal {
    pub fn is_clean(&self) -> bool {
        self.unmapped_workers.is_empty() && self.unmapped_pay_codes.is_empty()
    }

    /// One-line human summary stored as `error_detail` on a held run. The
    /// structured lists remain on the run as `refusal`.
    pub fn summary(&self) -> String {
        let workers: Vec<String> = self
            .unmapped_workers
            .iter()
            .map(|w| format!("{} <{}>", w.display_name, w.email))
            .collect();
        let codes: Vec<String> = self
            .unmapped_pay_codes
            .iter()
            .map(|c| c.source_key.clone())
            .collect();
        format!(
            "held: {} unmapped worker(s) [{}], {} unmapped pay code(s) [{}]",
            workers.len(),
            workers.join(", "),
            codes.len(),
            codes.join(", ")
        )
    }
}

/// Validate every included entry against the connection's mappings. Never
/// substitutes a default and never drops an entry: each worker or pay-code
/// key with no mapping is returned with the exact entry ids and minutes it
/// affects.
pub fn validate_mappings(
    dataset: &PayrollDataset,
    workers: &[WorkerMapping],
    pay_codes: &[PayCodeMapping],
) -> MappingRefusal {
    let worker_map: BTreeMap<Uuid, &str> = workers
        .iter()
        .map(|w| (w.user_id, w.provider_worker_id.trim()))
        .filter(|(_, id)| !id.is_empty())
        .collect();
    let code_map: BTreeMap<&str, &str> = pay_codes
        .iter()
        .map(|c| (c.source_key.as_str(), c.provider_pay_code.trim()))
        .filter(|(_, code)| !code.is_empty())
        .collect();

    let mut unmapped_workers: BTreeMap<Uuid, UnmappedWorker> = BTreeMap::new();
    let mut unmapped_codes: BTreeMap<String, UnmappedPayCode> = BTreeMap::new();

    for entry in &dataset.entries {
        if !worker_map.contains_key(&entry.worker_id) {
            let slot = unmapped_workers
                .entry(entry.worker_id)
                .or_insert_with(|| UnmappedWorker {
                    user_id: entry.worker_id,
                    display_name: entry.display_name.clone(),
                    email: entry.email.clone(),
                    entry_ids: Vec::new(),
                    minutes: 0,
                });
            slot.entry_ids.push(entry.entry_id);
            slot.minutes += entry.minutes;
        }
        if !code_map.contains_key(entry.pay_code_key.as_str()) {
            let slot = unmapped_codes
                .entry(entry.pay_code_key.clone())
                .or_insert_with(|| UnmappedPayCode {
                    source_key: entry.pay_code_key.clone(),
                    entry_ids: Vec::new(),
                    minutes: 0,
                });
            slot.entry_ids.push(entry.entry_id);
            slot.minutes += entry.minutes;
        }
    }

    MappingRefusal {
        unmapped_workers: unmapped_workers.into_values().collect(),
        unmapped_pay_codes: unmapped_codes.into_values().collect(),
    }
}

/// The set of pay-code keys the mapping surface offers for an org: the
/// standard keys first, then the org's categories/work types.
pub fn offered_pay_code_keys(category_slugs: &[String]) -> Vec<String> {
    let mut keys: BTreeSet<String> = STANDARD_PAY_CODE_KEYS
        .iter()
        .map(|k| (*k).to_string())
        .collect();
    for slug in category_slugs {
        let trimmed = slug.trim();
        if !trimmed.is_empty() {
            keys.insert(trimmed.to_string());
        }
    }
    let mut out: Vec<String> = STANDARD_PAY_CODE_KEYS
        .iter()
        .map(|k| (*k).to_string())
        .collect();
    for key in keys {
        if !out.contains(&key) {
            out.push(key);
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::dataset::{assemble_dataset, EmployeeStatus, PayEntryInput};
    use crate::period::PayPeriod;
    use chrono::{NaiveDate, TimeZone as _};

    fn u(n: u128) -> Uuid {
        Uuid::from_u128(n)
    }

    fn dataset_with(entries: Vec<(Uuid, Uuid, Option<&str>, bool, i64)>) -> PayrollDataset {
        let period = PayPeriod {
            from: NaiveDate::from_ymd_opt(2026, 3, 1).unwrap(),
            to: NaiveDate::from_ymd_opt(2026, 3, 7).unwrap(),
            timezone: "UTC".into(),
        };
        let start = Utc.with_ymd_and_hms(2026, 3, 2, 9, 0, 0).unwrap();
        let inputs = entries
            .into_iter()
            .enumerate()
            .map(
                |(i, (worker, entry_id, work_type, billable, minutes))| PayEntryInput {
                    entry_id,
                    worker_id: worker,
                    display_name: format!("Worker {}", worker.as_u128()),
                    email: format!("w{}@example.test", worker.as_u128()),
                    employee_status: Some(EmployeeStatus::Employee),
                    started_at: start + chrono::Duration::minutes(i as i64),
                    ended_at: start + chrono::Duration::minutes(i as i64 + minutes),
                    minutes,
                    billable,
                    approval_status: "approved".into(),
                    work_type: work_type.map(str::to_string),
                    time_category_slug: work_type.map(str::to_string),
                    time_category_label: None,
                    notes: None,
                    reference: None,
                },
            )
            .collect();
        assemble_dataset(&period, inputs).expect("dataset")
    }

    #[test]
    fn clean_mappings_pass() {
        let ds = dataset_with(vec![(u(1), u(11), Some("remote"), true, 60)]);
        let refusal = validate_mappings(
            &ds,
            &[WorkerMapping {
                user_id: u(1),
                provider_worker_id: "EMP-1".into(),
                provider_display_name: None,
                provider_status: None,
                mapping_version: 1,
                updated_at: None,
            }],
            &[PayCodeMapping {
                source_key: "remote".into(),
                provider_pay_code: "PAY-REMOTE".into(),
                provider_label: None,
                mapping_version: 1,
                updated_at: None,
            }],
        );
        assert!(refusal.is_clean());
    }

    #[test]
    fn unmapped_worker_and_pay_code_are_itemised_and_never_dropped_or_defaulted() {
        let ds = dataset_with(vec![
            (u(1), u(11), Some("remote"), true, 60),
            (u(2), u(12), None, false, 30),
            (u(2), u(13), Some("remote"), true, 15),
        ]);
        // Only worker 1 and the "remote" code are mapped.
        let refusal = validate_mappings(
            &ds,
            &[WorkerMapping {
                user_id: u(1),
                provider_worker_id: "EMP-1".into(),
                provider_display_name: None,
                provider_status: None,
                mapping_version: 1,
                updated_at: None,
            }],
            &[PayCodeMapping {
                source_key: "remote".into(),
                provider_pay_code: "PAY-REMOTE".into(),
                provider_label: None,
                mapping_version: 1,
                updated_at: None,
            }],
        );
        assert!(!refusal.is_clean());
        assert_eq!(refusal.unmapped_workers.len(), 1);
        assert_eq!(refusal.unmapped_workers[0].user_id, u(2));
        assert_eq!(refusal.unmapped_workers[0].entry_ids, vec![u(12), u(13)]);
        assert_eq!(refusal.unmapped_workers[0].minutes, 45);
        assert_eq!(refusal.unmapped_pay_codes.len(), 1);
        assert_eq!(refusal.unmapped_pay_codes[0].source_key, "non_billable");
        assert_eq!(refusal.unmapped_pay_codes[0].entry_ids, vec![u(12)]);
        assert!(refusal.summary().contains("non_billable"));
        // Total minutes still accounts for every included entry.
        assert_eq!(ds.total_minutes, 105);
    }

    #[test]
    fn blank_provider_ids_are_treated_as_unmapped() {
        let ds = dataset_with(vec![(u(1), u(11), Some("remote"), true, 60)]);
        let refusal = validate_mappings(
            &ds,
            &[WorkerMapping {
                user_id: u(1),
                provider_worker_id: "  ".into(),
                provider_display_name: None,
                provider_status: None,
                mapping_version: 1,
                updated_at: None,
            }],
            &[PayCodeMapping {
                source_key: "remote".into(),
                provider_pay_code: "".into(),
                provider_label: None,
                mapping_version: 1,
                updated_at: None,
            }],
        );
        assert_eq!(refusal.unmapped_workers.len(), 1);
        assert_eq!(refusal.unmapped_pay_codes.len(), 1);
    }

    #[test]
    fn offered_keys_lead_with_the_standard_keys() {
        let keys = offered_pay_code_keys(&["remote".into(), "admin".into()]);
        assert_eq!(
            keys[..3],
            [
                "unclassified".to_string(),
                "non_billable".to_string(),
                "leave".to_string()
            ]
        );
        assert!(keys.contains(&"remote".to_string()));
        assert!(keys.contains(&"admin".to_string()));
    }
}
