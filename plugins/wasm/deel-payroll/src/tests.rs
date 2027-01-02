use super::*;
use alloc::collections::VecDeque;
use marula_pdk::Refusal;
use serde_json::{json, Value};

const GOLDEN: &[u8] = include_bytes!("../tests/golden/deel-payroll.json");
const GOLDEN_SHA256: &str = "012d37821a9801fe6223cf00bd264c31b1116faad0b1ea759bf49be010e09a6d";
const SECRET_TOKEN: &str = "deel-test-token-7f3a9c";

const U10: &str = "00000000-0000-0000-0000-00000000000a";
const U11: &str = "00000000-0000-0000-0000-00000000000b";

// --- test transport and helpers ------------------------------------------------

struct ScriptedTransport {
    responses: VecDeque<Result<Vec<u8>, Refusal>>,
    recorded: Vec<(String, Value)>,
}

impl ScriptedTransport {
    fn new(responses: Vec<Result<Vec<u8>, Refusal>>) -> Self {
        Self {
            responses: responses.into(),
            recorded: Vec::new(),
        }
    }

    fn recorded_requests(&self) -> &[(String, Value)] {
        &self.recorded
    }
}

impl Transport for ScriptedTransport {
    fn send(&mut self, profile: &str, request_json: &str) -> Result<Vec<u8>, Refusal> {
        let request: Value = serde_json::from_str(request_json).expect("guest request JSON parses");
        self.recorded.push((profile.to_string(), request));
        match self.responses.pop_front() {
            Some(response) => response,
            None => panic!("unexpected transport call"),
        }
    }
}

fn http(status: u16, body: impl Into<String>) -> Result<Vec<u8>, Refusal> {
    Ok(serde_json::to_vec(&json!({
        "status": status,
        "headers": {},
        "body": body.into(),
    }))
    .expect("host response JSON"))
}

fn http_headers(status: u16, headers: Value, body: impl Into<String>) -> Result<Vec<u8>, Refusal> {
    Ok(serde_json::to_vec(&json!({
        "status": status,
        "headers": headers,
        "body": body.into(),
    }))
    .expect("host response JSON"))
}

fn http_json(status: u16, body: Value) -> Result<Vec<u8>, Refusal> {
    http(status, serde_json::to_string(&body).expect("json body"))
}

fn http_retry(status: u16, body: Value, secs: u64) -> Result<Vec<u8>, Refusal> {
    http_headers(
        status,
        json!({ "retry-after": secs.to_string() }),
        serde_json::to_string(&body).expect("json body"),
    )
}

fn approved_shift(id: &str) -> Result<Vec<u8>, Refusal> {
    http_json(201, json!({ "data": { "id": id, "status": "APPROVED" } }))
}

fn base_request(method: &str) -> Value {
    json!({
        "method": method,
        "provider": {
            "key": "deel",
            "display_name": "Deel",
            "handoff_mode": "api_submission",
            "worker_identifier_format": "slug",
            "pay_types": [
                {"code": "REGULAR", "label": "Regular", "column": "Regular hours"},
                {"code": "OVERTIME", "label": "Overtime", "column": "Overtime hours"},
                {"code": "ON_CALL", "label": "On-call", "column": "On-call hours"},
                {"code": "KEEP_IN_TOUCH", "label": "Keep in touch", "column": "Keep-in-touch hours"},
                {"code": "DAY_TRACKING", "label": "Day tracking", "column": "Day-tracking hours"}
            ]
        },
        "context": {
            "connection_id": "00000000-0000-0000-0000-000000000001",
            "base_url": null,
            "settings": {},
            "credential_fields": ["api_token"],
            "dev_tools": false
        },
        "workers": [],
        "pay_codes": []
    })
}

fn golden_payload() -> Value {
    json!({
        "workers": [
            {"user_id": U10, "provider_worker_id": "contract-ada-01", "display_name": "Ada Lovelace"},
            {"user_id": U11, "provider_worker_id": "contract-grace-02", "display_name": "Grace Hopper"}
        ],
        "pay_codes": [
            {"source_key": "remote", "provider_pay_code": "REGULAR", "provider_label": "Regular"},
            {"source_key": "support", "provider_pay_code": "OVERTIME", "provider_label": "Overtime"}
        ],
        "dataset": {
            "period_from": "2026-03-01",
            "period_to": "2026-03-07",
            "timezone": "America/New_York",
            "total_minutes": 376,
            "worker_pay_code_totals": [
                {"user_id": U10, "pay_code_key": "remote", "minutes": 211},
                {"user_id": U10, "pay_code_key": "support", "minutes": 45},
                {"user_id": U11, "pay_code_key": "remote", "minutes": 90},
                {"user_id": U11, "pay_code_key": "support", "minutes": 30}
            ],
            "worker_pay_code_date_totals": [
                {"user_id": U10, "pay_code_key": "remote", "work_date": "2026-03-02", "minutes": 210},
                {"user_id": U10, "pay_code_key": "support", "work_date": "2026-03-02", "minutes": 45},
                {"user_id": U10, "pay_code_key": "remote", "work_date": "2026-03-03", "minutes": 1},
                {"user_id": U11, "pay_code_key": "remote", "work_date": "2026-03-02", "minutes": 90},
                {"user_id": U11, "pay_code_key": "remote", "work_date": "2026-03-04", "minutes": 0},
                {"user_id": U11, "pay_code_key": "support", "work_date": "2026-03-07", "minutes": 30}
            ]
        }
    })
}

fn attach_payload(request: &mut Value, payload: &Value) {
    request["workers"] = payload["workers"].clone();
    request["pay_codes"] = payload["pay_codes"].clone();
    request["dataset"] = payload["dataset"].clone();
}

fn golden_request(method: &str) -> Value {
    let mut request = base_request(method);
    attach_payload(&mut request, &golden_payload());
    request
}

fn golden_validate_request() -> Value {
    let mut request = golden_request("validate_mappings");
    for worker in request["workers"].as_array_mut().expect("workers") {
        let display_name = worker
            .as_object_mut()
            .expect("worker")
            .remove("display_name")
            .unwrap_or(Value::Null);
        worker["provider_display_name"] = display_name;
        worker["provider_status"] = json!("active");
    }
    request
}

fn golden_submit_request(key: &str) -> Value {
    let mut request = golden_request("submit");
    request["idempotency_key"] = json!(key);
    request
}

fn two_shift_payload() -> Value {
    json!({
        "workers": [
            {"user_id": "u-1", "provider_worker_id": "contract-1", "display_name": "Sam Worker"}
        ],
        "pay_codes": [
            {"source_key": "normal", "provider_pay_code": "REGULAR"},
            {"source_key": "ot", "provider_pay_code": "OVERTIME"}
        ],
        "dataset": {
            "period_from": "2026-03-02",
            "period_to": "2026-03-03",
            "timezone": "UTC",
            "total_minutes": 90,
            "worker_pay_code_totals": [
                {"user_id": "u-1", "pay_code_key": "normal", "minutes": 60},
                {"user_id": "u-1", "pay_code_key": "ot", "minutes": 30}
            ],
            "worker_pay_code_date_totals": [
                {"user_id": "u-1", "pay_code_key": "normal", "work_date": "2026-03-02", "minutes": 60},
                {"user_id": "u-1", "pay_code_key": "ot", "work_date": "2026-03-03", "minutes": 30}
            ]
        }
    })
}

fn two_shift_request(method: &str) -> Value {
    let mut request = base_request(method);
    attach_payload(&mut request, &two_shift_payload());
    request
}

fn two_shift_submit_request(key: &str) -> Value {
    let mut request = two_shift_request("submit");
    request["idempotency_key"] = json!(key);
    request
}

fn fetch_request(reference: &str) -> Value {
    let mut request = base_request("fetch_status");
    request["provider_reference"] = json!(reference);
    request
}

fn parse_reply(bytes: &[u8]) -> Value {
    serde_json::from_slice(bytes).expect("reply JSON parses")
}

fn invoke_direct(request: &Value, transport: &mut ScriptedTransport) -> Value {
    let input = serde_json::to_vec(request).expect("request JSON");
    parse_reply(&handle_with_transport(&input, transport))
}

fn run_method(transport: &mut ScriptedTransport, request: &Value) -> (Value, Vec<usize>) {
    let mut current = request.clone();
    let mut invocation_calls = Vec::new();
    for _ in 0..256 {
        let before = transport.recorded.len();
        let reply = invoke_direct(&current, transport);
        let calls = transport.recorded.len() - before;
        assert!(calls <= 64, "invocation made {calls} host calls");
        invocation_calls.push(calls);
        let ok = reply.get("ok").and_then(Value::as_bool) == Some(true);
        let continues = reply.get("continue").and_then(Value::as_bool) == Some(true);
        if ok && continues {
            let cursor = reply
                .get("cursor")
                .cloned()
                .filter(|cursor| !cursor.is_null())
                .expect("continue reply carries a non-null cursor");
            current["cursor"] = cursor;
            continue;
        }
        assert!(
            reply.get("continue").is_none(),
            "final reply must not carry continue: {reply}"
        );
        return (reply, invocation_calls);
    }
    panic!("plugin exceeded the continuation cap");
}

fn error_code(reply: &Value) -> &str {
    reply["error"]["code"].as_str().unwrap_or("")
}

fn error_detail(reply: &Value) -> &str {
    reply["error"]["detail"].as_str().unwrap_or("")
}

fn assert_no_header(request: &Value, name: &str) {
    let headers = request["headers"].as_object().expect("headers object");
    for (key, _) in headers {
        assert!(
            !key.eq_ignore_ascii_case(name),
            "unexpected header {key} in {request}"
        );
    }
}

fn assert_only_allowed_headers(request: &Value) {
    let headers = request["headers"].as_object().expect("headers object");
    for key in headers.keys() {
        assert!(
            matches!(key.as_str(), "X-Beta" | "Idempotency-Key" | "Content-Type"),
            "header {key} is not allowed"
        );
    }
    assert_eq!(headers.get("X-Beta").and_then(Value::as_str), Some("true"));
    assert_no_header(request, "authorization");
}

fn body_text(request: &Value) -> Option<&str> {
    request["body"].as_str()
}

fn iso_date_from_index(index: usize) -> String {
    let year = 2026 + index / 144;
    let month = (index % 144) / 12 + 1;
    let day = index % 12 + 1;
    format!("{year:04}-{month:02}-{day:02}")
}

// --- manifest / constants ------------------------------------------------------

#[test]
fn manifest_declares_the_deel_surface_profiles_and_binding() {
    let manifest: Value =
        serde_json::from_str(include_str!("../manifest.json")).expect("manifest JSON");
    assert_eq!(manifest["name"], json!("Deel Payroll"));
    assert_eq!(manifest["version"], json!("1.0.0"));
    assert_eq!(manifest["interface_version"], json!(1));
    assert_eq!(manifest["artifact_kind"], json!("wasm"));
    assert_eq!(manifest["capabilities"], json!(["payroll.providers"]));
    assert_eq!(
        manifest["connector_profile"]["outbound_scopes"],
        json!({
            "deel_production": ["https://api.letsdeel.com/rest"],
            "deel_sandbox": ["https://api-staging.letsdeel.com/rest"]
        })
    );
    assert!(manifest["connector_profile"]
        .get("webhook_endpoints")
        .is_none());
    assert!(manifest["connector_profile"].get("routing").is_none());

    let provider = &manifest["surface_profile"]["payroll_providers"][0];
    assert_eq!(provider["id"], json!("deel"));
    assert_eq!(provider["display_name"], json!("Deel"));
    assert_eq!(provider["handoff_mode"], json!("api_submission"));
    assert_eq!(provider["supports_connection_test"], json!(true));
    assert_eq!(provider["supports_mapping_validation"], json!(true));
    assert_eq!(provider["supports_status_reconciliation"], json!(true));
    assert_eq!(provider["supports_worker_refresh"], json!(false));
    assert_eq!(provider["secret_fields"], json!(["api_token"]));
    assert_eq!(provider["settings_fields"], json!([]));
    assert_eq!(
        provider["credential_bindings"],
        json!([{
            "field": "api_token",
            "header_name": "authorization",
            "prefix": "Bearer ",
            "profiles": ["deel_production", "deel_sandbox"],
            "value_format": "token"
        }])
    );
    assert_eq!(
        provider["pay_types"],
        json!([
            {"code": "REGULAR", "label": "Regular", "column": "Regular hours"},
            {"code": "OVERTIME", "label": "Overtime", "column": "Overtime hours"},
            {"code": "ON_CALL", "label": "On-call", "column": "On-call hours"},
            {"code": "KEEP_IN_TOUCH", "label": "Keep in touch", "column": "Keep-in-touch hours"},
            {"code": "DAY_TRACKING", "label": "Day tracking", "column": "Day-tracking hours"}
        ])
    );
    assert_eq!(provider["worker_identifier_format"], json!("slug"));
    assert_eq!(provider["worker_identifier_max_len"], json!(128));
    assert_eq!(provider["worker_identifier_safe_prefix"], json!(false));
    assert_eq!(
        provider["worker_identifier_label"],
        json!("Deel contract ID")
    );
}

// --- contract id / base url / token -------------------------------------------

#[test]
fn contract_id_validation_accepts_trimmed_safe_ids_and_rejects_unsafe() {
    assert!(validate_contract_id("contract-ada-01").is_ok());
    assert!(validate_contract_id("  contract_ada_01  ").is_ok());
    assert!(validate_contract_id(&"a".repeat(128)).is_ok());
    for bad in [
        "",
        "   ",
        "a/b",
        "../etc/passwd",
        "a\\b",
        "contract id",
        "contract\nid",
        "contract-id\n",
        "contract\tid",
        "contract\u{0000}id",
        "caf\u{e9}",
        "contract.id",
        &"a".repeat(129),
    ] {
        assert!(
            validate_contract_id(bad).is_err(),
            "{bad:?} must be refused"
        );
    }
}

