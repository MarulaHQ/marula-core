//! First-party Gusto payroll provider plugin (issue #486).
//!
//! Surfaces ONE documented Gusto handoff: the Smart Import payroll-hours CSV.
//! The plugin maps Marula workers to Gusto employee ids and Marula pay codes to
//! Gusto hours columns, emits deterministic CSV bytes with whole-minute to
//! decimal-hour rounding, and refuses invalid mappings with typed errors. It is
//! file-only: `submit` and `fetch_status` return a configuration error, matching
//! the generic CSV provider. No network call, credential or payroll execution
//! happens here.
//!
//! ## Deterministic CSV contract
//!
//! Columns, fixed order: `Last Name`, `First Name`, `Gusto Employee ID`, then
//! the declared pay-type columns (`pay_types` from the manifest, sent by the
//! host bridge) in declaration order.
//!
//! - UTF-8, no BOM, LF line endings, RFC 4180 quoting, trailing newline.
//! - One row per mapped worker with at least one positive approved minute in
//!   the period, sorted by `(provider_worker_id, user_id)` byte order.
//! - Minutes are converted to hours with each row/pay-type value rounded
//!   half-up to 0.01 hour using integer arithmetic:
//!   `hundredths = (minutes * 100 + 30) / 60`.
//! - A zero-minute cell is BLANK, never `0`: Gusto Smart Import documents that
//!   zeros override existing hours while blank cells leave them unchanged.
//! - Names come from the worker display name split at the last whitespace
//!   token; the Gusto employee id is the mapping's `provider_worker_id`.

#![cfg_attr(not(test), no_std)]

extern crate alloc;

use alloc::format;
use alloc::string::{String, ToString};
use alloc::vec;
use alloc::vec::Vec;
use serde_json::{json, Value};

/// Hard ceiling on the generated CSV content so the JSON reply stays under the
/// plugin ABI v1 1 MiB output cap.
pub const MAX_CSV_BYTES: usize = 1_000_000;
const MAX_EMPLOYEE_ID_LEN: usize = 32;

struct PayType {
    code: String,
    column: String,
}

struct WorkerInfo {
    user_id: String,
    provider_worker_id: String,
    display_name: String,
}

fn err(code: &str, detail: &str) -> Value {
    json!({"ok": false, "error": {"code": code, "detail": detail}})
}

fn req_str<'a>(obj: &'a Value, key: &str) -> Option<&'a str> {
    obj.get(key).and_then(Value::as_str).map(str::trim)
}

fn parse_pay_types(root: &Value) -> Result<Vec<PayType>, Value> {
    let provider = root.get("provider").unwrap_or(&Value::Null);
    let types = provider
        .get("pay_types")
        .and_then(Value::as_array)
        .ok_or_else(|| err("configuration_error", "provider.pay_types is missing"))?;
    if types.is_empty() {
        return Err(err("configuration_error", "provider.pay_types is empty"));
    }
    let mut out = Vec::with_capacity(types.len());
    let mut seen_codes: Vec<&str> = Vec::new();
    for entry in types {
        let code = entry
            .get("code")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .ok_or_else(|| err("configuration_error", "pay type code is missing"))?;
        let column = entry
            .get("column")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .ok_or_else(|| err("configuration_error", "pay type column is missing"))?;
        if seen_codes.contains(&code) {
            return Err(err(
                "configuration_error",
                &format!("pay type code {code:?} is declared twice"),
            ));
        }
        seen_codes.push(code);
        out.push(PayType {
            code: code.to_string(),
            column: column.to_string(),
        });
    }
    Ok(out)
}

fn parse_workers(root: &Value) -> Result<Vec<WorkerInfo>, Value> {
    let workers = root
        .get("workers")
        .and_then(Value::as_array)
        .ok_or_else(|| err("configuration_error", "workers is missing"))?;
    let mut out = Vec::with_capacity(workers.len());
    for worker in workers {
        let user_id = req_str(worker, "user_id")
            .filter(|s| !s.is_empty())
            .ok_or_else(|| err("configuration_error", "worker user_id is missing"))?;
        let provider_worker_id = req_str(worker, "provider_worker_id")
            .unwrap_or("")
            .to_string();
        let display_name = req_str(worker, "display_name").unwrap_or("").to_string();
        out.push(WorkerInfo {
            user_id: user_id.to_string(),
            provider_worker_id,
            display_name,
        });
    }
    Ok(out)
}

struct PayCodeInfo {
    source_key: String,
    provider_pay_code: String,
}

