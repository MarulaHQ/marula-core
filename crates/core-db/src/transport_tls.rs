//! The boot-time transport TLS gate.
//!
//! `MARULA_REQUIRE_TRANSPORT_TLS=1` makes a service refuse to start when one of
//! its Postgres URLs can complete in plaintext, its Valkey URL uses a
//! plaintext scheme, its S3 endpoint is not HTTPS when `MARULA_S3_SSL` is on,
//! its configured SMTP transport has `SMTP_TLS_MODE=none`, or an internal HTTP
//! URL uses `http://` while `MARULA_HTTP_TLS` is on. The URL (and SMTP mode)
//! is the deployment's claim; this check reads it the way the client will, and
//! names the variable and the host without the credential, so a refusal is
//! actionable rather than a handshake error from inside the pool or a silent
//! plaintext send.
//!
//! Non-purpose: this is not the enforcement. Postgres refuses a plaintext
//! client through `hostssl` in `pg_hba.conf`, PgBouncer refuses one through
//! `client_tls_sslmode = require`, and Valkey will refuse one once `port 0`
//! lands. This check closes the downgrade hole: `sslmode` absent means `prefer`,
//! which uses TLS when the server offers it and falls back silently when it
//! does not. An operator who loses the parameter would otherwise read "we
//! enabled TLS" from a file while the connection can fall back to the clear.

use sqlx::postgres::PgConnectOptions;
use std::str::FromStr;

/// The environment variable that turns the gate on.
pub const REQUIRE_ENV: &str = "MARULA_REQUIRE_TRANSPORT_TLS";

/// The switch that governs the internal HTTP seams. Read beside the shared
/// flag so an install that predates the HTTP seam (flag on from the database
/// and cache phase, switch absent, plaintext URLs still live) keeps booting
/// until its own upgrade turns the seam on.
pub const HTTP_TLS_SWITCH_ENV: &str = "MARULA_HTTP_TLS";

/// The switch that governs S3 transport TLS. Read beside the shared flag so an
/// install that predates the S3 terminator (flag on from the database and
/// cache phase, switch absent, plaintext endpoint still live) keeps booting
/// until its upgrade turns the switch on.
pub const S3_TLS_SWITCH_ENV: &str = "MARULA_S3_SSL";

/// The encrypted modes libpq and sqlx understand.
///
/// `require` encrypts without checking the peer's name, and `verify-ca` checks
/// the chain without the name. Both are encrypted; the shipped URLs use
/// `verify-full`, which is the only mode that also refuses an impostor naming
/// another host. The gate's job is narrower than the shipped default: refuse
/// the modes that can complete in plaintext.
const ENCRYPTED_MODES: &[&str] = &["require", "verify-ca", "verify-full"];

/// Modes that can send a row or a password in the clear.
const PLAINTEXT_MODES: &[&str] = &["disable", "allow", "prefer"];

/// The query keys sqlx maps to the SSL mode. `ssl-mode` is the same setting
/// under its older spelling; a URL may carry either, and sqlx applies them in
/// order.
const SSL_MODE_KEYS: &[&str] = &["sslmode", "ssl-mode"];

/// The query keys sqlx maps to the root certificate. `sslrootcert` is the
/// libpq spelling; the others are the aliases sqlx accepts.
const SSL_ROOT_KEYS: &[&str] = &["sslrootcert", "ssl-root-cert", "ssl-ca"];

/// Refuses boot when the flag is set and any named URL can connect in plaintext.
///
/// `urls` pairs the environment name with its value. An unset (`None`) or blank
/// value is skipped: an optional URL that the process does not have cannot be
/// the link it silently downgrades.
pub fn require_postgres_tls<'a, I>(urls: I) -> Result<(), String>
where
    I: IntoIterator<Item = (&'a str, Option<&'a str>)>,
{
    let flag = std::env::var(REQUIRE_ENV).ok();
    check(flag.as_deref(), urls)
}

/// The same gate with the flag supplied, so a test never mutates the process
/// environment and every branch is exercised in isolation.
pub fn check<'a, I>(flag: Option<&str>, urls: I) -> Result<(), String>
where
    I: IntoIterator<Item = (&'a str, Option<&'a str>)>,
{
    if !flag_is_on(flag)? {
        return Ok(());
    }
    for (name, url) in urls {
        let Some(url) = url.map(str::trim).filter(|url| !url.is_empty()) else {
            continue;
        };
        require_one(name, url)?;
    }
    Ok(())
}