#[test]
fn base_url_accepts_only_exact_production_and_sandbox() {
    assert_eq!(
        resolve_base_url(None).expect("default"),
        PRODUCTION_BASE_URL
    );
    assert_eq!(
        resolve_base_url(Some(PRODUCTION_BASE_URL)).expect("production"),
        PRODUCTION_BASE_URL
    );
    assert_eq!(
        resolve_base_url(Some(SANDBOX_BASE_URL)).expect("sandbox"),
        SANDBOX_BASE_URL
    );
    assert_eq!(
        resolve_base_url(Some("https://API.letsdeel.com/rest")).expect("normalized host"),
        PRODUCTION_BASE_URL
    );
    assert_eq!(
        resolve_base_url(Some("https://API-STAGING.LETSDEEL.COM/rest"))
            .expect("sandbox normalized"),
        SANDBOX_BASE_URL
    );
    for bad in [
        "",
        " ",
        "http://api.letsdeel.com/rest",
        "https://user:pass@api.letsdeel.com/rest",
        "https://user@api.letsdeel.com/rest",
        "https://api.letsdeel.com:443/rest",
        "https://api.letsdeel.com/rest/",
        "https://api.letsdeel.com/rest?limit=1",
        "https://api.letsdeel.com/rest#frag",
        "https://api.letsdeel.com/rest/../rest",
        "https://api.letsdeel.com/rest%2F",
        "https://api.letsdeel.com",
        "https://api.letsdeel.com/",
        "https://api.letsdeel.com/rest/api",
        "https://api.deel.com/rest",
        "https://api.letsdeel.com.evil.example/rest",
        "https://evil.example/api.letsdeel.com/rest",
        "https://127.0.0.1/rest",
        "https://api.letsdeel.com/re\nst",
        "https://api.letsdeel.com/rest ",
        " https://api.letsdeel.com/rest",
        "https://api-staging.letsdeel.com/rest/",
    ] {
        let error = resolve_base_url(Some(bad)).expect_err("must be refused");
        assert!(
            matches!(error, ProviderError::Configuration { .. }),
            "{bad:?} gave {error:?}"
        );
        assert!(!error.detail().unwrap_or_default().contains("user:pass"));
    }
}

#[test]
fn missing_api_token_is_a_configuration_error_before_http() {
    let mut connection_test = base_request("test_connection");
    connection_test["context"]["credential_fields"] = json!([]);
    connection_test["context"]["credentials"] = json!({"api_token": SECRET_TOKEN});
    let mut transport = ScriptedTransport::new(Vec::new());
    let reply = invoke_direct(&connection_test, &mut transport);
    assert_eq!(error_code(&reply), "configuration_error");
    assert_eq!(
        error_detail(&reply),
        "Deel connection requires an api_token credential"
    );
    assert!(!reply.to_string().contains(SECRET_TOKEN));
    assert!(transport.recorded_requests().is_empty());

    let mut validate = golden_validate_request();
    validate["context"]["credential_fields"] = json!([]);
    let reply = invoke_direct(&validate, &mut transport);
    assert_eq!(error_code(&reply), "configuration_error");
    assert!(transport.recorded_requests().is_empty());

    let mut submit = two_shift_submit_request("run-no-token");
    submit["context"]["credential_fields"] = json!([]);
    let reply = invoke_direct(&submit, &mut transport);
    assert_eq!(error_code(&reply), "configuration_error");
    assert_eq!(
        error_detail(&reply),
        "Deel connection requires an api_token credential"
    );
    assert!(transport.recorded_requests().is_empty());

    let mut fetch = fetch_request("s1");
    fetch["context"]["credential_fields"] = json!([]);
    let reply = invoke_direct(&fetch, &mut transport);
    assert_eq!(error_code(&reply), "configuration_error");
    assert!(transport.recorded_requests().is_empty());

    // generate_artifact needs no credential or network.
    let mut artifact = golden_request("generate_artifact");
    artifact["context"]["credential_fields"] = json!([]);
    let reply = invoke_direct(&artifact, &mut transport);
    assert_eq!(reply["ok"], json!(true));
    assert!(transport.recorded_requests().is_empty());
}

#[test]
fn guest_never_sends_authorization_or_reads_credential_values() {
    let mut request = base_request("test_connection");
    request["context"]["credentials"] = json!({ "api_token": SECRET_TOKEN });
    let mut transport = ScriptedTransport::new(vec![http_json(
        200,
        json!({"data": [], "organization": {"id": "o-1", "name": "Org"}}),
    )]);
    let reply = invoke_direct(&request, &mut transport);
    assert_eq!(reply["ok"], json!(true));
    assert!(!reply.to_string().contains(SECRET_TOKEN));
    let recorded = transport.recorded_requests();
    assert_eq!(recorded.len(), 1);
    let (profile, request_json) = &recorded[0];
    assert_eq!(profile, PRODUCTION_PROFILE);
    assert_eq!(request_json["method"], json!("GET"));
    assert_eq!(
        request_json["url"],
        json!("https://api.letsdeel.com/rest/contracts?limit=1")
    );
    assert_only_allowed_headers(request_json);
    assert_eq!(request_json["body"], Value::Null);
    assert!(!request_json.to_string().contains(SECRET_TOKEN));
    assert!(!request_json.to_string().contains("authorization"));
}

// --- test_connection -----------------------------------------------------------

#[test]
fn test_connection_reports_safe_account_and_sandbox_profile() {
    let mut transport = ScriptedTransport::new(vec![http_json(
        200,
        json!({
            "data": [],
            "organization": { "id": "org-123", "name": "Acme Test Org" }
        }),
    )]);
    let reply = invoke_direct(&base_request("test_connection"), &mut transport);
    assert_eq!(reply["ok"], json!(true));
    assert_eq!(reply["account"], json!("Acme Test Org (org-123)"));
    assert_eq!(
        reply["detail"],
        json!("Deel API accepted api_token for account Acme Test Org (org-123)")
    );
    let recorded = transport.recorded_requests();
    assert_eq!(recorded.len(), 1);
    assert_eq!(recorded[0].0, PRODUCTION_PROFILE);
    assert_eq!(recorded[0].1["method"], json!("GET"));
    assert_eq!(
        recorded[0].1["url"],
        json!("https://api.letsdeel.com/rest/contracts?limit=1")
    );
    assert_only_allowed_headers(&recorded[0].1);
    assert_eq!(recorded[0].1["body"], Value::Null);

    let mut sandbox = base_request("test_connection");
    sandbox["context"]["base_url"] = json!(SANDBOX_BASE_URL);
    let mut transport = ScriptedTransport::new(vec![http_json(200, json!({"data": []}))]);
    let reply = invoke_direct(&sandbox, &mut transport);
    assert_eq!(reply["ok"], json!(true));
    assert_eq!(reply["account"], Value::Null);
    assert_eq!(reply["detail"], json!("Deel API accepted api_token"));
    let recorded = transport.recorded_requests();
    assert_eq!(recorded[0].0, SANDBOX_PROFILE);
    assert_eq!(
        recorded[0].1["url"],
        json!("https://api-staging.letsdeel.com/rest/contracts?limit=1")
    );
}

#[test]
fn account_extraction_matches_native_rules() {
    assert_eq!(
        extract_account(&json!({"data": {"organization": {"name": "N", "id": 7}}})),
        Some("N (7)".to_string())
    );
    assert_eq!(
        extract_account(&json!({"data": [{"organization": {"name": "N"}}]})),
        Some("N".to_string())
    );
    assert_eq!(
        extract_account(&json!({"organization_name": "Name", "organization_id": "id-1"})),
        Some("Name (id-1)".to_string())
    );
    assert_eq!(
        extract_account(&json!({"organization": {"name": "bad\u{0001}name"}})),
        None
    );
    let long_name = "a".repeat(120);
    let long_id = "b".repeat(120);
    let bounded = extract_account(&json!({"organization": {"name": long_name, "id": long_id}}))
        .expect("bounded account");
    assert_eq!(bounded.chars().count(), MAX_ACCOUNT_CHARS);
    assert!(bounded.ends_with("... [truncated]"));
}

#[test]
fn test_connection_maps_status_and_vendor_errors() {
    let cases: Vec<(Result<Vec<u8>, Refusal>, &str, &[&str])> = vec![
        (
            http_json(
                400,
                json!({"errors": [{"code": "BAD_REQUEST", "message": "Bad payload", "field": "limit"}]}),
            ),
            "validation_rejected",
            &["code=BAD_REQUEST", "message=Bad payload", "field=limit"],
        ),
        (
            http_json(
                422,
                json!({"errors": [{"code": "CONTRACT_CLOSED", "message": "Contract is closed", "field": "contract_id", "details": {"status": "terminated"}}]}),
            ),
            "validation_rejected",
            &[
                "code=CONTRACT_CLOSED",
                "field=contract_id",
                "details={\"status\":\"terminated\"}",
            ],
        ),
        (
            http_json(
                401,
                json!({"errors": [{"code": "UNAUTHORIZED", "message": "Invalid token"}]}),
            ),
            "auth_failed",
            &["UNAUTHORIZED"],
        ),
        (
            http_json(
                403,
                json!({"errors": [{"code": "FORBIDDEN", "message": "Missing scope"}]}),
            ),
            "auth_failed",
            &["FORBIDDEN"],
        ),
        (
            http_json(
                404,
                json!({"errors": [{"code": "NOT_FOUND", "message": "No such route"}]}),
            ),
            "provider_rejected",
            &["NOT_FOUND"],
        ),
        (
            http_json(
                500,
                json!({"errors": [{"code": "INTERNAL", "message": "Server exploded"}]}),
            ),
            "provider_unavailable",
            &["INTERNAL"],
        ),
        (
            http_json(
                503,
                json!({"errors": [{"code": "UNAVAILABLE", "message": "Maintenance"}]}),
            ),
            "provider_unavailable",
            &["UNAVAILABLE"],
        ),
        (
            http_json(
                418,
                json!({"errors": [{"code": "TEAPOT", "message": "Nope"}]}),
            ),
            "provider_rejected",
            &["TEAPOT"],
        ),
        (
            http(422, "plain vendor words"),
            "validation_rejected",
            &["Deel returned HTTP 422: plain vendor words"],
        ),
        (
            http(400, ""),
            "validation_rejected",
            &["Deel returned HTTP 400"],
        ),
    ];
    for (response, expected_code, needles) in cases {
        let mut transport = ScriptedTransport::new(vec![response]);
        let reply = invoke_direct(&base_request("test_connection"), &mut transport);
        assert_eq!(error_code(&reply), expected_code, "reply: {reply}");
        let detail = error_detail(&reply);
        for needle in needles {
            assert!(detail.contains(needle), "missing {needle:?} in {detail}");
        }
        assert!(detail.chars().count() <= MAX_ERROR_DETAIL_CHARS);
        assert!(!reply.to_string().contains(SECRET_TOKEN));
    }

    let long_error = http_json(
        422,
        json!({"errors": [{"code": "LIMIT", "message": "x".repeat(4000)}]}),
    );
    let mut transport = ScriptedTransport::new(vec![long_error]);
    let reply = invoke_direct(&base_request("test_connection"), &mut transport);
    assert_eq!(error_code(&reply), "validation_rejected");
    assert_eq!(error_detail(&reply).chars().count(), MAX_ERROR_DETAIL_CHARS);
    assert!(error_detail(&reply).contains("LIMIT"));
}

#[test]
fn retry_after_and_conflict_mapping_is_bounded() {
    let cases: Vec<(Result<Vec<u8>, Refusal>, &str, Option<u64>, &[&str])> = vec![
        (
            http_retry(
                429,
                json!({"errors": [{"code": "RATE_LIMITED", "message": "Slow down"}]}),
                45,
            ),
            "rate_limited",
            Some(45),
            &["RATE_LIMITED"],
        ),
        (
            http_retry(
                429,
                json!({"errors": [{"code": "RATE_LIMITED", "message": "Slow down"}]}),
                99_999,
            ),
            "rate_limited",
            Some(3600),
            &["RATE_LIMITED"],
        ),
        (
            http_json(429, json!({"errors": [{"code": "RATE_LIMITED"}]})),
            "rate_limited",
            None,
            &["RATE_LIMITED"],
        ),
        (
            http_retry(
                409,
                json!({"errors": [{"code": "IDEMPOTENCY_CONFLICT", "message": "Key conflict"}]}),
                12,
            ),
            "rate_limited",
            Some(12),
            &["IDEMPOTENCY_CONFLICT"],
        ),
        (
            http_json(
                409,
                json!({"errors": [{"code": "IDEMPOTENCY_KEY_REUSED", "message": "Key reused"}]}),
            ),
            "validation_rejected",
            None,
            &["Key reused"],
        ),
        (
            http_json(409, json!({"errors": [{"code": "OTHER_CONFLICT"}]})),
            "provider_rejected",
            None,
            &["OTHER_CONFLICT"],
        ),
    ];
    for (response, expected_code, expected_retry, needles) in cases {
        let mut transport = ScriptedTransport::new(vec![response]);
        let reply = invoke_direct(&base_request("test_connection"), &mut transport);
        assert_eq!(error_code(&reply), expected_code, "reply: {reply}");
        let retry = reply["error"]
            .get("retry_after_secs")
            .and_then(Value::as_u64);
        assert_eq!(retry, expected_retry, "reply: {reply}");
        let detail = error_detail(&reply);
        for needle in needles {
            assert!(detail.contains(needle), "missing {needle:?} in {detail}");
        }
    }

    // Header lookup tolerates case and ignores invalid values.
    let mut transport =
        ScriptedTransport::new(vec![http_headers(429, json!({"Retry-After": "7"}), "{}")]);
    let reply = invoke_direct(&base_request("test_connection"), &mut transport);
    assert_eq!(reply["error"]["retry_after_secs"], json!(7));
    let mut transport = ScriptedTransport::new(vec![http_headers(
        429,
        json!({"retry-after": "soon"}),
        "{}",
    )]);
    let reply = invoke_direct(&base_request("test_connection"), &mut transport);
    assert!(reply["error"].get("retry_after_secs").is_none());
}

