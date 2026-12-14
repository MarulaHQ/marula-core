//! The boot-time transport TLS gate.
//!
//! `MARULA_REQUIRE_TRANSPORT_TLS=1` makes a service refuse to start when one of
//! its Postgres URLs can complete in plaintext. The URL is the deployment's
//! claim; this check reads it the way the client will, and names the variable
//! and the host without the credential, so a refusal is actionable rather than
//! a handshake error from inside the pool.
//!
//! Non-purpose: this is not the enforcement. Postgres refuses a plaintext
//! client through `hostssl` in `pg_hba.conf`, and PgBouncer refuses one through
//! `client_tls_sslmode = require`. This check closes the downgrade hole:
//! `sslmode` absent means `prefer`, which uses TLS when the server offers it and
//! falls back silently when it does not. An operator who loses the parameter
//! would otherwise read "we enabled TLS" from a file while the connection can
//! fall back to the clear.
//!
//! Valkey joins this check when its server offers TLS. Do not add a `REDIS_URL`
//! arm before then: the shipped flag is set on a fresh install, and every one of
//! them would refuse to boot.

use sqlx::postgres::PgConnectOptions;
use std::str::FromStr;

/// The environment variable that turns the gate on.
pub const REQUIRE_ENV: &str = "MARULA_REQUIRE_TRANSPORT_TLS";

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
    let Some(mode) = query_parameter(url, "sslmode") else {
        return Err(format!(
            "{REQUIRE_ENV} is set, but {name} ({target}) has no sslmode; sqlx's default \
             (prefer) falls back to plaintext when the server does not offer TLS. Add \
             sslmode=verify-full and sslrootcert=/etc/marula/tls/ca.crt to its query string (a \
             URL that already has a query takes &, not a second ?), or unset {REQUIRE_ENV}"
        ));
    };
    if PLAINTEXT_MODES.contains(&mode) {
        return Err(format!(
            "{REQUIRE_ENV} is set, but {name} ({target}) has sslmode={mode}, which can send \
             tenant data in plaintext. Use sslmode=verify-full&sslrootcert=/etc/marula/tls/ca.crt, \
             or unset {REQUIRE_ENV}"
        ));
    }
    if !ENCRYPTED_MODES.contains(&mode) {
        return Err(format!(
            "{REQUIRE_ENV} is set, but {name} ({target}) has an sslmode this service does not \
             recognise. Use sslmode=verify-full&sslrootcert=/etc/marula/tls/ca.crt, or unset \
             {REQUIRE_ENV}"
        ));
    }
    if matches!(mode, "verify-ca" | "verify-full") {
        let root = query_parameter(url, "sslrootcert");
        // `system` is libpq's spelling for the platform store. sqlx verifies
        // against its compiled-in public roots, so it would read that as a
        // relative file path and fail at handshake time instead of at boot.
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
    let query = url.split_once('?')?.1;
    let query = query.split('#').next().unwrap_or(query);
    query.split('&').find_map(|pair| {
        let (name, value) = pair.split_once('=').unwrap_or((pair, ""));
        (name == key && !value.trim().is_empty()).then_some(value.trim())
    })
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
}
