//! Email orchestration inside core-api (the private build tracker 2.4).
//!
//! Purpose: build the transport/scanner stack from config, run the inbound
//! webhook pipeline — HMAC-verified payload → malware scan → routing →
//! idempotent ledger gate → thread-or-create → domain events — and shared
//! enqueue helpers for outbound mail. All database writes happen here,
//! inside core-api, preserving single-writer (§4.1); the worker only
//! transports and reports back through internal endpoints.
//!
//! Since Wave 55 this module also decides whether the sender of a reply is a
//! participant on the ticket it names (record 4 of the Wave 54 security
//! decisions), holds the message when they are not, and owns the two routes
//! a person uses to settle a hold. The level that governs the hold —
//! human only, human with suggestions (shadow), or autonomous — is an
//! org-scope setting, so the switch is an admin write rather than a change in
//! engine behaviour.
//!
//! Non-purpose: no retry/backoff math (core-mail owns it), no raw SQL
//! beyond calls into core-db queries, no notification policy decisions
//! beyond the two v1 outbound kinds wired by callers, and no model call in
//! the ingest path (the engine's proposal is the deterministic binder this
//! path already runs — see `engine_proposal`).

use crate::error::{ApiError, ApiResult};
use crate::state::AppState;
use chrono::Utc;
use core_db::emails::{self, InboundRoute, NewMessage};
use core_db::templates as db_templates;
use core_domain::email_signature as signature;
use core_domain::email_signature::{SignaturePolicy, SignatureSource};
use core_domain::entities::templates::TemplateKind;
use core_domain::entities::{
    EmailDirection, ScanStatus, SenderBindingDecisionSource, SenderBindingLevel, SenderBindingState,
};
use core_domain::events::{
    self, types, EmailMessageRecorded, EmailSenderBindingDecided, TicketCommentAdded,
};
use core_domain::settings as registry;
use core_domain::status::{NoteKind, Priority};
use core_domain::templates as tmpl;
use core_mail::inbound::{normalize_message_key, plan_inbound, InboundOutcome};
use serde_json::json;
use sqlx::{PgConnection, Postgres, Transaction};
use std::sync::Arc;
use uuid::Uuid;

pub use core_mail::scan::NoopScan;
use core_mail::{MailTransport, NoopTransport, ScanProvider};

type Tx = Transaction<'static, Postgres>;

/// The configured email edge: one transport + one scanner per process.
pub struct MailStack {
    pub transport: Arc<dyn MailTransport>,
    pub scanner: Arc<dyn ScanProvider>,
    pub from_address: String,
    pub from_name: Option<String>,
}

impl MailStack {
    /// Builds from environment-driven config. Unknown/absent selections
    /// degrade to the documented none modes rather than erroring at boot.
    #[must_use]
    pub fn from_config(config: &crate::config::Config) -> Self {
        let transport: Arc<dyn MailTransport> = match &config.email_transport {
            TransportKind::None => {
                tracing::warn!("email transport=none: outbound mail will stay queued");
                Arc::new(NoopTransport)
            }
            other => core_mail::build_transport(other),
        };
        let scanner: Arc<dyn ScanProvider> = match config.scan_choice() {
            crate::config::ScanChoice::None => Arc::new(NoopScan::new()),
            crate::config::ScanChoice::Clamd(addr) => Arc::new(
                core_mail::ClamdScan::new(addr)
                    .with_max_stream_bytes(u64::try_from(config.max_upload_bytes).unwrap_or(0)),
            ),
        };
        Self {
            transport,
            scanner,
            from_address: config.email_from_address.clone(),
            from_name: config.email_from_name.clone(),
        }
    }
}

use core_mail::TransportKind;

/// The resolved From/Reply-To/signature identity for one outbound message:
/// org settings overlaid by the ticket's board identity when there is one,
/// with the process env defaults as the last fallback.
pub struct MailIdentity {
    pub from_address: String,
    pub from_name: Option<String>,
    pub reply_to: Option<String>,
    pub signature: Option<String>,
    /// Transport label recorded on the ledger row (informational; the
    /// worker resolves the actual adapter per org at send time).
    pub transport_label: String,
}

/// Brand values for the notification/digest wrapper header.
pub struct BrandValues {
    pub brand_name: String,
    pub logo_url: Option<String>,
}

/// One stored org setting as trimmed text; `None` when unset or blank.
async fn stored_text(
    conn: &mut PgConnection,
    org_id: Uuid,
    key: &str,
) -> ApiResult<Option<String>> {
    let value = core_db::settings::get_org_value(&mut *conn, org_id, key).await?;
    Ok(value
        .and_then(|v| v.as_str().map(str::to_string))
        .filter(|s| !s.trim().is_empty()))
}

/// Org-level mail identity (settings over the process defaults).
pub async fn resolve_org_identity(
    conn: &mut PgConnection,
    org_id: Uuid,
    fallback_from: &str,
    fallback_name: Option<&str>,
) -> ApiResult<MailIdentity> {
    let transport = stored_text(conn, org_id, registry::EMAIL_TRANSPORT)
        .await?
        .unwrap_or_else(|| "none".to_string());
    Ok(MailIdentity {
        from_address: stored_text(conn, org_id, registry::EMAIL_FROM_ADDRESS)
            .await?
            .unwrap_or_else(|| fallback_from.to_string()),
        from_name: stored_text(conn, org_id, registry::EMAIL_FROM_NAME)
            .await?
            .or_else(|| fallback_name.map(str::to_string)),
        reply_to: stored_text(conn, org_id, registry::EMAIL_REPLY_TO).await?,
        signature: stored_text(conn, org_id, registry::EMAIL_SIGNATURE).await?,
        transport_label: transport,
    })
}

/// Full identity for one outbound message. Ticket-linked mail takes the
/// ticket's board identity field-by-field over the org identity; a missing
/// ticket silently keeps the org identity (a send must not fail because its
/// ticket vanished mid-flight).
pub async fn resolve_mail_identity(
    conn: &mut PgConnection,
    org_id: Uuid,
    ticket_id: Option<Uuid>,
    mail: &MailStack,
) -> ApiResult<MailIdentity> {
    let mut identity =
        resolve_org_identity(conn, org_id, &mail.from_address, mail.from_name.as_deref()).await?;
    if identity.transport_label == "none" {
        // No org transport selected: record what the process would use.
        identity.transport_label = mail.transport.name().to_string();
    }
    if let Some(ticket_id) = ticket_id {
        if let Ok(ticket) = core_db::tickets::get_ticket(&mut *conn, org_id, ticket_id).await {
            let board =
                core_db::emails::get_board_identity(&mut *conn, org_id, ticket.board_id).await?;
            if let Some(value) = board.from_address {
                identity.from_address = value;
            }
            if let Some(value) = board.from_name {
                identity.from_name = Some(value);
            }
            if let Some(value) = board.reply_to {
                identity.reply_to = Some(value);
            }
            if let Some(value) = board.signature {
                identity.signature = Some(value);
            }
        }
    }
    Ok(identity)
}

/// Brand header values: the configured wordmark/logo, falling back to the
/// organization name. Logo URLs must be https (mail clients refuse the
/// rest, and a plain-http logo would be a content leak vector).
pub async fn resolve_brand(conn: &mut PgConnection, org_id: Uuid) -> ApiResult<BrandValues> {
    let brand_name = match stored_text(conn, org_id, registry::EMAIL_BRAND_NAME).await? {
        Some(name) => name,
        None => core_db::orgs::get_org(&mut *conn, org_id)
            .await
            .map(|org| org.name)
            .unwrap_or_default(),
    };
    let logo_url = stored_text(conn, org_id, registry::EMAIL_LOGO_URL)
        .await?
        .filter(|url| url.starts_with("https://"));
    Ok(BrandValues {
        brand_name,
        logo_url,
    })
}

// --- greeting + signature resolution -------------------------------

/// The greeting and signature that go out with one message, plus WHICH
/// source supplied each. The sources are the ledger's memory: a delivery
/// view that showed the block without saying where it came from would make
/// every "why does this say that" question a guess.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ResolvedEnvelope {
    pub greeting: Option<String>,
    pub signature: Option<String>,
    pub greeting_source: SignatureSource,
    pub signature_source: SignatureSource,
    /// The policy in force, so a caller can render the honest locked state
    /// without reading the setting a second time.
    pub policy: SignaturePolicy,
    /// The org's stored signature, UNRENDERED. Carried so a preview can
    /// show the fallback a member actually gets without re-reading the
    /// setting and hoping the two reads agree.
    pub org_default_signature: Option<String>,
}

/// Per-message overrides a composer may set for THIS message. Both are
/// personal by nature — a greeting written for one client and a signature
/// written for one reply — so both are closed by the org lock exactly like
/// the stored personal signature is.
#[derive(Debug, Clone, Default)]
pub struct EnvelopeOverrides {
    pub greeting: Option<String>,
    pub signature: Option<String>,
}