#[test]
fn malformed_empty_oversized_and_redirect_responses_are_typed_errors() {
    let cases: Vec<(Result<Vec<u8>, Refusal>, &str)> = vec![
        (http(200, ""), "Deel returned an empty contracts response"),
        (
            http(200, "not json"),
            "Deel returned malformed JSON for the contracts response",
        ),
        (
            http(200, "[1,2,3]"),
            "Deel returned a non-object JSON contracts response",
        ),
        (
            http(200, "x".repeat(MAX_RESPONSE_BYTES + 1)),
            "Deel response exceeded the 262144-byte limit",
        ),
        (
            http(302, "moved"),
            "Deel returned HTTP 302 redirect, which is not followed",
        ),
        (
            http(301, ""),
            "Deel returned HTTP 301 redirect, which is not followed",
        ),
    ];
    for (response, needle) in cases {
        let mut transport = ScriptedTransport::new(vec![response]);
        let reply = invoke_direct(&base_request("test_connection"), &mut transport);
        assert_eq!(error_code(&reply), "provider_unavailable");
        assert!(
            error_detail(&reply).contains(needle),
            "missing {needle:?} in {reply}"
        );
    }
}

#[test]
fn host_refusals_map_to_configuration_or_unavailable() {
    let cases: Vec<(Refusal, &str, &str)> = vec![
        (
            Refusal::CredentialRefused,
            "configuration_error",
            "Deel connection requires an api_token credential",
        ),
        (
            Refusal::EgressProfileMissing,
            "configuration_error",
            "Deel API target refused by outbound policy: plugin_egress_profile_missing",
        ),
        (
            Refusal::EgressHostDenied,
            "configuration_error",
            "Deel API target refused by outbound policy: plugin_egress_host_denied",
        ),
        (
            Refusal::EgressSchemeDenied,
            "configuration_error",
            "Deel API target refused by outbound policy: plugin_egress_scheme_denied",
        ),
        (
            Refusal::FrameInvalid,
            "configuration_error",
            "Deel API target refused by outbound policy: plugin_abi_frame_invalid",
        ),
        (
            Refusal::EgressResponseTooLarge,
            "provider_unavailable",
            "Deel response exceeded the 262144-byte limit",
        ),
        (
            Refusal::FuelExhausted,
            "provider_unavailable",
            "Deel request budget exhausted",
        ),
        (
            Refusal::NotImplemented,
            "provider_unavailable",
            "Deel network request failed",
        ),
        (
            Refusal::WorkerFailed,
            "provider_unavailable",
            "Deel network request failed",
        ),
        (
            Refusal::CapabilityNotGranted,
            "provider_unavailable",
            "Deel network request failed",
        ),
    ];
    for (refusal, code, detail) in cases {
        let mut transport = ScriptedTransport::new(vec![Err(refusal)]);
        let reply = invoke_direct(&base_request("test_connection"), &mut transport);
        assert_eq!(error_code(&reply), code, "{refusal:?} -> {reply}");
        assert_eq!(error_detail(&reply), detail, "{refusal:?} -> {reply}");
        assert_eq!(transport.recorded_requests().len(), 1);
    }
}

// --- validate_mappings ---------------------------------------------------------

fn local_issue_request() -> Value {
    let mut request = base_request("validate_mappings");
    request["context"]["credential_fields"] = json!([]);
    request["workers"] = json!([
        {"user_id": "u-1", "provider_worker_id": "../bad"},
        {"user_id": "u-2", "provider_worker_id": "contract-ok"},
        {"user_id": "u-3", "provider_worker_id": "contract-ok"},
        {"user_id": "u-4", "provider_worker_id": ""}
    ]);
    request["pay_codes"] = json!([
        {"source_key": "", "provider_pay_code": "REGULAR"},
        {"source_key": "remote", "provider_pay_code": ""},
        {"source_key": "support", "provider_pay_code": "BONUS"},
        {"source_key": "remote", "provider_pay_code": "REGULAR"},
        {"source_key": "remote", "provider_pay_code": "OVERTIME"}
    ]);
    request
}

#[test]
fn validate_mappings_rejects_local_shape_without_http() {
    let mut transport = ScriptedTransport::new(Vec::new());
    let reply = invoke_direct(&local_issue_request(), &mut transport);
    assert_eq!(reply["ok"], json!(true));
    assert_eq!(error_code(&reply), "");
    let issues = reply["issues"].as_array().expect("issues array");
    assert!(!issues.is_empty());
    let joined = issues
        .iter()
        .filter_map(Value::as_str)
        .collect::<Vec<_>>()
        .join("\n");
    assert!(joined.contains("invalid Deel contract ID"));
    assert!(joined.contains("../bad"));
    assert!(joined.contains("contract-ok"));
    assert!(joined.contains("mapped to 2 workers"));
    assert!(joined.contains("empty Marula source key"));
    assert!(joined.contains("empty Deel shift type"));
    assert!(joined.contains("BONUS"));
    assert!(joined.contains("mapped more than once"));
    assert!(joined.contains("REGULAR"));
    assert!(issues.len() < MAX_ISSUE_COUNT);
    assert!(transport.recorded_requests().is_empty());
}

#[test]
fn validate_mappings_checks_contracts_and_itemises_unsupported_types() {
    let mut request = base_request("validate_mappings");
    request["workers"] = json!([
        {"user_id": "u-1", "provider_worker_id": "c-1", "provider_display_name": "Worker One"},
        {"user_id": "u-2", "provider_worker_id": "c-2"},
        {"user_id": "u-3", "provider_worker_id": "c-3"},
        {"user_id": "u-4", "provider_worker_id": "c-4"},
        {"user_id": "u-5", "provider_worker_id": "c-5"}
    ]);
    request["pay_codes"] = json!([{"source_key": "remote", "provider_pay_code": "REGULAR"}]);
    let mut transport = ScriptedTransport::new(vec![
        http_json(
            404,
            json!({"errors": [{"code": "NOT_FOUND", "message": "Contract not found", "field": "contract_id"}]}),
        ),
        http_json(
            200,
            json!({"data": {"id": "c-2", "status": "active", "type": "pay_as_you_go_time_based"}}),
        ),
        http_json(
            200,
            json!({"data": {"id": "c-3", "status": "Active", "type": "eor"}}),
        ),
        http_json(
            200,
            json!({"data": {"id": "c-4", "status": "TERMINATED", "type": "eor"}}),
        ),
        http_json(
            200,
            json!({"data": {"id": "c-5", "status": "active", "type": "unknown_contract_type"}}),
        ),
    ]);
    let reply = invoke_direct(&request, &mut transport);
    assert_eq!(reply["ok"], json!(true));
    let issues = reply["issues"].as_array().expect("issues");
    let joined = issues
        .iter()
        .filter_map(Value::as_str)
        .collect::<Vec<_>>()
        .join("\n");
    assert!(joined.contains("c-1"));
    assert!(joined.contains("Worker One"));
    assert!(joined.contains("not found"));
    assert!(joined.contains("code=NOT_FOUND"));
    assert!(joined.contains("message=Contract not found"));
    assert!(joined.contains("field=contract_id"));
    assert!(joined.contains("c-2"));
    assert!(joined.contains("pay_as_you_go_time_based"));
    assert!(joined.contains("read-only"));
    assert!(joined.contains("c-4"));
    assert!(joined.contains("terminated"));
    assert!(joined.contains("c-5"));
    assert!(joined.contains("unsupported contract type"));
    assert!(joined.contains("global_payroll"));
    assert!(!joined.contains("c-3"));
    let recorded = transport.recorded_requests();
    assert_eq!(recorded.len(), 5);
    let expected_urls = [
        "https://api.letsdeel.com/rest/contracts/c-1",
        "https://api.letsdeel.com/rest/contracts/c-2",
        "https://api.letsdeel.com/rest/contracts/c-3",
        "https://api.letsdeel.com/rest/contracts/c-4",
        "https://api.letsdeel.com/rest/contracts/c-5",
    ];
    for (index, (profile, request_json)) in recorded.iter().enumerate() {
        assert_eq!(profile, PRODUCTION_PROFILE);
        assert_eq!(request_json["method"], json!("GET"));
        assert_eq!(request_json["url"], json!(expected_urls[index]));
        assert_only_allowed_headers(request_json);
        assert_eq!(request_json["body"], Value::Null);
    }
}

#[test]
fn validate_mappings_accepts_all_supported_contract_types() {
    let supported = [
        "eor",
        "PEO",
        "global_payroll",
        "hris_direct_employee",
        "hris_direct_contractor",
    ];
    let responses: Vec<Result<Vec<u8>, Refusal>> = supported
        .iter()
        .enumerate()
        .map(|(index, kind)| {
            http_json(
                200,
                json!({"data": {"id": format!("c-{index}"), "status": "active", "type": kind}}),
            )
        })
        .collect();
    let mut request = base_request("validate_mappings");
    request["workers"] = Value::Array(
        supported
            .iter()
            .enumerate()
            .map(|(index, _)| {
                json!({"user_id": format!("u-{index}"), "provider_worker_id": format!("c-{index}")})
            })
            .collect(),
    );
    request["pay_codes"] = json!([{"source_key": "remote", "provider_pay_code": "REGULAR"}]);
    let mut transport = ScriptedTransport::new(responses);
    let (reply, _) = run_method(&mut transport, &request);
    assert_eq!(reply["ok"], json!(true));
    assert_eq!(reply["issues"], json!([]));
    assert_eq!(transport.recorded_requests().len(), 5);
}

#[test]
fn validate_mappings_caps_local_and_remote_issues_with_summary() {
    let mut local = base_request("validate_mappings");
    local["workers"] = Value::Array(
        (0..150)
            .map(|index| {
                json!({
                    "user_id": format!("u-{index}"),
                    "provider_worker_id": "bad/contract"
                })
            })
            .collect(),
    );
    local["pay_codes"] = json!([{"source_key": "remote", "provider_pay_code": "REGULAR"}]);
    let mut transport = ScriptedTransport::new(Vec::new());
    let reply = invoke_direct(&local, &mut transport);
    assert_eq!(reply["ok"], json!(true));
    let issues = reply["issues"].as_array().expect("issues");
    assert_eq!(issues.len(), MAX_ISSUE_COUNT + 1);
    let summary = issues.last().and_then(Value::as_str).expect("summary");
    assert!(summary.contains("50 additional"));
    assert!(summary.contains("150 total"));
    assert!(transport.recorded_requests().is_empty());

    let responses: Vec<Result<Vec<u8>, Refusal>> = (0..105)
        .map(|_| {
            http_json(
                200,
                json!({"data": {"status": "terminated", "type": "eor"}}),
            )
        })
        .collect();
    let mut remote = base_request("validate_mappings");
    remote["workers"] = Value::Array(
        (0..105)
            .map(|index| {
                json!({
                    "user_id": format!("u-{index}"),
                    "provider_worker_id": format!("contract-{index}")
                })
            })
            .collect(),
    );
    remote["pay_codes"] = json!([{"source_key": "remote", "provider_pay_code": "REGULAR"}]);
    let mut transport = ScriptedTransport::new(responses);
    let (reply, invocation_calls) = run_method(&mut transport, &remote);
    assert_eq!(reply["ok"], json!(true));
    let issues = reply["issues"].as_array().expect("issues");
    assert_eq!(issues.len(), MAX_ISSUE_COUNT + 1);
    let summary = issues.last().and_then(Value::as_str).expect("summary");
    assert!(summary.contains("5 additional"));
    assert!(summary.contains("105 total"));
    assert_eq!(transport.recorded_requests().len(), 105);
    assert_eq!(invocation_calls.len(), 7);
    for calls in invocation_calls {
        assert!(calls <= VALIDATE_BATCH);
    }
}

#[test]
fn validate_mappings_batches_contracts_across_continuations() {
    let responses: Vec<Result<Vec<u8>, Refusal>> = (0..17)
        .map(|index| {
            http_json(
                200,
                json!({"data": {"id": format!("c-{index}"), "status": "active", "type": "eor"}}),
            )
        })
        .collect();
    let mut request = base_request("validate_mappings");
    request["workers"] = Value::Array(
        (0..17)
            .map(|index| {
                json!({
                    "user_id": format!("u-{index}"),
                    "provider_worker_id": format!("c-{index}")
                })
            })
            .collect(),
    );
    request["pay_codes"] = json!([{"source_key": "remote", "provider_pay_code": "REGULAR"}]);
    let mut transport = ScriptedTransport::new(responses);
    let first = invoke_direct(&request, &mut transport);
    assert_eq!(first["ok"], json!(true));
    assert_eq!(first["continue"], json!(true));
    assert_eq!(first["cursor"]["kind"], json!("validate_mappings"));
    assert_eq!(first["cursor"]["next"], json!(16));
    assert_eq!(first["cursor"]["issues"], json!([]));
    assert_eq!(first["cursor"]["dropped"], json!(0));
    assert_eq!(first["cursor"]["total"], json!(0));
    assert_eq!(transport.recorded_requests().len(), 16);

    let mut continued = request.clone();
    continued["cursor"] = first["cursor"].clone();
    let second = invoke_direct(&continued, &mut transport);
    assert_eq!(second["ok"], json!(true));
    assert!(second.get("continue").is_none());
    assert_eq!(second["issues"], json!([]));
    assert_eq!(transport.recorded_requests().len(), 17);
}

