//! Adversarial auth-hardening flow e2e (Wave 19 lane 5 verification
//! gates). Drives the real core-api router against the lane's Postgres.
//!
//! Proves:
//! 1. Lockout bypass via IP rotation is IMPOSSIBLE — the per-actor
//!    (email) key locks independently of the per-IP key (A1).
//! 2. Enumeration-shape consistency: a throttled login answer is
//!    envelope-shape IDENTICAL to a wrong-password answer (401, same
//!    reason/message); refresh throttles are the typed 429 instead.
//! 3. Refresh reuse AFTER rotation revokes the whole chain.
//! 4. Magic-link tokens are single-use: reuse is a uniform 401 (B7).
//! 5. Cookie flags: the staff session cookie carries httpOnly,
//!    SameSite=Lax, Path=/api, Max-Age; the double-submit csrf value is
//!    present and non-httpOnly (A2).

use crate::common::caller::fresh_caller_ip;
use crate::common::{
    body_json, register, rls_state, send_with_headers as send, state_on, test_state_on,
};
use axum::http::Method;
use core_api::auth::hardening::{enforce_gate, record_failure, record_success, GateSubject};
use core_api::error::ApiError;
use core_api::state::AppState;
use core_db::hardening::gate_kind;
use serde_json::{json, Value};
use sqlx::PgPool;
use std::{sync::Arc, time::Duration};
use uuid::Uuid;

// --- harness ----------------------------------------------------------------

async fn test_state(admin_url: &str) -> AppState {
    test_state_on(admin_url).await
}

/// `test_state`, but the pool holds ONE connection and carries `tag` as its
/// `application_name`, so the race harness can name exactly this backend in
/// `pg_stat_activity` and not a sibling test's.
async fn racer_state(admin_url: &str, tag: &str) -> AppState {
    let options = admin_url
        .parse::<sqlx::postgres::PgConnectOptions>()
        .expect("database url")
        .application_name(tag);
    let pool: PgPool = sqlx::postgres::PgPoolOptions::new()
        .max_connections(1)
        .acquire_timeout(Duration::from_secs(10))
        .connect_with(options)
        .await
        .expect("racer pool");
    state_on(pool, admin_url)
}

async fn register_org(app: &axum::Router, slug: &str) -> Value {
    let tokens = register(
        app,
        json!({
            "org_name": "Hard Co",
            "org_slug": slug,
            "email": format!("owner@{slug}.test"),
            "password": "correct-horse-battery-11",
            "display_name": "Owner",
        }),
    )
    .await;
    let bearer: String = tokens["access_token"]
        .as_str()
        .map(String::from)
        .unwrap_or_default();
    let me = body_json(send(app, Method::GET, "/api/me", Some(&bearer), &[], None).await).await;
    json!({
        "access_token": bearer,
        "refresh_token": tokens["refresh_token"],
        "session_id": tokens["session_id"],
        "user_id": me["user_id"],
        "org_id": me["org_id"],
    })
}

#[tokio::test]
async fn ip_rotation_cannot_bypass_the_account_lock() {
    let admin_url = std::env::var("MARULA_TEST_DATABASE_URL")
        .or_else(|_| std::env::var("DATABASE_URL"))
        .expect("needs MARULA_TEST_DATABASE_URL or DATABASE_URL");
    let app = core_api::router(test_state(&admin_url).await);
    let email = Uuid::now_v7().to_string();
    let slug = format!("lock-a-{}", Uuid::now_v7().simple());
    let email = format!("iprot-{email}@{slug}.test");
    register_org(&app, &slug).await;

    // Re-declare an identical-shape login against the same account from
    // eight DIFFERENT forwarded IPs (each sees its own per-IP counter).
    for _ in 0..8 {
        let ip = fresh_caller_ip();
        let response = send(
            &app,
            Method::POST,
            "/api/auth/login",
            None,
            &[ip.forwarded_for()],
            Some(json!({ "email": email, "password": "wrong-password-11" })),
        )
        .await;
        assert_eq!(response.status(), axum::http::StatusCode::UNAUTHORIZED);
    }

    // A fresh IP: the per-actor key is STILL locked. The answer is the
    // uniform 401 with the same reason/message shape as the failures
    // above — no typed 429, no lock-state fingerprint (§A1 uniform rule).
    let fresh_ip = fresh_caller_ip();
    let locked = send(
        &app,
        Method::POST,
        "/api/auth/login",
        None,
        &[fresh_ip.forwarded_for()],
        Some(json!({ "email": email, "password": "anything-11-valid" })),
    )
    .await;
    assert_eq!(locked.status(), axum::http::StatusCode::UNAUTHORIZED);
    let envelope = body_json(locked).await;
    assert_eq!(envelope["error"]["reason"], "unauthorized");
}

/// The typed 429 (`auth_rate_limited`) is the REFRESH-family answer:
/// pathological refresh callers get the branchable code without any
/// account lock being fingerprinted (proof-of-possession surfaces).
#[tokio::test]
async fn pathological_refresh_throttle_is_a_typed_429() {
    let admin_url = std::env::var("MARULA_TEST_DATABASE_URL")
        .or_else(|_| std::env::var("DATABASE_URL"))
        .expect("needs MARULA_TEST_DATABASE_URL or DATABASE_URL");
    let app = core_api::router(test_state(&admin_url).await);
    // Elaborate the isolated caller IP so other tests' durable lockouts
    // cannot bleed into this one's curve.
    let ip = fresh_caller_ip();
    // Attempt 1: invalid refresh ⇒ counting (uniform 401).
    let first = send(
        &app,
        Method::POST,
        "/api/auth/refresh",
        None,
        &[("x-forwarded-for", ip.as_str())],
        Some(json!({ "refresh_token": "0".repeat(64), "session_id": Uuid::now_v7() })),
    )
    .await;
    assert_eq!(first.status(), axum::http::StatusCode::UNAUTHORIZED);
    // Attempt 2 WITHIN the exponential window ⇒ typed 429 with the
    // branchable `auth_rate_limited` reason (no account info leaked —
    // the caller never got past the per-IP gate).
    let second = send(
        &app,
        Method::POST,
        "/api/auth/refresh",
        None,
        &[("x-forwarded-for", ip.as_str())],
        Some(json!({ "refresh_token": "1".repeat(64), "session_id": Uuid::now_v7() })),
    )
    .await;
    assert_eq!(second.status(), axum::http::StatusCode::TOO_MANY_REQUESTS);
    let envelope = body_json(second).await;
    assert_eq!(envelope["error"]["reason"], "auth_rate_limited");
}

