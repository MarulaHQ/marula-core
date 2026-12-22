//! Self-host services visibility (Wave 36 lane 3).
//!
//! Purpose: one owner/admin read surface answering the self-hoster's real
//! question — "does the operator ever see the ops stack?" It returns the
//! stack health sweep (database, Valkey, worker, and the API
//! itself), the ClamAV scan state with the recently quarantined messages
//! (RLS-scoped), which GlitchTip DSNs are configured per service (a boolean
//! per service — never the DSN), the external-UI links the operator set,
//! and the Garage CLI-first facts (volumes + bootstrap commands + the
//! admin-API docs link).
//!
//! Non-purpose: no writes, no secret values, no new status machinery — the
//! sweep calls each loop's existing `/healthz` seam and the same database
//! and Valkey the services already use. The raw clamd TCP PING stays a
//! documented probe (`docs/site/how-to/admin-self-host-services.md`), not a
//! built UI.

use crate::auth::middleware::authed;
use crate::error::{ApiError, ApiResult};
use crate::state::AppState;
use axum::{extract::State, http::Extensions, Json};
use chrono::{DateTime, Utc};
use serde::Serialize;
use utoipa::ToSchema;
use uuid::Uuid;

/// Every probe in the sweep is bounded; a hung dependency must never hold
/// the settings page open.
const PROBE_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(2);
/// Detections list cap for the pane.
const DETECTION_LIMIT: i64 = 20;

/// GET /api/v1/settings/self-host — the self-hoster visibility payload.
#[utoipa::path(operation_id = "settings_self_host_get", get,
    path = "/api/v1/settings/self-host", tag = "settings", security(("bearer" = [])),
    responses(
        (status = 200, body = SelfHostView),
        (status = 403, description = "requires an org owner or admin")))]
pub async fn get(
    State(state): State<AppState>,
    extensions: Extensions,
) -> ApiResult<Json<SelfHostView>> {
    let authed = authed::<crate::auth::AuthedUser>(&extensions)?;
    if !authed.principal.is_owner_or_admin() {
        return Err(ApiError::Forbidden(
            "self-host visibility is limited to org owners and admins".into(),
        ));
    }
    let org_id = authed.principal.user.org_id;

    // --- detections + scan freshness: RLS-scoped reads ---
    let mut tx = state.pool.begin().await.map_err(ApiError::from)?;
    core_db::set_org_and_user(&mut tx, org_id, authed.principal.user.id)
        .await
        .map_err(ApiError::from)?;
    let freshness = core_db::emails::scan_freshness(&mut *tx, org_id).await?;
    let messages =
        core_db::emails::list_recent_detections(&mut *tx, org_id, DETECTION_LIMIT).await?;
    let mut detections = Vec::with_capacity(messages.len());
    for message in messages {
        let attachments = core_db::attachments::list_for_email(&mut *tx, org_id, message.id)
            .await?
            .into_iter()
            .map(|a| DetectionFile {
                filename: a.filename,
                content_type: a.content_type,
                size_bytes: a.size_bytes,
                sha256: a.sha256,
            })
            .collect();
        detections.push(DetectionView {
            message_id: message.id,
            subject: message.subject,
            from_address: message.from_address,
            verdict: message.scan_status.as_str().to_string(),
            ingest_source: message.transport,
            occurred_at: message.created_at,
            attachments,
        });
    }
    tx.commit().await.map_err(ApiError::from)?;

    // --- stack sweep (bounded) ---
    let worker_url = env_text("WORKER_INTERNAL_URL");
    let builder = reqwest::Client::builder().timeout(PROBE_TIMEOUT);
    let builder = match worker_url.as_deref() {
        Some(url) => crate::internal_http::add_internal_ca(builder, url),
        None => builder,
    };
    let client = builder.build().unwrap_or_default();
    let worker = probe_optional_http(&client, worker_url.as_deref()).await;
    let database = probe_database(&state).await;
    let valkey = probe_valkey(&state.config.redis_url).await;

    let services = vec![
        ServiceView {
            id: "core_api".into(),
            label: "core-api".into(),
            state: "up".into(),
            detail: Some("served this request".into()),
            loops: None,
        },
        ServiceView {
            id: "database".into(),
            label: "PostgreSQL".into(),
            state: database.0.into(),
            detail: database.1,
            loops: None,
        },
        ServiceView {
            id: "valkey".into(),
            label: "Valkey (Redis)".into(),
            state: valkey.state.into(),
            detail: valkey.detail,
            loops: None,
        },
        ServiceView {
            id: "worker".into(),
            label: "worker".into(),
            state: worker.state.into(),
            detail: worker.detail.clone(),
            loops: worker.body.clone(),
        },
    ];

    // --- GlitchTip DSN presence (never the DSN itself) ---
    let glitchtip_dsns = vec![
        DsnRow {
            service: "core-api".into(),
            state: if env_configured("GLITCHTIP_DSN_CORE_API") {
                "configured".into()
            } else {
                "unset".into()
            },
            detail: Some("read from this process's environment".into()),
        },
        DsnRow {
            service: "worker".into(),
            state: dsn_state(&worker.body),
            detail: Some(dsn_detail(&worker)),
        },
    ];

    let (s3_endpoint, s3_bucket) = match &state.config.object_store {
        core_store::StoreChoice::S3(cfg) => (
            cfg.endpoint.clone().filter(|e| !e.trim().is_empty()),
            Some(cfg.bucket.clone()),
        ),
        core_store::StoreChoice::Local(_) => (None, None),
    };

    Ok(Json(SelfHostView {
        scan: ScanView {
            provider: state.mail.scanner.name().to_string(),
            clamd_addr: state.config.email_scan_clamd_addr.clone(),
            last_scan_at: freshness.last_scan_at,
            last_detection_at: freshness.last_detection_at,
            detection_count: freshness.detection_count,
        },
        detections,
        services,
        glitchtip_dsns,
        links: SelfHostLinksView {
            glitchtip: env_text("MARULA_GLITCHTIP_URL"),
            grafana: env_text("MARULA_GRAFANA_URL"),
            tempo: env_text("MARULA_TEMPO_URL"),
            loki: env_text("MARULA_LOKI_URL"),
            otel_metrics: env_text("MARULA_OTEL_METRICS_URL"),
            uptime_kuma: env_text("MARULA_UPTIME_KUMA_URL"),
        },
        garage: GarageView {
            volumes: vec!["garagedata".into(), "garagemeta".into()],
            container_paths: vec!["/var/lib/garage/data".into(), "/var/lib/garage/meta".into()],
            bootstrap_commands: GARAGE_BOOTSTRAP_COMMANDS
                .iter()
                .map(|c| (*c).to_string())
                .collect(),
            admin_api_docs_url:
                "https://garagehq.deuxfleurs.fr/documentation/reference-manual/admin-api/".into(),
            s3_endpoint,
            s3_bucket,
        },
    }))
}

