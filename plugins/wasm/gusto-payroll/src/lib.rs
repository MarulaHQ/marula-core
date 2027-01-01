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

/// Hard ceiling on the generated CSV content before JSON wrapping.
pub const MAX_CSV_BYTES: usize = 1_000_000;
/// Plugin ABI v1 output cap: the complete JSON reply (including escaping) must
/// fit in this many bytes.
pub const MAX_REPLY_BYTES: usize = 1024 * 1024;
const MAX_EMPLOYEE_ID_LEN: usize = 32;

// --- minimal JSON reader (no serde in the guest: keeps the WASM tiny) ----------

#[derive(Debug, Clone, PartialEq)]
enum Json {
    Null,
    Bool(bool),
    Num(String),
    Str(String),
    Arr(Vec<Json>),
    Obj(Vec<(String, Json)>),
}

impl Json {
    fn get(&self, key: &str) -> Option<&Json> {
        match self {
            Json::Obj(pairs) => pairs.iter().find(|(k, _)| k == key).map(|(_, v)| v),
            _ => None,
        }
    }

    fn as_str(&self) -> Option<&str> {
        match self {
            Json::Str(s) => Some(s),
            _ => None,
        }
    }

    fn as_i64(&self) -> Option<i64> {
        match self {
            Json::Num(text) => text.parse().ok(),
            _ => None,
        }
    }

    fn as_array(&self) -> Option<&[Json]> {
        match self {
            Json::Arr(a) => Some(a),
            _ => None,
        }
    }

    fn as_object(&self) -> Option<&[(String, Json)]> {
        match self {
            Json::Obj(o) => Some(o),
            _ => None,
        }
    }
}

struct Parser<'a> {
    bytes: &'a [u8],
    pos: usize,
}

impl<'a> Parser<'a> {
    fn new(bytes: &'a [u8]) -> Self {
        Self { bytes, pos: 0 }
    }

    fn parse(mut self) -> Result<Json, ()> {
        let value = self.value()?;
        self.skip_ws();
        if self.pos == self.bytes.len() {
            Ok(value)
        } else {
            Err(())
        }
    }

    fn skip_ws(&mut self) {
        while self.pos < self.bytes.len()
            && matches!(self.bytes[self.pos], b' ' | b'\t' | b'\n' | b'\r')
        {
            self.pos += 1;
        }
    }

    fn peek(&self) -> Option<u8> {
        self.bytes.get(self.pos).copied()
    }

    fn value(&mut self) -> Result<Json, ()> {
        self.skip_ws();
        match self.peek().ok_or(())? {
            b'{' => self.object(),
            b'[' => self.array(),
            b'"' => Ok(Json::Str(self.string()?)),
            b't' => self.literal(b"true", Json::Bool(true)),
            b'f' => self.literal(b"false", Json::Bool(false)),
            b'n' => self.literal(b"null", Json::Null),
            b'-' | b'0'..=b'9' => self.number(),
            _ => Err(()),
        }
    }

    fn literal(&mut self, text: &[u8], value: Json) -> Result<Json, ()> {
        if self.bytes.get(self.pos..self.pos + text.len()) == Some(text) {
            self.pos += text.len();
            Ok(value)
        } else {
            Err(())
        }
    }

    fn number(&mut self) -> Result<Json, ()> {
        let start = self.pos;
        if self.peek() == Some(b'-') {
            self.pos += 1;
        }
        match self.peek() {
            Some(b'0') => {
                self.pos += 1;
                if matches!(self.peek(), Some(b'0'..=b'9')) {
                    return Err(());
                }
            }
            Some(b'1'..=b'9') => {
                while matches!(self.peek(), Some(b'0'..=b'9')) {
                    self.pos += 1;
                }
            }
            _ => return Err(()),
        }
        if self.peek() == Some(b'.') {
            self.pos += 1;
            let frac_start = self.pos;
            while matches!(self.peek(), Some(b'0'..=b'9')) {
                self.pos += 1;
            }
            if self.pos == frac_start {
                return Err(());
            }
        }
        if matches!(self.peek(), Some(b'e' | b'E')) {
            self.pos += 1;
            if matches!(self.peek(), Some(b'+' | b'-')) {
                self.pos += 1;
            }
            let exp_start = self.pos;
            while matches!(self.peek(), Some(b'0'..=b'9')) {
                self.pos += 1;
            }
            if self.pos == exp_start {
                return Err(());
            }
        }
        let text = core::str::from_utf8(&self.bytes[start..self.pos]).map_err(|_| ())?;
        Ok(Json::Num(text.to_string()))
    }