/// Refuses boot when the flag is set and any named Valkey/Redis URL would
/// connect in plaintext.
///
/// The URL is the deployment's claim. The Redis client selects TLS from the
/// scheme alone, so `redis://` and `valkey://` are plaintext however the host
/// is written; `rediss://` and `valkeys://` are TLS; a `#insecure` fragment
/// disables certificate verification and is refused like a plaintext scheme.
pub fn require_redis_tls<'a, I>(urls: I) -> Result<(), String>
where
    I: IntoIterator<Item = (&'a str, Option<&'a str>)>,
{
    let flag = std::env::var(REQUIRE_ENV).ok();
    check_redis(flag.as_deref(), urls)
}

/// The same gate with the flag supplied, so a test never mutates the process
/// environment and every branch is exercised in isolation.
pub fn check_redis<'a, I>(flag: Option<&str>, urls: I) -> Result<(), String>
where
    I: IntoIterator<Item = (&'a str, Option<&'a str>)>,
{
    if !flag_is_on(flag)? {
        return Ok(());
    }
    for (name, url) in urls {
        let Some(url) = url.map(str::trim).filter(|url| !url.is_empty()) else {
            continue;
        };
        require_one_redis(name, url)?;
    }
    Ok(())
}

fn require_one_redis(name: &str, url: &str) -> Result<(), String> {
    let Some((scheme, rest)) = url.split_once("://") else {
        return Err(format!(
            "{REQUIRE_ENV} is set, but {name} is not a Redis URL this service can check; \
             fix the URL or unset {REQUIRE_ENV}"
        ));
    };
    let scheme = scheme.to_ascii_lowercase();
    // Parse the whole URL before naming a target. A malformed authority with a
    // `?` before the `@` puts credential bytes where a manual host split would
    // look for a host, and the refusal must never echo them.
    let target = redis_target(url);
    match scheme.as_str() {
        "rediss" | "valkeys" => {
            if rest
                .split_once('#')
                .is_some_and(|(_, fragment)| fragment.eq_ignore_ascii_case("insecure"))
            {
                let at = target
                    .as_deref()
                    .map(|target| format!(" ({target})"))
                    .unwrap_or_default();
                return Err(format!(
                    "{REQUIRE_ENV} is set, but {name}{at} asks for #insecure, which skips \
                     certificate verification. Use a verified rediss:// URL with \
                     MARULA_REDIS_TLS_CA=/etc/marula/tls/ca.crt, or unset {REQUIRE_ENV}"
                ));
            }
            Ok(())
        }
        // A Unix socket is local IPC, not a network link.
        "redis+unix" | "valkey+unix" | "unix" => Ok(()),
        "redis" | "valkey" => {
            let at = target
                .as_deref()
                .map(|target| format!(" ({target})"))
                .unwrap_or_default();
            Err(format!(
                "{REQUIRE_ENV} is set, but {name}{at} uses {scheme}://, which can send tenant \
                 data in plaintext. Use rediss:// with \
                 MARULA_REDIS_TLS_CA=/etc/marula/tls/ca.crt, or unset {REQUIRE_ENV}"
            ))
        }
        _ => Err(format!(
            "{REQUIRE_ENV} is set, but {name} is not a Redis URL this service can check; \
             fix the URL or unset {REQUIRE_ENV}"
        )),
    }
}

/// Refuses boot when the flag and `MARULA_S3_SSL` are on and the S3 endpoint
/// would send objects in plaintext.
///
/// `endpoints` pairs the environment name with its value. An unset endpoint
/// means the SDK's AWS default, which is HTTPS. A custom `http://` endpoint is
/// refused; the refusal names the host and never echoes userinfo or a query.
/// A switch that is absent or off keeps an install that predates the S3
/// terminator bootable through the additive phase; a typo in the switch is a
/// refusal, never an implicit off.
pub fn require_s3_tls<'a, I>(endpoints: I) -> Result<(), String>
where
    I: IntoIterator<Item = (&'a str, Option<&'a str>)>,
{
    let flag = std::env::var(REQUIRE_ENV).ok();
    let s3_switch = std::env::var(S3_TLS_SWITCH_ENV).ok();
    check_s3(flag.as_deref(), s3_switch.as_deref(), endpoints)
}

/// Refuses boot when the flag is set and the SMTP transport resolves to a
/// plaintext mode.
///
/// Only an active `smtp` transport is a link to check: `none`, `postmark` and
/// `ses` do not open an SMTP socket. `SMTP_TLS_MODE` must be `starttls` or
/// `implicit`; `none`, blank and an unrecognised value are refused. The host
/// is named without credentials.
pub fn require_smtp_tls(
    transport: &str,
    tls_mode: Option<&str>,
    host: Option<&str>,
) -> Result<(), String> {
    let flag = std::env::var(REQUIRE_ENV).ok();
    check_smtp(flag.as_deref(), transport, tls_mode, host)
}

