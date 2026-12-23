//! Live handshake tests for `core_tls::probe`.
//!
//! These live in an integration binary on purpose: they install the process
//! provider, and the library's unit tests contain one that deliberately
//! installs a different provider to prove the rejection path. Sharing a
//! process with that test would make the handshake result depend on test
//! order.

use std::io::{Read, Write};
use std::net::{SocketAddr, TcpListener, TcpStream};
use std::sync::{Arc, Once};
use std::thread::JoinHandle;
use std::time::Duration;

use core_tls::cert;
use core_tls::links::{self, LinkSpec};
use core_tls::probe::{self, StartTls, Target};
use core_tls::REQUIRED_KX_GROUP_NAME;

static INSTALL: Once = Once::new();

/// Install the real provider once for this test binary.
fn install() {
    INSTALL.call_once(|| {
        core_tls::install().expect("aws-lc-rs installs as the process provider");
    });
}

struct Fixture {
    dir: tempfile::TempDir,
}

impl Fixture {
    fn new() -> Self {
        install();
        let dir = tempfile::tempdir().expect("temporary directory");
        cert::init(dir.path(), false).expect("certificate generation");
        Self { dir }
    }

    fn bundle(&self) -> Vec<u8> {
        std::fs::read(cert::bundle_path(self.dir.path())).expect("bundle")
    }

    fn leaf(&self, service: &str) -> (Vec<u8>, Vec<u8>) {
        let cert_pem =
            std::fs::read(cert::leaf_cert_path(self.dir.path(), service)).expect("leaf cert");
        let key_pem =
            std::fs::read(cert::leaf_key_path(self.dir.path(), service)).expect("leaf key");
        (cert_pem, key_pem)
    }
}

fn server_config(fixture: &Fixture, classical_only: bool) -> Arc<rustls::ServerConfig> {
    let (cert_pem, key_pem) = fixture.leaf("postgres");

    let cert_der = pem::parse(cert_pem).expect("leaf parses").into_contents();
    let key_der = pem::parse(key_pem).expect("key parses").into_contents();
    let key = rustls::pki_types::PrivateKeyDer::Pkcs8(rustls::pki_types::PrivatePkcs8KeyDer::from(
        key_der,
    ));
    let certs = vec![rustls::pki_types::CertificateDer::from(cert_der)];

    if classical_only {
        let mut provider = rustls::crypto::aws_lc_rs::default_provider();
        provider.kx_groups = vec![rustls::crypto::aws_lc_rs::kx_group::X25519];
        let config = rustls::ServerConfig::builder_with_provider(Arc::new(provider))
            .with_safe_default_protocol_versions()
            .expect("provider supports the default versions")
            .with_no_client_auth()
            .with_single_cert(certs, key)
            .expect("server certificate");
        Arc::new(config)
    } else {
        let provider = rustls::crypto::CryptoProvider::get_default()
            .expect("install() set the process provider")
            .clone();
        let config = rustls::ServerConfig::builder_with_provider(provider)
            .with_safe_default_protocol_versions()
            .expect("provider supports the default versions")
            .with_no_client_auth()
            .with_single_cert(certs, key)
            .expect("server certificate");
        Arc::new(config)
    }
}

fn read_line(stream: &mut TcpStream) -> String {
    let mut line = Vec::new();
    loop {
        let mut byte = [0u8; 1];
        stream.read_exact(&mut byte).expect("preamble byte");
        line.push(byte[0]);
        if line.ends_with(b"\n") {
            break;
        }
    }
    String::from_utf8(line).expect("preamble line is UTF-8")
}