fn parse_pay_codes(root: &Value) -> Result<Vec<PayCodeInfo>, Value> {
    let codes = root
        .get("pay_codes")
        .and_then(Value::as_array)
        .ok_or_else(|| err("configuration_error", "pay_codes is missing"))?;
    let mut out = Vec::with_capacity(codes.len());
    for code in codes {
        let source_key = req_str(code, "source_key")
            .filter(|s| !s.is_empty())
            .ok_or_else(|| err("configuration_error", "pay code source_key is missing"))?;
        let provider_pay_code = req_str(code, "provider_pay_code").unwrap_or("").to_string();
        out.push(PayCodeInfo {
            source_key: source_key.to_string(),
            provider_pay_code,
        });
    }
    Ok(out)
}

fn validate_workers_and_codes(
    workers: &[WorkerInfo],
    pay_codes: &[PayCodeInfo],
    pay_types: &[PayType],
) -> Vec<String> {
    let mut issues = Vec::new();
    if workers.is_empty() {
        issues.push("no worker mappings are configured".to_string());
    }
    for worker in workers {
        let id = worker.provider_worker_id.trim();
        let valid = !id.is_empty()
            && id.len() <= MAX_EMPLOYEE_ID_LEN
            && id.chars().all(|c| c.is_ascii_digit());
        if !valid {
            issues.push(format!(
                "worker {}: Gusto employee ID must be 1-{MAX_EMPLOYEE_ID_LEN} digits",
                worker.user_id
            ));
        }
    }
    if pay_codes.is_empty() {
        issues.push("no pay-code mappings are configured".to_string());
    }
    for code in pay_codes {
        let mapped = code.provider_pay_code.trim();
        if mapped.is_empty() {
            issues.push(format!(
                "pay code `{}`: provider pay code is empty",
                code.source_key
            ));
        } else if !pay_types.iter().any(|t| t.code == mapped) {
            issues.push(format!(
                "pay code `{}`: `{mapped}` is not a declared Gusto pay type",
                code.source_key
            ));
        }
    }
    issues
}

/// Half-up round whole minutes to hundredths of an hour and trim trailing
/// zeros, using integer arithmetic only.
pub fn decimal_hours(minutes: i64) -> String {
    if minutes <= 0 {
        return String::new();
    }
    let hundredths = (minutes.saturating_mul(100).saturating_add(30)) / 60;
    let whole = hundredths / 100;
    let frac = hundredths % 100;
    if frac == 0 {
        return format!("{whole}");
    }
    let mut frac_str = format!("{frac:02}");
    while frac_str.ends_with('0') {
        frac_str.pop();
    }
    format!("{whole}.{frac_str}")
}

fn split_name(display_name: &str) -> (String, String) {
    let trimmed = display_name.trim();
    if trimmed.is_empty() {
        return (String::new(), String::new());
    }
    match trimmed.rsplit_once(char::is_whitespace) {
        Some((first, last)) => (first.trim().to_string(), last.trim().to_string()),
        None => (trimmed.to_string(), String::new()),
    }
}

fn csv_cell(value: &str) -> String {
    let safe = match value.chars().next() {
        Some('=' | '+' | '-' | '@') => format!("'{value}"),
        _ => value.to_string(),
    };
    if safe.contains(|c| matches!(c, ',' | '"' | '\n' | '\r')) {
        let mut out = String::with_capacity(safe.len() + 2);
        out.push('"');
        for ch in safe.chars() {
            if ch == '"' {
                out.push('"');
            }
            out.push(ch);
        }
        out.push('"');
        out
    } else {
        safe
    }
}

