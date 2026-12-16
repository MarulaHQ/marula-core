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
//! The negotiation below is a port of the rules `tower-http` 0.7 applies
//! ([`content_encoding::Encoding::from_headers`]), not an approximation of
//! them, because the two must agree on every request: anything refused here
//! never reaches the compressor, and anything admitted here must not be
//! refused by it afterwards. Those two rules have sharp edges worth naming —
//! a q-value is lexed strictly (`q= 1` and `q=01` are malformed, not 1), and a
//! coding listed twice keeps its **first** offer when a wildcard is present
//! (tower-http's wildcard branch uses the first match; its no-wildcard branch
//! uses the maximum). The agreement test at the bottom drives one table of
//! offers through both the guard and the real compression layer, so a future
//! tower-http upgrade that changes either rule fails a test rather than
//! writing a row a client is told was not written.
//!
//! [`content_encoding::Encoding::from_headers`]: https://docs.rs/tower-http/0.7/tower_http/content_encoding/index.html

use axum::extract::Request;
use axum::http::{header, HeaderMap};
use axum::middleware::Next;
use axum::response::{IntoResponse, Response};

use crate::error::ApiError;

/// A `q=1` preference, in the thousandths `tower-http` uses.
const Q_FULL: u16 = 1000;

/// The codings this API can produce. `deflate` and `br` are not built, so a
/// header that offers only those offers nothing usable. Keep this list equal to
/// the `compression-*` features `tower-http` is built with in `Cargo.toml`: the
/// agreement test's `deflate`/`br`-only case fails if the two drift.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Coding {
    Identity,
    Gzip,
    Zstd,
}

impl Coding {
    /// Every coding a response can carry.
    const ALL: [Coding; 3] = [Coding::Identity, Coding::Gzip, Coding::Zstd];

    /// Map a coding token onto one this API produces, or `None` when the
    /// token names something else. Case-insensitive, as HTTP tokens are.
    fn parse(raw: &str) -> Option<Self> {
        if raw.eq_ignore_ascii_case("identity") {
            Some(Coding::Identity)
        } else if raw.eq_ignore_ascii_case("gzip") || raw.eq_ignore_ascii_case("x-gzip") {
            Some(Coding::Gzip)
        } else if raw.eq_ignore_ascii_case("zstd") {
            Some(Coding::Zstd)
        } else {
            None
        }
    }
}

/// One `coding;q=` pair from the header, in the order the header carried it.
#[derive(Clone, Copy)]
struct Offer {
    coding: Coding,
    q: u16,
}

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

/// Whether the compressor would find at least one coding to answer with.
fn satisfied(headers: &HeaderMap) -> bool {
    let offers = offers(headers);
    match wildcard(headers) {
        // Without a wildcard every coding is judged on its own offer, and
        // identity is available unless the header named it and refused it.
        None => {
            offers.iter().any(|offer| offer.q > 0)
                || !offers
                    .iter()
                    .any(|offer| offer.coding == Coding::Identity && offer.q == 0)
        }
        // With a wildcard, a coding the header names keeps its FIRST offer and
        // every other coding takes the wildcard's quality.
        Some(wildcard) => Coding::ALL.iter().any(|coding| {
            offers
                .iter()
                .find(|offer| offer.coding == *coding)
                .map_or(wildcard, |offer| offer.q)
                > 0
        }),
    }
}

/// Every usable `coding;q=` pair in header order. An entry naming a coding this
/// API does not produce, or carrying a malformed q-value, is dropped — which is
/// what `tower-http` does with it.
fn offers(headers: &HeaderMap) -> Vec<Offer> {
    let mut collected = Vec::new();
    for value in headers.get_all(header::ACCEPT_ENCODING) {
        let Ok(value) = value.to_str() else {
            continue;
        };
        for part in value.split(',') {
            let mut fields = part.splitn(2, ';');
            let Some(coding) = Coding::parse(fields.next().unwrap_or_default().trim()) else {
                continue;
            };
            let q = match fields.next() {
                Some(quality) => match q_value(quality.trim()) {
                    Some(q) => q,
                    None => continue,
                },
                None => Q_FULL,
            };
            collected.push(Offer { coding, q });
        }
    }
    collected
}