/// The org's signature policy, read on its own so a route that only needs
/// to ASK may lock can without resolving a whole envelope.
pub async fn signature_policy(conn: &mut PgConnection, org_id: Uuid) -> ApiResult<SignaturePolicy> {
    Ok(SignaturePolicy::parse(
        &stored_text(conn, org_id, registry::EMAIL_SIGNATURE_POLICY)
            .await?
            .unwrap_or_else(|| SignaturePolicy::Allowed.as_str().to_string()),
    ))
}

/// Reads the four stored candidates and walks the chain, rendering the
/// winner against the SENDER's row at send time. The chain itself is
/// `core_domain::email_signature` and is unit-tested there; this function
/// is the read side and nothing else.
///
/// `signer` is `Some(user_id)` when a person wrote the message and `None`
/// when the product sent it (a notification or digest to a member, a
/// public booking confirmation) — a machine has no personal signature to
/// borrow, so the personal rungs are skipped.
pub async fn resolve_envelope(
    conn: &mut PgConnection,
    org_id: Uuid,
    ticket_id: Option<Uuid>,
    signer: Option<Uuid>,
    overrides: &EnvelopeOverrides,
) -> ApiResult<ResolvedEnvelope> {
    let policy = signature_policy(&mut *conn, org_id).await?;
    let signer_kind = match signer {
        Some(_) => signature::Signer::User,
        None => signature::Signer::System,
    };

    // The board rung needs the ticket's board, which needs the ticket. A
    // ticket that vanished mid-flight must not fail the send: the org
    // default is the honest fallback, and the ledger records it.
    let board_signature = match ticket_id {
        Some(id) => match core_db::tickets::get_ticket(&mut *conn, org_id, id).await {
            Ok(ticket) => {
                core_db::emails::get_board_identity(&mut *conn, org_id, ticket.board_id)
                    .await?
                    .signature
            }
            Err(_) => None,
        },
        None => None,
    };

    // The user default is read only when the policy admits it. Reading it
    // under a lock and then discarding it would leave a personal signature
    // in the row the moment the lock is lifted, which is a state the admin
    // never agreed to: they locked it, they meant it.
    let user_default = match (signer, policy.allows_personal()) {
        (Some(user_id), true) => {
            core_db::settings::get_user_value(&mut *conn, org_id, user_id, registry::EMAIL_SIGNOFF)
                .await?
                .as_ref()
                .and_then(|value| value.as_str())
                .map(str::to_string)
        }
        _ => None,
    };

    let signature_input = signature::SignatureInput {
        override_text: overrides.signature.clone(),
        user_default,
        board_identity: board_signature,
        org_default: stored_text(conn, org_id, registry::EMAIL_SIGNATURE).await?,
    };
    let greeting_input = signature::SignatureInput {
        override_text: overrides.greeting.clone(),
        // A personal greeting is house voice, not identity, so the lock
        // does not reach it — see the domain module's header for why.
        user_default: match signer {
            Some(user_id) => core_db::settings::get_user_value(
                &mut *conn,
                org_id,
                user_id,
                registry::EMAIL_GREETING,
            )
            .await?
            .as_ref()
            .and_then(|value| value.as_str())
            .map(str::to_string),
            None => None,
        },
        board_identity: None,
        org_default: stored_text(conn, org_id, registry::EMAIL_ORG_GREETING).await?,
    };

    let signature_resolved = signature::resolve(policy, signer_kind, &signature_input);
    let greeting_resolved = signature::resolve_greeting(signer_kind, &greeting_input);
    let ctx = signer_context(&mut *conn, org_id, signer).await?;

    Ok(ResolvedEnvelope {
        greeting: greeting_resolved
            .text
            .as_deref()
            .map(|text| signature::render_signature(text, &ctx)),
        signature: signature_resolved
            .text
            .as_deref()
            .map(|text| signature::render_signature(text, &ctx)),
        greeting_source: greeting_resolved.source,
        signature_source: signature_resolved.source,
        policy,
        org_default_signature: signature_input.org_default.clone(),
    })
}

/// The row a signature is rendered against. Resolved NOW, at send time —
/// this is the whole point of the lane: an edited display name, a new
/// email address or a renamed org reaches the next message without anyone
/// re-saving a signature. A system envelope still gets the org name, so an
/// org placeholder in the org signature is never blank.
///
/// Public because the preview renders the org's signature through the very
/// same call the send path uses — a preview that resolved its own context
/// would be a second implementation of "what does this expand to".
pub async fn signer_context(
    conn: &mut PgConnection,
    org_id: Uuid,
    signer: Option<Uuid>,
) -> ApiResult<signature::SignerContext> {
    let org_name = core_db::orgs::get_org(&mut *conn, org_id)
        .await
        .map(|org| org.name)
        .unwrap_or_default();
    let (user_name, user_email) = match signer {
        Some(user_id) => match core_db::users::get_user(&mut *conn, org_id, user_id).await {
            Ok(user) => (user.display_name, user.email),
            // A deactivated or deleted user must not blank the signature:
            // the block is sent with the org's name alone, which is the
            // honest rendering of a record that is no longer there.
            Err(_) => (String::new(), String::new()),
        },
        None => (String::new(), String::new()),
    };
    Ok(signature::SignerContext {
        user_name,
        user_email,
        org_name,
    })
}

/// Write-time gate for a stored greeting or signature (the org pair, a
/// personal default, a board identity). The registry already caps the
/// length; this refuses a placeholder outside the signature vocabulary, so
/// a stored value can never contain a token the send path would not
/// expand. The message names the offending key because the editor shows it
/// on the field.
///
/// It runs on the write path and NOT at render time on purpose: a stored
/// value that got here anyway (a restore, a direct table write) is sent
/// with its placeholder visible, which is a visible fault someone will fix,
/// rather than a silently blank line nobody will.
pub fn validate_signature_text(key: &str, text: &str) -> ApiResult<()> {
    if let Err(err) = core_domain::templates::validate_signature(text) {
        return Err(ApiError::Validation(format!("{key}: {err}")));
    }
    Ok(())
}

/// Assembles the text body of one outbound message: greeting, the body the
/// caller rendered, then the signature. Each block is optional and each is
/// skipped when it is absent, so a message with nothing configured reads as
/// the body alone — never as blank lines where a block should have been.
pub fn assemble_body(envelope: &ResolvedEnvelope, body: &str) -> String {
    let mut out = String::new();
    if let Some(greeting) = envelope.greeting.as_deref() {
        let greeting = greeting.trim();
        if !greeting.is_empty() {
            out.push_str(greeting);
            out.push_str("\n\n");
        }
    }
    out.push_str(body.trim());
    if let Some(signature) = envelope.signature.as_deref() {
        let signature = signature.trim();
        if !signature.is_empty() {
            out.push('\n');
            out.push_str(signature);
            out.push('\n');
        }
    }
    out
}

/// Outcome of processing one webhook POST — terminal statuses surfaced to
/// the provider so it can stop retrying.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum InboundStatus {
    Commented,
    TicketCreated,
    Quarantined,
    Duplicate,
    Unroutable,
    /// The sender is not a participant on the ticket the message names, so
    /// the message is recorded and waits for a decision (Wave 55, decision
    /// 4). Terminal for the provider: the hold is durable, and a retry would
    /// only be answered `duplicate`.
    Held,
}

impl InboundStatus {
    pub const fn as_str(self) -> &'static str {
        match self {
            InboundStatus::Commented => "comment",
            InboundStatus::TicketCreated => "ticket_created",
            InboundStatus::Quarantined => "quarantined",
            InboundStatus::Duplicate => "duplicate",
            InboundStatus::Unroutable => "unrouted",
            InboundStatus::Held => "held",
        }
    }
}

