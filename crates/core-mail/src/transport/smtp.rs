//! SMTP adapter: a minimal RFC 5321 client over tokio TCP — EHLO, optional
//! AUTH PLAIN, MAIL/RCPT/DATA. Targets local relays and Mailpit (dev) plus
//! self-host smarthosts and public submission relays.
//!
//! Transport TLS is selected by `SMTP_TLS_MODE` (and per-transport
//! [`SmtpTlsConfig`]):
//! - `none` (default) speaks plain SMTP for the dev stack at `mailpit:1025`;
//!   with `MARULA_REQUIRE_TRANSPORT_TLS=1` the client refuses it at send time
//!   and the service refuses boot, unless `EMAIL_TRANSPORT` is not `smtp`.
//! - `starttls` requires the server to advertise `STARTTLS` after `EHLO`,
//!   negotiates it, and re-issues `EHLO` before any `AUTH` or mail command.
//! - `implicit` performs the TLS handshake before the server greeting, for
//!   port 465 style listeners.
//!
//! Certificates are verified against the PEM trust bundle named by
//! `SMTP_TLS_CA` (default `/etc/marula/tls/ca.crt`, the internal CA the
//! shipped stack mounts), with hostname verification against the configured
//! relay host. Public relays use a bundle that carries their public roots,
//! such as the generated `bundle.crt`. Verification is never disabled: an
//! untrusted chain, a name the leaf does not carry or a missing trust file
//! fails the send.
//!
//! None-mode note: this adapter has no implicit none mode; configure
//! `EMAIL_TRANSPORT=none` to keep mail queued without sending.

use crate::transport::{MailTransport, OutboundEmail, SendReceipt, TransportError};
use async_trait::async_trait;
use base64::Engine;
use rustls::pki_types::ServerName;
use rustls::{ClientConfig, RootCertStore};
use std::sync::Arc;
use std::time::Duration;
use tokio::io::{
    AsyncBufReadExt, AsyncRead, AsyncWrite, AsyncWriteExt, BufReader, ReadHalf, WriteHalf,
};
use tokio::net::TcpStream;
use tokio_rustls::TlsConnector;

/// How long a TLS handshake may take before the send fails as retryable.
const TLS_HANDSHAKE_TIMEOUT: Duration = Duration::from_secs(30);

/// Upper bounds on one server reply line, the number of continuation lines
/// in one reply, and the text retained from an EHLO capability reply.
const MAX_SMTP_LINE_BYTES: usize = 4096;
const MAX_SMTP_REPLY_LINES: usize = 64;
const MAX_SMTP_REPLY_TEXT_BYTES: usize = 16 * 1024;

/// Environment variable choosing the SMTP transport security: `none`,
/// `starttls` or `implicit`.
pub const SMTP_TLS_MODE_ENV: &str = "SMTP_TLS_MODE";

/// Environment variable naming the PEM trust bundle the SMTP client verifies
/// the server against.
pub const SMTP_TLS_CA_ENV: &str = "SMTP_TLS_CA";

/// Container path of the internal CA the shipped stack mounts. Used when
/// [`SMTP_TLS_CA_ENV`] is unset or blank.
pub const DEFAULT_SMTP_TLS_CA: &str = "/etc/marula/tls/ca.crt";

/// Environment variable that arms the process-wide transport TLS posture.
const REQUIRE_TRANSPORT_TLS_ENV: &str = "MARULA_REQUIRE_TRANSPORT_TLS";

/// How the SMTP client protects the TCP connection.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub enum SmtpTlsMode {
    /// Plain SMTP. The dev stack's default against Mailpit.
    #[default]
    None,
    /// Require `STARTTLS` after `EHLO`, then re-issue `EHLO` over TLS.
    StartTls,
    /// TLS from the first byte, for port 465 style listeners.
    Implicit,
    /// An unreadable value. Kept as a distinct state so a typo in
    /// `SMTP_TLS_MODE` fails the send instead of silently downgrading to
    /// plaintext.
    Invalid(String),
}

impl SmtpTlsMode {
    /// Parses the env-shaped value. Unset or blank means `none`.
    #[must_use]
    pub fn parse(value: Option<&str>) -> Self {
        let Some(value) = value.map(str::trim).filter(|value| !value.is_empty()) else {
            return Self::None;
        };
        match value.to_ascii_lowercase().as_str() {
            "none" => Self::None,
            "starttls" => Self::StartTls,
            "implicit" => Self::Implicit,
            _ => Self::Invalid(value.to_string()),
        }
    }

