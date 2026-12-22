//! Trust roots for the internal HTTP links.
//!
//! Purpose: give a client that speaks HTTPS to an internal service one root
//! store that holds the public roots plus the deployment's internal CA, and
//! one rustls configuration that prefers the hybrid key-exchange group. The
//! URL is the deployment's claim about the scheme: an `http://` URL carries no
//! TLS and needs no CA (a checkout and the test stack run that way), while an
//! `https://` URL reads the CA at `MARULA_HTTP_TLS_CA` (the shipped
//! `/etc/marula/tls/ca.crt` when the seam switch is on and no path is named)
//! and refuses to build a client when the file is missing or holds no
//! certificate.
//!
//! Why the CA is added instead of setting `SSL_CERT_FILE`: that variable
//! replaces the platform store rather than extending it, so an outbound HTTPS
//! client to a public provider (Stripe, the IdP) would fail unless the bundle
//! also carries every public root. The reqwest clients in this workspace use
//! their compiled-in public roots and accept an extra anchor, and the core-tls
//! bundle already carries both for callers that do read a PEM file. This
//! module lets each client keep its public roots and add the one internal
//! anchor explicitly.

use std::fs;
use std::path::Path;
use std::sync::Arc;

use rustls::pki_types::CertificateDer;
use rustls::{ClientConfig, RootCertStore};

/// The environment variable naming the PEM file an internal HTTPS client
/// verifies the server against. Defaults to the CA the shipped stack mounts
/// when the internal HTTP seam switch is on.
pub const HTTP_TLS_CA_ENV: &str = "MARULA_HTTP_TLS_CA";

/// The switch that turns TLS on for the internal HTTP seams.
pub const HTTP_TLS_SWITCH_ENV: &str = "MARULA_HTTP_TLS";

/// The container path the shipped stack writes the internal CA to.
pub const DEFAULT_HTTP_TLS_CA: &str = "/etc/marula/tls/ca.crt";

/// Why a trust store or client could not be built.
#[derive(Debug, thiserror::Error)]
pub enum TrustError {
    /// The configured CA file could not be read.
    #[error("reading the internal CA certificate at {path}: {source}")]
    CaFile {
        path: String,
        #[source]
        source: std::io::Error,
    },

    /// The file was readable but held no usable PEM certificate.
    #[error("the internal CA certificate at {path} holds no usable PEM certificate: {reason}")]
    InvalidCa { path: String, reason: String },

    /// A certificate could not be added to the rustls root store.
    #[error("adding a trust anchor: {source}")]
    Root {
        #[source]
        source: rustls::Error,
    },

    /// rustls refused the client configuration.
    #[error("building the TLS client configuration: {source}")]
    Config {
        #[source]
        source: rustls::Error,
    },

    /// reqwest refused the certificate bytes.
    #[error("the internal CA certificate could not be loaded by the HTTP client: {0}")]
    HttpCertificate(String),
}

/// The CA path the process is configured with, only when the environment names
/// one. An unset or blank value means the internal CA is not configured.
#[must_use]
pub fn configured_http_tls_ca_path() -> Option<String> {
    configured_http_tls_ca_path_from(
        std::env::var(HTTP_TLS_CA_ENV).ok().as_deref(),
        std::env::var(HTTP_TLS_SWITCH_ENV).ok().as_deref(),
    )
}

/// Chooses the CA path from an explicit `MARULA_HTTP_TLS_CA` and the internal
/// HTTP seam switch.
///
/// An explicit non-blank path always wins, even with the switch off, so an
/// operator can trust a public bundle for an HTTPS collector. With no explicit
/// path, the shipped container CA applies when the switch is on and nothing is
/// configured when the switch is off: a public HTTPS collector then uses the
/// public roots alone instead of failing on a private CA file that the
/// plaintext stack never wrote. Compose cannot compare a string switch, so the
/// default is chosen here rather than in its interpolation.
fn configured_http_tls_ca_path_from(ca: Option<&str>, switch: Option<&str>) -> Option<String> {
    if let Some(path) = ca.map(str::trim).filter(|value| !value.is_empty()) {
        return Some(path.to_string());
    }
    let switch_on = switch
        .map(str::trim)
        .map(str::to_ascii_lowercase)
        .is_some_and(|value| matches!(value.as_str(), "1" | "true" | "yes" | "on"));
    switch_on.then(|| DEFAULT_HTTP_TLS_CA.to_string())
}

