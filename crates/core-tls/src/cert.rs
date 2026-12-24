//! The internal certificate authority contract and its generation.
//!
//! Purpose: produce the artefacts the internal links read — one root CA, one
//! leaf per internal service, and a single trust bundle that clients can point
//! `SSL_CERT_FILE` at. Nothing in this module opens a socket or reloads a
//! service; it writes files, and no service consumes them yet.
//!
//! The bundle holds the public roots **first** and the internal CA **last**,
//! and that order is part of the contract rather than a formatting choice.
//! `SSL_CERT_FILE` *replaces* the platform trust store instead of extending it
//! (`rustls-native-certs` reads only the named file), so a bundle that carried
//! the private CA alone would break every outbound HTTPS client in the
//! process — Stripe, the IdP, anything public. Public roots therefore have to
//! be in the file. They come first because they are the generated, reproducible
//! half: regenerating the bundle against a newer Mozilla set shows up as a
//! prefix diff, and the one deployment-specific anchor stays visibly at the
//! end, where an operator can read it without scanning a thousand blocks.
//!
//! Files are written with the modes the server processes need: a directory
//! this module creates is `0700`, private keys are `0600`, certificates and
//! the bundle are `0644`. An existing directory keeps its mode, but it is
//! refused if group or others can write to it — a root signing key must not
//! live somewhere another user can replace it.
//! The CA is generated once. [`rotate`] reissues every leaf from the existing
//! root, so a rotation drill costs one issuer run and one reload per service
//! instead of replacing the trust anchor itself.

use std::fs::{self, OpenOptions};
use std::io::Write as _;
use std::path::{Path, PathBuf};

use rcgen::{
    BasicConstraints, Certificate, CertificateParams, DistinguishedName, DnType,
    ExtendedKeyUsagePurpose, IsCa, Issuer, KeyPair, KeyUsagePurpose,
};

/// Where the material is mounted inside every service container.
pub const CONTAINER_TLS_DIR: &str = "/etc/marula/tls";

/// The host-side directory `marula tls init` writes by default. Gitignored:
/// it holds the deployment's root CA private key.
pub const HOST_TLS_DIR: &str = "deploy/tls";

/// The root CA certificate, PEM. This is also the `sslrootcert` sqlx,
/// PgBouncer and libpq name.
pub const CA_CERT_FILE: &str = "ca.crt";

/// The root CA private key, PEM, mode `0600`.
pub const CA_KEY_FILE: &str = "ca.key";

/// The combined trust bundle: public roots followed by [`CA_CERT_FILE`].
/// Point `SSL_CERT_FILE` here rather than at `ca.crt`.
pub const BUNDLE_FILE: &str = "bundle.crt";

/// The previous root certificate while a CA rollover overlap is staged.
pub const PREVIOUS_CA_FILE: &str = "ca.previous.crt";

/// The lifecycle state of a staged or committed CA rollover, JSON.
pub const ROLLOVER_FILE: &str = "ca.rollover.json";

/// The last `marula tls renew` result, JSON. Public metadata, never key material.
pub const RENEWAL_FILE: &str = "renewal.json";

/// The renewal schedule the installer configured, JSON.
pub const SCHEDULE_FILE: &str = "schedule.json";

/// The directory the TLS copy one-shots mount. It carries the CA certificate,
/// the public trust bundle and the service leaves, never the CA private key.
pub const STAGING_DIR: &str = "staging";

/// World-readable copy of the public certificate material only (`ca.crt` and
/// each service `<name>.crt`, no leaf or CA private key). The worker mounts
/// this directory for certificate expiry/validity metrics; it stays a stable
/// directory and publishes generations beneath `generations/` with an atomic
/// `current` link, so rotation and `sync` never detach the bind mount.
/// `staging` carries leaf keys and is only for the root copy one-shots.
pub const PUBLIC_DIR: &str = "public";

/// The default window inside which [`crate::lifecycle::renew`] reissues leaves.
pub const DEFAULT_RENEW_WITHIN_DAYS: i64 = 30;

/// The directory that holds one complete immutable generation.
pub(crate) const GENERATIONS_DIR: &str = "generations";

/// The symlink that points at the active generation.
pub(crate) const CURRENT_LINK: &str = "current";

/// The default overlap a staged CA rollover keeps both roots trusted.
pub const DEFAULT_CA_OVERLAP_DAYS: i64 = 7;

/// Root lifetime. Long enough that a deployment does not face a root rollover
/// as an incident, short enough to stay inside what validators accept.
pub(crate) const CA_VALIDITY_DAYS: i64 = 3650;

/// Leaf lifetime. Rotation is a batch operation, so leaves can be short.
pub(crate) const LEAF_VALIDITY_DAYS: i64 = 90;

/// Clock skew allowance for a leaf that is used immediately after issuance.
pub(crate) const NOT_BEFORE_SKEW_HOURS: i64 = 1;

/// The internal services that terminate TLS in this contract, with every DNS
/// name each is reached by. The names cover the compose service name and the
/// Helm service name the chart renders from its default `marula.fullname`; a
/// namespaced `.svc.cluster.local` FQDN depends on the release namespace and
/// is not something a certificate generated before the install can know.
///
/// The Postgres, PgBouncer, Redis and Garage leaves also name `localhost`.
/// Their published ports are how an operator runs `psql`, a restore drill or
/// `restic`/`wal-g` fetches on the host, and `verify-full` refuses a leaf that
/// names only the compose service. It is not a network name: nothing on the
/// Compose network reaches any of them as `localhost`.
pub struct ServiceIdentity {
    /// Leaf file stem (`<name>.crt`, `<name>.key`) and certificate CN.
    pub name: &'static str,
    /// Subject alternative names, in the order they are written.
    pub dns_names: &'static [&'static str],
}

/// The service inventory. Front-end HTTP listeners that terminate TLS are
/// deliberately absent: this contract covers the data and transport services
/// today.
pub const SERVICES: &[ServiceIdentity] = &[
    ServiceIdentity {
        name: "postgres",
        dns_names: &["postgres", "marula-postgres", "localhost"],
    },
    ServiceIdentity {
        name: "pgbouncer",
        dns_names: &["pgbouncer", "marula-pgbouncer", "localhost"],
    },
    ServiceIdentity {
        name: "redis",
        dns_names: &["redis", "marula-redis", "localhost"],
    },
    ServiceIdentity {
        name: "garage",
        dns_names: &["garage", "marula-garage", "localhost"],
    },
    ServiceIdentity {
        name: "smtp",
        dns_names: &["smtp", "mailpit", "marula-mailpit"],
    },
    ServiceIdentity {
        name: "otel-collector",
        dns_names: &[
            "otel-collector",
            "marula-otel-collector",
            "otel-collector-tls",
        ],
    },
    // The internal HTTP seams. `http-proxy` terminates TLS for each of these
    // under its own network alias, so the client dials the alias and the leaf
    // names it; the bare service name stays in the SAN for a direct dial.
    ServiceIdentity {
        name: "core-api",
        dns_names: &["core-api", "marula-core-api", "core-api-tls"],
    },
    ServiceIdentity {
        name: "worker",
        dns_names: &["worker", "marula-worker", "worker-tls"],
    },
    ServiceIdentity {
        name: "ollama",
        dns_names: &["ollama", "marula-ollama", "ollama-tls"],
    },
];

/// One issued server certificate and the key beside it.
#[derive(Debug, Clone)]
pub struct Leaf {
    /// The inventory entry this leaf was issued for.
    pub service: &'static str,
    /// SANs written into the certificate.
    pub dns_names: Vec<String>,
    /// `<dir>/<service>.crt`.
    pub cert: PathBuf,
    /// `<dir>/<service>.key`, mode `0600`.
    pub key: PathBuf,
}

/// What a successful [`init`] or [`rotate`] wrote.
#[derive(Debug, Clone)]
pub struct Generation {
    /// Directory containing the artefacts.
    pub dir: PathBuf,
    /// `<dir>/ca.crt`.
    pub ca_cert: PathBuf,
    /// `<dir>/ca.key`, mode `0600`.
    pub ca_key: PathBuf,
    /// `<dir>/bundle.crt`.
    pub bundle: PathBuf,
    /// One entry per [`SERVICES`] item.
    pub leaves: Vec<Leaf>,
    /// Set when the audit receipt for the operation that produced this
    /// generation could not be written.
    pub audit_warning: Option<String>,
    /// Set when the private generation published, but the world-readable
    /// monitoring copy could not be refreshed.
    pub public_warning: Option<String>,
}