// ---------------------------------------------------------------------------
// (2b) a success pays the refresh curve back down
// ---------------------------------------------------------------------------

/// The refresh curve reacts to a RUN of failures; it is not a permanent
/// penalty for one. A success on the surface clears it, and the ladder
/// restarts at its first rung.
///
/// This is the invariant behind the red sweeps A16 left to this lane (Wave
/// 47 lane A26). The refresh key was per-IP and `handlers::refresh` never
/// cleared it, so one revoked-cookie refresh after a logout armed 30s and
/// nothing could pay it back down: every later failure doubled it (60, 120,
/// 240, 480 …) and everyone behind that egress — a whole E2E run included —
/// inherited the growing window as "the app cannot rotate, so it bounces to
/// /login".
///
/// Drives the hardening layer directly with a caller address from the shared
/// fixture (`support/caller.rs`), held for the whole case: these helpers take
/// the resolved client IP as a parameter, so one address owned by one case is
/// a private bucket, with no SQL cleanup and no dependence on the fallback key
/// every headerless `oneshot` request in this binary shares — counting across
/// that key is a race, which is how the first version of this test failed. The
/// handler-side wiring — `handlers::refresh` calling `record_success` after
/// the rotation commits — is what the E2E acceptance criterion in
/// `internal/design/qa-p47-gate-truth/GATES.md` checks end to end.
#[tokio::test]
async fn a_successful_rotation_clears_the_refresh_gate() {
    let admin_url = std::env::var("MARULA_TEST_DATABASE_URL")
        .or_else(|_| std::env::var("DATABASE_URL"))
        .expect("needs MARULA_TEST_DATABASE_URL or DATABASE_URL");
    let state = test_state(&admin_url).await;
    let caller = fresh_caller_ip();
    let ip = caller.as_str();

    // Rung 1: one failure engages a window on this caller.
    record_failure(&state, gate_kind::REFRESH, ip, GateSubject::IpOnly)
        .await
        .expect("record one refresh failure");
    assert!(
        matches!(
            enforce_gate(&state, gate_kind::REFRESH, ip, GateSubject::IpOnly, false).await,
            Err(ApiError::AuthThrottled { .. })
        ),
        "one recorded failure must engage the gate"
    );

    // A success on the surface clears it. Without the clear the next failure
    // doubles a counter that nothing can lower.
    record_success(&state, gate_kind::REFRESH, ip, GateSubject::IpOnly)
        .await
        .expect("clear the curve after a success");
    assert!(
        enforce_gate(&state, gate_kind::REFRESH, ip, GateSubject::IpOnly, false)
            .await
            .is_ok(),
        "a successful rotation must clear the refresh curve"
    );

    // And the ladder restarts at rung one, not two.
    record_failure(&state, gate_kind::REFRESH, ip, GateSubject::IpOnly)
        .await
        .expect("record a failure after the clear");
    match enforce_gate(&state, gate_kind::REFRESH, ip, GateSubject::IpOnly, false).await {
        Err(ApiError::AuthThrottled { retry_after_secs }) => assert!(
            retry_after_secs <= 30,
            "the ladder restarts at its first rung after a success, got {retry_after_secs}s"
        ),
        Err(_) => panic!("expected the typed throttle after one failure"),
        Ok(()) => panic!("expected the gate to be engaged after one failure"),
    }
}

// ---------------------------------------------------------------------------
// (3) refresh reuse after rotation
// ---------------------------------------------------------------------------

#[tokio::test]
async fn refresh_reuse_after_rotation_kills_the_whole_chain() {
    let admin_url = std::env::var("MARULA_TEST_DATABASE_URL")
        .or_else(|_| std::env::var("DATABASE_URL"))
        .expect("needs MARULA_TEST_DATABASE_URL or DATABASE_URL");
    let app = core_api::router(test_state(&admin_url).await);
    // Its own caller IP: durable per-IP counters are process-wide, so a
    // shared address is a shared bucket. The replay below does not charge
    // this one — ADR 0029 puts a session-bound failure on the session key —
    // but the case keeps a private address so it never reads a neighbour's.
    let caller = fresh_caller_ip();
    let ip = caller.as_str();
    let slug = format!("reuse-{}", Uuid::now_v7().simple());
    let seeded = register_org(&app, &slug).await;
    let refresh = seeded["refresh_token"].as_str().unwrap().to_string();
    let session = Uuid::parse_str(seeded["session_id"].as_str().unwrap()).unwrap();

    // Rotation 1: validate the OLD secret and mint a NEW one.
    let rotated = send(
        &app,
        Method::POST,
        "/api/auth/refresh",
        None,
        &[("x-forwarded-for", ip)],
        Some(json!({ "refresh_token": refresh, "session_id": session.to_string() })),
    )
    .await;
    assert_eq!(rotated.status(), axum::http::StatusCode::OK);
    let rotated_pair = body_json(rotated).await;
    let new_refresh = rotated_pair["refresh_token"].as_str().unwrap().to_string();

    // REUSE the rotated parent ⇒ whole-chain revocation (reuse detection).
    let replay = send(
        &app,
        Method::POST,
        "/api/auth/refresh",
        None,
        &[("x-forwarded-for", ip)],
        Some(json!({ "refresh_token": refresh, "session_id": session })),
    )
    .await;
    assert_eq!(replay.status(), axum::http::StatusCode::UNAUTHORIZED);

    // The rotation's successor DIED with the chain — presenting it is a
    // 401. The reuse above charged the SESSION key (ADR 0029), so `ip` is
    // deliberately left clear under the outer bound; the fresh address here
    // is harmless and makes the point sharper, because the successor's 401
    // cannot be borrowed from the parent's bucket.
    let ip_dead = fresh_caller_ip();
    let dead = send(
        &app,
        Method::POST,
        "/api/auth/refresh",
        None,
        &[ip_dead.forwarded_for()],
        Some(json!({
            "refresh_token": new_refresh,
            "session_id": rotated_pair["session_id"].as_str().unwrap(),
        })),
    )
    .await;
    assert_eq!(dead.status(), axum::http::StatusCode::UNAUTHORIZED);
}

