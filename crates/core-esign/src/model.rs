//! The e-signature request model: statuses, recipients and pure validation.
//!
//! All length limits are counted in Unicode scalar values (characters) so the
//! web, API and database agree on names with emoji or accented letters. The
//! snapshot byte cap matches the plugin ABI's slot cap.

use uuid::Uuid;

use crate::error::ValidationError;

/// Most recipients one request may carry (signers + copy recipients).
pub const MAX_RECIPIENTS: usize = 10;
/// Subject line limit, in characters.
pub const MAX_SUBJECT_CHARS: usize = 200;
/// Message body limit, in characters.
pub const MAX_MESSAGE_CHARS: usize = 2000;
/// Recipient display-name limit, in characters.
pub const MAX_RECIPIENT_NAME_CHARS: usize = 200;
/// RFC 5321 path length ceiling.
pub const MAX_EMAIL_CHARS: usize = 254;
/// Snapshot filename limit, in characters.
pub const MAX_FILENAME_CHARS: usize = 255;
/// Snapshot byte cap. Matches `plugin_host::abi::SLOT_MAX_BYTES` (16 MiB) so a
/// document that can be snapshotted always fits the upload slot.
pub const MAX_SNAPSHOT_BYTES: usize = 16 * 1024 * 1024;
/// Only PDFs are sent for signature in v1.
pub const SNAPSHOT_CONTENT_TYPE: &str = "application/pdf";

/// The request lifecycle. Serialized as snake_case.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum EsignRequestStatus {
    /// Row created with an immutable snapshot; not yet handed to the provider.
    Created,
    /// Create/send reached the provider and it accepted the envelope.
    Sent,
    /// At least one signer viewed the envelope.
    Viewed,
    /// Every signer completed; terminal.
    Signed,
    /// A signer declined; terminal.
    Declined,
    /// Staff or the provider voided the envelope; terminal.
    Voided,
    /// The provider expired the envelope; terminal.
    Expired,
    /// A confirmed provider/configuration failure; terminal until a new request.
    Error,
    /// A create/send attempt timed out or failed ambiguously: the provider may
    /// have accepted the envelope. Never automatically retried; reconciled by
    /// webhook or explicit staff resync.
    SubmissionUncertain,
}

impl EsignRequestStatus {
    pub const ALL: [EsignRequestStatus; 9] = [
        EsignRequestStatus::Created,
        EsignRequestStatus::Sent,
        EsignRequestStatus::Viewed,
        EsignRequestStatus::Signed,
        EsignRequestStatus::Declined,
        EsignRequestStatus::Voided,
        EsignRequestStatus::Expired,
        EsignRequestStatus::Error,
        EsignRequestStatus::SubmissionUncertain,
    ];

    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Created => "created",
            Self::Sent => "sent",
            Self::Viewed => "viewed",
            Self::Signed => "signed",
            Self::Declined => "declined",
            Self::Voided => "voided",
            Self::Expired => "expired",
            Self::Error => "error",
            Self::SubmissionUncertain => "submission_uncertain",
        }
    }

    pub fn parse(value: &str) -> Option<Self> {
        Self::ALL.iter().copied().find(|s| s.as_str() == value)
    }

    /// Terminal states never leave by a callback; a conflicting terminal is
    /// recorded for reconciliation instead of overwriting history.
    pub const fn is_terminal(self) -> bool {
        matches!(
            self,
            Self::Signed | Self::Declined | Self::Voided | Self::Expired | Self::Error
        )
    }

    /// Progress rank for the monotonic envelope states (`created` < `sent` <
    /// `viewed`). Terminal states and `submission_uncertain` are handled
    /// explicitly in [`crate::state::apply_status`].
    pub const fn progress_rank(self) -> u8 {
        match self {
            Self::Created => 0,
            Self::Sent => 1,
            Self::Viewed => 2,
            Self::Signed => 3,
            Self::Declined | Self::Voided | Self::Expired | Self::Error => 4,
            Self::SubmissionUncertain => 0,
        }
    }
}