/// Runs the full inbound pipeline for an HMAC-verified payload.
///
/// Order matters: the malware scan happens BEFORE persistence (§2 email
/// row) and its failures fail CLOSED — an unreachable scanner quarantines
/// rather than admits. The ledger row itself is inserted FIRST as the
/// replay gate (unique on org + Message-ID); only when THIS call wins the
/// insert do comments/tickets get created, then the row is linked. A race
/// loser sees `duplicate` and touches nothing else.
///
/// The transaction runs as the table owner: recipient→org routing spans
/// orgs by definition and there is no user session. Same narrow exception
/// as the outbound claim endpoint.
pub async fn process_inbound(
    state: &AppState,
    msg: core_mail::InboundEmail,
) -> ApiResult<InboundStatus> {
    msg.validate()
        .map_err(|e| ApiError::Validation(e.to_string()))?;

    // --- attachment preparation (the private build tracker 2.14): decode + size-cap +
    // hash BEFORE the scan gate so nothing undecoded/oversized ever
    // reaches storage. What the gate then sees is these decoded octets, one
    // part at a time.
    // Email attachments skip the API's magic-byte allowlist ON PURPOSE:
    // after the malware gate this is a trusted channel and rejecting,
    // say, .eml forwards would silently drop ticket content.
    let max_bytes = state.config.max_upload_bytes;
    let mut prepared_attachments: Vec<PreparedAttachment> =
        Vec::with_capacity(msg.attachments.len());
    for part in &msg.attachments {
        let bytes = part.decoded().map_err(|e| {
            ApiError::Validation(format!("attachment {:?}: bad base64: {e}", part.filename))
        })?;
        if bytes.is_empty() {
            return Err(ApiError::Validation(format!(
                "attachment {:?} is empty",
                part.filename
            )));
        }
        if bytes.len() as i64 > max_bytes {
            return Err(ApiError::Validation(format!(
                "attachment {:?} exceeds size cap",
                part.filename
            )));
        }
        use sha2::{Digest, Sha256};
        let sha256_hex = hex::encode(Sha256::digest(&bytes));
        let filename = core_domain::attachments::sanitize_filename(&part.filename);
        prepared_attachments.push(PreparedAttachment {
            filename,
            content_type: if part.content_type.trim().is_empty() {
                "application/octet-stream".to_string()
            } else {
                part.content_type
                    .split(';')
                    .next()
                    .unwrap_or("")
                    .trim()
                    .to_ascii_lowercase()
            },
            sha256_hex,
            bytes,
            verdict: None,
        });
    }

    // --- scan (network IO deliberately outside the DB transaction) ---
    // The message TEXT is what decides whether this message may create a
    // ticket or a comment. Attachment bytes are NOT appended to it: a lossy
    // UTF-8 view of a `.docx` is not the file a scanner has to see, and the
    // concatenation could never say WHICH part tripped it. Each part takes
    // the same byte gate an upload takes, further down.
    let body_text = msg.effective_text();
    let message_text = body_text.clone().unwrap_or_default();
    let (mut scan_status, mut proceed, mut scan_detail) =
        match state.mail.scanner.scan(&message_text).await {
            Ok(v) if v.infected => (ScanStatus::Infected, false, v.detail),
            Ok(_) => (
                if state.mail.scanner.name() == "none" {
                    ScanStatus::Skipped
                } else {
                    ScanStatus::Clean
                },
                true,
                None,
            ),
            Err(e) => {
                tracing::warn!(error = %e, "scanner unavailable; quarantining message");
                (
                    ScanStatus::Infected,
                    false,
                    Some(format!("scanner unavailable: {e}")),
                )
            }
        };

    // --- the per-attachment byte gate (Wave 54 lane S7) ---
    // Same function the upload doors call, on the DECODED octets, before the
    // transaction opens and long before any PUT: one verdict per part, and a
    // part a scanner names infected is held under the quarantine namespace
    // instead of admitted (the write happens below, in the transaction that
    // already has the org). A scanner that answers the message text but not
    // its bytes is an outage under the same rule as the text leg: the message
    // is quarantined and nothing is stored.
    if proceed {
        for part in &mut prepared_attachments {
            match crate::scan_gate::gate(state, &part.bytes).await {
                Ok(verdict) => part.verdict = Some(verdict),
                Err(crate::error::ApiError::Unavailable(reason)) => {
                    tracing::warn!(
                        filename = %part.filename,
                        reason = %reason,
                        "scanner unavailable on an attachment; quarantining message"
                    );
                    scan_status = ScanStatus::Infected;
                    scan_detail = Some(format!(
                        "scanner unavailable on attachment {:?}: {reason}",
                        part.filename
                    ));
                    proceed = false;
                    break;
                }
                Err(other) => return Err(other),
            }
        }
    }

    let rfc_id = normalize_message_key(&msg.rfc_message_id);
    let refs: Vec<String> = msg.thread_keys();
    let recipients = msg.recipients_in_priority_order();
    let sender = msg.from_address.trim().to_ascii_lowercase();

    let mut tx = state.pool.begin().await.map_err(ApiError::from)?;

    // --- routing (board address beats org catch-all); SECURITY DEFINER
    // seam because no org scope exists yet ---
    let Some(InboundRoute { org_id, board_id }) =
        emails::resolve_inbound_route_for_app(&mut tx, &recipients).await?
    else {
        return Ok(InboundStatus::Unroutable);
    };
    core_db::set_org(&mut tx, org_id).await?;

    // --- routing target + sender binding (Wave 55, decision 4) ---
    // Both reads happen BEFORE the claim so the ledger row is written with
    // the binding state it was resolved with. A delivery replayed on its
    // Message-ID is answered `duplicate` and touches nothing, so a hold can
    // never be applied twice or applied late to a row that threaded.
    //
    // The routing reads are the same ones the acting stage used to make
    // after the claim (thread target first, then the subject token); moving
    // them up changes no outcome, only the order.
    let thread_hit = if proceed {
        emails::find_thread_target(&mut *tx, org_id, &refs).await?
    } else {
        None
    };
    let token_hit = if proceed && thread_hit.is_none() {
        let mut hit = None;
        for token in msg
            .subject
            .as_deref()
            .map(core_mail::inbound::extract_subject_tokens)
            .unwrap_or_default()
        {
            hit = emails::find_ticket_id_by_number_ci(&mut *tx, org_id, &token).await?;
            if hit.is_some() {
                break;
            }
        }
        hit
    } else {
        None
    };

    let level = sender_binding_level(&mut tx, org_id).await?;
    let candidate_ticket = thread_hit.or(token_hit);
    let mut binding = BindingRecord::default();
    if let Some(ticket_id) = candidate_ticket {
        binding.candidate_ticket_id = Some(ticket_id);
        let standing =
            emails::resolve_sender_standing(&mut *tx, org_id, ticket_id, &sender).await?;
        if standing.is_participant() {
            binding.state = SenderBindingState::Bound;
            binding.reason = standing.matched_on().map(str::to_string);
        } else {
            // Not a participant: the message is held whatever the level is.
            // Only the engine levels add a proposal, and only `autonomous`
            // applies it (below, in the acting stage).
            binding.state = SenderBindingState::Held;
            binding.reason = Some(SENDER_NOT_PARTICIPANT.to_string());
            if level.engine_engaged() {
                binding.proposal = Some(engine_proposal(
                    level,
                    ticket_id,
                    thread_hit.is_some(),
                    &sender,
                ));
            }
        }
    }

    // --- REPLAY GATE: claim the Message-ID before any side effect ---
    let message_id = Uuid::now_v7();
    let inserted = emails::insert_message(
        &mut tx,
        &NewMessage {
            id: message_id,
            org_id,
            direction: EmailDirection::Inbound,
            rfc_message_id: rfc_id.clone(),
            in_reply_to: msg.in_reply_to.as_deref().map(normalize_message_key),
            email_refs: refs.clone(),
            subject: msg.subject.clone(),
            from_address: sender.clone(),
            from_name: msg.from_name.clone(),
            to_addresses: recipients,
            body_text: body_text.clone(),
            ticket_id: None,
            comment_id: None,
            scan_status,
            transport: format!("webhook/{}", state.mail.scanner.name()),
            sender_binding: binding.state,
            sender_binding_reason: binding.reason.clone(),
            sender_binding_candidate_ticket_id: binding.candidate_ticket_id,
            sender_binding_proposal: binding.proposal.clone(),
        },
    )
    .await?;
    if inserted.is_none() {
        return Ok(InboundStatus::Duplicate);
    }

    // --- quarantine notice (Wave 36 lane 3): a quarantined message notifies
    // org owners/admins over the EXISTING notification chain (durable in-app
    // row + `notification.created` → worker → email leg). Inside the
    // claim-winning transaction and after the replay gate, so a replayed
    // message never re-notifies and a failed commit notifies nobody.
    if !proceed {
        notify_quarantine(&mut tx, org_id, &msg, scan_detail.as_deref()).await?;
    }

    // --- attachments: store objects + rows INSIDE the claim-winning
    // transaction. Claiming first prevents replay-race orphans; the tx is
    // deliberately held across object PUTs (bounded by the per-part cap)
    // and every stored key is tracked so the error path below can reclaim
    // exactly what it wrote. Rows point at the LEDGER message; ticket/
    // comment linkage is copied onto them once routing decides below.
    let mut stored_keys: Vec<String> = Vec::new();
    let attachment_result: ApiResult<()> = async {
        for part in &prepared_attachments {
            if !proceed {
                break;
            }
            let Some(verdict) = part.verdict.as_ref() else {
                // `proceed` and "every part carries a verdict" are set
                // together. An admitted message with an ungated part would be
                // the exact hole this stage closes, so it stops here rather
                // than storing bytes nobody looked at.
                return Err(ApiError::Internal(anyhow::anyhow!(
                    "attachment {:?} reached storage with no scan verdict",
                    part.filename
                )));
            };
            if verdict.is_rejected() {
                // The upload door's answer, on a channel with no 422 to give:
                // the bytes go to the quarantine namespace, the verdict row
                // records what was found, the operators are notified, and NO
                // `attachments` row is written. The rest of the message still
                // threads — one bad part is not a reason to lose the client's
                // words, and the senders cannot be told in-band.
                crate::scan_gate::quarantine_in_tx(
                    &mut tx,
                    state.store.as_ref(),
                    crate::scan_gate::Rejection {
                        org_id,
                        sha256: &part.sha256_hex,
                        filename: &part.filename,
                        content_type: &part.content_type,
                        size_bytes: part.bytes.len() as i64,
                        bytes: bytes::Bytes::from(part.bytes.clone()),
                        // Routing has not decided the ticket yet (the ledger
                        // row above is claimed before it does), so the record
                        // names the object and the org, exactly as an email
                        // attachment row does.
                        ticket_id: None,
                        uploaded_by_user_id: None,
                        verdict,
                    },
                )
                .await?;
                // Written directly rather than through `emit_event`: the
                // quarantine's identity is the DIGEST, not an `attachments`
                // row that deliberately does not exist.
                core_db::outbox::insert(
                    &mut tx,
                    Uuid::now_v7(),
                    org_id,
                    types::ATTACHMENT_QUARANTINED,
                    "attachment",
                    Some(part.sha256_hex.as_str()),
                    &serde_json::to_value(core_domain::events::AttachmentQuarantined {
                        sha256: part.sha256_hex.clone(),
                        filename: part.filename.clone(),
                        content_type: part.content_type.clone(),
                        size_bytes: part.bytes.len() as i64,
                        scanner: verdict.scanner.to_string(),
                        detail: verdict.detail.clone(),
                        ticket_id: None,
                        uploaded_by_user_id: None,
                    })
                    .unwrap_or_default(),
                )
                .await?;
                continue;
            }
            let key = core_store::attachment_key(org_id, &part.sha256_hex);
            let existing =
                core_db::attachments::find_existing_object_key(&mut tx, org_id, &part.sha256_hex)
                    .await?;
            if existing.is_none() {
                state
                    .store
                    .put(
                        &key,
                        &part.content_type,
                        bytes::Bytes::from(part.bytes.clone()),
                    )
                    .await
                    .map_err(|e| {
                        tracing::error!(error = %e, "attachment store failed");
                        ApiError::Internal(anyhow::anyhow!(e.to_string()))
                    })?;
                stored_keys.push(key.clone());
            }
            // The verdict belongs to the object, so a second part with the
            // same digest keeps the first record rather than rewriting it.
            core_db::attachment_scans::record_admitted(
                &mut tx,
                core_db::attachment_scans::NewScan {
                    org_id,
                    sha256: &part.sha256_hex,
                    status: verdict.status,
                    detail: verdict.detail.as_deref(),
                    scanner: verdict.scanner,
                    size_bytes: part.bytes.len() as i64,
                    content_type: &part.content_type,
                    filename: &part.filename,
                    storage_key: &key,
                    ticket_id: None,
                    uploaded_by_user_id: None,
                    uploaded_by_portal_user_id: None,
                },
            )
            .await?;
            let kind = core_domain::entities::AttachmentKind::EmailMessage;
            match core_db::attachments::insert(
                &mut tx,
                core_db::attachments::NewAttachment {
                    id: Uuid::now_v7(),
                    org_id,
                    kind,
                    ticket_id: None,
                    ticket_comment_id: None,
                    email_message_id: Some(message_id),
                    filename: &part.filename,
                    content_type: &part.content_type,
                    size_bytes: part.bytes.len() as i64,
                    sha256: &part.sha256_hex,
                    storage_key: &key,
                    uploaded_by_user_id: None,
                    uploaded_by_portal_user_id: None,
                },
            )
            .await
            {
                Ok(attachment) => {
                    emit_event(
                        &mut tx,
                        org_id,
                        types::ATTACHMENT_ADDED,
                        "attachment",
                        Some(attachment.id),
                        &serde_json::to_value(core_domain::events::AttachmentAdded {
                            attachment_id: attachment.id,
                            kind: kind.as_str().to_string(),
                            ticket_id: None,
                            ticket_comment_id: None,
                            email_message_id: Some(message_id),
                            filename: attachment.filename.clone(),
                            content_type: attachment.content_type.clone(),
                            size_bytes: attachment.size_bytes,
                            sha256: attachment.sha256.clone(),
                            uploaded_by_user_id: None,
                        })
                        .unwrap_or_default(),
                    )
                    .await?;
                }
                Err(e) => {
                    // Fatal to THIS stage: a swallowed error would leave
                    // the transaction aborted for every later statement.
                    return Err(ApiError::from(e));
                }
            }
        }
        Ok(())
    }
    .await;
    if let Err(e) = attachment_result {
        reclaim(&state.store, &stored_keys).await;
        return Err(e);
    }

    // --- decide + act ---
    let (ticket_id, comment_id, status) = if !proceed {
        (None, None, InboundStatus::Quarantined)
    } else {
        match plan_inbound(thread_hit, token_hit) {
            InboundOutcome::CommentOn { ticket_id }
            | InboundOutcome::AttachByToken { ticket_id } => {
                // A held message is threaded only when the engine holds the
                // authority to decide it. `human_only` and `shadow` both stop
                // here: the row is already claimed, with its reason and (in
                // shadow) the engine's proposal, and no comment exists.
                if binding.state == SenderBindingState::Held && !level.applies_without_a_person() {
                    (None, None, InboundStatus::Held)
                } else {
                    let decision =
                        (binding.state == SenderBindingState::Held).then(|| BindingDecision {
                            state: SenderBindingState::Accepted,
                            source: SenderBindingDecisionSource::Engine,
                            decided_by: None,
                            reason: Some("engine_applied".into()),
                            level,
                        });
                    let comment_id = thread_message(
                        &mut tx,
                        Threading {
                            org_id,
                            message_id,
                            rfc_message_id: &rfc_id,
                            ticket_id,
                            body_text: body_text.as_deref(),
                            decision,
                            proposal: binding.proposal.as_ref(),
                        },
                    )
                    .await?;
                    (Some(ticket_id), Some(comment_id), InboundStatus::Commented)
                }
            }
            InboundOutcome::NewTicket => {
                create_ticket_from_email(
                    &mut tx,
                    state.mail.as_ref(),
                    org_id,
                    board_id,
                    &msg,
                    body_text.as_deref(),
                )
                .await?
            }
        }
    };

    // --- link the routing result onto the claimed ledger row; copy the
    // same targets onto email-message attachment rows so authz and
    // portal visibility flow through the ticket like any other file ---
    emails::link_message_targets(&mut *tx, org_id, message_id, ticket_id, comment_id).await?;
    // The ledger row is the single source of truth for routing targets:
    // email attachments stay linked via email_message_id and authz plus
    // portal visibility JOIN through it (routes/attachments +
    // core_db::attachments list_portal_visible/find_portal_visible).
    emit_event(
        &mut tx,
        org_id,
        types::EMAIL_MESSAGE_RECORDED,
        "email_message",
        Some(message_id),
        &serde_json::to_value(EmailMessageRecorded {
            message_id,
            rfc_message_id: rfc_id,
            direction: "inbound".into(),
            outcome: status.as_str().into(),
            ticket_id,
            comment_id,
        })
        .unwrap_or_default(),
    )
    .await?;

    if let Err(e) = tx.commit().await {
        reclaim(&state.store, &stored_keys).await;
        return Err(ApiError::from(e));
    }
    Ok(status)
}