/// The SMTP gate with the flag supplied, so a test never mutates the process
/// environment and every branch is exercised in isolation.
pub fn check_smtp(
    flag: Option<&str>,
    transport: &str,
    tls_mode: Option<&str>,
    host: Option<&str>,
) -> Result<(), String> {
    if !transport.trim().eq_ignore_ascii_case("smtp") {
        return Ok(());
    }
    let target = host
        .map(str::trim)
        .filter(|host| !host.is_empty())
        .map(|host| format!(" ({host})"))
        .unwrap_or_default();
    let mode = tls_mode
        .map(str::trim)
        .filter(|mode| !mode.is_empty())
        .map(str::to_ascii_lowercase);
    if let Some(other) = mode
        .as_deref()
        .filter(|mode| !matches!(*mode, "none" | "starttls" | "implicit"))
    {
        return Err(format!(
            "EMAIL_TRANSPORT=smtp{target} has SMTP_TLS_MODE={other}, which is not a recognised \
             mode (use none, starttls or implicit); a value the gate cannot read must not be \
             treated as encryption"
        ));
    }
    if !flag_is_on(flag)? {
        return Ok(());
    }
    match mode.as_deref() {
        Some("starttls" | "implicit") => Ok(()),
        _ => Err(format!(
            "{REQUIRE_ENV} is set, but EMAIL_TRANSPORT=smtp{target} uses SMTP_TLS_MODE=none, \
             which sends credentials and message bodies in plaintext. Set SMTP_TLS_MODE=starttls \
             (port 587) or SMTP_TLS_MODE=implicit (port 465) with \
             SMTP_TLS_CA=/etc/marula/tls/ca.crt, or unset {REQUIRE_ENV}"
        )),
    }
}

/// The same S3 gate with both switches supplied, for isolated tests.
pub fn check_s3<'a, I>(
    flag: Option<&str>,
    s3_switch: Option<&str>,
    endpoints: I,
) -> Result<(), String>
where
    I: IntoIterator<Item = (&'a str, Option<&'a str>)>,
{
    if !flag_is_on(flag)? {
        return Ok(());
    }
    if !flag_is_on_named(s3_switch, S3_TLS_SWITCH_ENV)? {
        return Ok(());
    }
    for (name, endpoint) in endpoints {
        let Some(endpoint) = endpoint.map(str::trim).filter(|value| !value.is_empty()) else {
            continue;
        };
        require_one_s3(name, endpoint)?;
    }
    Ok(())
}

fn require_one_s3(name: &str, endpoint: &str) -> Result<(), String> {
    // `url` accepts a special-scheme URL without the `//` authority and
    // normalizes `https:without-a-host` into a host named `without-a-host`.
    // An endpoint has to spell the authority separator itself.
    let lower = endpoint.to_ascii_lowercase();
    let scheme_prefix = lower.starts_with("https://") || lower.starts_with("http://");
    let parsed = scheme_prefix
        .then(|| url::Url::parse(endpoint).ok())
        .flatten();
    match parsed.as_ref().map(url::Url::scheme) {
        Some("https") if parsed.as_ref().and_then(url::Url::host_str).is_some() => Ok(()),
        Some("http") if parsed.as_ref().and_then(url::Url::host_str).is_some() => {
            let target = parsed.as_ref().and_then(|url| url.host_str()).map(|host| {
                format!(
                    "{host}:{}",
                    parsed.as_ref().and_then(url::Url::port).unwrap_or(80)
                )
            });
            let at = target
                .map(|target| format!(" ({target})"))
                .unwrap_or_default();
            Err(format!(
                "{REQUIRE_ENV} is set, but {name}{at} uses http://, which sends object data and \
                 credentials in plaintext. Use https:// with \
                 MARULA_S3_TLS_CA=/etc/marula/tls/ca.crt, or unset {REQUIRE_ENV}"
            ))
        }
        _ => Err(format!(
            "{REQUIRE_ENV} is set, but {name} is not an http(s) URL this service can check; \
             fix the URL or unset {REQUIRE_ENV}"
        )),
    }
}

/// The host:port a Redis URL names, without credentials, for a refusal that
/// points at the link rather than echoing a password. A URL this parser cannot
/// read yields no target at all.
fn redis_target(url: &str) -> Option<String> {
    let parsed = url::Url::parse(url).ok()?;
    let host = parsed.host_str()?;
    Some(format!("{host}:{}", parsed.port().unwrap_or(6379)))
}

/// Reads the flag, and refuses an unrecognised value rather than treating it as
/// off: a typo in a security gate must not silently disable the gate.
fn flag_is_on(flag: Option<&str>) -> Result<bool, String> {
    match flag.map(str::trim).map(str::to_ascii_lowercase).as_deref() {
        None | Some("") | Some("0") | Some("false") | Some("no") | Some("off") => Ok(false),
        Some("1") | Some("true") | Some("yes") | Some("on") => Ok(true),
        Some(_) => Err(format!(
            "{REQUIRE_ENV} is not a recognised boolean (use 1, true, yes, on, 0, false, no, off, \
             or unset it); a value the gate cannot read must not be treated as off"
        )),
    }
}

