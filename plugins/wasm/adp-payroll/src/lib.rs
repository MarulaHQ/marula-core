//! Bundled ADP Workforce Now Paydata Import payroll provider plugin.
//!
//! This is the plugin-shaped port of the native ADP adapter. It turns approved
//! period totals into ADP's header-based paydata CSV
//! (`Co Code,Batch ID,File #,Pay#,Regular Hours,O/T Hours,Hours 3 Code,Hours 3
//! Amount,Hours 4 Code,Hours 4 Amount`), which an admin downloads and imports
//! through Workforce Now's Import Paydata flow.
//!
//! Boundary: Marula exports APPROVED TIME only. It does not calculate pay,
//! rates, deductions, taxes or net pay, and this plugin opens no socket and
//! stores no ADP credential. Acceptance is the operator's Workforce Now import
//! result, not a provider reference on the run.
//!
//! Determinism: rows are grouped by ADP File # and uppercase earning code,
//! converted from whole minutes to decimal hours with integer arithmetic
//! rounded half-up to 0.01, sorted by File # byte order and emitted through the
//! shared CSV cell contract. The same dataset and mappings always produce the
//! same bytes and SHA-256.

#![cfg_attr(not(test), no_std)]

extern crate alloc;

use alloc::collections::BTreeMap;
use alloc::format;
use alloc::string::{String, ToString};
use alloc::vec;
use alloc::vec::Vec;
use serde_json::{Map, Value};

/// Provider key stored on ADP payroll connections.
pub const PROVIDER_KEY: &str = "adp";
/// Display name shared by the manifest and the guest replies.
const DISPLAY_NAME: &str = "ADP Workforce Now (Paydata file)";
/// Maximum length of an ADP File # (associate file number).
pub const MAX_FILE_NUMBER_LEN: usize = 32;
/// Maximum length of an ADP earning/hours code.
pub const MAX_PAY_CODE_LEN: usize = 20;
/// Maximum data rows accepted in one paydata artifact (excluding the header).
pub const MAX_ADP_ROWS: usize = 5_000;
/// Maximum artifact size in bytes (the whole CSV file including the header).
/// The host ABI caps one reply at 1 MiB; the CSV ceiling sits below it so the
/// JSON envelope fits.
pub const MAX_ADP_BYTES: usize = 1_000_000;
/// Plugin ABI v1 output cap: the complete JSON reply (including escaping) must
/// fit in this many bytes.
pub const MAX_REPLY_BYTES: usize = 1024 * 1024;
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

// --- JSON reply writer ---------------------------------------------------------

fn write_json_string(out: &mut String, value: &str) {
    out.push('"');
    for ch in value.chars() {
        match ch {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            c if (c as u32) < 0x20 => {
                out.push_str(&format!("\\u{:04x}", c as u32));
            }
            c => out.push(c),
        }
    }
    out.push('"');
}

fn field_str(out: &mut String, key: &str, value: &str, comma: bool) {
    if comma {
        out.push(',');
    }
    write_json_string(out, key);
    out.push(':');
    write_json_string(out, value);
}

fn field_num(out: &mut String, key: &str, value: i64, comma: bool) {
    if comma {
        out.push(',');
    }
    write_json_string(out, key);
    out.push_str(&format!(":{value}"));
}

fn err_json(code: &str, detail: &str) -> String {
    let mut out = String::from("{\"ok\":false,\"error\":{\"code\":");
    write_json_string(&mut out, code);
    out.push_str(",\"detail\":");
    write_json_string(&mut out, detail);
    out.push_str("}}");
    out
}

fn ok_test_connection(detail: &str) -> String {
    let mut out = String::from("{\"ok\":true,\"detail\":");
    write_json_string(&mut out, detail);
    out.push_str(",\"account\":null}");
    out
}

fn ok_issues(issues: &[String]) -> String {
    let mut out = String::from("{\"ok\":true,\"issues\":[");
    for (i, issue) in issues.iter().enumerate() {
        if i > 0 {
            out.push(',');
        }
        write_json_string(&mut out, issue);
    }
    out.push_str("]}");
    out
}

fn ok_artifact(filename: &str, content: &str, rows: usize) -> String {
    let mut out = String::from("{\"ok\":true,\"filename\":");
    write_json_string(&mut out, filename);
    field_str(&mut out, "content_type", "text/csv; charset=utf-8", true);
    field_str(&mut out, "content", content, true);
    field_num(&mut out, "content_bytes", content.len() as i64, true);
    field_num(&mut out, "worker_rows", rows as i64, true);
    out.push('}');
    out
}

// --- settings ------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Eq)]
struct AdpSettings {
    company_code: String,
    batch_id: Option<String>,
    pay_number: String,
}