    /// The mode as an operator wrote it, for logs and refusals.
    #[must_use]
    pub fn as_str(&self) -> &str {
        match self {
            Self::None => "none",
            Self::StartTls => "starttls",
            Self::Implicit => "implicit",
            Self::Invalid(value) => value.as_str(),
        }
    }

    /// Whether this mode requires TLS before credentials or mail are sent.
    #[must_use]
    pub fn requires_tls(&self) -> bool {
        matches!(self, Self::StartTls | Self::Implicit)
    }
}

/// The SMTP transport's TLS settings: a mode plus an optional trust-bundle
/// override. `ca_file == None` uses [`DEFAULT_SMTP_TLS_CA`].
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct SmtpTlsConfig {
    pub mode: SmtpTlsMode,
    pub ca_file: Option<String>,
}

impl SmtpTlsConfig {
    /// Resolves the trust-bundle path this config verifies against.
    #[must_use]
    pub fn ca_path(&self) -> &str {
        self.ca_file
            .as_deref()
            .map(str::trim)
            .filter(|path| !path.is_empty())
            .unwrap_or(DEFAULT_SMTP_TLS_CA)
    }
}

#[derive(Debug, Clone)]
pub struct SmtpTransport {
    pub host: String,
    pub port: u16,
    pub username: Option<String>,
    pub password: Option<String>,
    pub tls: SmtpTlsConfig,
}

impl SmtpTransport {
    /// Renders the full RFC 5322 message (headers + dot-stuffed body).
    /// Exposed for tests and so callers can log exactly what was sent.
    pub fn render_message(message: &OutboundEmail) -> String {
        let from = match &message.from_name {
            Some(name) => format!("{name} <{}>", message.from_address),
            None => message.from_address.clone(),
        };
        let mut m = String::new();
        m.push_str(&format!("From: {from}\r\n"));
        m.push_str(&format!("To: {}\r\n", message.to_addresses.join(", ")));
        if let Some(reply_to) = &message.reply_to {
            m.push_str(&format!("Reply-To: {reply_to}\r\n"));
        }
        m.push_str(&format!("Subject: {}\r\n", encode_header(&message.subject)));
        m.push_str(&format!("Date: {}\r\n", rfc2822_now()));
        m.push_str(&format!(
            "Message-ID: <{}>\r\n",
            trim_id(&message.rfc_message_id)
        ));
        if let Some(irt) = &message.in_reply_to {
            m.push_str(&format!("In-Reply-To: <{}>\r\n", trim_id(irt)));
        }
        if !message.references.is_empty() {
            let refs = message
                .references
                .iter()
                .map(|r| format!("<{r}>"))
                .collect::<Vec<_>>()
                .join(" ");
            m.push_str(&format!("References: {refs}\r\n"));
        }
        m.push_str("MIME-Version: 1.0\r\n");
        match &message.body_html {
            None => {
                m.push_str("Content-Type: text/plain; charset=utf-8\r\n");
                m.push_str("Content-Transfer-Encoding: 8bit\r\n\r\n");
                m.push_str(&dot_stuff(&message.body_text));
                m.push_str("\r\n");
            }
            Some(html) => {
                // multipart/alternative: the client picks the richest part
                // it can render, and the text part stays the guaranteed
                // fallback. The boundary constant is fine — email bodies
                // here never contain it, and `dot_stuff` below only adds
                // dots at line starts.
                const BOUNDARY: &str = "=_marula_alt";
                m.push_str(&format!(
                    "Content-Type: multipart/alternative; boundary=\"{BOUNDARY}\"\r\n\r\n"
                ));
                m.push_str(&format!("--{BOUNDARY}\r\n"));
                m.push_str("Content-Type: text/plain; charset=utf-8\r\n");
                m.push_str("Content-Transfer-Encoding: 8bit\r\n\r\n");
                m.push_str(&dot_stuff(&message.body_text));
                m.push_str("\r\n");
                m.push_str(&format!("--{BOUNDARY}\r\n"));
                m.push_str("Content-Type: text/html; charset=utf-8\r\n");
                m.push_str("Content-Transfer-Encoding: 8bit\r\n\r\n");
                m.push_str(&dot_stuff(html));
                m.push_str("\r\n");
                m.push_str(&format!("--{BOUNDARY}--\r\n"));
            }
        }
        m
    }

    fn auth_plain(&self) -> Option<String> {
        let user = self.username.as_deref()?;
        let pass = self.password.as_deref()?;
        let raw = format!("\u{0}{user}\u{0}{pass}");
        Some(base64::engine::general_purpose::STANDARD.encode(raw))
    }

    fn endpoint(&self) -> String {
        format!("{}:{}", self.host, self.port)
    }