#[test]
fn validate_mappings_propagates_http_and_malformed_failures() {
    let mut request = golden_validate_request();
    request["workers"] = json!([{"user_id": "u-1", "provider_worker_id": "c-1"}]);
    request["pay_codes"] = json!([{"source_key": "remote", "provider_pay_code": "REGULAR"}]);

    let mut transport = ScriptedTransport::new(vec![http_json(
        401,
        json!({"errors": [{"code": "UNAUTHORIZED", "message": "Bad token"}]}),
    )]);
    let reply = invoke_direct(&request, &mut transport);
    assert_eq!(error_code(&reply), "auth_failed");
    assert!(error_detail(&reply).contains("message=Bad token"));

    let mut transport = ScriptedTransport::new(vec![http(200, "not json")]);
    let reply = invoke_direct(&request, &mut transport);
    assert_eq!(error_code(&reply), "provider_unavailable");
    assert!(error_detail(&reply).contains("malformed JSON"));

    let mut transport = ScriptedTransport::new(vec![http_json(200, json!({"data": []}))]);
    let reply = invoke_direct(&request, &mut transport);
    assert_eq!(error_code(&reply), "provider_unavailable");
    assert_eq!(
        error_detail(&reply),
        "Deel contract response for c-1 is missing the data object"
    );

    let mut transport = ScriptedTransport::new(vec![http_json(
        200,
        json!({"data": {"status": null, "type": null}}),
    )]);
    let reply = invoke_direct(&request, &mut transport);
    let issues = reply["issues"].as_array().expect("issues");
    let joined = issues
        .iter()
        .filter_map(Value::as_str)
        .collect::<Vec<_>>()
        .join("\n");
    assert!(joined.contains("has no status in the Deel contract response"));
    assert!(joined.contains("has no contract type in the Deel contract response"));
}

// --- generate_artifact ---------------------------------------------------------

#[test]
fn generate_artifact_matches_golden_fixture_and_hash() {
    let request = golden_request("generate_artifact");
    let mut transport = ScriptedTransport::new(Vec::new());
    let reply = invoke_direct(&request, &mut transport);
    assert_eq!(reply["ok"], json!(true), "reply: {reply}");
    assert_eq!(
        reply["filename"],
        json!("deel-payroll-2026-03-01-to-2026-03-07.json")
    );
    assert_eq!(reply["content_type"], json!("application/json"));
    let content = reply["content"].as_str().expect("content");
    assert_eq!(content.as_bytes(), GOLDEN);
    assert_eq!(sha256_hex(content.as_bytes()), GOLDEN_SHA256);
    assert_eq!(reply["content_bytes"], json!(GOLDEN.len()));
    let again = invoke_direct(&request, &mut transport);
    assert_eq!(again["content"], reply["content"]);
    assert!(transport.recorded_requests().is_empty());

    let text = content.to_string();
    assert!(text.ends_with('\n'));
    assert!(!text.contains(SECRET_TOKEN));
    assert!(!text.contains("api_token"));
    assert!(!text.contains("Ada"));
    assert!(!text.contains("Grace"));
    assert!(!text.contains("ada@example.test"));
    assert!(!text.contains("grace@example.test"));
    assert!(!text.contains("do not export this note"));
    for needle in [
        "\"worked_hours\":0.75",
        "\"worked_hours\":3.5",
        "\"worked_hours\":0.02",
        "\"worked_hours\":1.5",
        "\"worked_hours\":0.5",
        "\"status\":\"APPROVED\"",
        "\"description\":\"Marula approved time 2026-03-07 OVERTIME\"",
    ] {
        assert!(text.contains(needle), "missing {needle} in {text}");
    }

    let mut sandbox = request.clone();
    sandbox["context"]["base_url"] = json!(SANDBOX_BASE_URL);
    let sandbox_reply = invoke_direct(&sandbox, &mut transport);
    assert_eq!(sandbox_reply["content"], reply["content"]);
}

#[test]
fn generate_artifact_validates_period_and_plan_errors() {
    let cases: Vec<(Value, &str)> = vec![
        (
            json!({"from": "2026-03-08", "to": "2026-03-01", "timezone": "UTC"}),
            "invalid payroll period: period_from must not be after period_to",
        ),
        (
            json!({"from": "2026-13-01", "to": "2026-03-02", "timezone": "UTC"}),
            "invalid payroll period: invalid date 2026-13-01",
        ),
        (
            json!({"from": "2026-02-30", "to": "2026-03-02", "timezone": "UTC"}),
            "invalid payroll period: invalid date 2026-02-30",
        ),
        (
            json!({"from": "2026-02-29", "to": "2026-03-02", "timezone": "UTC"}),
            "invalid payroll period: invalid date 2026-02-29",
        ),
        (
            json!({"from": "2026-03-01", "to": "2026-03-02", "timezone": ""}),
            "invalid payroll period: unknown timezone: ",
        ),
    ];
    for (period, expected_detail) in cases {
        let mut request = golden_request("generate_artifact");
        request["dataset"]["period_from"] = period["from"].clone();
        request["dataset"]["period_to"] = period["to"].clone();
        request["dataset"]["timezone"] = period["timezone"].clone();
        let mut transport = ScriptedTransport::new(Vec::new());
        let reply = invoke_direct(&request, &mut transport);
        assert_eq!(error_code(&reply), "validation_rejected");
        assert_eq!(error_detail(&reply), expected_detail);
    }

    let mut leap = golden_request("generate_artifact");
    leap["dataset"]["period_from"] = json!("2024-02-29");
    leap["dataset"]["period_to"] = json!("2024-02-29");
    leap["dataset"]["worker_pay_code_date_totals"] = json!([]);
    let mut transport = ScriptedTransport::new(Vec::new());
    let reply = invoke_direct(&leap, &mut transport);
    assert_eq!(reply["ok"], json!(true));
    assert_eq!(
        reply["filename"],
        json!("deel-payroll-2024-02-29-to-2024-02-29.json")
    );
}

#[test]
fn hours_rounding_is_integer_half_up_to_hundredths() {
    assert_eq!(hours_hundredths(0), Some(0));
    assert_eq!(hours_hundredths(1), Some(2));
    assert_eq!(hours_hundredths(3), Some(5));
    assert_eq!(hours_hundredths(30), Some(50));
    assert_eq!(hours_hundredths(60), Some(100));
    assert_eq!(hours_hundredths(61), Some(102));
    assert_eq!(hours_hundredths(90), Some(150));
    assert_eq!(hours_hundredths(450), Some(750));
    assert_eq!(hours_hundredths(-1), None);
    assert_eq!(hours_hundredths(i64::MAX), None);
    assert_eq!(decimal_hours(2), "0.02");
    assert_eq!(decimal_hours(5), "0.05");
    assert_eq!(decimal_hours(10), "0.1");
    assert_eq!(decimal_hours(100), "1");
    assert_eq!(decimal_hours(102), "1.02");
    assert_eq!(decimal_hours(150), "1.5");
    assert_eq!(decimal_hours(750), "7.5");
}

#[test]
fn plan_groups_sums_orders_and_omits_zero_groups() {
    let request = json!({
        "weights": "test",
        "workers": [
            {"user_id": "u-10", "provider_worker_id": "contract-b"},
            {"user_id": "u-11", "provider_worker_id": "contract-a"}
        ],
        "pay_codes": [
            {"source_key": "regular", "provider_pay_code": "REGULAR"},
            {"source_key": "other_regular", "provider_pay_code": "REGULAR"},
            {"source_key": "ot", "provider_pay_code": "OVERTIME"}
        ],
        "dataset": {
            "period_from": "2026-03-02",
            "period_to": "2026-03-03",
            "timezone": "UTC",
            "worker_pay_code_date_totals": [
                {"user_id": "u-10", "pay_code_key": "regular", "work_date": "2026-03-02", "minutes": 1},
                {"user_id": "u-11", "pay_code_key": "ot", "work_date": "2026-03-03", "minutes": 45},
                {"user_id": "u-11", "pay_code_key": "regular", "work_date": "2026-03-02", "minutes": 30},
                {"user_id": "u-11", "pay_code_key": "other_regular", "work_date": "2026-03-02", "minutes": 30},
                {"user_id": "u-11", "pay_code_key": "ot", "work_date": "2026-03-02", "minutes": 0}
            ]
        }
    });
    let workers = parse_workers(&request).expect("workers");
    let pay_codes = parse_pay_codes(&request).expect("pay codes");
    let dataset = parse_dataset(&request).expect("dataset");
    let plan = build_plan(&workers, &pay_codes, &dataset).expect("plan");
    let summary: Vec<(&str, &str, &str, i64, i64)> = plan
        .iter()
        .map(|shift| {
            (
                shift.contract_id.as_str(),
                shift.date.as_str(),
                shift.shift_type.as_str(),
                shift.minutes,
                shift.hundredths,
            )
        })
        .collect();
    assert_eq!(
        summary,
        vec![
            ("contract-a", "2026-03-02", "REGULAR", 60, 100),
            ("contract-a", "2026-03-03", "OVERTIME", 45, 75),
            ("contract-b", "2026-03-02", "REGULAR", 1, 2),
        ]
    );
    let bytes =
        render_artifact_with_limit(&plan, "2026-03-02", "2026-03-03", "UTC", MAX_ARTIFACT_BYTES)
            .expect("artifact bytes");
    let text = String::from_utf8(bytes).expect("utf8");
    assert_eq!(text.matches("\"worked_hours\":").count(), 3);
    assert!(text.find("contract-a").expect("a") < text.find("contract-b").expect("b"));
    assert!(text.contains("\"worked_hours\":1,"));
    assert!(text.contains("\"worked_hours\":0.75,"));
    assert!(text.contains("\"worked_hours\":0.02,"));
    assert!(!text.contains("\"worked_hours\":0,"));
}

#[test]
fn build_plan_rejects_invalid_mappings_and_overflow() {
    let base = json!({
        "workers": [{"user_id": "u-1", "provider_worker_id": "contract-1"}],
        "pay_codes": [{"source_key": "remote", "provider_pay_code": "REGULAR"}],
        "dataset": {
            "period_from": "2026-03-02",
            "period_to": "2026-03-02",
            "timezone": "UTC",
            "worker_pay_code_date_totals": [
                {"user_id": "u-1", "pay_code_key": "remote", "work_date": "2026-03-02", "minutes": 60}
            ]
        }
    });

    let plan_for = |request: &Value| {
        let workers = parse_workers(request).expect("workers");
        let pay_codes = parse_pay_codes(request).expect("pay codes");
        let dataset = parse_dataset(request).expect("dataset");
        build_plan(&workers, &pay_codes, &dataset)
    };

    let mut invalid_contract = base.clone();
    invalid_contract["workers"][0]["provider_worker_id"] = json!("../bad");
    assert!(plan_for(&invalid_contract)
        .expect_err("invalid contract")
        .detail()
        .unwrap()
        .contains("worker u-1 has an invalid Deel contract ID"));

    let mut duplicate_worker = base.clone();
    duplicate_worker["workers"] = json!([
        {"user_id": "u-1", "provider_worker_id": "contract-1"},
        {"user_id": "u-1", "provider_worker_id": "contract-2"}
    ]);
    assert!(plan_for(&duplicate_worker)
        .expect_err("duplicate worker")
        .detail()
        .unwrap()
        .contains("worker u-1 has more than one Deel contract mapping"));

    let mut empty_source = base.clone();
    empty_source["pay_codes"] = json!([{"source_key": " ", "provider_pay_code": "REGULAR"}]);
    assert_eq!(
        plan_for(&empty_source)
            .expect_err("empty source")
            .detail()
            .unwrap(),
        "a pay code mapping has an empty Marula source key"
    );

    let mut bad_shift = base.clone();
    bad_shift["pay_codes"] = json!([{"source_key": "remote", "provider_pay_code": "BONUS"}]);
    assert!(plan_for(&bad_shift)
        .expect_err("bad shift")
        .detail()
        .unwrap()
        .contains("allowed shift types: REGULAR, OVERTIME, ON_CALL, KEEP_IN_TOUCH, DAY_TRACKING"));

    let mut duplicate_code = base.clone();
    duplicate_code["pay_codes"] = json!([
        {"source_key": "remote", "provider_pay_code": "REGULAR"},
        {"source_key": "remote", "provider_pay_code": "OVERTIME"}
    ]);
    assert_eq!(
        plan_for(&duplicate_code)
            .expect_err("duplicate code")
            .detail()
            .unwrap(),
        "Marula pay code remote is mapped more than once"
    );

    let mut missing_contract = base.clone();
    missing_contract["dataset"]["worker_pay_code_date_totals"][0]["user_id"] = json!("u-9");
    assert_eq!(
        plan_for(&missing_contract)
            .expect_err("missing contract")
            .detail()
            .unwrap(),
        "missing Deel contract mapping for worker u-9"
    );

    let mut missing_code = base.clone();
    missing_code["dataset"]["worker_pay_code_date_totals"][0]["pay_code_key"] = json!("other");
    assert_eq!(
        plan_for(&missing_code)
            .expect_err("missing code")
            .detail()
            .unwrap(),
        "missing Deel shift type mapping for pay code \"other\""
    );

    let mut negative = base.clone();
    negative["dataset"]["worker_pay_code_date_totals"][0]["minutes"] = json!(-5);
    assert!(plan_for(&negative)
        .expect_err("negative")
        .detail()
        .unwrap()
        .contains("has negative approved minutes"));

    let mut overflow_group = base.clone();
    overflow_group["dataset"]["worker_pay_code_date_totals"] = json!([
        {"user_id": "u-1", "pay_code_key": "remote", "work_date": "2026-03-02", "minutes": i64::MAX},
        {"user_id": "u-1", "pay_code_key": "remote", "work_date": "2026-03-02", "minutes": 1}
    ]);
    assert_eq!(
        plan_for(&overflow_group)
            .expect_err("group overflow")
            .detail()
            .unwrap(),
        "approved minutes overflow while grouping worker u-1"
    );

    let mut overflow_hours = base.clone();
    overflow_hours["dataset"]["worker_pay_code_date_totals"][0]["minutes"] = json!(i64::MAX);
    assert_eq!(
        plan_for(&overflow_hours)
            .expect_err("hours overflow")
            .detail()
            .unwrap(),
        "approved minutes overflow for contract contract-1 on 2026-03-02"
    );
}

