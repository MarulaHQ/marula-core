//! core-api/otel_http — HTTP request spans + request metrics (the private build tracker 2.18).
//!
//! Purpose: one outermost middleware producing a span per request with
//! LOW-CARDINALITY attributes only — method, route TEMPLATE
//! (`/api/tickets/{id}`, never the raw path), status code, duration — plus
//! `org_id` stamped by [`record_org`] once an auth middleware has resolved
//! it. The same middleware counts `marula.http.requests` and samples
//! `marula.http.request.duration` via [`core_otel::metrics`].
//!
//! Redaction (see core_otel::redact): no headers, no query strings (WS
//! `?token=` / OIDC `?code=` never reach telemetry), no bodies. Unmatched
//! routes collapse to the constant `"unmatched"` so 404 probing cannot
//! explode label cardinality; a debug assertion enforces template shape.
//!
//! Non-purpose: no per-handler spans (handlers already log domain events),
//! no sampling policy, no body capture — this module is deliberately the
//! only place request-level telemetry is defined.

use axum::extract::{MatchedPath, Request};
use axum::middleware::Next;
use axum::response::Response;
use http_body::Body as HttpBody;
use std::pin::Pin;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::Arc;
use std::task::{Context, Poll};
use std::time::Instant;
use tracing::Instrument as _;

/// The request-correlation middleware (Wave 13 lane 2): every request
/// carries a `correlation_id` — an inbound `x-correlation-id` header when
/// one is sane, else a fresh UUIDv7 — stamped onto the current request
/// span and echoed back on the response. Client-reported failures and
/// server log lines then share one id: an error envelope shown in the
/// console pairs with exactly one grep-able server log.
///
/// Redaction stance: an inbound id is only echoed when it is a short
/// ASCII alphanumeric/dash token (bounded length, no header injection);
/// anything else is replaced by a server-generated id. The span attribute
/// is the ONLY log surface — ids never touch route labels or metrics.
pub async fn correlate(request: Request, next: Next) -> Response {
    const MAX_ID_LEN: usize = 128;
    let inbound = request
        .headers()
        .get("x-correlation-id")
        .and_then(|v| v.to_str().ok())
        .filter(|v| {
            !v.is_empty()
                && v.len() <= MAX_ID_LEN
                && v.chars().all(|c| c.is_ascii_alphanumeric() || c == '-')
        })
        .map(str::to_owned);
    let correlation_id = inbound.unwrap_or_else(|| uuid::Uuid::now_v7().to_string());

    let span = tracing::Span::current();
    span.record("correlation_id", correlation_id.as_str());

    let mut response = next.run(request).await;
    if let Ok(value) = axum::http::HeaderValue::from_str(&correlation_id) {
        response.headers_mut().insert(
            axum::http::HeaderName::from_static("x-correlation-id"),
            value,
        );
    }
    response
}

/// The outermost request-telemetry middleware. Applied LAST on the final
/// router so it wraps everything (the span covers auth + handlers).
pub async fn track(request: Request, next: Next) -> Response {
    let method = request.method().as_str().to_string();
    let matched = request
        .extensions()
        .get::<MatchedPath>()
        .map(|p| p.as_str());
    // Own the route label: it must outlive `request` (moved into `next`).
    let route = core_otel::redact::route_template(matched).to_string();
    // Cheap shape guard: raw paths must never become labels/spans attrs.
    if cfg!(debug_assertions) {
        debug_assert!(
            core_otel::redact::ensure_low_cardinality(&route).is_ok(),
            "raw path leaked into route attribute: {route}"
        );
    }

    let span = tracing::info_span!(
        "http_request",
        http.method = %method,
        http.route = %route,
        // Stamped post-auth by `record_org`; empty until then.
        org_id = tracing::field::Empty,
        // Stamped by `correlate` for every request (Wave 13 lane 2).
        correlation_id = tracing::field::Empty,
    );

    let started = Instant::now();
    // The span is CURRENT for the whole inner pipeline (auth → handlers),
    // so nested spans parent onto it and record_org can stamp org_id.
    let response = next.run(request).instrument(span.clone()).await;
    let latency_ms = started.elapsed().as_secs_f64() * 1000.0;

    let status = response.status().as_u16();
    span.record("http.status_code", status);
    span.record("latency_ms", latency_ms as u64);
    core_otel::metrics::http_request(&route, &method, status, latency_ms);
    response
}

