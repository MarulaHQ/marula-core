//! Shared metric instruments — one naming scheme for every lane.
//!
//! Purpose: lazily-built, process-wide instruments on the global meter.
//! In opt-in mode they export via the periodic OTLP reader installed by
//! [`crate::telemetry::init`]; in none mode the global provider is a
//! no-op and every helper below costs a few atomics.
//!
//! Instrument catalog (what dashboards should chart — mirrored by the
//! starter Grafana dashboard in deploy/observability):
//!
//! | Instrument                     | Type        | Attributes          | Chart it as |
//! |--------------------------------|-------------|---------------------|-------------|
//! | `marula.http.requests`       | counter     | route, method, status | request rate by route/status (`rate()`); error ratio = status ≥ 400 share |
//! | `marula.http.request.duration` | histogram (ms) | route, method   | p50/p95/p99 latency per route template |
//! | `marula.http.response_bytes` | histogram (By) | route, method, status, direction | response size distribution per route; direction=representation\|wire |
//! | `marula.http.response_bytes.total` | counter (By) | route, method, status, direction | cumulative response bytes, the same series summed |
//! | `marula.live.sessions`       | up-down     | –                   | current connected SSE live-stream sessions (gauge) |
//! | `marula.outbox.lag_ms`       | gauge       | –                   | event-pipeline lag: age of oldest unpublished outbox row at last relay pass |
//! | `marula.relay.batch_size`    | histogram   | –                   | relay throughput distribution per tick |
//! | `marula.queue.depth`         | gauge       | state=pending\|running\|dead | backlog health; alert on dead > 0 sustained |
//! | `marula.queue.dead_age_seconds` | gauge (s) | –                | how long the oldest dead letter has been dead |
//! | `marula.queue.jobs`          | counter     | kind, outcome=done\|retried\|dead | job settle rates; dead-letter counter = outcome="dead" |
//! | `marula.queue.claim_to_apply` | histogram (ms) | kind            | claim→settle latency per job kind |
//! | `marula.consumer.pel_depth`  | gauge       | group               | unacked entries held by a stream consumer group |
//! | `marula.consumer.lag`        | gauge       | group               | entries the group has not been delivered yet |
//! | `marula.consumer.oldest_pending_age_seconds` | gauge (s) | group | how long the oldest unacked entry has sat |
//! | `marula.workflow.parked_runs` | gauge      | –                   | workflow runs waiting to be woken |
//! | `marula.workflow.parked_run_age_seconds` | gauge (s) | –       | how long the oldest parked run has waited |
//! | `marula.backup.age_seconds`  | gauge (s)   | –                   | age of the last successful backup |
//! | `marula.tls.certificate.expiry_timestamp_seconds` | gauge (s) | kind, service | Unix expiry timestamp of the internal CA (`kind="ca"`, `service="ca"`) and each service leaf |
//! | `marula.tls.certificate.remaining_seconds` | gauge (s) | kind, service | signed seconds until expiry; negative after the certificate expires |
//! | `marula.tls.certificate.valid` | gauge       | kind, service       | 1 while the certificate is inside its notBefore..notAfter window |
//! | `marula.tls.certificate.verified` | gauge    | kind, service       | 1 when a leaf verifies against the active internal CA (the CA itself is 1 when parseable) |
//! | `marula.tls.certificate.san_drift` | gauge    | service             | 1 when a leaf's SAN list differs from the shipped service inventory |
//! | `marula.tls.certificate.san_drift_names` | gauge | service        | count of missing plus extra SAN names on a leaf |
//! | `marula.tls.status.failures` | gauge        | –                   | certificates currently failing validity, verification or SAN drift |
//! | `marula.org.requests`        | counter     | org_id, status_class=1xx…5xx | per-org request rate and error ratio |
//! | `marula.org.ingest_requests` | counter     | org_id, source=webhook\|alert | per-org machine-ingest rate (the traffic a connector or pack generates) |
//! | `marula.sla.sweep.duration`  | histogram (ms) | –                | sweep cost over time |
//! | `marula.sla.verdicts`        | counter     | trigger=risk\|breach\|escalation | SLA breach counters (trigger="breach") |
//! | `marula.db.page1_p95`        | gauge (ms)  | –                   | page-1 ticket-list p95 against the 150 ms budget; the F4 trigger |
//! | `marula.db.page1_sort_index_scan` | gauge  | –                   | 1 when the page-1 sort rides an ordered index; 0 when it is materialized |
//! | `marula.reconcile.search_index_backlog` | gauge | –          | source rows with no search index row at the last backfill pass; zero means caught up |
//! | `marula.reconcile.dead_events_replayable` | gauge | group   | dead stream entries a replay pass will attempt |
//! | `marula.reconcile.dead_events_unrepairable` | gauge | group | dead stream entries replay cannot fix — needs a person |
//! | `marula.reconcile.workflow_wake_lost` | gauge   | –          | parked runs whose wake deadline passed with no live wake job |
//! | `marula.reconcile.report_retry_pending` | gauge | –        | report slots due another delivery attempt |
//! | `marula.reconcile.report_retry_exhausted` | gauge | –      | report slots out of delivery attempts |
//! | `marula.consumer.gap_entries` | gauge       | group               | entries after the group's position still in the stream |
//! | `marula.consumer.gap_lost`   | gauge       | group               | 1 when the group's position is under the stream floor |
//! | `marula.embedding.reindex.remaining` | gauge | org      | rows still lacking a vector in the target embedding space, per org |
//! | `marula.embedding.reindex.runs_pending` | gauge | –     | unfinished per-org re-index runs on the whole install |
//! | `marula.embedding.reindex.embedded` | counter | org    | rows embedded by the re-index job since this process started |
//!
//! The table above is the human view; [`crate::contract::METRICS`] is the
//! machine view and the one an external consumer depends on. A metric that is
//! not in the contract is either missing from this file or must be added to
//! both, and the contract test fails when the two disagree across a version.
//!
//! Cardinality rules: `route` is always the axum TEMPLATE (see
//! [`crate::redact::route_template`]); `kind`/`outcome`/`status`/`source` come
//! from small closed enums. Nothing user-derived ever becomes a label. `org_id`
//! is the one per-tenant label, and it is only ever paired with the five-value
//! `status_class` or the two-value `source` set, so per-org series stay
//! bounded by orgs × 5 and orgs × 2.

