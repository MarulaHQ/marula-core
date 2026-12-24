//! Synthetic verified-handshake probes for every internal TLS link.
//!
//! Purpose: name the live links the internal CA serves once, so an operator
//! or an ops script can ask each one to complete the same TLS handshake and
//! certificate verification a real client performs. The probe is not a TCP
//! port check: it builds the rustls client from the process provider, trusts
//! only the PEM bundle it is given, verifies the SNI name against the leaf,
//! runs the protocol preamble the link needs, and reports the negotiated
//! key-exchange group. No credentials are sent.
//!
//! The fixed inventory mirrors the leaves in [`crate::cert::SERVICES`]:
//! Postgres, PgBouncer, Valkey, the Garage/S3 terminator and the four HTTP
//! seams behind `http-proxy`. SMTP is included only when `SMTP_TLS_MODE`
//! selects `starttls` or `implicit`, because the stock stack runs Mailpit
//! in plaintext.

use std::collections::BTreeMap;
use std::time::Duration;

use crate::probe::{self, Report, StartTls};

/// Default connect and per-I/O timeout for one link probe.
pub const DEFAULT_PROBE_TIMEOUT: Duration = Duration::from_secs(5);

/// One internal link the probe can dial.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LinkSpec {
    /// Stable link name (`postgres`, `valkey`, `garage`, ...).
    pub name: &'static str,
    /// TCP host to dial.
    pub host: String,
    /// TCP port to dial.
    pub port: u16,
    /// SNI name and certificate identity to verify.
    pub servername: String,
    /// Protocol preamble before the TLS handshake, if any.
    pub starttls: Option<StartTls>,
}

impl LinkSpec {
    /// `host:port` for display and diagnostics.
    #[must_use]
    pub fn target(&self) -> String {
        format!("{}:{}", self.host, self.port)
    }
}

/// One link omitted from `--all` and why.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LinkSkip {
    /// Stable link name.
    pub name: &'static str,
    /// Why the environment did not select this link.
    pub reason: String,
}

/// The intended internal-link inventory for one environment: links that are
/// enabled and links that were deliberately skipped, both visible to the
/// operator before any probe runs.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct LinkInventory {
    pub enabled: Vec<LinkSpec>,
    pub skipped: Vec<LinkSkip>,
}

impl LinkInventory {
    /// The enabled links as a plain list.
    #[must_use]
    pub fn configured(&self) -> Vec<LinkSpec> {
        self.enabled.clone()
    }
}

/// One link's probe result.
#[derive(Debug)]
pub struct LinkOutcome {
    pub link: LinkSpec,
    pub result: Result<Report, probe::Error>,
}

/// Why a link name could not be resolved.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum LinkError {
    /// No inventory link carries this name or alias.
    #[error(
        "unknown internal link {name:?}; known links: postgres, pgbouncer, valkey (redis), \
         garage (s3), core-api, worker, ollama, otel-collector, smtp"
    )]
    Unknown { name: String },
    /// SMTP was requested explicitly while the process has SMTP TLS off.
    #[error(
        "the smtp link is not configured: SMTP_TLS_MODE is {mode:?} (set starttls or implicit, \
         or probe another link)"
    )]
    SmtpNotConfigured { mode: String },
    /// The SMTP port override was not a valid TCP port.
    #[error("SMTP_PORT {value:?} is not a TCP port (0-65535)")]
    InvalidPort { value: String },
}

struct StaticLink {
    name: &'static str,
    host: &'static str,
    port: u16,
    servername: &'static str,
    starttls: Option<StartTls>,
}