// --- Wave 55: inbound sender binding ---------------------------------------
//
// Record 4 of the Wave 54 security decisions, ruled 2026-10-25. The HMAC on
// the webhook authenticates the channel, never the author, so a reply may
// only join an existing ticket when its `From` is already a participant on
// that ticket. Everything below is the recording half: the level the org
// granted, the proposal the engine made, and the act that threads a held
// message and leaves the audit row.

/// The reason recorded on a message held because its sender is not a
/// participant on the ticket it names.
pub const SENDER_NOT_PARTICIPANT: &str = "sender_not_participant";

/// What the pipeline resolved about one inbound message's binding, carried
/// from the pre-claim reads into the ledger insert.
#[derive(Debug, Clone)]
struct BindingRecord {
    state: SenderBindingState,
    reason: Option<String>,
    candidate_ticket_id: Option<Uuid>,
    proposal: Option<serde_json::Value>,
}

impl Default for BindingRecord {
    fn default() -> Self {
        Self {
            // No existing ticket was in play until routing says otherwise.
            state: SenderBindingState::NotRequired,
            reason: None,
            candidate_ticket_id: None,
            proposal: None,
        }
    }
}

/// A decision to apply to a held message. `decided_by` is `None` for the
/// engine, and the source travels with it so the audit row can never dress
/// an engine act as a person's.
#[derive(Debug, Clone)]
struct BindingDecision {
    state: SenderBindingState,
    source: SenderBindingDecisionSource,
    decided_by: Option<Uuid>,
    reason: Option<String>,
    /// The org's level when the decision was applied, recorded in the audit
    /// detail so an engine act is distinguishable from a person's on the
    /// same ledger row.
    level: SenderBindingLevel,
}