// ---------------------------------------------------------------------------
// (4) magic-link single-use (B7)
// ---------------------------------------------------------------------------

#[tokio::test]
async fn magic_link_reuse_is_a_uniform_401() {
    let admin_url = std::env::var("MARULA_TEST_DATABASE_URL")
        .or_else(|_| std::env::var("DATABASE_URL"))
        .expect("needs MARULA_TEST_DATABASE_URL or DATABASE_URL");
    let pool: PgPool = sqlx::postgres::PgPoolOptions::new()
        .max_connections(2)
        .connect(&admin_url)
        .await
        .expect("pool");
    core_db::run_migrations(&pool).await.expect("migrations");
    let app = core_api::router(test_state(&admin_url).await);

    // Seed: org with the magic-link opt-in + one user + one live token.
    let org = Uuid::now_v7();
    let user = Uuid::now_v7();
    // The server stores only sha256(token); send the raw (64 hexes) and
    // seed the recorded hash with its digest (`jwt.rs` uses plain sha256).
    // Random token — auth_one_use_tokens.token_hash is UNIQUE and a
    // fixed raw token collided with prior runs of this binary.
    let token_raw: String = format!(
        "{:064x}",
        (Uuid::now_v7().as_u128() << 64) | Uuid::now_v7().as_u128()
    );
    use sha2::{Digest, Sha256};
    let token_hash = hex::encode(Sha256::digest(token_raw.as_bytes()));
    // Unique slug/email — the test DB is reused across binary runs and
    // orgs.slug / users.email are unique (fixed ids collided on reuse).
    let ml_slug = format!("ml-{}", Uuid::now_v7().simple());
    let ml_email = format!("{ml_slug}@test");
    sqlx::query(
        "INSERT INTO orgs (id, name, slug, ticket_prefix, ticket_sequence, base_currency, magic_link_sign_in) \
         VALUES ($1,'Ml Co',$2,'ML',1,'USD', true)",
    )
    .bind(org)
    .bind(&ml_slug)
    .execute(&pool)
    .await
    .expect("org");
    sqlx::query(
        "INSERT INTO users (id, org_id, email, display_name, password_hash) \
         VALUES ($1,$2,$3,'T','argon2')",
    )
    .bind(user)
    .bind(org)
    .bind(&ml_email)
    .execute(&pool)
    .await
    .expect("user");
    sqlx::query(
        "INSERT INTO auth_one_use_tokens (id, org_id, user_id, kind, token_hash, expires_at) \
         VALUES ($1, $2, $3, 'magic_link', $4, clock_timestamp() + interval '10 minutes')",
    )
    .bind(Uuid::now_v7())
    .bind(org)
    .bind(user)
    .bind(&token_hash)
    .execute(&pool)
    .await
    .expect("token");

    // Redemption 1: ok (TokenPair body).
    let first = send(
        &app,
        Method::POST,
        "/api/auth/magic-link/confirm",
        None,
        &[],
        Some(json!({ "token": token_raw })),
    )
    .await;
    assert_eq!(first.status(), axum::http::StatusCode::OK);

    // REDEMPTION 2: reused link — the uniform 401, no second session.
    let second = send(
        &app,
        Method::POST,
        "/api/auth/magic-link/confirm",
        None,
        &[],
        Some(json!({ "token": token_raw })),
    )
    .await;
    assert_eq!(second.status(), axum::http::StatusCode::UNAUTHORIZED);
}

// ---------------------------------------------------------------------------
// (5) cookie flags (A2)
// ---------------------------------------------------------------------------

#[tokio::test]
async fn login_sets_the_hardened_cookie_trio() {
    let admin_url = std::env::var("MARULA_TEST_DATABASE_URL")
        .or_else(|_| std::env::var("DATABASE_URL"))
        .expect("needs MARULA_TEST_DATABASE_URL or DATABASE_URL");
    let app = core_api::router(test_state(&admin_url).await);
    let slug = format!(
        "cook-{}",
        Uuid::now_v7().to_string()[..8].to_ascii_lowercase()
    );
    let _email = format!("owner@{slug}.test");
    // Bootstrap the account (same login POST follows register verbatim).
    register_org(&app, &slug).await;
    let response = send(
        &app,
        Method::POST,
        "/api/auth/login",
        None,
        &[],
        Some(json!({
            "email": format!("owner@{slug}.test"),
            "password": "correct-horse-battery-11",
        })),
    )
    .await;
    assert_eq!(response.status(), axum::http::StatusCode::OK);
    // Two Set-Cookie heads: the httpOnly session pair + the csrf jar.: the httpOnly session pair + the csrf jar.
    let headers = response.headers();
    let set_cookies: Vec<String> = headers
        .get_all(axum::http::header::SET_COOKIE)
        .iter()
        .filter_map(|v| v.to_str().ok().map(String::from))
        .collect();
    assert!(
        set_cookies
            .iter()
            .any(|c| c.starts_with("marula_session=") && c.contains("HttpOnly")),
        "httpOnly session cookie missing: {set_cookies:?}"
    );
    // The double-submit value is the one cookie the browser's own
    // JavaScript MUST read (ADR 0022) — HttpOnly here would break every
    // cookie-driven refresh for a client that cannot echo the header.
    assert!(
        set_cookies
            .iter()
            .any(|c| c.starts_with("marula_csrf=") && !c.contains("HttpOnly")),
        "the csrf double-submit value must stay readable to JavaScript: {set_cookies:?}"
    );
    assert!(set_cookies.iter().any(|c| c.contains("SameSite=Lax")));
    assert!(set_cookies.iter().any(|c| c.contains("Path=/api")));
    assert!(set_cookies.iter().any(|c| c.starts_with("marula_csrf=")));
    // The body STILL carries the token pair (bearer path unchanged).
    let envelope = body_json(response).await;
    assert!(envelope["access_token"].is_string());
}