    /// Connects the TCP transport, naming the target without credentials.
    async fn connect_tcp(&self) -> Result<TcpStream, TransportError> {
        TcpStream::connect((self.host.as_str(), self.port))
            .await
            .map_err(|e| TransportError::Unavailable(format!("{}: {e}", self.endpoint())))
    }

    /// Builds the rustls client configuration from the process provider and
    /// the configured trust bundle. Verification is never disabled.
    async fn tls_config(&self) -> Result<Arc<ClientConfig>, TransportError> {
        let provider = rustls::crypto::CryptoProvider::get_default()
            .cloned()
            .ok_or_else(|| {
                TransportError::Unavailable(format!(
                    "{}: no process TLS provider is installed; start through a binary that \
                     calls core_tls::install()",
                    self.endpoint()
                ))
            })?;
        let path = self.tls.ca_path().to_string();
        let pem = tokio::fs::read(&path).await.map_err(|e| {
            TransportError::Unavailable(format!(
                "{}: reading SMTP trust bundle {path} ({SMTP_TLS_CA_ENV}): {e}",
                self.endpoint()
            ))
        })?;
        let roots = roots_from_pem(&pem).map_err(|reason| {
            TransportError::Unavailable(format!(
                "{}: SMTP trust bundle {path} ({SMTP_TLS_CA_ENV}) is not usable: {reason}",
                self.endpoint()
            ))
        })?;
        let config = ClientConfig::builder_with_provider(provider)
            .with_safe_default_protocol_versions()
            .map_err(|e| {
                TransportError::Unavailable(format!(
                    "{}: building SMTP TLS configuration: {e}",
                    self.endpoint()
                ))
            })?
            .with_root_certificates(roots)
            .with_no_client_auth();
        Ok(Arc::new(config))
    }

    fn server_name(&self) -> Result<ServerName<'static>, TransportError> {
        ServerName::try_from(self.host.clone()).map_err(|e| {
            TransportError::Unavailable(format!(
                "{}: SMTP host is not a valid TLS server name: {e}",
                self.endpoint()
            ))
        })
    }

    async fn upgrade_tls<S>(
        &self,
        stream: S,
        config: Arc<ClientConfig>,
        server_name: ServerName<'static>,
    ) -> Result<tokio_rustls::client::TlsStream<S>, TransportError>
    where
        S: AsyncRead + AsyncWrite + Unpin + Send,
    {
        match tokio::time::timeout(
            TLS_HANDSHAKE_TIMEOUT,
            TlsConnector::from(config).connect(server_name, stream),
        )
        .await
        {
            Ok(Ok(stream)) => Ok(stream),
            Ok(Err(e)) => Err(TransportError::Unavailable(format!(
                "{}: SMTP TLS handshake failed: {e}",
                self.endpoint()
            ))),
            Err(_) => Err(TransportError::Unavailable(format!(
                "{}: SMTP TLS handshake timed out after {}s",
                self.endpoint(),
                TLS_HANDSHAKE_TIMEOUT.as_secs()
            ))),
        }
    }

    async fn ehlo<S>(&self, conn: &mut SmtpConn<S>) -> Result<(), TransportError>
    where
        S: AsyncRead + AsyncWrite + Unpin + Send,
    {
        conn.cmd("EHLO marula.local").await?;
        conn.expect_code(250, "EHLO").await
    }

    /// Sends the envelope and DATA payload once the connection is in its
    /// required security state (plaintext only in `none` mode).
    async fn deliver<S>(
        &self,
        conn: &mut SmtpConn<S>,
        message: &OutboundEmail,
    ) -> Result<SendReceipt, TransportError>
    where
        S: AsyncRead + AsyncWrite + Unpin + Send,
    {
        if let Some(token) = self.auth_plain() {
            conn.cmd(&format!("AUTH PLAIN {token}")).await?;
            conn.expect_code(235, "AUTH").await?;
        }
        conn.cmd(&format!("MAIL FROM:<{}>", message.from_address))
            .await?;
        conn.expect_code(250, "MAIL FROM").await?;
        for rcpt in &message.to_addresses {
            conn.cmd(&format!("RCPT TO:<{rcpt}>")).await?;
            conn.expect_code(250, "RCPT TO").await?;
        }
        conn.cmd("DATA").await?;
        conn.expect_code(354, "DATA").await?;
        conn.raw(Self::render_message(message)).await?;
        conn.cmd(".").await?;
        conn.expect_code(250, "end of DATA").await?;
        let _ = conn.cmd("QUIT").await;
        Ok(SendReceipt {
            provider_message_id: None,
        })
    }
}