/// Accept one connection, run `mode`'s preamble, then complete a handshake.
fn spawn_server(
    config: Arc<rustls::ServerConfig>,
    mode: Option<StartTls>,
) -> (SocketAddr, JoinHandle<()>) {
    let listener = TcpListener::bind("127.0.0.1:0").expect("bind loopback");
    let address = listener.local_addr().expect("local address");
    let handle = std::thread::spawn(move || {
        let (mut stream, _) = listener.accept().expect("accept one probe");
        match mode {
            None => {}
            Some(StartTls::Postgres) => {
                let mut request = [0u8; 8];
                stream.read_exact(&mut request).expect("SSLRequest");
                assert_eq!(
                    request,
                    [0, 0, 0, 8, 0x04, 0xD2, 0x16, 0x2F],
                    "the probe must send the protocol's 8-byte SSLRequest"
                );
                stream.write_all(b"S").expect("accept TLS");
            }
            Some(StartTls::Smtp) => {
                // A multi-line greeting, then an EHLO whose final line is the
                // bare code — both are legal and both used to stall the parser.
                stream
                    .write_all(b"220-probe.test ESMTP\r\n220 ready\r\n")
                    .expect("greeting");
                let ehlo = read_line(&mut stream);
                assert!(
                    ehlo.to_ascii_uppercase().starts_with("EHLO"),
                    "expected EHLO, got {ehlo:?}"
                );
                stream
                    .write_all(b"250-probe.test\r\n250-STARTTLS\r\n250\r\n")
                    .expect("capabilities");
                let starttls = read_line(&mut stream);
                assert_eq!(starttls.trim_end(), "STARTTLS");
                stream.write_all(b"220 go ahead\r\n").expect("start TLS");
            }
        }

        let mut connection = rustls::ServerConnection::new(config).expect("server connection");
        // Error-path tests abort the handshake on purpose; the client-side
        // assertion is what decides those, so the server must not panic first.
        let _ = connection.complete_io(&mut stream);
    });
    (address, handle)
}

fn target(address: SocketAddr, starttls: Option<StartTls>) -> Target<'static> {
    target_named(address, "postgres", starttls)
}

fn target_named(
    address: SocketAddr,
    servername: &'static str,
    starttls: Option<StartTls>,
) -> Target<'static> {
    Target {
        host: "127.0.0.1",
        port: address.port(),
        // The leaf's SAN, not the address: trust and identity are verified by
        // name, which is what `verify-full` does on a real link.
        servername,
        starttls,
    }
}

#[test]
fn probe_reports_the_hybrid_group() {
    let fixture = Fixture::new();
    let (address, server) = spawn_server(server_config(&fixture, false), None);

    let report = probe::probe(target(address, None), &fixture.bundle()).expect("handshake");

    server.join().expect("server thread");
    assert_eq!(report.protocol_version, "TLSv1_3");
    assert_eq!(
        report.key_exchange_group.as_deref(),
        Some(REQUIRED_KX_GROUP_NAME)
    );
    assert!(report.is_hybrid());
    let leaf_pem =
        std::fs::read(cert::leaf_cert_path(fixture.dir.path(), "postgres")).expect("leaf cert");
    let leaf_der = pem::parse(leaf_pem).expect("leaf parses").into_contents();
    let expected: String = {
        use sha2::Digest as _;
        let digest = sha2::Sha256::digest(&leaf_der);
        digest.iter().map(|byte| format!("{byte:02x}")).collect()
    };
    assert_eq!(
        report.leaf_fingerprint_sha256.as_deref(),
        Some(expected.as_str()),
        "the report carries the presented leaf SHA-256 for generation comparison"
    );
    report.ensure_hybrid().expect("hybrid group accepted");
}

#[test]
fn probe_fails_on_a_classical_only_server() {
    let fixture = Fixture::new();
    let (address, server) = spawn_server(server_config(&fixture, true), None);

    let report = probe::probe(target(address, None), &fixture.bundle()).expect("handshake");

    server.join().expect("server thread");
    assert_eq!(report.protocol_version, "TLSv1_3");
    assert_eq!(report.key_exchange_group.as_deref(), Some("X25519"));
    assert!(!report.is_hybrid());
    assert!(
        matches!(
            report.ensure_hybrid(),
            Err(probe::Error::ClassicalKeyExchange { .. })
        ),
        "a classical group must fail the acceptance check"
    );
}

#[test]
fn probe_runs_the_postgres_preamble() {
    let fixture = Fixture::new();
    let (address, server) = spawn_server(server_config(&fixture, false), Some(StartTls::Postgres));

    let report =
        probe::probe(target(address, Some(StartTls::Postgres)), &fixture.bundle()).expect("probe");

    server.join().expect("server thread");
    assert!(report.is_hybrid());
}

