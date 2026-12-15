//! Refuse an `Accept-Encoding` that no representation can satisfy, before the
//! request reaches its handler.
//!
//! `tower-http`'s compression layer answers `406 Not Acceptable` when the
//! client refuses identity and offers no coding this API can produce. It does
//! so from the response future, after the inner service has already run: the
//! handler's status is overwritten and its body is passed through. For a
//! `POST` that means the write lands and the client still sees a 406, which it
//! reads as "the ticket was not created" and retries.
//!
//! This middleware answers the same 406 before the request reaches a handler.
//! The negotiation follows RFC 9110 §12.5.3 with the rules tower-http applies,
//! so the two cannot disagree about which requests are unsatisfiable: an
//! `Accept-Encoding` refused here never reaches the compressor.

use axum::extract::Request;
use axum::http::{header, HeaderMap};
use axum::middleware::Next;
use axum::response::{IntoResponse, Response};

use crate::error::ApiError;

/// A `q=1` preference, in the thousandths tower-http uses.
const Q_FULL: u16 = 1000;

/// Answer `406` for an `Accept-Encoding` this API cannot satisfy, without
/// giving the handler a chance to write first.
pub async fn guard(request: Request, next: Next) -> Response {
    if satisfied(request.headers()) {
        return next.run(request).await;
    }
    ApiError::NotAcceptable(
        "no acceptable content encoding: this API answers identity, gzip or zstd, and the request refused all three"
            .to_string(),
    )
    .into_response()
}

/// Whether at least one coding this router can produce is acceptable to the
/// request.
fn satisfied(headers: &HeaderMap) -> bool {
    let mut identity: Option<u16> = None;
    let mut zstd: Option<u16> = None;
    let mut gzip: Option<u16> = None;
    let mut wildcard: Option<u16> = None;

    for value in headers.get_all(header::ACCEPT_ENCODING) {
        let Ok(value) = value.to_str() else {
            continue;
        };
        for part in value.split(',') {
            let mut fields = part.splitn(2, ';');
            let coding = fields.next().unwrap_or_default().trim();
            let q = match fields.next() {
                Some(quality) => match q_value(quality.trim()) {
                    Some(q) => q,
                    // A malformed q-value drops the coding, which is what
                    // tower-http's parser does with it.
                    None => continue,
                },
                None => Q_FULL,
            };
            // A coding listed twice keeps its highest preference; tower-http
            // picks the maximum. The wildcard is first-wins there, so it is
            // here too.
            if coding.eq_ignore_ascii_case("identity") {
                identity = Some(identity.map_or(q, |current: u16| current.max(q)));
            } else if coding.eq_ignore_ascii_case("zstd") {
                zstd = Some(zstd.map_or(q, |current: u16| current.max(q)));
            } else if coding.eq_ignore_ascii_case("gzip") || coding.eq_ignore_ascii_case("x-gzip") {
                gzip = Some(gzip.map_or(q, |current: u16| current.max(q)));
            } else if coding == "*" && wildcard.is_none() {
                wildcard = Some(q);
            }
        }
    }

    // A coding named in the header uses its own q-value. Otherwise: with a
    // wildcard, the wildcard applies; without one, a coding we were not
    // offered is unacceptable, while identity stays acceptable unless the
    // header named it and refused it.
    let named = |explicit: Option<u16>| match (explicit, wildcard) {
        (Some(q), _) => q,
        (None, Some(q)) => q,
        (None, None) => 0,
    };
    let identity = match (identity, wildcard) {
        (Some(q), _) => q,
        (None, Some(q)) => q,
        (None, None) => Q_FULL,
    };

    identity > 0 || named(zstd) > 0 || named(gzip) > 0
}

