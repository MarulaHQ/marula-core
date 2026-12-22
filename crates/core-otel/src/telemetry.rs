//! Process telemetry bootstrap: tracing subscriber + optional OTLP export.
//!
//! Purpose: [`init`] is the ONE call every binary makes at startup. It
//! installs:
//! - an `EnvFilter` (see [`crate::filter`]) shared by the stdout fmt layer
//!   and — when enabled — the OpenTelemetry span layer;
//! - when `OTEL_EXPORTER_OTLP_ENDPOINT` is set (non-empty): an OTLP/HTTP
//!   protobuf exporter for traces (batch processor) and metrics (periodic
//!   reader, 30 s), registered globally so `opentelemetry::global::meter`
//!   instruments bind to it and W3C trace context flows through spans.
//!
//! None mode (default): with no endpoint set, NO SDK object is built, NO
//! global provider is installed, and the returned guard carries only the
//! mode marker. Overhead vs. the pre-otel baseline: one env read and one
//! branch per metric helper call. This is the documented none-mode
//! equivalent of core-mail/core-store.
//!
//! TLS: an `https://` endpoint uses a blocking reqwest client built with the
//! public roots and, when configured, the internal CA at `MARULA_HTTP_TLS_CA`
//! (explicit, or `/etc/marula/tls/ca.crt` when `MARULA_HTTP_TLS=on`). TLS 1.3
//! is preferred with the aws-lc-rs provider and its hybrid key-exchange group;
//! TLS 1.2 is permitted so a public collector that only speaks it keeps
//! exporting. With the switch off and no explicit
//! CA the client uses the public roots alone so a public collector needs no
//! internal CA file. The client is handed
//! to the exporter through `with_http_client`, so no `SSL_CERT_FILE` replacement
//! is needed and a configured CA path that is missing refuses with the path
//! named. Each signal keeps its own `OTEL_EXPORTER_OTLP_<SIGNAL>_TIMEOUT` over
//! the global timeout. With `MARULA_REQUIRE_TRANSPORT_TLS=1` and the HTTP TLS
//! switch on, an `http://` endpoint is refused at boot instead of exporting
//! telemetry in plaintext.
//!
//! Non-purpose: no retry/backoff policy tuning beyond SDK defaults, no
//! log-export pipeline — stdout logs belong to the platform's log driver.

use opentelemetry::trace::TracerProvider as _;
use opentelemetry_otlp::{
    LogExporter, MetricExporter, Protocol, SpanExporter, WithExportConfig, WithHttpConfig,
};
use opentelemetry_sdk::{
    logs::SdkLoggerProvider,
    metrics::{PeriodicReader, SdkMeterProvider},
    resource::Resource,
    trace::{BatchSpanProcessor, SdkTracerProvider},
};
use std::time::Duration;

use crate::filter;

/// The single switch every caller may inspect (tests assert on this).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TelemetryMode {
    /// No collector configured: fmt-only logging, noop meters.
    None,
    /// OTLP/HTTP protobuf export enabled for traces + metrics + logs.
    Otlp,
}

/// Environment variable selecting opt-in telemetry.
pub const ENDPOINT_VAR: &str = "OTEL_EXPORTER_OTLP_ENDPOINT";

/// The boot-time transport-TLS flag and the HTTP switch that gates its
/// plaintext refusal for the internal HTTP seams.
const REQUIRE_TRANSPORT_TLS_ENV: &str = "MARULA_REQUIRE_TRANSPORT_TLS";
const HTTP_TLS_SWITCH_ENV: &str = "MARULA_HTTP_TLS";

/// Refuses a plaintext OTLP endpoint when the transport posture requires TLS
/// for the internal HTTP seams.
///
/// The HTTP switch is read as well as the shared flag so an install that
/// predates the HTTP seam (flag set, switch absent, plaintext default still
/// live) keeps booting until its own upgrade turns the switch on. A typo in
/// either variable is a refusal, never an implicit off.
pub fn check_endpoint_posture(
    endpoint: &str,
    require_flag: Option<&str>,
    http_switch: Option<&str>,
) -> Result<(), String> {
    if !flag_is_on(require_flag, REQUIRE_TRANSPORT_TLS_ENV)? {
        return Ok(());
    }
    if !flag_is_on(http_switch, HTTP_TLS_SWITCH_ENV)? {
        return Ok(());
    }
    let parsed = url::Url::parse(endpoint.trim()).map_err(|_| {
        format!(
            "{REQUIRE_TRANSPORT_TLS_ENV} is set but {ENDPOINT_VAR} is not a URL this service can \
             check; fix it or unset {REQUIRE_TRANSPORT_TLS_ENV}"
        )
    })?;
    if parsed.scheme().eq_ignore_ascii_case("https") {
        return Ok(());
    }
    let host = parsed.host_str().unwrap_or("<unknown>");
    let port = parsed
        .port()
        .map(|port| format!(":{port}"))
        .unwrap_or_default();
    Err(format!(
        "{REQUIRE_TRANSPORT_TLS_ENV} is set, but {ENDPOINT_VAR} ({host}{port}) uses {}://, which \
         sends telemetry in plaintext. Use https:// with MARULA_HTTP_TLS_CA=/etc/marula/tls/ca.crt, \
         or unset {REQUIRE_TRANSPORT_TLS_ENV}",
        parsed.scheme()
    ))
}