/// Why certificate material could not be produced.
#[derive(Debug, thiserror::Error)]
pub enum Error {
    /// `init` found a root that it refuses to replace silently.
    #[error(
        "an internal CA already exists in {dir}; re-run with --force to replace the root \
         (every issued leaf becomes untrusted when you do)"
    )]
    AlreadyInitialized { dir: PathBuf },

    /// `rotate` has no root to sign with.
    #[error("no internal CA in {dir}; run `marula tls init` first")]
    MissingCa { dir: PathBuf },

    /// A filesystem operation failed. The context keeps which file and which
    /// action, because "permission denied" alone does not say which of seven
    /// writes failed.
    #[error("cannot {action} {path}: {source}")]
    Io {
        action: &'static str,
        path: PathBuf,
        #[source]
        source: std::io::Error,
    },

    /// The existing CA key could not be loaded for rotation.
    #[error("the CA key at {path} is not a usable private key: {source}")]
    CaKey {
        path: PathBuf,
        #[source]
        source: rcgen::Error,
    },

    /// The existing CA certificate could not be parsed for rotation.
    #[error("the CA certificate at {path} is not a usable certificate: {source}")]
    CaCert {
        path: PathBuf,
        #[source]
        source: rcgen::Error,
    },

    /// Certificate generation itself failed.
    #[error("generating certificates: {0}")]
    Rcgen(#[from] rcgen::Error),

    /// The CA exists but `ca.key` does not (a half-copied secret directory).
    #[error("{dir} holds {cert} but no {key}; it is not a complete CA", cert = CA_CERT_FILE, key = CA_KEY_FILE)]
    IncompleteCa { dir: PathBuf },

    /// The target exists but is not a directory.
    #[error("{path} exists and is not a directory")]
    NotADirectory { path: PathBuf },

    /// The target directory lets another user replace files in it.
    #[error(
        "{path} is writable by group or others (mode {mode:o}); a root CA key must not \
         live in a shared-write directory"
    )]
    InsecureDirectory { path: PathBuf, mode: u32 },

    /// A certificate or key file is missing where an operation needs it.
    #[error("{path} is missing")]
    MissingFile { path: PathBuf },

    /// The CA certificate and private key do not belong together.
    #[error("the CA certificate at {cert} and the private key at {key} do not match")]
    CaPairMismatch { cert: PathBuf, key: PathBuf },

    /// A certificate or key could not be parsed as X.509 / PEM.
    #[error("{path} is not a usable {kind}: {reason}")]
    Malformed {
        path: PathBuf,
        kind: &'static str,
        reason: String,
    },

    /// The encrypted backup could not be decrypted.
    #[error(
        "the CA backup could not be decrypted; the passphrase is wrong or the file is damaged"
    )]
    BackupDecrypt,

    /// The backup file is not in the format this build writes.
    #[error("the CA backup is not usable: {reason}")]
    BackupFormat { reason: String },

    /// `restore` refuses to replace a CA that is already present.
    #[error(
        "a CA already exists in {dir}; restore only reinstates a pair on a host that has none. \
         Rotate the live root with `marula tls ca rotate --stage` instead"
    )]
    CaAlreadyPresent { dir: PathBuf },

    /// `ca rotate --commit` found no staged rollover.
    #[error("no staged CA rollover in {dir}; run `marula tls ca rotate --stage` first")]
    RolloverNotStaged { dir: PathBuf },

    /// `ca rotate --stage` found a rollover already in progress.
    #[error(
        "a CA rollover is already staged in {dir}; run `marula tls ca rotate --commit` to finish it"
    )]
    RolloverStaged { dir: PathBuf },

    /// The configured overlap has not elapsed yet.
    #[error(
        "the staged CA overlap lasts until {until}; re-run with --commit --force to retire the \
         old root earlier"
    )]
    OverlapNotElapsed { until: String },

    /// The CA itself is expired, so renewal cannot issue usable leaves from it.
    #[error(
        "the internal CA in {dir} expired {when}; `marula tls renew` cannot replace the root -- \
         run `marula tls ca rotate --stage`"
    )]
    CaExpired { dir: PathBuf, when: String },

    /// A commit needs every leaf to verify under the new root first.
    #[error(
        "the leaves in {dir} are not all valid under the active CA; run `marula tls rotate --dir {dir}` first"
    )]
    LeavesNotReady { dir: PathBuf },

    /// The requested previous generation is not retained.
    #[error("generation {id} is not present in {dir}")]
    MissingGeneration { dir: PathBuf, id: String },

    /// A non-fatal warning accompanied an error; keep the original error
    /// primary and append the warning so neither detail is lost.
    #[error("{source} ({warning})")]
    WithWarning {
        #[source]
        source: Box<Error>,
        warning: String,
    },
}

/// Attach an optional non-fatal warning to an error.
pub(crate) fn attach_warning(error: Error, warning: Option<String>) -> Error {
    match warning {
        Some(warning) => Error::WithWarning {
            source: Box::new(error),
            warning,
        },
        None => error,
    }
}

/// What a staged leaf rotation changed and what it can roll back to.
#[derive(Debug, Clone)]
pub struct Rotation {
    /// The active generation after the swap.
    pub generation: Generation,
    /// The generation directory name that was active before the swap, when one
    /// existed. Used by the apply step to restore the previous leaves.
    pub previous: Option<String>,
    /// The active generation directory name now.
    pub current: String,
}

/// The CA certificate path inside `dir`.
pub fn ca_cert_path(dir: &Path) -> PathBuf {
    dir.join(CA_CERT_FILE)
}

/// The CA key path inside `dir`.
pub fn ca_key_path(dir: &Path) -> PathBuf {
    dir.join(CA_KEY_FILE)
}

/// The trust bundle path inside `dir`.
pub fn bundle_path(dir: &Path) -> PathBuf {
    dir.join(BUNDLE_FILE)
}

/// The certificate path for one inventory service.
pub fn leaf_cert_path(dir: &Path, service: &str) -> PathBuf {
    dir.join(format!("{service}.crt"))
}

/// The private key path for one inventory service.
pub fn leaf_key_path(dir: &Path, service: &str) -> PathBuf {
    dir.join(format!("{service}.key"))
}

/// Generate a root CA and one leaf per [`SERVICES`] entry.
///
/// `force` is the only way to replace an existing root. Without it, finding
/// `ca.crt` or `ca.key` is an error rather than an overwrite: replacing the
/// root silently untrusts every leaf already mounted into a running service.
pub fn init(dir: &Path, force: bool) -> Result<Generation, Error> {
    let ca_cert = ca_cert_path(dir);
    let ca_key = ca_key_path(dir);
    // Check before touching the directory: a refused init must not change the
    // mode of a directory it will not write to.
    if !force && (ca_cert.exists() || ca_key.exists()) {
        return Err(Error::AlreadyInitialized {
            dir: dir.to_path_buf(),
        });
    }
    ensure_private_dir(dir)?;
    let _lock = lock_generations(dir)?;
    let mut migration_warning = None;
    if force && dir_has_tls_files(dir) {
        let (_, warning) = ensure_layout(dir)?;
        migration_warning = warning;
    }

    let result = (|| -> Result<Generation, Error> {
        let (params, key) = generate_ca()?;
        let certificate = params.self_signed(&key)?;
        let cert_pem = certificate.pem();
        let key_pem = key.serialize_pem();
        let issuer = Issuer::from_params(&params, key);
        let root_fingerprint = pem_cert_blocks(&cert_pem)
            .ok()
            .and_then(|blocks| blocks.into_iter().next())
            .map(|(_, der)| crate::lifecycle::sha256_hex(&der));

        let staged = stage_generation(dir, |gen_dir| {
            write_private(&gen_dir.join(CA_KEY_FILE), key_pem.as_bytes())?;
            write_certificate(&gen_dir.join(CA_CERT_FILE), &cert_pem)?;
            write_certificate(&gen_dir.join(BUNDLE_FILE), &bundle_pem(&cert_pem))?;
            issue_all_into_at(gen_dir, &issuer, time::OffsetDateTime::now_utc())?;
            write_staging(gen_dir)?;
            Ok(())
        })?;
        let mut generation = to_generation(dir, &staged);
        generation.audit_warning = crate::audit::warning(crate::audit::record(
            dir,
            crate::audit::AuditFields::new("issue", "ok")
                .generation(Some(&staged.id))
                .root_fingerprint(root_fingerprint.as_deref())
                .detail(Some("generated the internal CA and service leaves")),
        ));
        Ok(generation)
    })();
    result.map_err(|error| attach_warning(error, migration_warning))
}

/// Reissue every leaf from the CA already in `dir`, leaving the root and its
/// key byte-identical.
///
/// The new generation is staged as a directory, then swapped in atomically so
/// a new certificate is never seen beside an old key. The previous generation
/// stays on disk for [`rollback_generation`]. The bundle is rewritten too, from
/// the unchanged root, so a rotation repairs a missing or truncated
/// `bundle.crt` instead of leaving it stale.
pub fn rotate(dir: &Path) -> Result<Generation, Error> {
    Ok(rotate_generation(dir)?.generation)
}