/// The org's triage level, resolved through the typed settings registry.
/// No stored row means the declaration's default: `human_only`.
async fn sender_binding_level(tx: &mut Tx, org_id: Uuid) -> ApiResult<SenderBindingLevel> {
    let stored =
        core_db::settings::get_org_value(&mut **tx, org_id, registry::EMAIL_INBOUND_SENDER_BINDING)
            .await
            .map_err(ApiError::from)?;
    Ok(SenderBindingLevel::from_setting(
        stored.as_ref().and_then(serde_json::Value::as_str),
    ))
}

/// The engine's proposal for a message whose sender does not bind.
///
/// The proposer is the deterministic binder this path already runs
/// (`plan_inbound`, plus the thread and token reads), not a model call: the
/// inbound webhook works inside the transaction that claims the Message-ID,
/// and a network round trip there would hold that claim open and decide the
/// same message differently on a retry. The proposal says which ticket the
/// routing signal named, that no sender match exists, and which signal it
/// rested on, so `autonomous` can be read afterwards as exactly the rule it
/// applied.
fn engine_proposal(
    level: SenderBindingLevel,
    ticket_id: Uuid,
    from_thread: bool,
    sender: &str,
) -> serde_json::Value {
    let signal = if from_thread {
        "thread_reference"
    } else {
        "subject_token"
    };
    json!({
        "surface": "inbound_sender_binding",
        "level": level.as_str(),
        "proposed_action": "attach",
        "ticket_id": ticket_id,
        "sender_match": "none",
        "signals": [signal],
        "rationale": format!(
            "the message names the ticket through {signal}, but {sender} is not a \
             participant on it: attachment rests on the routing signal alone"
        ),
    })
}

/// What threading one held or bound message needs: the targets, the body,
/// and — when this act is the decision on a held row — that decision.
struct Threading<'a> {
    org_id: Uuid,
    message_id: Uuid,
    rfc_message_id: &'a str,
    ticket_id: Uuid,
    body_text: Option<&'a str>,
    decision: Option<BindingDecision>,
    proposal: Option<&'a serde_json::Value>,
}

/// Creates the client-visible comment for an inbound message on a ticket,
/// and, when the message was held, records the decision that allowed it.
///
/// The comment and the decision land in the caller's transaction, so a
/// failure leaves the message held rather than half-attached. Returns the
/// comment id.
async fn thread_message(tx: &mut Tx, threading: Threading<'_>) -> ApiResult<Uuid> {
    let Threading {
        org_id,
        message_id,
        rfc_message_id,
        ticket_id,
        body_text,
        decision,
        proposal,
    } = threading;
    let comment = core_db::tickets::insert_comment(
        &mut **tx,
        core_db::tickets::NewTicketComment {
            id: Uuid::now_v7(),
            org_id,
            ticket_id,
            author_id: None,
            kind: NoteKind::ClientVisible,
            body: body_text.unwrap_or("(empty body)"),
            workflow_meta: None,
        },
    )
    .await?;
    emit_event(
        tx,
        org_id,
        types::TICKET_COMMENT_ADDED,
        "ticket_comment",
        Some(comment.id),
        &serde_json::to_value(TicketCommentAdded {
            comment: comment.clone(),
            mentioned_user_ids: Vec::new(),
        })
        .unwrap_or_default(),
    )
    .await?;
    if let Some(decision) = decision {
        record_binding_decision(
            tx,
            org_id,
            message_id,
            rfc_message_id,
            Some(ticket_id),
            Some(comment.id),
            &decision,
            proposal,
        )
        .await?;
    }
    Ok(comment.id)
}

/// Applies a decision to a row that is still held and leaves the trail: the
/// ledger's decision columns, an audit row whose actor says who acted, and
/// `email.sender_binding_decided` for consumers.
///
/// A decision that loses the guarded update is a typed conflict — the row was
/// already decided, and a second comment would be a duplicate of the first.
#[allow(clippy::too_many_arguments)]
async fn record_binding_decision(
    tx: &mut Tx,
    org_id: Uuid,
    message_id: Uuid,
    rfc_message_id: &str,
    ticket_id: Option<Uuid>,
    comment_id: Option<Uuid>,
    decision: &BindingDecision,
    proposal: Option<&serde_json::Value>,
) -> ApiResult<()> {
    let applied = emails::decide_held(
        tx,
        &emails::HeldDecision {
            org_id,
            message_id,
            state: decision.state,
            ticket_id,
            comment_id,
            reason: decision.reason.clone(),
            source: decision.source,
            decided_by: decision.decided_by,
        },
    )
    .await?;
    if !applied {
        return Err(ApiError::Conflict(
            "this message was already decided".to_string(),
        ));
    }

    let actor = match decision.decided_by {
        Some(user_id) => core_domain::entities::Actor::Human(user_id),
        None => core_domain::entities::Actor::System,
    };
    let detail = json!({
        "decision": decision.state.as_str(),
        "source": decision.source.as_str(),
        "level": decision.level.as_str(),
        "ticket_id": ticket_id,
        "comment_id": comment_id,
        "reason": decision.reason,
        "proposal": proposal,
    });
    core_db::audit::insert(
        &mut **tx,
        &core_domain::entities::AuditEvent {
            id: Uuid::now_v7(),
            org_id,
            actor,
            action: format!("inbound:sender_binding_{}", decision.state.as_str()),
            entity_type: Some("email_message".into()),
            entity_id: Some(message_id.to_string()),
            detail,
            ip: None,
            occurred_at: Utc::now(),
        },
    )
    .await
    .map_err(ApiError::from)?;

    emit_event(
        tx,
        org_id,
        types::EMAIL_SENDER_BINDING_DECIDED,
        "email_message",
        Some(message_id),
        &serde_json::to_value(EmailSenderBindingDecided {
            message_id,
            rfc_message_id: rfc_message_id.to_string(),
            decision: decision.state.as_str().to_string(),
            source: decision.source.as_str().to_string(),
            level: decision.level.as_str().to_string(),
            ticket_id,
            comment_id,
        })
        .unwrap_or_default(),
    )
    .await?;
    Ok(())
}

/// One decoded, size-capped, hashed inbound attachment ready to persist, with
/// the verdict the byte gate reached on its octets.
struct PreparedAttachment {
    filename: String,
    content_type: String,
    sha256_hex: String,
    bytes: Vec<u8>,
    /// `None` only when the message was quarantined before this part was
    /// gated (nothing is stored then); an admitted message always carries one.
    verdict: Option<crate::scan_gate::GateVerdict>,
}

/// Best-effort object reclamation after a failed pipeline stage. Delete
/// is idempotent per trait contract; failures are logged, never fatal.
async fn reclaim(store: &Arc<dyn core_store::ObjectStore>, keys: &[String]) {
    for key in keys {
        if let Err(e) = store.delete(key).await {
            tracing::warn!(key = %key, error = %e, "orphaned attachment bytes");
        }
    }
}

/// Char-safe clip for notification copy — never splits a codepoint.
fn clip(s: &str, max_chars: usize) -> String {
    if s.chars().count() <= max_chars {
        return s.to_string();
    }
    let mut out: String = s.chars().take(max_chars.saturating_sub(1)).collect();
    out.push('…');
    out
}

/// Fans one quarantined inbound message out to the org's owners/admins:
/// one durable in-app row plus `notification.created` per recipient, so the
/// worker's existing notifier chain carries the email leg. Recipients with
/// the channel toggled off are skipped before any row exists (defaults-first
/// preference chain, same rule as @mention notifications).
async fn notify_quarantine(
    tx: &mut Tx,
    org_id: Uuid,
    msg: &core_mail::InboundEmail,
    detail: Option<&str>,
) -> ApiResult<()> {
    let recipients = core_db::notifications::scan_detection_recipients(&mut **tx, org_id).await?;
    if recipients.is_empty() {
        return Ok(());
    }
    let subject = msg.subject.as_deref().unwrap_or("(no subject)");
    let title = "Malware scanner quarantined an inbound message";
    let body = format!(
        "From {} — {} ({})",
        clip(&msg.from_address, 120),
        clip(subject, 160),
        clip(detail.unwrap_or("no scanner detail recorded"), 160),
    );
    let kind = core_domain::entities::NotificationKind::ScanDetection;
    for user_id in recipients {
        let pref =
            core_db::notifications::effective_preference(&mut **tx, org_id, user_id, kind.as_str())
                .await?;
        if !pref.in_app {
            continue;
        }
        let notification = core_db::notifications::insert(
            &mut **tx,
            Uuid::now_v7(),
            org_id,
            user_id,
            kind.as_str(),
            None,
            title,
            Some(&body),
        )
        .await?;
        emit_event(
            tx,
            org_id,
            types::NOTIFICATION_CREATED,
            "notification",
            Some(notification.id),
            &serde_json::to_value(core_domain::events::NotificationCreated {
                user_id,
                kind: notification.kind.as_str().to_string(),
                ticket_id: None,
                title: notification.title.clone(),
            })
            .unwrap_or_default(),
        )
        .await?;
    }
    Ok(())
}