const INVENTORY: &[StaticLink] = &[
    StaticLink {
        name: "postgres",
        host: "postgres",
        port: 5432,
        servername: "postgres",
        starttls: Some(StartTls::Postgres),
    },
    StaticLink {
        name: "pgbouncer",
        host: "pgbouncer",
        port: 6432,
        servername: "pgbouncer",
        starttls: Some(StartTls::Postgres),
    },
    StaticLink {
        name: "valkey",
        host: "redis",
        port: 6380,
        servername: "redis",
        starttls: None,
    },
    StaticLink {
        name: "garage",
        host: "garage",
        port: 3900,
        servername: "garage",
        starttls: None,
    },
    StaticLink {
        name: "core-api",
        host: "core-api-tls",
        port: 8443,
        servername: "core-api-tls",
        starttls: None,
    },
    StaticLink {
        name: "worker",
        host: "worker-tls",
        port: 8443,
        servername: "worker-tls",
        starttls: None,
    },
    StaticLink {
        name: "ollama",
        host: "ollama-tls",
        port: 8443,
        servername: "ollama-tls",
        starttls: None,
    },
    StaticLink {
        name: "otel-collector",
        host: "otel-collector-tls",
        port: 8443,
        servername: "otel-collector-tls",
        starttls: None,
    },
];

fn fixed(name: &'static str) -> Option<LinkSpec> {
    INVENTORY
        .iter()
        .find(|link| link.name == name)
        .map(|entry| LinkSpec {
            name: entry.name,
            host: entry.host.to_owned(),
            port: entry.port,
            servername: entry.servername.to_owned(),
            starttls: entry.starttls,
        })
}

fn env_value<'a>(env: &'a BTreeMap<String, String>, name: &str) -> Option<&'a str> {
    env.get(name)
        .map(|value| value.trim())
        .filter(|value| !value.is_empty())
}

fn switch_on(env: &BTreeMap<String, String>, name: &str) -> Option<bool> {
    let value = env_value(env, name)?;
    match value.to_ascii_lowercase().as_str() {
        "on" | "1" | "true" | "yes" => Some(true),
        "off" | "0" | "false" | "no" => Some(false),
        _ => None,
    }
}

fn switch_enabled(env: &BTreeMap<String, String>, name: &str) -> bool {
    switch_on(env, name) == Some(true)
}

/// Whether a URL names the bundled `pgbouncer:6432` service, using the same
/// exact-host-and-port rule as the installer's pooler detection.
fn names_bundled_pooler(value: &str) -> bool {
    let Some(scheme_end) = value.find("://").map(|index| index + 3) else {
        return false;
    };
    let rest = &value[scheme_end..];
    let authority = rest.split(['/', '?', '#']).next().unwrap_or(rest);
    let host_port = authority.rsplit('@').next().unwrap_or(authority);
    let Some((host, port)) = host_port.rsplit_once(':') else {
        return false;
    };
    host.eq_ignore_ascii_case("pgbouncer") && port == "6432"
}

/// Whether this deployment runs the bundled pooler. The application URLs are
/// the installer's own signal; `MARULA_PGBOUNCER_ENABLED=on` is an explicit
/// override for environments that do not carry the URLs.
fn pooler_configured(env: &BTreeMap<String, String>) -> bool {
    if switch_on(env, "MARULA_PGBOUNCER_ENABLED") == Some(true) {
        return true;
    }
    ["MARULA_APP_DATABASE_URL", "MARULA_WORKER_APP_DATABASE_URL"]
        .into_iter()
        .any(|key| env_value(env, key).is_some_and(names_bundled_pooler))
}

/// Normalize an operator-supplied link name or alias to its inventory name.
#[must_use]
pub fn canonical_name(name: &str) -> Option<&'static str> {
    match name.trim().to_ascii_lowercase().as_str() {
        "postgres" | "postgresql" => Some("postgres"),
        "pgbouncer" | "pooler" => Some("pgbouncer"),
        "valkey" | "redis" => Some("valkey"),
        "garage" | "s3" | "s3-tls" => Some("garage"),
        "core-api" | "core_api" => Some("core-api"),
        "worker" => Some("worker"),
        "ollama" => Some("ollama"),
        "otel-collector" | "otel" | "otel_collector" => Some("otel-collector"),
        "smtp" => Some("smtp"),
        _ => None,
    }
}

fn smtp_link(env: &BTreeMap<String, String>) -> Result<Option<LinkSpec>, LinkError> {
    let mode = env_value(env, "SMTP_TLS_MODE")
        .unwrap_or("none")
        .to_ascii_lowercase();
    let starttls = match mode.as_str() {
        "starttls" => Some(StartTls::Smtp),
        "implicit" => None,
        _ => return Ok(None),
    };
    let host = env_value(env, "SMTP_HOST").unwrap_or("smtp").to_owned();
    let port = match env_value(env, "SMTP_PORT") {
        Some(value) => value.parse::<u16>().map_err(|_| LinkError::InvalidPort {
            value: value.to_owned(),
        })?,
        None => 25,
    };
    Ok(Some(LinkSpec {
        name: "smtp",
        servername: host.clone(),
        host,
        port,
        starttls,
    }))
}