    fn string(&mut self) -> Result<String, ()> {
        if self.peek() != Some(b'"') {
            return Err(());
        }
        self.pos += 1;
        let mut out = String::new();
        loop {
            let b = self.peek().ok_or(())?;
            self.pos += 1;
            match b {
                b'"' => return Ok(out),
                b'\\' => {
                    let esc = self.peek().ok_or(())?;
                    self.pos += 1;
                    match esc {
                        b'"' => out.push('"'),
                        b'\\' => out.push('\\'),
                        b'/' => out.push('/'),
                        b'b' => out.push('\u{0008}'),
                        b'f' => out.push('\u{000c}'),
                        b'n' => out.push('\n'),
                        b'r' => out.push('\r'),
                        b't' => out.push('\t'),
                        b'u' => {
                            let code = self.hex4()?;
                            if (0xD800..=0xDBFF).contains(&code) {
                                // Surrogate pair: expect a following \uXXXX low half.
                                if self.peek() != Some(b'\\') {
                                    return Err(());
                                }
                                self.pos += 1;
                                if self.peek() != Some(b'u') {
                                    return Err(());
                                }
                                self.pos += 1;
                                let low = self.hex4()?;
                                if !(0xDC00..=0xDFFF).contains(&low) {
                                    return Err(());
                                }
                                let scalar = 0x10000 + ((code - 0xD800) << 10) + (low - 0xDC00);
                                out.push(char::from_u32(scalar).ok_or(())?);
                            } else {
                                out.push(char::from_u32(code).ok_or(())?);
                            }
                        }
                        _ => return Err(()),
                    }
                }
                b if b < 0x20 => return Err(()),
                _ => {
                    // Decode one UTF-8 scalar starting at the previous byte.
                    let start = self.pos - 1;
                    let width = utf8_width(b).ok_or(())?;
                    if start + width > self.bytes.len() {
                        return Err(());
                    }
                    let chunk = &self.bytes[start..start + width];
                    let s = core::str::from_utf8(chunk).map_err(|_| ())?;
                    out.push_str(s);
                    self.pos = start + width;
                }
            }
        }
    }

    fn hex4(&mut self) -> Result<u32, ()> {
        let mut value = 0u32;
        for _ in 0..4 {
            let b = self.peek().ok_or(())?;
            self.pos += 1;
            let digit = match b {
                b'0'..=b'9' => (b - b'0') as u32,
                b'a'..=b'f' => (b - b'a' + 10) as u32,
                b'A'..=b'F' => (b - b'A' + 10) as u32,
                _ => return Err(()),
            };
            value = value * 16 + digit;
        }
        Ok(value)
    }

    fn array(&mut self) -> Result<Json, ()> {
        self.pos += 1; // [
        let mut items = Vec::new();
        self.skip_ws();
        if self.peek() == Some(b']') {
            self.pos += 1;
            return Ok(Json::Arr(items));
        }
        loop {
            items.push(self.value()?);
            self.skip_ws();
            match self.peek() {
                Some(b',') => {
                    self.pos += 1;
                }
                Some(b']') => {
                    self.pos += 1;
                    return Ok(Json::Arr(items));
                }
                _ => return Err(()),
            }
        }
    }