fn generate_csv(root: &Value) -> Result<Value, Value> {
    let pay_types = parse_pay_types(root)?;
    let workers = parse_workers(root)?;
    let pay_codes = parse_pay_codes(root)?;
    let issues = validate_workers_and_codes(&workers, &pay_codes, &pay_types);
    if !issues.is_empty() {
        return Err(err("validation_rejected", &issues.join("; ")));
    }

    // source_key -> pay type index
    let mut code_to_index: Vec<(String, usize)> = Vec::new();
    for code in &pay_codes {
        let idx = pay_types
            .iter()
            .position(|t| t.code == code.provider_pay_code.trim())
            .ok_or_else(|| {
                err(
                    "validation_rejected",
                    &format!(
                        "pay code `{}`: `{}` is not a declared Gusto pay type",
                        code.source_key, code.provider_pay_code
                    ),
                )
            })?;
        if code_to_index.iter().any(|(key, _)| key == &code.source_key) {
            return Err(err(
                "validation_rejected",
                &format!("pay code `{}` is mapped twice", code.source_key),
            ));
        }
        code_to_index.push((code.source_key.clone(), idx));
    }

    let dataset = root
        .get("dataset")
        .ok_or_else(|| err("validation_rejected", "dataset is missing"))?;
    let period_from = req_str(dataset, "period_from")
        .filter(|s| !s.is_empty())
        .ok_or_else(|| err("validation_rejected", "dataset.period_from is missing"))?;
    let period_to = req_str(dataset, "period_to")
        .filter(|s| !s.is_empty())
        .ok_or_else(|| err("validation_rejected", "dataset.period_to is missing"))?;
    let totals = dataset
        .get("worker_pay_code_totals")
        .and_then(Value::as_array)
        .ok_or_else(|| {
            err(
                "validation_rejected",
                "dataset.worker_pay_code_totals is missing",
            )
        })?;

    // user_id -> worker info
    let worker_for =
        |user_id: &str| -> Option<&WorkerInfo> { workers.iter().find(|w| w.user_id == user_id) };

    // Accumulate minutes per (user_id, pay_type index).
    let mut rows_by_worker: Vec<(String, Vec<i64>)> = Vec::new();
    for total in totals {
        let user_id = req_str(total, "user_id")
            .ok_or_else(|| err("validation_rejected", "total user_id is missing"))?;
        let pay_code_key = req_str(total, "pay_code_key")
            .ok_or_else(|| err("validation_rejected", "total pay_code_key is missing"))?;
        let minutes = total
            .get("minutes")
            .and_then(Value::as_i64)
            .ok_or_else(|| err("validation_rejected", "total minutes is missing"))?;
        if minutes < 0 {
            return Err(err(
                "validation_rejected",
                "a worker pay-code total has negative minutes",
            ));
        }
        if minutes == 0 {
            continue;
        }
        let worker = worker_for(user_id).ok_or_else(|| {
            err(
                "validation_rejected",
                &format!("approved time references unmapped worker {user_id}"),
            )
        })?;
        if !worker
            .provider_worker_id
            .chars()
            .all(|c| c.is_ascii_digit())
        {
            return Err(err(
                "validation_rejected",
                &format!("worker {user_id} has an invalid Gusto employee ID"),
            ));
        }
        let pay_idx = code_to_index
            .iter()
            .find(|(key, _)| key == pay_code_key)
            .map(|(_, idx)| *idx)
            .ok_or_else(|| {
                err(
                    "validation_rejected",
                    &format!("approved time references unmapped pay code `{pay_code_key}`"),
                )
            })?;
        let row = if let Some(existing) = rows_by_worker.iter_mut().find(|(id, _)| id == user_id) {
            existing
        } else {
            rows_by_worker.push((user_id.to_string(), vec![0i64; pay_types.len()]));
            rows_by_worker.last_mut().expect("just pushed")
        };
        row.1[pay_idx] = row.1[pay_idx].saturating_add(minutes);
    }

    // Sort by (provider_worker_id, user_id) byte order.
    rows_by_worker.sort_by(|(a_id, a_mins), (b_id, b_mins)| {
        let a_worker = worker_for(a_id).expect("validated");
        let b_worker = worker_for(b_id).expect("validated");
        a_worker
            .provider_worker_id
            .cmp(&b_worker.provider_worker_id)
            .then_with(|| a_id.cmp(b_id))
            .then_with(|| a_mins.cmp(b_mins))
    });

    let mut header = String::from("Last Name,First Name,Gusto Employee ID");
    for pay_type in &pay_types {
        header.push(',');
        header.push_str(&csv_cell(&pay_type.column));
    }
    let mut content = String::new();
    content.push_str(&header);
    content.push('\n');

    for (user_id, minutes_by_type) in &rows_by_worker {
        let worker = worker_for(user_id).expect("validated");
        let (first, last) = split_name(&worker.display_name);
        content.push_str(&csv_cell(&last));
        content.push(',');
        content.push_str(&csv_cell(&first));
        content.push(',');
        content.push_str(&csv_cell(&worker.provider_worker_id));
        for minutes in minutes_by_type {
            content.push(',');
            if *minutes > 0 {
                content.push_str(&decimal_hours(*minutes));
            }
        }
        content.push('\n');
        if content.len() > MAX_CSV_BYTES {
            return Err(err(
                "validation_rejected",
                &format!(
                    "generated Gusto CSV exceeds the {MAX_CSV_BYTES}-byte plugin reply limit; shorten the period or reduce the worker/pay-type set"
                ),
            ));
        }
    }

    if content.len() > MAX_CSV_BYTES {
        return Err(err(
            "validation_rejected",
            &format!(
                "generated Gusto CSV is {} bytes, above the {MAX_CSV_BYTES}-byte plugin reply limit",
                content.len()
            ),
        ));
    }

    Ok(json!({
        "ok": true,
        "filename": format!("gusto-payroll-{period_from}-to-{period_to}.csv"),
        "content_type": "text/csv; charset=utf-8",
        "content": content,
        "content_bytes": content.len(),
        "worker_rows": rows_by_worker.len(),
    }))
}

