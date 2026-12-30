//! Deterministic file artifact rendering: fixed column order, RFC 4180
//! quoting, LF line endings, no timestamps in the payload, SHA-256 over the
//! exact bytes.

use crate::dataset::PayrollDataset;
use crate::error::PayrollError;
use crate::mappings::{PayCodeMapping, WorkerMapping};
use sha2::{Digest, Sha256};
use std::collections::BTreeMap;
use uuid::Uuid;

/// The fixed columns of the generic payroll CSV, in this order.
pub const GENERIC_CSV_COLUMNS: &[&str] = &[
    "worker_id",
    "worker_name",
    "worker_email",
    "provider_worker_id",
    "employee_status",
    "entry_id",
    "work_date",
    "started_at",
    "ended_at",
    "minutes",
    "billable",
    "work_type",
    "category_slug",
    "category_label",
    "pay_code_key",
    "provider_pay_code",
    "notes",
    "ticket_reference",
];

/// Render the generic CSV for a dataset and its connection mappings.
/// Returns [`PayrollError::MissingMapping`] if a worker or pay code has no
/// mapping — callers validate first and hold the run, so this is a refusal
/// rather than a fallback.
pub fn render_generic_csv(
    dataset: &PayrollDataset,
    workers: &[WorkerMapping],
    pay_codes: &[PayCodeMapping],
) -> Result<Vec<u8>, PayrollError> {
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

    let mut out = String::new();
    push_row(
        &mut out,
        &GENERIC_CSV_COLUMNS
            .iter()
            .map(|s| s.to_string())
            .collect::<Vec<_>>(),
    );

    // The dataset is already sorted deterministically; sort again by the
    // provider-facing identity would be a second ordering to keep true, so
    // keep the canonical (worker_id, started_at, entry_id) order.
    for entry in &dataset.entries {
        let provider_worker =
            *worker_map
                .get(&entry.worker_id)
                .ok_or_else(|| PayrollError::MissingMapping {
                    kind: "worker",
                    key: entry.worker_id.to_string(),
                })?;
        let provider_pay_code = *code_map.get(entry.pay_code_key.as_str()).ok_or_else(|| {
            PayrollError::MissingMapping {
                kind: "pay_code",
                key: entry.pay_code_key.clone(),
            }
        })?;
        let row = vec![
            entry.worker_id.to_string(),
            entry.display_name.clone(),
            entry.email.clone(),
            provider_worker.to_string(),
            entry.employee_status.as_str().to_string(),
            entry.entry_id.to_string(),
            entry.work_date.to_string(),
            entry.started_at.to_rfc3339(),
            entry.ended_at.to_rfc3339(),
            entry.minutes.to_string(),
            entry.billable.to_string(),
            entry.work_type.clone().unwrap_or_default(),
            entry.time_category_slug.clone().unwrap_or_default(),
            entry.time_category_label.clone().unwrap_or_default(),
            entry.pay_code_key.clone(),
            provider_pay_code.to_string(),
            entry.notes.clone().unwrap_or_default(),
            entry.reference.clone().unwrap_or_default(),
        ];
        push_row(&mut out, &row);
    }
    Ok(out.into_bytes())
}

fn push_row(out: &mut String, cols: &[String]) {
    for (i, col) in cols.iter().enumerate() {
        if i > 0 {
            out.push(',');
        }
        // One CSV cell writer across report and payroll exports: a formula
        // introducer takes a leading apostrophe, then RFC 4180 quoting runs.
        out.push_str(&core_reports::csv::cell(col));
    }
    out.push('\n');
}