/// Parse a `q=` parameter as thousandths, or `None` when it is malformed.
///
/// Only `0` and `1` are valid whole parts, and at most three fractional
/// digits are read; anything else makes the whole parameter invalid.
fn q_value(raw: &str) -> Option<u16> {
    let value = raw
        .strip_prefix("q=")
        .or_else(|| raw.strip_prefix("Q="))?
        .trim();
    let mut parts = value.splitn(2, '.');
    let whole: u16 = parts.next()?.parse().ok()?;
    if whole > 1 {
        return None;
    }
    let mut q = whole * Q_FULL;
    if let Some(fraction) = parts.next() {
        if fraction.len() > 3 || !fraction.bytes().all(|b| b.is_ascii_digit()) {
            return None;
        }
        let mut factor = 100u16;
        for digit in fraction.bytes() {
            q += factor * u16::from(digit - b'0');
            factor /= 10;
        }
    }
    (q <= Q_FULL).then_some(q)
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::body::Body;
    use axum::http::{Request, StatusCode};
    use axum::middleware;
    use axum::routing::get;
    use axum::Router;
    use http_body_util::BodyExt;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::sync::Arc;
    use tower::ServiceExt;

    /// The header cases that decide acceptance, including the ones RFC 9110
    /// calls out: a wildcard, an explicit refusal of identity, and a coding
    /// this API does not produce.
    const OFFERS: [Option<&str>; 13] = [
        None,
        Some("gzip"),
        Some("x-gzip"),
        Some("zstd, gzip"),
        Some("br"),
        Some("br, identity;q=0"),
        Some("identity;q=0"),
        Some("*;q=0"),
        Some("*;q=0, identity;q=1"),
        Some("gzip;q=0"),
        Some("gzip;q=0, identity;q=0"),
        Some("gzip;q=0.5, *;q=0"),
        Some("gzip;q=bogus"),
    ];

    fn with_offer(offer: Option<&str>) -> HeaderMap {
        let mut headers = HeaderMap::new();
        if let Some(value) = offer {
            headers.append(header::ACCEPT_ENCODING, value.parse().expect("header"));
        }
        headers
    }

    #[test]
    fn negotiation_follows_the_accept_encoding_rules() {
        let expected = [
            (None, true),
            (Some("gzip"), true),
            (Some("x-gzip"), true),
            (Some("zstd, gzip"), true),
            // A coding we do not produce leaves identity available.
            (Some("br"), true),
            // …but not when the header refused identity as well.
            (Some("br, identity;q=0"), false),
            (Some("identity;q=0"), false),
            (Some("*;q=0"), false),
            (Some("*;q=0, identity;q=1"), true),
            (Some("gzip;q=0"), true),
            (Some("gzip;q=0, identity;q=0"), false),
            (Some("gzip;q=0.5, *;q=0"), true),
            // A malformed q-value drops its coding rather than the request.
            (Some("gzip;q=bogus"), true),
        ];
        for (offer, want) in expected {
            assert_eq!(satisfied(&with_offer(offer)), want, "{offer:?}");
        }
    }

    #[test]
    fn q_values_parse_like_the_rfc() {
        assert_eq!(q_value("q=0"), Some(0));
        assert_eq!(q_value("q=1"), Some(1000));
        assert_eq!(q_value("Q=0.5"), Some(500));
        assert_eq!(q_value("q=1.000"), Some(1000));
        assert_eq!(q_value("q=1."), Some(1000));
        assert_eq!(q_value("q=1.001"), None);
        assert_eq!(q_value("q=0.0001"), None);
        assert_eq!(q_value("q=2"), None);
        assert_eq!(q_value("q=0.5x"), None);
        assert_eq!(q_value("level=1"), None);
    }

    /// The invariant the guard exists for: a `406` a client can see is
    /// answered before the handler runs, so nothing is written behind it. The
    /// compressor is mounted inside the guard, so a disagreement between the
    /// two would show up here as a 406 with the handler already called.
    #[tokio::test]
    async fn refuses_before_the_handler_and_agrees_with_the_compressor() {
        for offer in OFFERS {
            let calls = Arc::new(AtomicUsize::new(0));
            let counted = calls.clone();
            let app = Router::new()
                .route(
                    "/write",
                    get(move || {
                        let counted = counted.clone();
                        async move {
                            counted.fetch_add(1, Ordering::SeqCst);
                            "x".repeat(4096)
                        }
                    }),
                )
                .layer(crate::routes::compression_layer())
                .layer(middleware::from_fn(guard));

            let mut request = Request::builder().uri("/write");
            if let Some(value) = offer {
                request = request.header(header::ACCEPT_ENCODING, value);
            }
            let response = app
                .oneshot(request.body(Body::empty()).expect("request"))
                .await
                .expect("response");
            let status = response.status();
            let body = response
                .into_body()
                .collect()
                .await
                .expect("body")
                .to_bytes();
            let called = calls.load(Ordering::SeqCst);

            if status == StatusCode::NOT_ACCEPTABLE {
                assert_eq!(called, 0, "{offer:?}: 406 after the handler ran");
                let body: serde_json::Value =
                    serde_json::from_slice(&body).expect("typed envelope");
                assert_eq!(body["error"]["reason"], "not_acceptable", "{offer:?}");
            } else {
                assert_eq!(status, StatusCode::OK, "{offer:?}");
                assert_eq!(called, 1, "{offer:?}");
            }
        }
    }
}