pin_project_lite::pin_project! {
    /// A response body that reports how many bytes it carried once it ends.
    ///
    /// The wrapper exists because a streaming body (SSE, a file download, a
    /// compressed response) has no length at the time the middleware sees it.
    /// It preserves `size_hint` and `is_end_stream` so a body that does know
    /// its length is not penalised, and `ByteCount`'s `Drop` records what was
    /// sent when the client disconnects before the stream ends.
    struct CountedBody {
        #[pin]
        inner: axum::body::Body,
        state: Arc<ByteCount>,
    }
}

struct ByteCount {
    bytes: AtomicU64,
    recorded: AtomicBool,
    route: String,
    method: String,
    status: u16,
    direction: &'static str,
}

impl ByteCount {
    fn record(&self) {
        if self.recorded.swap(true, Ordering::Relaxed) {
            return;
        }
        core_otel::metrics::http_response_bytes(
            &self.route,
            &self.method,
            self.status,
            self.direction,
            self.bytes.load(Ordering::Relaxed),
        );
    }
}

impl Drop for ByteCount {
    fn drop(&mut self) {
        self.record();
    }
}

impl HttpBody for CountedBody {
    type Data = <axum::body::Body as HttpBody>::Data;
    type Error = <axum::body::Body as HttpBody>::Error;

    fn poll_frame(
        self: Pin<&mut Self>,
        cx: &mut Context<'_>,
    ) -> Poll<Option<Result<http_body::Frame<Self::Data>, Self::Error>>> {
        let this = self.project();
        let polled = this.inner.poll_frame(cx);
        match &polled {
            Poll::Ready(Some(Ok(frame))) => {
                if let Some(data) = frame.data_ref() {
                    this.state
                        .bytes
                        .fetch_add(data.len() as u64, Ordering::Relaxed);
                }
            }
            Poll::Ready(None) => this.state.record(),
            Poll::Ready(Some(Err(_))) | Poll::Pending => {}
        }
        polled
    }

    fn is_end_stream(&self) -> bool {
        self.inner.is_end_stream()
    }

    fn size_hint(&self) -> http_body::SizeHint {
        self.inner.size_hint()
    }
}

/// Response-size middleware: records `marula.http.response_bytes` for the
/// route template, method and status.
///
/// It sits inside [`track`] so the bytes it sees are the representation the
/// handler produced, before any content encoding. When compression lands, the
/// compressed figure is recorded as `direction="wire"` from a layer outside
/// it, and the two series together answer "did the payload shrink?" and "did
/// the encoding help?" separately.
///
/// A body with an exact size hint (the JSON path) is recorded without being
/// wrapped, so the common response pays one metric record and no allocation.
pub async fn response_bytes(request: Request, next: Next) -> Response {
    count_bytes(request, next, "representation").await
}

/// The same count, taken outside the compression layer.
///
/// Two readings are what separate "the payload shrank" (representation) from
/// "the encoding helped" (wire). The wire layer sits outermost, so what it
/// sees is the body after content encoding.
pub async fn response_bytes_wire(request: Request, next: Next) -> Response {
    count_bytes(request, next, "wire").await
}