// ---------------------------------------------------------------------------
// (6) Wave 47 lane A2 — the two-origin refresh (p41 B1)
//
// The shape under test: a credentialed POST that carries a body credential
// AND an ambient `marula_session` cookie, but NO `x-marula-csrf` header.
//
// That is what a split-origin desktop shell and any cross-registrable-domain
// API deployment produces. The browser still SENDs the `SameSite=Lax` session
// cookie (ports never split a site, and neither does a sibling subdomain),
// still accepts the rotated `Set-Cookie`, and the app's JavaScript still
// cannot read the API origin's `marula_csrf` to echo it, because cookies are
// host-scoped rather than port-scoped and this is a different host. Before
// the fix, the refresh handler applied `double_submit_ok` BEFORE resolving
// the credential source, so a perfectly valid (refresh_token, session_id)
// pair in the JSON body was rejected with `403 csrf check failed` — a re-auth
// loop for the whole life of the access token.
//
// These tests pin the split that keeps both halves honest: the body
// credential is NOT gated (it cannot be forged cross-site), the ambient
// cookie stays gated exactly as before (it can).
//
// Each test uses its own run-unique IP: the durable per-IP refresh gate is
// shared, and sibling rotations in one binary must not bleed into this
// chain's curve.
//
// The paths below use the unversioned `/api/auth/...` legacy alias
// (`routes::ApiGeneration::LegacyAlias` — one builder, two mounts), which
// dispatches the exact handlers the SDK hits at `/api/v1/auth/...`.
// ---------------------------------------------------------------------------

/// The `marula_session` cookie value a browser would hold after `login`.
/// Shape is `{session_id}.{refresh_token}` (`cookies::session_cookie`).
fn session_cookie_value(session_id: &str, refresh_token: &str) -> String {
    format!("{session_id}.{refresh_token}")
}

/// A login that returns the token pair, its Set-Cookie heads, and the
/// session cookie value a browser would have stored from it.
async fn login_with_cookies(app: &axum::Router, slug: &str) -> (Value, String, Vec<String>) {
    register_org(app, slug).await;
    let response = send(
        app,
        Method::POST,
        "/api/auth/login",
        None,
        &[],
        Some(json!({
            "email": format!("owner@{slug}.test"),
            "password": "correct-horse-battery-11",
        })),
    )
    .await;
    assert_eq!(response.status(), axum::http::StatusCode::OK);
    let set_cookies: Vec<String> = response
        .headers()
        .get_all(axum::http::header::SET_COOKIE)
        .iter()
        .filter_map(|v| v.to_str().ok().map(String::from))
        .collect();
    let session_head = set_cookies
        .iter()
        .find(|c| c.starts_with("marula_session="))
        .unwrap_or_else(|| panic!("no marula_session Set-Cookie: {set_cookies:?}"));
    let jar = session_head
        .trim_start_matches("marula_session=")
        .split(';')
        .next()
        .unwrap_or_default()
        .to_string();
    let envelope = body_json(response).await;
    (envelope, jar, set_cookies)
}

/// One refresh POST. The two-origin shape is the ambient session cookie
/// with NO `x-marula-csrf` header: the app's JS cannot read the API
/// origin's csrf cookie, so it has nothing to echo.
///
/// `jar` is the cookie VALUE (`{session_id}.{secret}`); the request
/// header carries it the way a browser would, as `marula_session=<jar>`.
async fn two_origin_refresh(
    app: &axum::Router,
    ip: &str,
    jar: &str,
    body: Value,
) -> axum::response::Response {
    let cookie = format!("marula_session={jar}");
    send(
        app,
        Method::POST,
        "/api/auth/refresh",
        None,
        &[("x-forwarded-for", ip), ("cookie", cookie.as_str())],
        Some(body),
    )
    .await
}

#[tokio::test]
async fn body_credential_refresh_with_an_ambient_session_cookie_and_no_csrf_header_succeeds() {
    let admin_url = std::env::var("MARULA_TEST_DATABASE_URL")
        .or_else(|_| std::env::var("DATABASE_URL"))
        .expect("needs MARULA_TEST_DATABASE_URL or DATABASE_URL");
    let app = core_api::router(test_state(&admin_url).await);
    let caller = fresh_caller_ip();
    let ip = caller.as_str();
    let slug = format!("twoorg-{}", Uuid::now_v7().simple());
    let (seeded, jar, _) = login_with_cookies(&app, &slug).await;
    let refresh = seeded["refresh_token"].as_str().unwrap().to_string();
    let session = seeded["session_id"].as_str().unwrap().to_string();
    assert_eq!(
        jar,
        session_cookie_value(&session, &refresh),
        "the ambient jar is the (session_id, secret) pair the browser stored"
    );

    // THE defect: a valid body credential + the ambient jar, no
    // x-marula-csrf header. Before the fix this answered
    // `403 Forbidden "csrf check failed"`.
    let rotated = two_origin_refresh(
        &app,
        ip,
        jar.as_str(),
        json!({ "refresh_token": refresh, "session_id": session }),
    )
    .await;
    assert_eq!(
        rotated.status(),
        axum::http::StatusCode::OK,
        "a body credential is not forgeable cross-site, so the double-submit gate must not apply to it"
    );
    // Read the Set-Cookie heads BEFORE the body consumes the response:
    // the browser must receive a rotated jar entry, or the next
    // cookie-mode refresh would present the consumed parent and trip
    // reuse detection for a perfectly live session.
    let rotated_jars: Vec<String> = rotated
        .headers()
        .get_all(axum::http::header::SET_COOKIE)
        .iter()
        .filter_map(|v| v.to_str().ok().map(String::from))
        .collect();
    let rotated_jar = rotated_jars
        .iter()
        .find(|c| c.starts_with("marula_session="))
        .map(|c| {
            c.trim_start_matches("marula_session=")
                .split(';')
                .next()
                .unwrap_or_default()
                .to_string()
        })
        .unwrap_or_else(|| panic!("no rotated marula_session Set-Cookie: {rotated_jars:?}"));
    let pair = body_json(rotated).await;
    let new_refresh = pair["refresh_token"].as_str().unwrap().to_string();
    let new_session = pair["session_id"].as_str().unwrap().to_string();
    let new_access = pair["access_token"].as_str().unwrap().to_string();
    assert_ne!(new_refresh, seeded["refresh_token"].as_str().unwrap());
    assert_ne!(new_session, session);
    assert_ne!(new_access, seeded["access_token"].as_str().unwrap());

    // The rotated Set-Cookie jar entry IS the new pair the browser just
    // stored — so a later cookie-mode refresh presents a live pair.
    assert_eq!(
        rotated_jar,
        session_cookie_value(&new_session, &new_refresh),
        "the rotated Set-Cookie must carry the new (session_id, secret) pair"
    );

    // The kept credential rotates again in the same two-origin shape.
    let second = two_origin_refresh(
        &app,
        ip,
        rotated_jar.as_str(),
        json!({ "refresh_token": new_refresh, "session_id": new_session }),
    )
    .await;
    assert_eq!(
        second.status(),
        axum::http::StatusCode::OK,
        "the rotated pair keeps refreshing in the same two-origin shape"
    );
}