use opentelemetry::global;
use opentelemetry::metrics::{Counter, Gauge, Histogram, ObservableGauge, UpDownCounter};
use opentelemetry::KeyValue;
use std::sync::{OnceLock, RwLock};

struct Instruments {
    http_requests: Counter<u64>,
    http_duration: Histogram<f64>,
    http_response_bytes: Histogram<f64>,
    http_response_bytes_total: Counter<u64>,
    org_requests: Counter<u64>,
    org_ingest_requests: Counter<u64>,
    live_sessions: UpDownCounter<i64>,
    outbox_lag_ms: Gauge<u64>,
    relay_batch: Histogram<u64>,
    queue_depth: Gauge<u64>,
    dead_age_seconds: Gauge<u64>,
    jobs: Counter<u64>,
    claim_to_apply_ms: Histogram<f64>,
    consumer_pel_depth: Gauge<u64>,
    consumer_lag: Gauge<u64>,
    consumer_oldest_pending_age_seconds: Gauge<u64>,
    parked_runs: Gauge<u64>,
    parked_run_age_seconds: Gauge<u64>,
    backup_age_seconds: Gauge<u64>,
    sla_sweep: Histogram<f64>,
    sla_verdicts: Counter<u64>,
    page1_p95_ms: Gauge<f64>,
    page1_sort_index_scan: Gauge<u64>,
    reconcile_search_index_backlog: Gauge<u64>,
    reconcile_dead_events_replayable: Gauge<u64>,
    reconcile_dead_events_unrepairable: Gauge<u64>,
    reconcile_workflow_wake_lost: Gauge<u64>,
    reconcile_report_retry_pending: Gauge<u64>,
    reconcile_report_retry_exhausted: Gauge<u64>,
    consumer_gap_entries: Gauge<u64>,
    consumer_gap_lost: Gauge<u64>,
    embedding_reindex_remaining: Gauge<u64>,
    embedding_reindex_runs_pending: Gauge<u64>,
    embedding_reindex_embedded: Counter<u64>,
    embedding_count: Gauge<u64>,
    // Async gauges stay registered with the provider while their handles live
    // here; collection calls the callbacks below rather than recording values.
    #[allow(dead_code)]
    tls_expiry_timestamp_seconds: ObservableGauge<u64>,
    #[allow(dead_code)]
    tls_remaining_seconds: ObservableGauge<f64>,
    #[allow(dead_code)]
    tls_valid: ObservableGauge<u64>,
    #[allow(dead_code)]
    tls_verified: ObservableGauge<u64>,
    #[allow(dead_code)]
    tls_san_drift: ObservableGauge<u64>,
    #[allow(dead_code)]
    tls_san_drift_names: ObservableGauge<u64>,
    #[allow(dead_code)]
    tls_status_failures: ObservableGauge<u64>,
}

static INSTRUMENTS: OnceLock<Instruments> = OnceLock::new();

/// Latest certificate snapshot, read by the TLS collection callbacks. A
/// missing or unreadable snapshot is `None` and emits no TLS series; an
/// individual missing certificate omits its expiry observations instead of
/// retaining the previous cumulative value.
static TLS_SNAPSHOT: RwLock<Option<core_tls::metrics::CertificateSnapshot>> = RwLock::new(None);

