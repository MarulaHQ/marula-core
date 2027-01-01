//! ADP Workforce Now Paydata Import batch CSV provider.
//!
//! Purpose: one built-in file-artifact adapter on the payroll foundation. It
//! turns approved period totals into ADP's header-based paydata CSV
//! (`Co Code,Batch ID,File #,Pay#,Regular Hours,O/T Hours,Hours 3 Code,Hours 3
//! Amount,Hours 4 Code,Hours 4 Amount`), which an admin downloads and imports
//! through Workforce Now's Import Paydata flow.
//!
//! Boundary: Marula exports APPROVED TIME only. It does not calculate pay,
//! rates, deductions, taxes or net pay, and this adapter opens no socket and
//! stores no ADP credential. Acceptance is the operator's Workforce Now import
//! result, not a provider reference on the run.
//!
//! Determinism: rows are grouped by ADP File # and uppercase earning code,
//! converted from whole minutes to decimal hours with integer arithmetic
//! rounded half-up to 0.01, sorted by File # byte order and emitted through the
//! shared CSV cell writer. The same dataset and mappings always produce the
//! same bytes and SHA-256.

use crate::routes::payroll_plugin::{
    ProviderDescriptor, ProviderSettingField, ProviderSettingFormat,
};
use async_trait::async_trait;
use chrono::Datelike;
use core_domain::entities::plugins::{SurfacePayrollHandoff, SurfacePayrollWorkerIdFormat};
use core_payroll::{
    artifact_sha256, ArtifactRequest, ConnectionTestResult, GeneratedArtifact, HandoffMode,
    MappingValidationRequest, MappingValidationResult, PayCodeMapping, PayrollDataset,
    PayrollError, PayrollProvider, ProviderCapabilities, ProviderContext, ProviderError,
    ProviderStatus, SubmissionReceipt, SubmissionRequest, WorkerMapping,
};
use serde_json::{Map, Value};
use std::collections::BTreeMap;
use std::sync::Arc;
use uuid::Uuid;

/// Provider key stored on ADP payroll connections.
pub const PROVIDER_KEY: &str = "adp";
/// Display name shared by the descriptor and the provider implementation.
const DISPLAY_NAME: &str = "ADP Workforce Now (Paydata file)";
/// Maximum length of an ADP File # (associate file number).
pub const MAX_FILE_NUMBER_LEN: usize = 32;
/// Maximum length of an ADP earning/hours code.
pub const MAX_PAY_CODE_LEN: usize = 20;
/// Maximum data rows accepted in one paydata artifact (excluding the header).
pub const MAX_ADP_ROWS: usize = 5_000;
/// Maximum artifact size in bytes (the whole CSV file including the header).
pub const MAX_ADP_BYTES: usize = 4 * 1024 * 1024;
/// Maximum itemised mapping issues returned before a summary issue is added.
pub const MAX_VALIDATION_ISSUES: usize = 100;

/// Fixed header cells, in the exact column order ADP paydata import expects.
const HEADER_CELLS: [&str; 10] = [
    "Co Code",
    "Batch ID",
    "File #",
    "Pay#",
    "Regular Hours",
    "O/T Hours",
    "Hours 3 Code",
    "Hours 3 Amount",
    "Hours 4 Code",
    "Hours 4 Amount",
];

/// Column names that must never be used as an earning code in an hours slot.
const STRUCTURAL_COLUMNS: [&str; 11] = [
    "CO CODE",
    "BATCH ID",
    "FILE #",
    "PAY#",
    "REGULAR HOURS",
    "O/T HOURS",
    "HOURS 3 CODE",
    "HOURS 3 AMOUNT",
    "HOURS 4 CODE",
    "HOURS 4 AMOUNT",
    "TEMP RATE",
];

/// Descriptor for the provider catalogue: one built-in, file-only ADP surface
/// with non-secret company settings and free-text account earning codes.
pub fn descriptor() -> ProviderDescriptor {
    ProviderDescriptor {
        key: PROVIDER_KEY.into(),
        display_name: DISPLAY_NAME.into(),
        description: "Downloadable ADP Workforce Now Paydata Import batch CSV with approved hours per worker and ADP earning code. No ADP credentials and no network call.".into(),
        setup_guidance: "Enter your 3-character Workforce Now company code. Batch ID defaults to the period end date (YYMMDD) and Pay# defaults to 1. Map each worker to the ADP File # from Workforce Now and each Marula pay code to R (regular), O (overtime) or an account earning code. Generate the run, download the CSV and import it in Workforce Now.".into(),
        worker_identifier_label: "ADP File #".into(),
        worker_identifier_hint: "The ADP payroll file number (associate file number) for this worker in Workforce Now. Keep leading zeros, for example 000104. Use 1-32 ASCII letters, digits, '-' or '_'.".into(),
        pay_code_hint: "Map each Marula pay code to the ADP earning or hours code. R fills Regular Hours and O fills O/T Hours; any other 1-20 character ASCII code fills the Hours 3/Hours 4 columns in sorted order.".into(),
        handoff_mode: SurfacePayrollHandoff::FileArtifact,
        supports_connection_test: true,
        supports_mapping_validation: true,
        supports_status_reconciliation: false,
        supports_worker_refresh: false,
        secret_fields: Vec::new(),
        settings_fields: vec![
            ProviderSettingField {
                key: "company_code".into(),
                label: "Company code".into(),
                hint: "3-character ADP Workforce Now company code (Co Code), normalized uppercase.".into(),
                required: true,
                default: None,
                format: ProviderSettingFormat::Alphanumeric,
                min_len: 3,
                max_len: 3,
                uppercase: true,
            },
            ProviderSettingField {
                key: "batch_id".into(),
                label: "Batch ID".into(),
                hint: "Optional 1-6 ASCII letters or digits. Leave blank to use the period end date as YYMMDD.".into(),
                required: false,
                default: None,
                format: ProviderSettingFormat::Alphanumeric,
                min_len: 1,
                max_len: 6,
                uppercase: false,
            },
            ProviderSettingField {
                key: "pay_number".into(),
                label: "Pay number".into(),
                hint: "Optional 1-2 digit pay number. Defaults to 1.".into(),
                required: false,
                default: Some("1".into()),
                format: ProviderSettingFormat::Digits,
                min_len: 1,
                max_len: 2,
                uppercase: false,
            },
        ],
        pay_types: Vec::new(),
        worker_identifier_format: SurfacePayrollWorkerIdFormat::Text,
        bundled: true,
        plugin_entry_key: None,
    }
}

/// Build the built-in ADP provider handle.
pub fn provider() -> Arc<dyn PayrollProvider> {
    Arc::new(AdpPaydataProvider::new())
}

/// Local-only ADP Workforce Now Paydata file adapter.
#[derive(Debug, Default, Clone, Copy)]
pub struct AdpPaydataProvider;

impl AdpPaydataProvider {
    pub fn new() -> Self {
        Self
    }
}

/// Validates an ADP File # value (associate file number). Leading zeros are
/// preserved; the value is never parsed as a number. Formula introducers,
/// separators, whitespace inside the value, control characters and non-ASCII
/// text are refused.
pub fn validate_file_number(value: &str) -> Result<(), String> {
    let trimmed = value.trim();
    if trimmed.is_empty() {
        return Err("ADP File # must not be empty".into());
    }
    if trimmed.chars().any(|c| c.is_control() || c == ',') {
        return Err("ADP File # must not contain control characters or commas".into());
    }
    if trimmed.chars().count() > MAX_FILE_NUMBER_LEN {
        return Err(format!(
            "ADP File # must be at most {MAX_FILE_NUMBER_LEN} characters"
        ));
    }
    if matches!(trimmed.chars().next(), Some('=' | '+' | '@' | '-')) {
        return Err(
            "ADP File # must not start with a formula introducer ('=', '+', '@' or '-')".into(),
        );
    }
    if !trimmed
        .chars()
        .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_')
    {
        return Err(
            "ADP File # must contain ASCII letters, digits, '-' or '_' only (no whitespace)".into(),
        );
    }
    Ok(())
}