/// Creates the autoresponder ticket for brand-new senders: requester
/// resolution (org user → client contact), entry status, SLA init,
/// `ticket.created`, and the v1 confirmation enqueue.
async fn create_ticket_from_email(
    tx: &mut Tx,
    mail: &MailStack,
    org_id: Uuid,
    board_id: Uuid,
    msg: &core_mail::InboundEmail,
    body_text: Option<&str>,
) -> ApiResult<(Option<Uuid>, Option<Uuid>, InboundStatus)> {
    let mut requester_id = None;
    let mut client_id = None;
    let mut contact_id = None;
    if let Some(user) =
        core_db::users::find_by_email_in_org(&mut **tx, org_id, &msg.from_address).await?
    {
        requester_id = Some(user.id);
    } else if let Some(contact) =
        core_db::clients::find_contact_by_email(&mut **tx, org_id, &msg.from_address).await?
    {
        client_id = Some(contact.client_id);
        contact_id = Some(contact.id);
    }

    let status = core_db::boards::default_status_for_board(&mut **tx, board_id).await?;
    let (prefix, seq) = core_db::orgs::next_ticket_number(&mut **tx, org_id).await?;
    let number = format!("{prefix}-{seq}");
    let title = msg
        .subject
        .clone()
        .filter(|s| !s.trim().is_empty())
        .unwrap_or_else(|| format!("Email from {}", msg.from_address));
    let ticket = core_db::tickets::insert_ticket(
        tx,
        core_db::tickets::NewTicket {
            id: Uuid::now_v7(),
            org_id,
            number: &number,
            board_id,
            status_id: status.id,
            title: title.trim(),
            body: body_text,
            priority: Priority::P3,
            client_id,
            site_id: None,
            contact_id,
            assignee_id: None,
            requester_id,
            due_at: None,
        },
    )
    .await?;

    if let Some(policy) = crate::routes::sla_admin::default_policy_cached(&mut *tx, org_id).await {
        let sla = core_domain::entities::TicketSlaState::init(
            org_id,
            ticket.id,
            &policy,
            ticket.priority,
            ticket.created_at,
        );
        core_db::sla::upsert_ticket_state(&mut **tx, &sla).await?;
    }

    emit_event(
        tx,
        org_id,
        types::TICKET_CREATED,
        "ticket",
        Some(ticket.id),
        &serde_json::to_value(events::TicketCreated {
            ticket_id: ticket.id,
            number: ticket.number.0.clone(),
            board_id: ticket.board_id,
            title: ticket.title.clone(),
            priority: ticket.priority,
            client_id: ticket.client_id,
            assignee_id: ticket.assignee_id,
            created_at: ticket.created_at,
        })
        .unwrap_or_default(),
    )
    .await?;

    // v1 autoresponder: confirm receipt, threaded to the original message.
    enqueue_outbound(
        tx,
        OutboundEnqueue {
            mail,
            org_id,
            to_addresses: std::slice::from_ref(&msg.from_address).to_vec(),
            kind: &core_mail::outbound::OutboundKind::TicketCreatedConfirmation {
                ticket_number: ticket.number.0.clone(),
                ticket_title: ticket.title.clone(),
            },
            in_reply_to: Some(msg.rfc_message_id.clone()),
            references: vec![msg.rfc_message_id.clone()],
            ticket_id: Some(ticket.id),
            // The autoresponder is the product writing back to the sender
            // of an inbound message: nobody in this org composed it, so no
            // personal signature applies and the workspace's own block
            // closes it.
            signer: None,
            overrides: EnvelopeOverrides::default(),
        },
    )
    .await?;

    Ok((Some(ticket.id), None, InboundStatus::TicketCreated))
}

/// Everything `enqueue_outbound` needs beyond the transaction.
pub struct OutboundEnqueue<'a> {
    pub mail: &'a MailStack,
    pub org_id: Uuid,
    pub to_addresses: Vec<String>,
    pub kind: &'a core_mail::outbound::OutboundKind,
    /// RFC id this mail answers (normalized before storage).
    pub in_reply_to: Option<String>,
    pub references: Vec<String>,
    pub ticket_id: Option<Uuid>,
    /// The person whose signature applies — `Some` for mail a person
    /// wrote to a client, `None` for mail the product sent on its own.
    /// This is what makes a personal signature personal: the same user id
    /// on two messages can resolve differently if the policy or the row
    /// changed between them.
    pub signer: Option<Uuid>,
    /// Greeting/signature the composer wrote for THIS message.
    pub overrides: EnvelopeOverrides,
}

impl<'a> OutboundEnqueue<'a> {
    /// A system-sent message: no personal signer, no per-message override.
    pub fn system(
        mail: &'a MailStack,
        org_id: Uuid,
        to_addresses: Vec<String>,
        kind: &'a core_mail::outbound::OutboundKind,
        ticket_id: Option<Uuid>,
    ) -> Self {
        Self {
            mail,
            org_id,
            to_addresses,
            kind,
            in_reply_to: None,
            references: Vec::new(),
            ticket_id,
            signer: None,
            overrides: EnvelopeOverrides::default(),
        }
    }
}

/// Which copy a system-sent mail carried (mirrors
/// `signature_source`/`greeting_source`): `stored` when the org's
/// template row supplied the rendering, `builtin` when the hardcoded
/// fallback did — row missing, lookup failed, or the stored text failed
/// to render.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TemplateSource {
    Stored,
    Builtin,
}

impl TemplateSource {
    pub const fn as_str(self) -> &'static str {
        match self {
            TemplateSource::Stored => "stored",
            TemplateSource::Builtin => "builtin",
        }
    }
}

/// The rendered content of one system-sent mail: the subject, the text
/// body (which then rides the resolved envelope like any other body),
/// and the optional HTML part.
#[derive(Debug, Clone)]
struct OutboundContent {
    subject: String,
    body: String,
    html: Option<String>,
    template_source: TemplateSource,
}

/// Resolves the content of one system-sent mail: look up the org's
/// template row for the kind's slug, render it through the typed
/// variable engine, and fall back to the kind's builtin rendering the
/// moment anything in that chain does not hold. One indexed read on an
/// already-cold path; a template that does not exist, a lookup that
/// fails, or a stored text that renders an error must never fail the
/// enqueue — the builtin copy ships in the binary, so the mail still
/// goes out.
///
/// Part-by-part rules when a row IS found: the stored body (a NOT NULL
/// column) always applies; a stored subject applies when present and the
/// builtin subject stands in otherwise (the ledger row needs a subject);
/// a stored HTML part applies when present, and `None` means the org
/// cleared it — no HTML part, not a resurrected builtin one. A render
/// ERROR, though, is a fault in the stored text as a whole, so the whole
/// message falls back to builtin rather than going out half-rendered.
///
/// The HTML part renders with HTML-escaped context values (an email has
/// no DOM and no sanitizer; this is the same escape the builtin
/// renderer applies), the text parts with the plain values.
async fn resolve_outbound_content(
    tx: &mut Tx,
    org_id: Uuid,
    kind: &core_mail::outbound::OutboundKind,
) -> ApiResult<OutboundContent> {
    let builtin = |source| {
        Ok(OutboundContent {
            subject: kind.subject(),
            body: kind.body(),
            html: kind.html(),
            template_source: source,
        })
    };
    let Some(slug) = kind.template_slug() else {
        return builtin(TemplateSource::Builtin);
    };
    let row = match db_templates::find_org_template(&mut **tx, org_id, "email", slug).await {
        Ok(row) => row,
        // A cold-path read error is not worth a lost mail: the fallback
        // copy is the honest next-best outcome, and the event records it.
        Err(_) => return builtin(TemplateSource::Builtin),
    };
    let Some(entry) = row else {
        return builtin(TemplateSource::Builtin);
    };

    let ctx = kind.render_context();
    let render =
        |text: &str, ctx: &tmpl::RenderContext| tmpl::render(TemplateKind::Email, text, ctx);
    // The HTML part inserts user data into markup, so every context
    // value is escaped with the same escape the builtin renderer uses.
    let html_ctx: tmpl::RenderContext = ctx
        .iter()
        .map(|(k, v)| (k.clone(), core_mail::outbound::escape_html(v)))
        .collect();

    let rendered = (|| -> Result<OutboundContent, tmpl::RenderError> {
        let subject = match entry.subject.as_deref() {
            Some(subject) => render(subject, &ctx)?,
            None => kind.subject(),
        };
        let body = render(&entry.body, &ctx)?;
        let html = match entry.html.as_deref() {
            Some(html) => Some(render(html, &html_ctx)?),
            None => None,
        };
        Ok(OutboundContent {
            subject,
            body,
            html,
            template_source: TemplateSource::Stored,
        })
    })();
    match rendered {
        Ok(content) => Ok(content),
        // A stored row that renders an error (an out-of-vocabulary
        // placeholder written outside the write gate, say) must not go
        // out half-rendered: the whole message falls back to builtin.
        Err(_) => builtin(TemplateSource::Builtin),
    }
}