/// A recipient's role on the envelope.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RecipientRole {
    Signer,
    Cc,
}

impl RecipientRole {
    pub const ALL: [RecipientRole; 2] = [RecipientRole::Signer, RecipientRole::Cc];

    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Signer => "signer",
            Self::Cc => "cc",
        }
    }

    pub fn parse(value: &str) -> Option<Self> {
        Self::ALL.iter().copied().find(|r| r.as_str() == value)
    }
}

/// A recipient's progress. Monotonic: pending < sent < viewed < signed;
/// declined is terminal for that recipient.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RecipientStatus {
    Pending,
    Sent,
    Viewed,
    Signed,
    Declined,
}

impl RecipientStatus {
    pub const ALL: [RecipientStatus; 5] = [
        RecipientStatus::Pending,
        RecipientStatus::Sent,
        RecipientStatus::Viewed,
        RecipientStatus::Signed,
        RecipientStatus::Declined,
    ];

    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Pending => "pending",
            Self::Sent => "sent",
            Self::Viewed => "viewed",
            Self::Signed => "signed",
            Self::Declined => "declined",
        }
    }

    pub fn parse(value: &str) -> Option<Self> {
        Self::ALL.iter().copied().find(|s| s.as_str() == value)
    }

    pub const fn rank(self) -> u8 {
        match self {
            Self::Pending => 0,
            Self::Sent => 1,
            Self::Viewed => 2,
            Self::Signed => 3,
            Self::Declined => 3,
        }
    }

    pub const fn is_terminal(self) -> bool {
        matches!(self, Self::Signed | Self::Declined)
    }
}

/// One recipient supplied at send time.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct RecipientInput {
    pub name: String,
    pub email: String,
    pub role: RecipientRole,
    /// 1-based signing order. Copy recipients may use 0 (not ordered).
    pub routing_order: i32,
}

/// One recipient status update from a provider event or status fetch.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct RecipientUpdate {
    /// Normalized lowercase email.
    pub email: String,
    pub status: RecipientStatus,
}

/// Trims and lowercases an email address for comparison and storage.
pub fn normalize_email(email: &str) -> String {
    email.trim().to_ascii_lowercase()
}

fn validate_email(email: &str) -> Result<(), ValidationError> {
    if email.is_empty() || email.chars().count() > MAX_EMAIL_CHARS {
        return Err(ValidationError(format!(
            "recipient email must be 1..={MAX_EMAIL_CHARS} characters"
        )));
    }
    if email.chars().any(|c| c.is_control() || c.is_whitespace()) {
        return Err(ValidationError(
            "recipient email must not contain whitespace or control characters".into(),
        ));
    }
    let mut parts = email.split('@');
    let (Some(local), Some(domain), None) = (parts.next(), parts.next(), parts.next()) else {
        return Err(ValidationError(
            "recipient email must contain exactly one @".into(),
        ));
    };
    let local_ok = !local.is_empty()
        && local.len() <= 64
        && !local.starts_with('.')
        && !local.ends_with('.')
        && !local.contains("..")
        && local.chars().all(|c| {
            c.is_ascii_alphanumeric()
                || matches!(
                    c,
                    '!' | '#'
                        | '$'
                        | '%'
                        | '&'
                        | '\''
                        | '*'
                        | '+'
                        | '-'
                        | '/'
                        | '='
                        | '?'
                        | '^'
                        | '_'
                        | '`'
                        | '{'
                        | '|'
                        | '}'
                        | '~'
                        | '.'
                )
        });
    let domain_ok = !domain.is_empty()
        && domain.len() <= 255
        && domain.contains('.')
        && domain.split('.').all(|label| {
            let bytes = label.as_bytes();
            !bytes.is_empty()
                && bytes.len() <= 63
                && bytes.first().is_some_and(u8::is_ascii_alphanumeric)
                && bytes.last().is_some_and(u8::is_ascii_alphanumeric)
                && bytes
                    .iter()
                    .all(|b| b.is_ascii_alphanumeric() || *b == b'-')
        });
    if !local_ok || !domain_ok {
        return Err(ValidationError(format!(
            "recipient email {email:?} is not a valid address"
        )));
    }
    Ok(())
}