/// The shipped compose file's Garage bootstrap sequence, verbatim — the
/// pane and `docs/site/how-to/admin-self-host-services.md` cite the same
/// list so docs and UI cannot drift.
const GARAGE_BOOTSTRAP_COMMANDS: &[&str] = &[
    "docker compose --profile stage2 up -d garage",
    "docker compose --profile stage2 exec garage /garage status",
    "docker compose --profile stage2 exec garage /garage layout assign -z dc1 -c 1G <NODE_ID>",
    "docker compose --profile stage2 exec garage /garage layout apply --version 1",
    "docker compose --profile stage2 exec garage /garage bucket create marula",
    "docker compose --profile stage2 exec garage /garage key create marula",
    "docker compose --profile stage2 exec garage /garage bucket allow --read --write marula --key marula",
];

/// One probe outcome. `state` is the wire vocabulary the pane switches on:
/// `up` | `down` | `not_configured` | `unknown`.
struct ProbeResult {
    state: &'static str,
    detail: Option<String>,
    body: Option<serde_json::Value>,
}

fn env_text(name: &str) -> Option<String> {
    std::env::var(name)
        .ok()
        .map(|v| v.trim().to_string())
        .filter(|v| !v.is_empty())
}

fn env_configured(name: &str) -> bool {
    env_text(name).is_some()
}

/// A service's DSN state from its `/healthz` JSON: `configured` | `unset`,
/// or `unknown` when the service never reported it.
fn dsn_state(body: &Option<serde_json::Value>) -> String {
    match body
        .as_ref()
        .and_then(|v| v.get("glitchtip"))
        .and_then(|v| v.as_str())
    {
        Some("configured") => "configured".into(),
        Some("unset") => "unset".into(),
        _ => "unknown".into(),
    }
}