fn instruments() -> &'static Instruments {
    INSTRUMENTS.get_or_init(|| {
        let meter = global::meter("marula");
        Instruments {
            http_requests: meter
                .u64_counter("marula.http.requests")
                .with_description("HTTP requests by route template, method, status")
                .build(),
            http_duration: meter
                .f64_histogram("marula.http.request.duration")
                .with_unit("ms")
                .with_description("End-to-end HTTP request duration")
                .build(),
            http_response_bytes: meter
                .f64_histogram("marula.http.response_bytes")
                .with_unit("By")
                .with_description("Response body bytes by route and direction")
                .build(),
            http_response_bytes_total: meter
                .u64_counter("marula.http.response_bytes.total")
                .with_unit("By")
                .with_description("Cumulative response body bytes by route and direction")
                .build(),
            org_requests: meter
                .u64_counter("marula.org.requests")
                .with_description("Authenticated requests attributed to an org, by status class")
                .build(),
            org_ingest_requests: meter
                .u64_counter("marula.org.ingest_requests")
                .with_description("Authenticated machine ingest attributed to an org, by source")
                .build(),
            live_sessions: meter
                .i64_up_down_counter("marula.live.sessions")
                .with_description("Currently open SSE live-stream sessions")
                .build(),
            outbox_lag_ms: meter
                .u64_gauge("marula.outbox.lag_ms")
                .with_unit("ms")
                .with_description("Age of oldest unpublished outbox row at last relay pass")
                .build(),
            relay_batch: meter
                .u64_histogram("marula.relay.batch_size")
                .with_description("Outbox rows published per relay pass")
                .build(),
            queue_depth: meter
                .u64_gauge("marula.queue.depth")
                .with_description("Jobs table depth by state (pending/running/dead)")
                .build(),
            dead_age_seconds: meter
                .u64_gauge("marula.queue.dead_age_seconds")
                .with_unit("s")
                .with_description("Age of the oldest dead-lettered job")
                .build(),
            jobs: meter
                .u64_counter("marula.queue.jobs")
                .with_description("Job settlements by kind and outcome")
                .build(),
            claim_to_apply_ms: meter
                .f64_histogram("marula.queue.claim_to_apply")
                .with_unit("ms")
                .with_description("Claim-to-settle latency per job")
                .build(),
            consumer_pel_depth: meter
                .u64_gauge("marula.consumer.pel_depth")
                .with_description("Entries delivered to a consumer group and not yet acked")
                .build(),
            consumer_lag: meter
                .u64_gauge("marula.consumer.lag")
                .with_description("Stream entries a consumer group has not been delivered yet")
                .build(),
            consumer_oldest_pending_age_seconds: meter
                .u64_gauge("marula.consumer.oldest_pending_age_seconds")
                .with_unit("s")
                .with_description("Age of the oldest unacknowledged entry in a consumer group")
                .build(),
            parked_runs: meter
                .u64_gauge("marula.workflow.parked_runs")
                .with_description("Workflow runs waiting to be woken")
                .build(),
            parked_run_age_seconds: meter
                .u64_gauge("marula.workflow.parked_run_age_seconds")
                .with_unit("s")
                .with_description("Idle age of the oldest parked workflow run")
                .build(),
            backup_age_seconds: meter
                .u64_gauge("marula.backup.age_seconds")
                .with_unit("s")
                .with_description("Age of the last successful backup")
                .build(),
            sla_sweep: meter
                .f64_histogram("marula.sla.sweep.duration")
                .with_unit("ms")
                .with_description("SLA evaluation sweep duration")
                .build(),
            sla_verdicts: meter
                .u64_counter("marula.sla.verdicts")
                .with_description("SLA ladder verdicts enqueued by trigger class")
                .build(),
            page1_p95_ms: meter
                .f64_gauge("marula.db.page1_p95")
                .with_unit("ms")
                .with_description("p95 of the page-1 ticket-list SQL against the 150 ms budget")
                .build(),
            page1_sort_index_scan: meter
                .u64_gauge("marula.db.page1_sort_index_scan")
                .with_description("1 when the page-1 ORDER BY rides an ordered index scan")
                .build(),
            reconcile_search_index_backlog: meter
                .u64_gauge("marula.reconcile.search_index_backlog")
                .with_unit("{row}")
                .with_description(
                    "Source entities with no search index row at the last backfill pass",
                )
                .build(),
            reconcile_dead_events_replayable: meter
                .u64_gauge("marula.reconcile.dead_events_replayable")
                .with_unit("{entry}")
                .with_description(
                    "Dead stream entries a replay pass will attempt, by consumer group",
                )
                .build(),
            reconcile_dead_events_unrepairable: meter
                .u64_gauge("marula.reconcile.dead_events_unrepairable")
                .with_unit("{entry}")
                .with_description("Dead stream entries replay cannot fix, by consumer group")
                .build(),
            reconcile_workflow_wake_lost: meter
                .u64_gauge("marula.reconcile.workflow_wake_lost")
                .with_unit("{run}")
                .with_description("Parked runs whose wake deadline passed with no live wake job")
                .build(),
            reconcile_report_retry_pending: meter
                .u64_gauge("marula.reconcile.report_retry_pending")
                .with_unit("{slot}")
                .with_description("Report slots with a failed delivery due another attempt")
                .build(),
            reconcile_report_retry_exhausted: meter
                .u64_gauge("marula.reconcile.report_retry_exhausted")
                .with_unit("{slot}")
                .with_description("Report slots whose delivery failed with no attempts left")
                .build(),
            consumer_gap_entries: meter
                .u64_gauge("marula.consumer.gap_entries")
                .with_unit("{entry}")
                .with_description("Entries after a consumer group's position still in the stream")
                .build(),
            embedding_reindex_remaining: meter
                .u64_gauge("marula.embedding.reindex.remaining")
                .with_unit("{row}")
                .with_description(
                    "Rows still lacking a vector in the instance's target embedding space, by org",
                )
                .build(),
            embedding_reindex_runs_pending: meter
                .u64_gauge("marula.embedding.reindex.runs_pending")
                .with_unit("{run}")
                .with_description("Per-org re-index runs that have not completed")
                .build(),
            embedding_reindex_embedded: meter
                .u64_counter("marula.embedding.reindex.embedded")
                .with_unit("{row}")
                .with_description("Rows the re-index job embedded, by org")
                .build(),
            embedding_count: meter
                .u64_gauge("marula.embedding.count")
                .with_unit("{embedding}")
                .with_description(
                    "Embeddings stored per org. Past the retrieval-mode threshold an index starts to pay",
                )
                .build(),
            consumer_gap_lost: meter
                .u64_gauge("marula.consumer.gap_lost")
                .with_description("1 when a group's position is under the stream floor")
                .build(),
            tls_expiry_timestamp_seconds: meter
                .u64_observable_gauge("marula.tls.certificate.expiry_timestamp_seconds")
                .with_unit("s")
                .with_description("Unix expiry timestamp of the internal CA or a service leaf")
                .with_callback(|observer| {
                    for_each_tls_certificate(|certificate| {
                        if let Some(expiry) = certificate.expiry_timestamp_seconds {
                            observer.observe(
                                expiry as u64,
                                &tls_certificate_attributes(certificate),
                            );
                        }
                    });
                })
                .build(),
            tls_remaining_seconds: meter
                .f64_observable_gauge("marula.tls.certificate.remaining_seconds")
                .with_unit("s")
                .with_description("Signed seconds until an internal certificate expires")
                .with_callback(|observer| {
                    for_each_tls_certificate(|certificate| {
                        if let Some(remaining) = certificate.remaining_seconds {
                            observer.observe(
                                remaining as f64,
                                &tls_certificate_attributes(certificate),
                            );
                        }
                    });
                })
                .build(),
            tls_valid: meter
                .u64_observable_gauge("marula.tls.certificate.valid")
                .with_unit("{state}")
                .with_description("1 while an internal certificate is inside its validity window")
                .with_callback(|observer| {
                    for_each_tls_certificate(|certificate| {
                        observer.observe(
                            u64::from(certificate.valid),
                            &tls_certificate_attributes(certificate),
                        );
                    });
                })
                .build(),
            tls_verified: meter
                .u64_observable_gauge("marula.tls.certificate.verified")
                .with_unit("{state}")
                .with_description("1 when a leaf verifies against the active internal CA")
                .with_callback(|observer| {
                    for_each_tls_certificate(|certificate| {
                        observer.observe(
                            u64::from(certificate.verified),
                            &tls_certificate_attributes(certificate),
                        );
                    });
                })
                .build(),
            tls_san_drift: meter
                .u64_observable_gauge("marula.tls.certificate.san_drift")
                .with_unit("{state}")
                .with_description("1 when a leaf SAN list differs from the shipped inventory")
                .with_callback(|observer| {
                    for_each_tls_leaf(|certificate| {
                        observer.observe(
                            u64::from(certificate.san_drift),
                            &[KeyValue::new("service", certificate.service.clone())],
                        );
                    });
                })
                .build(),
            tls_san_drift_names: meter
                .u64_observable_gauge("marula.tls.certificate.san_drift_names")
                .with_unit("{name}")
                .with_description("Missing plus extra SAN names on a service leaf")
                .with_callback(|observer| {
                    for_each_tls_leaf(|certificate| {
                        observer.observe(
                            certificate.san_drift_names,
                            &[KeyValue::new("service", certificate.service.clone())],
                        );
                    });
                })
                .build(),
            tls_status_failures: meter
                .u64_observable_gauge("marula.tls.status.failures")
                .with_unit("{certificate}")
                .with_description("Internal certificates failing validity, verification or drift")
                .with_callback(|observer| {
                    let guard = TLS_SNAPSHOT
                        .read()
                        .unwrap_or_else(|poisoned| poisoned.into_inner());
                    if let Some(snapshot) = guard.as_ref() {
                        observer.observe(snapshot.failures, &[]);
                    }
                })
                .build(),
        }
    })
}