/// Reissue every leaf into a new generation and return the generation names
/// the caller needs to keep or roll back to.
pub fn rotate_generation(dir: &Path) -> Result<Rotation, Error> {
    rotate_generation_at(dir, time::OffsetDateTime::now_utc())
}

/// The same rotation with an explicit issuance clock, so a renewal driven by a
/// fixed clock issues leaves valid from that clock.
pub fn rotate_generation_at(dir: &Path, now: time::OffsetDateTime) -> Result<Rotation, Error> {
    ensure_private_dir(dir)?;
    let _lock = lock_generations(dir)?;
    rotate_generation_at_locked(dir, now, &[])
}

/// Rotation body for a caller that already holds the generation lock.
///
/// `retain` names extra generations that must survive pruning — for example
/// the last generation the running services accepted, which a staged change
/// may have left behind the active one.
pub(crate) fn rotate_generation_at_locked(
    dir: &Path,
    now: time::OffsetDateTime,
    retain: &[&str],
) -> Result<Rotation, Error> {
    let ca_cert = ca_cert_path(dir);
    let ca_key = ca_key_path(dir);
    match (ca_cert.exists(), ca_key.exists()) {
        (true, true) => {}
        (true, false) => {
            return Err(Error::IncompleteCa {
                dir: dir.to_path_buf(),
            })
        }
        _ => {
            return Err(Error::MissingCa {
                dir: dir.to_path_buf(),
            })
        }
    }

    let (migrated_or_current, migration_warning) = ensure_layout(dir)?;
    let result = (|| -> Result<Rotation, Error> {
        let previous = migrated_or_current.or_else(|| current_generation_id(dir));
        let ca = load_ca(dir)?;
        let key = KeyPair::from_pem(&ca.key_pem).map_err(|source| Error::CaKey {
            path: ca_key.clone(),
            source,
        })?;
        let issuer =
            Issuer::from_ca_cert_pem(&ca.active_cert_pem, key).map_err(|source| Error::CaCert {
                path: ca_cert.clone(),
                source,
            })?;

        // Rollover metadata belongs to the generation whose root it describes, so
        // a leaf rotation carries the record into its own generation in the same
        // publication step.
        let rollover = fs::read(active_generation_root(dir).join(ROLLOVER_FILE)).ok();
        let staged = stage_generation(dir, |gen_dir| {
            write_private(&gen_dir.join(CA_KEY_FILE), ca.key_pem.as_bytes())?;
            write_certificate(&gen_dir.join(CA_CERT_FILE), &ca.all_cert_pem)?;
            write_certificate(&gen_dir.join(BUNDLE_FILE), &bundle_pem(&ca.all_cert_pem))?;
            if let Some(previous) = &ca.previous_cert_pem {
                write_certificate(&gen_dir.join(PREVIOUS_CA_FILE), previous)?;
            }
            if let Some(rollover) = &rollover {
                write_certificate(
                    &gen_dir.join(ROLLOVER_FILE),
                    &String::from_utf8_lossy(rollover),
                )?;
            }
            issue_all_into_at(gen_dir, &issuer, now)?;
            write_staging(gen_dir)?;
            Ok(())
        })?;
        let mut keep: Vec<&str> = vec![&staged.id];
        if let Some(previous) = &previous {
            keep.push(previous);
        }
        for id in retain {
            if is_generation_id(id) && !keep.contains(id) {
                keep.push(id);
            }
        }
        prune_generations(dir, &keep);
        let root_fingerprint = crate::lifecycle::certificate_fingerprint(&ca.active_cert_pem);
        let mut generation = to_generation(dir, &staged);
        generation.audit_warning = crate::audit::warning(crate::audit::record(
            dir,
            crate::audit::AuditFields::new("rotate", "ok")
                .generation(Some(&staged.id))
                .previous_generation(previous.as_deref())
                .root_fingerprint(root_fingerprint.as_deref())
                .detail(Some("reissued every leaf from the active root")),
        ));
        Ok(Rotation {
            generation,
            previous,
            current: staged.id,
        })
    })();
    result.map_err(|error| attach_warning(error, migration_warning))
}

/// Rotate while the caller already holds [`TlsLock`] for `dir`.
pub fn rotate_generation_locked(dir: &Path) -> Result<Rotation, Error> {
    rotate_generation_at_locked(dir, time::OffsetDateTime::now_utc(), &[])
}

/// Rotate while holding the lock and keep the named extra generations.
pub fn rotate_generation_keeping_locked(dir: &Path, retain: &[&str]) -> Result<Rotation, Error> {
    rotate_generation_at_locked(dir, time::OffsetDateTime::now_utc(), retain)
}

/// Restore the active symlink to a retained generation. Used when a reload or
/// health check rejects the new leaves. Returns a warning when the private
/// rollback succeeded but the public monitoring copy could not be refreshed.
pub fn rollback_generation(dir: &Path, previous_id: &str) -> Result<Option<String>, Error> {
    let _lock = lock_generations(dir)?;
    rollback_generation_locked(dir, previous_id)
}

/// The rollback body for a caller that already holds [`TlsLock`] for `dir`.
pub fn rollback_generation_locked(dir: &Path, previous_id: &str) -> Result<Option<String>, Error> {
    let gen_dir = dir.join(GENERATIONS_DIR).join(previous_id);
    if !gen_dir.is_dir() {
        return Err(Error::MissingGeneration {
            dir: dir.to_path_buf(),
            id: previous_id.to_string(),
        });
    }
    let previous = current_generation_id(dir);
    let publish = (|| -> Result<(), Error> {
        replace_current_link(dir, previous_id)?;
        ensure_links(dir, &gen_dir)?;
        Ok(())
    })();
    if let Err(error) = publish {
        if let Some(previous) = previous {
            if previous != previous_id {
                let previous_dir = dir.join(GENERATIONS_DIR).join(&previous);
                if previous_dir.is_dir()
                    && replace_current_link(dir, &previous).is_ok()
                    && ensure_links(dir, &previous_dir).is_ok()
                {
                    // The failed rollback left the active generation unchanged.
                }
            }
        }
        return Err(error);
    }
    // Restore the monitoring copy after the private rollback succeeds; a
    // stale or unavailable monitoring mount must not keep a failed generation
    // active for the services. Return its warning so the caller can report it.
    let public_warning = refresh_public_best_effort(dir, &gen_dir, None);
    Ok(public_warning)
}

/// Build the bundle body: Mozilla's roots followed by the deployment's CA.
///
/// Exposed so a test — or a future writer that ships the bundle into a secret
/// store instead of a file — does not have to reimplement the ordering.
pub fn bundle_pem(ca_cert_pem: &str) -> String {
    let mut out = String::new();
    for der in webpki_root_certs::TLS_SERVER_ROOT_CERTS {
        out.push_str(&pem::encode(&pem::Pem::new("CERTIFICATE", der.as_ref())));
    }
    out.push_str(ca_cert_pem);
    if !out.ends_with('\n') {
        out.push('\n');
    }
    out
}

/// How many public roots [`bundle_pem`] writes before the internal CA.
pub fn public_root_count() -> usize {
    webpki_root_certs::TLS_SERVER_ROOT_CERTS.len()
}

pub(crate) fn generate_ca() -> Result<(CertificateParams, KeyPair), Error> {
    generate_ca_at(time::OffsetDateTime::now_utc())
}

pub(crate) fn generate_ca_at(
    now: time::OffsetDateTime,
) -> Result<(CertificateParams, KeyPair), Error> {
    let mut params = CertificateParams::default();
    params.is_ca = IsCa::Ca(BasicConstraints::Unconstrained);
    params.key_usages = vec![KeyUsagePurpose::KeyCertSign, KeyUsagePurpose::CrlSign];
    let mut name = DistinguishedName::new();
    name.push(DnType::CommonName, "Marula Internal CA");
    name.push(DnType::OrganizationName, "Marula");
    params.distinguished_name = name;
    params.not_before = now - time::Duration::hours(NOT_BEFORE_SKEW_HOURS);
    params.not_after = now + time::Duration::days(CA_VALIDITY_DAYS);
    let key = KeyPair::generate()?;
    Ok((params, key))
}