async fn count_bytes(request: Request, next: Next, direction: &'static str) -> Response {
    let method = request.method().as_str().to_string();
    let route = core_otel::redact::route_template(
        request
            .extensions()
            .get::<MatchedPath>()
            .map(|p| p.as_str()),
    )
    .to_string();

    let response = next.run(request).await;
    let status = response.status().as_u16();
    let (parts, body) = response.into_parts();

    if let Some(exact) = HttpBody::size_hint(&body).exact() {
        core_otel::metrics::http_response_bytes(&route, &method, status, direction, exact);
        return Response::from_parts(parts, body);
    }

    let state = Arc::new(ByteCount {
        bytes: AtomicU64::new(0),
        recorded: AtomicBool::new(false),
        route,
        method,
        status,
        direction,
    });
    let counted = CountedBody { inner: body, state };
    Response::from_parts(parts, axum::body::Body::new(counted))
}

#[cfg(test)]
mod response_bytes_tests {
    use super::*;
    use bytes::Bytes;
    use http_body_util::BodyExt;

    /// A body with no exact size hint (a stream) is counted frame by frame,
    /// and the total is what the metric records. A body that does know its
    /// size skips the wrapper entirely, which is why the JSON path is cheap.
    #[tokio::test]
    async fn counts_every_frame_of_a_streaming_body() {
        let stream = futures_util::stream::iter(vec![
            Ok::<_, std::io::Error>(Bytes::from_static(b"abc")),
            Ok(Bytes::from_static(b"de")),
        ]);
        let body = axum::body::Body::from_stream(stream);
        let state = Arc::new(ByteCount {
            bytes: AtomicU64::new(0),
            recorded: AtomicBool::new(false),
            route: "/test".to_string(),
            method: "GET".to_string(),
            status: 200,
            direction: "representation",
        });
        let counted = CountedBody {
            inner: body,
            state: Arc::clone(&state),
        };
        let collected = axum::body::Body::new(counted)
            .collect()
            .await
            .expect("collect the counted body");
        assert_eq!(collected.to_bytes().len(), 5);
        assert_eq!(state.bytes.load(Ordering::Relaxed), 5);
        // The completion path recorded; the later `Drop` must not record a
        // second time, which the flag makes true by construction.
        assert!(state.recorded.load(Ordering::Relaxed));
    }
}