fn flag_is_on(value: Option<&str>, name: &str) -> Result<bool, String> {
    match value.map(str::trim).map(str::to_ascii_lowercase).as_deref() {
        None | Some("") | Some("0") | Some("false") | Some("no") | Some("off") => Ok(false),
        Some("1") | Some("true") | Some("yes") | Some("on") => Ok(true),
        Some(_) => Err(format!(
            "{name} is not a recognised boolean (use 1, true, yes, on, 0, false, no, off, or \
             unset it); a value the gate cannot read must not be treated as off"
        )),
    }
}

/// The per-signal blocking clients for an HTTPS OTLP endpoint. Each client
/// carries its own signal timeout; all share the same TLS configuration.
struct OtlpClients {
    traces: reqwest::blocking::Client,
    metrics: reqwest::blocking::Client,
    logs: reqwest::blocking::Client,
}

fn signal_timeout_from(signal_value: Option<&str>, global_value: Option<&str>) -> Duration {
    let parse = |value: Option<&str>| {
        value
            .map(str::trim)
            .and_then(|value| value.parse::<u64>().ok())
            .map(Duration::from_millis)
    };
    parse(signal_value)
        .or_else(|| parse(global_value))
        .unwrap_or(Duration::from_secs(10))
}

fn signal_timeout(signal: &str) -> Duration {
    let key = format!("OTEL_EXPORTER_OTLP_{signal}_TIMEOUT");
    let signal_value = std::env::var(&key).ok();
    let global_value = std::env::var("OTEL_EXPORTER_OTLP_TIMEOUT").ok();
    signal_timeout_from(signal_value.as_deref(), global_value.as_deref())
}

/// Builds the blocking clients for an HTTPS OTLP endpoint, or `None` for a
/// plaintext one (which needs no CA and keeps the exporter's default client).
///
/// The CA comes from `MARULA_HTTP_TLS_CA` when the deployment configures one,
/// or the shipped in-container path when `MARULA_HTTP_TLS=on` and no path is
/// named. With the switch off and no explicit CA it uses the public roots
/// alone, so a public collector does not need an internal CA file. A selected
/// CA is read and parsed on a plain thread, off the async runtime, and added
/// beside the public roots.
fn build_otlp_clients(base_url: &str) -> Result<Option<OtlpClients>, String> {
    build_otlp_clients_with(
        base_url,
        core_tls::trust::configured_http_tls_ca_path(),
        signal_timeout("TRACES"),
        signal_timeout("METRICS"),
        signal_timeout("LOGS"),
    )
}

fn build_otlp_clients_with(
    base_url: &str,
    ca_path: Option<String>,
    traces_timeout: Duration,
    metrics_timeout: Duration,
    logs_timeout: Duration,
) -> Result<Option<OtlpClients>, String> {
    if !base_url.trim().to_ascii_lowercase().starts_with("https://") {
        return Ok(None);
    }
    // The blocking client owns its own runtime. Build it on a plain thread,
    // as the exporter's own blocking-client path does, so a process already
    // inside a Tokio runtime on the main thread does not trip over that and
    // the CA file read stays off the async runtime.
    let builder = std::thread::Builder::new()
        .name("otlp-tls-client".to_string())
        .spawn(move || -> Result<OtlpClients, String> {
            let tls = match ca_path.as_deref() {
                Some(path) => {
                    let pem = std::fs::read(path).map_err(|error| {
                        format!("reading the OTLP TLS CA certificate at {path}: {error}")
                    })?;
                    core_tls::trust::client_config_with_ca(&pem).map_err(|error| {
                        format!("building the OTLP TLS configuration from {path}: {error}")
                    })?
                }
                None => core_tls::trust::client_config_public().map_err(|error| {
                    format!("building the OTLP TLS configuration from the public roots: {error}")
                })?,
            };
            let make = |timeout: Duration| {
                reqwest::blocking::Client::builder()
                    .connect_timeout(Duration::from_secs(10))
                    .timeout(timeout)
                    .tls_backend_preconfigured(tls.clone())
                    .build()
                    .map_err(|error| format!("building the OTLP HTTPS client: {error}"))
            };
            Ok(OtlpClients {
                traces: make(traces_timeout)?,
                metrics: make(metrics_timeout)?,
                logs: make(logs_timeout)?,
            })
        })
        .map_err(|error| format!("spawning the OTLP HTTPS client builder: {error}"))?;
    let clients = builder
        .join()
        .map_err(|_| "the OTLP HTTPS client builder panicked".to_string())??;
    Ok(Some(clients))
}

