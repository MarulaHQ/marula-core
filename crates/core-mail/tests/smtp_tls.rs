//! SMTP transport TLS tests against in-process SMTP servers.
//!
//! Each server is a scripted TCP listener on loopback, wrapped with
//! `tokio-rustls` where the mode expects TLS. The certificate fixture is a
//! throwaway CA and leaf issued with `rcgen`, signed by the CA the client is
//! told to trust via `SMTP_TLS_CA`. No external SMTP server or network is
//! needed.

use std::io;
use std::net::SocketAddr;
use std::path::PathBuf;
use std::sync::{Arc, Mutex, Once};

use core_mail::transport::smtp::{SmtpTlsConfig, SmtpTlsMode};
use core_mail::{MailTransport, OutboundEmail, SmtpTransport, TransportError};
use rcgen::{
    BasicConstraints, CertificateParams, DnType, ExtendedKeyUsagePurpose, IsCa, Issuer, KeyPair,
    KeyUsagePurpose,
};
use rustls::pki_types::{PrivateKeyDer, PrivatePkcs8KeyDer};
use tokio::io::{AsyncBufReadExt, AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt, BufReader};
use tokio::net::TcpListener;
use tokio_rustls::TlsAcceptor;

static INSTALL: Once = Once::new();
static ENV_LOCK: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

fn install_provider() {
    INSTALL.call_once(|| {
        core_tls::install().expect("aws-lc-rs installs as the process provider");
    });
}

struct Fixture {
    _dir: tempfile::TempDir,
    ca_file: PathBuf,
    server: Arc<rustls::ServerConfig>,
}

impl Fixture {
    fn new(sans: &[&str]) -> Self {
        install_provider();
        let dir = tempfile::tempdir().expect("tempdir");
        let mut ca_params = CertificateParams::default();
        ca_params.is_ca = IsCa::Ca(BasicConstraints::Unconstrained);
        ca_params.key_usages = vec![KeyUsagePurpose::KeyCertSign, KeyUsagePurpose::CrlSign];
        ca_params
            .distinguished_name
            .push(DnType::CommonName, "SMTP Test CA");
        let ca_key = KeyPair::generate().expect("CA key");
        let ca_cert = ca_params.self_signed(&ca_key).expect("CA cert");
        let issuer = Issuer::from_params(&ca_params, ca_key);

        let mut leaf_params = CertificateParams::new(
            sans.iter()
                .map(|name| (*name).to_string())
                .collect::<Vec<_>>(),
        )
        .expect("leaf SANs");
        leaf_params.is_ca = IsCa::NoCa;
        leaf_params.key_usages = vec![KeyUsagePurpose::DigitalSignature];
        leaf_params.extended_key_usages = vec![ExtendedKeyUsagePurpose::ServerAuth];
        leaf_params
            .distinguished_name
            .push(DnType::CommonName, "smtp");
        let leaf_key = KeyPair::generate().expect("leaf key");
        let leaf_cert = leaf_params
            .signed_by(&leaf_key, &issuer)
            .expect("leaf cert");

        let ca_file = dir.path().join("ca.crt");
        std::fs::write(&ca_file, ca_cert.pem()).expect("write CA");
        let provider = rustls::crypto::CryptoProvider::get_default()
            .expect("install_provider installed one")
            .clone();
        let config = rustls::ServerConfig::builder_with_provider(provider)
            .with_safe_default_protocol_versions()
            .expect("default versions")
            .with_no_client_auth()
            .with_single_cert(
                vec![leaf_cert.der().clone()],
                PrivateKeyDer::Pkcs8(PrivatePkcs8KeyDer::from(leaf_key.serialize_der())),
            )
            .expect("server config");
        Self {
            _dir: dir,
            ca_file,
            server: Arc::new(config),
        }
    }

    fn ca_path(&self) -> String {
        self.ca_file.to_string_lossy().into_owned()
    }

    fn acceptor(&self) -> TlsAcceptor {
        TlsAcceptor::from(Arc::clone(&self.server))
    }
}