fn tls_certificate_attributes(certificate: &core_tls::metrics::CertificateMetric) -> [KeyValue; 2] {
    [
        KeyValue::new("kind", certificate.kind),
        KeyValue::new("service", certificate.service.clone()),
    ]
}

fn for_each_tls_certificate(mut visit: impl FnMut(&core_tls::metrics::CertificateMetric)) {
    let guard = TLS_SNAPSHOT
        .read()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    if let Some(snapshot) = guard.as_ref() {
        for certificate in &snapshot.certificates {
            visit(certificate);
        }
    }
}

fn for_each_tls_leaf(mut visit: impl FnMut(&core_tls::metrics::CertificateMetric)) {
    for_each_tls_certificate(|certificate| {
        if certificate.kind == core_tls::metrics::KIND_LEAF {
            visit(certificate);
        }
    });
}

/// Records one finished HTTP request. `route` MUST be a route template
/// ([`crate::redact::route_template`]); callers pass `method.as_str()`.
pub fn http_request(route: &str, method: &str, status: u16, duration_ms: f64) {
    let i = instruments();
    i.http_requests.add(
        1,
        &[
            KeyValue::new("route", route.to_string()),
            KeyValue::new("method", method.to_string()),
            KeyValue::new("status", i64::from(status)),
        ],
    );
    i.http_duration.record(
        duration_ms,
        &[
            KeyValue::new("route", route.to_string()),
            KeyValue::new("method", method.to_string()),
        ],
    );
}