#[test]
fn artifact_uses_worker_local_dates_and_refuses_caps() {
    let mut dst = base_request("generate_artifact");
    dst["workers"] = json!([{"user_id": "u-1", "provider_worker_id": "contract-dst"}]);
    dst["pay_codes"] = json!([{"source_key": "regular", "provider_pay_code": "REGULAR"}]);
    dst["dataset"] = json!({
        "period_from": "2026-03-07",
        "period_to": "2026-03-09",
        "timezone": "America/New_York",
        "worker_pay_code_date_totals": [
            {"user_id": "u-1", "pay_code_key": "regular", "work_date": "2026-03-07", "minutes": 60},
            {"user_id": "u-1", "pay_code_key": "regular", "work_date": "2026-03-08", "minutes": 15}
        ]
    });
    let mut transport = ScriptedTransport::new(Vec::new());
    let reply = invoke_direct(&dst, &mut transport);
    assert_eq!(reply["ok"], json!(true));
    let content = reply["content"].as_str().expect("content");
    assert!(content.contains("\"date\":\"2026-03-07\""));
    assert!(content.contains("\"date\":\"2026-03-08\""));
    assert!(content.contains("\"timezone\":\"America/New_York\""));

    let mut over_cap = base_request("generate_artifact");
    over_cap["workers"] = json!([{"user_id": "u-1", "provider_worker_id": "contract-cap"}]);
    over_cap["pay_codes"] = json!([{"source_key": "regular", "provider_pay_code": "REGULAR"}]);
    let totals: Vec<Value> = (0..1001)
        .map(|index| {
            json!({
                "user_id": "u-1",
                "pay_code_key": "regular",
                "work_date": iso_date_from_index(index),
                "minutes": 60
            })
        })
        .collect();
    over_cap["dataset"] = json!({
        "period_from": "2026-01-01",
        "period_to": "2029-01-01",
        "timezone": "UTC",
        "worker_pay_code_date_totals": totals
    });
    let reply = invoke_direct(&over_cap, &mut transport);
    assert_eq!(error_code(&reply), "validation_rejected");
    assert!(error_detail(&reply).contains("1001"));
    assert!(error_detail(&reply).contains("1000"));

    let golden = golden_request("generate_artifact");
    let workers = parse_workers(&golden).expect("workers");
    let pay_codes = parse_pay_codes(&golden).expect("pay codes");
    let dataset = parse_dataset(&golden).expect("dataset");
    let plan = build_plan(&workers, &pay_codes, &dataset).expect("plan");
    let error = render_artifact_with_limit(
        &plan,
        &dataset.period_from,
        &dataset.period_to,
        &dataset.timezone,
        64,
    )
    .expect_err("over artifact byte cap");
    assert!(error.detail().unwrap().contains("64-byte cap"));

    // The plugin's own 1,000,000-byte content cap is enforced, not truncated.
    let mut huge = base_request("generate_artifact");
    huge["workers"] = json!([{"user_id": "u-1", "provider_worker_id": "contract-cap"}]);
    huge["pay_codes"] = json!([{"source_key": "regular", "provider_pay_code": "REGULAR"}]);
    let totals: Vec<Value> = (0..900)
        .map(|index| {
            json!({
                "user_id": "u-1",
                "pay_code_key": "regular",
                "work_date": iso_date_from_index(index),
                "minutes": 60
            })
        })
        .collect();
    huge["dataset"] = json!({
        "period_from": "2026-01-01",
        "period_to": "2029-01-01",
        "timezone": "A".repeat(1100),
        "worker_pay_code_date_totals": totals
    });
    let reply = invoke_direct(&huge, &mut transport);
    assert_eq!(error_code(&reply), "validation_rejected");
    assert!(error_detail(&reply).contains("1000000-byte cap"));
}

// --- submit --------------------------------------------------------------------

fn golden_artifact_text() -> String {
    String::from_utf8(GOLDEN.to_vec()).expect("golden UTF-8")
}

#[test]
fn submit_sends_requests_in_plan_order_with_stable_idempotency_keys() {
    let mut request = golden_submit_request("run-golden-1");
    request["context"]["credentials"] = json!({ "api_token": SECRET_TOKEN });
    let ids = ["shift-1", "shift-2", "shift-3", "shift-4", "shift-5"];
    let mut responses: Vec<Result<Vec<u8>, Refusal>> =
        ids.iter().map(|id| approved_shift(id)).collect();
    responses.extend(ids.iter().map(|id| approved_shift(id)));
    let mut transport = ScriptedTransport::new(responses);

    let (first, calls1) = run_method(&mut transport, &request);
    assert_eq!(calls1, vec![5]);
    assert_eq!(first["ok"], json!(true), "reply: {first}");
    assert_eq!(first["status"], json!("succeeded"));
    assert_eq!(
        first["provider_reference"],
        json!("shift-1,shift-2,shift-3,shift-4,shift-5")
    );
    assert_eq!(first["detail"], json!("recorded 5 approved Deel shift(s)"));
    assert!(!first.to_string().contains(SECRET_TOKEN));

    let (second, calls2) = run_method(&mut transport, &request);
    assert_eq!(calls2, vec![5]);
    assert_eq!(second["provider_reference"], first["provider_reference"]);

    let recorded = transport.recorded_requests();
    assert_eq!(recorded.len(), 10);
    let artifact_text = golden_artifact_text();
    for (profile, request_json) in recorded {
        assert_eq!(profile, PRODUCTION_PROFILE);
        assert_eq!(request_json["method"], json!("POST"));
        assert_eq!(
            request_json["url"],
            json!("https://api.letsdeel.com/rest/time-tracking/shifts")
        );
        assert_only_allowed_headers(request_json);
        let key = request_json["headers"]["Idempotency-Key"]
            .as_str()
            .expect("idempotency key");
        assert!(key.starts_with("deel-"));
        assert!(key.len() <= 64);
        assert_eq!(
            request_json["headers"]["Content-Type"],
            json!("application/json")
        );
        let body = body_text(&request_json).expect("request body");
        assert!(artifact_text.contains(body), "body not in artifact: {body}");
        assert!(!body.contains(SECRET_TOKEN));
        assert!(!body.contains("api_token"));
        assert!(!body.contains("worked_hours\":null"));
        assert!(!request_json.to_string().contains(SECRET_TOKEN));
    }
    let first_keys: Vec<&str> = recorded[0..5]
        .iter()
        .filter_map(|(_, value)| value["headers"]["Idempotency-Key"].as_str())
        .collect();
    let second_keys: Vec<&str> = recorded[5..10]
        .iter()
        .filter_map(|(_, value)| value["headers"]["Idempotency-Key"].as_str())
        .collect();
    assert_eq!(first_keys, second_keys);
    let unique: BTreeSet<&str> = first_keys.iter().copied().collect();
    assert_eq!(unique.len(), 5);
    assert_eq!(
        body_text(&recorded[0].1).expect("first body"),
        "{\"data\":{\"contract_id\":\"contract-ada-01\",\"date\":\"2026-03-02\",\"type\":\"OVERTIME\",\"worked_hours\":0.75,\"timezone\":\"America/New_York\",\"status\":\"APPROVED\",\"description\":\"Marula approved time 2026-03-02 OVERTIME\"}}"
    );
}

#[test]
fn submit_uses_sandbox_base_url_when_configured() {
    let mut request = two_shift_submit_request("run-sandbox");
    request["context"]["base_url"] = json!(SANDBOX_BASE_URL);
    let mut transport =
        ScriptedTransport::new(vec![approved_shift("shift-1"), approved_shift("shift-2")]);
    let (reply, calls) = run_method(&mut transport, &request);
    assert_eq!(calls, vec![2]);
    assert_eq!(reply["provider_reference"], json!("shift-1,shift-2"));
    for (profile, request_json) in transport.recorded_requests() {
        assert_eq!(profile, SANDBOX_PROFILE);
        assert_eq!(
            request_json["url"],
            json!("https://api-staging.letsdeel.com/rest/time-tracking/shifts")
        );
        assert_only_allowed_headers(request_json);
    }
}

#[test]
fn submit_batches_shifts_across_continuations() {
    let mut request = base_request("submit");
    request["workers"] = json!([{"user_id": "u-1", "provider_worker_id": "contract-1"}]);
    request["pay_codes"] = json!([{"source_key": "regular", "provider_pay_code": "REGULAR"}]);
    let totals: Vec<Value> = (0..20)
        .map(|index| {
            json!({
                "user_id": "u-1",
                "pay_code_key": "regular",
                "work_date": iso_date_from_index(index),
                "minutes": 60
            })
        })
        .collect();
    request["dataset"] = json!({
        "period_from": "2026-01-01",
        "period_to": "2026-02-01",
        "timezone": "UTC",
        "worker_pay_code_date_totals": totals
    });
    request["idempotency_key"] = json!("run-batch");
    let responses: Vec<Result<Vec<u8>, Refusal>> = (0..20)
        .map(|index| approved_shift(&format!("id-{index}")))
        .collect();
    let mut transport = ScriptedTransport::new(responses);

    let first = invoke_direct(&request, &mut transport);
    assert_eq!(first["ok"], json!(true));
    assert_eq!(first["continue"], json!(true));
    assert_eq!(first["cursor"]["kind"], json!("submit"));
    assert_eq!(first["cursor"]["next"], json!(16));
    let created = first["cursor"]["created"].as_array().expect("created");
    assert_eq!(created.len(), 16);
    assert_eq!(created[0], json!("id-0"));
    assert_eq!(transport.recorded_requests().len(), 16);

    let mut continued = request.clone();
    continued["cursor"] = first["cursor"].clone();
    let second = invoke_direct(&continued, &mut transport);
    assert_eq!(second["ok"], json!(true));
    assert!(second.get("continue").is_none());
    let expected_reference = (0..20)
        .map(|index| format!("id-{index}"))
        .collect::<Vec<_>>()
        .join(",");
    assert_eq!(second["provider_reference"], json!(expected_reference));
    assert_eq!(
        second["detail"],
        json!("recorded 20 approved Deel shift(s)")
    );
    let recorded = transport.recorded_requests();
    assert_eq!(recorded.len(), 20);
    for (index, (_, request_json)) in recorded.iter().enumerate() {
        let key = request_json["headers"]["Idempotency-Key"]
            .as_str()
            .expect("idempotency key");
        let date = iso_date_from_index(index);
        let expected_key =
            derive_idempotency_key("run-batch", &format!("contract-1|{date}|REGULAR"), "post");
        assert_eq!(key, expected_key);
        assert!(body_text(request_json)
            .expect("body")
            .contains(&format!("\"date\":\"{date}\"")));
    }
}

#[test]
fn submit_patches_pending_shift_and_requires_approved() {
    let request = golden_submit_request("run-pending");
    let mut responses: Vec<Result<Vec<u8>, Refusal>> = Vec::new();
    responses.push(http_json(
        201,
        json!({"data": {"id": "shift-pending-1", "status": "PENDING"}}),
    ));
    responses.push(http_json(
        200,
        json!({"data": {"id": "shift-pending-1", "status": "APPROVED"}}),
    ));
    for id in ["shift-2", "shift-3", "shift-4", "shift-5"] {
        responses.push(approved_shift(id));
    }
    let mut transport = ScriptedTransport::new(responses);
    let (reply, calls) = run_method(&mut transport, &request);
    assert_eq!(calls, vec![6]);
    assert_eq!(reply["ok"], json!(true));
    assert_eq!(reply["status"], json!("succeeded"));
    assert_eq!(
        reply["provider_reference"],
        json!("shift-pending-1,shift-2,shift-3,shift-4,shift-5")
    );
    let recorded = transport.recorded_requests();
    assert_eq!(recorded.len(), 6);
    assert_eq!(recorded[0].1["method"], json!("POST"));
    assert_eq!(recorded[1].1["method"], json!("PATCH"));
    assert_eq!(
        recorded[1].1["url"],
        json!("https://api.letsdeel.com/rest/time-tracking/shifts/shift-pending-1")
    );
    assert_eq!(
        body_text(&recorded[1].1),
        Some("{\"data\":{\"status\":\"APPROVED\"}}")
    );
    assert_only_allowed_headers(&recorded[1].1);
    assert_eq!(
        recorded[1].1["headers"]["Content-Type"],
        json!("application/json")
    );
    let post_key = recorded[0].1["headers"]["Idempotency-Key"]
        .as_str()
        .expect("post key");
    let patch_key = recorded[1].1["headers"]["Idempotency-Key"]
        .as_str()
        .expect("patch key");
    assert_ne!(post_key, patch_key);
    assert!(patch_key.starts_with("deel-"));
    assert!(patch_key.len() <= 64);
}