/// Builds the certificate fixture off the async runtime: it writes files and
/// generates keys, which is blocking work.
async fn fixture(sans: &'static [&'static str]) -> Fixture {
    tokio::task::spawn_blocking(move || Fixture::new(sans))
        .await
        .expect("fixture task")
}

fn message() -> OutboundEmail {
    OutboundEmail {
        from_address: "support@acme.test".into(),
        from_name: None,
        reply_to: None,
        to_addresses: vec!["client@example.test".into()],
        subject: "TLS test".into(),
        body_text: "body text".into(),
        body_html: None,
        rfc_message_id: "tls1@acme.test".into(),
        in_reply_to: None,
        references: vec![],
    }
}

fn transport(addr: SocketAddr, tls: SmtpTlsConfig, credentials: bool) -> SmtpTransport {
    SmtpTransport {
        host: addr.ip().to_string(),
        port: addr.port(),
        username: credentials.then(|| "marula".into()),
        password: credentials.then(|| "sup3rsecret".into()),
        tls,
    }
}

fn tls_config(mode: SmtpTlsMode, ca: Option<String>) -> SmtpTlsConfig {
    SmtpTlsConfig { mode, ca_file: ca }
}

async fn serve_smtp<S>(
    stream: S,
    greeting: bool,
    capabilities: &'static str,
    seen: Arc<Mutex<Vec<String>>>,
) -> io::Result<()>
where
    S: AsyncRead + AsyncWrite + Unpin + Send,
{
    let (r, mut w) = tokio::io::split(stream);
    let mut r = BufReader::new(r);
    if greeting {
        w.write_all(b"220 test ESMTP\r\n").await?;
        w.flush().await?;
    }
    loop {
        let mut line = String::new();
        if r.read_line(&mut line).await? == 0 {
            break;
        }
        let line = line.trim_end().to_string();
        seen.lock().expect("seen lock").push(line.clone());
        if line.starts_with("EHLO ") {
            w.write_all(capabilities.as_bytes()).await?;
        } else if line.starts_with("AUTH PLAIN ") {
            w.write_all(b"235 ok\r\n").await?;
        } else if line == "DATA" {
            w.write_all(b"354 go\r\n").await?;
            let mut body = Vec::new();
            loop {
                let mut buf = [0u8; 1];
                r.read_exact(&mut buf).await?;
                body.push(buf[0]);
                if body.ends_with(b"\r\n.\r\n") {
                    break;
                }
            }
            seen.lock()
                .expect("seen lock")
                .push(String::from_utf8_lossy(&body).into_owned());
            w.write_all(b"250 queued\r\n").await?;
        } else if line == "QUIT" {
            w.write_all(b"221 bye\r\n").await?;
            w.flush().await?;
            break;
        } else {
            w.write_all(b"250 ok\r\n").await?;
        }
        w.flush().await?;
    }
    Ok(())
}

async fn serve_starttls(
    listener: TcpListener,
    acceptor: TlsAcceptor,
    plain_seen: Arc<Mutex<Vec<String>>>,
    tls_seen: Arc<Mutex<Vec<String>>>,
) {
    let (sock, _) = listener.accept().await.expect("accept");
    let (r, mut w) = tokio::io::split(sock);
    let mut r = BufReader::new(r);
    w.write_all(b"220 test ESMTP\r\n").await.expect("greeting");
    let mut line = String::new();
    r.read_line(&mut line).await.expect("EHLO");
    plain_seen
        .lock()
        .expect("lock")
        .push(line.trim_end().to_string());
    w.write_all(b"250-test\r\n250-STARTTLS\r\n250 SIZE 1024\r\n")
        .await
        .expect("EHLO reply");
    line.clear();
    r.read_line(&mut line).await.expect("STARTTLS");
    plain_seen
        .lock()
        .expect("lock")
        .push(line.trim_end().to_string());
    w.write_all(b"220 go ahead\r\n")
        .await
        .expect("STARTTLS reply");
    w.flush().await.expect("flush");
    let sock = r.into_inner().unsplit(w);
    let Ok(tls) = acceptor.accept(sock).await else {
        return;
    };
    serve_smtp(tls, false, "250-test\r\n250 AUTH PLAIN\r\n", tls_seen)
        .await
        .expect("TLS SMTP dialog");
}