/// Response body bytes for one request.
///
/// `direction` is `representation` for the bytes the handler produced and
/// `wire` for the bytes that left the process after content encoding. The
/// representation figure is what payload shaping moves; the wire figure is
/// what compression moves. A response with an exact size hint is recorded
/// without wrapping the body.
pub fn http_response_bytes(
    route: &str,
    method: &str,
    status: u16,
    direction: &'static str,
    bytes: u64,
) {
    let i = instruments();
    let attrs = [
        KeyValue::new("route", route.to_string()),
        KeyValue::new("method", method.to_string()),
        KeyValue::new("status", i64::from(status)),
        KeyValue::new("direction", direction),
    ];
    i.http_response_bytes.record(bytes as f64, &attrs);
    i.http_response_bytes_total.add(bytes, &attrs);
}

/// One authenticated request attributed to an org.
///
/// `org_id` is a UUID string the auth layer already resolved; `status` is the
/// response status, collapsed to [`crate::contract::status_class`] here so the
/// caller cannot invent a sixth class. Unauthenticated requests never reach a
/// call site: there is no org to attribute them to, and a synthetic
/// `anonymous` org would make the series look like a tenant.
pub fn org_request(org_id: &str, status: u16) {
    let class = crate::contract::status_class(status);
    instruments().org_requests.add(
        1,
        &[
            KeyValue::new("org_id", org_id.to_string()),
            KeyValue::new("status_class", class),
        ],
    );
}

/// The closed set of machine-ingest surfaces that report per-org volume.
///
/// A token here is a PROPERTY OF THE CORE, not of the caller: the ingest
/// handler picks its own constant, so a pack cannot invent a series by
/// sending a name. That is what keeps `source` bounded at two values while
/// the whole point of the metric is traffic the core does not otherwise see.
pub const INGEST_SOURCES: &[&str] = &["webhook", "alert"];

/// One authenticated machine-ingest request attributed to an org.
///
/// Why this exists next to [`org_request`] rather than as another attribute on
/// it: the two are counted at different boundaries. `org_request` runs in
/// middleware on the authenticated router and answers "what did this tenant's
/// people and API keys do". The ingest endpoints are mounted OUTSIDE that
/// router because they authenticate with an HMAC over the body and a
/// `source_ref` in the path, so no `AuthedUser` extension ever exists for them
/// and their traffic lands in neither series. This is the one seam where a
/// connector's own work becomes visible to a per-org consumer.
///
/// Emit it only once the source has AUTHENTICATED. A request with a bad
/// signature proves nothing about which tenant it belongs to, and counting it
/// would let anyone add to any org's number by guessing a ref.
pub fn org_ingest(org_id: &str, source: &str) {
    debug_assert!(
        INGEST_SOURCES.contains(&source),
        "{source} is not an ingest source token"
    );
    instruments().org_ingest_requests.add(
        1,
        &[
            KeyValue::new("org_id", org_id.to_string()),
            KeyValue::new("source", source.to_string()),
        ],
    );
}

/// One live-stream session opened (an SSE response body began).
pub fn live_session_opened() {
    instruments().live_sessions.add(1, &[]);
}

/// One live-stream session closed (the response body was dropped, whether the
/// client walked away, the hub shut down, or the stream ended on its own).
pub fn live_session_closed() {
    instruments().live_sessions.add(-1, &[]);
}

/// Relay pass result: batch size histogram + outbox-lag gauge update.
pub fn relay_pass(batch_size: u64, outbox_lag_ms: Option<u64>) {
    let i = instruments();
    i.relay_batch.record(batch_size, &[]);
    if let Some(lag) = outbox_lag_ms {
        i.outbox_lag_ms.record(lag, &[]);
    }
}

/// Queue-depth snapshot pushed by the worker each tick.
pub fn queue_depth(pending: u64, running: u64, dead: u64) {
    let i = instruments();
    for (state, value) in [("pending", pending), ("running", running), ("dead", dead)] {
        i.queue_depth
            .record(value, &[KeyValue::new("state", state)]);
    }
}

/// Age of the OLDEST dead-lettered job, in seconds.
///
/// `None` means "nothing is dead right now" and emits NO series. That is
/// deliberate: `marula.queue.depth{state="dead"} = 0` already says the
/// dead-letter set is empty, and a stale `0` age from a previous tick would
/// read as "the newest dead letter is brand new" to anyone charting
/// `max_over_time`. Absence plus a zero depth is the honest pair.
pub fn dead_letter_age(age_seconds: Option<u64>) {
    if let Some(age) = age_seconds {
        instruments().dead_age_seconds.record(age, &[]);
    }
}