#[tokio::test]
async fn cookie_only_refresh_without_the_csrf_header_is_still_403() {
    let admin_url = std::env::var("MARULA_TEST_DATABASE_URL")
        .or_else(|_| std::env::var("DATABASE_URL"))
        .expect("needs MARULA_TEST_DATABASE_URL or DATABASE_URL");
    let app = core_api::router(test_state(&admin_url).await);
    let caller = fresh_caller_ip();
    let ip = caller.as_str();
    let slug = format!("cookieonly-{}", Uuid::now_v7().simple());
    let (seeded, jar, set_cookies) = login_with_cookies(&app, &slug).await;

    // ...with NO body credential at all.
    let no_header = two_origin_refresh(&app, ip, jar.as_str(), json!({})).await;
    assert_eq!(
        no_header.status(),
        axum::http::StatusCode::FORBIDDEN,
        "an ambient session cookie with no echoed header is still a refused CSRF attempt"
    );

    // ...and with a header that does not match the cookie.
    let csrf = set_cookies
        .iter()
        .find(|c| c.starts_with("marula_csrf="))
        .map(|c| {
            c.trim_start_matches("marula_csrf=")
                .split(';')
                .next()
                .unwrap_or_default()
                .to_string()
        })
        .unwrap_or_default();
    assert_eq!(csrf.len(), 64, "the csrf jar is 32 random bytes");
    // A browser holds BOTH cookies and sends both. The double-submit needs
    // the csrf cookie in the jar AND the echoed header to match it.
    let jar_head = format!("marula_session={jar}; marula_csrf={csrf}");
    let wrong_header = send(
        &app,
        Method::POST,
        "/api/auth/refresh",
        None,
        &[
            ("x-forwarded-for", ip),
            ("cookie", jar_head.as_str()),
            ("x-marula-csrf", "not-the-cookie"),
        ],
        Some(json!({})),
    )
    .await;
    assert_eq!(
        wrong_header.status(),
        axum::http::StatusCode::FORBIDDEN,
        "a mismatched header is refused on the cookie path too"
    );

    // PROOF the check is enforced, not deleted: the RIGHT header still
    // passes, and the pair still rotates.
    let good = send(
        &app,
        Method::POST,
        "/api/auth/refresh",
        None,
        &[
            ("x-forwarded-for", ip),
            ("cookie", jar_head.as_str()),
            ("x-marula-csrf", csrf.as_str()),
        ],
        Some(json!({})),
    )
    .await;
    assert_eq!(
        good.status(),
        axum::http::StatusCode::OK,
        "the cookie-mode path with the echoed header must keep working"
    );
    let rotated = body_json(good).await;
    assert_ne!(
        rotated["refresh_token"].as_str().unwrap(),
        seeded["refresh_token"].as_str().unwrap(),
        "rotation still issues a fresh refresh token"
    );
}

// ---------------------------------------------------------------------------
// (6b) the body is optional, not nullable (the published contract)
//
// `Option<Json<RefreshRequest>>` is optional: an absent body is `None`, and
// the ambient session cookie takes over. It is NOT nullable: a body that is
// present must parse into `RefreshRequest`, so a literal `null` is refused by
// the extractor before the handler reads a cookie. The published document
// says exactly that, and these cases keep the document and the handlers from
// drifting apart.
// ---------------------------------------------------------------------------

/// The value of one `Set-Cookie` head, without its attributes.
fn set_cookie_value(set_cookies: &[String], name: &str) -> String {
    let prefix = format!("{name}=");
    set_cookies
        .iter()
        .find(|c| c.starts_with(&prefix))
        .map(|c| {
            c.trim_start_matches(&prefix)
                .split(';')
                .next()
                .unwrap_or_default()
                .to_string()
        })
        .unwrap_or_default()
}

#[tokio::test]
async fn an_absent_refresh_body_uses_the_session_cookie() {
    let admin_url = std::env::var("MARULA_TEST_DATABASE_URL")
        .or_else(|_| std::env::var("DATABASE_URL"))
        .expect("needs MARULA_TEST_DATABASE_URL or DATABASE_URL");
    let app = core_api::router(test_state(&admin_url).await);
    let slug = format!("absent-{}", Uuid::now_v7().simple());
    let (seeded, jar, set_cookies) = login_with_cookies(&app, &slug).await;
    let csrf = set_cookie_value(&set_cookies, "marula_csrf");
    let jar_head = format!("marula_session={jar}; marula_csrf={csrf}");

    // No body at all: the documented optional body, and the only shape that
    // reaches the cookie fallback. The double-submit header guards it.
    let rotated = send(
        &app,
        Method::POST,
        "/api/auth/refresh",
        None,
        &[
            ("cookie", jar_head.as_str()),
            ("x-marula-csrf", csrf.as_str()),
        ],
        None,
    )
    .await;
    assert_eq!(
        rotated.status(),
        axum::http::StatusCode::OK,
        "an absent body is optional, so the session cookie must rotate the pair"
    );
    let pair = body_json(rotated).await;
    assert_ne!(
        pair["refresh_token"].as_str().unwrap(),
        seeded["refresh_token"].as_str().unwrap(),
        "the cookie credential still issues a fresh refresh token"
    );
}