#[async_trait]
impl MailTransport for SmtpTransport {
    fn name(&self) -> &'static str {
        "smtp"
    }

    async fn send(&self, message: &OutboundEmail) -> Result<SendReceipt, TransportError> {
        let mode = match &self.tls.mode {
            SmtpTlsMode::Invalid(value) => {
                return Err(TransportError::Unavailable(format!(
                    "{}: {SMTP_TLS_MODE_ENV}={value:?} is not recognised (use none, starttls or \
                     implicit)",
                    self.endpoint()
                )));
            }
            valid => valid.clone(),
        };
        if !mode.requires_tls() && transport_tls_required() {
            return Err(TransportError::Unavailable(format!(
                "{}: {REQUIRE_TRANSPORT_TLS_ENV} is set, but {SMTP_TLS_MODE_ENV} is none; \
                 plaintext SMTP is refused",
                self.endpoint()
            )));
        }

        match mode {
            SmtpTlsMode::None => {
                let stream = self.connect_tcp().await?;
                let mut conn = SmtpConn::new(stream);
                conn.expect_code(220, "greeting").await?;
                self.ehlo(&mut conn).await?;
                self.deliver(&mut conn, message).await
            }
            SmtpTlsMode::StartTls => {
                let config = self.tls_config().await?;
                let server_name = self.server_name()?;
                let stream = self.connect_tcp().await?;
                let mut conn = SmtpConn::new(stream);
                conn.expect_code(220, "greeting").await?;
                conn.cmd("EHLO marula.local").await?;
                let capabilities = conn.expect_code_text(250, "EHLO").await?;
                if !advertises_starttls(&capabilities) {
                    return Err(TransportError::Unavailable(format!(
                        "{}: server does not advertise STARTTLS, and {SMTP_TLS_MODE_ENV}=starttls \
                         requires encryption; refusing to continue in plaintext",
                        self.endpoint()
                    )));
                }
                conn.cmd("STARTTLS").await?;
                conn.expect_code(220, "STARTTLS").await?;
                let stream = conn.into_stream();
                let tls = self.upgrade_tls(stream, config, server_name).await?;
                let mut conn = SmtpConn::new(tls);
                // RFC 3207 §4.2: the server discards prior EHLO state, so the
                // client must issue EHLO again before AUTH and MAIL.
                conn.cmd("EHLO marula.local").await?;
                conn.expect_code(250, "EHLO after STARTTLS").await?;
                self.deliver(&mut conn, message).await
            }
            SmtpTlsMode::Implicit => {
                let config = self.tls_config().await?;
                let server_name = self.server_name()?;
                let stream = self.connect_tcp().await?;
                let tls = self.upgrade_tls(stream, config, server_name).await?;
                let mut conn = SmtpConn::new(tls);
                conn.expect_code(220, "greeting").await?;
                self.ehlo(&mut conn).await?;
                self.deliver(&mut conn, message).await
            }
            SmtpTlsMode::Invalid(_) => {
                return Err(TransportError::Unavailable(format!(
                    "{}: {SMTP_TLS_MODE_ENV} is not recognised (use none, starttls or implicit)",
                    self.endpoint()
                )));
            }
        }
    }
}

/// Whether the process-wide transport TLS posture requires SMTP encryption.
fn transport_tls_required() -> bool {
    std::env::var(REQUIRE_TRANSPORT_TLS_ENV)
        .ok()
        .is_some_and(|value| {
            matches!(
                value.trim().to_ascii_lowercase().as_str(),
                "1" | "true" | "yes" | "on"
            )
        })
}

/// Parses a PEM trust bundle into rustls roots. An empty or malformed bundle
/// is an error; it is never treated as "trust everything".
fn roots_from_pem(pem: &[u8]) -> Result<RootCertStore, String> {
    use rustls::pki_types::pem::PemObject as _;
    let certificates: Vec<rustls::pki_types::CertificateDer<'static>> =
        rustls::pki_types::CertificateDer::pem_slice_iter(pem)
            .collect::<Result<_, _>>()
            .map_err(|error| format!("invalid PEM: {error}"))?;
    if certificates.is_empty() {
        return Err("no CERTIFICATE block".to_string());
    }
    let mut roots = RootCertStore::empty();
    for certificate in certificates {
        roots
            .add(certificate)
            .map_err(|error| format!("rejected a trust anchor: {error}"))?;
    }
    Ok(roots)
}

/// Whether an EHLO capability list advertises `STARTTLS` as a capability
/// token (never as a substring of some other token).
fn advertises_starttls(capabilities: &str) -> bool {
    capabilities.lines().any(|line| {
        line.split_whitespace()
            .next()
            .is_some_and(|token| token.eq_ignore_ascii_case("STARTTLS"))
    })
}