/// Shared outbound enqueue: resolves the from/reply-to identity (org, then
/// the ticket's board when there is one), resolves the greeting and
/// signature for the SENDER, renders the kind, writes the ledger + retry
/// rows, and emits `email.message_recorded` (outcome `queued`). Caller owns
/// the transaction.
///
/// The greeting and signature are the resolved values, not the org's
/// stored text: the board rung and the personal rungs live in
/// `resolve_envelope`, and the two sources land on the ledger row so the
/// delivery log can say which one applied. The same is true of the
/// content itself since migration 0182: the org's stored template row
/// supplies subject/body/HTML when one exists for the kind, and the
/// builtin rendering is the fallback — `template_source` on the ledger
/// row and the event say which copy went out.
pub async fn enqueue_outbound(tx: &mut Tx, req: OutboundEnqueue<'_>) -> ApiResult<()> {
    if req.to_addresses.is_empty() {
        return Ok(());
    }
    let identity = resolve_mail_identity(tx, req.org_id, req.ticket_id, req.mail).await?;
    let envelope =
        resolve_envelope(tx, req.org_id, req.ticket_id, req.signer, &req.overrides).await?;
    let content = resolve_outbound_content(tx, req.org_id, req.kind).await?;
    let body = assemble_body(&envelope, &content.body);
    let message_id = emails::enqueue_outbound(
        tx,
        emails::NewOutbound {
            org_id: req.org_id,
            rfc_message_id: emails::new_outbound_message_id(),
            in_reply_to: req.in_reply_to.map(|r| normalize_message_key(&r)),
            references: req
                .references
                .iter()
                .map(|r| normalize_message_key(r))
                .collect(),
            subject: content.subject,
            from_address: identity.from_address.clone(),
            from_name: identity.from_name.clone(),
            to_addresses: req.to_addresses.clone(),
            body_text: body,
            body_html: content.html,
            ticket_id: req.ticket_id,
            transport: identity.transport_label,
            signature_source: Some(envelope.signature_source.as_str().to_string()),
            greeting_source: Some(envelope.greeting_source.as_str().to_string()),
            template_source: Some(content.template_source.as_str().to_string()),
        },
    )
    .await?;
    emit_event(
        tx,
        req.org_id,
        types::EMAIL_MESSAGE_RECORDED,
        "email_message",
        Some(message_id),
        &json!({
            "message_id": message_id,
            "direction": "outbound",
            "outcome": "queued",
            "ticket_id": req.ticket_id,
            "comment_id": null,
            "signature_source": envelope.signature_source.as_str(),
            "greeting_source": envelope.greeting_source.as_str(),
            "template_source": content.template_source.as_str(),
        }),
    )
    .await?;
    Ok(())
}

/// The two provenance labels a caller-rendered message carries. The caller
/// already rendered the blocks INTO the body with the branded wrapper, so
/// this function must not assemble anything again — it only records which
/// rung supplied each block, because the wrapper path is still a message
/// that went out under someone's name.
#[derive(Debug, Clone, Default)]
pub struct RenderedSources {
    pub greeting: Option<String>,
    pub signature: Option<String>,
}

impl RenderedSources {
    /// From a resolved envelope — the shape every wrapper path has.
    pub fn of(envelope: &ResolvedEnvelope) -> Self {
        Self {
            greeting: Some(envelope.greeting_source.as_str().to_string()),
            signature: Some(envelope.signature_source.as_str().to_string()),
        }
    }

    /// The honest "not recorded" state, for a render path that resolves no
    /// envelope. It is deliberately not a default: a new caller has to say
    /// so, rather than inherit a claim of provenance it never made.
    pub fn unrecorded() -> Self {
        Self::default()
    }
}

/// Enqueues one caller-rendered message (admin probe, digest, notification
/// fan-out) with the org/board identity applied. Returns the ledger message
/// id so callers can point at the delivery ledger.
#[allow(clippy::too_many_arguments)]
pub async fn enqueue_rendered_outbound(
    tx: &mut Tx,
    mail: &MailStack,
    org_id: Uuid,
    to: &str,
    subject: &str,
    body: &str,
    ticket_id: Option<Uuid>,
    sources: RenderedSources,
) -> ApiResult<Uuid> {
    enqueue_rendered_outbound_with_id(
        tx,
        mail,
        org_id,
        to,
        subject,
        body,
        ticket_id,
        sources,
        emails::new_outbound_message_id(),
    )
    .await
    .map(|(id, _)| id)
}

#[allow(clippy::too_many_arguments)]
pub async fn enqueue_rendered_outbound_with_id(
    tx: &mut Tx,
    mail: &MailStack,
    org_id: Uuid,
    to: &str,
    subject: &str,
    body: &str,
    ticket_id: Option<Uuid>,
    sources: RenderedSources,
    rfc_message_id: String,
) -> ApiResult<(Uuid, bool)> {
    let identity = resolve_mail_identity(tx, org_id, ticket_id, mail).await?;
    let (message_id, created) = emails::enqueue_outbound_idempotent(
        tx,
        emails::NewOutbound {
            org_id,
            rfc_message_id,
            in_reply_to: None,
            references: vec![],
            subject: subject.to_string(),
            from_address: identity.from_address.clone(),
            from_name: identity.from_name.clone(),
            to_addresses: vec![to.to_string()],
            body_text: body.to_string(),
            body_html: None,
            ticket_id,
            transport: identity.transport_label,
            signature_source: sources.signature,
            greeting_source: sources.greeting,
            // Caller-rendered: no system template applied to this copy.
            template_source: None,
        },
    )
    .await?;
    if created {
        emit_event(
            tx,
            org_id,
            types::EMAIL_MESSAGE_RECORDED,
            "email_message",
            Some(message_id),
            &json!({
                "message_id": message_id,
                "direction": "outbound",
                "outcome": "queued",
                "ticket_id": ticket_id,
                "comment_id": null,
            }),
        )
        .await?;
    }
    Ok((message_id, created))
}

/// Outbox insert for non-OrgTx contexts (the webhook pipeline). OrgTx's
/// `emit` remains the request-path helper.
pub async fn emit_event(
    tx: &mut Tx,
    org_id: Uuid,
    event_type: &str,
    entity: &str,
    entity_id: Option<Uuid>,
    payload: &serde_json::Value,
) -> ApiResult<()> {
    core_db::outbox::insert(
        tx,
        Uuid::now_v7(),
        org_id,
        event_type,
        entity,
        entity_id.as_ref().map(Uuid::to_string).as_deref(),
        payload,
    )
    .await?;
    Ok(())
}

/// JSON response body for the webhook endpoint.
#[must_use]
pub fn inbound_response(status: InboundStatus) -> serde_json::Value {
    json!({ "status": status.as_str(), "received_at": Utc::now() })
}

// --- Wave 55: the triage surface -------------------------------------------
//
// A held message is visible here and nowhere else: it has no `ticket_id`, so
// the ticket timeline, the portal read and attachment visibility cannot see
// it. Two routes, the shape the quarantine queue and the approval queue
// already use — an admin permission, a required typed outcome, and an audit
// row carrying the actor and the reason.
//
// The group is mounted by one line in `routes/mod.rs`, inside the protected
// chain and beside the other `.merge(...)` calls, so it inherits the auth
// and org-binding layers rather than re-declaring them.

/// One held message as the triage queue renders it.
#[derive(Debug, serde::Serialize, utoipa::ToSchema)]
pub struct HeldMessageView {
    #[schema(value_type = uuid::Uuid)]
    pub id: Uuid,
    pub rfc_message_id: String,
    pub from_address: String,
    pub from_name: Option<String>,
    pub subject: Option<String>,
    /// The message body as it would appear in the ticket's comment.
    pub body_text: Option<String>,
    /// Why it is held: `sender_not_participant` today.
    pub reason: Option<String>,
    /// The ticket routing resolved. Accepting without naming a ticket uses it.
    #[schema(value_type = Option<uuid::Uuid>)]
    pub candidate_ticket_id: Option<Uuid>,
    /// The engine's proposal, present under `shadow` and `autonomous`.
    pub proposal: Option<serde_json::Value>,
    pub created_at: chrono::DateTime<Utc>,
}

#[derive(Debug, serde::Serialize, utoipa::ToSchema)]
pub struct HeldMessagesView {
    /// The org's level, so the queue can say why these messages are waiting.
    pub level: String,
    pub holds: Vec<HeldMessageView>,
}