/// Validates an ADP earning/hours code. Codes are free text because each ADP
/// company configures its own code list, but they must fit a CSV hours slot:
/// bounded ASCII letters, digits, `_` or `-`, never a structural column name,
/// and never a formula introducer.
pub fn validate_pay_code(value: &str) -> Result<(), String> {
    let trimmed = value.trim();
    if trimmed.is_empty() {
        return Err("ADP earning code must not be empty".into());
    }
    if trimmed.chars().any(|c| c.is_control() || c == ',') {
        return Err("ADP earning code must not contain control characters or commas".into());
    }
    if trimmed.chars().count() > MAX_PAY_CODE_LEN {
        return Err(format!(
            "ADP earning code must be at most {MAX_PAY_CODE_LEN} characters"
        ));
    }
    if matches!(trimmed.chars().next(), Some('=' | '+' | '@' | '-')) {
        return Err(
            "ADP earning code must not start with a formula introducer ('=', '+', '@' or '-')"
                .into(),
        );
    }
    let upper = trimmed.to_ascii_uppercase();
    if STRUCTURAL_COLUMNS
        .iter()
        .any(|column| *column == upper.as_str())
    {
        return Err(format!(
            "ADP earning code {trimmed:?} matches a structural CSV column name"
        ));
    }
    if !trimmed
        .chars()
        .all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '-')
    {
        return Err(
            "ADP earning code must contain ASCII letters, digits, '_' or '-' only (no whitespace)"
                .into(),
        );
    }
    Ok(())
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct AdpSettings {
    company_code: String,
    batch_id: Option<String>,
    pay_number: String,
}

fn parse_settings(settings: &Value) -> Result<AdpSettings, String> {
    let object: &Map<String, Value> = settings.as_object().ok_or_else(|| {
        "ADP settings must be a JSON object of non-secret configuration".to_string()
    })?;
    let mut unknown: Vec<&str> = object
        .keys()
        .map(String::as_str)
        .filter(|key| !matches!(*key, "company_code" | "batch_id" | "pay_number"))
        .collect();
    unknown.sort_unstable();
    if let Some(key) = unknown.first() {
        return Err(format!(
            "unknown setting {key:?}; allowed settings: company_code, batch_id, pay_number"
        ));
    }
    let company_code = match setting_string(object, "company_code")? {
        Some(value) if !value.is_empty() => normalize_company_code(&value)?,
        _ => return Err("company_code is required (the 3-character ADP company code)".into()),
    };
    let batch_id = match setting_string(object, "batch_id")? {
        Some(value) if !value.is_empty() => Some(normalize_batch_id(&value)?),
        _ => None,
    };
    let pay_number = match setting_string(object, "pay_number")? {
        Some(value) if !value.is_empty() => normalize_pay_number(&value)?,
        _ => "1".to_string(),
    };
    Ok(AdpSettings {
        company_code,
        batch_id,
        pay_number,
    })
}

fn setting_string(object: &Map<String, Value>, key: &str) -> Result<Option<String>, String> {
    match object.get(key) {
        None => Ok(None),
        Some(Value::String(value)) => Ok(Some(value.trim().to_string())),
        Some(_) => Err(format!("setting {key:?} must be a string")),
    }
}

fn reject_control_or_comma(field: &str, value: &str) -> Result<(), String> {
    if value.chars().any(|c| c.is_control() || c == ',') {
        return Err(format!(
            "{field} must not contain control characters or commas"
        ));
    }
    Ok(())
}

fn normalize_company_code(value: &str) -> Result<String, String> {
    reject_control_or_comma("company_code", value)?;
    if value.chars().count() != 3 || !value.chars().all(|c| c.is_ascii_alphanumeric()) {
        return Err("company_code must be exactly 3 ASCII letters or digits".into());
    }
    Ok(value.to_ascii_uppercase())
}

fn normalize_batch_id(value: &str) -> Result<String, String> {
    reject_control_or_comma("batch_id", value)?;
    let len = value.chars().count();
    if !(1..=6).contains(&len) || !value.chars().all(|c| c.is_ascii_alphanumeric()) {
        return Err("batch_id must be 1-6 ASCII letters or digits".into());
    }
    Ok(value.to_string())
}

fn normalize_pay_number(value: &str) -> Result<String, String> {
    reject_control_or_comma("pay_number", value)?;
    let len = value.chars().count();
    if !(1..=2).contains(&len) || !value.chars().all(|c| c.is_ascii_digit()) {
        return Err("pay_number must be 1-2 ASCII digits".into());
    }
    Ok(value.to_string())
}

fn worker_issues(workers: &[WorkerMapping]) -> Vec<String> {
    let mut issues = Vec::new();
    let mut seen: BTreeMap<String, Vec<Uuid>> = BTreeMap::new();
    for worker in workers {
        let value = worker.provider_worker_id.trim();
        match validate_file_number(value) {
            Ok(()) => seen
                .entry(value.to_string())
                .or_default()
                .push(worker.user_id),
            Err(err) => issues.push(format!(
                "worker {} has invalid ADP File # {:?}: {}",
                worker.user_id, worker.provider_worker_id, err
            )),
        }
    }
    for (file_number, users) in seen {
        if users.len() > 1 {
            let names = users
                .iter()
                .map(|user| user.to_string())
                .collect::<Vec<_>>()
                .join(", ");
            issues.push(format!(
                "ADP File # {file_number:?} is assigned to multiple workers: {names}"
            ));
        }
    }
    issues
}

fn pay_code_issues(pay_codes: &[PayCodeMapping]) -> Vec<String> {
    let mut issues = Vec::new();
    for code in pay_codes {
        if let Err(err) = validate_pay_code(&code.provider_pay_code) {
            issues.push(format!(
                "pay code `{}` has invalid ADP earning code {:?}: {}",
                code.source_key, code.provider_pay_code, err
            ));
        }
    }
    issues
}

fn capped_result(mut issues: Vec<String>) -> MappingValidationResult {
    let ok = issues.is_empty();
    let total = issues.len();
    if total > MAX_VALIDATION_ISSUES {
        issues.truncate(MAX_VALIDATION_ISSUES);
        let remaining = total - MAX_VALIDATION_ISSUES;
        issues.push(format!(
            "issue list truncated at {MAX_VALIDATION_ISSUES} items; {remaining} more issue(s) not listed — fix the listed mappings and validate again"
        ));
    }
    MappingValidationResult { ok, issues }
}

fn default_batch_id(dataset: &PayrollDataset) -> String {
    let end = dataset.period.to;
    format!(
        "{:02}{:02}{:02}",
        end.year().rem_euclid(100),
        end.month(),
        end.day()
    )
}

/// Render the deterministic ADP Workforce Now paydata CSV.
///
/// `settings` is the connection's non-secret settings object (`company_code`,
/// optional `batch_id`, optional `pay_number`). The function validates the
/// settings and every worker/pay-code mapping before emitting any row, so a
/// bad mapping is refused rather than skipped or defaulted.
pub fn render_adp_paydata(
    dataset: &PayrollDataset,
    workers: &[WorkerMapping],
    pay_codes: &[PayCodeMapping],
    settings: &Value,
) -> Result<Vec<u8>, PayrollError> {
    let parsed = parse_settings(settings).map_err(PayrollError::Validation)?;
    render_with_settings(
        dataset,
        workers,
        pay_codes,
        &parsed,
        MAX_ADP_ROWS,
        MAX_ADP_BYTES,
    )
}