async fn serve_implicit(
    listener: TcpListener,
    acceptor: TlsAcceptor,
    seen: Arc<Mutex<Vec<String>>>,
) {
    let (sock, _) = listener.accept().await.expect("accept");
    let Ok(tls) = acceptor.accept(sock).await else {
        return;
    };
    serve_smtp(tls, true, "250-test\r\n250 AUTH PLAIN\r\n", seen)
        .await
        .expect("TLS SMTP dialog");
}

fn contains_line(seen: &[String], prefix: &str) -> bool {
    seen.iter().any(|line| line.starts_with(prefix))
}

#[tokio::test]
async fn starttls_negotiates_then_sends_auth_and_mail_over_tls() {
    let fixture = fixture(&["127.0.0.1"]).await;
    let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind");
    let addr = listener.local_addr().expect("addr");
    let plain_seen = Arc::new(Mutex::new(Vec::new()));
    let tls_seen = Arc::new(Mutex::new(Vec::new()));
    let server = tokio::spawn(serve_starttls(
        listener,
        fixture.acceptor(),
        Arc::clone(&plain_seen),
        Arc::clone(&tls_seen),
    ));

    let t = transport(
        addr,
        tls_config(SmtpTlsMode::StartTls, Some(fixture.ca_path())),
        true,
    );
    let receipt = t.send(&message()).await.expect("send succeeds");
    server.await.expect("server task");
    assert_eq!(receipt.provider_message_id, None);

    let plain = plain_seen.lock().expect("lock").clone();
    assert_eq!(
        plain,
        vec!["EHLO marula.local".to_string(), "STARTTLS".to_string()],
        "STARTTLS must follow EHLO and precede every credential"
    );
    assert!(
        !contains_line(&plain, "AUTH PLAIN"),
        "AUTH must not travel in plaintext: {plain:?}"
    );

    let tls = tls_seen.lock().expect("lock").clone();
    assert!(
        tls.first().is_some_and(|line| line == "EHLO marula.local"),
        "EHLO must be re-issued after the STARTTLS upgrade: {tls:?}"
    );
    assert!(contains_line(&tls, "AUTH PLAIN "), "{tls:?}");
    assert!(
        contains_line(&tls, "MAIL FROM:<support@acme.test>"),
        "{tls:?}"
    );
    assert!(
        contains_line(&tls, "RCPT TO:<client@example.test>"),
        "{tls:?}"
    );
    assert!(
        tls.iter()
            .any(|line| line.contains("Message-ID: <tls1@acme.test>")),
        "DATA payload arrived over TLS: {tls:?}"
    );
}

#[tokio::test]
async fn starttls_refuses_a_server_without_starttls_and_sends_no_auth() {
    let fixture = fixture(&["127.0.0.1"]).await;
    let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind");
    let addr = listener.local_addr().expect("addr");
    let seen = Arc::new(Mutex::new(Vec::new()));
    let server_seen = Arc::clone(&seen);
    let server = tokio::spawn(async move {
        let (sock, _) = listener.accept().await.expect("accept");
        let (r, mut w) = tokio::io::split(sock);
        let mut r = BufReader::new(r);
        w.write_all(b"220 test ESMTP\r\n").await.expect("greeting");
        let mut line = String::new();
        r.read_line(&mut line).await.expect("EHLO");
        server_seen
            .lock()
            .expect("lock")
            .push(line.trim_end().to_string());
        w.write_all(b"250-test\r\n250 SIZE 1024\r\n")
            .await
            .expect("EHLO reply");
        w.flush().await.expect("flush");
        loop {
            let mut line = String::new();
            if r.read_line(&mut line).await.unwrap_or(0) == 0 {
                break;
            }
            server_seen
                .lock()
                .expect("lock")
                .push(line.trim_end().to_string());
        }
    });

    let t = transport(
        addr,
        tls_config(SmtpTlsMode::StartTls, Some(fixture.ca_path())),
        true,
    );
    let error = t
        .send(&message())
        .await
        .expect_err("a server without STARTTLS must be refused");
    let text = error.to_string();
    assert!(
        matches!(error, TransportError::Unavailable(_)),
        "expected retryable unavailable, got {error:?}"
    );
    assert!(text.contains("does not advertise STARTTLS"), "{text}");
    assert!(text.contains("plaintext"), "{text}");
    assert!(
        !text.contains("sup3rsecret"),
        "refusal must not leak the password: {text}"
    );
    server.await.expect("server task");
    let seen = seen.lock().expect("lock").clone();
    assert_eq!(seen, vec!["EHLO marula.local".to_string()], "{seen:?}");
}