#[test]
fn submit_pending_or_unapproved_patch_is_uncertain_and_keeps_shifts() {
    let request = two_shift_submit_request("run-still-pending");
    let responses = vec![
        approved_shift("shift-1"),
        http_json(201, json!({"data": {"id": "shift-2", "status": "PENDING"}})),
        http_json(200, json!({"data": {"id": "shift-2", "status": "PENDING"}})),
        http_json(200, json!({"data": {"id": "shift-2", "status": "PENDING"}})),
    ];
    let mut transport = ScriptedTransport::new(responses);
    let (reply, calls) = run_method(&mut transport, &request);
    assert_eq!(calls, vec![4]);
    assert_eq!(error_code(&reply), "provider_unavailable");
    let detail = error_detail(&reply);
    assert!(detail.contains("shift 2/2"));
    assert!(detail.contains("contract-1"));
    assert!(detail.contains("2026-03-03"));
    assert!(detail.contains("OVERTIME"));
    assert!(detail.contains("current status"));
    assert!(detail.contains("Deel reported status \"PENDING\""));
    assert!(!detail.contains(SECRET_TOKEN));
    assert!(!detail.contains("worked_hours"));
    let recorded = transport.recorded_requests();
    assert_eq!(
        recorded.len(),
        4,
        "uncertain outcome retains accepted shifts"
    );
    assert_eq!(recorded[3].1["method"], json!("GET"));
    assert!(recorded
        .iter()
        .all(|(_, request_json)| request_json["method"] != json!("DELETE")));

    let responses = vec![
        http_json(201, json!({"data": {"id": "shift-1", "status": "PENDING"}})),
        http_json(
            422,
            json!({"errors": [{"code": "INVALID_STATUS", "message": "Cannot approve"}]}),
        ),
    ];
    let mut transport = ScriptedTransport::new(responses);
    let (reply, calls) = run_method(&mut transport, &request);
    assert_eq!(calls, vec![2]);
    assert_eq!(error_code(&reply), "provider_unavailable");
    let detail = error_detail(&reply);
    assert!(detail.contains("INVALID_STATUS"));
    assert!(detail.contains("Deel approval failed for shift 1/2 (shift ID shift-1"));
    assert!(!detail.contains("worked_hours"));
    assert!(transport
        .recorded_requests()
        .iter()
        .all(|(_, request_json)| request_json["method"] != json!("DELETE")));
}

#[test]
fn submit_unconfirmed_patch_reads_current_shift_and_accepts_approved() {
    let request = two_shift_submit_request("run-replay-pending");
    let responses = vec![
        approved_shift("shift-1"),
        http_json(201, json!({"data": {"id": "shift-2", "status": "PENDING"}})),
        http_json(200, json!({"data": {"id": "shift-2", "status": "PENDING"}})),
        http_json(
            200,
            json!({"data": {"id": "shift-2", "status": "APPROVED"}}),
        ),
    ];
    let mut transport = ScriptedTransport::new(responses);
    let (reply, calls) = run_method(&mut transport, &request);
    assert_eq!(calls, vec![4]);
    assert_eq!(reply["ok"], json!(true));
    assert_eq!(reply["status"], json!("succeeded"));
    assert_eq!(reply["provider_reference"], json!("shift-1,shift-2"));
    let recorded = transport.recorded_requests();
    assert_eq!(recorded.len(), 4);
    assert_eq!(recorded[2].1["method"], json!("PATCH"));
    assert_eq!(recorded[3].1["method"], json!("GET"));
    assert_eq!(
        recorded[3].1["url"],
        json!("https://api.letsdeel.com/rest/time-tracking/shifts/shift-2")
    );
    assert_only_allowed_headers(&recorded[3].1);
    assert_eq!(recorded[3].1["body"], Value::Null);
}

#[test]
fn submit_idempotency_conflict_is_uncertain_and_keeps_shifts() {
    let request = two_shift_submit_request("run-conflict");
    let conflict = http_retry(
        409,
        json!({"errors": [{"code": "IDEMPOTENCY_CONFLICT", "message": "Request still in progress"}]}),
        5,
    );
    let mut transport = ScriptedTransport::new(vec![approved_shift("shift-1"), conflict]);
    let (reply, calls) = run_method(&mut transport, &request);
    assert_eq!(calls, vec![2]);
    assert_eq!(error_code(&reply), "provider_unavailable");
    let detail = error_detail(&reply);
    assert!(detail.contains("IDEMPOTENCY_CONFLICT"), "detail: {detail}");
    assert!(detail.contains("shift 2/2"), "detail: {detail}");
    let recorded = transport.recorded_requests();
    assert_eq!(recorded.len(), 2);
    assert!(recorded
        .iter()
        .all(|(_, request_json)| request_json["method"] != json!("DELETE")));
}

#[test]
fn submit_partial_failure_compensates_and_returns_original_error() {
    let request = two_shift_submit_request("run-compensate");
    for delete_status in [200u16, 204, 404] {
        let responses = vec![
            approved_shift("shift-1"),
            http_json(
                422,
                json!({"errors": [{"code": "CONTRACT_CLOSED", "message": "Contract is closed", "field": "contract_id", "details": {"status": "terminated"}}]}),
            ),
            http(delete_status, ""),
        ];
        let mut transport = ScriptedTransport::new(responses);
        let (reply, calls) = run_method(&mut transport, &request);
        assert_eq!(calls, vec![2, 1]);
        assert_eq!(error_code(&reply), "validation_rejected", "reply: {reply}");
        let detail = error_detail(&reply);
        assert!(detail.contains("CONTRACT_CLOSED"));
        assert!(detail.contains("Contract is closed"));
        assert!(detail.contains("field=contract_id"));
        assert!(detail.contains("details={\"status\":\"terminated\"}"));
        assert!(!detail.contains(SECRET_TOKEN));
        assert!(!detail.contains("worked_hours"));
        let recorded = transport.recorded_requests();
        assert_eq!(recorded.len(), 3);
        assert_eq!(recorded[0].1["method"], json!("POST"));
        assert_eq!(recorded[1].1["method"], json!("POST"));
        assert_eq!(recorded[2].1["method"], json!("DELETE"));
        assert_eq!(
            recorded[2].1["url"],
            json!("https://api.letsdeel.com/rest/time-tracking/shifts/shift-1")
        );
        assert_eq!(recorded[2].0, PRODUCTION_PROFILE);
        assert_only_allowed_headers(&recorded[2].1);
        assert_eq!(recorded[2].1["body"], Value::Null);
        assert!(recorded[2].1["headers"].get("Content-Type").is_none());
        assert!(recorded[2].1["headers"].get("Idempotency-Key").is_none());
    }

    // The first failed invocation returns an explicit compensation cursor.
    let responses = vec![
        approved_shift("shift-1"),
        http_json(
            422,
            json!({"errors": [{"code": "CONTRACT_CLOSED", "message": "Contract is closed"}]}),
        ),
        http(200, ""),
    ];
    let mut transport = ScriptedTransport::new(responses);
    let first = invoke_direct(&request, &mut transport);
    assert_eq!(first["ok"], json!(true));
    assert_eq!(first["continue"], json!(true));
    let cursor = &first["cursor"];
    assert_eq!(cursor["kind"], json!("compensate"));
    assert_eq!(cursor["remaining"], json!(["shift-1"]));
    assert_eq!(cursor["original_code"], json!("validation_rejected"));
    assert!(cursor["original_detail"]
        .as_str()
        .expect("original detail")
        .contains("CONTRACT_CLOSED"));
    assert!(cursor["original_retry_after"].is_null());
    assert!(cursor["context"]
        .as_str()
        .expect("context")
        .contains("shift 2/2 (contract contract-1, date 2026-03-03, type OVERTIME)"));
    assert_eq!(cursor["failures"], json!([]));
    assert_eq!(transport.recorded_requests().len(), 2);
    let mut continued = request.clone();
    continued["cursor"] = cursor.clone();
    let second = invoke_direct(&continued, &mut transport);
    assert_eq!(second["ok"], json!(false));
    assert_eq!(error_code(&second), "validation_rejected");
    assert!(second.get("continue").is_none());
    assert_eq!(transport.recorded_requests().len(), 3);
}

#[test]
fn submit_delete_202_or_failure_is_uncertain() {
    let request = two_shift_submit_request("run-delete-uncertain");
    let delete_cases: Vec<(Result<Vec<u8>, Refusal>, &str)> = vec![
        (
            http(202, "pending"),
            "delete shift-1 returned HTTP 202 (deletion pending, not confirmed)",
        ),
        (
            http_json(
                500,
                json!({"errors": [{"code": "INTERNAL", "message": "Delete failed"}]}),
            ),
            "delete shift-1 failed: Deel returned HTTP 500: code=INTERNAL message=Delete failed",
        ),
        (
            Err(Refusal::WorkerFailed),
            "delete shift-1 failed: provider_unavailable: Deel network request failed",
        ),
    ];
    for (delete_response, expected) in delete_cases {
        let responses = vec![
            approved_shift("shift-1"),
            http_json(
                422,
                json!({"errors": [{"code": "CONTRACT_CLOSED", "message": "Contract is closed"}]}),
            ),
            delete_response,
        ];
        let mut transport = ScriptedTransport::new(responses);
        let (reply, calls) = run_method(&mut transport, &request);
        assert_eq!(calls, vec![2, 1]);
        assert_eq!(error_code(&reply), "provider_unavailable", "reply: {reply}");
        let detail = error_detail(&reply);
        assert!(detail.contains("compensation failed"), "detail: {detail}");
        assert!(detail.contains("original failure"), "detail: {detail}");
        assert!(detail.contains("CONTRACT_CLOSED"), "detail: {detail}");
        assert!(
            detail.contains(expected),
            "missing {expected:?} in {detail}"
        );
        assert!(!detail.contains(SECRET_TOKEN));
        assert!(!detail.contains("worked_hours"));
    }
}

#[test]
fn submit_original_uncertain_keeps_accepted_shifts_for_resend() {
    let request = two_shift_submit_request("run-uncertain");
    let responses = vec![
        approved_shift("shift-1"),
        http_json(
            503,
            json!({"errors": [{"code": "UNAVAILABLE", "message": "Try later"}]}),
        ),
    ];
    let mut transport = ScriptedTransport::new(responses);
    let (reply, calls) = run_method(&mut transport, &request);
    assert_eq!(calls, vec![2]);
    assert_eq!(error_code(&reply), "provider_unavailable");
    let detail = error_detail(&reply);
    assert!(detail.contains("shift 2/2"));
    assert!(detail.contains("contract-1"));
    assert!(detail.contains("2026-03-03"));
    assert!(detail.contains("OVERTIME"));
    assert!(detail.contains("UNAVAILABLE"));
    assert!(!detail.contains(SECRET_TOKEN));
    assert!(!detail.contains("worked_hours"));
    let first_recorded = transport.recorded_requests().to_vec();
    assert_eq!(first_recorded.len(), 2);
    assert!(first_recorded
        .iter()
        .all(|(_, request_json)| request_json["method"] != json!("DELETE")));

    let mut replay =
        ScriptedTransport::new(vec![approved_shift("shift-1"), approved_shift("shift-2")]);
    let (resend, _) = run_method(&mut replay, &request);
    assert_eq!(resend["ok"], json!(true));
    assert_eq!(resend["provider_reference"], json!("shift-1,shift-2"));
    assert_eq!(
        first_recorded[0].1["headers"]["Idempotency-Key"],
        replay.recorded_requests()[0].1["headers"]["Idempotency-Key"]
    );

    // Transport/budget failures are unavailable and uncertain, retaining shifts.
    let mut budget =
        ScriptedTransport::new(vec![approved_shift("shift-1"), Err(Refusal::FuelExhausted)]);
    let (reply, _) = run_method(&mut budget, &request);
    assert_eq!(error_code(&reply), "provider_unavailable");
    assert!(error_detail(&reply).contains("shift 2/2"));
    assert!(error_detail(&reply).contains("provider_unavailable: Deel request budget exhausted"));
    assert!(budget
        .recorded_requests()
        .iter()
        .all(|(_, request_json)| request_json["method"] != json!("DELETE")));

    // A Network error keeps the network_failed code through fail_after.
    let network_reply = parse_reply(
        fail_after_reply(
            "Deel submission failed at shift 2/2 (contract contract-1, date 2026-03-03, type OVERTIME)",
            ProviderError::Network {
                detail: "connection reset".to_string(),
            },
            false,
            &["shift-1".to_string()],
        )
        .as_bytes(),
    );
    assert_eq!(error_code(&network_reply), "network_failed");
    assert_eq!(
        error_detail(&network_reply),
        "Deel submission failed at shift 2/2 (contract contract-1, date 2026-03-03, type OVERTIME); network_failed: connection reset"
    );
}

#[test]
fn submit_malformed_success_response_is_uncertain_and_keeps_shifts() {
    let request = two_shift_submit_request("run-malformed");
    let bad_responses: Vec<(Result<Vec<u8>, Refusal>, &str)> = vec![
        (
            http(200, ""),
            "Deel returned an empty created shift response",
        ),
        (
            http(200, "not json"),
            "Deel returned malformed JSON for the created shift response",
        ),
        (
            http_json(200, json!({"data": {"status": "APPROVED"}})),
            "Deel returned a created shift response without a shift ID",
        ),
        (
            http_json(200, json!({"status": "APPROVED", "id": "shift-2"})),
            "Deel returned a created shift response without a data object",
        ),
        (
            http_json(
                200,
                json!({"data": {"id": "../evil", "status": "APPROVED"}}),
            ),
            "Deel returned a created shift ID that is not path-safe",
        ),
        (
            http_json(
                200,
                json!({"data": {"id": "shift-2", "status": "WHATEVER"}}),
            ),
            "Deel returned unexpected shift status \"WHATEVER\" after creation",
        ),
    ];
    for (bad, expected) in bad_responses {
        let responses = vec![approved_shift("shift-1"), bad];
        let mut transport = ScriptedTransport::new(responses);
        let (reply, calls) = run_method(&mut transport, &request);
        assert_eq!(calls, vec![2]);
        assert_eq!(error_code(&reply), "provider_unavailable", "reply: {reply}");
        let detail = error_detail(&reply);
        assert!(detail.contains("shift 2/2"));
        assert!(
            detail.contains(expected),
            "missing {expected:?} in {detail}"
        );
        assert!(!detail.contains(SECRET_TOKEN));
        assert!(!detail.contains("worked_hours"));
        assert_eq!(transport.recorded_requests().len(), 2);
        assert!(transport
            .recorded_requests()
            .iter()
            .all(|(_, request_json)| request_json["method"] != json!("DELETE")));
    }
}