fn dsn_detail(probe: &ProbeResult) -> String {
    if probe.body.is_some() {
        "reported by the service's /healthz".into()
    } else {
        "unknown — the service's /healthz did not answer".into()
    }
}

/// Database reachability as observed by a fresh pool acquire.
async fn probe_database(state: &AppState) -> (&'static str, Option<String>) {
    match sqlx::query_scalar::<_, i32>("SELECT 1")
        .fetch_one(&state.pool)
        .await
    {
        Ok(_) => ("up", Some("SELECT 1 answered".into())),
        Err(e) => ("down", Some(e.to_string())),
    }
}

/// Valkey reachability over the same client and TLS settings the data path
/// uses: a bounded PING that must answer `PONG`. A raw TCP probe reports a
/// healthy TLS listener as down.
async fn probe_valkey(redis_url: &str) -> ProbeResult {
    let Some(addr) = redis_addr(redis_url) else {
        return ProbeResult {
            state: "unknown",
            detail: Some("REDIS_URL is not a parseable host[port] URL".into()),
            body: None,
        };
    };
    match tokio::time::timeout(PROBE_TIMEOUT, core_events::ping(redis_url)).await {
        Ok(Ok(reply)) if reply.starts_with("PONG") => ProbeResult {
            state: "up",
            detail: Some(format!("{addr} answered PING")),
            body: None,
        },
        Ok(Ok(reply)) => ProbeResult {
            state: "down",
            detail: Some(format!("{addr}: unexpected reply {reply:?}")),
            body: None,
        },
        Ok(Err(e)) => ProbeResult {
            state: "down",
            detail: Some(format!("{addr}: {e}")),
            body: None,
        },
        Err(_) => ProbeResult {
            state: "down",
            detail: Some(format!("{addr}: timed out")),
            body: None,
        },
    }
}

/// `redis://[user:pass@]host[:port][/db]` → `host:port` (default 6379).
fn redis_addr(redis_url: &str) -> Option<String> {
    let rest = redis_url.split_once("://").map(|(_, rest)| rest)?;
    let host_port = rest.split(['/', '?']).next()?;
    let host_port = host_port.rsplit('@').next()?;
    if host_port.is_empty() {
        return None;
    }
    Some(if host_port.contains(':') {
        host_port.to_string()
    } else {
        format!("{host_port}:6379")
    })
}

/// GET `{base}/healthz` with the bounded client; a missing base URL is the
/// honest `not_configured` state, not a failure.
async fn probe_optional_http(client: &reqwest::Client, base: Option<&str>) -> ProbeResult {
    let Some(base) = base else {
        return ProbeResult {
            state: "not_configured",
            detail: Some("health URL is not set for this process".into()),
            body: None,
        };
    };
    let target = format!("{}/healthz", base.trim_end_matches('/'));
    match client.get(&target).send().await {
        Ok(resp) => {
            let status = resp.status();
            let text = resp.text().await.unwrap_or_default();
            let body = serde_json::from_str::<serde_json::Value>(&text).ok();
            let reported_ok = body
                .as_ref()
                .and_then(|v| v.get("status"))
                .and_then(|v| v.as_str())
                .map(|s| s == "ok")
                .unwrap_or(true);
            if status.is_success() && reported_ok {
                ProbeResult {
                    state: "up",
                    detail: Some(format!("{target}: {status}")),
                    body,
                }
            } else {
                ProbeResult {
                    state: "down",
                    detail: Some(format!("{target}: {status}")),
                    body,
                }
            }
        }
        Err(e) => ProbeResult {
            state: "down",
            detail: Some(format!("{target}: {e}")),
            body: None,
        },
    }
}

// ---------------------------------------------------------------------------
// Wire types
// ---------------------------------------------------------------------------

#[derive(Debug, Serialize, ToSchema)]
pub struct SelfHostView {
    pub scan: ScanView,
    pub detections: Vec<DetectionView>,
    pub services: Vec<ServiceView>,
    pub glitchtip_dsns: Vec<DsnRow>,
    pub links: SelfHostLinksView,
    pub garage: GarageView,
}

#[derive(Debug, Serialize, ToSchema)]
pub struct ScanView {
    /// `clamd` (scanner wired) or `none` (scanning disabled).
    pub provider: String,
    /// Configured clamd TCP address — a host:port, never a credential.
    pub clamd_addr: Option<String>,
    #[schema(value_type = Option<String>, format = "date-time")]
    pub last_scan_at: Option<DateTime<Utc>>,
    #[schema(value_type = Option<String>, format = "date-time")]
    pub last_detection_at: Option<DateTime<Utc>>,
    pub detection_count: i64,
}