#[tokio::test]
async fn implicit_tls_handshakes_before_the_greeting_and_sends_mail() {
    let fixture = fixture(&["127.0.0.1"]).await;
    let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind");
    let addr = listener.local_addr().expect("addr");
    let seen = Arc::new(Mutex::new(Vec::new()));
    let server = tokio::spawn(serve_implicit(
        listener,
        fixture.acceptor(),
        Arc::clone(&seen),
    ));

    let t = transport(
        addr,
        tls_config(SmtpTlsMode::Implicit, Some(fixture.ca_path())),
        true,
    );
    let receipt = t.send(&message()).await.expect("send succeeds");
    server.await.expect("server task");
    assert_eq!(receipt.provider_message_id, None);

    let seen = seen.lock().expect("lock").clone();
    assert!(
        seen.first().is_some_and(|line| line == "EHLO marula.local"),
        "the server greeting and commands arrive over TLS: {seen:?}"
    );
    assert!(contains_line(&seen, "AUTH PLAIN "), "{seen:?}");
    assert!(
        contains_line(&seen, "MAIL FROM:<support@acme.test>"),
        "{seen:?}"
    );
    assert!(
        seen.iter()
            .any(|line| line.contains("Message-ID: <tls1@acme.test>")),
        "{seen:?}"
    );
}

#[tokio::test]
async fn starttls_rejects_an_untrusted_ca_without_sending_credentials() {
    let server_fixture = fixture(&["127.0.0.1"]).await;
    let other_fixture = fixture(&["127.0.0.1"]).await;
    let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind");
    let addr = listener.local_addr().expect("addr");
    let plain_seen = Arc::new(Mutex::new(Vec::new()));
    let tls_seen = Arc::new(Mutex::new(Vec::new()));
    let server = tokio::spawn(serve_starttls(
        listener,
        server_fixture.acceptor(),
        Arc::clone(&plain_seen),
        Arc::clone(&tls_seen),
    ));

    let t = transport(
        addr,
        tls_config(SmtpTlsMode::StartTls, Some(other_fixture.ca_path())),
        true,
    );
    let error = t
        .send(&message())
        .await
        .expect_err("a leaf from another CA must not verify");
    let text = error.to_string();
    assert!(matches!(error, TransportError::Unavailable(_)), "{text}");
    assert!(text.contains("TLS handshake failed"), "{text}");
    assert!(!text.contains("sup3rsecret"), "{text}");
    server.await.expect("server task");

    let plain = plain_seen.lock().expect("lock").clone();
    assert_eq!(plain, vec!["EHLO marula.local", "STARTTLS"], "{plain:?}");
    assert!(
        !contains_line(&plain, "AUTH PLAIN"),
        "no credentials before the TLS handshake: {plain:?}"
    );
    assert!(tls_seen.lock().expect("lock").is_empty());
}

#[tokio::test]
async fn a_hostname_the_leaf_lacks_is_refused() {
    let fixture = fixture(&["smtp.internal.test"]).await;
    let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind");
    let addr = listener.local_addr().expect("addr");
    let seen = Arc::new(Mutex::new(Vec::new()));
    let server = tokio::spawn(serve_implicit(
        listener,
        fixture.acceptor(),
        Arc::clone(&seen),
    ));

    let t = transport(
        addr,
        tls_config(SmtpTlsMode::Implicit, Some(fixture.ca_path())),
        true,
    );
    let error = t
        .send(&message())
        .await
        .expect_err("the leaf does not name 127.0.0.1");
    let text = error.to_string();
    assert!(matches!(error, TransportError::Unavailable(_)), "{text}");
    assert!(text.contains("TLS handshake failed"), "{text}");
    server.await.expect("server task");
    assert!(seen.lock().expect("lock").is_empty());
}