/// The first `*` offer's quality, or `None` when the header carries no
/// wildcard. A wildcard with a malformed q-value is skipped, as in
/// `tower-http`.
fn wildcard(headers: &HeaderMap) -> Option<u16> {
    for value in headers.get_all(header::ACCEPT_ENCODING) {
        let Ok(value) = value.to_str() else {
            continue;
        };
        for part in value.split(',') {
            let mut fields = part.splitn(2, ';');
            if fields.next().unwrap_or_default().trim() != "*" {
                continue;
            }
            match fields.next() {
                Some(quality) => {
                    if let Some(q) = q_value(quality.trim()) {
                        return Some(q);
                    }
                }
                None => return Some(Q_FULL),
            }
        }
    }
    None
}

/// Parse a `q=` parameter as thousandths, or `None` when it is malformed.
///
/// The lexical rules are `tower-http`'s: only `0` and `1` start a value, no
/// whitespace follows the `=` (the caller has already trimmed the parameter as
/// a whole), at most three fractional digits are read, and the result cannot
/// exceed one. `q=01`, `q= 1`, `q=1.001` and `q=0.0001` are all malformed, and
/// a malformed parameter drops its coding rather than failing the request.
fn q_value(raw: &str) -> Option<u16> {
    let mut chars = raw.chars();
    match chars.next() {
        Some('q' | 'Q') => {}
        _ => return None,
    }
    match chars.next() {
        Some('=') => {}
        _ => return None,
    }
    let mut value = match chars.next() {
        Some('0') => 0,
        Some('1') => Q_FULL,
        _ => return None,
    };
    match chars.next() {
        Some('.') => {}
        None => return Some(value),
        _ => return None,
    }
    let mut factor = 100u16;
    loop {
        match chars.next() {
            Some(digit @ '0'..='9') => {
                // A fourth fractional digit is a malformed q-value.
                if factor < 1 {
                    return None;
                }
                value += factor * u16::from(digit as u8 - b'0');
            }
            None => return (value <= Q_FULL).then_some(value),
            _ => return None,
        }
        factor /= 10;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::body::Body;
    use axum::body::Bytes;
    use axum::http::{Request, StatusCode};
    use axum::middleware;
    use axum::routing::get;
    use axum::Router;
    use http_body_util::BodyExt;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::sync::Arc;
    use tower::ServiceExt;

    /// The offers that decide acceptance, each with the verdict the compressor
    /// reaches for it. The cases include every rule the port has an opinion
    /// about: no header, a coding this API produces, a coding it does not
    /// (which leaves identity available), an explicit refusal of identity, a
    /// wildcard, a duplicate coding, and malformed q-values.
    const CASES: &[(Option<&str>, bool)] = &[
        (None, true),
        (Some("gzip"), true),
        (Some("x-gzip"), true),
        (Some("zstd, gzip"), true),
        // A coding we do not produce leaves identity available…
        (Some("br"), true),
        (Some("deflate"), true),
        // …but not when the header refused identity as well.
        (Some("br, identity;q=0"), false),
        (Some("deflate;q=1, br;q=1, identity;q=0"), false),
        (Some("identity;q=0"), false),
        (Some("*;q=0"), false),
        (Some("*;q=0, identity;q=1"), true),
        (Some("gzip;q=0"), true),
        (Some("gzip;q=0, identity;q=0"), false),
        (Some("gzip;q=0.5, *;q=0"), true),
        // The wildcard itself is enough when it allows something.
        (Some("*"), true),
        (Some("*, identity;q=0"), true),
        (Some("*;q=0.5"), true),
        // A malformed q-value drops its coding rather than the request.
        (Some("gzip;q=bogus"), true),
        (Some("gzip;q= 1, identity;q=0"), false),
        (Some("gzip;q=01, identity;q=0"), false),
        // Without a wildcard a duplicate coding keeps its best offer…
        (Some("gzip;q=0, gzip;q=1"), true),
        (Some("identity;q=0, identity;q=1"), true),
        // …while under a wildcard it keeps its first, which is what
        // `tower-http` selects and therefore what this guard must predict.
        (Some("*;q=0, gzip;q=0, gzip;q=1"), false),
        (Some("*;q=0, identity;q=0, identity;q=1"), false),
        (Some("*;q=0, zstd;q=0, zstd;q=1"), false),
        (Some("*;q=1, gzip;q=0"), true),
        // A wildcard with a malformed q-value does not disqualify a later one.
        (Some("gzip;q=0, identity;q=0, *;q=bad, *;q=1"), true),
    ];

    fn with_offer(offer: Option<&str>) -> HeaderMap {
        let mut headers = HeaderMap::new();
        if let Some(value) = offer {
            headers.append(header::ACCEPT_ENCODING, value.parse().expect("header"));
        }
        headers
    }

    /// Drive one offer through a router that counts handler calls, optionally
    /// with the guard mounted outside the production compression layer.
    async fn probe(offer: Option<&str>, guarded: bool) -> (StatusCode, usize, Bytes) {
        let calls = Arc::new(AtomicUsize::new(0));
        let counted = calls.clone();
        let app = Router::new().route(
            "/write",
            get(move || {
                let counted = counted.clone();
                async move {
                    counted.fetch_add(1, Ordering::SeqCst);
                    "x".repeat(4096)
                }
            }),
        );
        let app = app.layer(crate::routes::compression_layer());
        let app = if guarded {
            app.layer(middleware::from_fn(guard))
        } else {
            app
        };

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
        (status, calls.load(Ordering::SeqCst), body)
    }

    #[test]
    fn negotiation_follows_the_accept_encoding_rules() {
        for (offer, acceptable) in CASES {
            assert_eq!(
                satisfied(&with_offer(*offer)),
                *acceptable,
                "{offer:?}: guard verdict"
            );
        }
    }

    #[test]
    fn q_values_parse_like_the_rfc() {
        assert_eq!(q_value("q=0"), Some(0));
        assert_eq!(q_value("q=1"), Some(1000));
        assert_eq!(q_value("Q=0.5"), Some(500));
        assert_eq!(q_value("q=1.000"), Some(1000));
        assert_eq!(q_value("q=1."), Some(1000));
        assert_eq!(q_value("q=0.0"), Some(0));
        // Malformed: a fourth fraction digit, whitespace after `=`, and a
        // leading zero are the forms that made a laxer parser disagree with
        // the compressor.
        assert_eq!(q_value("q=1.001"), None);
        assert_eq!(q_value("q=0.0001"), None);
        assert_eq!(q_value("q= 1"), None);
        assert_eq!(q_value("q=01"), None);
        assert_eq!(q_value("q=2"), None);
        assert_eq!(q_value("q=0.5x"), None);
        assert_eq!(q_value("level=1"), None);
    }

    /// The invariant the guard exists for, in two halves. First the guard's
    /// verdict is the compressor's: for every case, the bare layer answers 406
    /// exactly when the guard refuses. Then a refusal the client can see is
    /// answered before the handler runs — where the bare layer, by contrast,
    /// has already written when it answers.
    #[tokio::test]
    async fn refuses_before_the_handler_and_agrees_with_the_compressor() {
        for (offer, acceptable) in CASES {
            let (bare_status, bare_calls, _) = probe(*offer, false).await;
            let (status, calls, body) = probe(*offer, true).await;

            assert_eq!(
                bare_status == StatusCode::NOT_ACCEPTABLE,
                !*acceptable,
                "{offer:?}: the compressor and the guard disagree"
            );

            if *acceptable {
                assert_eq!(status, StatusCode::OK, "{offer:?}");
                assert_eq!(calls, 1, "{offer:?}: the handler did not run");
                continue;
            }

            assert_eq!(
                bare_calls, 1,
                "{offer:?}: the bare layer should have called the handler"
            );
            assert_eq!(status, StatusCode::NOT_ACCEPTABLE, "{offer:?}");
            assert_eq!(calls, 0, "{offer:?}: 406 after the handler ran");
            let body: serde_json::Value = serde_json::from_slice(&body).expect("typed envelope");
            assert_eq!(body["error"]["reason"], "not_acceptable", "{offer:?}");
        }
    }
}