#[cfg(test)]
fn build_otlp_client_with_ca(
    base_url: &str,
    ca_path: &str,
) -> Result<Option<reqwest::blocking::Client>, String> {
    build_otlp_clients_with(
        base_url,
        Some(ca_path.to_string()),
        Duration::from_secs(10),
        Duration::from_secs(10),
        Duration::from_secs(10),
    )
    .map(|clients| clients.map(|clients| clients.traces))
}

#[cfg(test)]
fn pem_der(pem_text: &str) -> Vec<u8> {
    pem::parse(pem_text).expect("a PEM block").into_contents()
}

#[cfg(test)]
fn serve_once(cert_pem: &str, key_pem: &str) -> (u16, std::thread::JoinHandle<()>) {
    use std::io::{Read as _, Write as _};
    use std::sync::Arc;

    let certs = vec![rustls::pki_types::CertificateDer::from(pem_der(cert_pem))];
    let key = rustls::pki_types::PrivateKeyDer::Pkcs8(rustls::pki_types::PrivatePkcs8KeyDer::from(
        pem_der(key_pem),
    ));
    let provider = Arc::new(rustls::crypto::aws_lc_rs::default_provider());
    let config = rustls::ServerConfig::builder_with_provider(provider)
        .with_protocol_versions(&[&rustls::version::TLS13])
        .expect("TLS 1.3")
        .with_no_client_auth()
        .with_single_cert(certs, key)
        .expect("server cert");
    let listener = std::net::TcpListener::bind("127.0.0.1:0").expect("bind");
    let port = listener.local_addr().expect("addr").port();
    let handle = std::thread::spawn(move || {
        if let Ok((stream, _)) = listener.accept() {
            let connection = rustls::ServerConnection::new(Arc::new(config));
            let Ok(connection) = connection else {
                return;
            };
            let mut tls = rustls::StreamOwned::new(connection, stream);
            let mut buffer = [0_u8; 2048];
            let _ = tls.read(&mut buffer);
            let _ =
                tls.write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 0\r\nConnection: close\r\n\r\n");
            let _ = tls.flush();
        }
    });
    (port, handle)
}

/// Holds providers alive for the process lifetime; dropping flushes.
#[derive(Debug)]
pub struct TelemetryGuard {
    /// Which mode bootstrap selected.
    pub mode: TelemetryMode,
    tracer_provider: Option<SdkTracerProvider>,
    meter_provider: Option<SdkMeterProvider>,
    logger_provider: Option<SdkLoggerProvider>,
}

impl TelemetryGuard {
    /// Best-effort flush for short-lived processes/tests; shutdown also
    /// happens (idempotently) on drop.
    pub fn flush(&self) {
        if let Some(tp) = &self.tracer_provider {
            let _ = tp.force_flush();
        }
        if let Some(mp) = &self.meter_provider {
            let _ = mp.force_flush();
        }
        if let Some(lp) = &self.logger_provider {
            let _ = lp.force_flush();
        }
    }
}