#[test]
fn probe_runs_the_smtp_preamble() {
    let fixture = Fixture::new();
    let (address, server) = spawn_server(server_config(&fixture, false), Some(StartTls::Smtp));

    let report =
        probe::probe(target(address, Some(StartTls::Smtp)), &fixture.bundle()).expect("probe");

    server.join().expect("server thread");
    assert!(report.is_hybrid());
}

#[test]
fn a_trust_bundle_without_certificates_is_rejected() {
    assert!(matches!(
        probe::roots_from_pem(b""),
        Err(probe::Error::EmptyTrustBundle)
    ));
    assert!(matches!(
        probe::roots_from_pem(b"this is not a certificate"),
        Err(probe::Error::EmptyTrustBundle)
    ));
}

#[test]
fn probe_rejects_an_untrusted_ca() {
    let server_fixture = Fixture::new();
    // A second fixture is a second root; a leaf from one must not verify
    // against the other's bundle.
    let other_root = Fixture::new();
    let (address, server) = spawn_server(server_config(&server_fixture, false), None);

    let error = probe::probe(target(address, None), &other_root.bundle())
        .expect_err("an untrusted CA must fail the handshake");

    server.join().expect("server thread");
    assert!(
        matches!(
            error,
            probe::Error::Io {
                stage: "TLS handshake",
                ..
            }
        ),
        "expected a handshake error, got {error:?}"
    );
}

#[test]
fn probe_rejects_a_servername_the_leaf_lacks() {
    let fixture = Fixture::new();
    let (address, server) = spawn_server(server_config(&fixture, false), None);

    let error = probe::probe(target_named(address, "redis", None), &fixture.bundle())
        .expect_err("a name outside the SAN list must fail verification");

    server.join().expect("server thread");
    assert!(
        matches!(
            error,
            probe::Error::Io {
                stage: "TLS handshake",
                ..
            }
        ),
        "expected a handshake error, got {error:?}"
    );
}

#[test]
fn probe_reports_a_postgres_refusal() {
    let fixture = Fixture::new();
    let listener = TcpListener::bind("127.0.0.1:0").expect("bind loopback");
    let address = listener.local_addr().expect("local address");
    let server = std::thread::spawn(move || {
        let (mut stream, _) = listener.accept().expect("accept one probe");
        let mut request = [0u8; 8];
        stream.read_exact(&mut request).expect("SSLRequest");
        stream.write_all(b"N").expect("refuse TLS");
    });

    let error = probe::probe(target(address, Some(StartTls::Postgres)), &fixture.bundle())
        .expect_err("N is a refusal, not a handshake");

    server.join().expect("server thread");
    assert!(
        matches!(error, probe::Error::Preamble(_)),
        "expected a preamble error, got {error:?}"
    );
}

#[test]
fn probe_reports_a_smtp_server_without_starttls() {
    let fixture = Fixture::new();
    let listener = TcpListener::bind("127.0.0.1:0").expect("bind loopback");
    let address = listener.local_addr().expect("local address");
    let server = std::thread::spawn(move || {
        let (mut stream, _) = listener.accept().expect("accept one probe");
        stream
            .write_all(b"220 probe.test ESMTP\r\n")
            .expect("greeting");
        let _ = read_line(&mut stream);
        stream
            .write_all(b"250-probe.test\r\n250 HELP\r\n")
            .expect("capabilities without STARTTLS");
    });

    let error = probe::probe(target(address, Some(StartTls::Smtp)), &fixture.bundle())
        .expect_err("STARTTLS is required");

    server.join().expect("server thread");
    assert!(
        matches!(error, probe::Error::Preamble(_)),
        "expected a preamble error, got {error:?}"
    );
}

#[test]
fn link_probe_runs_the_postgres_preamble_and_verifies_against_the_bundle() {
    let fixture = Fixture::new();
    let (address, server) = spawn_server(server_config(&fixture, false), Some(StartTls::Postgres));
    let link = LinkSpec {
        name: "postgres",
        host: "127.0.0.1".to_owned(),
        port: address.port(),
        servername: "postgres".to_owned(),
        starttls: Some(StartTls::Postgres),
    };
    let outcomes = links::probe_links(&[link], &fixture.bundle(), Duration::from_secs(2));
    server.join().expect("server thread");
    assert_eq!(outcomes.len(), 1);
    let report = outcomes[0].result.as_ref().expect("verified handshake");
    assert!(report.is_hybrid(), "{report:?}");
}