/// The intended internal link inventory for one environment: each fixed link
/// the Compose switches turn on, PgBouncer only when the bundled pooler is
/// configured, and SMTP only when `SMTP_TLS_MODE` selects `starttls` or
/// `implicit`. An absent switch reads as off, matching the Compose defaults;
/// a malformed SMTP port is returned as an error rather than silently dropping
/// SMTP from the report.
pub fn link_inventory(env: &BTreeMap<String, String>) -> Result<LinkInventory, LinkError> {
    let mut inventory = LinkInventory::default();
    let postgres_on = switch_enabled(env, "MARULA_POSTGRES_SSL");
    for entry in INVENTORY {
        let (enabled, reason) = match entry.name {
            "postgres" => (
                postgres_on,
                "MARULA_POSTGRES_SSL is not on (Compose defaults it to off)",
            ),
            "pgbouncer" => {
                if !postgres_on {
                    (
                        false,
                        "MARULA_POSTGRES_SSL is not on (Compose defaults it to off)",
                    )
                } else if !pooler_configured(env) {
                    (
                        false,
                        "the bundled PgBouncer is not configured (no application URL names pgbouncer:6432)",
                    )
                } else {
                    (true, "")
                }
            }
            "valkey" => (
                switch_enabled(env, "MARULA_REDIS_SSL"),
                "MARULA_REDIS_SSL is not on (Compose defaults it to off)",
            ),
            "garage" => (
                switch_enabled(env, "MARULA_S3_SSL"),
                "MARULA_S3_SSL is not on (Compose defaults it to off)",
            ),
            "core-api" | "worker" | "ollama" | "otel-collector" => (
                switch_enabled(env, "MARULA_HTTP_TLS"),
                "MARULA_HTTP_TLS is not on (Compose defaults it to off)",
            ),
            _ => (true, ""),
        };
        if enabled {
            if let Some(link) = fixed(entry.name) {
                inventory.enabled.push(link);
            }
        } else {
            inventory.skipped.push(LinkSkip {
                name: entry.name,
                reason: reason.to_owned(),
            });
        }
    }
    match smtp_link(env)? {
        Some(link) => inventory.enabled.push(link),
        None => inventory.skipped.push(LinkSkip {
            name: "smtp",
            reason: "SMTP_TLS_MODE is not starttls or implicit".to_owned(),
        }),
    }
    Ok(inventory)
}

/// Every link selected by `env`; see [`link_inventory`] for the full intent,
/// including links that were skipped. A malformed SMTP configuration is an
/// error rather than an omitted link.
pub fn configured_links(env: &BTreeMap<String, String>) -> Result<Vec<LinkSpec>, LinkError> {
    Ok(link_inventory(env)?.enabled)
}

/// Resolve one named link from the inventory, using `env` for SMTP.
pub fn resolve_link(name: &str, env: &BTreeMap<String, String>) -> Result<LinkSpec, LinkError> {
    let canonical = canonical_name(name).ok_or_else(|| LinkError::Unknown {
        name: name.to_owned(),
    })?;
    if canonical == "smtp" {
        return smtp_link(env)?.ok_or_else(|| LinkError::SmtpNotConfigured {
            mode: env_value(env, "SMTP_TLS_MODE").unwrap_or("none").to_owned(),
        });
    }
    fixed(canonical).ok_or_else(|| LinkError::Unknown {
        name: name.to_owned(),
    })
}

/// Probe one link with explicit timeouts. The caller must have installed the
/// process provider first (`crate::install()`); no credential is sent on any
/// link, only the protocol preamble and TLS handshake.
pub fn probe_link(
    link: &LinkSpec,
    trust_bundle: &[u8],
    timeout: Duration,
) -> Result<Report, probe::Error> {
    probe::probe_with_deadline(
        probe::Target {
            host: &link.host,
            port: link.port,
            servername: &link.servername,
            starttls: link.starttls,
        },
        trust_bundle,
        timeout,
    )
}