/// Issue one certificate per inventory service from `issuer`.
pub(crate) fn issue_all_into_at(
    dir: &Path,
    issuer: &Issuer<'_, KeyPair>,
    now: time::OffsetDateTime,
) -> Result<Vec<Leaf>, Error> {
    let mut leaves = Vec::with_capacity(SERVICES.len());
    for service in SERVICES {
        let key = KeyPair::generate()?;
        let params = leaf_params_at(service, now)?;
        let certificate: Certificate = params.signed_by(&key, issuer)?;

        let cert_path = leaf_cert_path(dir, service.name);
        let key_path = leaf_key_path(dir, service.name);
        write_private(&key_path, key.serialize_pem().as_bytes())?;
        write_certificate(&cert_path, &certificate.pem())?;

        leaves.push(Leaf {
            service: service.name,
            dns_names: service.dns_names.iter().map(|s| (*s).to_owned()).collect(),
            cert: cert_path,
            key: key_path,
        });
    }
    Ok(leaves)
}

pub(crate) struct StagedGeneration {
    pub(crate) id: String,
    pub(crate) public_warning: Option<String>,
}

fn generations_dir(dir: &Path) -> PathBuf {
    dir.join(GENERATIONS_DIR)
}

pub(crate) fn current_generation_id(dir: &Path) -> Option<String> {
    let target = fs::read_link(dir.join(CURRENT_LINK)).ok()?;
    target
        .file_name()
        .and_then(|name| name.to_str())
        .map(str::to_owned)
}

/// A generation directory name this crate would accept as a single path
/// component. Retained names come from the lock-protected directory, but a
/// caller-supplied one must never name a parent or an absolute path.
pub(crate) fn is_generation_id(id: &str) -> bool {
    !id.is_empty()
        && id != "."
        && id != ".."
        && !id.starts_with('.')
        && !id.contains('/')
        && !id.contains('\\')
}

/// The directory a read should use for one consistent certificate snapshot.
///
/// With the generation layout this is the `generations/<id>` directory the
/// `current` link names, resolved once. A legacy or absent layout reads `dir`
/// itself. Callers that need the snapshot to stay put while they read hold the
/// generation lock around this call.
pub(crate) fn active_generation_root(dir: &Path) -> PathBuf {
    let link = dir.join(CURRENT_LINK);
    let Ok(target) = fs::read_link(&link) else {
        return dir.to_path_buf();
    };
    let resolved = if target.is_absolute() {
        target
    } else {
        dir.join(target)
    };
    if resolved.is_dir() {
        resolved
    } else {
        dir.to_path_buf()
    }
}

fn dir_has_tls_files(dir: &Path) -> bool {
    if !dir.is_dir() {
        return false;
    }
    let known = dir.join(CA_CERT_FILE).exists()
        || dir.join(CA_KEY_FILE).exists()
        || dir.join(BUNDLE_FILE).exists()
        || SERVICES.iter().any(|service| {
            leaf_cert_path(dir, service.name).exists() || leaf_key_path(dir, service.name).exists()
        });
    known || fs::symlink_metadata(dir.join(STAGING_DIR)).is_ok()
}

fn fresh_generation_id(dir: &Path) -> Result<String, Error> {
    let base = format!("{:012}", time::OffsetDateTime::now_utc().unix_timestamp());
    for attempt in 1..=1000_u16 {
        let id = if attempt == 1 {
            base.clone()
        } else {
            format!("{base}-{attempt}")
        };
        if !generations_dir(dir).join(&id).exists() {
            return Ok(id);
        }
    }
    Err(Error::Io {
        action: "allocate a generation directory under",
        path: generations_dir(dir),
        source: std::io::Error::new(
            std::io::ErrorKind::AlreadyExists,
            "1000 generation names taken in this second",
        ),
    })
}

#[cfg(unix)]
fn symlink_relative(target: &str, link: &Path) -> std::io::Result<()> {
    std::os::unix::fs::symlink(target, link)
}

#[cfg(windows)]
fn symlink_relative(target: &str, link: &Path) -> std::io::Result<()> {
    std::os::windows::fs::symlink_dir(target, link)
}

fn replace_current_link(dir: &Path, id: &str) -> Result<(), Error> {
    let link = dir.join(CURRENT_LINK);
    let target = format!("{GENERATIONS_DIR}/{id}");
    let temporary = dir.join(format!(".current-{}.tmp", std::process::id()));
    let _ = fs::remove_file(&temporary);
    symlink_relative(&target, &temporary).map_err(|source| Error::Io {
        action: "create the symlink",
        path: temporary.clone(),
        source,
    })?;
    #[cfg(windows)]
    {
        let _ = fs::remove_file(&link);
    }
    if let Err(source) = fs::rename(&temporary, &link) {
        let _ = fs::remove_file(&temporary);
        return Err(Error::Io {
            action: "swap the symlink",
            path: link,
            source,
        });
    }
    Ok(())
}

/// Point every top-level name at `<dir>/current/<name>` and drop stale links.
fn ensure_links(dir: &Path, gen_dir: &Path) -> Result<(), Error> {
    let mut names = Vec::new();
    let entries = fs::read_dir(gen_dir).map_err(|source| Error::Io {
        action: "read",
        path: gen_dir.to_path_buf(),
        source,
    })?;
    for entry in entries.flatten() {
        if let Some(name) = entry.file_name().to_str() {
            if name == PUBLIC_DIR {
                // `public` is a stable directory with its own generation
                // pointer; never replace it with a top-level `current` link.
                continue;
            }
            names.push(name.to_string());
        }
    }
    for name in &names {
        let link = dir.join(name);
        let target = format!("{CURRENT_LINK}/{name}");
        let temporary = dir.join(format!(".link-{name}-{}.tmp", std::process::id()));
        let _ = fs::remove_file(&temporary);
        symlink_relative(&target, &temporary).map_err(|source| Error::Io {
            action: "create the symlink",
            path: temporary.clone(),
            source,
        })?;
        if let Ok(metadata) = fs::symlink_metadata(&link) {
            if metadata.is_dir() && !metadata.file_type().is_symlink() {
                fs::remove_dir_all(&link).map_err(|source| Error::Io {
                    action: "replace the directory",
                    path: link.clone(),
                    source,
                })?;
            }
        }
        #[cfg(windows)]
        {
            let _ = fs::remove_file(&link);
        }
        if let Err(source) = fs::rename(&temporary, &link) {
            let _ = fs::remove_file(&temporary);
            return Err(Error::Io {
                action: "replace the link",
                path: link,
                source,
            });
        }
    }
    if let Ok(entries) = fs::read_dir(dir) {
        for entry in entries.flatten() {
            let path = entry.path();
            let Ok(metadata) = fs::symlink_metadata(&path) else {
                continue;
            };
            if !metadata.file_type().is_symlink() {
                continue;
            }
            let Ok(target) = fs::read_link(&path) else {
                continue;
            };
            let Some(target_text) = target.to_str() else {
                continue;
            };
            let name = entry.file_name();
            let Some(name) = name.to_str() else {
                continue;
            };
            if target_text.starts_with(&format!("{CURRENT_LINK}/"))
                && !names.iter().any(|kept| kept == name)
            {
                let _ = fs::remove_file(&path);
            }
        }
    }
    Ok(())
}

fn copy_entry(source_path: &Path, target: &Path, private: bool) -> Result<(), Error> {
    let bytes = fs::read(source_path).map_err(|source| Error::Io {
        action: "read",
        path: source_path.to_path_buf(),
        source,
    })?;
    if private {
        write_private(target, &bytes)
    } else {
        let text = String::from_utf8_lossy(&bytes);
        write_certificate(target, &text)
    }
}

fn ensure_layout(dir: &Path) -> Result<(Option<String>, Option<String>), Error> {
    if fs::symlink_metadata(dir.join(CURRENT_LINK)).is_ok() {
        return Ok((current_generation_id(dir), None));
    }
    if !dir_has_tls_files(dir) {
        return Ok((None, None));
    }
    let id = fresh_generation_id(dir)?;
    let gens = generations_dir(dir);
    create_private_dir(&gens)?;
    let gen_dir = gens.join(&id);
    create_private_dir(&gen_dir)?;
    let legacy_names = [CA_CERT_FILE, CA_KEY_FILE, BUNDLE_FILE, PREVIOUS_CA_FILE];
    for name in legacy_names {
        let source = dir.join(name);
        if source.is_file() {
            let private = name == CA_KEY_FILE || name.ends_with(".key");
            copy_entry(&source, &gen_dir.join(name), private)?;
        }
    }
    for service in SERVICES {
        for (file, private) in [
            (leaf_cert_path(dir, service.name), false),
            (leaf_key_path(dir, service.name), true),
        ] {
            if file.is_file() {
                let name = file.file_name().unwrap_or_default();
                copy_entry(&file, &gen_dir.join(name), private)?;
            }
        }
    }
    let legacy_staging = dir.join(STAGING_DIR);
    if legacy_staging.is_dir()
        && !fs::symlink_metadata(&legacy_staging).is_ok_and(|m| m.file_type().is_symlink())
    {
        write_staging(&gen_dir)?;
    }
    let publish = (|| -> Result<(), Error> {
        replace_current_link(dir, &id)?;
        ensure_links(dir, &gen_dir)?;
        Ok(())
    })();
    publish?;
    let public_warning = if gen_dir.join(CA_CERT_FILE).is_file() {
        refresh_public_best_effort(dir, &gen_dir, Some(&id))
    } else {
        None
    };
    Ok((Some(id), public_warning))
}