/// One consumer-group health sample, read from Valkey.
///
/// `depth` is the group's PEL size (delivered, not acked). `lag` is how many
/// stream entries the group has not been delivered at all; `None` means the
/// server could not compute it (a stream trimmed past the group's position),
/// which is reported as absence rather than as `0` — `0` claims "caught up"
/// and that would be a guess. `oldest_pending_age_seconds` is the age of the
/// first unacked entry; with an empty PEL it is `0`, because there genuinely
/// is nothing waiting.
pub fn consumer_group_health(group: &str, depth: u64, lag: Option<u64>, oldest_age_seconds: u64) {
    let i = instruments();
    let group_attr = KeyValue::new("group", group.to_string());
    i.consumer_pel_depth
        .record(depth, std::slice::from_ref(&group_attr));
    i.consumer_oldest_pending_age_seconds
        .record(oldest_age_seconds, std::slice::from_ref(&group_attr));
    if let Some(lag) = lag {
        i.consumer_lag.record(lag, &[group_attr]);
    }
}

/// Parked workflow runs: how many are waiting, and how long the oldest has
/// been waiting. `oldest_age_seconds` is `None` when nothing is parked, and
/// then no age series is emitted (same reasoning as
/// [`dead_letter_age`]).
pub fn workflow_parked(count: u64, oldest_age_seconds: Option<u64>) {
    let i = instruments();
    i.parked_runs.record(count, &[]);
    if let Some(age) = oldest_age_seconds {
        i.parked_run_age_seconds.record(age, &[]);
    }
}

/// Search-index backfill: how many source entities the last pass found with no
/// index row.
///
/// The number is the work FOUND, not the work done. It returns to zero when the
/// backfill has caught up, which is what makes it the evidence that the repair
/// works — a counter of "repaired rows" would keep climbing and prove nothing.
pub fn reconcile_search_index_backlog(rows: u64) {
    instruments()
        .reconcile_search_index_backlog
        .record(rows, &[]);
}

/// Dead stream entries waiting for a replay, and the ones replay cannot fix,
/// per consumer group.
///
/// Both are recorded for a group that appears in the dead set at all: a group
/// with nothing dead emits nothing, the same absence rule every dead-letter
/// gauge in this file follows.
pub fn reconcile_dead_events(group: &str, replayable: u64, unrepairable: u64) {
    let i = instruments();
    let group_attr = KeyValue::new("group", group.to_string());
    i.reconcile_dead_events_replayable
        .record(replayable, std::slice::from_ref(&group_attr));
    i.reconcile_dead_events_unrepairable
        .record(unrepairable, &[group_attr]);
}

/// Parked workflow runs whose wake deadline passed with no live wake job.
///
/// Recorded before the reap, so the number is what the pass FOUND. A pass that
/// abandons them and then reports zero would be indistinguishable from a pass
/// that never looked.
pub fn reconcile_workflow_wake_lost(runs: u64) {
    instruments().reconcile_workflow_wake_lost.record(runs, &[]);
}

/// Report slots due another delivery attempt, and the ones out of attempts.
///
/// Two series rather than one: `pending` is the reconciler working, `exhausted`
/// is a person's problem, and a single number would hide which is which.
pub fn reconcile_report_retry(pending: u64, exhausted: u64) {
    let i = instruments();
    i.reconcile_report_retry_pending.record(pending, &[]);
    i.reconcile_report_retry_exhausted.record(exhausted, &[]);
}

/// One consumer group measured against the stream's bounds.
///
/// `gap_entries` counts entries after the group's position that are still in
/// the stream; `lost` is `1` when the group's position is older than the
/// stream's floor, which means entries it never processed were trimmed away and
/// no replay can bring them back. Both are emitted for every group on the
/// stream — zero is a true reading for a caught-up group, unlike the absence
/// rule `dead_letter_age` follows.
pub fn consumer_gap(group: &str, gap_entries: u64, lost: bool) {
    let i = instruments();
    let group_attr = KeyValue::new("group", group.to_string());
    i.consumer_gap_entries
        .record(gap_entries, std::slice::from_ref(&group_attr));
    i.consumer_gap_lost.record(u64::from(lost), &[group_attr]);
}

/// Age of the last successful backup, in seconds.
///
/// Only called when a stamp was actually read: there is no "0 seconds since
/// the last backup" for an install that has never taken one, and a gauge that
/// reports `0` forever is worse than a missing series.
pub fn backup_age(age_seconds: u64) {
    instruments().backup_age_seconds.record(age_seconds, &[]);
}

/// One job settled: outcome counter + claim→apply latency sample.
pub fn job_settled(kind: &str, outcome: JobOutcome, claim_to_apply_ms: f64) {
    let i = instruments();
    let kind_attr = KeyValue::new("kind", kind.to_string());
    i.jobs.add(
        1,
        &[
            kind_attr.clone(),
            KeyValue::new("outcome", outcome.as_str()),
        ],
    );
    i.claim_to_apply_ms.record(claim_to_apply_ms, &[kind_attr]);
}

/// Job settlement outcomes (closed set — never free-form).
#[derive(Debug, Clone, Copy)]
pub enum JobOutcome {
    Done,
    Retried,
    Dead,
}

impl JobOutcome {
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Done => "done",
            Self::Retried => "retried",
            Self::Dead => "dead",
        }
    }
}

/// SLA sweep duration sample (called once per sweep pass).
pub fn sla_sweep(duration_ms: f64) {
    instruments().sla_sweep.record(duration_ms, &[]);
}

