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

/// Root lifetime. Long enough that a deployment does not face a root rollover
/// as an incident, short enough to stay inside what validators accept.
const CA_VALIDITY_DAYS: i64 = 3650;

/// Leaf lifetime. Rotation is a batch operation, so leaves can be short.
const LEAF_VALIDITY_DAYS: i64 = 90;

/// Clock skew allowance for a leaf that is used immediately after issuance.
const NOT_BEFORE_SKEW_HOURS: i64 = 1;

/// The internal services that terminate TLS in this contract, with every DNS
/// name each is reached by. The names cover the compose service name and the
/// Helm service name the chart renders from its default `marula.fullname`; a
/// namespaced `.svc.cluster.local` FQDN depends on the release namespace and
/// is not something a certificate generated before the install can know.
///
/// The Postgres, PgBouncer and Redis leaves also name `localhost`. Their
/// published ports are how an operator runs `psql`, a restore drill or
/// `valkey-cli --tls` on the host, and `verify-full` refuses a leaf that names
/// only the compose service. It is not a network name: nothing on the Compose
/// network reaches any of them as `localhost`.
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
        dns_names: &["garage", "marula-garage"],
    },
    ServiceIdentity {
        name: "smtp",
        dns_names: &["smtp", "mailpit", "marula-mailpit"],
    },
    ServiceIdentity {
        name: "otel-collector",
        dns_names: &["otel-collector", "marula-otel-collector"],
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

    let (params, key) = generate_ca()?;
    let certificate = params.self_signed(&key)?;
    let cert_pem = certificate.pem();
    let key_pem = key.serialize_pem();

    write_private(&ca_key, key_pem.as_bytes())?;
    write_certificate(&ca_cert, &cert_pem)?;
    write_bundle(dir, &cert_pem)?;

    let issuer = Issuer::from_params(&params, key);
    let leaves = issue_all(dir, &issuer)?;
    Ok(Generation {
        dir: dir.to_path_buf(),
        ca_cert,
        ca_key,
        bundle: bundle_path(dir),
        leaves,
    })
}

/// Reissue every leaf from the CA already in `dir`, leaving the root and its
/// key byte-identical.
///
/// The bundle is rewritten too, from the unchanged root, so a rotation repairs
/// a missing or truncated `bundle.crt` instead of leaving it stale.
pub fn rotate(dir: &Path) -> Result<Generation, Error> {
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

    let cert_pem = read_text(&ca_cert, "read")?;
    let key_pem = read_text(&ca_key, "read")?;
    let key = KeyPair::from_pem(&key_pem).map_err(|source| Error::CaKey {
        path: ca_key.clone(),
        source,
    })?;
    let issuer = Issuer::from_ca_cert_pem(&cert_pem, key).map_err(|source| Error::CaCert {
        path: ca_cert.clone(),
        source,
    })?;

    ensure_private_dir(dir)?;
    write_bundle(dir, &cert_pem)?;
    let leaves = issue_all(dir, &issuer)?;
    Ok(Generation {
        dir: dir.to_path_buf(),
        ca_cert,
        ca_key,
        bundle: bundle_path(dir),
        leaves,
    })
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

fn generate_ca() -> Result<(CertificateParams, KeyPair), Error> {
    let mut params = CertificateParams::default();
    params.is_ca = IsCa::Ca(BasicConstraints::Unconstrained);
    params.key_usages = vec![KeyUsagePurpose::KeyCertSign, KeyUsagePurpose::CrlSign];
    let mut name = DistinguishedName::new();
    name.push(DnType::CommonName, "Marula Internal CA");
    name.push(DnType::OrganizationName, "Marula");
    params.distinguished_name = name;
    let now = time::OffsetDateTime::now_utc();
    params.not_before = now - time::Duration::hours(NOT_BEFORE_SKEW_HOURS);
    params.not_after = now + time::Duration::days(CA_VALIDITY_DAYS);
    let key = KeyPair::generate()?;
    Ok((params, key))
}

/// Issue one certificate per inventory service from `issuer`.
fn issue_all(dir: &Path, issuer: &Issuer<'_, KeyPair>) -> Result<Vec<Leaf>, Error> {
    let mut leaves = Vec::with_capacity(SERVICES.len());
    for service in SERVICES {
        let key = KeyPair::generate()?;
        let params = leaf_params(service)?;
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

fn leaf_params(service: &ServiceIdentity) -> Result<CertificateParams, Error> {
    let dns_names: Vec<String> = service.dns_names.iter().map(|s| (*s).to_owned()).collect();
    let mut params = CertificateParams::new(dns_names)?;
    params.is_ca = IsCa::NoCa;
    params.key_usages = vec![KeyUsagePurpose::DigitalSignature];
    params.extended_key_usages = vec![ExtendedKeyUsagePurpose::ServerAuth];
    params.use_authority_key_identifier_extension = true;
    let mut name = DistinguishedName::new();
    name.push(DnType::CommonName, service.name);
    params.distinguished_name = name;
    let now = time::OffsetDateTime::now_utc();
    params.not_before = now - time::Duration::hours(NOT_BEFORE_SKEW_HOURS);
    params.not_after = now + time::Duration::days(LEAF_VALIDITY_DAYS);
    Ok(params)
}

fn write_bundle(dir: &Path, ca_cert_pem: &str) -> Result<(), Error> {
    write_certificate(&bundle_path(dir), &bundle_pem(ca_cert_pem))
}

/// Create `dir` if needed. A directory this call creates is `0700`; an
/// existing one keeps its mode and is refused when group or others can write
/// to it.
fn ensure_private_dir(dir: &Path) -> Result<(), Error> {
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
fn write_certificate(path: &Path, body: &str) -> Result<(), Error> {
    fs::write(path, body).map_err(|source| Error::Io {
        action: "write",
        path: path.to_path_buf(),
        source,
    })?;
    set_mode(path, 0o644)
}

/// A private key: created `0600` and re-tightened even when the file already
/// existed, because `mode()` applies only at creation.
fn write_private(path: &Path, body: &[u8]) -> Result<(), Error> {
    let mut options = OpenOptions::new();
    options.write(true).create(true).truncate(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt as _;
        options.mode(0o600);
    }
    let mut file = options.open(path).map_err(|source| Error::Io {
        action: "write",
        path: path.to_path_buf(),
        source,
    })?;
    file.write_all(body).map_err(|source| Error::Io {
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
        ] {
            assert!(all_names.contains(required), "missing Helm SAN {required}");
        }
        // The published ports are reached as `localhost` from the host, and
        // `verify-full` checks the leaf, not only the encrypted session.
        for service in ["postgres", "pgbouncer", "redis"] {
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
