//! Probe a TLS endpoint and report what the handshake actually agreed.
//!
//! Purpose: prove the *client* path is hybrid, not just that a server accepts
//! the hybrid group. A server-side handshake can succeed while the
//! application itself negotiates classical key exchange, so this probe uses
//! the process's installed provider (the one every real client in the binary
//! uses), performs the protocol preamble the link needs, and reads
//! `negotiated_key_exchange_group()` back off the completed handshake.
//!
//! Three preambles cover the inventory. Postgres answers a single-byte
//! `SSLRequest` packet with `S`; SMTP offers `STARTTLS` after `EHLO`; Valkey,
//! the S3 terminator and the OTLP collector speak TLS from the first byte and
//! need no preamble.
//!
//! Non-purpose: no application protocol. The probe does not send a query, a
//! command or a request after the handshake, and it does not validate a
//! certificate beyond the trust bundle it is given. Its verdict is about the
//! transport.

use std::io::{self, Read, Write};
use std::net::{SocketAddr, TcpStream, ToSocketAddrs};
use std::sync::mpsc;
use std::sync::Arc;
use std::time::{Duration, Instant};

use rustls::pki_types::{CertificateDer, ServerName};
use rustls::{ClientConfig, ClientConnection, RootCertStore};

use crate::{REQUIRED_KX_GROUP, REQUIRED_KX_GROUP_NAME};

/// How long a probe waits for a TCP connection.
const CONNECT_TIMEOUT: Duration = Duration::from_secs(10);

/// How long it waits for any single read or write.
const IO_TIMEOUT: Duration = Duration::from_secs(10);

/// The protocol exchange that precedes the TLS handshake.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StartTls {
    /// Postgres `SSLRequest` (8 bytes, code 80877103), answered with `S`.
    Postgres,
    /// SMTP `EHLO`, then `STARTTLS`, answered with `220`.
    Smtp,
}

/// Where to connect and what name the certificate must carry.
#[derive(Debug, Clone, Copy)]
pub struct Target<'a> {
    /// TCP host or IP to dial. May differ from `servername` (a probe often
    /// dials loopback and asks the certificate for its service name).
    pub host: &'a str,
    /// TCP port.
    pub port: u16,
    /// SNI name and certificate identity to verify.
    pub servername: &'a str,
    /// Protocol preamble, or `None` for a bare handshake.
    pub starttls: Option<StartTls>,
}

/// What a completed handshake agreed.
#[derive(Debug, Clone)]
pub struct Report {
    /// TLS protocol version, e.g. `TLSv1_3`.
    pub protocol_version: String,
    /// Negotiated cipher suite, e.g. `TLS13_AES_256_GCM_SHA384`.
    pub cipher_suite: String,
    /// The key-exchange group, or `None` when the handshake is TLS 1.2.
    pub key_exchange_group: Option<String>,
    /// Whether [`Self::key_exchange_group`] is [`REQUIRED_KX_GROUP`].
    pub hybrid: bool,
    /// SHA-256 of the leaf certificate the endpoint presented, so the caller
    /// can compare it with the expected generation's leaf fingerprint.
    pub leaf_fingerprint_sha256: Option<String>,
}

impl Report {
    /// Whether the negotiated group is the hybrid post-quantum one.
    pub fn is_hybrid(&self) -> bool {
        self.hybrid
    }

    /// The acceptance check: a live link must negotiate the hybrid group.
    ///
    /// TLS 1.2 has no key-exchange group on the wire, so it fails here by
    /// definition; the transport target is TLS 1.3, which does.
    pub fn ensure_hybrid(&self) -> Result<(), Error> {
        if self.hybrid {
            return Ok(());
        }
        Err(Error::ClassicalKeyExchange {
            negotiated: self
                .key_exchange_group
                .clone()
                .unwrap_or_else(|| "none (TLS 1.2 or earlier)".to_owned()),
            required: REQUIRED_KX_GROUP_NAME,
        })
    }
}