/// Probe every link in `links` in order, each bounded by `timeout`. A link
/// whose handshake fails is returned as an `Err` outcome; the rest still run.
#[must_use]
pub fn probe_links(links: &[LinkSpec], trust_bundle: &[u8], timeout: Duration) -> Vec<LinkOutcome> {
    links
        .iter()
        .map(|link| LinkOutcome {
            link: link.clone(),
            result: probe_link(link, trust_bundle, timeout),
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn env(pairs: &[(&str, &str)]) -> BTreeMap<String, String> {
        pairs
            .iter()
            .map(|(key, value)| ((*key).to_owned(), (*value).to_owned()))
            .collect()
    }

    #[test]
    fn absent_switches_read_as_off_like_compose_and_inventory_lists_skips() {
        let inventory = link_inventory(&env(&[])).expect("inventory");
        assert!(
            inventory.enabled.is_empty(),
            "Compose defaults every switch off: {:?}",
            inventory.enabled
        );
        let skipped: Vec<&str> = inventory.skipped.iter().map(|skip| skip.name).collect();
        assert_eq!(
            skipped,
            vec![
                "postgres",
                "pgbouncer",
                "valkey",
                "garage",
                "core-api",
                "worker",
                "ollama",
                "otel-collector",
                "smtp"
            ],
            "the operator sees the full intended inventory even when all links are off"
        );
    }

    fn all_on_env() -> BTreeMap<String, String> {
        env(&[
            ("MARULA_POSTGRES_SSL", "on"),
            ("MARULA_REDIS_SSL", "on"),
            ("MARULA_S3_SSL", "on"),
            ("MARULA_HTTP_TLS", "on"),
            (
                "MARULA_APP_DATABASE_URL",
                "postgres://marula_app:secret@pgbouncer:6432/marula",
            ),
        ])
    }

    #[test]
    fn inventory_names_cover_the_contract_links() {
        let names: Vec<&str> = configured_links(&all_on_env())
            .expect("configured")
            .into_iter()
            .map(|link| link.name)
            .collect();
        assert_eq!(
            names,
            vec![
                "postgres",
                "pgbouncer",
                "valkey",
                "garage",
                "core-api",
                "worker",
                "ollama",
                "otel-collector"
            ],
            "smtp stays out until SMTP_TLS_MODE asks for it"
        );
    }

    #[test]
    fn pgbouncer_is_included_only_when_the_bundled_pooler_is_configured() {
        let postgres_only = env(&[("MARULA_POSTGRES_SSL", "on")]);
        let names: Vec<&str> = configured_links(&postgres_only)
            .expect("configured")
            .into_iter()
            .map(|link| link.name)
            .collect();
        assert_eq!(names, vec!["postgres"]);
        let inventory = link_inventory(&postgres_only).expect("inventory");
        assert!(inventory
            .skipped
            .iter()
            .any(|skip| skip.name == "pgbouncer" && skip.reason.contains("PgBouncer")));

        for url in [
            "postgres://marula_app:secret@pgbouncer:6432/marula",
            "postgres://marula_app:secret@pgbouncer:6432/marula?sslmode=verify-full",
        ] {
            let with_pooler = env(&[
                ("MARULA_POSTGRES_SSL", "on"),
                ("MARULA_WORKER_APP_DATABASE_URL", url),
            ]);
            let names: Vec<&str> = configured_links(&with_pooler)
                .expect("configured")
                .into_iter()
                .map(|link| link.name)
                .collect();
            assert_eq!(names, vec!["postgres", "pgbouncer"], "{url}");
        }

        let external = env(&[
            ("MARULA_POSTGRES_SSL", "on"),
            (
                "MARULA_APP_DATABASE_URL",
                "postgres://marula_app:secret@external-pgbouncer:6432/marula",
            ),
        ]);
        let names: Vec<&str> = configured_links(&external)
            .expect("configured")
            .into_iter()
            .map(|link| link.name)
            .collect();
        assert_eq!(names, vec!["postgres"], "external pooler is not bundled");
        assert!(
            resolve_link("pgbouncer", &env(&[])).is_ok(),
            "explicit probe still works"
        );
    }

    #[test]
    fn switches_off_remove_only_their_links() {
        let selected = configured_links(&env(&[
            ("MARULA_POSTGRES_SSL", "off"),
            ("MARULA_REDIS_SSL", "on"),
            ("MARULA_S3_SSL", "off"),
            ("MARULA_HTTP_TLS", "on"),
        ]))
        .expect("configured");
        let names: Vec<&str> = selected.iter().map(|link| link.name).collect();
        assert_eq!(
            names,
            vec!["valkey", "core-api", "worker", "ollama", "otel-collector"]
        );
    }

    #[test]
    fn smtp_is_included_only_when_configured_and_defaults_to_port_25() {
        assert!(configured_links(&env(&[("SMTP_TLS_MODE", "none")]))
            .expect("configured")
            .iter()
            .all(|link| link.name != "smtp"));
        let starttls = configured_links(&env(&[
            ("SMTP_TLS_MODE", "starttls"),
            ("SMTP_HOST", "mailpit"),
        ]))
        .expect("configured");
        let smtp = starttls
            .iter()
            .find(|link| link.name == "smtp")
            .expect("starttls enables the smtp link");
        assert_eq!(smtp.host, "mailpit");
        assert_eq!(smtp.servername, "mailpit");
        assert_eq!(smtp.port, 25, "matches the SMTP clients' default port");
        assert_eq!(smtp.starttls, Some(StartTls::Smtp));

        let explicit = configured_links(&env(&[
            ("SMTP_TLS_MODE", "starttls"),
            ("SMTP_HOST", "mailpit"),
            ("SMTP_PORT", "1025"),
        ]))
        .expect("configured");
        let smtp = explicit
            .iter()
            .find(|link| link.name == "smtp")
            .expect("starttls enables the smtp link");
        assert_eq!(smtp.port, 1025, "an explicit Compose override wins");

        let implicit = configured_links(&env(&[
            ("SMTP_TLS_MODE", "implicit"),
            ("SMTP_HOST", "smtp.example.test"),
            ("SMTP_PORT", "465"),
        ]))
        .expect("configured");
        let smtp = implicit
            .iter()
            .find(|link| link.name == "smtp")
            .expect("implicit enables the smtp link");
        assert_eq!(smtp.starttls, None);
        assert_eq!(smtp.port, 465);
    }

    #[test]
    fn invalid_smtp_port_is_an_error_not_an_omitted_link() {
        let error = configured_links(&env(&[
            ("SMTP_TLS_MODE", "starttls"),
            ("SMTP_PORT", "nope"),
        ]))
        .expect_err("invalid configured SMTP must not disappear from --all");
        assert!(matches!(error, LinkError::InvalidPort { .. }), "{error:?}");
    }

    #[test]
    fn aliases_resolve_and_unknown_names_fail() {
        assert_eq!(canonical_name("redis"), Some("valkey"));
        assert_eq!(canonical_name("s3"), Some("garage"));
        assert_eq!(canonical_name("otel"), Some("otel-collector"));
        assert_eq!(
            resolve_link("redis", &env(&[])).expect("alias").name,
            "valkey"
        );
        assert!(matches!(
            resolve_link("bogus", &env(&[])),
            Err(LinkError::Unknown { .. })
        ));
        assert!(matches!(
            resolve_link("smtp", &env(&[("SMTP_TLS_MODE", "none")])),
            Err(LinkError::SmtpNotConfigured { .. })
        ));
        assert!(matches!(
            resolve_link(
                "smtp",
                &env(&[("SMTP_TLS_MODE", "starttls"), ("SMTP_PORT", "nope")])
            ),
            Err(LinkError::InvalidPort { .. })
        ));
    }

    #[test]
    fn link_targets_match_the_server_leaf_names() {
        for link in configured_links(&all_on_env()).expect("configured") {
            let entry = INVENTORY
                .iter()
                .find(|entry| entry.name == link.name)
                .expect("inventory entry");
            assert_eq!(link.host, entry.host);
            assert_eq!(link.port, entry.port);
            assert_eq!(link.servername, entry.servername);
            assert_eq!(link.target(), format!("{}:{}", link.host, link.port));
        }
    }
}