/// Lowercase hex SHA-256 of the exact artifact bytes.
pub fn artifact_sha256(bytes: &[u8]) -> String {
    hex::encode(Sha256::digest(bytes))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::dataset::{assemble_dataset, EmployeeStatus, PayEntryInput};
    use crate::period::PayPeriod;
    use chrono::{NaiveDate, TimeZone as _, Utc};

    fn fixtures() -> (PayrollDataset, Vec<WorkerMapping>, Vec<PayCodeMapping>) {
        let period = PayPeriod {
            from: NaiveDate::from_ymd_opt(2026, 3, 1).unwrap(),
            to: NaiveDate::from_ymd_opt(2026, 3, 7).unwrap(),
            timezone: "America/New_York".into(),
        };
        let start = Utc.with_ymd_and_hms(2026, 3, 2, 14, 0, 0).unwrap();
        let inputs = vec![
            PayEntryInput {
                entry_id: Uuid::from_u128(1),
                worker_id: Uuid::from_u128(10),
                display_name: "Ada Lovelace".into(),
                email: "ada@example.test".into(),
                employee_status: Some(EmployeeStatus::Employee),
                started_at: start,
                ended_at: start + chrono::Duration::minutes(60),
                minutes: 60,
                billable: true,
                approval_status: "approved".into(),
                work_type: Some("remote".into()),
                time_category_slug: Some("remote".into()),
                time_category_label: Some("Remote".into()),
                notes: Some("Line one\nLine \"two\", quoted".into()),
                reference: Some("T-100".into()),
            },
            PayEntryInput {
                entry_id: Uuid::from_u128(2),
                worker_id: Uuid::from_u128(11),
                display_name: "Grace Hopper".into(),
                email: "grace@example.test".into(),
                employee_status: Some(EmployeeStatus::Contractor),
                started_at: start + chrono::Duration::minutes(60),
                ended_at: start + chrono::Duration::minutes(90),
                minutes: 30,
                billable: false,
                approval_status: "approved".into(),
                work_type: None,
                time_category_slug: None,
                time_category_label: None,
                notes: None,
                reference: None,
            },
        ];
        let dataset = assemble_dataset(&period, inputs).expect("dataset");
        let workers = vec![
            WorkerMapping {
                user_id: Uuid::from_u128(10),
                provider_worker_id: "EMP-1".into(),
                provider_display_name: Some("Ada L.".into()),
                provider_status: Some("active".into()),
                mapping_version: 1,
                updated_at: None,
            },
            WorkerMapping {
                user_id: Uuid::from_u128(11),
                provider_worker_id: "CON-2".into(),
                provider_display_name: None,
                provider_status: None,
                mapping_version: 1,
                updated_at: None,
            },
        ];
        let codes = vec![
            PayCodeMapping {
                source_key: "remote".into(),
                provider_pay_code: "PAY-REMOTE".into(),
                provider_label: None,
                mapping_version: 1,
                updated_at: None,
            },
            PayCodeMapping {
                source_key: "non_billable".into(),
                provider_pay_code: "PAY-NB".into(),
                provider_label: None,
                mapping_version: 1,
                updated_at: None,
            },
        ];
        (dataset, workers, codes)
    }

    #[test]
    fn output_is_byte_deterministic_and_hash_matches() {
        let (dataset, workers, codes) = fixtures();
        let a = render_generic_csv(&dataset, &workers, &codes).expect("csv");
        let b = render_generic_csv(&dataset, &workers, &codes).expect("csv");
        assert_eq!(a, b);
        assert_eq!(artifact_sha256(&a), artifact_sha256(&b));
        assert_eq!(artifact_sha256(&a).len(), 64);
        let text = String::from_utf8(a.clone()).expect("utf8");
        assert!(text.starts_with("worker_id,worker_name,worker_email,provider_worker_id,"));
        assert!(text.ends_with('\n'));
        assert!(!text.contains('\r'));
        // The quoted newline note stays one RFC 4180 field.
        assert!(text.contains("\"Line one\nLine \"\"two\"\", quoted\""));
        // Physical lines: header + first entry (the quoted note carries one
        // embedded newline) + second entry.
        assert_eq!(text.matches('\n').count(), 4);
        assert_eq!(text.matches("EMP-1").count(), 1);
        assert_eq!(text.matches("CON-2").count(), 1);
    }

    #[test]
    fn spreadsheet_formulas_in_notes_are_neutralised_like_report_csv() {
        let (mut dataset, workers, codes) = fixtures();
        dataset.entries[0].notes = Some("=HYPERLINK(\"http://example.test\",\"click\")".into());
        let bytes = render_generic_csv(&dataset, &workers, &codes).expect("csv");
        let text = String::from_utf8(bytes).expect("utf8");
        assert!(
            text.contains("\"'=HYPERLINK(\"\"http://example.test\"\",\"\"click\"\")\""),
            "formula cell must be quoted and prefixed: {text}"
        );
        assert!(!text.contains(",=HYPERLINK"));
    }

    #[test]
    fn missing_mapping_is_an_error_not_a_default() {
        let (dataset, workers, _codes) = fixtures();
        let err = render_generic_csv(&dataset, &workers, &[]).expect_err("no pay codes");
        assert!(matches!(
            err,
            PayrollError::MissingMapping {
                kind: "pay_code",
                ..
            }
        ));
        let err = render_generic_csv(&dataset, &[], &[]).expect_err("no workers");
        assert!(matches!(
            err,
            PayrollError::MissingMapping { kind: "worker", .. }
        ));
    }

    #[test]
    fn changing_mapping_changes_the_artifact_hash() {
        let (dataset, workers, mut codes) = fixtures();
        let before = render_generic_csv(&dataset, &workers, &codes).expect("csv");
        codes[0].provider_pay_code = "PAY-REMOTE-2".into();
        let after = render_generic_csv(&dataset, &workers, &codes).expect("csv");
        assert_ne!(artifact_sha256(&before), artifact_sha256(&after));
    }
}