/// Why a probe did not produce a report.
#[derive(Debug, thiserror::Error)]
pub enum Error {
    /// The host name did not resolve to an address.
    #[error("resolving {host}:{port}: {source}")]
    Resolve {
        host: String,
        port: u16,
        #[source]
        source: io::Error,
    },

    /// Every resolved address refused or timed out.
    #[error("connecting to {host}:{port}: {source}")]
    Connect {
        host: String,
        port: u16,
        #[source]
        source: io::Error,
    },

    /// A read or write in the preamble or the handshake failed.
    #[error("{stage}: {source}")]
    Io {
        stage: &'static str,
        #[source]
        source: io::Error,
    },

    /// The file the operator pointed at held no certificates.
    #[error("the trust bundle holds no CERTIFICATE blocks")]
    EmptyTrustBundle,

    /// The trust bundle was not valid PEM.
    #[error("decoding the trust bundle: {0}")]
    Pem(#[from] pem::PemError),

    /// A certificate in the bundle was rejected as a trust anchor.
    #[error("adding a trust anchor: {source}")]
    Root {
        #[source]
        source: rustls::Error,
    },

    /// The SNI name is not a valid DNS name (an IP literal, for example).
    #[error("{servername:?} is not a valid TLS server name: {source}")]
    ServerName {
        servername: String,
        #[source]
        source: rustls::pki_types::InvalidDnsNameError,
    },

    /// No process provider was installed before the probe ran.
    #[error("no process TLS provider is installed; call core_tls::install() before probing")]
    NoProvider,

    /// The client configuration could not be built from the provider.
    #[error("building the TLS client configuration: {source}")]
    Config {
        #[source]
        source: rustls::Error,
    },

    /// The handshake could not be started.
    #[error("starting the TLS handshake: {source}")]
    Handshake {
        #[source]
        source: rustls::Error,
    },

    /// The peer refused the preamble, or answered something else.
    #[error("the peer did not follow the protocol preamble: {0}")]
    Preamble(String),

    /// The caller's timeout cannot be added to the monotonic clock.
    #[error("the probe duration {deadline:?} is too large for the monotonic clock")]
    DeadlineOutOfRange { deadline: Duration },

    /// The handshake succeeded with a non-hybrid group.
    #[error("negotiated {negotiated}, not {required}: this client path is classical")]
    ClassicalKeyExchange {
        negotiated: String,
        required: &'static str,
    },
}

/// Run the probe against `target`, trusting only the PEM certificates in
/// `trust_bundle`.
///
/// The caller is expected to have installed the process provider first
/// (`crate::install()`), which is what makes this the same provider the real
/// clients use. Without one this returns [`Error::NoProvider`] rather than
/// letting rustls' builder panic.
pub fn probe(target: Target<'_>, trust_bundle: &[u8]) -> Result<Report, Error> {
    probe_with_timeout(target, trust_bundle, CONNECT_TIMEOUT, IO_TIMEOUT)
}

/// Run the probe under one elapsed-time deadline covering address resolution,
/// connection, protocol preamble and the TLS handshake. Every blocking
/// operation receives only the remaining budget, so a peer that drips reply
/// lines inside the per-read timeout cannot extend a link past `deadline`.
pub fn probe_with_deadline(
    target: Target<'_>,
    trust_bundle: &[u8],
    deadline: Duration,
) -> Result<Report, Error> {
    let deadline_at = Instant::now()
        .checked_add(deadline)
        .ok_or(Error::DeadlineOutOfRange { deadline })?;
    let provider = rustls::crypto::CryptoProvider::get_default()
        .cloned()
        .ok_or(Error::NoProvider)?;
    let roots = roots_from_pem(trust_bundle)?;
    let config = ClientConfig::builder_with_provider(provider)
        .with_safe_default_protocol_versions()
        .map_err(|source| Error::Config { source })?
        .with_root_certificates(roots)
        .with_no_client_auth();
    let server_name =
        ServerName::try_from(target.servername.to_owned()).map_err(|source| Error::ServerName {
            servername: target.servername.to_owned(),
            source,
        })?;
    let mut connection = ClientConnection::new(Arc::new(config), server_name)
        .map_err(|source| Error::Handshake { source })?;

    let stream = connect_until(target, deadline_at)?;
    let mut stream = DeadlineStream {
        stream,
        deadline: deadline_at,
    };
    match target.starttls {
        Some(StartTls::Postgres) => postgres_preamble(&mut stream)?,
        Some(StartTls::Smtp) => smtp_preamble(&mut stream)?,
        None => {}
    }

    connection
        .complete_io(&mut stream)
        .map_err(|source| Error::Io {
            stage: "TLS handshake",
            source,
        })?;
    Ok(report_from_connection(&connection))
}

fn report_from_connection(connection: &ClientConnection) -> Report {
    let protocol_version = connection
        .protocol_version()
        .map(|version| format!("{version:?}"))
        .unwrap_or_else(|| "none".to_owned());
    let cipher_suite = connection
        .negotiated_cipher_suite()
        .map(|suite| format!("{:?}", suite.suite()))
        .unwrap_or_else(|| "none".to_owned());
    let group = connection.negotiated_key_exchange_group();
    let key_exchange_group = group.map(|group| format!("{:?}", group.name()));
    let hybrid = group
        .map(|group| group.name() == REQUIRED_KX_GROUP)
        .unwrap_or(false);
    let leaf_fingerprint_sha256 = connection
        .peer_certificates()
        .and_then(|chain| chain.first())
        .map(|cert| crate::lifecycle::sha256_hex(cert.as_ref()));
    Report {
        protocol_version,
        cipher_suite,
        key_exchange_group,
        hybrid,
        leaf_fingerprint_sha256,
    }
}

/// Run the probe with explicit connect and per-operation I/O timeouts.
///
/// Used by the synthetic internal-link probes and the rotation drill, where a
/// dead peer must fail inside a known budget rather than holding a thread for
/// the default ten seconds per phase. Every socket write and read gets
/// `io_timeout`; the TCP connect gets `connect_timeout`. The verification
/// path, preamble and report are identical to [`probe`].
pub fn probe_with_timeout(
    target: Target<'_>,
    trust_bundle: &[u8],
    connect_timeout: Duration,
    io_timeout: Duration,
) -> Result<Report, Error> {
    let provider = rustls::crypto::CryptoProvider::get_default()
        .cloned()
        .ok_or(Error::NoProvider)?;
    let roots = roots_from_pem(trust_bundle)?;
    let config = ClientConfig::builder_with_provider(provider)
        .with_safe_default_protocol_versions()
        .map_err(|source| Error::Config { source })?
        .with_root_certificates(roots)
        .with_no_client_auth();
    let server_name =
        ServerName::try_from(target.servername.to_owned()).map_err(|source| Error::ServerName {
            servername: target.servername.to_owned(),
            source,
        })?;
    let mut connection = ClientConnection::new(Arc::new(config), server_name)
        .map_err(|source| Error::Handshake { source })?;

    let mut stream = connect(target, connect_timeout, io_timeout)?;
    match target.starttls {
        Some(StartTls::Postgres) => postgres_preamble(&mut stream)?,
        Some(StartTls::Smtp) => smtp_preamble(&mut stream)?,
        None => {}
    }

    connection
        .complete_io(&mut stream)
        .map_err(|source| Error::Io {
            stage: "TLS handshake",
            source,
        })?;

    Ok(report_from_connection(&connection))
}

/// Build a trust store from every `CERTIFICATE` block in `bundle`.
pub fn roots_from_pem(bundle: &[u8]) -> Result<RootCertStore, Error> {
    let mut roots = RootCertStore::empty();
    let mut count = 0usize;
    for block in pem::parse_many(bundle)? {
        if block.tag() != "CERTIFICATE" {
            continue;
        }
        roots
            .add(CertificateDer::from(block.into_contents()))
            .map_err(|source| Error::Root { source })?;
        count += 1;
    }
    if count == 0 {
        return Err(Error::EmptyTrustBundle);
    }
    Ok(roots)
}

fn connect(
    target: Target<'_>,
    connect_timeout: Duration,
    io_timeout: Duration,
) -> Result<TcpStream, Error> {
    let addresses = (target.host, target.port)
        .to_socket_addrs()
        .map_err(|source| Error::Resolve {
            host: target.host.to_owned(),
            port: target.port,
            source,
        })?;

    let mut last: Option<io::Error> = None;
    for address in addresses {
        match TcpStream::connect_timeout(&address, connect_timeout) {
            Ok(stream) => {
                stream
                    .set_read_timeout(Some(io_timeout))
                    .map_err(|source| Error::Io {
                        stage: "setting the read timeout",
                        source,
                    })?;
                stream
                    .set_write_timeout(Some(io_timeout))
                    .map_err(|source| Error::Io {
                        stage: "setting the write timeout",
                        source,
                    })?;
                return Ok(stream);
            }
            Err(error) => last = Some(error),
        }
    }

    Err(Error::Connect {
        host: target.host.to_owned(),
        port: target.port,
        source: last.unwrap_or_else(|| {
            io::Error::new(io::ErrorKind::NotFound, "the name resolved to no addresses")
        }),
    })
}

fn timeout_io(stage: &'static str) -> Error {
    Error::Io {
        stage,
        source: io::Error::new(io::ErrorKind::TimedOut, "probe deadline elapsed"),
    }
}

fn normalise_timeout(error: io::Error) -> io::Error {
    if matches!(
        error.kind(),
        io::ErrorKind::WouldBlock | io::ErrorKind::TimedOut
    ) {
        io::Error::new(io::ErrorKind::TimedOut, "probe deadline elapsed")
    } else {
        error
    }
}

/// A stream whose every read or write is capped by the remaining budget of one
/// deadline, so rustls' `complete_io` loop cannot exceed the link timeout.
struct DeadlineStream {
    stream: TcpStream,
    deadline: Instant,
}

impl DeadlineStream {
    fn remaining(&self) -> io::Result<Duration> {
        let now = Instant::now();
        if now >= self.deadline {
            return Err(io::Error::new(
                io::ErrorKind::TimedOut,
                "probe deadline elapsed",
            ));
        }
        Ok(self.deadline - now)
    }
}

impl Read for DeadlineStream {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        let remaining = self.remaining()?;
        self.stream.set_read_timeout(Some(remaining))?;
        self.stream.read(buf).map_err(normalise_timeout)
    }
}