fn handle_value(root: &Value) -> Value {
    let method = req_str(root, "method").unwrap_or("");
    match method {
        "test_connection" => {
            if let Some(creds) = root
                .get("context")
                .and_then(|c| c.get("credentials"))
                .and_then(Value::as_object)
                .filter(|m| !m.is_empty())
            {
                let _ = creds.len();
                return err(
                    "configuration_error",
                    "Gusto Smart Import is a file-only surface and accepts no stored credentials",
                );
            }
            match parse_pay_types(root) {
                Ok(_) => json!({
                    "ok": true,
                    "detail": "the Gusto Smart Import provider needs no remote connection; create the CSV locally and upload it in Gusto",
                    "account": null
                }),
                Err(e) => e,
            }
        }
        "validate_mappings" => {
            let pay_types = match parse_pay_types(root) {
                Ok(t) => t,
                Err(e) => return e,
            };
            let workers = match parse_workers(root) {
                Ok(w) => w,
                Err(e) => return e,
            };
            let pay_codes = match parse_pay_codes(root) {
                Ok(c) => c,
                Err(e) => return e,
            };
            let issues = validate_workers_and_codes(&workers, &pay_codes, &pay_types);
            json!({"ok": true, "issues": issues})
        }
        "generate_artifact" => match generate_csv(root) {
            Ok(value) => value,
            Err(e) => e,
        },
        "submit" => err(
            "configuration_error",
            "the Gusto provider generates a downloadable Smart Import CSV and does not accept API submission",
        ),
        "fetch_status" => err(
            "configuration_error",
            "the Gusto provider has no provider-side status; download the Smart Import CSV and import it in Gusto",
        ),
        other => err(
            "configuration_error",
            &format!("unknown method `{other}`"),
        ),
    }
}

fn handle(input: &[u8]) -> Vec<u8> {
    let value: Result<Value, _> = serde_json::from_slice(input);
    let output = match value {
        Ok(root) => handle_value(&root),
        Err(_) => err("configuration_error", "request is not valid JSON"),
    };
    serde_json::to_vec(&output).unwrap_or_else(|_| {
        let fallback = err("configuration_error", "failed to serialize plugin reply");
        serde_json::to_vec(&fallback).unwrap_or_else(|_| b"{\"ok\":false}".to_vec())
    })
}

#[cfg(target_arch = "wasm32")]
marula_pdk::plugin!(handle);

#[cfg(test)]
mod tests {
    use super::*;

    fn request(method: &str) -> Value {
        json!({
            "method": method,
            "provider": {
                "key": "gusto",
                "pay_types": [
                    {"code": "regular", "label": "Regular hours", "column": "Regular Hours"},
                    {"code": "overtime", "label": "Overtime hours", "column": "Overtime Hours"},
                    {"code": "double_overtime", "label": "Double overtime hours", "column": "Double Overtime Hours"},
                    {"code": "vacation", "label": "Vacation hours", "column": "Vacation Hours"},
                    {"code": "sick", "label": "Sick hours", "column": "Sick Hours"},
                    {"code": "holiday", "label": "Holiday hours", "column": "Holiday Hours"}
                ]
            },
            "context": {"connection_id": "00000000-0000-0000-0000-000000000001", "settings": {}},
            "workers": [
                {"user_id": "u-1", "provider_worker_id": "7757869431", "display_name": "Maria Lopez"},
                {"user_id": "u-2", "provider_worker_id": "100200300", "display_name": "Sam O'Connor"}
            ],
            "pay_codes": [
                {"source_key": "support", "provider_pay_code": "regular"},
                {"source_key": "after_hours", "provider_pay_code": "overtime"},
                {"source_key": "leave", "provider_pay_code": "vacation"}
            ],
            "dataset": {
                "period_from": "2026-01-05",
                "period_to": "2026-01-18",
                "timezone": "America/New_York",
                "total_minutes": 1050,
                "worker_pay_code_totals": [
                    {"user_id": "u-2", "pay_code_key": "support", "minutes": 300},
                    {"user_id": "u-1", "pay_code_key": "after_hours", "minutes": 390},
                    {"user_id": "u-1", "pay_code_key": "support", "minutes": 30},
                    {"user_id": "u-1", "pay_code_key": "leave", "minutes": 0}
                ]
            }
        })
    }