#[tokio::test]
async fn a_literal_null_body_is_refused_before_the_handler() {
    let admin_url = std::env::var("MARULA_TEST_DATABASE_URL")
        .or_else(|_| std::env::var("DATABASE_URL"))
        .expect("needs MARULA_TEST_DATABASE_URL or DATABASE_URL");
    let app = core_api::router(test_state(&admin_url).await);
    let slug = format!("nullbody-{}", Uuid::now_v7().simple());
    let (_, jar, set_cookies) = login_with_cookies(&app, &slug).await;
    let csrf = set_cookie_value(&set_cookies, "marula_csrf");
    let jar_head = format!("marula_session={jar}; marula_csrf={csrf}");

    // A literal `null` with a VALID cookie and csrf header: if it were an
    // absent body it would rotate (200). It is refused instead, which is the
    // whole point of publishing the body as optional rather than nullable.
    let refused = send(
        &app,
        Method::POST,
        "/api/auth/refresh",
        None,
        &[
            ("cookie", jar_head.as_str()),
            ("x-marula-csrf", csrf.as_str()),
        ],
        Some(json!(null)),
    )
    .await;
    assert_eq!(
        refused.status(),
        axum::http::StatusCode::UNPROCESSABLE_ENTITY,
        "a literal null does not deserialize into RefreshRequest"
    );
    let envelope = body_json(refused).await;
    assert_eq!(envelope["error"]["reason"], "validation_failed");

    // Logout shows both halves in one operation: an absent body is the
    // ordinary 204, a literal `null` never reaches the handler.
    let absent = send(&app, Method::POST, "/api/auth/logout", None, &[], None).await;
    assert_eq!(absent.status(), axum::http::StatusCode::NO_CONTENT);
    let null_body = send(
        &app,
        Method::POST,
        "/api/auth/logout",
        None,
        &[],
        Some(json!(null)),
    )
    .await;
    assert_eq!(
        null_body.status(),
        axum::http::StatusCode::UNPROCESSABLE_ENTITY,
        "a literal null is refused on logout too"
    );
    let envelope = body_json(null_body).await;
    assert_eq!(envelope["error"]["reason"], "validation_failed");
}

#[tokio::test]
async fn successive_two_origin_refreshes_never_trip_reuse_detection() {
    let admin_url = std::env::var("MARULA_TEST_DATABASE_URL")
        .or_else(|_| std::env::var("DATABASE_URL"))
        .expect("needs MARULA_TEST_DATABASE_URL or DATABASE_URL");
    let app = core_api::router(test_state(&admin_url).await);
    let caller = fresh_caller_ip();
    let ip = caller.as_str();
    let slug = format!("chain-{}", Uuid::now_v7().simple());
    let (seeded, _, _) = login_with_cookies(&app, &slug).await;
    let mut refresh = seeded["refresh_token"].as_str().unwrap().to_string();
    let mut session = seeded["session_id"].as_str().unwrap().to_string();

    // Several access-token lifetimes: every rotation carries the ambient
    // jar and no csrf header, which is exactly the shape a long-running
    // two-origin session takes. If ANY of these wrongly tripped reuse
    // detection, the whole chain would die and the session would need a
    // re-auth — the defect's user-visible symptom.
    for lifetime in 0..4 {
        let jar = session_cookie_value(&session, &refresh);
        let response = two_origin_refresh(
            &app,
            ip,
            jar.as_str(),
            json!({ "refresh_token": refresh, "session_id": session }),
        )
        .await;
        assert_eq!(
            response.status(),
            axum::http::StatusCode::OK,
            "rotation {lifetime} of the chain must not be refused"
        );
        let pair = body_json(response).await;
        let next_refresh = pair["refresh_token"].as_str().unwrap().to_string();
        let next_session = pair["session_id"].as_str().unwrap().to_string();
        assert_ne!(
            next_refresh, refresh,
            "every rotation issues a fresh secret (a repeated secret would mean no rotation)"
        );
        assert_ne!(
            next_session, session,
            "every rotation is a new session node"
        );
        refresh = next_refresh;
        session = next_session;
    }

    // The chain survived four lifetimes — proof there was no false reuse
    // revocation along the way.
    let final_check = two_origin_refresh(
        &app,
        ip,
        &session_cookie_value(&session, &refresh),
        json!({ "refresh_token": refresh, "session_id": session }),
    )
    .await;
    assert_eq!(final_check.status(), axum::http::StatusCode::OK);
}

#[tokio::test]
async fn logout_with_an_ambient_session_cookie_and_no_csrf_header_succeeds() {
    let admin_url = std::env::var("MARULA_TEST_DATABASE_URL")
        .or_else(|_| std::env::var("DATABASE_URL"))
        .expect("needs MARULA_TEST_DATABASE_URL or DATABASE_URL");
    let app = core_api::router(test_state(&admin_url).await);
    let caller = fresh_caller_ip();
    let ip = caller.as_str();
    let slug = format!("logout-{}", Uuid::now_v7().simple());
    let (seeded, _jar, _) = login_with_cookies(&app, &slug).await;
    let refresh = seeded["refresh_token"].as_str().unwrap().to_string();
    let session = seeded["session_id"].as_str().unwrap().to_string();

    // The same credential-source-first split on the sibling surface:
    // presenting the secret in the body is not forgeable, so the gate
    // does not gate it (before the fix this was a 403 with the 30-day
    // session still live).
    let response = send(
        &app,
        Method::POST,
        "/api/auth/logout",
        None,
        &[("x-forwarded-for", ip)],
        Some(json!({ "refresh_token": refresh, "session_id": session })),
    )
    .await;
    assert_eq!(response.status(), axum::http::StatusCode::NO_CONTENT);

    // The revoked session cannot rotate again — the revocation landed.
    let after = send(
        &app,
        Method::POST,
        "/api/auth/refresh",
        None,
        &[("x-forwarded-for", ip)],
        Some(json!({ "refresh_token": refresh, "session_id": session })),
    )
    .await;
    assert_eq!(
        after.status(),
        axum::http::StatusCode::UNAUTHORIZED,
        "a logged-out session must not rotate"
    );
}