impl Write for DeadlineStream {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        let remaining = self.remaining()?;
        self.stream.set_write_timeout(Some(remaining))?;
        self.stream.write(buf).map_err(normalise_timeout)
    }

    fn flush(&mut self) -> io::Result<()> {
        self.stream.flush()
    }
}

/// Resolve `host:port` in a worker thread and wait only for the remaining
/// budget. A stuck libc resolver cannot extend the probe past its deadline.
fn resolve_with<F>(
    host: String,
    port: u16,
    deadline: Instant,
    resolver: F,
) -> Result<Vec<SocketAddr>, Error>
where
    F: FnOnce(String, u16) -> io::Result<Vec<SocketAddr>> + Send + 'static,
{
    let now = Instant::now();
    if now >= deadline {
        return Err(timeout_io("resolving"));
    }
    let (sender, receiver) = mpsc::sync_channel(1);
    std::thread::Builder::new()
        .name("marula-tls-resolve".to_owned())
        .spawn(move || {
            let _ = sender.send(resolver(host, port));
        })
        .map_err(|source| Error::Resolve {
            host: "resolver".to_owned(),
            port,
            source,
        })?;
    match receiver.recv_timeout(deadline - now) {
        Ok(Ok(addresses)) => Ok(addresses),
        Ok(Err(source)) => Err(Error::Resolve {
            host: "resolved host".to_owned(),
            port,
            source,
        }),
        Err(mpsc::RecvTimeoutError::Timeout) => Err(timeout_io("resolving")),
        Err(mpsc::RecvTimeoutError::Disconnected) => Err(Error::Resolve {
            host: "resolver".to_owned(),
            port,
            source: io::Error::other("resolver thread ended without a result"),
        }),
    }
}