pub(crate) fn stage_generation(
    dir: &Path,
    build: impl FnOnce(&Path) -> Result<(), Error>,
) -> Result<StagedGeneration, Error> {
    ensure_private_dir(dir)?;
    let gens = generations_dir(dir);
    create_private_dir(&gens)?;
    let id = fresh_generation_id(dir)?;
    let staging = gens.join(format!(".staging-{id}-{}", std::process::id()));
    let _ = fs::remove_dir_all(&staging);
    create_private_dir(&staging)?;
    if let Err(error) = build(&staging) {
        let _ = fs::remove_dir_all(&staging);
        return Err(error);
    }
    let final_dir = gens.join(&id);
    if let Err(source) = fs::rename(&staging, &final_dir) {
        let _ = fs::remove_dir_all(&staging);
        return Err(Error::Io {
            action: "publish the generation",
            path: final_dir,
            source,
        });
    }
    let previous = current_generation_id(dir);
    let publish = (|| -> Result<(), Error> {
        replace_current_link(dir, &id)?;
        ensure_links(dir, &final_dir)?;
        Ok(())
    })();
    if let Err(error) = publish {
        // Publication already moved `current`, and a top-level name may have
        // been updated. Put the previous publication back so the error the
        // caller sees describes a tree that did not change, then drop the
        // unpublished generation only when the restore held.
        let restored = match previous.as_deref() {
            Some(previous) => {
                let previous_dir = gens.join(previous);
                previous_dir.is_dir()
                    && replace_current_link(dir, previous).is_ok()
                    && ensure_links(dir, &previous_dir).is_ok()
            }
            None => {
                let _ = fs::remove_file(dir.join(CURRENT_LINK));
                remove_current_links(dir);
                true
            }
        };
        if restored {
            let _ = fs::remove_dir_all(&final_dir);
        }
        return Err(error);
    }
    // The private generation is active and apply can proceed. The monitoring
    // copy is best-effort: its failure is reported, not allowed to undo the
    // certificate replacement or require a rollback.
    let public_warning = refresh_public_best_effort(dir, &final_dir, Some(&id));
    Ok(StagedGeneration { id, public_warning })
}

/// Removes top-level links that point through `current/` after an aborted
/// first publication, leaving every real file the operator placed alone.
fn remove_current_links(dir: &Path) {
    let Ok(entries) = fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        let Ok(metadata) = fs::symlink_metadata(&path) else {
            continue;
        };
        if !metadata.file_type().is_symlink() {
            continue;
        }
        let Ok(target) = fs::read_link(&path) else {
            continue;
        };
        if target.to_string_lossy().starts_with("current/") {
            let _ = fs::remove_file(&path);
        }
    }
}

pub(crate) fn prune_generations(dir: &Path, keep: &[&str]) {
    let Ok(entries) = fs::read_dir(generations_dir(dir)) else {
        return;
    };
    for entry in entries.flatten() {
        let Ok(name) = entry.file_name().into_string() else {
            continue;
        };
        if name.starts_with('.') || keep.contains(&name.as_str()) {
            continue;
        }
        let _ = fs::remove_dir_all(entry.path());
    }
}

pub(crate) fn to_generation(dir: &Path, staged: &StagedGeneration) -> Generation {
    let leaves = SERVICES
        .iter()
        .map(|service| Leaf {
            service: service.name,
            dns_names: service.dns_names.iter().map(|s| (*s).to_owned()).collect(),
            cert: leaf_cert_path(dir, service.name),
            key: leaf_key_path(dir, service.name),
        })
        .collect();
    let _ = staged;
    Generation {
        dir: dir.to_path_buf(),
        ca_cert: ca_cert_path(dir),
        ca_key: ca_key_path(dir),
        bundle: bundle_path(dir),
        leaves,
        audit_warning: None,
        public_warning: staged.public_warning.clone(),
    }
}

/// The active CA and any previous root still trusted during a staged rollover.
pub(crate) struct LoadedCa {
    pub active_cert_pem: String,
    pub all_cert_pem: String,
    pub previous_cert_pem: Option<String>,
    pub key_pem: String,
}

pub(crate) fn pem_cert_blocks(text: &str) -> Result<Vec<(String, Vec<u8>)>, Error> {
    let blocks = pem::parse_many(text).map_err(|error| Error::Malformed {
        path: PathBuf::new(),
        kind: "certificate PEM",
        reason: error.to_string(),
    })?;
    Ok(blocks
        .into_iter()
        .filter(|block| block.tag() == "CERTIFICATE")
        .map(|block| {
            let der = block.contents().to_vec();
            (pem::encode(&block), der)
        })
        .collect())
}

pub(crate) fn cert_public_raw(der: &[u8]) -> Result<Vec<u8>, String> {
    let (_, cert) = x509_parser::parse_x509_certificate(der)
        .map_err(|error| format!("not an X.509 certificate: {error}"))?;
    Ok(cert.public_key().subject_public_key.data.to_vec())
}

pub(crate) fn load_ca(dir: &Path) -> Result<LoadedCa, Error> {
    let cert_path = ca_cert_path(dir);
    let key_path = ca_key_path(dir);
    if !cert_path.exists() {
        return Err(Error::MissingFile { path: cert_path });
    }
    if !key_path.exists() {
        return Err(Error::MissingFile { path: key_path });
    }
    let cert_text = read_text(&cert_path, "read")?;
    let key_pem = read_text(&key_path, "read")?;
    let certs = pem_cert_blocks(&cert_text).map_err(|error| Error::Malformed {
        path: cert_path.clone(),
        kind: "certificate",
        reason: error.to_string(),
    })?;
    if certs.is_empty() {
        return Err(Error::Malformed {
            path: cert_path,
            kind: "CA certificate",
            reason: "no CERTIFICATE block".to_string(),
        });
    }
    let key = KeyPair::from_pem(&key_pem).map_err(|source| Error::CaKey {
        path: key_path.clone(),
        source,
    })?;
    let key_raw = key.public_key_raw().to_vec();
    let active_idx = certs
        .iter()
        .position(|(_, der)| cert_public_raw(der).ok().as_deref() == Some(key_raw.as_slice()))
        .ok_or(Error::CaPairMismatch {
            cert: cert_path,
            key: key_path,
        })?;
    let mut ordered = vec![certs[active_idx].clone()];
    for (index, cert) in certs.iter().enumerate() {
        if index != active_idx {
            ordered.push(cert.clone());
        }
    }
    let previous_path = dir.join(PREVIOUS_CA_FILE);
    if let Ok(previous_text) = fs::read_to_string(&previous_path) {
        if let Ok(previous) = pem_cert_blocks(&previous_text) {
            for cert in previous {
                if !ordered.iter().any(|(_, der)| der == &cert.1) {
                    ordered.push(cert);
                }
            }
        }
    }
    let active_cert_pem = ordered[0].0.clone();
    let all_cert_pem = ordered
        .iter()
        .map(|(pem, _)| pem.clone())
        .collect::<String>();
    let previous_cert_pem = (ordered.len() > 1).then(|| {
        ordered[1..]
            .iter()
            .map(|(pem, _)| pem.clone())
            .collect::<String>()
    });
    Ok(LoadedCa {
        active_cert_pem,
        all_cert_pem,
        previous_cert_pem,
        key_pem,
    })
}

/// Write the public copy of the leaves, the CA certificate and the public
/// trust bundle that the TLS copy one-shots mount. The CA private key is
/// deliberately absent.
pub(crate) fn write_staging(gen_dir: &Path) -> Result<(), Error> {
    let staging = gen_dir.join(STAGING_DIR);
    let temporary = gen_dir.join(format!(".staging-{}", std::process::id()));
    let _ = fs::remove_dir_all(&temporary);
    create_private_dir(&temporary)?;
    if gen_dir.join(CA_CERT_FILE).is_file() {
        copy_entry(
            &gen_dir.join(CA_CERT_FILE),
            &temporary.join(CA_CERT_FILE),
            false,
        )?;
    }
    if gen_dir.join(BUNDLE_FILE).is_file() {
        copy_entry(
            &gen_dir.join(BUNDLE_FILE),
            &temporary.join(BUNDLE_FILE),
            false,
        )?;
    }
    for service in SERVICES {
        let cert = leaf_cert_path(gen_dir, service.name);
        let key = leaf_key_path(gen_dir, service.name);
        if cert.is_file() {
            copy_entry(
                &cert,
                &temporary.join(format!("{}.crt", service.name)),
                false,
            )?;
        }
        if key.is_file() {
            copy_entry(&key, &temporary.join(format!("{}.key", service.name)), true)?;
        }
    }
    if staging.exists() || fs::symlink_metadata(&staging).is_ok() {
        let metadata = fs::symlink_metadata(&staging).map_err(|source| Error::Io {
            action: "read the metadata of",
            path: staging.clone(),
            source,
        })?;
        if metadata.is_dir() {
            fs::remove_dir_all(&staging).map_err(|source| Error::Io {
                action: "replace",
                path: staging.clone(),
                source,
            })?;
        } else {
            fs::remove_file(&staging).map_err(|source| Error::Io {
                action: "replace",
                path: staging.clone(),
                source,
            })?;
        }
    }
    fs::rename(&temporary, &staging).map_err(|source| Error::Io {
        action: "publish staging",
        path: staging,
        source,
    })?;
    Ok(())
}