/// Validates the recipient list: 1..=10 recipients, valid names and emails,
/// unique emails, at least one signer, and signers ordered 1..=n.
pub fn validate_recipients(recipients: &[RecipientInput]) -> Result<(), ValidationError> {
    if recipients.is_empty() {
        return Err(ValidationError("at least one recipient is required".into()));
    }
    if recipients.len() > MAX_RECIPIENTS {
        return Err(ValidationError(format!(
            "a signature request may carry at most {MAX_RECIPIENTS} recipients"
        )));
    }
    let mut seen = std::collections::BTreeSet::new();
    let mut signer_orders = Vec::new();
    for recipient in recipients {
        let name = recipient.name.trim();
        if name.is_empty() || name.chars().count() > MAX_RECIPIENT_NAME_CHARS {
            return Err(ValidationError(format!(
                "recipient name must be 1..={MAX_RECIPIENT_NAME_CHARS} characters"
            )));
        }
        if name.chars().any(char::is_control) {
            return Err(ValidationError(
                "recipient name must not contain control characters".into(),
            ));
        }
        validate_email(recipient.email.trim())?;
        let normalized = normalize_email(&recipient.email);
        if !seen.insert(normalized) {
            return Err(ValidationError(format!(
                "recipient email {:?} is listed twice",
                recipient.email.trim()
            )));
        }
        match recipient.role {
            RecipientRole::Signer => {
                if recipient.routing_order <= 0 {
                    return Err(ValidationError(
                        "signer routing_order must be a positive 1-based order".into(),
                    ));
                }
                signer_orders.push(recipient.routing_order);
            }
            RecipientRole::Cc => {
                if recipient.routing_order < 0 {
                    return Err(ValidationError(
                        "cc routing_order must be 0 or positive".into(),
                    ));
                }
            }
        }
    }
    if signer_orders.is_empty() {
        return Err(ValidationError(
            "at least one signer recipient is required".into(),
        ));
    }
    signer_orders.sort_unstable();
    let expected: Vec<i32> = (1..=signer_orders.len() as i32).collect();
    if signer_orders != expected {
        return Err(ValidationError(
            "signer routing_order values must run 1..=n with no gaps or duplicates".into(),
        ));
    }
    Ok(())
}

/// Subject: 1..=200 characters, no control characters.
pub fn validate_subject(subject: &str) -> Result<(), ValidationError> {
    let trimmed = subject.trim();
    if trimmed.is_empty() || trimmed.chars().count() > MAX_SUBJECT_CHARS {
        return Err(ValidationError(format!(
            "subject must be 1..={MAX_SUBJECT_CHARS} characters"
        )));
    }
    if trimmed.chars().any(char::is_control) {
        return Err(ValidationError(
            "subject must not contain control characters".into(),
        ));
    }
    Ok(())
}

/// Message: 0..=2000 characters. Line breaks are allowed; other control
/// characters are refused.
pub fn validate_message(message: &str) -> Result<(), ValidationError> {
    if message.chars().count() > MAX_MESSAGE_CHARS {
        return Err(ValidationError(format!(
            "message must be at most {MAX_MESSAGE_CHARS} characters"
        )));
    }
    if message
        .chars()
        .any(|c| c.is_control() && c != '\n' && c != '\r' && c != '\t')
    {
        return Err(ValidationError(
            "message must not contain control characters".into(),
        ));
    }
    Ok(())
}