    #[test]
    fn decimal_hours_rounds_half_up_to_hundredths() {
        assert_eq!(decimal_hours(0), "");
        assert_eq!(decimal_hours(30), "0.5");
        assert_eq!(decimal_hours(450), "7.5");
        assert_eq!(decimal_hours(1), "0.02");
        assert_eq!(decimal_hours(3), "0.05");
        assert_eq!(decimal_hours(300), "5");
        assert_eq!(decimal_hours(480), "8");
    }

    #[test]
    fn generate_artifact_emits_deterministic_csv() {
        let out = handle_value(&request("generate_artifact"));
        assert_eq!(out["ok"], true, "reply: {out}");
        let expected = "Last Name,First Name,Gusto Employee ID,Regular Hours,Overtime Hours,Double Overtime Hours,Vacation Hours,Sick Hours,Holiday Hours\nO'Connor,Sam,100200300,5,,,,,\nLopez,Maria,7757869431,0.5,6.5,,,,\n";
        assert_eq!(out["content"], expected);
        let reply = handle(&serde_json::to_vec(&request("generate_artifact")).unwrap());
        let again: Value = serde_json::from_slice(&reply).unwrap();
        assert_eq!(again["content"], expected);
        assert_eq!(
            out["filename"],
            "gusto-payroll-2026-01-05-to-2026-01-18.csv"
        );
    }

    #[test]
    fn generate_artifact_blanks_zero_and_sorts_by_employee_id() {
        let out = handle_value(&request("generate_artifact"));
        let content = out["content"].as_str().unwrap();
        let lines: Vec<&str> = content.lines().collect();
        assert_eq!(lines.len(), 3);
        assert!(lines[1].starts_with("O'Connor,Sam,100200300"));
        assert!(lines[2].starts_with("Lopez,Maria,7757869431"));
        assert!(content.contains(",0.5,6.5,,,,\n"));
    }

    #[test]
    fn golden_fixture_matches_the_generator() {
        let out = handle_value(&request("generate_artifact"));
        assert_eq!(
            out["content"],
            include_str!("../tests/golden/gusto-smart-import.csv")
        );
    }

    #[test]
    fn invalid_worker_id_is_refused_by_validation_and_generation() {
        let mut req = request("validate_mappings");
        req["workers"][0]["provider_worker_id"] = json!("Maria");
        let out = handle_value(&req);
        assert_eq!(out["ok"], true);
        let issues = out["issues"].as_array().unwrap();
        assert_eq!(issues.len(), 1);
        assert!(issues[0].as_str().unwrap().contains("digits"));
        let generated = handle_value(&request("generate_artifact"));
        assert_eq!(generated["ok"], true);
        let mut req = request("generate_artifact");
        req["workers"][0]["provider_worker_id"] = json!("Maria");
        let refused = handle_value(&req);
        assert_eq!(refused["ok"], false);
        assert_eq!(refused["error"]["code"], "validation_rejected");
    }

    #[test]
    fn unknown_pay_code_is_refused() {
        let mut req = request("validate_mappings");
        req["pay_codes"][0]["provider_pay_code"] = json!("tips");
        let out = handle_value(&req);
        let issues = out["issues"].as_array().unwrap();
        assert_eq!(issues.len(), 1);
        assert!(issues[0].as_str().unwrap().contains("tips"));
    }

    #[test]
    fn file_only_submit_and_status_return_configuration_errors() {
        for method in ["submit", "fetch_status"] {
            let out = handle_value(&request(method));
            assert_eq!(out["ok"], false);
            assert_eq!(out["error"]["code"], "configuration_error");
        }
    }

    #[test]
    fn credentials_are_refused() {
        let mut req = request("test_connection");
        req["context"]["credentials"] = json!({"api_key": "secret"});
        let out = handle_value(&req);
        assert_eq!(out["ok"], false);
        assert_eq!(out["error"]["code"], "configuration_error");
        assert!(!out.to_string().contains("secret"));
    }

    #[test]
    fn malformed_requests_return_typed_errors() {
        let out =
            handle_value(&json!({"method": "generate_artifact", "provider": {"pay_types": []}}));
        assert_eq!(out["ok"], false);
        assert_eq!(out["error"]["code"], "configuration_error");
        let raw = handle(b"not json");
        let parsed: Value = serde_json::from_slice(&raw).unwrap();
        assert_eq!(parsed["error"]["code"], "configuration_error");
    }
}