/// Refuses boot when the transport flag and the HTTP seam switch are both on
/// and any named internal HTTP URL uses a plaintext scheme.
///
/// The shipped URLs are `https://...:8443` when the switch is on. A checkout
/// and the test stack leave the switch off, so `http://localhost` stays a
/// valid non-link. The refusal names the environment variable and the host
/// without echoing URL credentials.
pub fn require_http_tls<'a, I>(urls: I) -> Result<(), String>
where
    I: IntoIterator<Item = (&'a str, Option<&'a str>)>,
{
    let flag = std::env::var(REQUIRE_ENV).ok();
    let http_switch = std::env::var(HTTP_TLS_SWITCH_ENV).ok();
    check_http(flag.as_deref(), http_switch.as_deref(), urls)
}

/// The same gate with both switches supplied, for isolated tests.
pub fn check_http<'a, I>(
    flag: Option<&str>,
    http_switch: Option<&str>,
    urls: I,
) -> Result<(), String>
where
    I: IntoIterator<Item = (&'a str, Option<&'a str>)>,
{
    if !flag_is_on(flag)? {
        return Ok(());
    }
    if !flag_is_on_named(http_switch, HTTP_TLS_SWITCH_ENV)? {
        // The additive phase: an older install has the flag from the database
        // and cache links but has not turned the HTTP switch on yet.
        return Ok(());
    }
    for (name, url) in urls {
        let Some(url) = url.map(str::trim).filter(|url| !url.is_empty()) else {
            continue;
        };
        let parsed = url::Url::parse(url).map_err(|_| {
            format!(
                "{REQUIRE_ENV} is set, but {name} is not a URL this service can check; \
                 fix the URL or unset {REQUIRE_ENV}"
            )
        })?;
        if parsed.scheme().eq_ignore_ascii_case("https") {
            continue;
        }
        let host = parsed.host_str().unwrap_or("<unknown>");
        let port = parsed
            .port()
            .map(|port| format!(":{port}"))
            .unwrap_or_default();
        let scheme = parsed.scheme().to_ascii_lowercase();
        return Err(format!(
            "{REQUIRE_ENV} is set, but {name} ({host}{port}) uses {scheme}://, which can send \
             internal traffic in plaintext. Use https:// with \
             MARULA_HTTP_TLS_CA=/etc/marula/tls/ca.crt, or unset {REQUIRE_ENV}"
        ));
    }
    Ok(())
}

fn flag_is_on_named(flag: Option<&str>, name: &str) -> Result<bool, String> {
    match flag.map(str::trim).map(str::to_ascii_lowercase).as_deref() {
        None | Some("") | Some("0") | Some("false") | Some("no") | Some("off") => Ok(false),
        Some("1") | Some("true") | Some("yes") | Some("on") => Ok(true),
        Some(_) => Err(format!(
            "{name} is not a recognised boolean (use 1, true, yes, on, 0, false, no, off, or \
             unset it); a value the gate cannot read must not be treated as off"
        )),
    }
}

fn require_one(name: &str, url: &str) -> Result<(), String> {
    let options = PgConnectOptions::from_str(url).map_err(|_| {
        format!(
            "{REQUIRE_ENV} is set, but {name} is not a Postgres URL this service can check; \
             fix the URL or unset {REQUIRE_ENV}"
        )
    })?;
    let host = options.get_host();
    // A Unix socket is local IPC, not a network link, and TLS has nothing to
    // protect between two processes on one host. sqlx resolves a URL with an
    // empty authority to `localhost` and carries the socket path in the `host`
    // query parameter, so both spellings have to be recognised.
    let socket_host = query_parameter(url, "host").is_some_and(|host| {
        host.starts_with('/') || host.starts_with("%2F") || host.starts_with("%2f")
    });
    if host.starts_with('/') || socket_host {
        return Ok(());
    }
    let target = format!("{host}:{}", options.get_port());
    // Every spelling of the mode is read, not only the first pair: sqlx applies
    // the query pairs in order, so `sslmode=require&sslmode=disable` would pass
    // a first-value check and connect with TLS disabled.
    let modes = query_values(url, SSL_MODE_KEYS);
    let Some(mode) = modes.last().copied() else {
        return Err(format!(
            "{REQUIRE_ENV} is set, but {name} ({target}) has no sslmode; sqlx's default \
             (prefer) falls back to plaintext when the server does not offer TLS. Add \
             sslmode=verify-full and sslrootcert=/etc/marula/tls/ca.crt to its query string (a \
             URL that already has a query takes &, not a second ?), or unset {REQUIRE_ENV}"
        ));
    };
    if let Some(bad) = modes
        .iter()
        .copied()
        .find(|mode| PLAINTEXT_MODES.contains(mode))
    {
        return Err(format!(
            "{REQUIRE_ENV} is set, but {name} ({target}) has sslmode={bad}, which can send \
             tenant data in plaintext. Use sslmode=verify-full&sslrootcert=/etc/marula/tls/ca.crt, \
             or unset {REQUIRE_ENV}"
        ));
    }
    if let Some(bad) = modes
        .iter()
        .copied()
        .find(|mode| !ENCRYPTED_MODES.contains(mode))
    {
        return Err(format!(
            "{REQUIRE_ENV} is set, but {name} ({target}) has sslmode={bad}, which this service \
             does not recognise. Use sslmode=verify-full&sslrootcert=/etc/marula/tls/ca.crt, or \
             unset {REQUIRE_ENV}"
        ));
    }
    if matches!(mode, "verify-ca" | "verify-full") {
        // The last value is the one sqlx applies. A `system` value is libpq's
        // spelling for the platform store; sqlx reads it as a relative file
        // path and fails at handshake time instead of at boot.
        let root = query_values(url, SSL_ROOT_KEYS).last().copied();
        if root.is_none_or(|root| root == "system") {
            return Err(format!(
                "{REQUIRE_ENV} is set, but {name} ({target}) uses sslmode={mode} without a \
                 readable sslrootcert; sqlx verifies against its compiled-in public roots, so the \
                 internal CA is invisible. Add sslrootcert=/etc/marula/tls/ca.crt to its query \
                 string, or unset {REQUIRE_ENV}"
            ));
        }
    }
    Ok(())
}