fn render_with_settings(
    dataset: &PayrollDataset,
    workers: &[WorkerMapping],
    pay_codes: &[PayCodeMapping],
    settings: &AdpSettings,
    max_rows: usize,
    max_bytes: usize,
) -> Result<Vec<u8>, PayrollError> {
    let mut issues = worker_issues(workers);
    issues.extend(pay_code_issues(pay_codes));
    let validation = capped_result(issues);
    if !validation.ok {
        return Err(PayrollError::Validation(format!(
            "ADP mapping validation failed: {}",
            validation.issues.join("; ")
        )));
    }

    let worker_map: BTreeMap<Uuid, String> = workers
        .iter()
        .map(|worker| (worker.user_id, worker.provider_worker_id.trim().to_string()))
        .collect();
    let code_map: BTreeMap<&str, String> = pay_codes
        .iter()
        .map(|code| {
            (
                code.source_key.as_str(),
                code.provider_pay_code.trim().to_ascii_uppercase(),
            )
        })
        .collect();

    let batch_id = settings
        .batch_id
        .clone()
        .unwrap_or_else(|| default_batch_id(dataset));

    let mut totals: BTreeMap<String, BTreeMap<String, i128>> = BTreeMap::new();
    for entry in &dataset.entries {
        let file_number =
            worker_map
                .get(&entry.worker_id)
                .ok_or_else(|| PayrollError::MissingMapping {
                    kind: "worker",
                    key: entry.worker_id.to_string(),
                })?;
        let code = code_map.get(entry.pay_code_key.as_str()).ok_or_else(|| {
            PayrollError::MissingMapping {
                kind: "pay_code",
                key: entry.pay_code_key.clone(),
            }
        })?;
        let worker_total = totals.entry(file_number.to_string()).or_default();
        *worker_total.entry(code.to_string()).or_insert(0) += i128::from(entry.minutes);
    }

    let mut out = String::new();
    let header: Vec<String> = HEADER_CELLS
        .iter()
        .map(|column| (*column).to_string())
        .collect();
    push_row(&mut out, &header);
    if out.len() > max_bytes {
        return Err(over_size_error(max_bytes));
    }
    let mut data_rows: usize = 0;

    for (file_number, codes) in &totals {
        let regular = positive_total(codes.get("R").copied());
        let overtime = positive_total(codes.get("O").copied());
        let others: Vec<(String, i128)> = codes
            .iter()
            .filter(|(code, minutes)| **minutes > 0 && code.as_str() != "R" && code.as_str() != "O")
            .map(|(code, minutes)| (code.to_string(), *minutes))
            .collect();
        if regular.is_none() && overtime.is_none() && others.is_empty() {
            continue;
        }

        let base = vec![
            settings.company_code.clone(),
            batch_id.clone(),
            file_number.to_string(),
            settings.pay_number.clone(),
        ];
        let first_row = build_row(
            &base,
            regular.map(format_hours),
            overtime.map(format_hours),
            others
                .first()
                .map(|(code, minutes)| (code.to_string(), format_hours(*minutes))),
            others
                .get(1)
                .map(|(code, minutes)| (code.to_string(), format_hours(*minutes))),
        );
        push_row_checked(&mut out, &first_row, &mut data_rows, max_rows, max_bytes)?;

        let rest: &[(String, i128)] = if others.len() > 2 { &others[2..] } else { &[] };
        for chunk in rest.chunks(2) {
            let third = chunk
                .first()
                .map(|(code, minutes)| (code.to_string(), format_hours(*minutes)));
            let fourth = chunk
                .get(1)
                .map(|(code, minutes)| (code.to_string(), format_hours(*minutes)));
            let row = build_row(&base, None, None, third, fourth);
            push_row_checked(&mut out, &row, &mut data_rows, max_rows, max_bytes)?;
        }
    }

    Ok(out.into_bytes())
}

fn over_size_error(max_bytes: usize) -> PayrollError {
    PayrollError::Validation(format!(
        "ADP paydata file exceeds the {max_bytes} byte limit"
    ))
}

fn positive_total(minutes: Option<i128>) -> Option<i128> {
    minutes.filter(|value| *value > 0)
}

/// Rounds whole minutes to hundredths of an hour, half-up, using integer
/// arithmetic only: `(minutes * 100 + 30) / 60`. Formats with two decimals.
fn format_hours(minutes: i128) -> String {
    let hundredths = (minutes * 100 + 30) / 60;
    format!("{}.{:02}", hundredths / 100, hundredths % 100)
}

fn build_row(
    base: &[String],
    regular: Option<String>,
    overtime: Option<String>,
    third: Option<(String, String)>,
    fourth: Option<(String, String)>,
) -> Vec<String> {
    let mut row = Vec::with_capacity(10);
    row.extend(base.iter().cloned());
    row.push(regular.unwrap_or_default());
    row.push(overtime.unwrap_or_default());
    let (third_code, third_amount) = third.unwrap_or_default();
    row.push(third_code);
    row.push(third_amount);
    let (fourth_code, fourth_amount) = fourth.unwrap_or_default();
    row.push(fourth_code);
    row.push(fourth_amount);
    row
}

fn push_row_checked(
    out: &mut String,
    cells: &[String],
    data_rows: &mut usize,
    max_rows: usize,
    max_bytes: usize,
) -> Result<(), PayrollError> {
    if *data_rows >= max_rows {
        return Err(PayrollError::Validation(format!(
            "ADP paydata file exceeds the {max_rows} row limit"
        )));
    }
    push_row(out, cells);
    *data_rows += 1;
    if out.len() > max_bytes {
        return Err(over_size_error(max_bytes));
    }
    Ok(())
}

fn push_row(out: &mut String, cells: &[String]) {
    for (index, cell) in cells.iter().enumerate() {
        if index > 0 {
            out.push(',');
        }
        out.push_str(&core_reports::csv::cell(cell));
    }
    out.push('\n');
}

#[async_trait]
impl PayrollProvider for AdpPaydataProvider {
    fn key(&self) -> &str {
        PROVIDER_KEY
    }

    fn display_name(&self) -> &str {
        DISPLAY_NAME
    }

    fn capabilities(&self) -> ProviderCapabilities {
        ProviderCapabilities {
            handoff: HandoffMode::FileArtifact,
            supports_connection_test: true,
            supports_mapping_validation: true,
            supports_status_reconciliation: false,
            supports_worker_refresh: false,
        }
    }

    async fn test_connection(
        &self,
        ctx: &ProviderContext,
    ) -> Result<ConnectionTestResult, ProviderError> {
        if !ctx.credentials.field_names().is_empty() {
            return Err(ProviderError::Configuration {
                detail: format!(
                    "{DISPLAY_NAME} is a file-only provider and accepts no stored credentials"
                ),
            });
        }
        parse_settings(&ctx.settings).map_err(|err| ProviderError::Configuration {
            detail: format!("ADP settings are invalid: {err}"),
        })?;
        Ok(ConnectionTestResult {
            ok: true,
            detail: format!(
                "{DISPLAY_NAME} settings are valid. This was a local configuration check: no network call was made to ADP, and ADP accepts the file only when an admin imports it in Workforce Now."
            ),
            account: None,
        })
    }

    async fn validate_mappings(
        &self,
        ctx: &ProviderContext,
        req: &MappingValidationRequest,
    ) -> Result<MappingValidationResult, ProviderError> {
        let mut issues = Vec::new();
        if let Err(err) = parse_settings(&ctx.settings) {
            issues.push(format!("ADP settings: {err}"));
        }
        issues.extend(worker_issues(&req.workers));
        issues.extend(pay_code_issues(&req.pay_codes));
        Ok(capped_result(issues))
    }