fn parse_settings(settings: Option<&Value>) -> Result<AdpSettings, String> {
    let object: &Map<String, Value> = settings.and_then(Value::as_object).ok_or_else(|| {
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

// --- mapping validation --------------------------------------------------------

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
    if STRUCTURAL_COLUMNS.contains(&upper.as_str()) {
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

struct WorkerInfo {
    user_id: String,
    provider_worker_id: String,
}

struct PayCodeInfo {
    source_key: String,
    provider_pay_code: String,
}

fn join_strings(values: &[String], separator: &str) -> String {
    let mut out = String::new();
    for (index, value) in values.iter().enumerate() {
        if index > 0 {
            out.push_str(separator);
        }
        out.push_str(value);
    }
    out
}

fn worker_issues(workers: &[WorkerInfo]) -> Vec<String> {
    let mut issues = Vec::new();
    let mut seen: BTreeMap<String, Vec<String>> = BTreeMap::new();
    for worker in workers {
        let value = worker.provider_worker_id.trim();
        match validate_file_number(value) {
            Ok(()) => seen
                .entry(value.to_string())
                .or_default()
                .push(worker.user_id.clone()),
            Err(err) => issues.push(format!(
                "worker {} has invalid ADP File # {:?}: {}",
                worker.user_id, worker.provider_worker_id, err
            )),
        }
    }
    for (file_number, users) in seen {
        if users.len() > 1 {
            let names = join_strings(&users, ", ");
            issues.push(format!(
                "ADP File # {file_number:?} is assigned to multiple workers: {names}"
            ));
        }
    }
    issues
}

fn pay_code_issues(pay_codes: &[PayCodeInfo]) -> Vec<String> {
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

fn capped_issues(mut issues: Vec<String>) -> Vec<String> {
    let total = issues.len();
    if total > MAX_VALIDATION_ISSUES {
        issues.truncate(MAX_VALIDATION_ISSUES);
        let remaining = total - MAX_VALIDATION_ISSUES;
        issues.push(format!(
            "issue list truncated at {MAX_VALIDATION_ISSUES} items; {remaining} more issue(s) not listed — fix the listed mappings and validate again"
        ));
    }
    issues
}

// --- deterministic paydata CSV -------------------------------------------------

#[derive(Debug)]
enum RenderError {
    Validation(String),
    MissingMapping { kind: &'static str, key: String },
}

impl RenderError {
    fn detail(&self) -> String {
        match self {
            RenderError::Validation(message) => format!("validation: {message}"),
            RenderError::MissingMapping { kind, key } => {
                format!("mapping missing for {kind} {key}")
            }
        }
    }
}

#[derive(Debug)]
struct Rendered {
    bytes: Vec<u8>,
    data_rows: usize,
}

fn default_batch_id(dataset: &Value) -> Result<String, RenderError> {
    let period_to = dataset
        .get("period_to")
        .and_then(Value::as_str)
        .ok_or_else(|| RenderError::Validation("ADP dataset period_to is missing".into()))?;
    parse_period_end(period_to).ok_or_else(|| {
        RenderError::Validation(format!(
            "ADP dataset period_to {period_to:?} must be a YYYY-MM-DD date"
        ))
    })
}

fn parse_period_end(value: &str) -> Option<String> {
    let bytes = value.as_bytes();
    if bytes.len() != 10 || bytes[4] != b'-' || bytes[7] != b'-' {
        return None;
    }
    if !bytes[..4].iter().all(u8::is_ascii_digit)
        || !bytes[5..7].iter().all(u8::is_ascii_digit)
        || !bytes[8..10].iter().all(u8::is_ascii_digit)
    {
        return None;
    }
    let year = i32::from(bytes[0] - b'0') * 1000
        + i32::from(bytes[1] - b'0') * 100
        + i32::from(bytes[2] - b'0') * 10
        + i32::from(bytes[3] - b'0');
    let month = u32::from(bytes[5] - b'0') * 10 + u32::from(bytes[6] - b'0');
    let day = u32::from(bytes[8] - b'0') * 10 + u32::from(bytes[9] - b'0');
    if !(1..=12).contains(&month) {
        return None;
    }
    let max_day = days_in_month(year, month);
    if day == 0 || day > max_day {
        return None;
    }
    Some(format!("{:02}{:02}{:02}", year.rem_euclid(100), month, day))
}

fn days_in_month(year: i32, month: u32) -> u32 {
    match month {
        1 | 3 | 5 | 7 | 8 | 10 | 12 => 31,
        4 | 6 | 9 | 11 => 30,
        2 => {
            let leap = (year % 4 == 0 && year % 100 != 0) || year % 400 == 0;
            if leap {
                29
            } else {
                28
            }
        }
        _ => 0,
    }
}

/// Half-up round whole minutes to hundredths of an hour, using integer
/// arithmetic only: `(minutes * 100 + 30) / 60`. Formats with two decimals.
pub fn format_hours(minutes: i128) -> String {
    let hundredths = (minutes * 100 + 30) / 60;
    format!("{}.{:02}", hundredths / 100, hundredths % 100)
}

fn positive_total(minutes: Option<i128>) -> Option<i128> {
    minutes.filter(|value| *value > 0)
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

fn over_size_error(max_bytes: usize) -> RenderError {
    RenderError::Validation(format!(
        "ADP paydata file exceeds the {max_bytes} byte limit"
    ))
}

fn push_row_checked(
    out: &mut String,
    cells: &[String],
    data_rows: &mut usize,
    max_rows: usize,
    max_bytes: usize,
) -> Result<(), RenderError> {
    if *data_rows >= max_rows {
        return Err(RenderError::Validation(format!(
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
        out.push_str(&csv_cell(cell));
    }
    out.push('\n');
}

/// Spreadsheet-safe CSV cell writer, matching `core_reports::csv::cell`:
/// neutralise a leading formula introducer with a text prefix, then quote per
/// RFC 4180.
fn csv_cell(s: &str) -> String {
    let prefixed;
    let body: &str = if needs_text_prefix(s) {
        prefixed = format!("'{s}");
        &prefixed
    } else {
        s
    };
    if body.chars().any(|c| matches!(c, ',' | '"' | '\n' | '\r')) {
        let mut out = String::with_capacity(body.len() + 2);
        out.push('"');
        for ch in body.chars() {
            if ch == '"' {
                out.push('"');
            }
            out.push(ch);
        }
        out.push('"');
        out
    } else {
        body.to_string()
    }
}

fn needs_text_prefix(s: &str) -> bool {
    let candidate = s.trim();
    let Some(first) = candidate.chars().next() else {
        return false;
    };
    if !matches!(first, '=' | '+' | '-' | '@') {
        return false;
    }
    // Neither a metric nor a date is a formula: prefixing one would silently
    // turn a numeric or date column into text.
    !(is_plain_number(candidate) || is_iso_date(candidate))
}

fn is_plain_number(s: &str) -> bool {
    let body = match s.strip_prefix('-') {
        Some(rest) => rest,
        None => s,
    };
    let (mantissa, exponent) = match body.find(|c| c == 'e' || c == 'E') {
        Some(index) => (&body[..index], Some(&body[index + 1..])),
        None => (body, None),
    };
    if let Some(exponent) = exponent {
        let digits = match exponent.strip_prefix('+') {
            Some(rest) => rest,
            None => match exponent.strip_prefix('-') {
                Some(rest) => rest,
                None => exponent,
            },
        };
        if digits.is_empty() || !digits.bytes().all(|b| b.is_ascii_digit()) {
            return false;
        }
    }
    !mantissa.is_empty()
        && mantissa
            .bytes()
            .all(|b| b.is_ascii_digit() || b == b'.')
        && mantissa.bytes().filter(|b| *b == b'.').count() <= 1
        && mantissa.bytes().any(|b| b.is_ascii_digit())
}

fn is_iso_date(s: &str) -> bool {
    let b = s.as_bytes();
    let date = b.len() >= 10
        && b[..4].iter().all(u8::is_ascii_digit)
        && b[4] == b'-'
        && b[5..7].iter().all(u8::is_ascii_digit)
        && b[7] == b'-'
        && b[8..10].iter().all(u8::is_ascii_digit);
    if !date {
        return false;
    }
    let rest = &b[10..];
    if rest.is_empty() {
        return true;
    }
    if rest.len() < 9 || rest[0] != b'T' {
        return false;
    }
    // HH:MM:SS, then any fraction, then Z or ±HH:MM.
    let clock = &rest[1..];
    let clock_ok = clock.len() >= 8
        && clock[..2].iter().all(u8::is_ascii_digit)
        && clock[2] == b':'
        && clock[3..5].iter().all(u8::is_ascii_digit)
        && clock[5] == b':'
        && clock[6..8].iter().all(u8::is_ascii_digit);
    if !clock_ok {
        return false;
    }
    let tail = &clock[8..];
    let tail = match tail.first() {
        None => return true,
        Some(b'.') => {
            let digits = tail[1..].iter().take_while(|b| b.is_ascii_digit()).count();
            if digits == 0 {
                return false;
            }
            &tail[1 + digits..]
        }
        Some(_) => tail,
    };
    match tail.first() {
        None => true,
        Some(b'Z') => tail.len() == 1,
        Some(b'+') | Some(b'-') => {
            tail.len() == 6
                && tail[1..3].iter().all(u8::is_ascii_digit)
                && tail[3] == b':'
                && tail[4..6].iter().all(u8::is_ascii_digit)
        }
        Some(_) => false,
    }
}

fn render_with_settings(
    dataset: &Value,
    workers: &[WorkerInfo],
    pay_codes: &[PayCodeInfo],
    settings: &AdpSettings,
    max_rows: usize,
    max_bytes: usize,
) -> Result<Rendered, RenderError> {
    let mut issues = worker_issues(workers);
    issues.extend(pay_code_issues(pay_codes));
    let validation_issues = capped_issues(issues);
    if !validation_issues.is_empty() {
        return Err(RenderError::Validation(format!(
            "ADP mapping validation failed: {}",
            join_strings(&validation_issues, "; ")
        )));
    }

    let worker_map: BTreeMap<String, String> = workers
        .iter()
        .map(|worker| {
            (
                worker.user_id.clone(),
                worker.provider_worker_id.trim().to_string(),
            )
        })
        .collect();
    let code_map: BTreeMap<String, String> = pay_codes
        .iter()
        .map(|code| {
            (
                code.source_key.clone(),
                code.provider_pay_code.trim().to_ascii_uppercase(),
            )
        })
        .collect();

    let batch_id = match &settings.batch_id {
        Some(batch_id) => batch_id.clone(),
        None => default_batch_id(dataset)?,
    };

    let totals_entries = dataset
        .get("worker_pay_code_totals")
        .and_then(Value::as_array)
        .ok_or_else(|| {
            RenderError::Validation(
                "dataset.worker_pay_code_totals is missing or not an array".into(),
            )
        })?;

    let mut totals: BTreeMap<String, BTreeMap<String, i128>> = BTreeMap::new();
    for total in totals_entries {
        let user_id = total
            .get("user_id")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|value| !value.is_empty())
            .ok_or_else(|| {
                RenderError::Validation(
                    "dataset.worker_pay_code_totals entry is missing user_id".into(),
                )
            })?;
        let pay_code_key = total
            .get("pay_code_key")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|value| !value.is_empty())
            .ok_or_else(|| {
                RenderError::Validation(
                    "dataset.worker_pay_code_totals entry is missing pay_code_key".into(),
                )
            })?;
        let minutes = total
            .get("minutes")
            .and_then(Value::as_i64)
            .ok_or_else(|| {
                RenderError::Validation(
                    "dataset.worker_pay_code_totals entry is missing integer minutes".into(),
                )
            })?;
        if minutes < 0 {
            return Err(RenderError::Validation(
                "a worker pay-code total has negative minutes".into(),
            ));
        }
        let file_number = worker_map.get(user_id).ok_or_else(|| {
            RenderError::MissingMapping {
                kind: "worker",
                key: user_id.to_string(),
            }
        })?;
        let code = code_map.get(pay_code_key).ok_or_else(|| {
            RenderError::MissingMapping {
                kind: "pay_code",
                key: pay_code_key.to_string(),
            }
        })?;
        let worker_total = totals.entry(file_number.clone()).or_default();
        *worker_total.entry(code.clone()).or_insert(0) += i128::from(minutes);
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
            .filter(|(code, minutes)| {
                **minutes > 0 && code.as_str() != "R" && code.as_str() != "O"
            })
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

    Ok(Rendered {
        bytes: out.into_bytes(),
        data_rows,
    })
}

/// Render the deterministic ADP Workforce Now paydata CSV from the request's
/// dataset object.
fn render_adp_paydata(
    dataset: &Value,
    workers: &[WorkerInfo],
    pay_codes: &[PayCodeInfo],
    settings: &AdpSettings,
) -> Result<Rendered, RenderError> {
    render_with_settings(
        dataset,
        workers,
        pay_codes,
        settings,
        MAX_ADP_ROWS,
        MAX_ADP_BYTES,
    )
}

// --- request parsing -----------------------------------------------------------

fn req_str<'a>(obj: &'a Value, key: &str) -> Option<&'a str> {
    obj.get(key).and_then(Value::as_str).map(str::trim)
}

fn context_settings(root: &Value) -> Option<&Value> {
    root.get("context").and_then(|context| context.get("settings"))
}

fn has_configured_credentials(root: &Value) -> bool {
    let Some(context) = root.get("context") else {
        return false;
    };
    let fields_present = match context.get("credential_fields") {
        None | Some(Value::Null) => false,
        Some(Value::Array(fields)) => !fields.is_empty(),
        Some(Value::Object(fields)) => !fields.is_empty(),
        Some(Value::String(fields)) => !fields.is_empty(),
        Some(_) => true,
    };
    let credentials_present = match context.get("credentials") {
        None | Some(Value::Null) => false,
        Some(Value::Object(entries)) => !entries.is_empty(),
        Some(Value::Array(entries)) => !entries.is_empty(),
        Some(Value::String(entries)) => !entries.is_empty(),
        Some(_) => true,
    };
    fields_present || credentials_present
}

fn parse_workers(root: &Value) -> Result<Vec<WorkerInfo>, String> {
    let workers = root
        .get("workers")
        .and_then(Value::as_array)
        .ok_or_else(|| err_json("configuration_error", "workers is missing"))?;
    let mut out = Vec::with_capacity(workers.len());
    for worker in workers {
        let user_id = req_str(worker, "user_id")
            .filter(|value| !value.is_empty())
            .ok_or_else(|| err_json("configuration_error", "worker user_id is missing"))?;
        let provider_worker_id = worker
            .get("provider_worker_id")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_string();
        out.push(WorkerInfo {
            user_id: user_id.to_string(),
            provider_worker_id,
        });
    }
    Ok(out)
}

fn parse_pay_codes(root: &Value) -> Result<Vec<PayCodeInfo>, String> {
    let codes = root
        .get("pay_codes")
        .and_then(Value::as_array)
        .ok_or_else(|| err_json("configuration_error", "pay_codes is missing"))?;
    let mut out = Vec::with_capacity(codes.len());
    for code in codes {
        let source_key = req_str(code, "source_key")
            .filter(|value| !value.is_empty())
            .ok_or_else(|| err_json("configuration_error", "pay code source_key is missing"))?;
        let provider_pay_code = code
            .get("provider_pay_code")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_string();
        out.push(PayCodeInfo {
            source_key: source_key.to_string(),
            provider_pay_code,
        });
    }
    Ok(out)
}

fn validate_mappings_reply(root: &Value) -> Result<String, String> {
    let workers = parse_workers(root)?;
    let pay_codes = parse_pay_codes(root)?;
    let mut issues = Vec::new();
    if let Err(err) = parse_settings(context_settings(root)) {
        issues.push(format!("ADP settings: {err}"));
    }
    issues.extend(worker_issues(&workers));
    issues.extend(pay_code_issues(&pay_codes));
    Ok(ok_issues(&capped_issues(issues)))
}

fn build_artifact_reply(root: &Value) -> Result<String, String> {
    let settings = parse_settings(context_settings(root)).map_err(|err| {
        err_json(
            "validation_rejected",
            &format!("ADP settings are invalid: {err}"),
        )
    })?;
    let workers = parse_workers(root)?;
    let pay_codes = parse_pay_codes(root)?;
    let dataset = root
        .get("dataset")
        .filter(|value| value.is_object())
        .ok_or_else(|| err_json("validation_rejected", "dataset is missing"))?;
    let rendered = render_adp_paydata(dataset, &workers, &pay_codes, &settings)
        .map_err(|error| err_json("validation_rejected", &error.detail()))?;
    let content = core::str::from_utf8(&rendered.bytes).map_err(|_| {
        err_json(
            "validation_rejected",
            "ADP paydata output is not valid UTF-8",
        )
    })?;
    let filename = format!("PR{}EPI.csv", settings.company_code);
    Ok(ok_artifact(&filename, content, rendered.data_rows))
}

fn handle_value(root: &Value) -> String {
    if !root.is_object() {
        return err_json("configuration_error", "request must be a JSON object");
    }
    if has_configured_credentials(root) {
        return err_json(
            "configuration_error",
            &format!("{DISPLAY_NAME} is a file-only provider and accepts no stored credentials"),
        );
    }
    let method = req_str(root, "method").unwrap_or("");
    match method {
        "test_connection" => match parse_settings(context_settings(root)) {
            Ok(_) => ok_test_connection(&format!(
                "{DISPLAY_NAME} settings are valid. This was a local configuration check: no network call was made to ADP, and ADP accepts the file only when an admin imports it in Workforce Now."
            )),
            Err(err) => err_json(
                "configuration_error",
                &format!("ADP settings are invalid: {err}"),
            ),
        },
        "validate_mappings" => match validate_mappings_reply(root) {
            Ok(reply) => reply,
            Err(reply) => reply,
        },
        "generate_artifact" => match build_artifact_reply(root) {
            Ok(reply) => reply,
            Err(reply) => reply,
        },
        "submit" => err_json(
            "configuration_error",
            &format!(
                "{DISPLAY_NAME} is file-only: download the generated paydata CSV and import it in Workforce Now; Marula does not submit to an ADP API"
            ),
        ),
        "fetch_status" => err_json(
            "configuration_error",
            &format!(
                "{DISPLAY_NAME} has no provider-side status or reference: confirm the import result in Workforce Now"
            ),
        ),
        other => err_json("configuration_error", &format!("unknown method `{other}`")),
    }
}

fn handle(input: &[u8]) -> Vec<u8> {
    let output = match serde_json::from_slice::<Value>(input) {
        Ok(root) => handle_value(&root),
        Err(_) => err_json("configuration_error", "request is not valid JSON"),
    };
    if output.len() > MAX_REPLY_BYTES {
        return err_json(
            "validation_rejected",
            &format!(
                "generated ADP reply is {} bytes, above the {MAX_REPLY_BYTES}-byte plugin reply limit; shorten the period or reduce the worker/mapping set",
                output.len()
            ),
        )
        .into_bytes();
    }
    output.into_bytes()
}

#[cfg(target_arch = "wasm32")]
marula_pdk::plugin!(handle);

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    const GOLDEN_FIXTURE: &str = include_str!("../tests/golden/adp-paydata.csv");
    const GOLDEN_SHA256: &str =
        "325dac08e901f861faea325ce4043a6fdcfffe07a4a42d5a586c069d3d29c0f7";

    fn sha256_hex(input: &[u8]) -> String {
        const K: [u32; 64] = [
            0x428a2f98, 0x71374491, 0xb5c0fbcf, 0xe9b5dba5, 0x3956c25b, 0x59f111f1, 0x923f82a4,
            0xab1c5ed5, 0xd807aa98, 0x12835b01, 0x243185be, 0x550c7dc3, 0x72be5d74, 0x80deb1fe,
            0x9bdc06a7, 0xc19bf174, 0xe49b69c1, 0xefbe4786, 0x0fc19dc6, 0x240ca1cc, 0x2de92c6f,
            0x4a7484aa, 0x5cb0a9dc, 0x76f988da, 0x983e5152, 0xa831c66d, 0xb00327c8, 0xbf597fc7,
            0xc6e00bf3, 0xd5a79147, 0x06ca6351, 0x14292967, 0x27b70a85, 0x2e1b2138, 0x4d2c6dfc,
            0x53380d13, 0x650a7354, 0x766a0abb, 0x81c2c92e, 0x92722c85, 0xa2bfe8a1, 0xa81a664b,
            0xc24b8b70, 0xc76c51a3, 0xd192e819, 0xd6990624, 0xf40e3585, 0x106aa070, 0x19a4c116,
            0x1e376c08, 0x2748774c, 0x34b0bcb5, 0x391c0cb3, 0x4ed8aa4a, 0x5b9cca4f, 0x682e6ff3,
            0x748f82ee, 0x78a5636f, 0x84c87814, 0x8cc70208, 0x90befffa, 0xa4506ceb, 0xbef9a3f7,
            0xc67178f2,
        ];
        let mut h: [u32; 8] = [
            0x6a09e667, 0xbb67ae85, 0x3c6ef372, 0xa54ff53a, 0x510e527f, 0x9b05688c, 0x1f83d9ab,
            0x5be0cd19,
        ];
        let mut data = input.to_vec();
        let bit_len = (input.len() as u64) * 8;
        data.push(0x80);
        while data.len() % 64 != 56 {
            data.push(0);
        }
        data.extend_from_slice(&bit_len.to_be_bytes());
        for chunk in data.chunks(64) {
            let mut w = [0u32; 64];
            for i in 0..16 {
                w[i] = u32::from_be_bytes([
                    chunk[i * 4],
                    chunk[i * 4 + 1],
                    chunk[i * 4 + 2],
                    chunk[i * 4 + 3],
                ]);
            }
            for i in 16..64 {
                let s0 = w[i - 15].rotate_right(7)
                    ^ w[i - 15].rotate_right(18)
                    ^ (w[i - 15] >> 3);
                let s1 = w[i - 2].rotate_right(17)
                    ^ w[i - 2].rotate_right(19)
                    ^ (w[i - 2] >> 10);
                w[i] = w[i - 16]
                    .wrapping_add(s0)
                    .wrapping_add(w[i - 7])
                    .wrapping_add(s1);
            }
            let [mut a, mut b, mut c, mut d, mut e, mut f, mut g, mut hh] = h;
            for i in 0..64 {
                let s1 = e.rotate_right(6) ^ e.rotate_right(11) ^ e.rotate_right(25);
                let ch = (e & f) ^ ((!e) & g);
                let temp1 = hh
                    .wrapping_add(s1)
                    .wrapping_add(ch)
                    .wrapping_add(K[i])
                    .wrapping_add(w[i]);
                let s0 = a.rotate_right(2) ^ a.rotate_right(13) ^ a.rotate_right(22);
                let maj = (a & b) ^ (a & c) ^ (b & c);
                let temp2 = s0.wrapping_add(maj);
                hh = g;
                g = f;
                f = e;
                e = d.wrapping_add(temp1);
                d = c;
                c = b;
                b = a;
                a = temp1.wrapping_add(temp2);
            }
            h[0] = h[0].wrapping_add(a);
            h[1] = h[1].wrapping_add(b);
            h[2] = h[2].wrapping_add(c);
            h[3] = h[3].wrapping_add(d);
            h[4] = h[4].wrapping_add(e);
            h[5] = h[5].wrapping_add(f);
            h[6] = h[6].wrapping_add(g);
            h[7] = h[7].wrapping_add(hh);
        }
        let mut out = String::new();
        for word in h {
            out.push_str(&format!("{word:08x}"));
        }
        out
    }

    fn uuid(n: u128) -> String {
        format!("00000000-0000-0000-0000-{:012x}", n)
    }

    fn worker(user_id: &str, file_number: &str) -> WorkerInfo {
        WorkerInfo {
            user_id: user_id.to_string(),
            provider_worker_id: file_number.to_string(),
        }
    }

    fn code(source_key: &str, pay_code: &str) -> PayCodeInfo {
        PayCodeInfo {
            source_key: source_key.to_string(),
            provider_pay_code: pay_code.to_string(),
        }
    }

    fn golden_workers() -> Vec<WorkerInfo> {
        vec![worker(&uuid(10), "000104"), worker(&uuid(11), "A-77")]
    }

    fn golden_codes() -> Vec<PayCodeInfo> {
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

    fn golden_dataset() -> Value {
        json!({
            "period_from": "2026-03-01",
            "period_to": "2026-03-07",
            "timezone": "UTC",
            "total_minutes": 1139,
            "worker_pay_code_totals": [
                {"user_id": uuid(10), "pay_code_key": "r", "minutes": 450},
                {"user_id": uuid(10), "pay_code_key": "o", "minutes": 30},
                {"user_id": uuid(10), "pay_code_key": "shift", "minutes": 90},
                {"user_id": uuid(10), "pay_code_key": "training", "minutes": 20},
                {"user_id": uuid(10), "pay_code_key": "travel", "minutes": 45},
                {"user_id": uuid(10), "pay_code_key": "zero", "minutes": 0},
                {"user_id": uuid(11), "pay_code_key": "r", "minutes": 480},
                {"user_id": uuid(11), "pay_code_key": "o", "minutes": 15},
                {"user_id": uuid(11), "pay_code_key": "incent", "minutes": 1},
                {"user_id": uuid(11), "pay_code_key": "pto", "minutes": 8}
            ]
        })
    }

    fn workers_json() -> Value {
        json!([
            {"user_id": uuid(10), "provider_worker_id": "000104"},
            {"user_id": uuid(11), "provider_worker_id": "A-77"}
        ])
    }

    fn codes_json() -> Value {
        json!([
            {"source_key": "r", "provider_pay_code": "r"},
            {"source_key": "o", "provider_pay_code": "o"},
            {"source_key": "shift", "provider_pay_code": "shift"},
            {"source_key": "training", "provider_pay_code": "training"},
            {"source_key": "travel", "provider_pay_code": "travel"},
            {"source_key": "zero", "provider_pay_code": "zero"},
            {"source_key": "incent", "provider_pay_code": "incent"},
            {"source_key": "pto", "provider_pay_code": "pto"}
        ])
    }

    fn request(method: &str) -> Value {
        json!({
            "method": method,
            "provider": {
                "key": "adp",
                "display_name": "ADP Workforce Now (Paydata file)",
                "handoff_mode": "file_artifact",
                "worker_identifier_format": "slug",
                "pay_types": []
            },
            "context": {
                "connection_id": "00000000-0000-0000-0000-000000000001",
                "base_url": null,
                "settings": {"company_code": "AB1"},
                "credential_fields": [],
                "dev_tools": false
            },
            "workers": workers_json(),
            "pay_codes": codes_json(),
            "dataset": golden_dataset()
        })
    }

    fn reply_with_settings(method: &str, settings: Value) -> Value {
        let mut req = request(method);
        req["context"]["settings"] = settings;
        reply(&req)
    }

    fn reply(value: &Value) -> Value {
        let bytes = handle(&serde_json::to_vec(value).unwrap());
        serde_json::from_slice(&bytes).expect("reply parses")
    }

    fn parse_rows(bytes: &[u8]) -> Vec<Vec<String>> {
        let text = String::from_utf8(bytes.to_vec()).expect("utf8");
        text.lines()
            .map(|line| line.split(',').map(str::to_string).collect())
            .collect()
    }

    fn settings_of(value: Value) -> AdpSettings {
        parse_settings(Some(&value)).expect("settings")
    }

    #[test]
    fn manifest_declares_the_adp_file_artifact_surface() {
        let manifest: Value =
            serde_json::from_str(include_str!("../manifest.json")).expect("manifest json");
        assert_eq!(manifest["name"], "ADP Payroll");
        assert_eq!(manifest["version"], "1.0.0");
        assert_eq!(manifest["interface_version"], 1);
        assert_eq!(manifest["artifact_kind"], "wasm");
        assert_eq!(manifest["capabilities"], json!(["payroll.providers"]));
        let provider = &manifest["surface_profile"]["payroll_providers"][0];
        assert_eq!(provider["id"], "adp");
        assert_eq!(provider["display_name"], DISPLAY_NAME);
        assert_eq!(provider["handoff_mode"], "file_artifact");
        assert_eq!(provider["supports_connection_test"], true);
        assert_eq!(provider["supports_mapping_validation"], true);
        assert_eq!(provider["supports_status_reconciliation"], false);
        assert_eq!(provider["supports_worker_refresh"], false);
        assert_eq!(provider["secret_fields"], json!([]));
        assert_eq!(provider["pay_types"], json!([]));
        assert_eq!(provider["worker_identifier_label"], "ADP File #");
        assert!(provider["worker_identifier_hint"]
            .as_str()
            .unwrap()
            .to_lowercase()
            .contains("leading zeros"));
        assert!(provider["pay_code_hint"]
            .as_str()
            .unwrap()
            .contains("Regular Hours"));
        assert_eq!(provider["worker_identifier_format"], "slug");
        assert_eq!(provider["worker_identifier_max_len"], 32);
        assert_eq!(provider["worker_identifier_safe_prefix"], true);
        assert_eq!(provider["pay_code_format"], "slug");
        assert_eq!(provider["pay_code_max_len"], 20);
        assert_eq!(provider["pay_code_safe_prefix"], true);
        assert!(provider.get("connector_profile").is_none());
        assert!(provider.get("credential_bindings").is_none());

        let fields = provider["settings_fields"].as_array().unwrap();
        let keys: Vec<&str> = fields
            .iter()
            .map(|field| field["key"].as_str().unwrap())
            .collect();
        assert_eq!(keys, ["company_code", "batch_id", "pay_number"]);
        let company = &fields[0];
        assert_eq!(company["label"], "Company code");
        assert_eq!(company["required"], true);
        assert_eq!(company["format"], "alphanumeric");
        assert_eq!((company["min_len"].as_u64(), company["max_len"].as_u64()), (Some(3), Some(3)));
        assert_eq!(company["uppercase"], true);
        assert!(company.get("default").is_none());
        let batch = &fields[1];
        assert_eq!(batch["label"], "Batch ID");
        assert_eq!(batch["required"], false);
        assert_eq!(batch["format"], "alphanumeric");
        assert_eq!((batch["min_len"].as_u64(), batch["max_len"].as_u64()), (Some(1), Some(6)));
        assert_eq!(batch["uppercase"], false);
        assert!(batch.get("default").is_none());
        let pay = &fields[2];
        assert_eq!(pay["label"], "Pay number");
        assert_eq!(pay["required"], false);
        assert_eq!(pay["format"], "digits");
        assert_eq!((pay["min_len"].as_u64(), pay["max_len"].as_u64()), (Some(1), Some(2)));
        assert_eq!(pay["uppercase"], false);
        assert_eq!(pay["default"], "1");
    }

    #[test]
    fn settings_parse_normalizes_defaults_and_rejects_bad_values() {
        assert_eq!(
            parse_settings(Some(&json!({ "company_code": " ab1 " }))).expect("valid"),
            AdpSettings {
                company_code: "AB1".into(),
                batch_id: None,
                pay_number: "1".into(),
            }
        );
        assert_eq!(
            parse_settings(Some(&json!({
                "company_code": "AB1",
                "batch_id": " pb01 ",
                "pay_number": "02"
            })))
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
            json!([])
        ];
        for settings in invalid {
            assert!(
                parse_settings(Some(&settings)).is_err(),
                "expected invalid settings: {settings}"
            );
        }
        assert!(parse_settings(None).is_err());
        let unknown = parse_settings(Some(&json!({ "company_code": "AB1", "secret": "ghp_x" })))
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
        // Numbers and dates stay untouched; formula introducers get prefixed.
        assert_eq!(csv_cell("-1"), "-1");
        assert_eq!(csv_cell("-120.5"), "-120.5");
        assert_eq!(csv_cell("2026-10-22"), "2026-10-22");
        assert_eq!(csv_cell("-1+1"), "'-1+1");
        assert_eq!(csv_cell("\t=1+1"), "'\t=1+1");
        // The builder refuses formula introducers before a cell can hold one.
        assert!(validate_file_number("=1+1").is_err());
        assert!(validate_file_number("-1+2").is_err());
        assert!(validate_pay_code("=SUM(A1)").is_err());
        assert!(validate_pay_code("-A").is_err());
    }

    #[test]
    fn golden_fixture_matches_builder_bytes_and_hash() {
        let settings = settings_of(json!({ "company_code": "ab1" }));
        let rendered = render_adp_paydata(
            &golden_dataset(),
            &golden_workers(),
            &golden_codes(),
            &settings,
        )
        .expect("render");
        let bytes = rendered.bytes;
        assert_eq!(rendered.data_rows, 3);
        assert_eq!(bytes, GOLDEN_FIXTURE.as_bytes());
        assert_eq!(sha256_hex(&bytes), GOLDEN_SHA256);
        assert_eq!(sha256_hex(GOLDEN_FIXTURE.as_bytes()), GOLDEN_SHA256);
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
        let settings = settings_of(json!({
            "company_code": "ab1",
            "batch_id": "pb01",
            "pay_number": "2"
        }));
        let first = render_adp_paydata(&dataset, &workers, &codes, &settings).expect("first");
        let second = render_adp_paydata(&dataset, &workers, &codes, &settings).expect("second");
        assert_eq!(first.bytes, second.bytes);
        assert_eq!(sha256_hex(&first.bytes), sha256_hex(&second.bytes));
        let rows = parse_rows(&first.bytes);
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
        let dataset = json!({
            "period_from": "2026-01-25",
            "period_to": "2026-01-31",
            "timezone": "UTC",
            "total_minutes": 60,
            "worker_pay_code_totals": [
                {"user_id": uuid(10), "pay_code_key": "r", "minutes": 60}
            ]
        });
        let rendered = render_adp_paydata(
            &dataset,
            &[worker(&uuid(10), "000104")],
            &[code("r", "R")],
            &settings_of(json!({ "company_code": "AB1" })),
        )
        .expect("render");
        let rows = parse_rows(&rendered.bytes);
        assert_eq!(rows[1][1], "260131");
        assert_eq!(rows[1][3], "1");
    }

    #[test]
    fn rows_sort_by_file_number_byte_order_and_blank_zero_cells() {
        let dataset = json!({
            "period_from": "2026-03-01",
            "period_to": "2026-03-07",
            "timezone": "UTC",
            "total_minutes": 660,
            "worker_pay_code_totals": [
                {"user_id": uuid(1), "pay_code_key": "r", "minutes": 480},
                {"user_id": uuid(2), "pay_code_key": "r", "minutes": 60},
                {"user_id": uuid(3), "pay_code_key": "r", "minutes": 60},
                {"user_id": uuid(4), "pay_code_key": "r", "minutes": 60}
            ]
        });
        let workers = vec![
            worker(&uuid(1), "2"),
            worker(&uuid(2), "10"),
            worker(&uuid(3), "A-77"),
            worker(&uuid(4), "000104"),
        ];
        let rendered = render_adp_paydata(
            &dataset,
            &workers,
            &[code("r", "R")],
            &settings_of(json!({ "company_code": "AB1" })),
        )
        .expect("render");
        let rows = parse_rows(&rendered.bytes);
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

    fn multi_code_dataset(other_codes: &[(&str, i64)]) -> Value {
        let mut totals = vec![
            json!({"user_id": uuid(10), "pay_code_key": "r", "minutes": 60}),
            json!({"user_id": uuid(10), "pay_code_key": "o", "minutes": 30}),
        ];
        let mut total_minutes = 90;
        for &(work_type, minutes) in other_codes {
            total_minutes += minutes;
            totals.push(json!({
                "user_id": uuid(10),
                "pay_code_key": work_type,
                "minutes": minutes
            }));
        }
        json!({
            "period_from": "2026-03-01",
            "period_to": "2026-03-07",
            "timezone": "UTC",
            "total_minutes": total_minutes,
            "worker_pay_code_totals": totals
        })
    }

    fn multi_code_mappings(other_codes: &[(&str, i64)]) -> Vec<PayCodeInfo> {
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
        let workers = vec![worker(&uuid(10), "W1")];
        let codes = multi_code_mappings(&others);
        let rendered = render_adp_paydata(
            &dataset,
            &workers,
            &codes,
            &settings_of(json!({ "company_code": "AB1" })),
        )
        .expect("render");
        let rows = parse_rows(&rendered.bytes);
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
                    let previous =
                        found.insert(row[code_index].clone(), row[amount_index].clone());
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
        let workers = vec![worker(&uuid(10), "W1")];
        let codes = multi_code_mappings(&others);
        let rendered = render_adp_paydata(
            &dataset,
            &workers,
            &codes,
            &settings_of(json!({ "company_code": "AB1" })),
        )
        .expect("render");
        let rows = parse_rows(&rendered.bytes);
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
                    let previous =
                        found.insert(row[code_index].clone(), row[amount_index].clone());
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
        let rendered = render_adp_paydata(
            &golden_dataset(),
            &golden_workers(),
            &golden_codes(),
            &settings_of(json!({ "company_code": "AB1" })),
        )
        .expect("render");
        let rows = parse_rows(&rendered.bytes);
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
        let settings = settings_of(json!({ "company_code": "AB1" }));
        let dataset = golden_dataset();
        let err = render_adp_paydata(&dataset, &[], &[], &settings).expect_err("missing worker");
        assert!(
            matches!(err, RenderError::MissingMapping { kind: "worker", .. }),
            "{}",
            err.detail()
        );
        let err = render_adp_paydata(&dataset, &golden_workers(), &[], &settings)
            .expect_err("missing pay code");
        assert!(
            matches!(err, RenderError::MissingMapping { kind: "pay_code", .. }),
            "{}",
            err.detail()
        );

        let empty = json!({
            "period_from": "2026-03-01",
            "period_to": "2026-03-07",
            "timezone": "UTC",
            "total_minutes": 0,
            "worker_pay_code_totals": []
        });
        let rendered = render_adp_paydata(&empty, &[], &[], &settings).expect("header only");
        assert_eq!(
            String::from_utf8(rendered.bytes).expect("utf8"),
            format!("{}\n", HEADER_CELLS.join(","))
        );
        assert_eq!(rendered.data_rows, 0);
    }

    #[test]
    fn builder_refuses_invalid_settings_and_mapping_shapes() {
        let dataset = multi_code_dataset(&[("alpha", 10)]);
        let workers = vec![worker(&uuid(10), "000104")];
        let codes = vec![code("r", "R"), code("o", "O"), code("alpha", "ALPHA")];

        let err = parse_settings(Some(&json!({ "company_code": "A" }))).expect_err("bad settings");
        assert!(err.contains("company_code"), "{err}");

        let duplicates = vec![worker(&uuid(10), "000104"), worker(&uuid(11), "000104")];
        let err = render_adp_paydata(
            &dataset,
            &duplicates,
            &codes,
            &settings_of(json!({ "company_code": "AB1" })),
        )
        .expect_err("duplicate file number");
        assert!(
            matches!(&err, RenderError::Validation(message) if message.contains("000104") && message.contains("multiple workers")),
            "{}",
            err.detail()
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
            &settings_of(json!({ "company_code": "AB1" })),
        )
        .expect_err("structural pay code");
        assert!(
            matches!(&err, RenderError::Validation(message) if message.contains("Regular Hours")),
            "{}",
            err.detail()
        );

        let bad_worker = vec![worker(&uuid(10), "-1+1")];
        let err = render_adp_paydata(
            &dataset,
            &bad_worker,
            &codes,
            &settings_of(json!({ "company_code": "AB1" })),
        )
        .expect_err("formula file number");
        assert!(
            matches!(&err, RenderError::Validation(message) if message.contains("formula introducer")),
            "{}",
            err.detail()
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
        let workers = vec![worker(&uuid(10), "W1")];
        let codes = multi_code_mappings(&others);
        let settings = settings_of(json!({ "company_code": "AB1" }));

        let err = render_with_settings(
            &dataset,
            &workers,
            &codes,
            &settings,
            2,
            MAX_ADP_BYTES,
        )
        .expect_err("row cap");
        assert!(
            matches!(&err, RenderError::Validation(message) if message.contains("row limit")),
            "{}",
            err.detail()
        );
        assert!(render_with_settings(
            &dataset,
            &workers,
            &codes,
            &settings,
            3,
            MAX_ADP_BYTES
        )
        .is_ok());

        let err = render_with_settings(&dataset, &workers, &codes, &settings, MAX_ADP_ROWS, 60)
            .expect_err("byte cap");
        assert!(
            matches!(&err, RenderError::Validation(message) if message.contains("byte limit")),
            "{}",
            err.detail()
        );
        assert_eq!(MAX_ADP_ROWS, 5_000);
        assert_eq!(MAX_ADP_BYTES, 1_000_000);
        assert!(MAX_ADP_BYTES < MAX_REPLY_BYTES);
    }

    #[test]
    fn validate_mappings_itemises_worker_settings_and_pay_code_issues() {
        let mut req = request("validate_mappings");
        req["context"]["settings"] = json!({ "company_code": "AB1" });
        req["workers"] = json!([
            {"user_id": uuid(10), "provider_worker_id": "000104"},
            {"user_id": uuid(11), "provider_worker_id": "000104"},
            {"user_id": uuid(12), "provider_worker_id": "  "},
            {"user_id": uuid(13), "provider_worker_id": "bad id"}
        ]);
        req["pay_codes"] = json!([
            {"source_key": "remote", "provider_pay_code": "shift"},
            {"source_key": "bad_code", "provider_pay_code": "=SUM(A1)"},
            {"source_key": "structural", "provider_pay_code": "Regular Hours"},
            {"source_key": "empty", "provider_pay_code": "  "}
        ]);
        let out = reply(&req);
        assert_eq!(out["ok"], true, "reply: {out}");
        let issues: Vec<String> = out["issues"]
            .as_array()
            .unwrap()
            .iter()
            .map(|v| v.as_str().unwrap().to_string())
            .collect();
        let joined = issues.join("\n");
        assert!(joined.contains("multiple workers") && joined.contains("000104"));
        assert!(joined.contains(&uuid(10)));
        assert!(joined.contains(&uuid(11)));
        assert!(joined.contains(&uuid(12)));
        assert!(joined.contains(&uuid(13)));
        for key in ["bad_code", "structural", "empty"] {
            assert!(joined.contains(key), "missing issue for {key}: {joined}");
        }
        assert!(joined.contains("Regular Hours"));
        assert!(joined.contains("formula introducer"));

        let bad_settings =
            reply_with_settings("validate_mappings", json!({ "company_code": "A" }));
        assert_eq!(bad_settings["ok"], true);
        let issues = bad_settings["issues"].as_array().unwrap();
        assert!(!issues.is_empty());
        assert!(issues
            .iter()
            .any(|issue| issue.as_str().unwrap().contains("company_code")));

        let clean = reply(&request("validate_mappings"));
        assert_eq!(clean["ok"], true);
        assert_eq!(clean["issues"], json!([]));

        let mut empty_req = request("validate_mappings");
        empty_req["workers"] = json!([]);
        empty_req["pay_codes"] = json!([]);
        let empty = reply(&empty_req);
        assert_eq!(empty["ok"], true);
        assert_eq!(empty["issues"], json!([]));
    }

    #[test]
    fn validate_mappings_caps_issue_list_with_a_summary_issue() {
        let mut req = request("validate_mappings");
        let workers: Vec<Value> = (0..150u128)
            .map(|index| {
                json!({
                    "user_id": uuid(1_000 + index),
                    "provider_worker_id": "  "
                })
            })
            .collect();
        req["workers"] = Value::Array(workers);
        req["pay_codes"] = json!([]);
        let out = reply(&req);
        assert_eq!(out["ok"], true);
        let issues = out["issues"].as_array().unwrap();
        assert_eq!(issues.len(), MAX_VALIDATION_ISSUES + 1);
        assert!(issues[..MAX_VALIDATION_ISSUES]
            .iter()
            .all(|issue| !issue.as_str().unwrap().contains("truncated")));
        let summary = issues.last().unwrap().as_str().unwrap();
        assert!(summary.contains("truncated") && summary.contains("50 more"));
    }

    #[test]
    fn connection_test_validates_locally_and_rejects_credentials() {
        let out = reply_with_settings("test_connection", json!({ "company_code": "ab1" }));
        assert_eq!(out["ok"], true);
        assert!(out["account"].is_null());
        let detail = out["detail"].as_str().unwrap().to_lowercase();
        assert!(detail.contains("no network"));
        assert!(detail.contains("import"));

        let out = reply_with_settings("test_connection", json!({ "company_code": "X" }));
        assert_eq!(out["ok"], false);
        assert_eq!(out["error"]["code"], "configuration_error");
        assert!(out["error"]["detail"]
            .as_str()
            .unwrap()
            .contains("company_code"));

        let mut req = request("test_connection");
        req["context"]["credentials"] = json!({ "api_key": "super-secret-value" });
        let out = reply(&req);
        assert_eq!(out["ok"], false);
        assert_eq!(out["error"]["code"], "configuration_error");
        let detail = out["error"]["detail"].as_str().unwrap();
        assert!(detail.contains("no stored credentials"));
        assert!(!out.to_string().contains("super-secret-value"));

        let mut req = request("test_connection");
        req["context"]["credential_fields"] = json!(["api_key"]);
        let out = reply(&req);
        assert_eq!(out["ok"], false);
        assert_eq!(out["error"]["code"], "configuration_error");
        let detail = out["error"]["detail"].as_str().unwrap();
        assert!(detail.contains("no stored credentials"));
        assert!(!out.to_string().contains("super-secret-value"));

        let mut req = request("generate_artifact");
        req["context"]["credential_fields"] = json!(["api_key"]);
        let out = reply(&req);
        assert_eq!(out["ok"], false);
        assert_eq!(out["error"]["code"], "configuration_error");
    }

    #[test]
    fn generate_artifact_uses_the_deterministic_filename_type_and_hash() {
        let out = reply_with_settings("generate_artifact", json!({ "company_code": "ab1" }));
        assert_eq!(out["ok"], true, "reply: {out}");
        assert_eq!(out["filename"], "PRAB1EPI.csv");
        assert_eq!(out["content_type"], "text/csv; charset=utf-8");
        let content = out["content"].as_str().unwrap();
        assert_eq!(content, GOLDEN_FIXTURE);
        assert_eq!(out["content_bytes"], content.len());
        assert_eq!(out["worker_rows"], 3);
        assert_eq!(sha256_hex(content.as_bytes()), GOLDEN_SHA256);

        let bad_settings = reply_with_settings("generate_artifact", json!({ "company_code": "A" }));
        assert_eq!(bad_settings["ok"], false);
        assert_eq!(bad_settings["error"]["code"], "validation_rejected");
        assert!(bad_settings["error"]["detail"]
            .as_str()
            .unwrap()
            .contains("ADP settings are invalid"));

        let mut req = request("generate_artifact");
        req["workers"][0]["provider_worker_id"] = json!("=1+1");
        let bad_mapping = reply(&req);
        assert_eq!(bad_mapping["ok"], false);
        assert_eq!(bad_mapping["error"]["code"], "validation_rejected");
    }

    #[test]
    fn submit_and_fetch_status_explain_the_file_only_handoff() {
        let out = reply(&request("submit"));
        assert_eq!(out["ok"], false);
        assert_eq!(out["error"]["code"], "configuration_error");
        let detail = out["error"]["detail"].as_str().unwrap().to_lowercase();
        assert!(detail.contains("file-only") && detail.contains("import"));

        let out = reply(&request("fetch_status"));
        assert_eq!(out["ok"], false);
        assert_eq!(out["error"]["code"], "configuration_error");
        let detail = out["error"]["detail"].as_str().unwrap().to_lowercase();
        assert!(detail.contains("no provider-side status"));
        assert!(detail.contains("workforce now"));
    }

    #[test]
    fn malformed_requests_return_typed_errors() {
        for bytes in [b"not json".as_slice(), br#"{"method":"generate_artifact""#.as_slice()] {
            let out: Value = serde_json::from_slice(&handle(bytes)).expect("reply parses");
            assert_eq!(out["ok"], false);
            assert_eq!(out["error"]["code"], "configuration_error");
        }
        let out = reply(&json!({
            "method": "generate_artifact",
            "provider": {"pay_types": []},
            "context": {"settings": {"company_code": "AB1"}}
        }));
        assert_eq!(out["ok"], false);
        assert_eq!(out["error"]["code"], "configuration_error");

        let out = reply(&request("unknown_method"));
        assert_eq!(out["ok"], false);
        assert_eq!(out["error"]["code"], "configuration_error");
        assert!(out["error"]["detail"]
            .as_str()
            .unwrap()
            .contains("unknown method"));
    }
}