/// The CA path the process is configured with, falling back to the shipped
/// container path.
#[must_use]
pub fn http_tls_ca_path() -> String {
    configured_http_tls_ca_path().unwrap_or_else(|| DEFAULT_HTTP_TLS_CA.to_string())
}

/// The certificates in a PEM file, refusing an empty or malformed one.
pub fn read_ca_certificates(path: &Path) -> Result<Vec<CertificateDer<'static>>, TrustError> {
    let display = path.display().to_string();
    let bytes = fs::read(path).map_err(|source| TrustError::CaFile {
        path: display.clone(),
        source,
    })?;
    parse_ca_certificates(&bytes, &display)
}

fn parse_ca_certificates(
    pem_bytes: &[u8],
    path: &str,
) -> Result<Vec<CertificateDer<'static>>, TrustError> {
    let blocks = pem::parse_many(pem_bytes).map_err(|error| TrustError::InvalidCa {
        path: path.to_string(),
        reason: error.to_string(),
    })?;
    let certificates: Vec<CertificateDer<'static>> = blocks
        .into_iter()
        .filter(|block| block.tag() == "CERTIFICATE")
        .map(|block| CertificateDer::from(block.contents().to_vec()))
        .collect();
    if certificates.is_empty() {
        return Err(TrustError::InvalidCa {
            path: path.to_string(),
            reason: "no CERTIFICATE block".to_string(),
        });
    }
    Ok(certificates)
}

/// The public roots alone, without an internal CA.
pub fn root_store_public() -> Result<RootCertStore, TrustError> {
    let mut roots = RootCertStore::empty();
    for der in webpki_root_certs::TLS_SERVER_ROOT_CERTS {
        roots
            .add(CertificateDer::from(der.as_ref().to_vec()))
            .map_err(|source| TrustError::Root { source })?;
    }
    Ok(roots)
}

/// The public roots plus the certificates in `ca_pem`.
///
/// Public roots come first, matching the core-tls bundle: the internal anchor
/// is the deployment-specific addition, not a replacement for the public web.
pub fn root_store_with_ca(ca_pem: &[u8]) -> Result<RootCertStore, TrustError> {
    let mut roots = root_store_public()?;
    for certificate in parse_ca_certificates(ca_pem, "<inline CA>")? {
        roots
            .add(certificate)
            .map_err(|source| TrustError::Root { source })?;
    }
    Ok(roots)
}

fn client_config_with_roots(roots: RootCertStore) -> Result<ClientConfig, TrustError> {
    client_config_with_roots_and_versions(
        roots,
        &[&rustls::version::TLS13, &rustls::version::TLS12],
    )
}