impl HeldMessageView {
    fn from_row(row: emails::HeldMessage) -> Self {
        Self {
            id: row.id,
            rfc_message_id: row.rfc_message_id,
            from_address: row.from_address,
            from_name: row.from_name,
            subject: row.subject,
            body_text: row.body_text,
            reason: row.sender_binding_reason,
            candidate_ticket_id: row.sender_binding_candidate_ticket_id,
            proposal: row.sender_binding_proposal,
            created_at: row.created_at,
        }
    }
}

#[derive(Debug, serde::Deserialize, utoipa::IntoParams)]
pub struct HeldQuery {
    /// Defaults to 50, capped at 200.
    pub limit: Option<i64>,
}

#[derive(Debug, serde::Deserialize, utoipa::ToSchema)]
pub struct DecideHeldRequest {
    /// `accept` threads a client-visible comment on the ticket; `refuse`
    /// leaves the message off every ticket.
    pub decision: String,
    /// Required for `accept` unless routing already resolved a ticket.
    #[schema(value_type = Option<uuid::Uuid>)]
    pub ticket_id: Option<Uuid>,
    /// Recorded with the decision in place of the hold reason.
    pub reason: Option<String>,
}

#[derive(Debug, serde::Serialize, utoipa::ToSchema)]
pub struct DecideHeldResponse {
    #[schema(value_type = uuid::Uuid)]
    pub message_id: Uuid,
    /// `accepted` | `refused`.
    pub decision: String,
    #[schema(value_type = Option<uuid::Uuid>)]
    pub ticket_id: Option<Uuid>,
    #[schema(value_type = Option<uuid::Uuid>)]
    pub comment_id: Option<Uuid>,
}

/// Longest decision reason accepted — parity with the quarantine release.
const MAX_DECISION_REASON_CHARS: usize = 500;

fn require_email_admin(
    principal: &core_domain::entities::Principal,
    action: core_domain::policy::Action,
) -> ApiResult<()> {
    crate::auth::middleware::require_permission(
        principal,
        core_domain::policy::Permission::Matrix {
            module: core_domain::policy::Module::Admin,
            action,
        },
    )
}

/// Builds the triage route group for one API generation. Merged into the
/// protected chain by `routes/mod.rs`.
pub fn routes(gen: crate::routes::ApiGeneration) -> axum::Router<AppState> {
    use axum::routing::{get, post};
    let base = gen.base();
    axum::Router::new()
        .route(
            &format!("{base}/email/inbound-holds"),
            get(list_inbound_holds),
        )
        .route(
            &format!("{base}/email/inbound-holds/{{id}}/decide"),
            post(decide_inbound_hold),
        )
}

/// GET /api/email/inbound-holds — messages waiting for a decision, newest
/// first, with the reason each is held and the engine's proposal when the org
/// runs shadow or autonomous.
#[utoipa::path(operation_id = "email_inbound_holds_list", get,
    path = "/api/email/inbound-holds", tag = "email",
    security(("bearer" = [])), params(HeldQuery),
    responses((status = 200, body = HeldMessagesView), (status = 403)))]
pub async fn list_inbound_holds(
    axum::extract::State(state): axum::extract::State<AppState>,
    extensions: axum::http::Extensions,
    axum::extract::Query(query): axum::extract::Query<HeldQuery>,
) -> ApiResult<axum::Json<HeldMessagesView>> {
    let authed = crate::auth::middleware::authed::<crate::auth::AuthedUser>(&extensions)?;
    require_email_admin(&authed.principal, core_domain::policy::Action::View)?;
    let org_id = authed.principal.user.org_id;
    let limit = query.limit.unwrap_or(50).clamp(1, 200);
    let mut tx = state.pool.begin().await.map_err(ApiError::from)?;
    core_db::set_org_and_user(&mut tx, org_id, authed.principal.user.id)
        .await
        .map_err(ApiError::from)?;
    let level = sender_binding_level(&mut tx, org_id).await?;
    let holds = emails::list_held(&mut *tx, org_id, limit).await?;
    tx.commit().await.map_err(ApiError::from)?;
    Ok(axum::Json(HeldMessagesView {
        level: level.as_str().to_string(),
        holds: holds.into_iter().map(HeldMessageView::from_row).collect(),
    }))
}

/// POST /api/email/inbound-holds/{id}/decide — the person's decision on one
/// held message. `accept` threads it onto the ticket and leaves a
/// client-visible comment; `refuse` records the refusal. Both write the
/// decision columns, an audit row naming the person, and
/// `email.sender_binding_decided`. A message that is no longer held answers a
/// typed 409, so a decision cannot thread twice.
#[utoipa::path(operation_id = "email_inbound_hold_decide", post,
    path = "/api/email/inbound-holds/{id}/decide", tag = "email",
    security(("bearer" = [])),
    params(("id" = Uuid, Path, description = "Ledger message id")),
    request_body = DecideHeldRequest,
    responses((status = 200, body = DecideHeldResponse),
              (status = 403),
              (status = 404, description = "no such message in this org"),
              (status = 409, description = "already decided"),
              (status = 422, description = "unknown decision, no ticket to attach to, or a reason over the cap")))]
pub async fn decide_inbound_hold(
    axum::extract::State(state): axum::extract::State<AppState>,
    extensions: axum::http::Extensions,
    axum::extract::Path(message_id): axum::extract::Path<Uuid>,
    axum::Json(req): axum::Json<DecideHeldRequest>,
) -> ApiResult<axum::Json<DecideHeldResponse>> {
    let authed = crate::auth::middleware::authed::<crate::auth::AuthedUser>(&extensions)?;
    require_email_admin(&authed.principal, core_domain::policy::Action::Edit)?;
    let org_id = authed.principal.user.org_id;
    let user_id = authed.principal.user.id;

    let accept = match req.decision.trim().to_ascii_lowercase().as_str() {
        "accept" => true,
        "refuse" => false,
        other => {
            return Err(ApiError::Validation(format!(
                "decision must be 'accept' or 'refuse', got '{other}'"
            )))
        }
    };
    let reason = match req.reason.as_deref().map(str::trim) {
        Some(text) if !text.is_empty() => {
            if text.chars().count() > MAX_DECISION_REASON_CHARS {
                return Err(ApiError::Validation(format!(
                    "reason must be {MAX_DECISION_REASON_CHARS} characters or fewer"
                )));
            }
            Some(text.to_string())
        }
        _ => None,
    };

    let outcome = crate::org_tx::with_org_tx(&state, org_id, user_id, |mut ctx| async move {
        let level = sender_binding_level(&mut ctx.tx, org_id).await?;
        let row = emails::get_binding_message(&mut *ctx.tx, org_id, message_id).await?;
        if row.sender_binding != SenderBindingState::Held.as_str() {
            return Err(ApiError::Conflict(format!(
                "this message was already decided ({})",
                row.sender_binding
            )));
        }
        let proposal = row.sender_binding_proposal.clone();

        if accept {
            let ticket_id = req
                .ticket_id
                .or(row.sender_binding_candidate_ticket_id)
                .ok_or_else(|| {
                    ApiError::Validation(
                        "ticket_id is required: routing resolved no ticket for this message".into(),
                    )
                })?;
            // The ticket must exist inside THIS org before anything is
            // written onto it — the same check the catch-all route makes.
            core_db::tickets::get_ticket(&mut *ctx.tx, org_id, ticket_id)
                .await
                .map_err(|_| ApiError::Validation("ticket_id not found in org".into()))?;
            let decision = BindingDecision {
                state: SenderBindingState::Accepted,
                source: SenderBindingDecisionSource::Human,
                decided_by: Some(user_id),
                reason,
                level,
            };
            let comment_id = thread_message(
                &mut ctx.tx,
                Threading {
                    org_id,
                    message_id,
                    rfc_message_id: &row.rfc_message_id,
                    ticket_id,
                    body_text: row.body_text.as_deref(),
                    decision: Some(decision),
                    proposal: proposal.as_ref(),
                },
            )
            .await?;
            Ok((
                ctx,
                DecideHeldResponse {
                    message_id,
                    decision: SenderBindingState::Accepted.as_str().to_string(),
                    ticket_id: Some(ticket_id),
                    comment_id: Some(comment_id),
                },
            ))
        } else {
            let decision = BindingDecision {
                state: SenderBindingState::Refused,
                source: SenderBindingDecisionSource::Human,
                decided_by: Some(user_id),
                reason,
                level,
            };
            record_binding_decision(
                &mut ctx.tx,
                org_id,
                message_id,
                &row.rfc_message_id,
                None,
                None,
                &decision,
                proposal.as_ref(),
            )
            .await?;
            Ok((
                ctx,
                DecideHeldResponse {
                    message_id,
                    decision: SenderBindingState::Refused.as_str().to_string(),
                    ticket_id: None,
                    comment_id: None,
                },
            ))
        }
    })
    .await?;
    Ok(axum::Json(outcome))
}