/// Snapshot filename: 1..=255 characters, no path separators or control
/// characters, and a `.pdf` suffix.
pub fn validate_snapshot_filename(filename: &str) -> Result<(), ValidationError> {
    let trimmed = filename.trim();
    if trimmed.is_empty() || trimmed.chars().count() > MAX_FILENAME_CHARS {
        return Err(ValidationError(format!(
            "snapshot filename must be 1..={MAX_FILENAME_CHARS} characters"
        )));
    }
    if trimmed.chars().any(char::is_control)
        || trimmed.contains('/')
        || trimmed.contains('\\')
        || trimmed == "."
        || trimmed == ".."
    {
        return Err(ValidationError(
            "snapshot filename must not contain path separators or control characters".into(),
        ));
    }
    if !trimmed.to_ascii_lowercase().ends_with(".pdf") {
        return Err(ValidationError(
            "only PDF documents can be sent for signature".into(),
        ));
    }
    Ok(())
}

/// The snapshot must be a PDF content type.
pub fn validate_snapshot_content_type(content_type: &str) -> Result<(), ValidationError> {
    if content_type
        .trim()
        .eq_ignore_ascii_case(SNAPSHOT_CONTENT_TYPE)
    {
        Ok(())
    } else {
        Err(ValidationError(format!(
            "snapshot content type must be {SNAPSHOT_CONTENT_TYPE}"
        )))
    }
}

/// Bytes: non-empty, at most [`MAX_SNAPSHOT_BYTES`], starting with the `%PDF-`
/// magic. The scan gate runs separately before admission.
pub fn validate_snapshot_bytes(bytes: &[u8]) -> Result<(), ValidationError> {
    if bytes.is_empty() {
        return Err(ValidationError("snapshot bytes are empty".into()));
    }
    if bytes.len() > MAX_SNAPSHOT_BYTES {
        return Err(ValidationError(format!(
            "snapshot exceeds the {MAX_SNAPSHOT_BYTES} byte limit"
        )));
    }
    if !bytes.starts_with(b"%PDF-") {
        return Err(ValidationError(
            "snapshot is not a PDF (missing %PDF- header)".into(),
        ));
    }
    Ok(())
}

/// Stable idempotency key for one signature request's create/send call. One
/// request creates at most one provider envelope; a retry reuses this key.
pub fn idempotency_key(request_id: Uuid) -> String {
    format!("esign-request-{request_id}")
}

#[cfg(test)]
mod tests {
    use super::*;

    fn recipient(name: &str, email: &str, role: RecipientRole, order: i32) -> RecipientInput {
        RecipientInput {
            name: name.into(),
            email: email.into(),
            role,
            routing_order: order,
        }
    }

    #[test]
    fn status_strings_round_trip() {
        for status in EsignRequestStatus::ALL {
            assert_eq!(EsignRequestStatus::parse(status.as_str()), Some(status));
        }
        assert_eq!(EsignRequestStatus::parse("pending"), None);
        for status in RecipientStatus::ALL {
            assert_eq!(RecipientStatus::parse(status.as_str()), Some(status));
        }
        for role in RecipientRole::ALL {
            assert_eq!(RecipientRole::parse(role.as_str()), Some(role));
        }
    }

    #[test]
    fn recipients_validate_signers_order_and_uniqueness() {
        let ok = vec![
            recipient("Ana", "Ana@Example.com", RecipientRole::Signer, 1),
            recipient("Ben", "ben@example.com", RecipientRole::Signer, 2),
            recipient("CC", "cc@example.com", RecipientRole::Cc, 0),
        ];
        assert!(validate_recipients(&ok).is_ok());

        let empty = Vec::new();
        assert!(validate_recipients(&empty).is_err());

        let no_signer = vec![recipient("CC", "cc@example.com", RecipientRole::Cc, 0)];
        assert!(validate_recipients(&no_signer).is_err());

        let duplicate_email = vec![
            recipient("A", "a@example.com", RecipientRole::Signer, 1),
            recipient("B", "A@example.com", RecipientRole::Signer, 2),
        ];
        assert!(validate_recipients(&duplicate_email).is_err());

        let gap_order = vec![
            recipient("A", "a@example.com", RecipientRole::Signer, 1),
            recipient("B", "b@example.com", RecipientRole::Signer, 3),
        ];
        assert!(validate_recipients(&gap_order).is_err());

        let bad_email = vec![recipient("A", "not-an-email", RecipientRole::Signer, 1)];
        assert!(validate_recipients(&bad_email).is_err());

        let too_many: Vec<_> = (0..=MAX_RECIPIENTS)
            .map(|i| {
                recipient(
                    "X",
                    &format!("u{i}@example.com"),
                    RecipientRole::Signer,
                    i as i32 + 1,
                )
            })
            .collect();
        assert!(validate_recipients(&too_many).is_err());
    }