    async fn generate_artifact(
        &self,
        ctx: &ProviderContext,
        req: &ArtifactRequest<'_>,
    ) -> Result<GeneratedArtifact, ProviderError> {
        let settings = parse_settings(&ctx.settings).map_err(|err| ProviderError::Validation {
            detail: Some(format!("ADP settings are invalid: {err}")),
        })?;
        let filename = format!("PR{}EPI.csv", settings.company_code);
        // Rendering validates every mapping and aggregates the full dataset
        // synchronously; keep that CPU work off the async runtime worker.
        let dataset = req.dataset.clone();
        let workers = req.workers.to_vec();
        let pay_codes = req.pay_codes.to_vec();
        let bytes = tokio::task::spawn_blocking(move || {
            render_with_settings(
                &dataset,
                &workers,
                &pay_codes,
                &settings,
                MAX_ADP_ROWS,
                MAX_ADP_BYTES,
            )
        })
        .await
        .map_err(|err| ProviderError::Unavailable {
            detail: Some(format!("ADP CSV rendering task failed: {err}")),
        })?
        .map_err(|err| ProviderError::Validation {
            detail: Some(err.to_string()),
        })?;
        let sha256 = artifact_sha256(&bytes);
        Ok(GeneratedArtifact {
            filename,
            content_type: "text/csv; charset=utf-8".into(),
            bytes,
            sha256,
        })
    }

    async fn submit(
        &self,
        _ctx: &ProviderContext,
        _req: &SubmissionRequest<'_>,
    ) -> Result<SubmissionReceipt, ProviderError> {
        Err(ProviderError::Configuration {
            detail: format!(
                "{DISPLAY_NAME} is file-only: download the generated paydata CSV and import it in Workforce Now; Marula does not submit to an ADP API"
            ),
        })
    }