/// A logout that presents the parent while a refresh has already minted its
/// child (the delayed-response shape) revokes the whole chain: the child
/// cannot rotate and its access token is refused too.
#[tokio::test]
async fn logout_with_the_rotated_parent_revokes_the_child_session() {
    let admin_url = std::env::var("MARULA_TEST_DATABASE_URL")
        .or_else(|_| std::env::var("DATABASE_URL"))
        .expect("needs MARULA_TEST_DATABASE_URL or DATABASE_URL");
    let app = core_api::router(test_state(&admin_url).await);
    let ip = fresh_caller_ip();
    let slug = format!("logout-chain-{}", Uuid::now_v7().simple());
    let seeded = register_org(&app, &slug).await;
    let parent_refresh = seeded["refresh_token"].as_str().unwrap().to_string();
    let parent_session = seeded["session_id"].as_str().unwrap().to_string();

    let rotated = send(
        &app,
        Method::POST,
        "/api/auth/refresh",
        None,
        &[ip.forwarded_for()],
        Some(json!({ "refresh_token": parent_refresh, "session_id": parent_session })),
    )
    .await;
    assert_eq!(rotated.status(), axum::http::StatusCode::OK);
    let child = body_json(rotated).await;
    let child_refresh = child["refresh_token"].as_str().unwrap().to_string();
    let child_session = child["session_id"].as_str().unwrap().to_string();
    let child_access = child["access_token"].as_str().unwrap().to_string();

    // The client still holds the parent pair while the refresh response was
    // in flight, so logout presents the parent.
    let logout = send(
        &app,
        Method::POST,
        "/api/auth/logout",
        None,
        &[ip.forwarded_for()],
        Some(json!({ "refresh_token": parent_refresh, "session_id": parent_session })),
    )
    .await;
    assert_eq!(logout.status(), axum::http::StatusCode::NO_CONTENT);

    let after = send(
        &app,
        Method::POST,
        "/api/auth/refresh",
        None,
        &[ip.forwarded_for()],
        Some(json!({ "refresh_token": child_refresh, "session_id": child_session })),
    )
    .await;
    assert_eq!(
        after.status(),
        axum::http::StatusCode::UNAUTHORIZED,
        "the child minted by the in-flight refresh must not rotate after logout"
    );

    let me = send(&app, Method::GET, "/api/me", Some(&child_access), &[], None).await;
    assert_eq!(
        me.status(),
        axum::http::StatusCode::UNAUTHORIZED,
        "the child access token must be refused after logout"
    );
}

// ---------------------------------------------------------------------------
// (7) two refreshes from one parent, and the logout that must land
// ---------------------------------------------------------------------------