/// Post-auth middleware: stamps `org_id` onto the CURRENT request span, and
/// counts the request against the org.
///
/// Layered INSIDE `require_auth` / portal auth so the extension is present
/// when it runs. Machine-to-machine routes keep their payload-borne org in
/// handler spans instead — this middleware simply records nothing there, and
/// those requests are therefore counted by `marula.http.requests` but not
/// attributed to an org. That is the honest split: an internal effect call
/// belongs to no tenant's request budget.
///
/// The org counter (the private build tracker R7a) is per-org request volume for usage and
/// quota surfaces that cannot read telemetry back out of OTLP. It carries
/// `org_id` plus a five-value status class and NOT the route, so the series
/// count stays bounded by orgs × 5; route detail is already on
/// `marula.http.requests`.
pub async fn record_org(request: Request, next: Next) -> Response {
    let span = tracing::Span::current();
    let org = if let Some(user) = request.extensions().get::<crate::auth::AuthedUser>() {
        span.record("org_id", tracing::field::display(user.user.org_id));
        Some(user.user.org_id)
    } else if let Some(portal) = request.extensions().get::<crate::auth::PortalAuthed>() {
        span.record("org_id", tracing::field::display(portal.user.org_id));
        Some(portal.user.org_id)
    } else {
        None
    };
    let response = next.run(request).await;
    if let Some(org_id) = org {
        core_otel::metrics::org_request(&org_id.to_string(), response.status().as_u16());
    }
    response
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::routing::get;
    use axum::Router;
    use tower::ServiceExt;

    /// The redaction contract the middleware routes every label through:
    /// templates pass, raw paths (ids/UUIDs) are rejected, unmatched
    /// collapses to a constant.
    #[test]
    fn route_label_is_always_a_template() {
        assert_eq!(
            core_otel::redact::route_template(Some("/api/tickets/{id}")),
            "/api/tickets/{id}"
        );
        assert_eq!(
            core_otel::redact::route_template(None),
            core_otel::redact::UNMATCHED_ROUTE
        );
        assert!(core_otel::redact::ensure_low_cardinality("/api/tickets/42").is_err());
        assert!(core_otel::redact::ensure_low_cardinality("/api/tickets/{id}").is_ok());
    }

    /// The org counter must not invent a tenant for a request that has none:
    /// with no auth extension in play, `record_org` passes the response
    /// through and emits nothing (so no synthetic `anonymous` org appears in
    /// `marula.org.requests`).
    #[tokio::test]
    async fn record_org_passes_anonymous_requests_through_untouched() {
        async fn handler() -> &'static str {
            "ok"
        }
        let app = Router::new()
            .route("/api/health", get(handler))
            .layer(axum::middleware::from_fn(record_org));

        let response = app
            .oneshot(
                Request::builder()
                    .uri("/api/health")
                    .body(axum::body::Body::empty())
                    .expect("static request"),
            )
            .await
            .expect("in-process call");
        assert_eq!(response.status(), 200);
    }

    /// The middleware composes into a Router without changing responses
    /// (status and body pass through untouched).
    #[tokio::test]
    async fn track_passes_responses_through() {
        async fn handler() -> &'static str {
            "ok"
        }
        let app = Router::new()
            .route("/api/health", get(handler))
            .layer(axum::middleware::from_fn(track));

        let response = app
            .oneshot(
                Request::builder()
                    .uri("/api/health")
                    .body(axum::body::Body::empty())
                    .expect("static request"),
            )
            .await
            .expect("in-process call");
        assert_eq!(response.status(), 200);
    }

    /// Correlation ids: a request with no inbound header gets a fresh
    /// UUIDv7 echoed on the response; a sane inbound id is honored
    /// verbatim; a junk inbound id is replaced (never echoed).
    #[tokio::test]
    async fn correlate_generates_echoes_and_scrubs_ids() {
        async fn handler() -> &'static str {
            "ok"
        }
        let app = Router::new()
            .route("/api/health", get(handler))
            .layer(axum::middleware::from_fn(correlate));

        let fresh = app
            .clone()
            .oneshot(
                Request::builder()
                    .uri("/api/health")
                    .body(axum::body::Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        let echoed = fresh
            .headers()
            .get("x-correlation-id")
            .and_then(|v| v.to_str().ok())
            .expect("fresh request still gets an id");
        assert!(uuid::Uuid::parse_str(echoed).is_ok(), "{echoed} not a UUID");

        let honor = app
            .clone()
            .oneshot(
                Request::builder()
                    .uri("/api/health")
                    .header("x-correlation-id", "abc-123-XYZ")
                    .body(axum::body::Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(
            honor.headers().get("x-correlation-id").unwrap(),
            "abc-123-XYZ"
        );

        let scrubbed = app
            .oneshot(
                Request::builder()
                    .uri("/api/health")
                    // Space is not in the allowed set (valid as a header
                    // value, but not a correlation id) — it must be
                    // replaced by a server-generated id.
                    .header("x-correlation-id", "bad id value")
                    .body(axum::body::Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        let id = scrubbed
            .headers()
            .get("x-correlation-id")
            .and_then(|v| v.to_str().ok())
            .expect("scrubbed request still gets an id");
        assert!(uuid::Uuid::parse_str(id).is_ok(), "{id} not a fresh UUID");
    }
}

#[cfg(test)]
mod compression_tests {
    use axum::body::Body;
    use axum::http::{header, Request, StatusCode};
    use axum::routing::get;
    use axum::Router;
    use bytes::Bytes;
    use futures_util::stream;
    use http_body_util::BodyExt;
    use std::io::Read as _;
    use std::time::{Duration, Instant};
    use tower::ServiceExt;

    /// Two SSE frames with a pause between them. The pause is what makes a
    /// buffering encoder visible: a compressor holds both frames until the
    /// stream ends, so the first frame arrives late.
    fn live_stream() -> impl stream::Stream<Item = Result<Bytes, std::io::Error>> {
        stream::unfold(0u8, |state| async move {
            match state {
                0 => Some((Ok(Bytes::from_static(b"data: one\n\n")), 1)),
                1 => {
                    tokio::time::sleep(Duration::from_millis(500)).await;
                    Some((Ok(Bytes::from_static(b"data: two\n\n")), 2))
                }
                _ => None,
            }
        })
    }

    fn app() -> Router {
        Router::new()
            .route(
                "/json",
                get(|| async {
                    (
                        [(header::CONTENT_TYPE, "application/json")],
                        "x".repeat(4096),
                    )
                }),
            )
            .route(
                "/sse",
                get(|| async {
                    (
                        [(header::CONTENT_TYPE, "text/event-stream")],
                        "data: x\n\n".to_string(),
                    )
                }),
            )
            .route(
                "/sse-stream",
                get(|| async {
                    (
                        [(header::CONTENT_TYPE, "text/event-stream")],
                        Body::from_stream(live_stream()),
                    )
                }),
            )
            .route(
                // Answers with the content type the caller asked for, so one
                // route can stand in for the attachment and export download
                // doors without a fixture per file family.
                "/download",
                get(|headers: axum::http::HeaderMap| async move {
                    let content_type =
                        headers
                            .get("x-test-content-type")
                            .cloned()
                            .unwrap_or_else(|| {
                                axum::http::HeaderValue::from_static("application/octet-stream")
                            });
                    ([(header::CONTENT_TYPE, content_type)], "x".repeat(4096))
                }),
            )
            .route(
                // A bodyless conditional answer, the shape `tickets_get_one`
                // returns when the validator matches.
                "/not-modified",
                get(|| async { (StatusCode::NOT_MODIFIED, [(header::ETAG, "\"rev-7\"")]) }),
            )
            // The production predicate, so these tests fail if the layer in
            // `build_router` stops excluding what they cover.
            .layer(crate::routes::compression_layer())
    }

    async fn get_with(path: &str, accept: &str) -> (StatusCode, axum::http::HeaderMap, Vec<u8>) {
        let response = app()
            .oneshot(
                Request::builder()
                    .uri(path)
                    .header(header::ACCEPT_ENCODING, accept)
                    .body(Body::empty())
                    .expect("request"),
            )
            .await
            .expect("response");
        let status = response.status();
        let headers = response.headers().clone();
        let body = response
            .into_body()
            .collect()
            .await
            .expect("body")
            .to_bytes()
            .to_vec();
        (status, headers, body)
    }

    /// The download door with a caller-chosen content type, offering gzip.
    async fn get_typed(
        path: &str,
        content_type: &str,
    ) -> (StatusCode, axum::http::HeaderMap, Vec<u8>) {
        let response = app()
            .oneshot(
                Request::builder()
                    .uri(path)
                    .header(header::ACCEPT_ENCODING, "gzip")
                    .header("x-test-content-type", content_type)
                    .body(Body::empty())
                    .expect("request"),
            )
            .await
            .expect("response");
        let status = response.status();
        let headers = response.headers().clone();
        let body = response
            .into_body()
            .collect()
            .await
            .expect("body")
            .to_bytes()
            .to_vec();
        (status, headers, body)
    }

    /// A JSON body with an `Accept-Encoding` offer leaves encoded and
    /// round-trips: the encoder is in the stack, not only in the proxy.
    #[tokio::test]
    async fn compresses_json_when_the_client_asks() {
        let (status, headers, body) = get_with("/json", "gzip").await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(
            headers
                .get(header::CONTENT_ENCODING)
                .and_then(|value| value.to_str().ok()),
            Some("gzip")
        );
        let mut decoded = String::new();
        flate2::read::GzDecoder::new(&body[..])
            .read_to_string(&mut decoded)
            .expect("gzip body decodes");
        assert_eq!(decoded.len(), 4096);
        // The same route can answer encoded or identity, so a cache must key
        // on the request's offer.
        let varies_on_encoding = headers
            .get_all(header::VARY)
            .iter()
            .filter_map(|value| value.to_str().ok())
            .any(|value| value.to_ascii_lowercase().contains("accept-encoding"));
        assert!(varies_on_encoding, "missing Vary: Accept-Encoding");
    }

    /// Downloads carry bytes that are already compressed, or of unknown
    /// density. Encoding one spends CPU for no size win and drops the
    /// `content-length` a client renders progress from, so the predicate has
    /// to refuse them — without losing the text case that does pay.
    #[tokio::test]
    async fn leaves_downloads_unencoded_and_still_compresses_text() {
        for content_type in [
            "application/zip",
            "application/x-zip-compressed",
            "application/vnd.openxmlformats-officedocument.wordprocessingml.document",
            "application/pdf",
            "application/octet-stream",
            "application/gzip",
            "application/x-tar",
            "application/x-7z-compressed",
            "application/vnd.rar",
            "audio/mpeg",
            "video/mp4",
        ] {
            let (status, headers, body) = get_typed("/download", content_type).await;
            assert_eq!(status, StatusCode::OK);
            assert!(
                headers.get(header::CONTENT_ENCODING).is_none(),
                "{content_type} was encoded"
            );
            assert_eq!(
                headers
                    .get(header::CONTENT_LENGTH)
                    .and_then(|value| value.to_str().ok()),
                Some("4096"),
                "{content_type} lost its content-length"
            );
            assert_eq!(body.len(), 4096, "{content_type} body was rewritten");
        }

        let (_, headers, _) = get_typed("/download", "text/csv").await;
        assert_eq!(
            headers
                .get(header::CONTENT_ENCODING)
                .and_then(|value| value.to_str().ok()),
            Some("gzip"),
            "a text attachment still compresses"
        );
    }

    /// A bodyless `304` is never encoded, and the validator reaches the client
    /// unchanged: the next conditional read depends on reading the same tag
    /// back, and an encoder has no representation to work on.
    #[tokio::test]
    async fn leaves_the_not_modified_short_circuit_alone() {
        let (status, headers, body) = get_with("/not-modified", "gzip").await;
        assert_eq!(status, StatusCode::NOT_MODIFIED);
        assert!(headers.get(header::CONTENT_ENCODING).is_none());
        assert_eq!(
            headers
                .get(header::ETAG)
                .and_then(|value| value.to_str().ok()),
            Some("\"rev-7\"")
        );
        assert!(body.is_empty(), "a 304 carried a body");
    }

    /// The live stream is never encoded, whatever the client offers. A
    /// compressor here would hold frames until its buffer filled.
    #[tokio::test]
    async fn leaves_the_live_stream_unencoded() {
        let (status, headers, body) = get_with("/sse", "gzip").await;
        assert_eq!(status, StatusCode::OK);
        assert!(headers.get(header::CONTENT_ENCODING).is_none());
        assert_eq!(body, b"data: x\n\n");
    }

    /// The streamed shape, not just the buffered one: the first frame must
    /// leave before the second one is produced. A compressor that buffered
    /// the stream would fail the first assertion, which is the failure the
    /// content-type exclusion exists to prevent.
    #[tokio::test]
    async fn streams_live_frames_without_waiting_for_the_encoder() {
        let response = app()
            .oneshot(
                Request::builder()
                    .uri("/sse-stream")
                    .header(header::ACCEPT_ENCODING, "gzip")
                    .body(Body::empty())
                    .expect("request"),
            )
            .await
            .expect("response");
        assert_eq!(response.status(), StatusCode::OK);
        assert!(response.headers().get(header::CONTENT_ENCODING).is_none());

        let started = Instant::now();
        let mut body = response.into_body();
        body.frame()
            .await
            .expect("first frame")
            .expect("first frame is not an error");
        let first_at = started.elapsed();
        assert!(
            first_at < Duration::from_millis(300),
            "first SSE frame waited {first_at:?}"
        );

        body.frame()
            .await
            .expect("second frame")
            .expect("second frame is not an error");
        assert!(
            started.elapsed() >= Duration::from_millis(450),
            "second frame arrived before the stream paused"
        );
    }
}