fn resolve_until(host: &str, port: u16, deadline: Instant) -> Result<Vec<SocketAddr>, Error> {
    let owned_host = host.to_owned();
    let resolved_host = owned_host.clone();
    resolve_with(owned_host, port, deadline, move |host, port| {
        (host.as_str(), port)
            .to_socket_addrs()
            .map(|addresses| addresses.collect())
    })
    .map_err(|error| match error {
        Error::Resolve { source, .. } => Error::Resolve {
            host: resolved_host,
            port,
            source,
        },
        other => other,
    })
}

fn connect_until(target: Target<'_>, deadline: Instant) -> Result<TcpStream, Error> {
    let addresses = resolve_until(target.host, target.port, deadline)?;
    let mut last: Option<io::Error> = None;
    for address in addresses {
        let now = Instant::now();
        if now >= deadline {
            return Err(timeout_io("connecting"));
        }
        let remaining = deadline - now;
        match TcpStream::connect_timeout(&address, remaining) {
            Ok(stream) => return Ok(stream),
            Err(error)
                if matches!(
                    error.kind(),
                    io::ErrorKind::WouldBlock | io::ErrorKind::TimedOut
                ) =>
            {
                return Err(timeout_io("connecting"));
            }
            Err(error) => last = Some(error),
        }
    }
    Err(Error::Connect {
        host: target.host.to_owned(),
        port: target.port,
        source: last.unwrap_or_else(|| {
            io::Error::new(io::ErrorKind::NotFound, "the name resolved to no addresses")
        }),
    })
}