/// Installs process telemetry. Call once, early in `main`, keep the guard.
///
/// # Panics
/// Only if called twice in one process (global subscriber already set) —
/// a programming error, not a runtime condition.
#[must_use = "dropping the guard immediately shuts telemetry down"]
pub fn init(service_name: &'static str) -> TelemetryGuard {
    let endpoint = std::env::var(ENDPOINT_VAR)
        .ok()
        .map(|e| e.trim().to_string())
        .filter(|e| !e.is_empty());
    let filter_layer = filter::from_env();

    match endpoint {
        None => none_mode(filter_layer, None),
        Some(base_url) => {
            // A refused posture, an unusable TLS CA or an exporter that fails
            // to build installs the plain fmt subscriber (none mode, no
            // exporter) and names the problem on stderr. It never falls back
            // to exporting over plaintext.
            let prepared = (|| -> Result<_, String> {
                check_endpoint_posture(
                    &base_url,
                    std::env::var(REQUIRE_TRANSPORT_TLS_ENV).ok().as_deref(),
                    std::env::var(HTTP_TLS_SWITCH_ENV).ok().as_deref(),
                )?;
                let otlp_client = build_otlp_clients(&base_url)?;
                // NOTE: when an endpoint is set PROGRAMMATICALLY the OTLP/HTTP
                // exporter posts to it verbatim — the /v1/<signal> path is only
                // appended on the env-var fallback paths. We therefore build
                // the full per-signal URLs here.
                let traces_url = signal_endpoint(&base_url, "traces");
                let metrics_url = signal_endpoint(&base_url, "metrics");
                let logs_url = signal_endpoint(&base_url, "logs");

                // Traces: batch-exported OTLP/HTTP protobuf.
                let span_builder = SpanExporter::builder()
                    .with_http()
                    .with_endpoint(&traces_url)
                    .with_protocol(Protocol::HttpBinary);
                let span_exporter = match &otlp_client {
                    Some(clients) => span_builder.with_http_client(clients.traces.clone()),
                    None => span_builder,
                }
                .build()
                .map_err(|error| format!("building the OTLP span exporter: {error}"))?;

                // Metrics: periodic OTLP/HTTP protobuf reader (30 s cadence).
                let metric_builder = MetricExporter::builder()
                    .with_http()
                    .with_endpoint(&metrics_url)
                    .with_protocol(Protocol::HttpBinary);
                let metric_exporter = match &otlp_client {
                    Some(clients) => metric_builder.with_http_client(clients.metrics.clone()),
                    None => metric_builder,
                }
                .build()
                .map_err(|error| format!("building the OTLP metric exporter: {error}"))?;

                // Logs: tracing events bridged to OTLP (Loki via collector).
                let log_builder = LogExporter::builder()
                    .with_http()
                    .with_endpoint(&logs_url)
                    .with_protocol(Protocol::HttpBinary);
                let log_exporter = match &otlp_client {
                    Some(clients) => log_builder.with_http_client(clients.logs.clone()),
                    None => log_builder,
                }
                .build()
                .map_err(|error| format!("building the OTLP log exporter: {error}"))?;
                Ok((
                    otlp_client.is_some(),
                    span_exporter,
                    metric_exporter,
                    log_exporter,
                ))
            })();
            let (tls_client, span_exporter, metric_exporter, log_exporter) = match prepared {
                Ok(prepared) => prepared,
                Err(error) => return none_mode(filter_layer, Some(&error)),
            };
            let tracer_provider = SdkTracerProvider::builder()
                .with_span_processor(BatchSpanProcessor::builder(span_exporter).build())
                .with_resource(build_resource(service_name))
                .build();
            opentelemetry::global::set_tracer_provider(tracer_provider.clone());

            let meter_provider = SdkMeterProvider::builder()
                .with_reader(
                    PeriodicReader::builder(metric_exporter)
                        .with_interval(Duration::from_secs(30))
                        .build(),
                )
                .with_resource(build_resource(service_name))
                .build();
            opentelemetry::global::set_meter_provider(meter_provider.clone());

            let logger_provider = SdkLoggerProvider::builder()
                .with_batch_exporter(log_exporter)
                .with_resource(build_resource(service_name))
                .build();
            // NOTE(0.32): there is no `global::set_logger_provider` yet;
            // the tracing bridge below holds the provider handle directly
            // and the TelemetryGuard keeps it alive for the process.

            use tracing_subscriber::layer::{Layer as _, SubscriberExt as _};
            use tracing_subscriber::util::SubscriberInitExt as _;
            let otel_layer =
                tracing_opentelemetry::layer().with_tracer(tracer_provider.tracer(service_name));
            let otel_logs = opentelemetry_appender_tracing::layer::OpenTelemetryTracingBridge::new(
                &logger_provider,
            );

            tracing_subscriber::registry()
                .with(tracing_subscriber::fmt::layer().with_filter(filter::from_env()))
                .with(otel_layer.with_filter(filter_layer))
                .with(otel_logs.with_filter(filter::from_env()))
                .init();

            tracing::info!(
                endpoint = %base_url,
                tls = tls_client,
                "OpenTelemetry enabled: exporting traces+metrics+logs via OTLP/HTTP"
            );
            TelemetryGuard {
                mode: TelemetryMode::Otlp,
                tracer_provider: Some(tracer_provider),
                meter_provider: Some(meter_provider),
                logger_provider: Some(logger_provider),
            }
        }
    }
}