/// One query-string parameter, read from the URL rather than from the parsed
/// options.
///
/// The URL is what the deployment claims. `PgConnectOptions` also reads
/// `PGSSLMODE`/`PGSSLROOTCERT` from the process environment, and a check that
/// accepted a value from the shell would pass on a URL that names neither.
fn query_parameter<'a>(url: &'a str, key: &str) -> Option<&'a str> {
    query_values(url, &[key]).into_iter().next()
}

/// Every value for `keys`, in URL order and with blanks dropped.
///
/// sqlx applies repeated pairs in order, so the caller that needs the effective
/// value takes the last one; the caller that only needs "is any value bad"
/// reads them all.
fn query_values<'a>(url: &'a str, keys: &[&str]) -> Vec<&'a str> {
    let Some(query) = url.split_once('?').map(|(_, query)| query) else {
        return Vec::new();
    };
    let query = query.split('#').next().unwrap_or(query);
    query
        .split('&')
        .filter_map(|pair| {
            let (name, value) = pair.split_once('=').unwrap_or((pair, ""));
            let value = value.trim();
            (keys.contains(&name) && !value.is_empty()).then_some(value)
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    const SHIPPED: &str =
        "postgres://marula_app:p@postgres:5432/marula?sslmode=verify-full&sslrootcert=/etc/marula/tls/ca.crt";

    fn refused(flag: &str, url: &str) -> String {
        check(Some(flag), [("DATABASE_URL", Some(url))]).expect_err("the URL must be refused")
    }

    #[test]
    fn an_unset_or_false_flag_admits_a_plaintext_url() {
        for flag in [None, Some(""), Some("0"), Some("off"), Some("FALSE")] {
            check(
                flag,
                [("DATABASE_URL", Some("postgres://u:p@postgres:5432/marula"))],
            )
            .expect("the gate is off");
        }
    }

    #[test]
    fn a_typo_is_a_refusal_not_an_off_switch() {
        let error = check(Some("ture"), [("DATABASE_URL", Some(SHIPPED))])
            .expect_err("an unreadable value must not read as off");
        assert!(error.contains(REQUIRE_ENV), "{error}");
        assert!(error.contains("recognised boolean"), "{error}");
    }

    #[test]
    fn a_url_without_sslmode_is_refused_and_the_target_is_named() {
        let error = refused("1", "postgres://u:sup3rsecret@postgres:5432/marula");
        assert!(error.contains("DATABASE_URL"), "{error}");
        assert!(error.contains("postgres:5432"), "{error}");
        assert!(error.contains("no sslmode"), "{error}");
        assert!(
            !error.contains("sup3rsecret"),
            "no credential in the copy: {error}"
        );
    }

    #[test]
    fn every_mode_that_can_fall_back_is_refused() {
        for mode in PLAINTEXT_MODES {
            let url = format!("postgres://u:p@postgres:5432/marula?sslmode={mode}");
            let error = refused("1", &url);
            assert!(error.contains(mode), "{mode}: {error}");
            assert!(error.contains("plaintext"), "{mode}: {error}");
        }
    }

    #[test]
    fn an_encrypted_mode_is_admitted() {
        check(Some("1"), [("DATABASE_URL", Some(SHIPPED))]).expect("verify-full with the CA");
        check(
            Some("1"),
            [(
                "DATABASE_URL",
                Some("postgres://u:p@postgres:5432/marula?sslmode=require"),
            )],
        )
        .expect("require encrypts, and the shipped URLs go further");
    }

    #[test]
    fn a_verifying_mode_without_a_readable_root_is_refused() {
        for url in [
            "postgres://u:p@postgres:5432/marula?sslmode=verify-full",
            "postgres://u:p@postgres:5432/marula?sslmode=verify-full&sslrootcert=system",
        ] {
            let error = refused("1", url);
            assert!(error.contains("sslrootcert"), "{error}");
            assert!(error.contains("compiled-in public roots"), "{error}");
        }
    }

    #[test]
    fn a_repeated_mode_cannot_hide_a_plaintext_value() {
        for url in [
            "postgres://u:p@postgres:5432/marula?sslmode=require&sslmode=disable",
            "postgres://u:p@postgres:5432/marula?sslmode=require&ssl-mode=disable",
        ] {
            let error = refused("1", url);
            assert!(error.contains("sslmode=disable"), "{error}");
            assert!(error.contains("plaintext"), "{error}");
        }
    }

    #[test]
    fn the_ssl_mode_and_root_aliases_are_read() {
        check(
            Some("1"),
            [(
                "DATABASE_URL",
                Some(
                    "postgres://u:p@postgres:5432/marula?ssl-mode=verify-full&ssl-ca=/etc/marula/tls/ca.crt",
                ),
            )],
        )
        .expect("the aliases are the same settings");
        let error = refused("1", "postgres://u:p@postgres:5432/marula?ssl-mode=disable");
        assert!(error.contains("plaintext"), "{error}");
    }

    #[test]
    fn the_last_root_is_the_effective_one() {
        let error = refused(
            "1",
            "postgres://u:p@postgres:5432/marula?sslmode=verify-full&sslrootcert=/etc/marula/tls/ca.crt&sslrootcert=system",
        );
        assert!(error.contains("sslrootcert"), "{error}");
        check(
            Some("1"),
            [(
                "DATABASE_URL",
                Some(
                    "postgres://u:p@postgres:5432/marula?sslmode=verify-full&sslrootcert=system&sslrootcert=/etc/marula/tls/ca.crt",
                ),
            )],
        )
        .expect("the last root is the one sqlx reads");
    }

    #[test]
    fn an_unparseable_url_is_refused_without_echoing_it() {
        let error = refused("1", "this is not a url and it holds sup3rsecret");
        assert!(error.contains("DATABASE_URL"), "{error}");
        assert!(!error.contains("sup3rsecret"), "{error}");
    }

    #[test]
    fn an_unset_url_is_not_a_link_to_refuse() {
        check(
            Some("1"),
            [
                ("DATABASE_URL", Some(SHIPPED)),
                ("MARULA_LISTEN_DATABASE_URL", None),
                ("MARULA_WORKER_DATABASE_URL", Some("   ")),
            ],
        )
        .expect("the URLs the process does not have are skipped");
    }

    #[test]
    fn a_unix_socket_is_local_ipc_not_a_network_link() {
        check(
            Some("1"),
            [(
                "DATABASE_URL",
                Some("postgres:///marula?host=/var/run/postgresql"),
            )],
        )
        .expect("a socket has no transport to encrypt");
    }

    fn redis_refused(flag: &str, url: &str) -> String {
        check_redis(Some(flag), [("REDIS_URL", Some(url))]).expect_err("the URL must be refused")
    }

    #[test]
    fn a_plaintext_redis_url_is_refused_without_its_password() {
        for url in [
            "redis://cache:6379/0",
            "valkey://u:sup3rsecret@cache:6379/0",
        ] {
            let error = redis_refused("1", url);
            assert!(error.contains("REDIS_URL"), "{error}");
            assert!(error.contains("plaintext"), "{error}");
            assert!(error.contains("cache:6379"), "{error}");
            assert!(!error.contains("sup3rsecret"), "{error}");
        }
    }

    #[test]
    fn an_encrypted_redis_url_is_admitted() {
        for url in ["rediss://cache:6380/0", "valkeys://u:p@cache:6380/0"] {
            check_redis(Some("1"), [("REDIS_URL", Some(url))]).expect("TLS scheme");
        }
    }

    #[test]
    fn an_insecure_redis_fragment_is_refused() {
        for url in [
            "rediss://cache:6380/0#insecure",
            "valkeys://cache:6380/0#INSECURE",
        ] {
            let error = redis_refused("1", url);
            assert!(error.contains("#insecure"), "{error}");
        }
    }

    #[test]
    fn redis_unix_sockets_and_unset_urls_are_not_network_links() {
        check_redis(
            Some("1"),
            [
                ("REDIS_URL", None),
                ("REDIS_URL", Some("   ")),
                ("REDIS_URL", Some("redis+unix:///run/valkey.sock")),
                ("REDIS_URL", Some("unix:///run/valkey.sock")),
            ],
        )
        .expect("sockets and absent URLs are skipped");
    }

    #[test]
    fn an_unparseable_redis_url_is_refused_without_echoing_it() {
        let error = redis_refused("1", "not a url with sup3rsecret");
        assert!(error.contains("REDIS_URL"), "{error}");
        assert!(!error.contains("sup3rsecret"), "{error}");
        let error = redis_refused("1", "http://cache:6379/0");
        assert!(error.contains("REDIS_URL"), "{error}");
    }

    #[test]
    fn a_malformed_authority_does_not_leak_credential_bytes() {
        let error = redis_refused("1", "redis://:demo-secret?@cache:6379/0");
        assert!(error.contains("REDIS_URL"), "{error}");
        assert!(
            !error.contains("demo-secret"),
            "the refusal must not name credential bytes: {error}"
        );
    }

    #[test]
    fn the_redis_gate_obeys_the_same_off_flag() {
        for flag in [None, Some(""), Some("0"), Some("off")] {
            check_redis(flag, [("REDIS_URL", Some("redis://cache:6379/0"))])
                .expect("the gate is off");
        }
    }

    #[test]
    fn a_plaintext_s3_endpoint_is_refused_without_its_credentials() {
        let error = check_s3(
            Some("1"),
            Some("on"),
            [(
                "S3_ENDPOINT",
                Some("http://u:sup3rsecret@garage:3900/marula?x=y"),
            )],
        )
        .expect_err("an http S3 endpoint can send objects in plaintext");
        assert!(error.contains("S3_ENDPOINT"), "{error}");
        assert!(error.contains("garage:3900"), "{error}");
        assert!(error.contains("plaintext"), "{error}");
        assert!(!error.contains("sup3rsecret"), "{error}");
    }

    #[test]
    fn an_https_s3_endpoint_is_admitted_and_unset_means_aws() {
        for endpoint in [Some("https://garage:3900"), None, Some("   ")] {
            check_s3(Some("1"), Some("on"), [("S3_ENDPOINT", endpoint)])
                .expect("HTTPS or AWS default");
        }
    }

    #[test]
    fn an_unparseable_s3_endpoint_is_refused_without_echoing_it() {
        for endpoint in [
            "not a url with sup3rsecret",
            "https:without-a-host",
            "https://",
        ] {
            let error = check_s3(Some("1"), Some("on"), [("S3_ENDPOINT", Some(endpoint))])
                .expect_err("an unreadable endpoint must not pass the gate");
            assert!(error.contains("S3_ENDPOINT"), "{error}");
            assert!(!error.contains("sup3rsecret"), "{error}");
        }
    }

    #[test]
    fn the_s3_gate_obeys_the_shared_off_flag() {
        for flag in [None, Some(""), Some("0"), Some("off")] {
            check_s3(
                flag,
                Some("on"),
                [("S3_ENDPOINT", Some("http://garage:3900"))],
            )
            .expect("the shared gate is off");
        }
    }

    #[test]
    fn an_absent_or_off_s3_switch_keeps_the_legacy_install_bootable() {
        for switch in [None, Some(""), Some("0"), Some("off")] {
            check_s3(
                Some("1"),
                switch,
                [("S3_ENDPOINT", Some("http://garage:3900"))],
            )
            .expect("an install that predates the S3 terminator has not migrated the link yet");
        }
        let error = check_s3(
            Some("1"),
            Some("maybe"),
            [("S3_ENDPOINT", Some("http://garage:3900"))],
        )
        .expect_err("a typo in the S3 switch must be refused");
        assert!(error.contains(S3_TLS_SWITCH_ENV), "{error}");
        assert!(error.contains("recognised boolean"), "{error}");
    }

    fn smtp_refused(transport: &str, mode: Option<&str>, host: Option<&str>) -> String {
        check_smtp(Some("1"), transport, mode, host).expect_err("the SMTP link must be refused")
    }

    #[test]
    fn a_plaintext_smtp_transport_is_refused_and_names_host_and_mode() {
        for mode in [None, Some(""), Some("none"), Some("NONE")] {
            let error = smtp_refused("smtp", mode, Some("smtp.internal:587"));
            assert!(error.contains(REQUIRE_ENV), "{error}");
            assert!(error.contains("EMAIL_TRANSPORT=smtp"), "{error}");
            assert!(error.contains("smtp.internal:587"), "{error}");
            assert!(error.contains("SMTP_TLS_MODE"), "{error}");
            assert!(!error.contains("sup3rsecret"), "{error}");
        }
    }

    #[test]
    fn an_encrypted_smtp_mode_is_admitted() {
        for mode in ["starttls", "STARTTLS", " implicit "] {
            check_smtp(Some("1"), "smtp", Some(mode), Some("smtp"))
                .expect("starttls and implicit encrypt the link");
        }
    }

    #[test]
    fn an_unknown_smtp_mode_is_refused_rather_than_treated_as_encrypted() {
        let error = smtp_refused("smtp", Some("startls"), Some("smtp.internal:587"));
        assert!(error.contains("SMTP_TLS_MODE=startls"), "{error}");
        assert!(error.contains("smtp.internal:587"), "{error}");
        assert!(error.contains("not a recognised mode"), "{error}");
        // A typo is refused even when the optional flag is off, so the
        // process fails at boot instead of failing every later send.
        let error = check_smtp(None, "smtp", Some("startls"), Some("smtp"))
            .expect_err("an invalid mode must fail closed regardless of the flag");
        assert!(error.contains("SMTP_TLS_MODE=startls"), "{error}");
        assert!(!error.contains(REQUIRE_ENV), "{error}");
    }

    #[test]
    fn non_smtp_transports_are_not_smtp_links() {
        for transport in ["none", "postmark", "ses", "POSTMARK", ""] {
            check_smtp(Some("1"), transport, Some("none"), Some("smtp"))
                .expect("only an active smtp transport opens an SMTP socket");
        }
    }

    #[test]
    fn the_smtp_gate_obeys_the_same_off_flag_and_bad_flag_value() {
        for flag in [None, Some(""), Some("0"), Some("off")] {
            check_smtp(flag, "smtp", Some("none"), Some("smtp")).expect("the gate is off");
        }
        let error = check_smtp(Some("ture"), "smtp", Some("none"), Some("smtp"))
            .expect_err("a typo in the flag must refuse, not disable the gate");
        assert!(error.contains("recognised boolean"), "{error}");
    }

    fn http_refused(flag: &str, switch: &str, url: &str) -> String {
        check_http(
            Some(flag),
            Some(switch),
            [("WORKER_INTERNAL_URL", Some(url))],
        )
        .expect_err("the URL must be refused")
    }

    #[test]
    fn a_plaintext_http_seam_is_refused_when_both_switches_are_on_without_credentials() {
        for (name, url) in [
            ("WORKER_INTERNAL_URL", "http://worker:8082"),
            ("CORE_API_URL", "http://core-api:8080"),
            ("OLLAMA_BASE_URL", "http://u:sup3rsecret@ollama:11434"),
            ("OTEL_EXPORTER_OTLP_ENDPOINT", "http://otel-collector:4318"),
        ] {
            let error = check_http(Some("1"), Some("on"), [(name, Some(url))])
                .expect_err("plaintext HTTP seam must refuse");
            assert!(error.contains(name), "{error}");
            assert!(error.contains("plaintext"), "{error}");
            assert!(!error.contains("sup3rsecret"), "{error}");
        }
    }

    #[test]
    fn an_https_http_seam_is_admitted_and_unset_values_are_skipped() {
        check_http(
            Some("1"),
            Some("on"),
            [
                ("WORKER_INTERNAL_URL", Some("https://worker-tls:8443")),
                ("OLLAMA_BASE_URL", Some("https://ollama-tls:8443")),
                ("OTEL_EXPORTER_OTLP_ENDPOINT", None),
                ("CORE_API_URL", Some("  ")),
            ],
        )
        .expect("HTTPS seams and unset URLs");
    }

    #[test]
    fn the_http_gate_keeps_a_legacy_install_bootable_until_its_switch_is_on() {
        for switch in [None, Some(""), Some("off"), Some("0")] {
            check_http(
                Some("1"),
                switch,
                [("WORKER_INTERNAL_URL", Some("http://worker:8082"))],
            )
            .expect("an install without the HTTP switch has not migrated the seam yet");
        }
        check_http(
            None,
            Some("on"),
            [("WORKER_INTERNAL_URL", Some("http://worker:8082"))],
        )
        .expect("the shared flag is off");
    }

    #[test]
    fn an_http_switch_typo_or_malformed_url_is_refused_without_echoing_it() {
        let error = http_refused("1", "maybe", "http://worker:8082");
        assert!(error.contains("MARULA_HTTP_TLS"), "{error}");
        assert!(error.contains("recognised boolean"), "{error}");

        let error = http_refused("1", "on", "this is not a url with sup3rsecret");
        assert!(error.contains("WORKER_INTERNAL_URL"), "{error}");
        assert!(!error.contains("sup3rsecret"), "{error}");

        let error = http_refused("1", "on", "ftp://worker:8082");
        assert!(error.contains("ftp://"), "{error}");
    }
}