struct PreparedPublic {
    id: String,
    dir: PathBuf,
}

fn public_root(dir: &Path) -> PathBuf {
    dir.join(PUBLIC_DIR)
}

fn public_generations_dir(dir: &Path) -> PathBuf {
    public_root(dir).join(GENERATIONS_DIR)
}

/// Create the stable `public` mount root if it is absent and remove the old
/// top-level `public -> current/public` symlink from an earlier layout.
fn ensure_public_root(dir: &Path) -> Result<(), Error> {
    let root = public_root(dir);
    if let Ok(metadata) = fs::symlink_metadata(&root) {
        if metadata.file_type().is_symlink() {
            fs::remove_file(&root).map_err(|source| Error::Io {
                action: "replace the legacy public link",
                path: root.clone(),
                source,
            })?;
        } else if !metadata.is_dir() {
            fs::remove_file(&root).map_err(|source| Error::Io {
                action: "replace the non-directory public path",
                path: root.clone(),
                source,
            })?;
        }
    }
    fs::create_dir_all(&root).map_err(|source| Error::Io {
        action: "create",
        path: root.clone(),
        source,
    })?;
    set_mode(&root, 0o755)?;
    let gens = public_generations_dir(dir);
    fs::create_dir_all(&gens).map_err(|source| Error::Io {
        action: "create",
        path: gens.clone(),
        source,
    })?;
    set_mode(&gens, 0o755)
}

fn public_current_id(dir: &Path) -> Option<String> {
    let target = fs::read_link(public_root(dir).join(CURRENT_LINK)).ok()?;
    target
        .file_name()
        .and_then(|name| name.to_str())
        .map(str::to_owned)
}

fn unique_public_id(dir: &Path, preferred: Option<&str>) -> Result<String, Error> {
    let gens = public_generations_dir(dir);
    if let Some(id) = preferred {
        if is_generation_id(id) && !gens.join(id).exists() {
            return Ok(id.to_owned());
        }
    }
    let base = format!("{:012}", time::OffsetDateTime::now_utc().unix_timestamp());
    for attempt in 1..=1000_u16 {
        let id = if attempt == 1 {
            base.clone()
        } else {
            format!("{base}-{attempt}")
        };
        if !gens.join(&id).exists() {
            return Ok(id);
        }
    }
    Err(Error::Io {
        action: "allocate a public certificate snapshot under",
        path: gens,
        source: std::io::Error::new(
            std::io::ErrorKind::AlreadyExists,
            "1000 public snapshot names taken in this second",
        ),
    })
}

/// Prepare one public certificate snapshot under the stable `public` directory:
/// `ca.crt` and each service leaf, no private keys, directory mode `0755`.
fn prepare_public_generation(
    dir: &Path,
    source: &Path,
    preferred_id: Option<&str>,
) -> Result<PreparedPublic, Error> {
    ensure_public_root(dir)?;
    let id = unique_public_id(dir, preferred_id)?;
    let gens = public_generations_dir(dir);
    let temporary = gens.join(format!(".staging-{id}-{}", std::process::id()));
    let _ = fs::remove_dir_all(&temporary);
    let build = (|| -> Result<(), Error> {
        fs::create_dir_all(&temporary).map_err(|source| Error::Io {
            action: "create",
            path: temporary.clone(),
            source,
        })?;
        set_mode(&temporary, 0o755)?;
        if source.join(CA_CERT_FILE).is_file() {
            copy_entry(
                &source.join(CA_CERT_FILE),
                &temporary.join(CA_CERT_FILE),
                false,
            )?;
        }
        for service in SERVICES {
            let cert = leaf_cert_path(source, service.name);
            if cert.is_file() {
                copy_entry(
                    &cert,
                    &temporary.join(format!("{}.crt", service.name)),
                    false,
                )?;
            }
        }
        Ok(())
    })();
    if let Err(error) = build {
        let _ = fs::remove_dir_all(&temporary);
        return Err(error);
    }
    let target = gens.join(&id);
    fs::rename(&temporary, &target).map_err(|source| {
        let _ = fs::remove_dir_all(&temporary);
        Error::Io {
            action: "publish the public certificate copy",
            path: target.clone(),
            source,
        }
    })?;
    Ok(PreparedPublic { id, dir: target })
}

fn replace_public_area_link(root: &Path, name: &str, target: &str) -> Result<(), Error> {
    let link = root.join(name);
    let temporary = root.join(format!(".link-{name}-{}.tmp", std::process::id()));
    let _ = fs::remove_file(&temporary);
    symlink_relative(target, &temporary).map_err(|source| Error::Io {
        action: "create the symlink",
        path: temporary.clone(),
        source,
    })?;
    if let Ok(metadata) = fs::symlink_metadata(&link) {
        if metadata.is_dir() && !metadata.file_type().is_symlink() {
            fs::remove_dir_all(&link).map_err(|source| Error::Io {
                action: "replace the directory",
                path: link.clone(),
                source,
            })?;
        }
    }
    #[cfg(windows)]
    {
        let _ = fs::remove_file(&link);
    }
    if let Err(source) = fs::rename(&temporary, &link) {
        let _ = fs::remove_file(&temporary);
        return Err(Error::Io {
            action: "replace the link",
            path: link,
            source,
        });
    }
    Ok(())
}

fn replace_public_current(dir: &Path, id: &str) -> Result<(), Error> {
    replace_public_area_link(
        &public_root(dir),
        CURRENT_LINK,
        &format!("{GENERATIONS_DIR}/{id}"),
    )
}

fn ensure_public_entry_links(dir: &Path) -> Result<(), Error> {
    let root = public_root(dir);
    let mut names = vec![CA_CERT_FILE.to_string()];
    for service in SERVICES {
        names.push(format!("{}.crt", service.name));
    }
    for name in names {
        replace_public_area_link(&root, &name, &format!("{CURRENT_LINK}/{name}"))?;
    }
    Ok(())
}

fn prune_public_generations(dir: &Path, keep: &[&str]) {
    let Ok(entries) = fs::read_dir(public_generations_dir(dir)) else {
        return;
    };
    for entry in entries.flatten() {
        let Ok(name) = entry.file_name().into_string() else {
            continue;
        };
        if name.starts_with('.') || keep.contains(&name.as_str()) {
            continue;
        }
        let _ = fs::remove_dir_all(entry.path());
    }
}

fn publish_public_prepared(dir: &Path, prepared: &PreparedPublic) -> Result<(), Error> {
    ensure_public_root(dir)?;
    ensure_public_entry_links(dir)?;
    let previous = public_current_id(dir);
    replace_public_current(dir, &prepared.id)?;
    let mut keep = vec![prepared.id.as_str()];
    if let Some(previous) = previous.as_deref() {
        if previous != prepared.id {
            keep.push(previous);
        }
    }
    prune_public_generations(dir, &keep);
    Ok(())
}

/// Refresh the monitoring certificate copy without letting it block private
/// certificate publication or rollback. Returns an operator warning when the
/// copy could not be prepared or published.
fn refresh_public_best_effort(
    dir: &Path,
    source: &Path,
    preferred_id: Option<&str>,
) -> Option<String> {
    let prepared = match prepare_public_generation(dir, source, preferred_id) {
        Ok(prepared) => prepared,
        Err(error) => {
            return Some(format!(
                "the public TLS certificate copy was not refreshed: {error}"
            ))
        }
    };
    if let Err(error) = publish_public_prepared(dir, &prepared) {
        let _ = fs::remove_dir_all(&prepared.dir);
        return Some(format!(
            "the public TLS certificate copy was not refreshed: {error}"
        ));
    }
    None
}