#[derive(Debug, Serialize, ToSchema)]
pub struct DetectionView {
    #[schema(value_type = uuid::Uuid)]
    pub message_id: Uuid,
    pub subject: Option<String>,
    pub from_address: String,
    /// Recorded scan verdict (`infected`); fail-closed quarantines ride the
    /// same status, so the pane words it as "quarantined", not "virus".
    pub verdict: String,
    /// Ledger transport label — the ingest source (`webhook/clamd`, …).
    pub ingest_source: String,
    #[schema(value_type = String, format = "date-time")]
    pub occurred_at: DateTime<Utc>,
    /// Files that rode the message; the v1 scanner returns one verdict per
    /// message (body plus attachment bytes), so these are what was scanned
    /// with it, not per-file verdicts.
    pub attachments: Vec<DetectionFile>,
}

#[derive(Debug, Serialize, ToSchema)]
pub struct DetectionFile {
    pub filename: String,
    pub content_type: String,
    pub size_bytes: i64,
    pub sha256: String,
}

#[derive(Debug, Serialize, ToSchema)]
pub struct ServiceView {
    pub id: String,
    pub label: String,
    /// `up` | `down` | `not_configured` | `unknown`.
    pub state: String,
    pub detail: Option<String>,
    /// The raw `/healthz` body when the service speaks JSON (the worker's
    /// per-loop liveness flags ride here); null otherwise.
    pub loops: Option<serde_json::Value>,
}

#[derive(Debug, Serialize, ToSchema)]
pub struct DsnRow {
    pub service: String,
    /// `configured` | `unset` | `unknown` — never the DSN itself.
    pub state: String,
    pub detail: Option<String>,
}

#[derive(Debug, Serialize, ToSchema)]
pub struct SelfHostLinksView {
    pub glitchtip: Option<String>,
    pub grafana: Option<String>,
    pub tempo: Option<String>,
    pub loki: Option<String>,
    pub otel_metrics: Option<String>,
    /// Uptime Kuma's status-page UI (Wave 34 claims close-out: the section
    /// 2 observability row that had not shipped). Same link-out shape as
    /// Grafana — a standalone operator UI in the observability profile
    /// that Marula never reads from, so the pane can only offer the link
    /// and never report on it.
    pub uptime_kuma: Option<String>,
}