/// One SMTP conversation over a single connection.
struct SmtpConn<S> {
    reader: BufReader<ReadHalf<S>>,
    writer: WriteHalf<S>,
}

impl<S: AsyncRead + AsyncWrite + Unpin + Send> SmtpConn<S> {
    fn new(stream: S) -> Self {
        let (r, w) = tokio::io::split(stream);
        Self {
            reader: BufReader::new(r),
            writer: w,
        }
    }

    /// Reunites the read and write halves before a STARTTLS upgrade. Any
    /// plaintext the reader buffered past the `220` reply is deliberately
    /// dropped: it must not be carried into the TLS session.
    fn into_stream(self) -> S {
        self.reader.into_inner().unsplit(self.writer)
    }

    /// Sends one command line (CRLF-terminated).
    async fn cmd(&mut self, line: &str) -> Result<(), TransportError> {
        self.writer
            .write_all(format!("{line}\r\n").as_bytes())
            .await
            .map_err(|e| TransportError::Unavailable(format!("write: {e}")))?;
        self.writer
            .flush()
            .await
            .map_err(|e| TransportError::Unavailable(format!("flush: {e}")))
    }

    /// Writes pre-rendered bytes verbatim (the DATA payload).
    async fn raw(&mut self, bytes: String) -> Result<(), TransportError> {
        self.writer
            .write_all(bytes.as_bytes())
            .await
            .map_err(|e| TransportError::Unavailable(format!("write: {e}")))?;
        self.writer
            .flush()
            .await
            .map_err(|e| TransportError::Unavailable(format!("flush: {e}")))
    }

    /// Reads one CRLF- or LF-terminated reply line without growing past
    /// `limit` bytes. Returns an empty string when the peer closed before any
    /// byte of the line.
    async fn read_reply_line(
        &mut self,
        step: &str,
        limit: usize,
    ) -> Result<String, TransportError> {
        let mut line = Vec::new();
        loop {
            let (take, done) = {
                let available = self
                    .reader
                    .fill_buf()
                    .await
                    .map_err(|e| TransportError::Unavailable(format!("read {step}: {e}")))?;
                if available.is_empty() {
                    if line.is_empty() {
                        return Ok(String::new());
                    }
                    break;
                }
                let newline = available.iter().position(|&byte| byte == b'\n');
                let take = newline.map_or(available.len(), |index| index + 1);
                if line.len() + take > limit {
                    return Err(TransportError::Unavailable(format!(
                        "{step}: reply line exceeds {limit} bytes"
                    )));
                }
                line.extend_from_slice(&available[..take]);
                (take, newline.is_some())
            };
            self.reader.consume(take);
            if done {
                break;
            }
        }
        String::from_utf8(line)
            .map_err(|_| TransportError::Unavailable(format!("{step}: reply line is not UTF-8")))
    }

    /// Reads a (possibly multiline) reply, returning its code and optionally
    /// the collected text lines (EHLO capabilities). A malformed or oversized
    /// reply is the server misbehaving, not the message being refused, so it
    /// takes the unavailable path and retries.
    async fn read_reply(
        &mut self,
        step: &str,
        collect_text: bool,
    ) -> Result<(u16, String), TransportError> {
        let mut text = String::new();
        let mut lines = 0usize;
        loop {
            lines += 1;
            if lines > MAX_SMTP_REPLY_LINES {
                return Err(TransportError::Unavailable(format!(
                    "{step}: reply has more than {MAX_SMTP_REPLY_LINES} lines"
                )));
            }
            let line = self.read_reply_line(step, MAX_SMTP_LINE_BYTES).await?;
            if line.is_empty() {
                return Err(TransportError::Unavailable(format!(
                    "{step}: connection closed before a reply"
                )));
            }
            let line = line.trim_end();
            if line.len() < 3 {
                return Err(TransportError::Unavailable(format!(
                    "{step}: malformed reply {line:?}"
                )));
            }
            let code: u16 = line
                .get(..3)
                .and_then(|c| c.parse().ok())
                .ok_or_else(|| TransportError::Unavailable(format!("{step}: bad code {line:?}")))?;
            // Fourth char '-' means continuation lines follow.
            let continues = line.as_bytes().get(3) == Some(&b'-');
            let body_start = if continues || line.as_bytes().get(3) == Some(&b' ') {
                4
            } else {
                3
            };
            if collect_text {
                if let Some(body) = line.get(body_start..) {
                    if !body.is_empty() {
                        if text.len() + body.len() + 1 > MAX_SMTP_REPLY_TEXT_BYTES {
                            return Err(TransportError::Unavailable(format!(
                                "{step}: reply text exceeds {MAX_SMTP_REPLY_TEXT_BYTES} bytes"
                            )));
                        }
                        text.push_str(body);
                        text.push('\n');
                    }
                }
            }
            if !continues {
                return Ok((code, text));
            }
        }
    }