/// Replace the top-level link for `name` (used for the host `staging` link).
fn replace_public_link(dir: &Path, name: &str) -> Result<(), Error> {
    let link = dir.join(name);
    let temporary = dir.join(format!(".link-{name}-{}.tmp", std::process::id()));
    let _ = fs::remove_file(&temporary);
    symlink_relative(&format!("{CURRENT_LINK}/{name}"), &temporary).map_err(|source| {
        Error::Io {
            action: "create the symlink",
            path: temporary.clone(),
            source,
        }
    })?;
    if let Ok(metadata) = fs::symlink_metadata(&link) {
        if metadata.is_dir() && !metadata.file_type().is_symlink() {
            fs::remove_dir_all(&link).map_err(|source| Error::Io {
                action: "replace the directory",
                path: link.clone(),
                source,
            })?;
        }
    }
    if let Err(source) = fs::rename(&temporary, &link) {
        let _ = fs::remove_file(&temporary);
        return Err(Error::Io {
            action: "replace the link",
            path: link,
            source,
        });
    }
    Ok(())
}

/// Refresh the public staging directory without rotating any certificate.
///
/// The compose TLS copy one-shots mount only this directory, so an upgrade on
/// an install created before the staging directory existed can provide it
/// without reissuing leaves. The worker's public mount is a stable directory
/// whose `current` link is swapped atomically, so `sync` never detaches it.
/// Returns a warning when staging was refreshed but the monitoring copy could
/// not be.
pub fn sync_staging(dir: &Path) -> Result<Option<String>, Error> {
    ensure_private_dir(dir)?;
    let _lock = lock_generations(dir)?;
    let (_, migration_warning) = ensure_layout(dir)?;
    let result = (|| -> Result<Option<String>, Error> {
        if current_generation_id(dir).is_some() {
            let live = dir.join(CURRENT_LINK);
            write_staging(&live)?;
            replace_public_link(dir, STAGING_DIR)?;
            Ok(refresh_public_best_effort(dir, &live, None))
        } else {
            write_staging(dir)?;
            Ok(refresh_public_best_effort(dir, dir, None))
        }
    })();
    result.map_err(|error| attach_warning(error, migration_warning))
}

fn leaf_params_at(
    service: &ServiceIdentity,
    now: time::OffsetDateTime,
) -> Result<CertificateParams, Error> {
    let dns_names: Vec<String> = service.dns_names.iter().map(|s| (*s).to_owned()).collect();
    let mut params = CertificateParams::new(dns_names)?;
    params.is_ca = IsCa::NoCa;
    params.key_usages = vec![KeyUsagePurpose::DigitalSignature];
    params.extended_key_usages = vec![ExtendedKeyUsagePurpose::ServerAuth];
    params.use_authority_key_identifier_extension = true;
    let mut name = DistinguishedName::new();
    name.push(DnType::CommonName, service.name);
    params.distinguished_name = name;
    params.not_before = now - time::Duration::hours(NOT_BEFORE_SKEW_HOURS);
    params.not_after = now + time::Duration::days(LEAF_VALIDITY_DAYS);
    Ok(params)
}

/// Create `dir` if needed. A directory this call creates is `0700`; an
/// existing one keeps its mode and is refused when group or others can write
/// to it.
/// Holds the per-directory advisory lock across generation selection,
/// publication and pruning so two rotations cannot delete each other's active
/// generation.
pub struct TlsLock {
    _file: fs::File,
}

/// Hold the per-directory generation lock across a multi-step operation such
/// as a rotation followed by service application.
pub fn lock_dir(dir: &Path) -> Result<TlsLock, Error> {
    lock_generations(dir)
}

pub(crate) fn lock_generations(dir: &Path) -> Result<TlsLock, Error> {
    ensure_private_dir(dir)?;
    let path = dir.join(".generation.lock");
    let mut options = OpenOptions::new();
    options.read(true).write(true).create(true).truncate(false);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt as _;
        options.mode(0o600);
    }
    let file = options.open(&path).map_err(|source| Error::Io {
        action: "open the generation lock",
        path: path.clone(),
        source,
    })?;
    file.lock().map_err(|source| Error::Io {
        action: "lock the generation directory",
        path,
        source,
    })?;
    Ok(TlsLock { _file: file })
}

/// Create a private directory if it does not exist yet.
pub(crate) fn create_private_dir(path: &Path) -> Result<(), Error> {
    if path.exists() {
        return Ok(());
    }
    fs::create_dir_all(path).map_err(|source| Error::Io {
        action: "create",
        path: path.to_path_buf(),
        source,
    })?;
    set_mode(path, 0o700)
}

pub(crate) fn ensure_private_dir(dir: &Path) -> Result<(), Error> {
    if dir.exists() {
        let metadata = fs::metadata(dir).map_err(|source| Error::Io {
            action: "read the metadata of",
            path: dir.to_path_buf(),
            source,
        })?;
        if !metadata.is_dir() {
            return Err(Error::NotADirectory {
                path: dir.to_path_buf(),
            });
        }
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt as _;
            let mode = metadata.permissions().mode() & 0o777;
            if mode & 0o022 != 0 {
                return Err(Error::InsecureDirectory {
                    path: dir.to_path_buf(),
                    mode,
                });
            }
        }
        return Ok(());
    }

    fs::create_dir_all(dir).map_err(|source| Error::Io {
        action: "create",
        path: dir.to_path_buf(),
        source,
    })?;
    set_mode(dir, 0o700)
}

/// A public artefact: readable by the service user, not writable by anyone.
pub(crate) fn write_certificate(path: &Path, body: &str) -> Result<(), Error> {
    let body = body.replace("\r\n", "\n");
    fs::write(path, body).map_err(|source| Error::Io {
        action: "write",
        path: path.to_path_buf(),
        source,
    })?;
    set_mode(path, 0o644)
}

/// A private key: created `0600` and re-tightened even when the file already
/// existed, because `mode()` applies only at creation.
pub(crate) fn write_private(path: &Path, body: &[u8]) -> Result<(), Error> {
    let mut options = OpenOptions::new();
    options.write(true).create(true).truncate(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt as _;
        options.mode(0o600);
    }
    let body: std::borrow::Cow<'_, [u8]> = if body.windows(2).any(|pair| pair == b"\r\n") {
        let text = String::from_utf8_lossy(body);
        std::borrow::Cow::Owned(text.replace("\r\n", "\n").into_bytes())
    } else {
        std::borrow::Cow::Borrowed(body)
    };
    let mut file = options.open(path).map_err(|source| Error::Io {
        action: "write",
        path: path.to_path_buf(),
        source,
    })?;
    file.write_all(&body).map_err(|source| Error::Io {
        action: "write",
        path: path.to_path_buf(),
        source,
    })?;
    set_mode(path, 0o600)
}

fn read_text(path: &Path, action: &'static str) -> Result<String, Error> {
    fs::read_to_string(path).map_err(|source| Error::Io {
        action,
        path: path.to_path_buf(),
        source,
    })
}

#[cfg(unix)]
fn set_mode(path: &Path, mode: u32) -> Result<(), Error> {
    use std::os::unix::fs::PermissionsExt as _;
    fs::set_permissions(path, fs::Permissions::from_mode(mode)).map_err(|source| Error::Io {
        action: "set permissions on",
        path: path.to_path_buf(),
        source,
    })
}