    #[test]
    fn unicode_limits_count_characters_not_bytes() {
        // 200 accented characters: 400 UTF-8 bytes, still inside the limit.
        let subject = "é".repeat(MAX_SUBJECT_CHARS);
        assert!(validate_subject(&subject).is_ok());
        let too_long = "é".repeat(MAX_SUBJECT_CHARS + 1);
        assert!(validate_subject(&too_long).is_err());

        let name = "名".repeat(MAX_RECIPIENT_NAME_CHARS);
        let ok = vec![recipient(&name, "a@example.com", RecipientRole::Signer, 1)];
        assert!(validate_recipients(&ok).is_ok());

        let message = "🙂".repeat(MAX_MESSAGE_CHARS);
        assert!(validate_message(&message).is_ok());
        assert!(validate_message(&"🙂".repeat(MAX_MESSAGE_CHARS + 1)).is_err());
    }

    #[test]
    fn snapshot_validation_requires_a_pdf_and_refuses_traversal() {
        assert!(validate_snapshot_filename("Quote 1001.pdf").is_ok());
        assert!(validate_snapshot_filename("quote.txt").is_err());
        assert!(validate_snapshot_filename("../quote.pdf").is_err());
        assert!(validate_snapshot_content_type("application/pdf").is_ok());
        assert!(validate_snapshot_content_type("text/html").is_err());
        assert!(validate_snapshot_bytes(b"%PDF-1.7\n...").is_ok());
        assert!(validate_snapshot_bytes(b"<html>").is_err());
        assert!(validate_snapshot_bytes(&[]).is_err());
        assert!(validate_snapshot_bytes(&vec![0u8; MAX_SNAPSHOT_BYTES + 1]).is_err());
    }

    #[test]
    fn idempotency_key_is_stable_per_request() {
        let id = Uuid::now_v7();
        assert_eq!(idempotency_key(id), format!("esign-request-{id}"));
    }
}

#[cfg(test)]
mod control_char_tests {
    use super::*;

    #[test]
    fn subject_rejects_newline_and_tab_while_message_allows_line_breaks() {
        assert!(validate_subject("Please\nsign").is_err());
        assert!(validate_subject("Please\tsign").is_err());
        assert!(validate_subject("Please sign").is_ok());
        assert!(validate_message("Please\nsign\nnow").is_ok());
        assert!(validate_message("Please\u{0007}sign").is_err());
    }

    #[test]
    fn invalid_mailbox_syntax_is_rejected() {
        for email in [
            "ana@-example.com",
            "a..b@example.com",
            ".ana@example.com",
            "ana.@example.com",
            "ana@example..com",
            "ana@exa_mple.com",
            "ana@example.com.",
        ] {
            let recipients = [RecipientInput {
                name: "Signer".into(),
                email: email.into(),
                role: RecipientRole::Signer,
                routing_order: 1,
            }];
            assert!(
                validate_recipients(&recipients).is_err(),
                "{email} must be rejected"
            );
        }
        for email in ["ana+tag@example.com", "ana@sub-domain.example.com"] {
            let recipients = [RecipientInput {
                name: "Signer".into(),
                email: email.into(),
                role: RecipientRole::Signer,
                routing_order: 1,
            }];
            assert!(
                validate_recipients(&recipients).is_ok(),
                "{email} must be accepted"
            );
        }
    }
}