#[derive(Debug, Serialize, ToSchema)]
pub struct GarageView {
    /// Named volumes in the shipped compose file (the compose project
    /// prefix applies at runtime).
    pub volumes: Vec<String>,
    /// Mount points inside the Garage container.
    pub container_paths: Vec<String>,
    /// The documented bootstrap sequence, verbatim.
    pub bootstrap_commands: Vec<String>,
    pub admin_api_docs_url: String,
    /// S3 endpoint the API is configured against, when S3 mode is on.
    pub s3_endpoint: Option<String>,
    pub s3_bucket: Option<String>,
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::{Read as _, Write as _};
    use std::time::Duration;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};

    /// One RESP array command from `buf`: its arguments and byte count, or
    /// `None` when the buffer does not yet hold a complete command.
    fn parse_resp_command(buf: &[u8]) -> Option<(Vec<String>, usize)> {
        fn read_line(buf: &[u8], start: usize) -> Option<(usize, &[u8])> {
            let rest = buf.get(start..)?;
            let end = rest.windows(2).position(|w| w == b"\r\n")?;
            Some((start + end + 2, &rest[..end]))
        }
        let (mut cursor, header) = read_line(buf, 0)?;
        if header.first() != Some(&b'*') {
            return None;
        }
        let count: usize = std::str::from_utf8(&header[1..]).ok()?.parse().ok()?;
        let mut args = Vec::with_capacity(count);
        for _ in 0..count {
            let (next, header) = read_line(buf, cursor)?;
            cursor = next;
            if header.first() != Some(&b'$') {
                return None;
            }
            let len: usize = std::str::from_utf8(&header[1..]).ok()?.parse().ok()?;
            let end = cursor.checked_add(len + 2)?;
            let arg = buf.get(cursor..cursor + len)?;
            if buf.get(cursor + len..end)? != b"\r\n" {
                return None;
            }
            args.push(String::from_utf8_lossy(arg).into_owned());
            cursor = end;
        }
        Some((args, cursor))
    }

    /// Answers the redis client's setup commands with `+OK` and `PING` with
    /// `ping_reply`, so `core_events::ping` completes against a loopback
    /// socket without a Valkey server.
    async fn resp_server(ping_reply: &'static [u8]) -> (String, tokio::task::JoinHandle<()>) {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
            .await
            .expect("bind a loopback port");
        let addr = listener.local_addr().expect("listener address");
        let handle = tokio::spawn(async move {
            let (mut stream, _) = listener.accept().await.expect("accept");
            let mut buf = Vec::new();
            let mut chunk = [0u8; 1024];
            loop {
                while let Some((command, consumed)) = parse_resp_command(&buf) {
                    buf.drain(..consumed);
                    let reply = if command.first().map(String::as_str) == Some("PING") {
                        ping_reply
                    } else {
                        b"+OK\r\n"
                    };
                    if stream.write_all(reply).await.is_err() {
                        return;
                    }
                }
                match stream.read(&mut chunk).await {
                    Ok(0) | Err(_) => return,
                    Ok(n) => buf.extend_from_slice(&chunk[..n]),
                }
            }
        });
        (format!("redis://{addr}/0"), handle)
    }

    /// Answers PING over TLS with `+PONG` using a generated leaf, so the probe
    /// crosses the same `rediss://` client and CA verification an install uses.
    fn tls_resp_server(
        cert_path: &std::path::Path,
        key_path: &std::path::Path,
    ) -> (String, std::thread::JoinHandle<()>) {
        use rustls::pki_types::pem::PemObject as _;
        let cert_pem = std::fs::read(cert_path).expect("leaf cert");
        let key_pem = std::fs::read(key_path).expect("leaf key");
        let certs = rustls::pki_types::CertificateDer::pem_slice_iter(&cert_pem)
            .collect::<Result<Vec<_>, _>>()
            .expect("certificate PEM");
        let key =
            rustls::pki_types::PrivateKeyDer::from_pem_slice(&key_pem).expect("private key PEM");
        let provider = std::sync::Arc::new(rustls::crypto::aws_lc_rs::default_provider());
        let config = rustls::ServerConfig::builder_with_provider(provider)
            .with_safe_default_protocol_versions()
            .expect("provider supports the default versions")
            .with_no_client_auth()
            .with_single_cert(certs, key)
            .expect("server certificate");
        let listener = std::net::TcpListener::bind("127.0.0.1:0").expect("bind a loopback port");
        let addr = listener.local_addr().expect("listener address");
        let handle = std::thread::spawn(move || {
            let (stream, _) = listener.accept().expect("accept");
            let _ = stream.set_read_timeout(Some(Duration::from_secs(5)));
            let connection = rustls::ServerConnection::new(std::sync::Arc::new(config))
                .expect("server connection");
            let mut tls = rustls::StreamOwned::new(connection, stream);
            if tls.conn.complete_io(&mut tls.sock).is_err() {
                return;
            }
            let mut buf = Vec::new();
            let mut chunk = [0u8; 1024];
            loop {
                while let Some((command, consumed)) = parse_resp_command(&buf) {
                    buf.drain(..consumed);
                    let is_ping = command.first().map(String::as_str) == Some("PING");
                    let reply: &[u8] = if is_ping { b"+PONG\r\n" } else { b"+OK\r\n" };
                    if tls.write_all(reply).is_err() {
                        return;
                    }
                    let _ = tls.flush();
                    if is_ping {
                        return;
                    }
                }
                match tls.read(&mut chunk) {
                    Ok(0) | Err(_) => return,
                    Ok(n) => buf.extend_from_slice(&chunk[..n]),
                }
            }
        });
        (format!("rediss://localhost:{}/0", addr.port()), handle)
    }

    /// Restores an environment variable when the test ends, even on panic.
    struct EnvRestore {
        key: &'static str,
        previous: Option<String>,
    }
    impl EnvRestore {
        fn set(key: &'static str, value: &str) -> Self {
            let previous = std::env::var(key).ok();
            std::env::set_var(key, value);
            Self { key, previous }
        }
    }

    impl Drop for EnvRestore {
        fn drop(&mut self) {
            match &self.previous {
                Some(value) => std::env::set_var(self.key, value),
                None => std::env::remove_var(self.key),
            }
        }
    }

    #[tokio::test]
    #[serial_test::serial]
    async fn a_tls_only_valkey_with_the_internal_ca_is_up() {
        let (_dir, ca, url, server) = tokio::task::spawn_blocking(|| {
            let _ = core_tls::install();
            let dir = tempfile::tempdir().expect("tempdir");
            let generation =
                core_tls::cert::init(dir.path(), false).expect("certificate generation");
            let ca = generation.ca_cert.to_str().expect("ca path").to_owned();
            let cert = core_tls::cert::leaf_cert_path(dir.path(), "redis");
            let key = core_tls::cert::leaf_key_path(dir.path(), "redis");
            let (url, server) = tls_resp_server(&cert, &key);
            (dir, ca, url, server)
        })
        .await
        .expect("fixture thread");
        let _restore = EnvRestore::set(core_events::REDIS_TLS_CA_ENV, &ca);

        let probe = tokio::time::timeout(Duration::from_secs(5), probe_valkey(&url))
            .await
            .expect("the TLS probe completes inside its deadline");
        assert_eq!(probe.state, "up", "{:?}", probe.detail);
        let detail = probe.detail.unwrap_or_default();
        assert!(detail.contains("localhost"), "{detail}");
        assert!(detail.contains("answered PING"), "{detail}");
        tokio::task::spawn_blocking(move || server.join())
            .await
            .expect("join blocking thread")
            .expect("TLS server thread");
    }

    #[tokio::test]
    async fn a_plaintext_ping_answering_pong_is_up() {
        let (url, server) = resp_server(b"+PONG\r\n").await;
        let probe = probe_valkey(&url).await;
        assert_eq!(probe.state, "up", "{:?}", probe.detail);
        let detail = probe.detail.unwrap_or_default();
        assert!(detail.contains("127.0.0.1"), "{detail}");
        assert!(detail.contains("answered PING"), "{detail}");
        server.abort();
    }

    #[tokio::test]
    async fn an_unexpected_ping_reply_is_down() {
        let (url, server) = resp_server(b"+NOPE\r\n").await;
        let probe = probe_valkey(&url).await;
        assert_eq!(probe.state, "down", "{:?}", probe.detail);
        let detail = probe.detail.unwrap_or_default();
        assert!(detail.contains("unexpected reply"), "{detail}");
        server.abort();
    }

    #[tokio::test]
    async fn an_unparseable_url_is_unknown_without_hanging() {
        for url in ["not a redis url", "redis://", "redis://@/0"] {
            let probe = tokio::time::timeout(Duration::from_millis(250), probe_valkey(url))
                .await
                .unwrap_or_else(|_| panic!("probe_valkey({url:?}) hung"));
            assert_eq!(probe.state, "unknown", "{url:?}: {:?}", probe.detail);
            let detail = probe.detail.unwrap_or_default();
            assert!(detail.contains("not a parseable"), "{url:?}: {detail}");
        }
    }

    #[tokio::test]
    async fn a_refused_port_is_down() {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").expect("bind");
        let addr = listener.local_addr().expect("addr");
        drop(listener);
        let url = format!("redis://{addr}/0");
        let probe = tokio::time::timeout(Duration::from_secs(1), probe_valkey(&url))
            .await
            .expect("a refused connection finishes well inside the probe timeout");
        assert_eq!(probe.state, "down", "{:?}", probe.detail);
        let detail = probe.detail.unwrap_or_default();
        assert!(detail.starts_with(&format!("{addr}:")), "{detail}");
    }

    #[tokio::test]
    #[serial_test::serial]
    async fn a_rediss_url_with_a_missing_ca_is_down_and_does_not_panic() {
        let missing = format!("/nonexistent/marula-test-ca-{}.crt", std::process::id());
        let _restore = EnvRestore::set(core_events::REDIS_TLS_CA_ENV, &missing);
        let probe = tokio::time::timeout(
            Duration::from_millis(500),
            probe_valkey("rediss://127.0.0.1:6380/0"),
        )
        .await
        .expect("a missing CA fails before any connection is attempted");
        assert_eq!(probe.state, "down", "{:?}", probe.detail);
        let detail = probe.detail.unwrap_or_default();
        assert!(detail.contains(&missing), "{detail}");
        assert!(detail.contains("Redis CA certificate"), "{detail}");
    }
}