    /// Reads a (possibly multiline) reply and asserts its final code.
    ///
    /// A well-formed refusal is classified by the reply code: RFC 5321
    /// §4.2.1 makes `4yz` a transient negative completion ("try again
    /// later") and `5yz` a permanent one. That is a different alphabet from
    /// HTTP's 4xx/5xx split — a 421 here means "come back", not "bad
    /// request" — so the classification is written here, beside the protocol
    /// that defines it, rather than borrowed from the HTTP helper.
    async fn expect_code(&mut self, want: u16, step: &str) -> Result<(), TransportError> {
        let (code, _) = self.read_reply(step, false).await?;
        if code == want {
            return Ok(());
        }
        Err(smtp_reply_error(step, want, code))
    }

    /// Like [`Self::expect_code`], returning the reply text (the EHLO
    /// capability lines).
    async fn expect_code_text(&mut self, want: u16, step: &str) -> Result<String, TransportError> {
        let (code, text) = self.read_reply(step, true).await?;
        if code == want {
            return Ok(text);
        }
        Err(smtp_reply_error(step, want, code))
    }
}

/// Classifies a well-formed SMTP negative reply.
fn smtp_reply_error(step: &str, want: u16, code: u16) -> TransportError {
    let detail = format!("{step}: expected {want}, got {code}");
    match code {
        // 4yz: transient negative completion — the server is asking us to come
        // back later (greylisting, a full queue, a closing connection).
        400..=499 => TransportError::Throttled(detail),
        // 5yz: permanent negative completion — the server will not accept this
        // message from this sender to this recipient, however often we ask.
        500..=599 => TransportError::Rejected(detail),
        // Anything else is a protocol surprise: retry rather than declare a
        // permanent verdict on the strength of a code we do not understand.
        _ => TransportError::Unavailable(detail),
    }
}

/// RFC 5322 date (UTC, +0000).
fn rfc2822_now() -> String {
    chrono::Utc::now()
        .format("%a, %d %b %Y %H:%M:%S %z")
        .to_string()
}

/// Doubles leading dots per DATA framing rules.
fn dot_stuff(body: &str) -> String {
    body.split('\n')
        .map(|line| {
            if line.starts_with('.') {
                format!(".{line}")
            } else {
                line.to_string()
            }
        })
        .collect::<Vec<_>>()
        .join("\n")
}

/// Encodes a header value as `=?UTF-8?B?…?=` when it contains non-ASCII,
/// passing pure-ASCII through untouched. CRLF injection is neutralized by
/// folding newlines into spaces.
fn encode_header(value: &str) -> String {
    // Neutralize header injection: every CR/LF becomes a space.
    let folded: String = value
        .chars()
        .map(|c| if c == '\r' || c == '\n' { ' ' } else { c })
        .collect();
    if folded.is_ascii() {
        return folded;
    }
    let b64 = base64::engine::general_purpose::STANDARD.encode(folded);
    format!("=?UTF-8?B?{b64}?=")
}