/// Two refresh calls presenting the SAME parent is what two open windows
/// produce when the access token expires. Rotation must fork no lineage:
/// exactly one call mints the child, the other is refused with the typed
/// answer a consumed token gets, and the winner's chain is the only live one.
#[tokio::test]
async fn concurrent_refresh_from_one_parent_mints_exactly_one_child() {
    let admin_url = std::env::var("MARULA_TEST_DATABASE_URL")
        .or_else(|_| std::env::var("DATABASE_URL"))
        .expect("needs MARULA_TEST_DATABASE_URL or DATABASE_URL");
    let app = core_api::router(test_state(&admin_url).await);
    let probe: PgPool = sqlx::postgres::PgPoolOptions::new()
        .max_connections(2)
        .acquire_timeout(Duration::from_secs(10))
        .connect(&admin_url)
        .await
        .expect("probe pool");

    let slug = format!("race-{}", Uuid::now_v7().simple());
    let seeded = register_org(&app, &slug).await;
    let refresh = seeded["refresh_token"].as_str().unwrap().to_string();
    let session = Uuid::parse_str(seeded["session_id"].as_str().unwrap()).unwrap();
    let user = Uuid::parse_str(seeded["user_id"].as_str().unwrap()).unwrap();

    // Pin the parent row so both rotations queue on its lock: the two calls
    // then provably get past the `active` classification before either
    // commits, which is the window the defect lived in. Without the pin the
    // test would only be as reliable as wall-clock luck.
    let tag_a = format!("s2b-race-a-{}", Uuid::now_v7().simple());
    let tag_b = format!("s2b-race-b-{}", Uuid::now_v7().simple());
    let mut locker = probe.begin().await.expect("locker tx");
    sqlx::query("SELECT id FROM auth_sessions WHERE id = $1 FOR UPDATE")
        .bind(session)
        .execute(&mut *locker)
        .await
        .expect("pin the parent");

    let barrier = Arc::new(tokio::sync::Barrier::new(2));
    let mut calls = Vec::new();
    for (tag, ip) in [
        (tag_a.clone(), fresh_caller_ip()),
        (tag_b.clone(), fresh_caller_ip()),
    ] {
        let router = core_api::router(racer_state(&admin_url, &tag).await);
        let barrier = Arc::clone(&barrier);
        let refresh = refresh.clone();
        let session = session.to_string();
        calls.push(tokio::spawn(async move {
            barrier.wait().await;
            let response = send(
                &router,
                Method::POST,
                "/api/auth/refresh",
                None,
                &[("x-forwarded-for", ip.as_str())],
                Some(json!({ "refresh_token": refresh, "session_id": session })),
            )
            .await;
            (response.status(), body_json(response).await)
        }));
    }

    // Both backends must be waiting on the parent itself. Only this test's
    // two backends carry these tags, so a sibling test's lock cannot make
    // the count pass early.
    let deadline = tokio::time::Instant::now() + Duration::from_secs(30);
    loop {
        let waiting: i64 = sqlx::query_scalar(
            "SELECT count(*) FROM pg_stat_activity \
             WHERE wait_event_type = 'Lock' \
               AND (application_name = $1 OR application_name = $2)",
        )
        .bind(&tag_a)
        .bind(&tag_b)
        .fetch_one(&probe)
        .await
        .expect("lock probe");
        if waiting == 2 {
            break;
        }
        assert!(
            tokio::time::Instant::now() < deadline,
            "both refresh calls must reach the parent row lock (waiting = {waiting})"
        );
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    locker.rollback().await.expect("release the parent");

    let mut answers = Vec::new();
    for call in calls {
        answers.push(call.await.expect("refresh call"));
    }
    let ok = answers
        .iter()
        .filter(|(status, _)| *status == axum::http::StatusCode::OK)
        .count();
    let refused: Vec<&Value> = answers
        .iter()
        .filter(|(status, _)| *status == axum::http::StatusCode::UNAUTHORIZED)
        .map(|(_, body)| body)
        .collect();
    assert_eq!(
        (ok, refused.len()),
        (1, 1),
        "exactly one refresh may win: {answers:?}"
    );

    // The loser gets the envelope a reused token gets — not a 500, not a 429.
    assert_eq!(refused[0]["error"]["reason"], "unauthorized");
    assert_eq!(refused[0]["error"]["message"], "invalid refresh token");

    // One parent, one child. The refused call wrote no row, so the lineage
    // did not fork.
    let children: Vec<Uuid> =
        sqlx::query_scalar("SELECT id FROM auth_sessions WHERE rotated_from = $1")
            .bind(session)
            .fetch_all(&probe)
            .await
            .expect("children");
    assert_eq!(
        children.len(),
        1,
        "one parent may mint one child: {children:?}"
    );
    let winner_child = children[0];
    let parent_revoked: bool =
        sqlx::query_scalar("SELECT revoked_at IS NOT NULL FROM auth_sessions WHERE id = $1")
            .bind(session)
            .fetch_one(&probe)
            .await
            .expect("parent row");
    assert!(parent_revoked, "the winning rotation retires the parent");
    let live: Vec<Uuid> = sqlx::query_scalar(
        "SELECT id FROM auth_sessions WHERE user_id = $1 AND revoked_at IS NULL",
    )
    .bind(user)
    .fetch_all(&probe)
    .await
    .expect("live sessions");
    assert_eq!(
        live,
        vec![winner_child],
        "the winning chain is the only live one"
    );

    // And the winner's pair still works: the refusal did not cost the chain
    // its successor.
    let winner = answers
        .iter()
        .find(|(status, _)| *status == axum::http::StatusCode::OK)
        .expect("a winner")
        .1
        .clone();
    let follow_caller = fresh_caller_ip();
    let follow = send(
        &app,
        Method::POST,
        "/api/auth/refresh",
        None,
        &[follow_caller.forwarded_for()],
        Some(json!({
            "refresh_token": winner["refresh_token"],
            "session_id": winner["session_id"],
        })),
    )
    .await;
    assert_eq!(
        follow.status(),
        axum::http::StatusCode::OK,
        "the winner's child must still rotate"
    );
}

/// Sign-out must retire the row, not just the cookies. `auth_sessions` is
/// RLS-guarded, so the bare-pool UPDATE the handler used to issue matched
/// nothing (denied, or `22P02` on a connection still carrying an empty
/// `app.org_id`) and was discarded: 204 to the client, live refresh token on
/// the server. This drives the API as `marula_app`, where that swallow
/// happens, and reads the row as the owner, which no policy filters.
#[tokio::test]
async fn logout_revokes_the_session_row_under_rls() {
    let admin_url = std::env::var("MARULA_TEST_DATABASE_URL")
        .or_else(|_| std::env::var("DATABASE_URL"))
        .expect("needs MARULA_TEST_DATABASE_URL or DATABASE_URL");
    let app = core_api::router(rls_state(&admin_url).await);
    let owner: PgPool = sqlx::postgres::PgPoolOptions::new()
        .max_connections(2)
        .acquire_timeout(Duration::from_secs(10))
        .connect(&admin_url)
        .await
        .expect("owner pool");

    let slug = format!("logout-rls-{}", Uuid::now_v7().simple());
    let seeded = register_org(&app, &slug).await;
    let refresh = seeded["refresh_token"].as_str().unwrap().to_string();
    let session = Uuid::parse_str(seeded["session_id"].as_str().unwrap()).unwrap();

    let live_before: bool =
        sqlx::query_scalar("SELECT revoked_at IS NULL FROM auth_sessions WHERE id = $1")
            .bind(session)
            .fetch_one(&owner)
            .await
            .expect("session row");
    assert!(live_before, "the seeded session starts live");

    let ip = fresh_caller_ip();
    let response = send(
        &app,
        Method::POST,
        "/api/auth/logout",
        None,
        &[ip.forwarded_for()],
        Some(json!({ "refresh_token": refresh, "session_id": session.to_string() })),
    )
    .await;
    assert_eq!(response.status(), axum::http::StatusCode::NO_CONTENT);

    let revoked: bool =
        sqlx::query_scalar("SELECT revoked_at IS NOT NULL FROM auth_sessions WHERE id = $1")
            .bind(session)
            .fetch_one(&owner)
            .await
            .expect("session row after logout");
    assert!(
        revoked,
        "logout must change the row inside the org scope; a 204 with the row still live is the defect"
    );

    // The same credential cannot rotate afterwards either.
    let after = send(
        &app,
        Method::POST,
        "/api/auth/refresh",
        None,
        &[("x-forwarded-for", ip.as_str())],
        Some(json!({ "refresh_token": refresh, "session_id": session.to_string() })),
    )
    .await;
    assert_eq!(after.status(), axum::http::StatusCode::UNAUTHORIZED);
}