#[test]
fn submit_empty_plan_missing_token_and_bad_key_fail_before_http() {
    let mut transport = ScriptedTransport::new(Vec::new());
    let mut empty = two_shift_submit_request("run-empty");
    empty["dataset"]["worker_pay_code_date_totals"] = json!([]);
    let reply = invoke_direct(&empty, &mut transport);
    assert_eq!(error_code(&reply), "validation_rejected");
    assert_eq!(
        error_detail(&reply),
        "the Deel export contains no approved shifts to submit"
    );
    assert!(transport.recorded_requests().is_empty());

    let mut no_key = two_shift_submit_request("");
    let reply = invoke_direct(&no_key, &mut transport);
    assert_eq!(error_code(&reply), "validation_rejected");
    assert_eq!(
        error_detail(&reply),
        "a Deel submission requires a non-empty idempotency key"
    );
    no_key = two_shift_submit_request("run-ok");
    no_key
        .as_object_mut()
        .expect("object")
        .remove("idempotency_key");
    let reply = invoke_direct(&no_key, &mut transport);
    assert_eq!(error_code(&reply), "validation_rejected");
    assert!(transport.recorded_requests().is_empty());

    let mut no_token = two_shift_submit_request("run-no-token");
    no_token["context"]["credential_fields"] = json!([]);
    let reply = invoke_direct(&no_token, &mut transport);
    assert_eq!(error_code(&reply), "configuration_error");
    assert_eq!(
        error_detail(&reply),
        "Deel connection requires an api_token credential"
    );
    assert!(transport.recorded_requests().is_empty());

    let mut invalid_plan = two_shift_submit_request("run-invalid-plan");
    invalid_plan["workers"][0]["provider_worker_id"] = json!("../bad");
    let reply = invoke_direct(&invalid_plan, &mut transport);
    assert_eq!(error_code(&reply), "validation_rejected");
    assert!(error_detail(&reply).contains("has an invalid Deel contract ID"));
    assert!(transport.recorded_requests().is_empty());
}

#[test]
fn submit_compensation_batches_more_than_sixty_deletes() {
    let mut request = base_request("submit");
    request["workers"] = json!([{"user_id": "u-1", "provider_worker_id": "contract-1"}]);
    request["pay_codes"] = json!([{"source_key": "regular", "provider_pay_code": "REGULAR"}]);
    let totals: Vec<Value> = (0..66)
        .map(|index| {
            json!({
                "user_id": "u-1",
                "pay_code_key": "regular",
                "work_date": iso_date_from_index(index),
                "minutes": 60
            })
        })
        .collect();
    request["dataset"] = json!({
        "period_from": "2026-01-01",
        "period_to": "2029-01-01",
        "timezone": "UTC",
        "worker_pay_code_date_totals": totals
    });
    request["idempotency_key"] = json!("run-compensate-many");
    let mut responses: Vec<Result<Vec<u8>, Refusal>> = Vec::new();
    for index in 0..65 {
        responses.push(approved_shift(&format!("id-{}", index + 1)));
    }
    responses.push(http_json(
        422,
        json!({"errors": [{"code": "CONTRACT_CLOSED", "message": "Contract is closed"}]}),
    ));
    for _ in 0..65 {
        responses.push(http(200, ""));
    }
    let mut transport = ScriptedTransport::new(responses);
    let (reply, calls) = run_method(&mut transport, &request);
    assert_eq!(calls, vec![16, 16, 16, 16, 2, 60, 5]);
    assert_eq!(error_code(&reply), "validation_rejected");
    assert!(error_detail(&reply).contains("CONTRACT_CLOSED"));
    let recorded = transport.recorded_requests();
    assert_eq!(recorded.len(), 66 + 65);
    let deletes: Vec<&str> = recorded[66..]
        .iter()
        .map(|(_, request_json)| {
            assert_eq!(request_json["method"], json!("DELETE"));
            request_json["url"]
                .as_str()
                .expect("url")
                .rsplit('/')
                .next()
                .expect("id")
        })
        .collect();
    let expected_order: Vec<String> = (0..65).map(|index| format!("id-{}", 65 - index)).collect();
    let expected_refs: Vec<&str> = expected_order.iter().map(String::as_str).collect();
    assert_eq!(deletes, expected_refs);
}

#[test]
fn submit_compensation_continues_with_leftover_ids() {
    // Drive a compensation cursor with more than 60 remaining ids directly,
    // confirming a failed batch carries failures and remaining ids forward.
    let mut request = two_shift_submit_request("run-leftover");
    request["cursor"] = json!({
        "kind": "compensate",
        "remaining": (1..=61).rev().map(|index| format!("id-{index}")).collect::<Vec<_>>(),
        "original_code": "validation_rejected",
        "original_detail": "Deel returned HTTP 422: code=CONTRACT_CLOSED",
        "original_retry_after": null,
        "context": "Deel submission failed at shift 61/61 (contract contract-1, date 2026-03-02, type REGULAR)",
        "failures": []
    });
    let mut responses: Vec<Result<Vec<u8>, Refusal>> = Vec::new();
    for index in 0..60 {
        if index == 0 {
            responses.push(http(202, "pending"));
        } else {
            responses.push(http(200, ""));
        }
    }
    responses.push(http(204, ""));
    let mut transport = ScriptedTransport::new(responses);
    let first = invoke_direct(&request, &mut transport);
    assert_eq!(first["ok"], json!(true));
    assert_eq!(first["continue"], json!(true));
    assert_eq!(first["cursor"]["remaining"], json!(["id-1"]));
    assert_eq!(
        first["cursor"]["failures"],
        json!(["delete id-61 returned HTTP 202 (deletion pending, not confirmed)"])
    );
    let mut continued = request.clone();
    continued["cursor"] = first["cursor"].clone();
    let second = invoke_direct(&continued, &mut transport);
    assert_eq!(second["ok"], json!(false));
    assert_eq!(error_code(&second), "provider_unavailable");
    assert!(error_detail(&second).contains("compensation failed"));
    assert!(error_detail(&second).contains("HTTP 202 (deletion pending, not confirmed)"));
}

// --- fetch_status --------------------------------------------------------------

#[test]
fn fetch_status_maps_all_states_and_precedence() {
    let cases: Vec<(Vec<Result<Vec<u8>, Refusal>>, &str, Option<&str>)> = vec![
        (
            vec![
                http_json(200, json!({"data": {"id": "s1", "status": "APPROVED"}})),
                http_json(200, json!({"data": {"id": "s2", "status": "approved"}})),
            ],
            "succeeded",
            None,
        ),
        (
            vec![
                http_json(200, json!({"data": {"id": "s1", "status": "APPROVED"}})),
                http_json(200, json!({"data": {"id": "s2", "status": "PENDING"}})),
            ],
            "submitted",
            Some("1 of 2 Deel shift(s) are still pending approval"),
        ),
        (
            vec![
                http_json(200, json!({"data": {"id": "s1", "status": "APPROVED"}})),
                http_json(
                    200,
                    json!({"data": {"id": "s2", "status": "REJECTED", "rejection_reason": "Outside contract dates"}}),
                ),
            ],
            "failed",
            Some("Deel shift s2 status is REJECTED: Outside contract dates"),
        ),
        (
            vec![
                http_json(200, json!({"data": {"id": "s1", "status": "PENDING"}})),
                http_json(200, json!({"data": {"id": "s2", "status": "CANCELLED"}})),
            ],
            "failed",
            Some("Deel shift s2 status is CANCELLED"),
        ),
        (
            vec![
                http_json(200, json!({"data": {"id": "s1", "status": "APPROVED"}})),
                http_json(
                    404,
                    json!({"errors": [{"code": "NOT_FOUND", "message": "No shift"}]}),
                ),
            ],
            "unknown",
            Some("Deel shift(s) not found: s2"),
        ),
        (
            vec![
                http_json(200, json!({"data": {"id": "s1", "status": "PENDING"}})),
                http_json(404, json!({"errors": [{"code": "NOT_FOUND"}]})),
            ],
            "unknown",
            Some("Deel shift(s) not found: s2"),
        ),
    ];
    for (responses, expected_state, expected_detail) in cases {
        let mut transport = ScriptedTransport::new(responses);
        let reply = invoke_direct(&fetch_request("s1,s2"), &mut transport);
        assert_eq!(reply["ok"], json!(true));
        assert_eq!(reply["provider_reference"], json!("s1,s2"));
        assert_eq!(reply["state"], json!(expected_state));
        match expected_detail {
            Some(detail) => assert_eq!(reply["detail"], json!(detail)),
            None => assert_eq!(reply["detail"], Value::Null),
        }
        let recorded = transport.recorded_requests();
        assert_eq!(recorded.len(), 2);
        assert_eq!(
            recorded[0].1["url"],
            json!("https://api.letsdeel.com/rest/time-tracking/shifts/s1")
        );
        assert_eq!(
            recorded[1].1["url"],
            json!("https://api.letsdeel.com/rest/time-tracking/shifts/s2")
        );
        for (profile, request_json) in recorded {
            assert_eq!(profile, PRODUCTION_PROFILE);
            assert_eq!(request_json["method"], json!("GET"));
            assert_only_allowed_headers(request_json);
            assert_eq!(request_json["body"], Value::Null);
        }
    }
}

#[test]
fn fetch_status_uses_rejection_message_fallback_and_trims() {
    let mut transport = ScriptedTransport::new(vec![http_json(
        200,
        json!({"data": {"id": "s1", "status": " REJECTED ", "message": "  Bad hours  "}}),
    )]);
    let reply = invoke_direct(&fetch_request("s1"), &mut transport);
    assert_eq!(reply["state"], json!("failed"));
    assert_eq!(
        reply["detail"],
        json!("Deel shift s1 status is REJECTED: Bad hours")
    );
}

#[test]
fn fetch_status_batches_requests_across_continuations() {
    let reference = (0..17)
        .map(|index| format!("s{index}"))
        .collect::<Vec<_>>()
        .join(",");
    let responses: Vec<Result<Vec<u8>, Refusal>> = (0..17)
        .map(|index| {
            if index == 0 {
                http_json(200, json!({"data": {"id": "s0", "status": "PENDING"}}))
            } else {
                http_json(
                    200,
                    json!({"data": {"id": format!("s{index}"), "status": "APPROVED"}}),
                )
            }
        })
        .collect();
    let mut request = fetch_request(&reference);
    let mut transport = ScriptedTransport::new(responses);
    let first = invoke_direct(&request, &mut transport);
    assert_eq!(first["ok"], json!(true));
    assert_eq!(first["continue"], json!(true));
    assert_eq!(first["cursor"]["kind"], json!("fetch_status"));
    assert_eq!(first["cursor"]["next"], json!(16));
    assert_eq!(first["cursor"]["pending"], json!(1));
    assert_eq!(first["cursor"]["failed"], json!([]));
    assert_eq!(first["cursor"]["missing"], json!([]));
    assert_eq!(transport.recorded_requests().len(), 16);

    request["cursor"] = first["cursor"].clone();
    let second = invoke_direct(&request, &mut transport);
    assert_eq!(second["ok"], json!(true));
    assert!(second.get("continue").is_none());
    assert_eq!(second["provider_reference"], json!(reference));
    assert_eq!(second["state"], json!("submitted"));
    assert_eq!(
        second["detail"],
        json!("1 of 17 Deel shift(s) are still pending approval")
    );
    assert_eq!(transport.recorded_requests().len(), 17);
}

#[test]
fn fetch_status_propagates_taxonomy_and_malformed_errors() {
    let cases: Vec<(Result<Vec<u8>, Refusal>, &str, &str, Option<u64>)> = vec![
        (
            http_json(401, json!({"errors": [{"code": "UNAUTHORIZED"}]})),
            "auth_failed",
            "UNAUTHORIZED",
            None,
        ),
        (
            http_retry(429, json!({"errors": [{"code": "RATE_LIMITED"}]}), 5),
            "rate_limited",
            "RATE_LIMITED",
            Some(5),
        ),
        (
            http_json(503, json!({"errors": [{"code": "UNAVAILABLE"}]})),
            "provider_unavailable",
            "UNAVAILABLE",
            None,
        ),
        (
            http(200, ""),
            "provider_unavailable",
            "Deel returned an empty shift response",
            None,
        ),
        (
            http(200, "not json"),
            "provider_unavailable",
            "Deel returned malformed JSON for the shift response",
            None,
        ),
        (
            http_json(200, json!({"data": {"id": "s1"}})),
            "provider_unavailable",
            "Deel shift response for s1 has no status",
            None,
        ),
        (
            http_json(200, json!({"id": "s1", "status": "APPROVED"})),
            "provider_unavailable",
            "Deel shift response for s1 is missing the data object",
            None,
        ),
    ];
    for (response, expected_code, needle, retry) in cases {
        let mut transport = ScriptedTransport::new(vec![response]);
        let reply = invoke_direct(&fetch_request("s1"), &mut transport);
        assert_eq!(error_code(&reply), expected_code, "reply: {reply}");
        assert!(error_detail(&reply).contains(needle), "reply: {reply}");
        assert_eq!(
            reply["error"]
                .get("retry_after_secs")
                .and_then(Value::as_u64),
            retry
        );
    }
}