fn postgres_preamble<R: Read + Write>(stream: &mut R) -> Result<(), Error> {
    // Length 8, then 80877103 (0x04D2162F): the protocol's TLS request.
    stream
        .write_all(&[0, 0, 0, 8, 0x04, 0xD2, 0x16, 0x2F])
        .map_err(|source| Error::Io {
            stage: "writing the Postgres SSLRequest",
            source,
        })?;
    let mut answer = [0u8; 1];
    stream.read_exact(&mut answer).map_err(|source| Error::Io {
        stage: "reading the Postgres SSLRequest answer",
        source,
    })?;
    match answer[0] {
        b'S' => Ok(()),
        b'N' => Err(Error::Preamble(
            "the Postgres server answered N (TLS not available)".to_owned(),
        )),
        other => Err(Error::Preamble(format!(
            "the Postgres server answered {other:#x}, which is neither S nor N"
        ))),
    }
}

fn smtp_preamble<R: Read + Write>(stream: &mut R) -> Result<(), Error> {
    let greeting = read_reply(stream, "reading the SMTP greeting")?;
    if greeting.code != "220" {
        return Err(Error::Preamble(format!(
            "the SMTP greeting carried {}, not 220",
            greeting.code
        )));
    }

    write_line(stream, "EHLO marula-probe\r\n", "writing SMTP EHLO")?;
    let ehlo = read_reply(stream, "reading the SMTP EHLO reply")?;
    if ehlo.code != "250" {
        return Err(Error::Preamble(format!(
            "the SMTP EHLO reply carried {}, not 250",
            ehlo.code
        )));
    }
    if !ehlo.text.to_ascii_uppercase().contains("STARTTLS") {
        return Err(Error::Preamble(
            "the SMTP server does not advertise STARTTLS".to_owned(),
        ));
    }

    write_line(stream, "STARTTLS\r\n", "writing SMTP STARTTLS")?;
    let reply = read_reply(stream, "reading the SMTP STARTTLS reply")?;
    if reply.code != "220" {
        return Err(Error::Preamble(format!(
            "the SMTP STARTTLS reply carried {}, not 220",
            reply.code
        )));
    }
    Ok(())
}