/// Stored ids are bare; the wire form wants angle brackets exactly once.
fn trim_id(raw: &str) -> &str {
    raw.trim().trim_start_matches('<').trim_end_matches('>')
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tls_mode_parses_the_closed_vocabulary_and_keeps_typos_invalid() {
        assert_eq!(SmtpTlsMode::parse(None), SmtpTlsMode::None);
        assert_eq!(SmtpTlsMode::parse(Some("  ")), SmtpTlsMode::None);
        assert_eq!(SmtpTlsMode::parse(Some("NONE")), SmtpTlsMode::None);
        assert_eq!(
            SmtpTlsMode::parse(Some(" STARTTLS ")),
            SmtpTlsMode::StartTls
        );
        assert_eq!(SmtpTlsMode::parse(Some("implicit")), SmtpTlsMode::Implicit);
        assert_eq!(
            SmtpTlsMode::parse(Some("startls")),
            SmtpTlsMode::Invalid("startls".into())
        );
        assert_eq!(SmtpTlsMode::parse(Some("startls")).as_str(), "startls");
        assert!(!SmtpTlsMode::parse(Some("startls")).requires_tls());
    }

    #[test]
    fn starttls_must_be_a_capability_token_not_a_substring() {
        assert!(advertises_starttls("mailpit ESMTP\nSTARTTLS\nSIZE 1024\n"));
        assert!(advertises_starttls("test\nstarttls\n"));
        assert!(!advertises_starttls("mailpit ESMTP\nXSTARTTLS\n"));
        assert!(!advertises_starttls("mailpit ESMTP\nSIZE 1024\n"));
    }

    #[test]
    fn the_internal_bundle_loads_as_a_rustls_trust_store() {
        let dir = tempfile::tempdir().expect("tempdir");
        core_tls::cert::init(dir.path(), false).expect("certificate init");
        let bundle = std::fs::read(core_tls::cert::bundle_path(dir.path())).expect("bundle");
        let roots = roots_from_pem(&bundle).expect("the internal bundle is usable");
        assert!(
            roots.len() > 1,
            "bundle holds public roots plus internal CA"
        );
    }

    #[test]
    fn dot_stuffing_only_touches_leading_dots() {
        assert_eq!(
            dot_stuff(".hidden\n..two\nplain"),
            "..hidden\n...two\nplain"
        );
    }

    #[test]
    fn ascii_headers_pass_through_and_strip_crlf_injection() {
        assert_eq!(encode_header("Hello"), "Hello");
        let folded = encode_header("bad\r\nBCC: x");
        assert!(folded.starts_with("bad"));
        assert!(folded.contains("BCC: x"));
        assert!(!folded.contains('\r'));
        assert!(!folded.contains('\n'));
    }

    #[test]
    fn utf8_subject_uses_b_encoding() {
        let enc = encode_header("Grüße");
        assert!(enc.starts_with("=?UTF-8?B?"), "{enc}");
        let decoded = base64::engine::general_purpose::STANDARD
            .decode(enc.trim_start_matches("=?UTF-8?B?").trim_end_matches("?="))
            .expect("valid b64");
        assert_eq!(String::from_utf8(decoded).expect("utf8"), "Grüße");
    }

    #[test]
    fn rendered_message_carries_threading_headers_and_from_line() {
        let m = OutboundEmail {
            from_address: "support@acme.test".into(),
            from_name: Some("Acme Support".into()),
            reply_to: Some("projects@acme.test".into()),
            to_addresses: vec!["client@example.test".into()],
            subject: "Re: Printer".into(),
            body_text: "line\n.dot".into(),
            body_html: None,
            rfc_message_id: "m1@acme.test".into(),
            in_reply_to: Some("orig@example.test".into()),
            references: vec!["orig@example.test".to_string()],
        };
        let rendered = SmtpTransport::render_message(&m);
        assert!(rendered.contains("From: Acme Support <support@acme.test>\r\n"));
        assert!(rendered.contains("Reply-To: projects@acme.test\r\n"));
        assert!(rendered.contains("In-Reply-To: <orig@example.test>\r\n"));
        assert!(rendered.contains("References: <orig@example.test>\r\n"));
        assert!(rendered.contains("\r\n..dot\r\n") || rendered.ends_with("..dot\r\n"));
    }

    /// An HTML part turns the render into multipart/alternative with the
    /// text part first: the guaranteed fallback, then the styled twin.
    #[test]
    fn html_body_renders_multipart_alternative() {
        let m = OutboundEmail {
            from_address: "support@acme.test".into(),
            from_name: None,
            reply_to: None,
            to_addresses: vec!["client@example.test".into()],
            subject: "You've been invited".into(),
            body_text: "Accept: http://x/accept".into(),
            body_html: Some("<html>Accept your invitation</html>".into()),
            rfc_message_id: "m1@acme.test".into(),
            in_reply_to: None,
            references: vec![],
        };
        let rendered = SmtpTransport::render_message(&m);
        assert!(rendered.contains("MIME-Version: 1.0\r\n"));
        assert!(rendered.contains("multipart/alternative"));
        let text_pos = rendered.find("text/plain").expect("text part");
        let html_pos = rendered.find("text/html").expect("html part");
        assert!(text_pos < html_pos, "text part must come first");
        assert!(rendered.contains("Accept: http://x/accept"));
        assert!(rendered.contains("<html>Accept your invitation</html>"));
        assert!(rendered.contains("\r\n--=_marula_alt--\r\n"));
    }

    /// Without an HTML part the render stays the pre-existing single-part
    /// text/plain message.
    #[test]
    fn text_only_render_is_unchanged() {
        let m = OutboundEmail {
            from_address: "support@acme.test".into(),
            from_name: None,
            reply_to: None,
            to_addresses: vec!["client@example.test".into()],
            subject: "s".into(),
            body_text: "b".into(),
            body_html: None,
            rfc_message_id: "m1@acme.test".into(),
            in_reply_to: None,
            references: vec![],
        };
        let rendered = SmtpTransport::render_message(&m);
        assert!(rendered.contains("Content-Type: text/plain; charset=utf-8\r\n"));
        assert!(!rendered.contains("multipart"));
    }

    #[test]
    fn no_reply_to_header_when_unset() {
        let m = OutboundEmail {
            from_address: "f@a.test".into(),
            from_name: None,
            reply_to: None,
            to_addresses: vec!["t@a.test".into()],
            subject: "s".into(),
            body_text: "b".into(),
            body_html: None,
            rfc_message_id: "m@a.test".into(),
            in_reply_to: None,
            references: vec![],
        };
        assert!(!SmtpTransport::render_message(&m).contains("Reply-To:"));
    }

    /// Scripted in-process SMTP server asserting the exact conversation.
    #[tokio::test]
    async fn smtp_conversation_happy_path() {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let server = tokio::spawn(async move {
            use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};
            let (sock, _) = listener.accept().await.unwrap();
            let (r, mut w) = tokio::io::split(sock);
            let mut r = BufReader::new(r);
            w.write_all(b"220 mailpit ready\r\n").await.unwrap();
            let mut seen = Vec::new();
            loop {
                let mut line = String::new();
                if r.read_line(&mut line).await.unwrap_or(0) == 0 {
                    break;
                }
                let l = line.trim_end().to_string();
                if l == "DATA" {
                    w.write_all(b"354 go\r\n").await.unwrap();
                    let mut body = Vec::new();
                    loop {
                        let mut buf = [0u8; 1];
                        r.read_exact(&mut buf).await.unwrap();
                        body.push(buf[0]);
                        if body.ends_with(b"\r\n.\r\n") {
                            break;
                        }
                    }
                    seen.push(String::from_utf8_lossy(&body).to_string());
                    w.write_all(b"250 queued\r\n").await.unwrap();
                } else if l.starts_with("AUTH PLAIN ") {
                    seen.push(l);
                    w.write_all(b"235 ok\r\n").await.unwrap();
                } else {
                    seen.push(l.clone());
                    match l.as_str() {
                        "QUIT" => {
                            w.write_all(b"221 bye\r\n").await.unwrap();
                            break;
                        }
                        _ => w.write_all(b"250 ok\r\n").await.unwrap(),
                    }
                }
            }
            seen
        });

        let t = SmtpTransport {
            host: addr.ip().to_string(),
            port: addr.port(),
            username: Some("u".into()),
            password: Some("p".into()),
            tls: SmtpTlsConfig::default(),
        };
        let receipt = t
            .send(&OutboundEmail {
                from_address: "support@acme.test".into(),
                from_name: None,
                reply_to: None,
                to_addresses: vec!["a@x.test".into(), "b@x.test".into()],
                subject: "Hi".into(),
                body_text: "body text".into(),
                body_html: None,
                rfc_message_id: "id1@acme.test".into(),
                in_reply_to: None,
                references: vec![],
            })
            .await
            .expect("send succeeds");

        assert_eq!(receipt.provider_message_id, None);
        let seen = server.await.unwrap();
        assert!(seen.iter().any(|l| l.starts_with("AUTH PLAIN ")));
        assert!(seen.iter().any(|l| l == "MAIL FROM:<support@acme.test>"));
        assert!(seen.iter().any(|l| l == "RCPT TO:<a@x.test>"));
        assert!(seen.iter().any(|l| l == "RCPT TO:<b@x.test>"));
        let data = seen
            .iter()
            .find(|l| l.contains("Message-ID: <id1@acme.test>"))
            .expect("DATA payload captured");
        assert!(data.contains("body text"));
        assert!(data.ends_with("\r\n.\r\n"));
    }

    #[tokio::test]
    async fn connection_refused_maps_to_unavailable() {
        // Port 1 on localhost: nothing listens; must classify as retryable.
        let t = SmtpTransport {
            host: "127.0.0.1".into(),
            port: 1,
            username: None,
            password: None,
            tls: SmtpTlsConfig::default(),
        };
        let err = t
            .send(&OutboundEmail {
                from_address: "f@a".into(),
                from_name: None,
                reply_to: None,
                to_addresses: vec!["t@a".into()],
                subject: "s".into(),
                body_text: "b".into(),
                body_html: None,
                rfc_message_id: "<m@a>".into(),
                in_reply_to: None,
                references: vec![],
            })
            .await;
        assert!(matches!(err, Err(TransportError::Unavailable(_))));
    }
}