#[test]
fn link_probe_fails_when_the_bundle_does_not_trust_the_leaf() {
    let server_fixture = Fixture::new();
    let other_root = Fixture::new();
    let (address, server) = spawn_server(server_config(&server_fixture, false), None);
    let link = LinkSpec {
        name: "valkey",
        host: "127.0.0.1".to_owned(),
        port: address.port(),
        servername: "postgres".to_owned(),
        starttls: None,
    };
    let outcomes = links::probe_links(&[link], &other_root.bundle(), Duration::from_secs(2));
    server.join().expect("server thread");
    assert!(
        outcomes[0].result.is_err(),
        "an untrusted root must fail the synthetic link probe"
    );
}

#[test]
fn link_probe_is_bounded_against_a_silent_server() {
    install();
    let fixture = Fixture::new();
    let listener = TcpListener::bind("127.0.0.1:0").expect("bind loopback");
    let address = listener.local_addr().expect("local address");
    let server = std::thread::spawn(move || {
        let (mut stream, _) = listener.accept().expect("accept one probe");
        // Read whatever the client sends, then never answer the handshake.
        let mut buffer = [0u8; 256];
        let _ = stream.read(&mut buffer);
        std::thread::sleep(Duration::from_millis(600));
    });
    let link = LinkSpec {
        name: "postgres",
        host: "127.0.0.1".to_owned(),
        port: address.port(),
        servername: "postgres".to_owned(),
        starttls: None,
    };
    let timeout = Duration::from_millis(150);
    let started = std::time::Instant::now();
    let outcomes = links::probe_links(&[link], &fixture.bundle(), timeout);
    let elapsed = started.elapsed();
    server.join().expect("server thread");
    let error = outcomes[0]
        .result
        .as_ref()
        .expect_err("silent peer must time out");
    assert!(
        matches!(
            error,
            probe::Error::Io { source, .. }
                if matches!(
                    source.kind(),
                    std::io::ErrorKind::TimedOut | std::io::ErrorKind::WouldBlock
                )
        ),
        "the error must be the probe deadline, not the server closing later: {error:?}"
    );
    assert!(
        elapsed < Duration::from_millis(450),
        "the bounded deadline should return well before the peer closes at 600ms: {elapsed:?}"
    );
}

#[test]
fn link_probe_enforces_one_deadline_across_smtp_continuation_lines() {
    install();
    let fixture = Fixture::new();
    let listener = TcpListener::bind("127.0.0.1:0").expect("bind loopback");
    let address = listener.local_addr().expect("local address");
    let server = std::thread::spawn(move || {
        let (mut stream, _) = listener.accept().expect("accept one probe");
        // Each keepalive line arrives inside the socket timeout, but the
        // handshake never starts: only one elapsed deadline stops the loop.
        for _ in 0..30 {
            if stream.write_all(b"220-keepalive\r\n").is_err() {
                break;
            }
            std::thread::sleep(Duration::from_millis(40));
        }
    });
    let link = LinkSpec {
        name: "smtp",
        host: "127.0.0.1".to_owned(),
        port: address.port(),
        servername: "smtp".to_owned(),
        starttls: Some(StartTls::Smtp),
    };
    let timeout = Duration::from_millis(180);
    let started = std::time::Instant::now();
    let outcomes = links::probe_links(&[link], &fixture.bundle(), timeout);
    let elapsed = started.elapsed();
    server.join().expect("server thread");
    let error = outcomes[0]
        .result
        .as_ref()
        .expect_err("a peer dripping lines must not extend the link past its deadline");
    assert!(
        matches!(
            error,
            probe::Error::Io { source, .. }
                if matches!(
                    source.kind(),
                    std::io::ErrorKind::TimedOut | std::io::ErrorKind::WouldBlock
                )
        ),
        "expected a timeout error, got {error:?}"
    );
    assert!(
        elapsed < Duration::from_millis(450),
        "the whole link must stop near its 180ms deadline: {elapsed:?}"
    );
}