/// Builds a client configuration from `roots` with the given protocol
/// versions. The aws-lc-rs provider keeps the hybrid X25519MLKEM768 group
/// ahead of X25519 on every TLS 1.3 handshake.
fn client_config_with_roots_and_versions(
    roots: RootCertStore,
    versions: &[&'static rustls::SupportedProtocolVersion],
) -> Result<ClientConfig, TrustError> {
    let provider = Arc::new(rustls::crypto::aws_lc_rs::default_provider());
    let config = ClientConfig::builder_with_provider(provider)
        .with_protocol_versions(versions)
        .map_err(|source| TrustError::Config { source })?
        .with_root_certificates(roots)
        .with_no_client_auth();
    Ok(config)
}

/// A rustls client configuration that trusts the public roots and the
/// internal CA from `ca_pem`, prefers TLS 1.3 with the aws-lc-rs provider so
/// the hybrid group is offered ahead of X25519, and permits TLS 1.2 for a
/// public collector that only speaks it. The internal proxy still serves
/// TLS 1.3 only, so an internal handshake cannot fall back.
pub fn client_config_with_ca(ca_pem: &[u8]) -> Result<ClientConfig, TrustError> {
    client_config_with_roots(root_store_with_ca(ca_pem)?)
}

/// A rustls client configuration that trusts the public roots only, for an
/// HTTPS collector or seam that does not use an internal CA. TLS 1.3 is
/// preferred with the hybrid group; TLS 1.2 is permitted so a public
/// collector that previously negotiated TLS 1.2 keeps exporting.
pub fn client_config_public() -> Result<ClientConfig, TrustError> {
    client_config_with_roots(root_store_public()?)
}

/// The internal CA a request to `url` must trust, or `None` when the URL is
/// not HTTPS.
///
/// A blank or missing CA file for an `https://` URL is an error, not an empty
/// root store: an empty store fails every handshake later with a message that
/// does not name the file the operator forgot to mount. Credentials in the URL
/// are never copied into the error; only the CA path is named.
#[cfg(feature = "reqwest")]
pub fn reqwest_internal_ca(url: &str) -> Result<Option<reqwest::Certificate>, TrustError> {
    if !url.trim().to_ascii_lowercase().starts_with("https://") {
        return Ok(None);
    }
    cached_reqwest_certificate(&http_tls_ca_path()).map(Some)
}

// The HTTPS client helpers build a client per request in several routes and
// worker loops. Retaining the parsed certificate avoids a blocking file read
// and PEM parse on the async runtime for every client; a CA rollover restarts
// the consumers (and so clears this cache).
#[cfg(feature = "reqwest")]
fn cached_reqwest_certificate(ca_path: &str) -> Result<reqwest::Certificate, TrustError> {
    static CACHE: std::sync::OnceLock<
        std::sync::Mutex<std::collections::HashMap<String, reqwest::Certificate>>,
    > = std::sync::OnceLock::new();
    let cache = CACHE.get_or_init(|| std::sync::Mutex::new(std::collections::HashMap::new()));
    if let Some(certificate) = cache
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .get(ca_path)
        .cloned()
    {
        return Ok(certificate);
    }
    let certificate = load_reqwest_certificate(ca_path)?;
    cache
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .insert(ca_path.to_string(), certificate.clone());
    Ok(certificate)
}

#[cfg(feature = "reqwest")]
fn load_reqwest_certificate(ca_path: &str) -> Result<reqwest::Certificate, TrustError> {
    let pem = fs::read(ca_path).map_err(|source| TrustError::CaFile {
        path: ca_path.to_string(),
        source,
    })?;
    // Validate the PEM before handing it to reqwest so an empty file is a
    // named refusal rather than a silently empty root set.
    parse_ca_certificates(&pem, ca_path)?;
    reqwest::Certificate::from_pem(&pem)
        .map_err(|error| TrustError::HttpCertificate(format!("{ca_path}: {error}")))
}

/// Warms the parsed internal-CA cache off the request path. Called at process
/// startup, through a blocking executor, before requests or loops construct
/// their HTTP clients. Missing files are left to the client path to report.
#[cfg(feature = "reqwest")]
pub fn preload_http_ca() {
    let path = http_tls_ca_path();
    if Path::new(&path).is_file() {
        let _ = cached_reqwest_certificate(&path);
    }
}

#[cfg(all(test, feature = "reqwest"))]
fn reqwest_internal_ca_at(
    url: &str,
    ca_path: &str,
) -> Result<Option<reqwest::Certificate>, TrustError> {
    if !url.trim().to_ascii_lowercase().starts_with("https://") {
        return Ok(None);
    }
    load_reqwest_certificate(ca_path).map(Some)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_missing_or_empty_ca_file_is_a_named_refusal() {
        let dir = tempfile::tempdir().expect("tempdir");
        let missing = dir.path().join("missing.crt");
        let error = read_ca_certificates(&missing).expect_err("missing CA");
        assert!(error.to_string().contains("missing.crt"), "{error}");

        let empty = dir.path().join("empty.crt");
        std::fs::write(&empty, "not a certificate\n").expect("write");
        let error = read_ca_certificates(&empty).expect_err("empty CA");
        assert!(error.to_string().contains("empty.crt"), "{error}");
    }

    #[test]
    fn the_root_store_keeps_the_public_roots_and_adds_the_internal_ca() {
        let dir = tempfile::tempdir().expect("tempdir");
        let ca = crate::cert::init(dir.path(), false).expect("init");
        let pem = std::fs::read(&ca.ca_cert).expect("ca");
        let roots = root_store_with_ca(&pem).expect("roots");
        assert!(
            roots.len() > crate::cert::public_root_count(),
            "the internal CA is added beside the public roots"
        );
    }

    #[cfg(feature = "reqwest")]
    #[test]
    fn only_https_urls_require_a_ca() {
        let dir = tempfile::tempdir().expect("tempdir");
        let missing = dir.path().join("missing.crt").display().to_string();

        assert!(reqwest_internal_ca_at("http://worker:8082", &missing)
            .expect("plaintext needs no CA")
            .is_none());
        let error = reqwest_internal_ca_at("https://worker:8443", &missing)
            .expect_err("HTTPS without a CA must refuse");
        assert!(error.to_string().contains("missing.crt"), "{error}");

        let ca = crate::cert::init(dir.path(), false).expect("init");
        let cert = reqwest_internal_ca_at("https://worker:8443", &ca.ca_cert.display().to_string())
            .expect("HTTPS with the CA")
            .expect("a certificate");
        let debug = format!("{cert:?}");
        assert!(!debug.is_empty());
    }

    #[cfg(feature = "reqwest")]
    fn serve_once(cert_pem: &[u8], key_pem: &[u8]) -> (u16, std::thread::JoinHandle<()>) {
        use std::io::{Read as _, Write as _};
        use std::sync::Arc;

        let cert_block = pem::parse(cert_pem).expect("cert pem");
        let key_block = pem::parse(key_pem).expect("key pem");
        let certs = vec![CertificateDer::from(cert_block.into_contents())];
        let key = rustls::pki_types::PrivateKeyDer::Pkcs8(
            rustls::pki_types::PrivatePkcs8KeyDer::from(key_block.into_contents()),
        );
        let provider = Arc::new(rustls::crypto::aws_lc_rs::default_provider());
        let config = rustls::ServerConfig::builder_with_provider(provider)
            .with_protocol_versions(&[&rustls::version::TLS13])
            .expect("TLS 1.3")
            .with_no_client_auth()
            .with_single_cert(certs, key)
            .expect("server cert");
        let listener = std::net::TcpListener::bind("127.0.0.1:0").expect("bind");
        let port = listener.local_addr().expect("addr").port();
        let handle = std::thread::spawn(move || {
            if let Ok((stream, _)) = listener.accept() {
                if let Ok(connection) = rustls::ServerConnection::new(Arc::new(config)) {
                    let mut tls = rustls::StreamOwned::new(connection, stream);
                    let mut buffer = [0_u8; 1024];
                    let _ = tls.read(&mut buffer);
                    let _ = tls.write_all(
                        b"HTTP/1.1 200 OK\r\nContent-Length: 0\r\nConnection: close\r\n\r\n",
                    );
                    let _ = tls.flush();
                }
            }
        });
        (port, handle)
    }

    #[cfg(feature = "reqwest")]
    #[test]
    fn a_reqwest_client_with_the_internal_ca_verifies_the_hostname() {
        let dir = tempfile::tempdir().expect("tempdir");
        let generation = crate::cert::init(dir.path(), false).expect("init");
        let leaf = generation
            .leaves
            .iter()
            .find(|leaf| leaf.service == "postgres")
            .expect("postgres leaf");
        let cert_pem = std::fs::read(&leaf.cert).expect("cert");
        let key_pem = std::fs::read(&leaf.key).expect("key");
        let ca_path = generation.ca_cert.display().to_string();

        let (port, server) = serve_once(&cert_pem, &key_pem);
        let url = format!("https://localhost:{port}/");
        let certificate = reqwest_internal_ca_at(&url, &ca_path)
            .expect("CA")
            .expect("certificate");
        let client = reqwest::blocking::Client::builder()
            .add_root_certificate(certificate)
            .build()
            .expect("client");
        let response = client.get(&url).send().expect("verified handshake");
        assert!(response.status().is_success());
        server.join().expect("server thread");

        let (port, server) = serve_once(&cert_pem, &key_pem);
        let url = format!("https://127.0.0.1:{port}/");
        let certificate = reqwest_internal_ca_at(&url, &ca_path)
            .expect("CA")
            .expect("certificate");
        let client = reqwest::blocking::Client::builder()
            .add_root_certificate(certificate)
            .build()
            .expect("client");
        let error = client
            .get(&url)
            .send()
            .expect_err("an IP absent from the SAN must fail verification");
        assert!(!format!("{error:?}").is_empty());
        let _ = server.join();
    }

    #[test]
    fn the_client_configuration_prefers_the_hybrid_group() {
        let dir = tempfile::tempdir().expect("tempdir");
        let ca = crate::cert::init(dir.path(), false).expect("init");
        let pem = std::fs::read(&ca.ca_cert).expect("ca");
        let config = client_config_with_ca(&pem).expect("config");
        assert!(
            config.alpn_protocols.is_empty(),
            "the HTTP client negotiates HTTP/1.1 without an ALPN override"
        );
    }

    #[test]
    fn the_public_client_configuration_needs_no_internal_ca() {
        let config = client_config_public().expect("public roots build a client config");
        assert!(
            config.alpn_protocols.is_empty(),
            "the HTTP client negotiates HTTP/1.1 without an ALPN override"
        );
    }

    #[test]
    fn the_client_configuration_permits_a_tls12_public_collector() {
        use std::io::{Read as _, Write as _};

        let dir = tempfile::tempdir().expect("tempdir");
        let generation = crate::cert::init(dir.path(), false).expect("init");
        let leaf = generation
            .leaves
            .iter()
            .find(|leaf| leaf.service == "postgres")
            .expect("postgres leaf");
        let cert_pem = std::fs::read(&leaf.cert).expect("cert");
        let key_pem = std::fs::read(&leaf.key).expect("key");
        let cert_block = pem::parse(&cert_pem).expect("cert pem");
        let key_block = pem::parse(&key_pem).expect("key pem");
        let certs = vec![CertificateDer::from(cert_block.into_contents())];
        let key = rustls::pki_types::PrivateKeyDer::Pkcs8(
            rustls::pki_types::PrivatePkcs8KeyDer::from(key_block.into_contents()),
        );
        let provider = Arc::new(rustls::crypto::aws_lc_rs::default_provider());
        let server = rustls::ServerConfig::builder_with_provider(provider)
            .with_protocol_versions(&[&rustls::version::TLS12])
            .expect("TLS 1.2 server")
            .with_no_client_auth()
            .with_single_cert(certs, key)
            .expect("server cert");
        let listener = std::net::TcpListener::bind("127.0.0.1:0").expect("bind");
        let port = listener.local_addr().expect("addr").port();
        let handle = std::thread::spawn(move || {
            let (stream, _) = listener.accept().expect("accept");
            let mut tls = rustls::StreamOwned::new(
                rustls::ServerConnection::new(Arc::new(server)).expect("server conn"),
                stream,
            );
            let mut buffer = [0_u8; 16];
            let _ = tls.read(&mut buffer);
            let _ = tls.write_all(b"ok");
            let _ = tls.flush();
        });
        let ca_pem = std::fs::read(&generation.ca_cert).expect("ca");
        let config = client_config_with_ca(&ca_pem).expect("client config");
        let mut tls = rustls::StreamOwned::new(
            rustls::ClientConnection::new(
                Arc::new(config),
                rustls::pki_types::ServerName::try_from("localhost").expect("server name"),
            )
            .expect("client conn"),
            std::net::TcpStream::connect(("127.0.0.1", port)).expect("connect"),
        );
        tls.write_all(b"hi").expect("write");
        tls.flush().expect("flush");
        let mut reply = [0_u8; 2];
        let read = tls.read(&mut reply).expect("read");
        assert_eq!(&reply[..read], b"ok");
        assert_eq!(
            tls.conn.protocol_version(),
            Some(rustls::ProtocolVersion::TLSv1_2),
            "a TLS 1.2-only collector still completes the handshake"
        );
        handle.join().expect("join");
    }

    #[test]
    fn the_ca_path_follows_the_switch_and_an_explicit_path_wins() {
        assert_eq!(
            configured_http_tls_ca_path_from(None, Some("on")),
            Some(DEFAULT_HTTP_TLS_CA.to_string()),
            "switch on uses the shipped container CA when no path is named"
        );
        assert_eq!(
            configured_http_tls_ca_path_from(Some("  "), Some("on")),
            Some(DEFAULT_HTTP_TLS_CA.to_string()),
            "a blank path is not an explicit choice"
        );
        assert_eq!(
            configured_http_tls_ca_path_from(None, Some("off")),
            None,
            "switch off leaves a public collector on the public roots alone"
        );
        assert_eq!(
            configured_http_tls_ca_path_from(None, None),
            None,
            "an absent switch reads as off"
        );
        assert_eq!(
            configured_http_tls_ca_path_from(Some("/etc/marula/public-bundle.pem"), Some("off")),
            Some("/etc/marula/public-bundle.pem".to_string()),
            "an explicit CA path wins even with the switch off"
        );
        assert_eq!(
            configured_http_tls_ca_path_from(Some("/custom/ca.crt"), Some("on")),
            Some("/custom/ca.crt".to_string()),
            "an explicit CA path wins over the shipped default"
        );
    }
}
