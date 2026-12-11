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

use core_tls::cert;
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
        let config = rustls::ServerConfig::builder()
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
                stream
                    .write_all(b"220 probe.test ESMTP\r\n")
                    .expect("greeting");
                let ehlo = read_line(&mut stream);
                assert!(
                    ehlo.to_ascii_uppercase().starts_with("EHLO"),
                    "expected EHLO, got {ehlo:?}"
                );
                stream
                    .write_all(b"250-probe.test\r\n250-STARTTLS\r\n250 HELP\r\n")
                    .expect("capabilities");
                let starttls = read_line(&mut stream);
                assert_eq!(starttls.trim_end(), "STARTTLS");
                stream.write_all(b"220 go ahead\r\n").expect("start TLS");
            }
        }

        let mut connection = rustls::ServerConnection::new(config).expect("server connection");
        connection
            .complete_io(&mut stream)
            .expect("server-side handshake");
    });
    (address, handle)
}

fn target(address: SocketAddr, starttls: Option<StartTls>) -> Target<'static> {
    Target {
        host: "127.0.0.1",
        port: address.port(),
        // The leaf's SAN, not the address: trust and identity are verified by
        // name, which is what `verify-full` does on a real link.
        servername: "postgres",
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