fn none_mode(filter: tracing_subscriber::EnvFilter, reason: Option<&str>) -> TelemetryGuard {
    if let Some(reason) = reason {
        eprintln!("OpenTelemetry disabled: {reason}");
    }
    tracing_subscriber::fmt().with_env_filter(filter).init();
    TelemetryGuard {
        mode: TelemetryMode::None,
        tracer_provider: None,
        meter_provider: None,
        logger_provider: None,
    }
}

fn build_resource(service_name: &'static str) -> Resource {
    Resource::builder()
        .with_service_name(service_name)
        .with_attribute(opentelemetry::KeyValue::new("service.namespace", "marula"))
        .build()
}

/// Joins a base collector URL with the OTLP/HTTP signal path.
#[must_use]
pub fn signal_endpoint(base_url: &str, signal: &str) -> String {
    format!("{}/v1/{signal}", base_url.trim_end_matches('/'))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Exporter-disabled fast path: no endpoint ⇒ none mode, no providers,
    /// and bootstrap stays effectively instant. (Serial + env cleanup
    /// because env vars are process-global; together with the live smoke
    /// below these are the ONLY tests in the crate allowed to install the
    /// global subscriber.)
    #[test]
    #[serial_test::serial]
    fn exporter_disabled_fast_path_is_none_mode() {
        unsafe { std::env::remove_var(ENDPOINT_VAR) };
        let started = std::time::Instant::now();
        let guard = init("core-otel-test");
        let elapsed = started.elapsed();
        assert_eq!(guard.mode, TelemetryMode::None);
        assert!(guard.tracer_provider.is_none());
        assert!(guard.meter_provider.is_none());
        assert!(guard.logger_provider.is_none());
        assert!(
            elapsed < Duration::from_secs(1),
            "none-mode bootstrap must be fast, took {elapsed:?}"
        );
        // The fmt subscriber is installed; logging still works.
        tracing::debug!("none-mode subscriber active");
    }

    /// LIVE smoke against a real collector (skipped by default):
    ///   OTEL_EXPORTER_OTLP_ENDPOINT=http://localhost:18206 \
    ///     cargo test -p core-otel -- --ignored --nocapture
    ///
    /// Asserts opt-in bootstrap succeeds end-to-end and flush returns Ok;
    /// received batches must be checked in the collector's logs (see
    /// the private build tracker 2.18 stage notes). Serial vs the none-mode test above so
    /// they never race for the global subscriber.
    #[test]
    #[serial_test::serial]
    #[ignore]
    fn live_otlp_export_smoke() {
        match std::env::var(ENDPOINT_VAR) {
            Ok(ep) if !ep.trim().is_empty() => {}
            _ => panic!("live smoke needs {ENDPOINT_VAR} pointing at a collector"),
        }
        let guard = init("core-otel-smoke");
        assert_eq!(guard.mode, TelemetryMode::Otlp);
        let span = tracing::info_span!("smoke.span");
        {
            let _entered = span.enter();
            tracing::info!(
                org_id = "00000000-0000-0000-0000-000000000001",
                "smoke event"
            );
        }
        // A span ENDS only when its last handle drops; do it explicitly so
        // the processor has a finished span before we wait on the batch.
        drop(span);
        // Stay alive past the trace batch timeout so the processor's own
        // timer performs an export too (not just the final flush).
        std::thread::sleep(Duration::from_secs(6));
        guard.flush();
    }

    /// Signal URLs are built from the BASE (no path) and tolerate a
    /// trailing slash.
    #[test]
    fn the_posture_check_refuses_a_plaintext_endpoint_only_when_the_http_switch_is_on() {
        let endpoint = "http://otel-collector:4318";
        let error = check_endpoint_posture(endpoint, Some("1"), Some("on"))
            .expect_err("plaintext OTLP must be refused");
        assert!(error.contains(ENDPOINT_VAR), "{error}");
        assert!(error.contains("otel-collector:4318"), "{error}");
        assert!(error.contains("plaintext"), "{error}");

        check_endpoint_posture(endpoint, Some("1"), None)
            .expect("legacy install keeps the additive phase bootable");
        check_endpoint_posture(endpoint, Some("1"), Some("off")).expect("switch off");
        check_endpoint_posture(endpoint, Some("0"), Some("on")).expect("flag off");
        check_endpoint_posture("https://otel-collector:8443", Some("1"), Some("on"))
            .expect("https endpoint admitted");

        let error = check_endpoint_posture("ftp://otel-collector:4318", Some("1"), Some("on"))
            .expect_err("non-https scheme refused");
        assert!(error.contains("plaintext"), "{error}");
        let error = check_endpoint_posture(endpoint, Some("ture"), Some("on"))
            .expect_err("flag typo refused");
        assert!(error.contains(REQUIRE_TRANSPORT_TLS_ENV), "{error}");
        let error = check_endpoint_posture(endpoint, Some("1"), Some("yes please"))
            .expect_err("switch typo refused");
        assert!(error.contains(HTTP_TLS_SWITCH_ENV), "{error}");
        let error = check_endpoint_posture(
            "http://user:sup3rsecret@otel-collector:4318",
            Some("1"),
            Some("on"),
        )
        .expect_err("plaintext with credential");
        assert!(!error.contains("sup3rsecret"), "{error}");
    }

    #[test]
    fn an_https_client_verifies_the_internal_ca_and_hostname() {
        let dir = tempfile::tempdir().expect("tempdir");
        let generation = core_tls::cert::init(dir.path(), false).expect("init");
        let ca_path = generation.ca_cert.display().to_string();
        let cert_pem = std::fs::read_to_string(&generation.leaves[0].cert).expect("cert");
        let key_pem = std::fs::read_to_string(&generation.leaves[0].key).expect("key");
        // postgres leaf carries `localhost`.
        let (port, handle) = serve_once(&cert_pem, &key_pem);
        let client = build_otlp_client_with_ca(&format!("https://localhost:{port}"), &ca_path)
            .expect("client")
            .expect("HTTPS client");
        let response = client
            .get(format!("https://localhost:{port}/"))
            .send()
            .expect("verified handshake");
        assert!(response.status().is_success());
        handle.join().expect("server thread");

        // Same leaf and CA, wrong name: 127.0.0.1 is not a SAN of the leaf.
        let (port, handle) = serve_once(&cert_pem, &key_pem);
        let client = build_otlp_client_with_ca(&format!("https://127.0.0.1:{port}"), &ca_path)
            .expect("client")
            .expect("HTTPS client");
        let error = client
            .get(format!("https://127.0.0.1:{port}/"))
            .send()
            .expect_err("hostname mismatch must fail");
        assert!(
            !error.is_connect() || format!("{error:?}").contains("Certificate"),
            "the refusal must be certificate verification: {error:?}"
        );
        handle.join().expect("server thread");

        // Missing CA and plaintext endpoint.
        let missing = dir.path().join("missing.crt").display().to_string();
        let error = build_otlp_client_with_ca("https://localhost:1", &missing)
            .expect_err("missing CA refuses");
        assert!(error.contains("missing.crt"), "{error}");
        assert!(
            build_otlp_client_with_ca("http://otel-collector:4318", &missing)
                .expect("plaintext needs no CA")
                .is_none()
        );

        // No configured internal CA: the public roots alone still build an
        // HTTPS client, so a public collector does not require the file.
        assert!(build_otlp_clients_with(
            "https://collector.example:4318",
            None,
            Duration::from_secs(10),
            Duration::from_secs(10),
            Duration::from_secs(10),
        )
        .expect("public roots build an HTTPS client")
        .is_some());
    }

    #[test]
    fn signal_timeouts_prefer_the_signal_then_global_then_default() {
        assert_eq!(
            signal_timeout_from(Some("30000"), Some("5000")),
            Duration::from_secs(30)
        );
        assert_eq!(
            signal_timeout_from(None, Some("5000")),
            Duration::from_millis(5000)
        );
        assert_eq!(signal_timeout_from(None, None), Duration::from_secs(10));
    }

    #[test]
    fn signal_endpoints_are_built_from_base() {
        assert_eq!(
            signal_endpoint("http://collector:4318", "traces"),
            "http://collector:4318/v1/traces"
        );
        assert_eq!(
            signal_endpoint("http://collector:4318/", "metrics"),
            "http://collector:4318/v1/metrics"
        );
        assert_eq!(
            // init() passes an already-trimmed endpoint; trailing slash only.
            signal_endpoint("http://c:4318/", "logs"),
            "http://c:4318/v1/logs"
        );
    }
}