/// One SLA ladder verdict enqueued; trigger class is risk|breach|escalation.
pub fn sla_verdict(trigger: &str) {
    instruments()
        .sla_verdicts
        .add(1, &[KeyValue::new("trigger", trigger.to_string())]);
}

/// p95 of the page-1 ticket-list SQL, in milliseconds.
///
/// This is the F4 trigger's first arm (`docs/perf.md`): the measured page-1
/// SQL p95 for the install's largest org. The budget and the threshold live in
/// `core_db::capacity` (150 ms and two thirds of it) rather than here, because
/// this module publishes numbers and does not own the decision rule.
///
/// Emitted only from a completed sample. There is no "0 ms" for an install
/// that has not been sampled: absence is what the alert pack reads as "the
/// sampler is not running yet", which is the truth until the scheduled job
/// (`docs/perf.md` F4 names it) is wired.
pub fn capacity_page1_p95(p95_ms: f64) {
    instruments().page1_p95_ms.record(p95_ms, &[]);
}

/// Whether the page-1 ORDER BY is served by an ordered index scan.
///
/// The F4 trigger's second arm, as a boolean a rule can read directly: `1`
/// when the plan reaches the sort tuple through an index (no `Sort` node), `0`
/// when the planner materializes the sort. `docs/perf.md` F4 records `0` as the
/// shape measured at 50k and the index it measured would make it `1`; the rule
/// that reads this is opt-in for exactly that reason.
pub fn capacity_page1_sort_index_scan(index_scan: bool) {
    instruments()
        .page1_sort_index_scan
        .record(u64::from(index_scan), &[]);
}

/// Rows still missing a vector in the target space, for one org.
///
/// Per org on purpose: "the re-index is 80% done" is not an answer an operator
/// can act on when one tenant holds the missing 20%. Zero is the caught-up
/// value, which is what makes this the evidence the job finishes.
pub fn embedding_reindex_remaining(org_id: &str, rows: u64) {
    instruments()
        .embedding_reindex_remaining
        .record(rows, &[KeyValue::new("org", org_id.to_string())]);
}

/// Unfinished re-index runs across the install.
pub fn embedding_reindex_runs_pending(runs: u64) {
    instruments()
        .embedding_reindex_runs_pending
        .record(runs, &[]);
}

/// Rows one pass embedded, attributed to the org they belong to.
pub fn embedding_reindex_embedded(org_id: &str, rows: u64) {
    instruments()
        .embedding_reindex_embedded
        .add(rows, &[KeyValue::new("org", org_id.to_string())]);
}

/// How many embeddings one org stores (Wave 52 lane R15).
///
/// The gauge is the deployment decision, not a health signal: the exact vector
/// scan fits the leg budget until a tenant crosses roughly 20,000 embeddings,
/// and past that the operator should move to `iterative` or `index`. It is per
/// org because a mean hides the one tenant that crossed.
pub fn embedding_count(org_id: &str, embeddings: u64) {
    instruments()
        .embedding_count
        .record(embeddings, &[KeyValue::new("org", org_id.to_string())]);
}

/// Publish the certificate health snapshot read from the public TLS directory.
///
/// The TLS gauges are asynchronous: collection reads the latest snapshot and
/// observes only what it contains. One sample covers the active CA (`kind="ca"`,
/// `service="ca"`) and every inventory leaf (`kind="leaf"`, `service=<name>`).
/// The two expiry gauges are observed only when the certificate parsed, so a
/// missing leaf after a successful sample drops its old expiry series instead
/// of retaining it; `valid`/`verified` are observed for every inventory leaf
/// including a missing one, so a deleted leaf becomes `0`. `san_drift*` carry
/// only `service` because the CA has no SAN inventory.
pub fn tls_snapshot(snapshot: &core_tls::metrics::CertificateSnapshot) {
    // Register the observable instruments first: a worker that runs only the
    // TLS sampler must emit series on its first snapshot without waiting for
    // some unrelated helper to initialize the shared meter.
    let _ = instruments();
    *TLS_SNAPSHOT
        .write()
        .unwrap_or_else(|poisoned| poisoned.into_inner()) = Some(snapshot.clone());
}

/// Drop the published TLS snapshot. Called when the configured public
/// directory has no readable `ca.crt`, so the next collection observes no TLS
/// series instead of replaying the last successful sample.
pub fn clear_tls_snapshot() {
    *TLS_SNAPSHOT
        .write()
        .unwrap_or_else(|poisoned| poisoned.into_inner()) = None;
}

#[cfg(test)]
mod tests {
    use super::*;