    fn object(&mut self) -> Result<Json, ()> {
        self.pos += 1; // {
        let mut pairs = Vec::new();
        self.skip_ws();
        if self.peek() == Some(b'}') {
            self.pos += 1;
            return Ok(Json::Obj(pairs));
        }
        loop {
            self.skip_ws();
            let key = self.string()?;
            self.skip_ws();
            if self.peek() != Some(b':') {
                return Err(());
            }
            self.pos += 1;
            let value = self.value()?;
            pairs.push((key, value));
            self.skip_ws();
            match self.peek() {
                Some(b',') => {
                    self.pos += 1;
                }
                Some(b'}') => {
                    self.pos += 1;
                    return Ok(Json::Obj(pairs));
                }
                _ => return Err(()),
            }
        }
    }
}

fn utf8_width(first: u8) -> Option<usize> {
    match first {
        0x00..=0x7F => Some(1),
        0xC2..=0xDF => Some(2),
        0xE0..=0xEF => Some(3),
        0xF0..=0xF4 => Some(4),
        _ => None,
    }
}

fn parse_json(input: &[u8]) -> Result<Json, ()> {
    Parser::new(input).parse()
}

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

fn err(code: &str, detail: &str) -> String {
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

// --- domain logic --------------------------------------------------------------

struct PayType {
    code: String,
    column: String,
}

struct WorkerInfo {
    user_id: String,
    provider_worker_id: String,
    display_name: String,
}

fn req_str<'a>(obj: &'a Json, key: &str) -> Option<&'a str> {
    obj.get(key).and_then(Json::as_str).map(str::trim)
}