#[cfg(not(unix))]
fn set_mode(_path: &Path, _mode: u32) -> Result<(), Error> {
    // Windows inherits the parent directory's ACL; the private-by-default
    // contract is a Unix one and the deploy targets are Linux containers.
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::BTreeSet;

    fn tempdir() -> tempfile::TempDir {
        tempfile::tempdir().expect("temporary directory")
    }

    fn pem_certificates(text: &str) -> Vec<Vec<u8>> {
        pem::parse_many(text)
            .expect("bundle parses as PEM")
            .into_iter()
            .filter(|block| block.tag() == "CERTIFICATE")
            .map(|block| block.contents().to_vec())
            .collect()
    }

    fn dns_sans(cert_pem: &str) -> BTreeSet<String> {
        let der = pem::parse(cert_pem).expect("leaf parses").into_contents();
        let (_, cert) = x509_parser::parse_x509_certificate(&der).expect("leaf is X.509");
        let san = cert
            .subject_alternative_name()
            .expect("SAN extension parses")
            .expect("leaf carries a SAN extension");
        san.value
            .general_names
            .iter()
            .filter_map(|name| match name {
                x509_parser::extensions::GeneralName::DNSName(dns) => Some((*dns).to_owned()),
                _ => None,
            })
            .collect()
    }

    #[test]
    fn leaf_sans_cover_the_service_inventory() {
        let dir = tempdir();
        let generation = init(dir.path(), false).expect("init");

        let mut all_names = BTreeSet::new();
        for leaf in &generation.leaves {
            let text = fs::read_to_string(&leaf.cert).expect("leaf cert");
            let sans = dns_sans(&text);
            let expected: BTreeSet<String> = leaf.dns_names.iter().cloned().collect();
            assert_eq!(sans, expected, "SANs for {}", leaf.service);
            all_names.extend(sans);
        }

        // The link names the inventory covers, before the Helm service names
        // a certificate cannot know ahead of an install.
        for required in [
            "postgres",
            "pgbouncer",
            "redis",
            "garage",
            "smtp",
            "otel-collector",
            "otel-collector-tls",
            "core-api",
            "core-api-tls",
            "worker",
            "worker-tls",
            "ollama",
            "ollama-tls",
        ] {
            assert!(all_names.contains(required), "missing SAN {required}");
        }
        // The Helm service names the chart renders from `marula.fullname`.
        for required in [
            "marula-postgres",
            "marula-redis",
            "marula-garage",
            "marula-mailpit",
            "marula-otel-collector",
            "marula-core-api",
            "marula-worker",
            "marula-ollama",
        ] {
            assert!(all_names.contains(required), "missing Helm SAN {required}");
        }
        // The published ports are reached as `localhost` from the host, and
        // `verify-full` checks the leaf, not only the encrypted session.
        for service in ["postgres", "pgbouncer", "redis", "garage"] {
            let names: BTreeSet<&str> = generation
                .leaves
                .iter()
                .filter(|leaf| leaf.service == service)
                .flat_map(|leaf| leaf.dns_names.iter().map(String::as_str))
                .collect();
            assert!(
                names.contains("localhost"),
                "{service} leaf must name localhost for host-side clients: {names:?}"
            );
        }
    }

    #[test]
    fn bundle_holds_public_roots_and_the_internal_ca() {
        let dir = tempdir();
        let generation = init(dir.path(), false).expect("init");

        let bundle = fs::read_to_string(&generation.bundle).expect("bundle");
        let blocks = pem_certificates(&bundle);
        let ca = pem::parse(fs::read_to_string(&generation.ca_cert).expect("ca"))
            .expect("ca parses")
            .into_contents();

        assert_eq!(
            blocks.len(),
            public_root_count() + 1,
            "bundle must hold every public root plus exactly one CA"
        );
        assert_eq!(
            blocks.first().map(Vec::as_slice),
            Some(webpki_root_certs::TLS_SERVER_ROOT_CERTS[0].as_ref()),
            "the public half starts the bundle"
        );
        assert_eq!(blocks.last(), Some(&ca), "the internal CA is written last");
    }

    #[test]
    fn rotate_replaces_leaves_and_keeps_the_root() {
        let dir = tempdir();
        let before = init(dir.path(), false).expect("init");

        let ca_cert_before = fs::read(&before.ca_cert).expect("ca cert");
        let ca_key_before = fs::read(&before.ca_key).expect("ca key");
        let leaf_before = fs::read(&before.leaves[0].cert).expect("leaf");
        let bundle_before = fs::read(&before.bundle).expect("bundle");

        let after = rotate(dir.path()).expect("rotate");

        assert_eq!(fs::read(&after.ca_cert).expect("ca cert"), ca_cert_before);
        assert_eq!(fs::read(&after.ca_key).expect("ca key"), ca_key_before);
        assert_eq!(
            fs::read(&after.bundle).expect("bundle"),
            bundle_before,
            "the root did not move, so the bundle did not either"
        );
        assert_ne!(
            fs::read(&after.leaves[0].cert).expect("leaf"),
            leaf_before,
            "rotation must mint new leaves"
        );
    }

    #[test]
    fn init_issues_the_postgres_pair_the_compose_server_mounts() {
        let dir = tempdir();
        let generation = init(dir.path(), false).expect("init");
        let postgres = generation
            .leaves
            .iter()
            .find(|leaf| leaf.service == "postgres")
            .expect("the inventory includes postgres");

        assert_eq!(postgres.cert, leaf_cert_path(dir.path(), "postgres"));
        assert_eq!(postgres.key, leaf_key_path(dir.path(), "postgres"));
        assert!(postgres.cert.is_file(), "{}", postgres.cert.display());
        assert!(postgres.key.is_file(), "{}", postgres.key.display());
        assert!(
            !fs::read(&postgres.key).expect("key").is_empty(),
            "the leaf key carries a private key"
        );
    }

    #[test]
    fn rotate_recreates_a_missing_leaf_pair() {
        let dir = tempdir();
        init(dir.path(), false).expect("init");
        let ca_before = fs::read(ca_cert_path(dir.path())).expect("ca");
        fs::remove_file(leaf_cert_path(dir.path(), "postgres")).expect("remove cert");
        fs::remove_file(leaf_key_path(dir.path(), "postgres")).expect("remove key");

        rotate(dir.path()).expect("rotate recreates every leaf");

        assert!(leaf_cert_path(dir.path(), "postgres").is_file());
        assert!(leaf_key_path(dir.path(), "postgres").is_file());
        assert_eq!(
            fs::read(ca_cert_path(dir.path())).expect("ca"),
            ca_before,
            "the root did not move"
        );
    }

    #[test]
    fn a_failed_audit_append_is_surfaced_on_the_completed_generation() {
        let dir = tempdir();
        let tls = dir.path().join("tls");
        fs::create_dir_all(tls.join(crate::audit::AUDIT_FILE)).expect("block audit path");
        let generation = init(&tls, false).expect("certificate issuance still completes");
        let warning = generation
            .audit_warning
            .as_deref()
            .expect("the operator is told the audit receipt was not saved");
        assert!(warning.contains("audit trail not updated"), "{warning}");
        assert!(generation.ca_cert.is_file());
    }

    #[test]
    fn init_refuses_to_replace_a_root_without_force() {
        let dir = tempdir();
        init(dir.path(), false).expect("init");
        let err = init(dir.path(), false).expect_err("second init must refuse");
        assert!(matches!(err, Error::AlreadyInitialized { .. }));

        // --force replaces the root rather than reusing it.
        let before = fs::read(ca_cert_path(dir.path())).expect("ca");
        init(dir.path(), true).expect("forced init");
        assert_ne!(fs::read(ca_cert_path(dir.path())).expect("ca"), before);
    }

    #[test]
    fn rotate_without_a_ca_is_an_error_not_a_new_root() {
        let dir = tempdir();
        let err = rotate(dir.path()).expect_err("rotate needs a CA");
        assert!(matches!(err, Error::MissingCa { .. }));
    }

    #[cfg(unix)]
    #[test]
    fn keys_are_private_and_a_created_directory_is_private() {
        use std::os::unix::fs::PermissionsExt as _;
        let root = tempdir();
        // A nested path does not exist yet, so `init` creates it.
        let dir = root.path().join("tls");
        let generation = init(&dir, false).expect("init");

        assert_eq!(
            fs::metadata(&dir).expect("dir").permissions().mode() & 0o777,
            0o700
        );
        for key in std::iter::once(&generation.ca_key)
            .chain(generation.leaves.iter().map(|leaf| &leaf.key))
        {
            assert_eq!(
                fs::metadata(key).expect("key").permissions().mode() & 0o777,
                0o600,
                "{} must be 0600",
                key.display()
            );
        }
    }

    #[cfg(unix)]
    #[test]
    fn init_keeps_an_existing_directory_mode_and_refuses_a_shared_write_one() {
        use std::os::unix::fs::PermissionsExt as _;

        let root = tempdir();
        let existing = root.path().join("existing");
        fs::create_dir(&existing).expect("create");
        fs::set_permissions(&existing, fs::Permissions::from_mode(0o755)).expect("chmod");
        init(&existing, false).expect("init in an existing 0755 directory");
        assert_eq!(
            fs::metadata(&existing).expect("dir").permissions().mode() & 0o777,
            0o755,
            "a directory the tool did not create keeps its mode"
        );

        let shared = root.path().join("shared");
        fs::create_dir(&shared).expect("create");
        fs::set_permissions(&shared, fs::Permissions::from_mode(0o777)).expect("chmod");
        let err = init(&shared, false).expect_err("world-writable must be refused");
        assert!(matches!(err, Error::InsecureDirectory { .. }));
    }

    #[cfg(unix)]
    #[test]
    fn a_refused_init_does_not_change_the_directory_mode() {
        use std::os::unix::fs::PermissionsExt as _;
        let dir = tempdir();
        init(dir.path(), false).expect("init");
        fs::set_permissions(dir.path(), fs::Permissions::from_mode(0o750)).expect("chmod");

        let err = init(dir.path(), false).expect_err("second init must refuse");
        assert!(matches!(err, Error::AlreadyInitialized { .. }));
        assert_eq!(
            fs::metadata(dir.path()).expect("dir").permissions().mode() & 0o777,
            0o750,
            "a refused init must not touch the directory"
        );
    }
}