#[tokio::test]
async fn a_missing_trust_bundle_is_reported_before_connecting() {
    install_provider();
    let missing = format!("/nonexistent/smtp-ca-{}.crt", std::process::id());
    let t = SmtpTransport {
        host: "127.0.0.1".into(),
        port: 1,
        username: Some("marula".into()),
        password: Some("sup3rsecret".into()),
        tls: tls_config(SmtpTlsMode::Implicit, Some(missing.clone())),
    };
    let error = t
        .send(&message())
        .await
        .expect_err("a missing CA file must fail");
    let text = error.to_string();
    assert!(matches!(error, TransportError::Unavailable(_)), "{text}");
    assert!(text.contains(&missing), "{text}");
    assert!(text.contains("SMTP_TLS_CA"), "{text}");
    assert!(!text.contains("sup3rsecret"), "{text}");
}

#[tokio::test]
async fn an_unrecognised_mode_fails_closed() {
    let t = SmtpTransport {
        host: "127.0.0.1".into(),
        port: 1,
        username: None,
        password: None,
        tls: tls_config(SmtpTlsMode::Invalid("startls".into()), None),
    };
    let error = t
        .send(&message())
        .await
        .expect_err("an unknown mode must not fall back to plaintext");
    let text = error.to_string();
    assert!(matches!(error, TransportError::Unavailable(_)), "{text}");
    assert!(text.contains("SMTP_TLS_MODE"), "{text}");
    assert!(text.contains("startls"), "{text}");
    assert!(text.contains("not recognised"), "{text}");
}

#[tokio::test]
async fn malformed_ehlo_reply_is_unavailable_and_sends_no_auth() {
    let fixture = fixture(&["127.0.0.1"]).await;
    let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind");
    let addr = listener.local_addr().expect("addr");
    let seen = Arc::new(Mutex::new(Vec::new()));
    let server_seen = Arc::clone(&seen);
    let server = tokio::spawn(async move {
        let (sock, _) = listener.accept().await.expect("accept");
        let (r, mut w) = tokio::io::split(sock);
        let mut r = BufReader::new(r);
        w.write_all(b"220 test ESMTP\r\n").await.expect("greeting");
        let mut line = String::new();
        r.read_line(&mut line).await.expect("EHLO");
        server_seen
            .lock()
            .expect("lock")
            .push(line.trim_end().to_string());
        w.write_all(b"not a reply\r\n").await.expect("bad reply");
        w.flush().await.expect("flush");
    });

    let t = transport(
        addr,
        tls_config(SmtpTlsMode::StartTls, Some(fixture.ca_path())),
        true,
    );
    let error = t
        .send(&message())
        .await
        .expect_err("malformed reply must fail");
    let text = error.to_string();
    assert!(matches!(error, TransportError::Unavailable(_)), "{text}");
    assert!(
        text.contains("bad code") || text.contains("malformed reply"),
        "{text}"
    );
    server.await.expect("server task");
    let seen = seen.lock().expect("lock").clone();
    assert_eq!(seen, vec!["EHLO marula.local".to_string()], "{seen:?}");
}