    async fn fetch_status(
        &self,
        _ctx: &ProviderContext,
        _provider_reference: &str,
    ) -> Result<ProviderStatus, ProviderError> {
        Err(ProviderError::Configuration {
            detail: format!(
                "{DISPLAY_NAME} has no provider-side status or reference: confirm the import result in Workforce Now"
            ),
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::routes::payroll_plugin::validate_provider_settings;
    use chrono::{DateTime, NaiveDate, TimeZone as _, Utc};
    use core_payroll::dataset::PayEntryInput;
    use core_payroll::{assemble_dataset, EmployeeStatus, PayPeriod, ProviderContextCreds};
    use serde_json::json;

    const GOLDEN_FIXTURE: &str = include_str!(concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/tests/fixtures/payroll/adp-paydata.csv"
    ));
    const GOLDEN_SHA256: &str = "325dac08e901f861faea325ce4043a6fdcfffe07a4a42d5a586c069d3d29c0f7";

    fn date(year: i32, month: u32, day: u32) -> NaiveDate {
        NaiveDate::from_ymd_opt(year, month, day).expect("valid date")
    }

    fn period_ending(to: NaiveDate) -> PayPeriod {
        PayPeriod {
            from: to - chrono::Duration::days(6),
            to,
            timezone: "UTC".into(),
        }
    }

    fn period() -> PayPeriod {
        period_ending(date(2026, 3, 7))
    }

    fn day_start() -> DateTime<Utc> {
        Utc.with_ymd_and_hms(2026, 3, 2, 9, 0, 0)
            .single()
            .expect("instant")
    }

    fn entry_input(
        id: u128,
        worker: u128,
        work_type: &str,
        minutes: i64,
        status: &str,
        started: DateTime<Utc>,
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
            work_type: Some(work_type.into()),
            time_category_slug: Some(work_type.into()),
            time_category_label: None,
            notes: None,
            reference: None,
        }
    }

    fn worker(user_id: u128, file_number: &str) -> WorkerMapping {
        WorkerMapping {
            user_id: Uuid::from_u128(user_id),
            provider_worker_id: file_number.into(),
            provider_display_name: None,
            provider_status: None,
            mapping_version: 1,
            updated_at: None,
        }
    }

    fn code(source_key: &str, pay_code: &str) -> PayCodeMapping {
        PayCodeMapping {
            source_key: source_key.into(),
            provider_pay_code: pay_code.into(),
            provider_label: None,
            mapping_version: 1,
            updated_at: None,
        }
    }

    fn golden_dataset() -> PayrollDataset {
        let start = day_start();
        let entries = vec![
            // Worker 10, file # 000104: two regular entries sum to 450 min (7.50).
            entry_input(1, 10, "r", 300, "approved", start),
            entry_input(
                2,
                10,
                "r",
                150,
                "approved",
                start + chrono::Duration::minutes(10),
            ),
            entry_input(3, 10, "o", 30, "approved", start),
            entry_input(4, 10, "shift", 90, "approved", start),
            entry_input(5, 10, "training", 20, "approved", start),
            entry_input(6, 10, "travel", 45, "approved", start),
            entry_input(7, 10, "zero", 0, "approved", start),
            // Worker 11, file # A-77: lowercase codes normalize uppercase.
            entry_input(8, 11, "r", 480, "approved", start),
            entry_input(9, 11, "o", 15, "approved", start),
            entry_input(10, 11, "incent", 1, "approved", start),
            entry_input(11, 11, "pto", 8, "approved", start),
            // Draft time never reaches the artifact.
            entry_input(12, 10, "r", 120, "draft", start),
        ];
        assemble_dataset(&period(), entries).expect("dataset")
    }

    fn golden_workers() -> Vec<WorkerMapping> {
        vec![worker(10, "000104"), worker(11, "A-77")]
    }

    fn golden_codes() -> Vec<PayCodeMapping> {
        vec![
            code("r", "r"),
            code("o", "o"),
            code("shift", "shift"),
            code("training", "training"),
            code("travel", "travel"),
            code("zero", "zero"),
            code("incent", "incent"),
            code("pto", "pto"),
        ]
    }

    fn test_ctx(settings: Value) -> ProviderContext {
        ProviderContext {
            connection_id: Uuid::from_u128(1),
            provider_key: PROVIDER_KEY.into(),
            base_url: None,
            settings,
            credentials: ProviderContextCreds::default(),
        }
    }

    fn parse_rows(bytes: &[u8]) -> Vec<Vec<String>> {
        let text = String::from_utf8(bytes.to_vec()).expect("utf8");
        text.lines()
            .map(|line| line.split(',').map(str::to_string).collect())
            .collect()
    }

    #[test]
    fn descriptor_declares_file_artifact_provider_and_settings_metadata() {
        let descriptor = descriptor();
        assert_eq!(descriptor.key, "adp");
        assert_eq!(descriptor.display_name, "ADP Workforce Now (Paydata file)");
        assert_eq!(descriptor.handoff_mode, SurfacePayrollHandoff::FileArtifact);
        assert!(descriptor.supports_connection_test);
        assert!(descriptor.supports_mapping_validation);
        assert!(!descriptor.supports_status_reconciliation);
        assert!(!descriptor.supports_worker_refresh);
        assert!(descriptor.secret_fields.is_empty());
        assert!(descriptor.pay_types.is_empty());
        assert_eq!(descriptor.worker_identifier_label, "ADP File #");
        assert!(descriptor
            .worker_identifier_hint
            .to_lowercase()
            .contains("leading zeros"));
        assert!(descriptor.pay_code_hint.contains("Regular Hours"));
        assert!(matches!(
            descriptor.worker_identifier_format,
            SurfacePayrollWorkerIdFormat::Text
        ));
        assert!(descriptor.bundled);
        assert!(descriptor.plugin_entry_key.is_none());

        let keys: Vec<&str> = descriptor
            .settings_fields
            .iter()
            .map(|field| field.key.as_str())
            .collect();
        assert_eq!(keys, ["company_code", "batch_id", "pay_number"]);

        let company = &descriptor.settings_fields[0];
        assert!(company.required);
        assert_eq!(company.format, ProviderSettingFormat::Alphanumeric);
        assert_eq!((company.min_len, company.max_len), (3, 3));
        assert!(company.uppercase);
        assert!(company.default.is_none());

        let batch = &descriptor.settings_fields[1];
        assert!(!batch.required);
        assert_eq!(batch.format, ProviderSettingFormat::Alphanumeric);
        assert_eq!((batch.min_len, batch.max_len), (1, 6));
        assert!(!batch.uppercase);
        assert!(batch.default.is_none());

        let pay = &descriptor.settings_fields[2];
        assert!(!pay.required);
        assert_eq!(pay.format, ProviderSettingFormat::Digits);
        assert_eq!((pay.min_len, pay.max_len), (1, 2));
        assert!(!pay.uppercase);
        assert_eq!(pay.default.as_deref(), Some("1"));

        let normalized = validate_provider_settings(
            &descriptor,
            &json!({ "company_code": " ab1 ", "batch_id": "pb01", "pay_number": "2" }),
        )
        .expect("valid settings");
        assert_eq!(
            normalized,
            json!({ "company_code": "AB1", "batch_id": "pb01", "pay_number": "2" })
        );
        let defaults = validate_provider_settings(&descriptor, &json!({ "company_code": "ab1" }))
            .expect("defaults");
        assert_eq!(
            defaults,
            json!({ "company_code": "AB1", "pay_number": "1" })
        );
        let missing =
            validate_provider_settings(&descriptor, &json!({})).expect_err("missing company code");
        assert!(missing.to_string().contains("company_code"));
    }

    #[test]
    fn settings_parse_normalizes_defaults_and_rejects_bad_values() {
        assert_eq!(
            parse_settings(&json!({ "company_code": " ab1 " })).expect("valid"),
            AdpSettings {
                company_code: "AB1".into(),
                batch_id: None,
                pay_number: "1".into(),
            }
        );
        assert_eq!(
            parse_settings(&json!({
                "company_code": "AB1",
                "batch_id": " pb01 ",
                "pay_number": "02"
            }))
            .expect("valid"),
            AdpSettings {
                company_code: "AB1".into(),
                batch_id: Some("pb01".into()),
                pay_number: "02".into(),
            }
        );
        let invalid = [
            json!({}),
            json!({ "company_code": "AB" }),
            json!({ "company_code": "ABCD" }),
            json!({ "company_code": "A B" }),
            json!({ "company_code": "A,B" }),
            json!({ "company_code": "A\u{0007}B" }),
            json!({ "company_code": "AB!" }),
            json!({ "company_code": "AB1", "batch_id": "1234567" }),
            json!({ "company_code": "AB1", "batch_id": "A-B" }),
            json!({ "company_code": "AB1", "batch_id": ",," }),
            json!({ "company_code": "AB1", "batch_id": "\u{0000}" }),
            json!({ "company_code": "AB1", "pay_number": "123" }),
            json!({ "company_code": "AB1", "pay_number": "A1" }),
            json!({ "company_code": "AB1", "pay_number": "1,2" }),
            json!({ "company_code": "AB1", "unknown": "x" }),
            json!({ "company_code": 123 }),
            json!([]),
        ];
        for settings in invalid {
            assert!(
                parse_settings(&settings).is_err(),
                "expected invalid settings: {settings}"
            );
        }
        let unknown = parse_settings(&json!({ "company_code": "AB1", "secret": "ghp_x" }))
            .expect_err("unknown key");
        assert!(unknown.contains("unknown setting") && unknown.contains("secret"));
        assert!(!unknown.contains("ghp_x"));
    }

    #[test]
    fn file_number_validation_preserves_leading_zeros_and_refuses_unsafe_values() {
        for valid in ["000104", " 000104 ", "A-77_1", "EMPLOYEE"] {
            assert!(validate_file_number(valid).is_ok(), "valid: {valid:?}");
        }
        let too_long = "1".repeat(MAX_FILE_NUMBER_LEN + 1);
        for bad in [
            "",
            "   ",
            "-100",
            "=1+1",
            "+1",
            "@cmd",
            "A B",
            "A,B",
            "A\nB",
            "A\tB",
            "é",
            too_long.as_str(),
        ] {
            assert!(validate_file_number(bad).is_err(), "invalid: {bad:?}");
        }
    }

    #[test]
    fn pay_code_validation_refuses_structural_columns_formula_introducers_and_bad_shapes() {
        for valid in ["r", "O", "SHIFT", "PTO-1", "SICK_2026"] {
            assert!(validate_pay_code(valid).is_ok(), "valid: {valid:?}");
        }
        assert!(validate_pay_code(&"A".repeat(MAX_PAY_CODE_LEN)).is_ok());
        let too_long = "A".repeat(MAX_PAY_CODE_LEN + 1);
        for structural in [
            "Co Code",
            "Batch ID",
            "File #",
            "Pay#",
            "Regular Hours",
            "O/T Hours",
            "Hours 3 Code",
            "Hours 3 Amount",
            "Hours 4 Code",
            "Hours 4 Amount",
            "Temp Rate",
            "regular hours",
            "TEMP RATE",
        ] {
            let err = validate_pay_code(structural).expect_err("structural refused");
            assert!(err.contains("structural"), "{structural}: {err}");
        }
        let err = validate_pay_code("=SUM(A1)").expect_err("formula refused");
        assert!(err.contains("formula introducer"), "{err}");
        for bad in [
            "",
            "   ",
            "-OT",
            "+A",
            "@X",
            "A B",
            "A,B",
            "A\nB",
            "A\tB",
            "é",
            "A.B",
            "A/B",
            too_long.as_str(),
        ] {
            assert!(validate_pay_code(bad).is_err(), "invalid: {bad:?}");
        }
    }

    #[test]
    fn every_cell_passes_through_the_shared_csv_cell_writer() {
        let mut out = String::new();
        let cells: Vec<String> = vec![
            "=1+1".into(),
            "plain".into(),
            "a,b".into(),
            "\"quoted\"".into(),
        ];
        push_row(&mut out, &cells);
        assert_eq!(out, "'=1+1,plain,\"a,b\",\"\"\"quoted\"\"\"\n");
        // The builder refuses formula introducers before a cell can hold one.
        assert!(validate_file_number("=1+1").is_err());
        assert!(validate_file_number("-1+2").is_err());
        assert!(validate_pay_code("=SUM(A1)").is_err());
        assert!(validate_pay_code("-A").is_err());
    }

    #[test]
    fn golden_fixture_matches_builder_bytes_and_hash() {
        let bytes = render_adp_paydata(
            &golden_dataset(),
            &golden_workers(),
            &golden_codes(),
            &json!({ "company_code": "ab1" }),
        )
        .expect("render");
        assert_eq!(bytes, GOLDEN_FIXTURE.as_bytes());
        assert_eq!(artifact_sha256(&bytes), GOLDEN_SHA256);
        assert_eq!(artifact_sha256(GOLDEN_FIXTURE.as_bytes()), GOLDEN_SHA256);
        let text = String::from_utf8(bytes.clone()).expect("utf8");
        assert!(text.starts_with(
            "Co Code,Batch ID,File #,Pay#,Regular Hours,O/T Hours,Hours 3 Code,Hours 3 Amount,Hours 4 Code,Hours 4 Amount\n"
        ));
        assert!(text.ends_with('\n'));
        assert!(!text.contains('\r'));
        assert!(!text.starts_with('\u{feff}'));
        // Leading zeros survive in the output bytes.
        assert!(bytes
            .windows(b"000104".len())
            .any(|window| window == &b"000104"[..]));
        // A zero-minute code and the draft entry never appear.
        assert!(!text.contains("ZERO"));
        assert!(!text.contains("9.50"));
    }

    #[test]
    fn builder_output_is_deterministic_and_carries_explicit_settings() {
        let dataset = golden_dataset();
        let workers = golden_workers();
        let codes = golden_codes();
        let settings = json!({
            "company_code": "ab1",
            "batch_id": "pb01",
            "pay_number": "2"
        });
        let first = render_adp_paydata(&dataset, &workers, &codes, &settings).expect("first");
        let second = render_adp_paydata(&dataset, &workers, &codes, &settings).expect("second");
        assert_eq!(first, second);
        assert_eq!(artifact_sha256(&first), artifact_sha256(&second));
        let rows = parse_rows(&first);
        assert_eq!(
            rows[0],
            HEADER_CELLS
                .iter()
                .map(|c| c.to_string())
                .collect::<Vec<_>>()
        );
        for row in rows.iter().skip(1) {
            assert_eq!(row.len(), 10);
            assert_eq!(row[0], "AB1");
            assert_eq!(row[1], "pb01");
        }
        // Explicit batch id and pay number replace the defaults.
        assert_eq!(rows[1][2], "000104");
        assert_eq!(rows[1][3], "2");
        assert_eq!(rows[1][4], "7.50");
        assert_eq!(rows[1][5], "0.50");
        assert_eq!(rows[1][6], "SHIFT");
        assert_eq!(rows[1][7], "1.50");
        assert_eq!(rows[1][8], "TRAINING");
        assert_eq!(rows[1][9], "0.33");
        assert_eq!(rows[2].join(","), "AB1,pb01,000104,2,,,TRAVEL,0.75,,");
        assert_eq!(
            rows[3].join(","),
            "AB1,pb01,A-77,2,8.00,0.25,INCENT,0.02,PTO,0.13"
        );
    }

    #[test]
    fn default_batch_id_is_period_end_yymmdd() {
        let entries = vec![PayEntryInput {
            started_at: Utc
                .with_ymd_and_hms(2026, 1, 31, 9, 0, 0)
                .single()
                .expect("instant"),
            ended_at: Utc
                .with_ymd_and_hms(2026, 1, 31, 10, 0, 0)
                .single()
                .expect("instant"),
            ..entry_input(1, 10, "r", 60, "approved", day_start())
        }];
        let dataset =
            assemble_dataset(&period_ending(date(2026, 1, 31)), entries).expect("dataset");
        let bytes = render_adp_paydata(
            &dataset,
            &[worker(10, "000104")],
            &[code("r", "R")],
            &json!({ "company_code": "AB1" }),
        )
        .expect("render");
        let rows = parse_rows(&bytes);
        assert_eq!(rows[1][1], "260131");
        assert_eq!(rows[1][3], "1");
    }

    #[test]
    fn rows_sort_by_file_number_byte_order_and_blank_zero_cells() {
        let start = day_start();
        let entries = vec![
            entry_input(1, 1, "r", 480, "approved", start),
            entry_input(2, 2, "r", 60, "approved", start),
            entry_input(3, 3, "r", 60, "approved", start),
            entry_input(4, 4, "r", 60, "approved", start),
        ];
        let dataset = assemble_dataset(&period(), entries).expect("dataset");
        let workers = vec![
            worker(1, "2"),
            worker(2, "10"),
            worker(3, "A-77"),
            worker(4, "000104"),
        ];
        let bytes = render_adp_paydata(
            &dataset,
            &workers,
            &[code("r", "R")],
            &json!({ "company_code": "AB1" }),
        )
        .expect("render");
        let rows = parse_rows(&bytes);
        let order: Vec<&str> = rows.iter().skip(1).map(|row| row[2].as_str()).collect();
        assert_eq!(order, ["000104", "10", "2", "A-77"]);
        let first = &rows[1];
        assert_eq!(first[0], "AB1");
        assert_eq!(first[1], "260307");
        assert_eq!(first[4], "1.00");
        // Unused cells are blank, never zero.
        assert!(first[5..].iter().all(String::is_empty));
        for row in rows.iter().skip(1) {
            assert!(row
                .iter()
                .all(|cell| cell.as_str() != "0" && cell.as_str() != "0.00"));
        }
    }

    #[test]
    fn hours_round_half_up_with_integer_arithmetic() {
        assert_eq!(format_hours(1), "0.02");
        assert_eq!(format_hours(2), "0.03");
        assert_eq!(format_hours(8), "0.13");
        assert_eq!(format_hours(20), "0.33");
        assert_eq!(format_hours(30), "0.50");
        assert_eq!(format_hours(40), "0.67");
        assert_eq!(format_hours(45), "0.75");
        assert_eq!(format_hours(60), "1.00");
        assert_eq!(format_hours(90), "1.50");
        assert_eq!(format_hours(450), "7.50");
    }

    fn multi_code_dataset(other_codes: &[(&str, i64)]) -> PayrollDataset {
        let start = day_start();
        let mut entries = vec![
            entry_input(1, 10, "r", 60, "approved", start),
            entry_input(2, 10, "o", 30, "approved", start),
        ];
        for (index, &(work_type, minutes)) in other_codes.iter().enumerate() {
            entries.push(entry_input(
                (index + 3) as u128,
                10,
                work_type,
                minutes,
                "approved",
                start,
            ));
        }
        assemble_dataset(&period(), entries).expect("dataset")
    }

    fn multi_code_mappings(other_codes: &[(&str, i64)]) -> Vec<PayCodeMapping> {
        let mut codes = vec![code("r", "R"), code("o", "O")];
        for &(work_type, _) in other_codes {
            codes.push(code(work_type, work_type));
        }
        codes
    }

    #[test]
    fn worker_with_three_other_codes_packs_two_per_row_without_losing_hours() {
        let others = [("alpha", 10), ("bravo", 20), ("charlie", 30)];
        let dataset = multi_code_dataset(&others);
        let workers = vec![worker(10, "W1")];
        let codes = multi_code_mappings(&others);
        let bytes = render_adp_paydata(
            &dataset,
            &workers,
            &codes,
            &json!({ "company_code": "AB1" }),
        )
        .expect("render");
        let rows = parse_rows(&bytes);
        assert_eq!(rows.len(), 1 + 2);
        assert_eq!(
            rows[1].join(","),
            "AB1,260307,W1,1,1.00,0.50,ALPHA,0.17,BRAVO,0.33"
        );
        assert_eq!(rows[2].join(","), "AB1,260307,W1,1,,,CHARLIE,0.50,,");

        let mut found: BTreeMap<String, String> = BTreeMap::new();
        for row in rows.iter().skip(1) {
            for (code_index, amount_index) in [(6, 7), (8, 9)] {
                if !row[code_index].is_empty() {
                    let previous = found.insert(row[code_index].clone(), row[amount_index].clone());
                    assert!(previous.is_none(), "code listed twice: {}", row[code_index]);
                }
            }
        }
        assert_eq!(found.len(), 3);
        assert_eq!(found.get("ALPHA").map(String::as_str), Some("0.17"));
        assert_eq!(found.get("BRAVO").map(String::as_str), Some("0.33"));
        assert_eq!(found.get("CHARLIE").map(String::as_str), Some("0.50"));
    }

    #[test]
    fn worker_with_five_other_codes_packs_two_per_row_without_losing_hours() {
        let others = [
            ("alpha", 10),
            ("bravo", 20),
            ("charlie", 30),
            ("delta", 40),
            ("echo", 50),
        ];
        let dataset = multi_code_dataset(&others);
        let workers = vec![worker(10, "W1")];
        let codes = multi_code_mappings(&others);
        let bytes = render_adp_paydata(
            &dataset,
            &workers,
            &codes,
            &json!({ "company_code": "AB1" }),
        )
        .expect("render");
        let rows = parse_rows(&bytes);
        assert_eq!(rows.len(), 1 + 3);
        // Regular and overtime appear only on the first row for the worker.
        assert_eq!(rows[1][4], "1.00");
        assert_eq!(rows[1][5], "0.50");
        assert_eq!(rows[2][4], "");
        assert_eq!(rows[2][5], "");
        assert_eq!(rows[3][4], "");
        assert_eq!(rows[3][5], "");
        assert_eq!(
            rows[1].join(","),
            "AB1,260307,W1,1,1.00,0.50,ALPHA,0.17,BRAVO,0.33"
        );
        assert_eq!(
            rows[2].join(","),
            "AB1,260307,W1,1,,,CHARLIE,0.50,DELTA,0.67"
        );
        assert_eq!(rows[3].join(","), "AB1,260307,W1,1,,,ECHO,0.83,,");

        let mut found: BTreeMap<String, String> = BTreeMap::new();
        for row in rows.iter().skip(1) {
            for (code_index, amount_index) in [(6, 7), (8, 9)] {
                if !row[code_index].is_empty() {
                    let previous = found.insert(row[code_index].clone(), row[amount_index].clone());
                    assert!(previous.is_none(), "code listed twice: {}", row[code_index]);
                }
            }
        }
        assert_eq!(found.len(), 5);
        assert_eq!(found.get("ALPHA").map(String::as_str), Some("0.17"));
        assert_eq!(found.get("BRAVO").map(String::as_str), Some("0.33"));
        assert_eq!(found.get("CHARLIE").map(String::as_str), Some("0.50"));
        assert_eq!(found.get("DELTA").map(String::as_str), Some("0.67"));
        assert_eq!(found.get("ECHO").map(String::as_str), Some("0.83"));
    }

    #[test]
    fn generated_csv_round_trips_through_a_paydata_parser() {
        let bytes = render_adp_paydata(
            &golden_dataset(),
            &golden_workers(),
            &golden_codes(),
            &json!({ "company_code": "AB1" }),
        )
        .expect("render");
        let rows = parse_rows(&bytes);
        assert_eq!(
            rows[0].join(","),
            HEADER_CELLS.join(","),
            "header must match the documented column contract"
        );
        let mut other_codes: BTreeMap<(String, String), String> = BTreeMap::new();
        let mut regular: BTreeMap<String, String> = BTreeMap::new();
        let mut overtime: BTreeMap<String, String> = BTreeMap::new();
        let mut row_count = 0;
        for row in rows.iter().skip(1) {
            assert_eq!(row.len(), 10, "row must have 10 columns: {row:?}");
            assert!(row
                .iter()
                .all(|cell| cell.as_str() != "0" && cell.as_str() != "0.00"));
            row_count += 1;
            let file_number = row[2].clone();
            if !row[4].is_empty() {
                let previous = regular.insert(file_number.clone(), row[4].clone());
                assert!(
                    previous.is_none(),
                    "regular hours repeated for {file_number}"
                );
            }
            if !row[5].is_empty() {
                let previous = overtime.insert(file_number.clone(), row[5].clone());
                assert!(previous.is_none(), "overtime repeated for {file_number}");
            }
            for (code_index, amount_index) in [(6, 7), (8, 9)] {
                if !row[code_index].is_empty() {
                    let key = (file_number.clone(), row[code_index].clone());
                    let previous = other_codes.insert(key.clone(), row[amount_index].clone());
                    assert!(previous.is_none(), "code listed twice: {key:?}");
                }
            }
        }
        assert_eq!(row_count, 3);
        assert_eq!(regular.get("000104").map(String::as_str), Some("7.50"));
        assert_eq!(overtime.get("000104").map(String::as_str), Some("0.50"));
        assert_eq!(regular.get("A-77").map(String::as_str), Some("8.00"));
        assert_eq!(overtime.get("A-77").map(String::as_str), Some("0.25"));
        assert_eq!(
            other_codes
                .get(&("000104".into(), "SHIFT".into()))
                .map(String::as_str),
            Some("1.50")
        );
        assert_eq!(
            other_codes
                .get(&("000104".into(), "TRAINING".into()))
                .map(String::as_str),
            Some("0.33")
        );
        assert_eq!(
            other_codes
                .get(&("000104".into(), "TRAVEL".into()))
                .map(String::as_str),
            Some("0.75")
        );
        assert_eq!(
            other_codes
                .get(&("A-77".into(), "INCENT".into()))
                .map(String::as_str),
            Some("0.02")
        );
        assert_eq!(
            other_codes
                .get(&("A-77".into(), "PTO".into()))
                .map(String::as_str),
            Some("0.13")
        );
        // Zero-minute and unapproved entries are absent.
        assert!(!other_codes.keys().any(|(_, code)| code.as_str() == "ZERO"));
    }

    #[test]
    fn builder_refuses_missing_mappings_and_renders_header_only_for_empty_dataset() {
        let settings = json!({ "company_code": "AB1" });
        let dataset = golden_dataset();
        let err = render_adp_paydata(&dataset, &[], &[], &settings).expect_err("missing worker");
        assert!(matches!(
            err,
            PayrollError::MissingMapping { kind: "worker", .. }
        ));
        let err = render_adp_paydata(&dataset, &golden_workers(), &[], &settings)
            .expect_err("missing pay code");
        assert!(matches!(
            err,
            PayrollError::MissingMapping {
                kind: "pay_code",
                ..
            }
        ));

        let empty = assemble_dataset(&period(), vec![]).expect("empty dataset");
        let bytes = render_adp_paydata(&empty, &[], &[], &settings).expect("header only");
        assert_eq!(
            String::from_utf8(bytes).expect("utf8"),
            format!("{}\n", HEADER_CELLS.join(","))
        );
    }

    #[test]
    fn builder_refuses_invalid_settings_and_mapping_shapes() {
        let dataset = multi_code_dataset(&[("alpha", 10)]);
        let workers = vec![worker(10, "000104")];
        let codes = vec![code("r", "R"), code("o", "O"), code("alpha", "ALPHA")];

        let err = render_adp_paydata(&dataset, &workers, &codes, &json!({ "company_code": "A" }))
            .expect_err("bad settings");
        assert!(
            matches!(err, PayrollError::Validation(ref message) if message.contains("company_code")),
            "{err}"
        );

        let duplicates = vec![worker(10, "000104"), worker(11, "000104")];
        let err = render_adp_paydata(
            &dataset,
            &duplicates,
            &codes,
            &json!({ "company_code": "AB1" }),
        )
        .expect_err("duplicate file number");
        assert!(
            matches!(err, PayrollError::Validation(ref message) if message.contains("000104") && message.contains("multiple workers")),
            "{err}"
        );

        let bad_code = vec![
            code("r", "R"),
            code("o", "O"),
            code("alpha", "Regular Hours"),
        ];
        let err = render_adp_paydata(
            &dataset,
            &workers,
            &bad_code,
            &json!({ "company_code": "AB1" }),
        )
        .expect_err("structural pay code");
        assert!(
            matches!(err, PayrollError::Validation(ref message) if message.contains("Regular Hours")),
            "{err}"
        );

        let bad_worker = vec![worker(10, "-1+1")];
        let err = render_adp_paydata(
            &dataset,
            &bad_worker,
            &codes,
            &json!({ "company_code": "AB1" }),
        )
        .expect_err("formula file number");
        assert!(
            matches!(err, PayrollError::Validation(ref message) if message.contains("formula introducer")),
            "{err}"
        );
    }

    #[test]
    fn row_and_size_caps_refuse_oversized_paydata_files() {
        let others = [
            ("alpha", 10),
            ("bravo", 20),
            ("charlie", 30),
            ("delta", 40),
            ("echo", 50),
        ];
        let dataset = multi_code_dataset(&others);
        let workers = vec![worker(10, "W1")];
        let codes = multi_code_mappings(&others);
        let settings = parse_settings(&json!({ "company_code": "AB1" })).expect("settings");

        let err = render_with_settings(&dataset, &workers, &codes, &settings, 2, MAX_ADP_BYTES)
            .expect_err("row cap");
        assert!(
            matches!(err, PayrollError::Validation(ref message) if message.contains("row limit")),
            "{err}"
        );
        assert!(
            render_with_settings(&dataset, &workers, &codes, &settings, 3, MAX_ADP_BYTES).is_ok()
        );

        let err = render_with_settings(&dataset, &workers, &codes, &settings, MAX_ADP_ROWS, 60)
            .expect_err("byte cap");
        assert!(
            matches!(err, PayrollError::Validation(ref message) if message.contains("byte limit")),
            "{err}"
        );
        assert_eq!(MAX_ADP_ROWS, 5_000);
        assert_eq!(MAX_ADP_BYTES, 4 * 1024 * 1024);
    }

    #[tokio::test]
    async fn validate_mappings_itemises_worker_settings_and_pay_code_issues() {
        let provider = AdpPaydataProvider::new();
        let ctx = test_ctx(json!({ "company_code": "AB1" }));
        let request = MappingValidationRequest {
            workers: vec![
                worker(10, "000104"),
                worker(11, "000104"),
                worker(12, "  "),
                worker(13, "bad id"),
            ],
            pay_codes: vec![
                code("remote", "shift"),
                code("bad_code", "=SUM(A1)"),
                code("structural", "Regular Hours"),
                code("empty", "  "),
            ],
        };
        let result = provider
            .validate_mappings(&ctx, &request)
            .await
            .expect("validation result");
        assert!(!result.ok);
        let joined = result.issues.join("\n");
        assert!(joined.contains("multiple workers") && joined.contains("000104"));
        assert!(joined.contains(&Uuid::from_u128(10).to_string()));
        assert!(joined.contains(&Uuid::from_u128(11).to_string()));
        assert!(joined.contains(&Uuid::from_u128(12).to_string()));
        assert!(joined.contains(&Uuid::from_u128(13).to_string()));
        for key in ["bad_code", "structural", "empty"] {
            assert!(joined.contains(key), "missing issue for {key}: {joined}");
        }
        assert!(joined.contains("Regular Hours"));
        assert!(joined.contains("formula introducer"));

        let bad_settings = test_ctx(json!({ "company_code": "A" }));
        let result = provider
            .validate_mappings(
                &bad_settings,
                &MappingValidationRequest {
                    workers: vec![worker(10, "000104")],
                    pay_codes: vec![code("remote", "SHIFT")],
                },
            )
            .await
            .expect("validation result");
        assert!(!result.ok);
        assert!(result
            .issues
            .iter()
            .any(|issue| issue.contains("company_code")));

        let clean = provider
            .validate_mappings(
                &ctx,
                &MappingValidationRequest {
                    workers: golden_workers(),
                    pay_codes: golden_codes(),
                },
            )
            .await
            .expect("validation result");
        assert!(clean.ok && clean.issues.is_empty());

        let empty = provider
            .validate_mappings(
                &ctx,
                &MappingValidationRequest {
                    workers: Vec::new(),
                    pay_codes: Vec::new(),
                },
            )
            .await
            .expect("validation result");
        assert!(empty.ok);
    }

    #[tokio::test]
    async fn validate_mappings_caps_issue_list_with_a_summary_issue() {
        let provider = AdpPaydataProvider::new();
        let ctx = test_ctx(json!({ "company_code": "AB1" }));
        let workers: Vec<WorkerMapping> = (0..150_u128)
            .map(|index| worker(1_000 + index, "  "))
            .collect();
        let result = provider
            .validate_mappings(
                &ctx,
                &MappingValidationRequest {
                    workers,
                    pay_codes: Vec::new(),
                },
            )
            .await
            .expect("validation result");
        assert!(!result.ok);
        assert_eq!(result.issues.len(), MAX_VALIDATION_ISSUES + 1);
        assert!(result.issues[..MAX_VALIDATION_ISSUES]
            .iter()
            .all(|issue| !issue.contains("truncated")));
        let summary = result.issues.last().expect("summary issue");
        assert!(summary.contains("truncated") && summary.contains("50 more"));
    }

    #[tokio::test]
    async fn connection_test_validates_locally_and_rejects_credentials() {
        let provider = AdpPaydataProvider::new();
        let ctx = test_ctx(json!({ "company_code": "ab1" }));
        let result = provider.test_connection(&ctx).await.expect("valid config");
        assert!(result.ok);
        assert!(result.account.is_none());
        let detail = result.detail.to_lowercase();
        assert!(detail.contains("no network"));
        assert!(detail.contains("import"));

        let err = provider
            .test_connection(&test_ctx(json!({ "company_code": "X" })))
            .await
            .expect_err("invalid settings");
        assert!(matches!(err, ProviderError::Configuration { .. }));
        assert!(err.detail().unwrap_or_default().contains("company_code"));

        let with_credentials = ProviderContext {
            credentials: ProviderContextCreds::from_pairs(&[("api_key", "super-secret-value")]),
            ..test_ctx(json!({ "company_code": "AB1" }))
        };
        let err = provider
            .test_connection(&with_credentials)
            .await
            .expect_err("credentials refused");
        assert!(matches!(err, ProviderError::Configuration { .. }));
        let detail = err.detail().unwrap_or_default();
        assert!(detail.contains("no stored credentials"));
        assert!(!detail.contains("super-secret-value"));
    }

    #[tokio::test]
    async fn generate_artifact_uses_the_deterministic_filename_type_and_hash() {
        let provider = provider();
        assert_eq!(provider.key(), "adp");
        assert_eq!(provider.display_name(), "ADP Workforce Now (Paydata file)");
        let capabilities = provider.capabilities();
        assert_eq!(capabilities.handoff, HandoffMode::FileArtifact);
        assert!(capabilities.supports_connection_test);
        assert!(capabilities.supports_mapping_validation);
        assert!(!capabilities.supports_status_reconciliation);
        assert!(!capabilities.supports_worker_refresh);

        let ctx = test_ctx(json!({ "company_code": "ab1" }));
        let dataset = golden_dataset();
        let workers = golden_workers();
        let codes = golden_codes();
        let artifact = provider
            .generate_artifact(
                &ctx,
                &ArtifactRequest {
                    dataset: &dataset,
                    workers: &workers,
                    pay_codes: &codes,
                },
            )
            .await
            .expect("artifact");
        assert_eq!(artifact.filename, "PRAB1EPI.csv");
        assert_eq!(artifact.content_type, "text/csv; charset=utf-8");
        assert_eq!(artifact.sha256, GOLDEN_SHA256);
        assert_eq!(artifact.bytes, GOLDEN_FIXTURE.as_bytes());

        let bad_ctx = test_ctx(json!({ "company_code": "A" }));
        let bad_settings = provider
            .generate_artifact(
                &bad_ctx,
                &ArtifactRequest {
                    dataset: &dataset,
                    workers: &workers,
                    pay_codes: &codes,
                },
            )
            .await
            .expect_err("bad settings");
        assert!(matches!(bad_settings, ProviderError::Validation { .. }));
        assert_eq!(bad_settings.code(), "validation_rejected");

        let bad_workers = vec![worker(10, "=1+1")];
        let bad_mapping = provider
            .generate_artifact(
                &ctx,
                &ArtifactRequest {
                    dataset: &dataset,
                    workers: &bad_workers,
                    pay_codes: &codes,
                },
            )
            .await
            .expect_err("bad mapping");
        assert!(matches!(bad_mapping, ProviderError::Validation { .. }));
    }

    #[tokio::test]
    async fn submit_and_fetch_status_explain_the_file_only_handoff() {
        let provider = AdpPaydataProvider::new();
        let ctx = test_ctx(json!({ "company_code": "AB1" }));
        let dataset = golden_dataset();
        let workers = golden_workers();
        let codes = golden_codes();
        let artifact = provider
            .generate_artifact(
                &ctx,
                &ArtifactRequest {
                    dataset: &dataset,
                    workers: &workers,
                    pay_codes: &codes,
                },
            )
            .await
            .expect("artifact");

        let err = provider
            .submit(
                &ctx,
                &SubmissionRequest {
                    dataset: &dataset,
                    workers: &workers,
                    pay_codes: &codes,
                    artifact: Some(&artifact),
                    idempotency_key: "run-1",
                },
            )
            .await
            .expect_err("file only");
        assert!(matches!(err, ProviderError::Configuration { .. }));
        assert!(!err.retryable());
        let detail = err.detail().unwrap_or_default().to_lowercase();
        assert!(detail.contains("file-only") && detail.contains("import"));

        let err = provider
            .fetch_status(&ctx, "PR-REF")
            .await
            .expect_err("no provider status");
        assert!(matches!(err, ProviderError::Configuration { .. }));
        assert!(!err.retryable());
        let detail = err.detail().unwrap_or_default().to_lowercase();
        assert!(detail.contains("no provider-side status"));
        assert!(detail.contains("workforce now"));
        assert!(!detail.contains("pr-ref"));
    }
}