/// One complete SMTP reply: the three-digit code and every text line after it.
struct SmtpReply {
    code: String,
    text: String,
}

/// Read a complete SMTP reply.
///
/// RFC 5321 allows both multi-line replies (`250-foo` … `250 bar`) and a final
/// line that is only the code (`250`). A line continues when the byte after
/// the code is `-`; any other byte (a space, CR, or the end of the line) ends
/// the reply. Reading one line and calling it final would stall on a bare code
/// and leave a multi-line greeting half-consumed.
fn read_reply<R: Read>(stream: &mut R, stage: &'static str) -> Result<SmtpReply, Error> {
    let mut text = String::new();
    loop {
        let line = read_line(stream, stage)?;
        let bytes = line.as_bytes();
        if bytes.len() < 3 || !bytes[..3].iter().all(u8::is_ascii_digit) {
            return Err(Error::Preamble(format!(
                "expected an SMTP reply code, got {line:?}"
            )));
        }
        let code = String::from_utf8_lossy(&bytes[..3]).into_owned();
        let continues = bytes.get(3) == Some(&b'-');
        let body_start = if continues || bytes.get(3) == Some(&b' ') {
            4
        } else {
            3
        };
        if body_start < bytes.len() {
            text.push_str(&String::from_utf8_lossy(&bytes[body_start..]));
            text.push('\n');
        }
        if !continues {
            return Ok(SmtpReply { code, text });
        }
    }
}

fn write_line<W: Write>(stream: &mut W, line: &str, stage: &'static str) -> Result<(), Error> {
    stream
        .write_all(line.as_bytes())
        .map_err(|source| Error::Io { stage, source })
}

/// Read one CRLF- (or bare LF-) terminated line, one byte at a time so no
/// TLS bytes are consumed before the handshake begins.
fn read_line<R: Read>(stream: &mut R, stage: &'static str) -> Result<String, Error> {
    let mut line = Vec::new();
    loop {
        let mut byte = [0u8; 1];
        stream
            .read_exact(&mut byte)
            .map_err(|source| Error::Io { stage, source })?;
        line.push(byte[0]);
        if line.ends_with(b"\n") {
            break;
        }
        if line.len() > 4096 {
            return Err(Error::Preamble(
                "the peer sent a line longer than 4096 bytes".to_owned(),
            ));
        }
    }
    String::from_utf8(line)
        .map_err(|_| Error::Preamble("the peer sent a non-UTF-8 line".to_owned()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_unrepresentable_deadline_is_rejected_without_panicking() {
        let error = probe_with_deadline(
            Target {
                host: "127.0.0.1",
                port: 1,
                servername: "postgres",
                starttls: None,
            },
            b"",
            Duration::MAX,
        )
        .expect_err("an overflowing deadline must be an error");
        assert!(
            matches!(error, Error::DeadlineOutOfRange { .. }),
            "{error:?}"
        );
    }

    #[test]
    fn address_resolution_is_bounded_by_the_probe_deadline() {
        let started = Instant::now();
        let deadline = started + Duration::from_millis(80);
        let error = resolve_with(
            "slow-resolver.example.test".to_owned(),
            443,
            deadline,
            |_host, _port| {
                std::thread::sleep(Duration::from_millis(500));
                Ok(vec![SocketAddr::from(([127, 0, 0, 1], 443))])
            },
        )
        .expect_err("a slow resolver must not extend the link past its deadline");
        let elapsed = started.elapsed();
        assert!(
            matches!(
                error,
                Error::Io {
                    ref source, ..
                } if matches!(
                    source.kind(),
                    io::ErrorKind::TimedOut | io::ErrorKind::WouldBlock
                )
            ),
            "expected deadline timeout from resolution, got {error:?}"
        );
        assert!(
            elapsed < Duration::from_millis(350),
            "resolution must stop near its 80ms deadline: {elapsed:?}"
        );
    }
}