#[test]
fn provider_reference_parsing_is_strict() {
    assert_eq!(
        parse_provider_reference("shift-1,shift_2,ABC").expect("valid reference"),
        vec![
            "shift-1".to_string(),
            "shift_2".to_string(),
            "ABC".to_string()
        ]
    );
    let bad_refs = vec![
        "".to_string(),
        ",".to_string(),
        "shift-1,".into(),
        ",shift-1".into(),
        "shift-1,,shift-2".into(),
        " shift-1".into(),
        "shift-1 ".into(),
        "../evil".into(),
        "shift/1".into(),
        "shift 1".into(),
        "shift.1".into(),
        "shift\n1".into(),
        "a".repeat(65),
        "shift-1,shift-1".into(),
        (0..=MAX_SHIFTS)
            .map(|index| format!("s{index}"))
            .collect::<Vec<_>>()
            .join(","),
        "a".repeat(MAX_PROVIDER_REFERENCE_BYTES + 1),
    ];
    for bad in bad_refs {
        let error = parse_provider_reference(&bad).expect_err("invalid reference");
        assert!(matches!(error, ProviderError::Validation { .. }));
        assert!(!format!("{error:?}").contains(SECRET_TOKEN));
    }
}

#[test]
fn fetch_status_rejects_bad_reference_before_http() {
    let mut transport = ScriptedTransport::new(Vec::new());
    let reply = invoke_direct(&fetch_request("../evil"), &mut transport);
    assert_eq!(error_code(&reply), "validation_rejected");
    assert!(error_detail(&reply).contains("invalid shift ID"));
    assert!(transport.recorded_requests().is_empty());

    let reply = invoke_direct(&fetch_request(""), &mut transport);
    assert_eq!(error_code(&reply), "validation_rejected");
    assert_eq!(error_detail(&reply), "Deel provider reference is empty");
    assert!(transport.recorded_requests().is_empty());

    let mut missing = fetch_request("s1");
    missing
        .as_object_mut()
        .expect("object")
        .remove("provider_reference");
    let reply = invoke_direct(&missing, &mut transport);
    assert_eq!(error_code(&reply), "validation_rejected");
    assert!(transport.recorded_requests().is_empty());
}

// --- dev stub ------------------------------------------------------------------

#[test]
fn dev_stub_requires_dev_tools_and_fixture_mode() {
    let mut request = base_request("test_connection");
    request["context"]["dev_tools"] = json!(true);
    request["context"]["settings"] = json!({"fixture_mode": "succeed"});
    let mut transport = ScriptedTransport::new(Vec::new());
    let reply = invoke_direct(&request, &mut transport);
    assert_eq!(reply["ok"], json!(true));
    assert_eq!(
        reply["account"],
        json!("Deel stub organization (org-deel-stub)")
    );
    assert_eq!(
        reply["detail"],
        json!("Deel API accepted api_token for account Deel stub organization (org-deel-stub)")
    );
    assert!(transport.recorded_requests().is_empty());

    // dev_tools false never uses the stub even with fixture_mode succeed.
    let mut production = base_request("test_connection");
    production["context"]["settings"] = json!({"fixture_mode": "succeed"});
    let mut transport = ScriptedTransport::new(vec![http_json(
        200,
        json!({"data": [], "organization": {"id": "real-1", "name": "Real Org"}}),
    )]);
    let reply = invoke_direct(&production, &mut transport);
    assert_eq!(reply["account"], json!("Real Org (real-1)"));
    assert_eq!(transport.recorded_requests().len(), 1);

    // dev_tools true with a different fixture_mode uses the host transport.
    let mut other = base_request("test_connection");
    other["context"]["dev_tools"] = json!(true);
    other["context"]["settings"] = json!({"fixture_mode": "other"});
    let mut transport = ScriptedTransport::new(vec![http_json(
        200,
        json!({"data": [], "organization": {"id": "real-1", "name": "Real Org"}}),
    )]);
    let reply = invoke_direct(&other, &mut transport);
    assert_eq!(reply["account"], json!("Real Org (real-1)"));
    assert_eq!(transport.recorded_requests().len(), 1);

    // The stub still requires the api_token credential field.
    let mut missing = request.clone();
    missing["context"]["credential_fields"] = json!([]);
    let mut transport = ScriptedTransport::new(Vec::new());
    let reply = invoke_direct(&missing, &mut transport);
    assert_eq!(error_code(&reply), "configuration_error");
    assert_eq!(
        error_detail(&reply),
        "Deel connection requires an api_token credential"
    );
    assert!(transport.recorded_requests().is_empty());
}

#[test]
fn dev_stub_validate_submit_and_fetch_status_end_to_end() {
    let mut request = two_shift_request("validate_mappings");
    request["context"]["dev_tools"] = json!(true);
    request["context"]["settings"] = json!({"fixture_mode": "succeed"});
    request["workers"] = json!([{"user_id": "u-1", "provider_worker_id": "c-1"}]);
    request["pay_codes"] = json!([{"source_key": "normal", "provider_pay_code": "REGULAR"}]);
    let mut transport = ScriptedTransport::new(Vec::new());
    let reply = invoke_direct(&request, &mut transport);
    assert_eq!(reply["ok"], json!(true));
    assert_eq!(reply["issues"], json!([]));
    assert!(transport.recorded_requests().is_empty());

    let mut submit = two_shift_submit_request("run-stub");
    submit["context"]["dev_tools"] = json!(true);
    submit["context"]["settings"] = json!({"fixture_mode": "succeed"});
    let reply = invoke_direct(&submit, &mut transport);
    assert_eq!(reply["ok"], json!(true), "reply: {reply}");
    assert_eq!(reply["status"], json!("succeeded"));
    let expected_first = {
        let key = derive_idempotency_key("run-stub", "contract-1|2026-03-02|REGULAR", "post");
        let digest = sha256_hex(key.as_bytes());
        format!("stub-{}", &digest[..24])
    };
    let expected_second = {
        let key = derive_idempotency_key("run-stub", "contract-1|2026-03-03|OVERTIME", "post");
        let digest = sha256_hex(key.as_bytes());
        format!("stub-{}", &digest[..24])
    };
    let reference = format!("{expected_first},{expected_second}");
    assert_eq!(reply["provider_reference"], json!(reference));
    assert_eq!(reply["detail"], json!("recorded 2 approved Deel shift(s)"));
    assert!(transport.recorded_requests().is_empty());

    let mut fetch = fetch_request(&reference);
    fetch["context"]["dev_tools"] = json!(true);
    fetch["context"]["settings"] = json!({"fixture_mode": "succeed"});
    let reply = invoke_direct(&fetch, &mut transport);
    assert_eq!(reply["ok"], json!(true));
    assert_eq!(reply["provider_reference"], json!(reference));
    assert_eq!(reply["state"], json!("succeeded"));
    assert_eq!(reply["detail"], Value::Null);
    assert!(transport.recorded_requests().is_empty());
}

#[test]
fn dev_stub_routes_match_native_contract() {
    let post = dev_stub_response(
        "https://api.letsdeel.com/rest/time-tracking/shifts",
        Method::Post,
        Some("{\"data\":{}}"),
        Some("seed-1"),
    );
    assert_eq!(post.status, 201);
    let body: Value = serde_json::from_slice(&post.body).expect("post body");
    let expected_id = format!("stub-{}", &sha256_hex(b"seed-1")[..24]);
    assert_eq!(body["data"]["id"], json!(expected_id));
    assert_eq!(body["data"]["status"], json!("APPROVED"));

    let body_seed = dev_stub_response(
        "https://api.letsdeel.com/rest/time-tracking/shifts",
        Method::Post,
        Some("body-seed"),
        None,
    );
    let body_seed_json: Value = serde_json::from_slice(&body_seed.body).expect("body seed");
    assert_eq!(
        body_seed_json["data"]["id"],
        json!(format!("stub-{}", &sha256_hex(b"body-seed")[..24]))
    );

    let contracts = dev_stub_response(
        "https://api.letsdeel.com/rest/contracts?limit=1",
        Method::Get,
        None,
        None,
    );
    assert_eq!(contracts.status, 200);
    let contracts_json: Value = serde_json::from_slice(&contracts.body).expect("contracts body");
    assert_eq!(contracts_json["data"], json!([]));
    assert_eq!(
        contracts_json["organization"],
        json!({"id": "org-deel-stub", "name": "Deel stub organization"})
    );

    let contract = dev_stub_response(
        "https://api.letsdeel.com/rest/contracts/c-1",
        Method::Get,
        None,
        None,
    );
    assert_eq!(contract.status, 200);
    let contract_json: Value = serde_json::from_slice(&contract.body).expect("contract");
    assert_eq!(
        contract_json["data"],
        json!({"id": "c-1", "status": "active", "type": "hris_direct_employee"})
    );

    let patch = dev_stub_response(
        "https://api.letsdeel.com/rest/time-tracking/shifts/shift-9",
        Method::Patch,
        Some("{\"data\":{\"status\":\"APPROVED\"}}"),
        Some("approve-key"),
    );
    assert_eq!(patch.status, 200);
    let patch_json: Value = serde_json::from_slice(&patch.body).expect("patch");
    assert_eq!(
        patch_json["data"],
        json!({"id": "shift-9", "status": "APPROVED"})
    );

    let get = dev_stub_response(
        "https://api.letsdeel.com/rest/time-tracking/shifts/shift-9",
        Method::Get,
        None,
        None,
    );
    assert_eq!(get.status, 200);
    let get_json: Value = serde_json::from_slice(&get.body).expect("get");
    assert_eq!(
        get_json["data"],
        json!({"id": "shift-9", "status": "APPROVED"})
    );

    let delete = dev_stub_response(
        "https://api.letsdeel.com/rest/time-tracking/shifts/shift-9",
        Method::Delete,
        None,
        None,
    );
    assert_eq!(delete.status, 200);
    let delete_json: Value = serde_json::from_slice(&delete.body).expect("delete");
    assert_eq!(
        delete_json["data"],
        json!({"deleted": true, "id": "shift-9"})
    );

    let missing = dev_stub_response(
        "https://api.letsdeel.com/rest/unknown",
        Method::Get,
        None,
        None,
    );
    assert_eq!(missing.status, 404);
    let missing_json: Value = serde_json::from_slice(&missing.body).expect("missing");
    assert_eq!(missing_json["errors"][0]["code"], json!("NOT_FOUND"));
    assert_eq!(
        missing_json["errors"][0]["message"],
        json!("Deel stub route not found")
    );
}

// --- malformed requests / parser ----------------------------------------------

#[test]
fn malformed_requests_return_typed_errors() {
    let mut transport = ScriptedTransport::new(Vec::new());
    let input = b"not json";
    let reply = parse_reply(&handle_with_transport(input, &mut transport));
    assert_eq!(error_code(&reply), "configuration_error");
    assert_eq!(error_detail(&reply), "request is not valid JSON");

    let reply = parse_reply(&handle_with_transport(b"", &mut transport));
    assert_eq!(error_code(&reply), "configuration_error");

    let unknown = json!({"method": "nope"});
    let reply = invoke_direct(&unknown, &mut transport);
    assert_eq!(error_code(&reply), "configuration_error");
    assert!(error_detail(&reply).contains("unknown method `nope`"));

    let missing_workers = json!({"method": "validate_mappings", "pay_codes": []});
    let reply = invoke_direct(&missing_workers, &mut transport);
    assert_eq!(error_code(&reply), "configuration_error");

    let missing_pay_codes = json!({"method": "validate_mappings", "workers": []});
    let reply = invoke_direct(&missing_pay_codes, &mut transport);
    assert_eq!(error_code(&reply), "configuration_error");

    let mut missing_dataset = golden_request("generate_artifact");
    missing_dataset
        .as_object_mut()
        .expect("object")
        .remove("dataset");
    let reply = invoke_direct(&missing_dataset, &mut transport);
    assert_eq!(error_code(&reply), "validation_rejected");
    assert_eq!(error_detail(&reply), "dataset is missing");

    let mut missing_totals = golden_request("generate_artifact");
    missing_totals["dataset"]
        .as_object_mut()
        .expect("dataset")
        .remove("worker_pay_code_date_totals");
    let reply = invoke_direct(&missing_totals, &mut transport);
    assert_eq!(error_code(&reply), "validation_rejected");
    assert_eq!(
        error_detail(&reply),
        "dataset.worker_pay_code_date_totals is missing"
    );

    let mut fractional = golden_request("generate_artifact");
    fractional["dataset"]["worker_pay_code_date_totals"][0]["minutes"] = json!(1.5);
    let reply = invoke_direct(&fractional, &mut transport);
    assert_eq!(error_code(&reply), "validation_rejected");
    assert_eq!(error_detail(&reply), "date total minutes is missing");

    let mut missing_user = golden_request("generate_artifact");
    missing_user["dataset"]["worker_pay_code_date_totals"][0]
        .as_object_mut()
        .expect("total")
        .remove("user_id");
    let reply = invoke_direct(&missing_user, &mut transport);
    assert_eq!(error_code(&reply), "validation_rejected");
    assert_eq!(error_detail(&reply), "date total user_id is missing");

    let mut bad_base_url = base_request("test_connection");
    bad_base_url["context"]["base_url"] = json!("https://evil.example/rest");
    let reply = invoke_direct(&bad_base_url, &mut transport);
    assert_eq!(error_code(&reply), "configuration_error");
    assert!(error_detail(&reply).contains("host is not an allowed Deel REST host"));
    assert!(transport.recorded_requests().is_empty());
}

#[test]
fn deterministic_idempotency_keys_match_native_derivation() {
    // sha256("run|contract|date|type|post"), first 48 hex chars prefixed "deel-".
    let expected = format!(
        "deel-{}",
        &sha256_hex(b"run|contract-1|2026-03-02|REGULAR|post")[..48]
    );
    assert_eq!(
        derive_idempotency_key("run", "contract-1|2026-03-02|REGULAR", "post"),
        expected
    );
    assert_ne!(
        derive_idempotency_key("run", "contract-1|2026-03-02|REGULAR", "post"),
        derive_idempotency_key("run", "contract-1|2026-03-02|REGULAR", "approve")
    );
    assert_eq!(GOLDEN_SHA256.len(), 64);
}