    /// None-mode fast path: with no OTLP endpoint configured, every helper
    /// runs against the noop global meter — must not panic and must not
    /// install any exporter. (Serial: env vars are process-global.)
    #[test]
    #[serial_test::serial]
    fn all_helpers_are_safe_in_none_mode() {
        unsafe { std::env::remove_var(crate::telemetry::ENDPOINT_VAR) };
        http_request("/api/tickets/{id}", "GET", 200, 12.5);
        http_request("unmatched", "POST", 500, 3.0);
        org_request("00000000-0000-0000-0000-000000000001", 200);
        org_request("00000000-0000-0000-0000-000000000001", 503);
        org_ingest("00000000-0000-0000-0000-000000000001", "webhook");
        org_ingest("00000000-0000-0000-0000-000000000001", "alert");
        live_session_opened();
        live_session_closed();
        relay_pass(7, Some(150));
        relay_pass(0, None);
        queue_depth(1, 0, 0);
        dead_letter_age(Some(90));
        dead_letter_age(None);
        consumer_group_health("csat", 0, Some(0), 0);
        consumer_group_health("workflows", 4, None, 12);
        workflow_parked(0, None);
        workflow_parked(2, Some(300));
        backup_age(3600);
        job_settled("sla.verdict", JobOutcome::Done, 4.2);
        job_settled("automation.effects", JobOutcome::Dead, 900.0);
        sla_sweep(33.3);
        sla_verdict("breach");
        capacity_page1_p95(31.4);
        capacity_page1_sort_index_scan(false);
        capacity_page1_sort_index_scan(true);
        reconcile_search_index_backlog(12);
        reconcile_dead_events("notifier", 1, 2);
        reconcile_workflow_wake_lost(1);
        reconcile_report_retry(2, 1);
        consumer_gap("search-indexer", 4, true);
        consumer_gap("notifier", 0, false);
        tls_snapshot(&core_tls::metrics::CertificateSnapshot::default());
    }

    /// Every hook added for the premium observability pack has an entry in the
    /// published contract. A metric that exists here but not there is one an
    /// external consumer cannot discover; one that exists there but not here
    /// is a promise with no producer.
    #[test]
    fn every_emitted_metric_is_in_the_published_contract() {
        const EMITTED: &[&str] = &[
            "marula.http.requests",
            "marula.http.request.duration",
            "marula.http.response_bytes",
            "marula.http.response_bytes.total",
            "marula.org.requests",
            "marula.org.ingest_requests",
            "marula.live.sessions",
            "marula.outbox.lag_ms",
            "marula.relay.batch_size",
            "marula.queue.depth",
            "marula.queue.dead_age_seconds",
            "marula.queue.jobs",
            "marula.queue.claim_to_apply",
            "marula.consumer.pel_depth",
            "marula.consumer.lag",
            "marula.consumer.oldest_pending_age_seconds",
            "marula.workflow.parked_runs",
            "marula.workflow.parked_run_age_seconds",
            "marula.backup.age_seconds",
            "marula.sla.sweep.duration",
            "marula.sla.verdicts",
            "marula.db.page1_p95",
            "marula.db.page1_sort_index_scan",
            "marula.reconcile.search_index_backlog",
            "marula.reconcile.dead_events_replayable",
            "marula.reconcile.dead_events_unrepairable",
            "marula.reconcile.workflow_wake_lost",
            "marula.reconcile.report_retry_pending",
            "marula.reconcile.report_retry_exhausted",
            "marula.consumer.gap_entries",
            "marula.consumer.gap_lost",
            "marula.embedding.reindex.remaining",
            "marula.embedding.reindex.runs_pending",
            "marula.embedding.reindex.embedded",
            "marula.embedding.count",
            "marula.tls.certificate.expiry_timestamp_seconds",
            "marula.tls.certificate.remaining_seconds",
            "marula.tls.certificate.valid",
            "marula.tls.certificate.verified",
            "marula.tls.certificate.san_drift",
            "marula.tls.certificate.san_drift_names",
            "marula.tls.status.failures",
        ];
        let published: std::collections::BTreeSet<&str> =
            crate::contract::METRICS.iter().map(|m| m.name).collect();
        for name in EMITTED {
            assert!(
                published.contains(name),
                "{name} is emitted but missing from contract::METRICS"
            );
        }
        assert_eq!(
            published.len(),
            EMITTED.len(),
            "contract::METRICS lists a metric this module does not emit: {:?}",
            published
                .iter()
                .filter(|name| !EMITTED.contains(name))
                .collect::<Vec<_>>()
        );
    }

    /// The ingest counter's `source` label is a core constant, not a caller
    /// string, and the published contract must describe the same two-attribute
    /// shape. Renaming a token here without touching the descriptor (or the
    /// other way round) fails this test, which is the pair that a dashboard and
    /// a premium pack's query both depend on.
    #[test]
    fn ingest_sources_are_a_closed_pair_the_contract_describes() {
        assert_eq!(
            INGEST_SOURCES,
            &["webhook", "alert"],
            "the ingest source vocabulary is closed: one token per ingest endpoint"
        );
        let descriptor = crate::contract::METRICS
            .iter()
            .find(|m| m.name == "marula.org.ingest_requests")
            .expect("marula.org.ingest_requests is in the contract");
        assert_eq!(descriptor.attributes, &["org_id", "source"]);
        assert_eq!(descriptor.kind, crate::contract::MetricKind::Counter);
        assert_eq!(descriptor.unit, "{request}");
    }

    #[test]
    fn outcome_names_are_closed_and_stable() {
        assert_eq!(JobOutcome::Done.as_str(), "done");
        assert_eq!(JobOutcome::Retried.as_str(), "retried");
        assert_eq!(JobOutcome::Dead.as_str(), "dead");
    }
}