#[tokio::test]
async fn a_starttls_command_refusal_keeps_its_reply_class() {
    let fixture = fixture(&["127.0.0.1"]).await;
    let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind");
    let addr = listener.local_addr().expect("addr");
    let server = tokio::spawn(async move {
        let (sock, _) = listener.accept().await.expect("accept");
        let (r, mut w) = tokio::io::split(sock);
        let mut r = BufReader::new(r);
        w.write_all(b"220 test ESMTP\r\n").await.expect("greeting");
        let mut line = String::new();
        r.read_line(&mut line).await.expect("EHLO");
        w.write_all(b"250-test\r\n250 STARTTLS\r\n")
            .await
            .expect("EHLO reply");
        line.clear();
        r.read_line(&mut line).await.expect("STARTTLS");
        w.write_all(b"454 4.7.0 TLS not available right now\r\n")
            .await
            .expect("refusal");
        w.flush().await.expect("flush");
    });

    let t = transport(
        addr,
        tls_config(SmtpTlsMode::StartTls, Some(fixture.ca_path())),
        true,
    );
    let error = t
        .send(&message())
        .await
        .expect_err("STARTTLS refusal must fail the send");
    assert!(
        matches!(error, TransportError::Throttled(_)),
        "4yz is transient, got {error:?}"
    );
    assert!(error.to_string().contains("STARTTLS"), "{}", error);
    server.await.expect("server task");
}

#[tokio::test]
async fn an_oversized_ehlo_reply_is_refused() {
    let fixture = fixture(&["127.0.0.1"]).await;
    let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind");
    let addr = listener.local_addr().expect("addr");
    let server = tokio::spawn(async move {
        let (sock, _) = listener.accept().await.expect("accept");
        let (r, mut w) = tokio::io::split(sock);
        let mut r = BufReader::new(r);
        w.write_all(b"220 test ESMTP\r\n").await.expect("greeting");
        let mut line = String::new();
        r.read_line(&mut line).await.expect("EHLO");
        for _ in 0..70 {
            w.write_all(b"250-continuation\r\n").await.expect("line");
        }
        w.write_all(b"250 done\r\n").await.expect("final");
        w.flush().await.expect("flush");
    });

    let t = transport(
        addr,
        tls_config(SmtpTlsMode::StartTls, Some(fixture.ca_path())),
        true,
    );
    let error = t
        .send(&message())
        .await
        .expect_err("an unbounded continuation reply must be refused");
    let text = error.to_string();
    assert!(matches!(error, TransportError::Unavailable(_)), "{text}");
    assert!(
        text.contains("more than 64 lines") || text.contains("reply line exceeds"),
        "{text}"
    );
    assert!(
        !text.contains("sup3rsecret"),
        "refusal must not leak the password: {text}"
    );
    server.await.expect("server task");
}

#[tokio::test]
async fn plaintext_mode_ignores_tls_settings() {
    let _guard = ENV_LOCK.lock().await;
    std::env::remove_var("MARULA_REQUIRE_TRANSPORT_TLS");
    let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind");
    let addr = listener.local_addr().expect("addr");
    let seen = Arc::new(Mutex::new(Vec::new()));
    let server = tokio::spawn(async move {
        let (sock, _) = listener.accept().await.expect("accept");
        serve_smtp(sock, true, "250-test\r\n250 SIZE 1024\r\n", seen)
            .await
            .expect("plain SMTP dialog");
    });

    let t = transport(
        addr,
        tls_config(SmtpTlsMode::None, Some("/nonexistent/unused-ca.crt".into())),
        true,
    );
    t.send(&message()).await.expect("plain mode still sends");
    server.await.expect("server task");
    // The default mode is unchanged: plaintext commands and no TLS upgrade.
}

#[tokio::test]
async fn transport_flag_refuses_plaintext_smtp_at_send_time() {
    let _guard = ENV_LOCK.lock().await;
    std::env::set_var("MARULA_REQUIRE_TRANSPORT_TLS", "1");
    let t = SmtpTransport {
        host: "127.0.0.1".into(),
        port: 1,
        username: None,
        password: None,
        tls: SmtpTlsConfig::default(),
    };
    let error = t
        .send(&message())
        .await
        .expect_err("the posture flag must refuse plaintext SMTP");
    std::env::remove_var("MARULA_REQUIRE_TRANSPORT_TLS");
    let text = error.to_string();
    assert!(matches!(error, TransportError::Unavailable(_)), "{text}");
    assert!(text.contains("MARULA_REQUIRE_TRANSPORT_TLS"), "{text}");
    assert!(text.contains("plaintext SMTP is refused"), "{text}");
}