fn parse_pay_types(root: &Json) -> Result<Vec<PayType>, String> {
    let provider = root.get("provider").unwrap_or(&Json::Null);
    let types = provider
        .get("pay_types")
        .and_then(Json::as_array)
        .ok_or_else(|| err("configuration_error", "provider.pay_types is missing"))?;
    if types.is_empty() {
        return Err(err("configuration_error", "provider.pay_types is empty"));
    }
    let mut out = Vec::with_capacity(types.len());
    let mut seen_codes: Vec<&str> = Vec::new();
    for entry in types {
        let code = entry
            .get("code")
            .and_then(Json::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .ok_or_else(|| err("configuration_error", "pay type code is missing"))?;
        let column = entry
            .get("column")
            .and_then(Json::as_str)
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

fn parse_workers(root: &Json) -> Result<Vec<WorkerInfo>, String> {
    let workers = root
        .get("workers")
        .and_then(Json::as_array)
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

fn parse_pay_codes(root: &Json) -> Result<Vec<PayCodeInfo>, String> {
    let codes = root
        .get("pay_codes")
        .and_then(Json::as_array)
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

fn valid_worker_id(value: &str) -> bool {
    let id = value.trim();
    !id.is_empty()
        && id.len() <= MAX_EMPLOYEE_ID_LEN
        && id.chars().all(|c| c.is_ascii_alphanumeric())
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
        if !valid_worker_id(&worker.provider_worker_id) {
            issues.push(format!(
                "worker {}: Gusto employee ID must be 1-{MAX_EMPLOYEE_ID_LEN} letters or digits",
                worker.user_id
            ));
        }
    }
    let mut mappings: Vec<(&str, &str)> = workers
        .iter()
        .map(|worker| (worker.provider_worker_id.trim(), worker.user_id.as_str()))
        .filter(|(provider_worker_id, _)| valid_worker_id(provider_worker_id))
        .collect();
    mappings.sort_by(|a, b| a.0.cmp(b.0).then_with(|| a.1.cmp(b.1)));
    let mut start = 0;
    while start < mappings.len() {
        let provider_worker_id = mappings[start].0;
        let mut end = start + 1;
        while end < mappings.len() && mappings[end].0 == provider_worker_id {
            end += 1;
        }
        for left in start..end {
            for right in (left + 1)..end {
                issues.push(format!(
                    "duplicate Gusto employee ID `{provider_worker_id}`: worker {} and worker {} are both mapped to it",
                    mappings[left].1, mappings[right].1
                ));
            }
        }
        start = end;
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

fn generate_csv(root: &Json) -> Result<String, String> {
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
        .and_then(Json::as_array)
        .ok_or_else(|| {
            err(
                "validation_rejected",
                "dataset.worker_pay_code_totals is missing",
            )
        })?;

    let worker_for =
        |user_id: &str| -> Option<&WorkerInfo> { workers.iter().find(|w| w.user_id == user_id) };

    // Accumulate minutes per (user_id, pay_type index).
    struct CsvRow {
        user_id: String,
        provider_worker_id: String,
        display_name: String,
        minutes: Vec<i64>,
    }
    let mut rows_by_worker: Vec<CsvRow> = Vec::new();
    for total in totals {
        let user_id = req_str(total, "user_id")
            .ok_or_else(|| err("validation_rejected", "total user_id is missing"))?;
        let pay_code_key = req_str(total, "pay_code_key")
            .ok_or_else(|| err("validation_rejected", "total pay_code_key is missing"))?;
        let minutes = total
            .get("minutes")
            .and_then(Json::as_i64)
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
        if !valid_worker_id(&worker.provider_worker_id) {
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
        let row_index = match rows_by_worker.iter().position(|row| row.user_id == user_id) {
            Some(index) => index,
            None => {
                rows_by_worker.push(CsvRow {
                    user_id: user_id.to_string(),
                    provider_worker_id: worker.provider_worker_id.clone(),
                    display_name: worker.display_name.clone(),
                    minutes: vec![0i64; pay_types.len()],
                });
                rows_by_worker.len() - 1
            }
        };
        rows_by_worker[row_index].minutes[pay_idx] =
            rows_by_worker[row_index].minutes[pay_idx].saturating_add(minutes);
    }

    // Sort by (provider_worker_id, user_id) byte order.
    rows_by_worker.sort_by(|a, b| {
        a.provider_worker_id
            .cmp(&b.provider_worker_id)
            .then_with(|| a.user_id.cmp(&b.user_id))
            .then_with(|| a.minutes.cmp(&b.minutes))
    });

    let mut header = String::from("Last Name,First Name,Gusto Employee ID");
    for pay_type in &pay_types {
        header.push(',');
        header.push_str(&csv_cell(&pay_type.column));
    }
    let mut content = String::new();
    content.push_str(&header);
    content.push('\n');

    for row in &rows_by_worker {
        let (first, last) = split_name(&row.display_name);
        content.push_str(&csv_cell(&last));
        content.push(',');
        content.push_str(&csv_cell(&first));
        content.push(',');
        content.push_str(&csv_cell(&row.provider_worker_id));
        for minutes in &row.minutes {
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

    Ok(ok_artifact(
        &format!("gusto-payroll-{period_from}-to-{period_to}.csv"),
        &content,
        rows_by_worker.len(),
    ))
}

fn handle_value(root: &Json) -> String {
    let method = req_str(root, "method").unwrap_or("");
    match method {
        "test_connection" => {
            if let Some(creds) = root
                .get("context")
                .and_then(|c| c.get("credentials"))
                .and_then(Json::as_object)
                .filter(|m| !m.is_empty())
            {
                let _ = creds.len();
                return err(
                    "configuration_error",
                    "Gusto Smart Import is a file-only surface and accepts no stored credentials",
                );
            }
            match parse_pay_types(root) {
                Ok(_) => ok_test_connection(
                    "the Gusto Smart Import provider needs no remote connection; create the CSV locally and upload it in Gusto",
                ),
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
            ok_issues(&issues)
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
        other => err("configuration_error", &format!("unknown method `{other}`")),
    }
}

fn handle(input: &[u8]) -> Vec<u8> {
    let output = match parse_json(input) {
        Ok(root) => handle_value(&root),
        Err(()) => err("configuration_error", "request is not valid JSON"),
    };
    if output.len() > MAX_REPLY_BYTES {
        return err(
            "validation_rejected",
            &format!(
                "generated Gusto reply is {} bytes, above the {MAX_REPLY_BYTES}-byte plugin reply limit; shorten the period or reduce the worker/pay-type set",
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
    use serde_json::{json, Value};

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

    fn reply(value: &Value) -> Value {
        let bytes = handle(&serde_json::to_vec(value).unwrap());
        serde_json::from_slice(&bytes).expect("reply parses")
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
        let out = reply(&request("generate_artifact"));
        assert_eq!(out["ok"], true, "reply: {out}");
        let expected = "Last Name,First Name,Gusto Employee ID,Regular Hours,Overtime Hours,Double Overtime Hours,Vacation Hours,Sick Hours,Holiday Hours\nO'Connor,Sam,100200300,5,,,,,\nLopez,Maria,7757869431,0.5,6.5,,,,\n";
        assert_eq!(out["content"], expected);
        let again = reply(&request("generate_artifact"));
        assert_eq!(again["content"], expected);
        assert_eq!(
            out["filename"],
            "gusto-payroll-2026-01-05-to-2026-01-18.csv"
        );
    }

    #[test]
    fn golden_fixture_matches_the_generator() {
        let out = reply(&request("generate_artifact"));
        assert_eq!(
            out["content"],
            include_str!("../tests/golden/gusto-smart-import.csv")
        );
    }

    #[test]
    fn generate_artifact_blanks_zero_and_sorts_by_employee_id() {
        let out = reply(&request("generate_artifact"));
        let content = out["content"].as_str().unwrap();
        let lines: Vec<&str> = content.lines().collect();
        assert_eq!(lines.len(), 3);
        assert!(lines[1].starts_with("O'Connor,Sam,100200300"));
        assert!(lines[2].starts_with("Lopez,Maria,7757869431"));
        assert!(content.contains(",0.5,6.5,,,,\n"));
    }

    #[test]
    fn invalid_worker_id_is_refused_by_validation_and_generation() {
        let mut req = request("validate_mappings");
        req["workers"][0]["provider_worker_id"] = json!("Maria Lopez");
        let out = reply(&req);
        assert_eq!(out["ok"], true);
        let issues = out["issues"].as_array().unwrap();
        assert_eq!(issues.len(), 1);
        assert!(issues[0].as_str().unwrap().contains("letters or digits"));
        let mut req = request("generate_artifact");
        req["workers"][0]["provider_worker_id"] = json!("Maria Lopez");
        let refused = reply(&req);
        assert_eq!(refused["ok"], false);
        assert_eq!(refused["error"]["code"], "validation_rejected");
    }

    #[test]
    fn duplicate_gusto_employee_id_is_refused_by_validation_and_generation() {
        let mut validate = request("validate_mappings");
        validate["workers"][1]["provider_worker_id"] = json!("7757869431");
        let out = reply(&validate);
        assert_eq!(out["ok"], true, "reply: {out}");
        let issues = out["issues"].as_array().unwrap();
        assert_eq!(issues.len(), 1, "issues: {issues:?}");
        let issue = issues[0].as_str().unwrap();
        assert!(issue.contains("duplicate Gusto employee ID `7757869431`"));
        assert!(issue.contains("u-1") && issue.contains("u-2"), "{issue}");

        let mut generate = request("generate_artifact");
        generate["workers"][1]["provider_worker_id"] = json!("7757869431");
        let refused = reply(&generate);
        assert_eq!(refused["ok"], false);
        assert_eq!(refused["error"]["code"], "validation_rejected");
        let detail = refused["error"]["detail"].as_str().unwrap();
        assert!(detail.contains("u-1") && detail.contains("u-2"), "{detail}");
    }

    #[test]
    fn alphanumeric_worker_codes_are_accepted_and_preserved() {
        let mut validate = request("validate_mappings");
        validate["workers"][0]["provider_worker_id"] = json!("5G9934");
        let out = reply(&validate);
        assert_eq!(out["ok"], true, "reply: {out}");
        assert_eq!(out["issues"], json!([]));
        let mut generate = request("generate_artifact");
        generate["workers"][0]["provider_worker_id"] = json!("5G9934");
        let out = reply(&generate);
        assert_eq!(out["ok"], true, "reply: {out}");
        assert!(out["content"]
            .as_str()
            .unwrap()
            .contains("Lopez,Maria,5G9934,0.5,6.5,,,,\n"));
    }

    #[test]
    fn serialized_reply_above_the_abi_cap_is_refused() {
        let mut req = request("generate_artifact");
        let tricky = "\"".repeat(160);
        let mut workers = Vec::new();
        let mut totals = Vec::new();
        for index in 0..1600 {
            workers.push(json!({
                "user_id": format!("u-{index}"),
                "provider_worker_id": format!("W{index}"),
                "display_name": format!("{tricky} Last{index}")
            }));
            totals.push(json!({
                "user_id": format!("u-{index}"),
                "pay_code_key": "support",
                "minutes": 60
            }));
        }
        req["workers"] = Value::Array(workers);
        req["dataset"]["worker_pay_code_totals"] = Value::Array(totals);
        let out = reply(&req);
        assert_eq!(out["ok"], false, "reply: {out}");
        assert_eq!(out["error"]["code"], "validation_rejected");
        assert!(out["error"]["detail"]
            .as_str()
            .unwrap()
            .contains("plugin reply limit"));
    }

    #[test]
    fn unknown_pay_code_is_refused() {
        let mut req = request("validate_mappings");
        req["pay_codes"][0]["provider_pay_code"] = json!("tips");
        let out = reply(&req);
        let issues = out["issues"].as_array().unwrap();
        assert_eq!(issues.len(), 1);
        assert!(issues[0].as_str().unwrap().contains("tips"));
    }

    #[test]
    fn file_only_submit_and_status_return_configuration_errors() {
        for method in ["submit", "fetch_status"] {
            let out = reply(&request(method));
            assert_eq!(out["ok"], false);
            assert_eq!(out["error"]["code"], "configuration_error");
        }
    }

    #[test]
    fn credentials_are_refused() {
        let mut req = request("test_connection");
        req["context"]["credentials"] = json!({"api_key": "secret"});
        let out = reply(&req);
        assert_eq!(out["ok"], false);
        assert_eq!(out["error"]["code"], "configuration_error");
        assert!(!out.to_string().contains("secret"));
    }

    #[test]
    fn malformed_requests_return_typed_errors() {
        let out = reply(&json!({"method": "generate_artifact", "provider": {"pay_types": []}}));
        assert_eq!(out["ok"], false);
        assert_eq!(out["error"]["code"], "configuration_error");
        let parsed: Value = serde_json::from_slice(&handle(b"not json")).unwrap();
        assert_eq!(parsed["error"]["code"], "configuration_error");
    }

    #[test]
    fn parser_handles_unicode_and_escapes() {
        let parsed = parse_json(br#"{"name":"Mar\u00eda L\u00f3pez","quote":"a\"b","n":42}"#)
            .expect("parses");
        assert_eq!(parsed.get("name").unwrap().as_str(), Some("María López"));
        assert_eq!(parsed.get("quote").unwrap().as_str(), Some("a\"b"));
        assert_eq!(parsed.get("n").unwrap().as_i64(), Some(42));
        assert!(parse_json(br#"{"n":1} trailing"#).is_err());
    }

    #[test]
    fn parser_accepts_fractional_settings_but_payroll_minutes_stay_integers() {
        let parsed =
            parse_json(br#"{"threshold":0.5,"exp":1e3,"neg":-2.5,"big":12345678901234567890}"#)
                .expect("full JSON number syntax parses");
        assert_eq!(parsed.get("threshold").unwrap().as_i64(), None);
        assert_eq!(parsed.get("exp").unwrap().as_i64(), None);
        assert!(parse_json(br#"{"n":01}"#).is_err());
        assert!(parse_json(br#"{"n":1.}"#).is_err());
        assert!(parse_json(br#"{"n":1e}"#).is_err());

        let mut test_req = request("test_connection");
        test_req["context"]["settings"] = json!({"threshold": 0.5, "ratio": 1e-3});
        let out = reply(&test_req);
        assert_eq!(out["ok"], true, "fractional settings are ignored: {out}");

        let mut frac_req = request("generate_artifact");
        frac_req["dataset"]["worker_pay_code_totals"][0]["minutes"] = json!(1.5);
        let out = reply(&frac_req);
        assert_eq!(out["ok"], false);
        assert_eq!(out["error"]["code"], "validation_rejected");
    }
}
