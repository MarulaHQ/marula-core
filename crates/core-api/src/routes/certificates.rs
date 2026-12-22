//! Transport certificate lifecycle visibility and the tenant-scoped control
//! plane seam.
//!
//! Two read surfaces return the SAME redacted view of the deployment's core-tls
//! lifecycle state: the owner/admin settings surface
//! (`GET /api/v1/settings/certificates`) and the tenant-scoped seam
//! (`GET /api/v1/orgs/{org_id}/certificates`). Two matching action surfaces
//! (`POST .../actions`) accept lifecycle requests.
//!
//! DESIGN
//!   * `core_tls::lifecycle::status` owns certificate parsing, verification,
//!     expiry and SAN-drift detection. This module maps that contract onto a
//!     safe wire view and never re-parses certificates.
//!   * Private key bytes are never read into the response. The view omits the
//!     leaf `cert_path`/`key_path` fields and scrubs the configured TLS
//!     directory plus any PEM block or `PRIVATE KEY` marker from error text.
//!   * Local issuer actions (`renew`, leaf `rotate`, staged CA rollover
//!     `stage`/`commit`) run through core-tls when the deployment owns the CA
//!     (`MARULA_TLS_ISSUER=local`, the default when a status directory is
//!     configured). A deployment with an external/KMS issuer keeps the seam
//!     read-only and refuses actions with a clear issuer-not-owned conflict.
//!   * `apply`, `backup` and `restore` are recorded requests with a guided
//!     host command: the API cannot reach compose or a host passphrase, and it
//!     must never receive key material.
//!   * Every action is idempotent when the caller supplies an idempotency key
//!     (header `Idempotency-Key` or body `idempotency_key`), using the shared
//!     instant-first claim/record substrate, and writes an audit row.
//!
//! AUTHZ
//!   * Human owner/admin: Admin matrix (`is_owner_or_admin`), matching the
//!     self-host services surface. A custom role or service account must hold
//!     the explicit `certificates:read` / `certificates:manage` grant.
//!   * A path org that is not the caller's own org is a 404, identical to "no
//!     such org", so a cross-tenant probe learns nothing.
//!   * No unauthenticated or public route exists.

use crate::auth::middleware::{authed, require_permission};
use crate::auth::AuthedUser;
use crate::config::{Config, TlsIssuerMode};
use crate::error::{ApiError, ApiResult};
use crate::instant::{
    self, ClaimSpec, InstantClaim, MutationMeta, ProvenanceContext, RecordSpec, SeqSpec,
};
use crate::org_tx::with_org_tx;
use crate::state::AppState;
use axum::{
    extract::{Path, State},
    http::{Extensions, HeaderMap},
    Json,
};
use chrono::Utc;
use core_domain::entities::{Actor, AuditEvent};
use core_domain::policy::Permission;
use core_tls::lifecycle::{
    ApplyAction, ApplyContract, LiveProof, Severity, Status as LifecycleStatus,
};
use serde::{Deserialize, Serialize};
use std::path::{Path as FsPath, PathBuf};
use utoipa::ToSchema;
use uuid::Uuid;

/// The operator guide for the transport TLS lifecycle.
const TLS_DOCS_URL: &str = "https://getmarula.com/docs/psa/v0.2/how-to/tls-lifecycle.html";
/// Entity family for the instant-first action trail and idempotency claims.
const ACTION_ENTITY: &str = "certificate_lifecycle_action";
/// Maximum accepted renewal window / rollover overlap, in days.
const MAX_DAYS: i64 = 365;

// --- wire shapes -------------------------------------------------------------

/// One lifecycle operation a caller can request.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum CertificateActionKind {
    Renew,
    Rotate,
    Apply,
    StageCaRollover,
    CommitCaRollover,
    Backup,
    Restore,
}

impl CertificateActionKind {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Renew => "renew",
            Self::Rotate => "rotate",
            Self::Apply => "apply",
            Self::StageCaRollover => "stage_ca_rollover",
            Self::CommitCaRollover => "commit_ca_rollover",
            Self::Backup => "backup",
            Self::Restore => "restore",
        }
    }
}

/// Whether the deployment owns the issuer or delegates key custody.
#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct CertificateIssuerView {
    /// `local`, `external`, or `not_configured`.
    pub mode: String,
    /// True when core-tls owns the CA in this deployment's status directory.
    pub managed_locally: bool,
    /// True when local lifecycle actions may run.
    pub actions_enabled: bool,
    /// Why actions are refused, when they are.
    pub refusal_reason: Option<String>,
}

/// The active root CA's public status.
#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct CertificateAuthorityView {
    pub present: bool,
    pub fingerprint_sha256: Option<String>,
    pub subject: Option<String>,
    pub not_before: Option<String>,
    pub not_after: Option<String>,
    pub days_remaining: Option<i64>,
    pub expired: bool,
    pub not_yet_valid: bool,
    pub key_matches_cert: bool,
    pub previous_fingerprints: Vec<String>,
    /// `ok`, `warning`, or `failure`.
    pub severity: String,
    pub error: Option<String>,
}

/// Whether `bundle.crt` carries the public roots followed by the internal CA.
#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct CertificateBundleView {
    pub present: bool,
    pub ok: bool,
    pub carries_ca: bool,
    pub carries_previous_ca: bool,
    pub error: Option<String>,
}

/// One leaf certificate's public status plus the affected link.
#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct CertificateLeafView {
    pub service: String,
    /// Human-readable name of the link this leaf protects.
    pub affected_link: String,
    /// The compose/dial endpoint this leaf is proven on, when the apply
    /// contract names one.
    pub endpoint: Option<String>,
    /// How the running service loads a new leaf: `reload`, `restart`,
    /// `pending`, or `none`.
    pub apply_action: String,
    /// The compose service that loads the leaf, when it differs from `service`.
    pub apply_service: Option<String>,
    /// The one-shot that copies the leaf into the service volume, when any.
    pub copy_oneshot: Option<String>,
    pub present: bool,
    pub key_present: bool,
    pub key_matches_cert: bool,
    pub subject: Option<String>,
    pub dns_names: Vec<String>,
    pub expected_dns_names: Vec<String>,
    pub missing_dns_names: Vec<String>,
    pub extra_dns_names: Vec<String>,
    pub drift: bool,
    pub not_before: Option<String>,
    pub not_after: Option<String>,
    pub days_remaining: Option<i64>,
    pub expired: bool,
    pub not_yet_valid: bool,
    pub verifies_against_ca: bool,
    pub fingerprint_sha256: Option<String>,
    /// `ok`, `warning`, or `failure`.
    pub severity: String,
    pub error: Option<String>,
    /// Recommended next step for this leaf: `none`, `renew`,
    /// `stage_ca_rollover`, or `init`.
    pub recommended_action: String,
}

/// Staged or committed CA rollover metadata.
#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct CertificateRolloverView {
    pub state: String,
    pub old_fingerprint: Option<String>,
    pub new_fingerprint: Option<String>,
    pub staged_at: Option<String>,
    pub commit_after: Option<String>,
    pub committed_at: Option<String>,
    pub due: bool,
}

/// The installed renewal schedule, as the installer recorded it.
#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct CertificateScheduleView {
    pub schedule: String,
    pub runner: String,
    pub command: String,
}

/// The last renewal result.
#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct CertificateRenewalView {
    pub last_run: String,
    pub result: String,
    pub summary: String,
    pub renewed: bool,
    pub ca_committed: bool,
}

/// Whether the running services have loaded the active generation.
#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct CertificateApplyStateView {
    pub active_generation: Option<String>,
    pub services_applied_generation: Option<String>,
    /// True when the services have applied the active generation (or neither
    /// exists yet).
    pub applied: bool,
    /// True when a generation was published and the services have recorded an
    /// older applied generation.
    pub pending_apply: bool,
}

/// Plain-language next step derived from the lifecycle status.
#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct CertificateRecommendedAction {
    /// `none`, `init`, `renew`, `rotate`, `apply`, `stage_ca_rollover`,
    /// `commit_ca_rollover`, `configure_status`, or `investigate`.
    pub action: String,
    pub summary: String,
    /// Guided operator command using `$TLS_DIR`, when one applies.
    pub command: Option<String>,
}

/// The redacted certificate lifecycle status for one deployment.
#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct CertificateLifecycleView {
    pub org_id: Uuid,
    /// RFC 3339 timestamp when this view was read.
    pub generated_at: String,
    /// `healthy`, `warning`, `failure`, or `not_configured`.
    pub state: String,
    pub ok: bool,
    pub has_warnings: bool,
    pub issuer: CertificateIssuerView,
    pub ca: CertificateAuthorityView,
    pub bundle: CertificateBundleView,
    pub leaves: Vec<CertificateLeafView>,
    pub rollover: CertificateRolloverView,
    pub schedule: Option<CertificateScheduleView>,
    pub last_renewal: Option<CertificateRenewalView>,
    pub last_apply: CertificateApplyStateView,
    /// Redacted problem descriptions; never key material or host paths.
    pub problems: Vec<String>,
    pub recommended_action: CertificateRecommendedAction,
    pub docs_url: String,
}

/// A lifecycle action request. Unknown extra fields are ignored; callers must
/// never send passphrases or key bytes — backup and restore only record a
/// request and return the guided host command.
#[derive(Debug, Clone, Deserialize, ToSchema)]
pub struct CertificateActionRequest {
    pub action: CertificateActionKind,
    /// Renewal window for `renew`; defaults to the core-tls 30-day window.
    #[serde(default)]
    pub within_days: Option<i64>,
    /// Dual-trust overlap for `stage_ca_rollover`; defaults to the core-tls
    /// 7-day overlap.
    #[serde(default)]
    pub overlap_days: Option<i64>,
    /// Force the rollover commit before the overlap elapses, for
    /// `commit_ca_rollover` only.
    #[serde(default)]
    pub force: Option<bool>,
    /// Idempotency key; the `Idempotency-Key` header wins when both are sent.
    #[serde(default)]
    pub idempotency_key: Option<String>,
}

/// The result of a lifecycle action request.
#[derive(Debug, Serialize, Deserialize, ToSchema)]
pub struct CertificateActionResponse {
    pub org_id: Uuid,
    pub action: CertificateActionKind,
    /// `completed` when core-tls performed the local operation, or
    /// `requested` when the action requires the host runner (apply, backup,
    /// restore).
    pub status: String,
    pub accepted: bool,
    pub summary: String,
    /// Guided host command when the action is a request rather than a local
    /// execution.
    pub command: Option<String>,
    pub generation: Option<String>,
    pub renewed: Option<bool>,
    #[serde(default)]
    pub reasons: Vec<String>,
    #[serde(default)]
    pub leaves: Vec<String>,
    pub ca_committed: bool,
    /// Present when the request carried an idempotency key.
    #[serde(default)]
    pub mutation: Option<MutationMeta>,
}

// --- authorization -----------------------------------------------------------

fn require_certificate_read(authed: &AuthedUser, org_id: Uuid) -> ApiResult<()> {
    if authed.via_api_key {
        require_permission(&authed.principal, Permission::ViewCertificateLifecycle)?;
    } else if !authed.principal.is_owner_or_admin() {
        return Err(ApiError::Forbidden(
            "certificate lifecycle status is limited to org owners and admins".into(),
        ));
    }
    if authed.principal.user.org_id != org_id {
        return Err(ApiError::NotFound);
    }
    Ok(())
}

fn require_certificate_manage(authed: &AuthedUser, org_id: Uuid) -> ApiResult<()> {
    if authed.via_api_key {
        require_permission(&authed.principal, Permission::ManageCertificateLifecycle)?;
    } else if !authed.principal.is_owner_or_admin() {
        return Err(ApiError::Forbidden(
            "certificate lifecycle actions are limited to org owners and admins".into(),
        ));
    }
    if authed.principal.user.org_id != org_id {
        return Err(ApiError::NotFound);
    }
    Ok(())
}

// --- redaction + mapping -----------------------------------------------------

fn severity_word(severity: Severity) -> &'static str {
    match severity {
        Severity::Ok => "ok",
        Severity::Warning => "warning",
        Severity::Failure => "failure",
    }
}

/// Removes the configured TLS directory and any PEM block / private-key
/// marker from operator-facing text. Status errors never carry key bytes, and
/// this keeps a future error path from leaking them into a response.
fn redact_text(text: &str, dir: Option<&FsPath>) -> String {
    let mut out = text.to_string();
    if let Some(dir) = dir {
        let raw = dir.display().to_string();
        if !raw.is_empty() {
            out = out.replace(&raw, "$TLS_DIR");
        }
    }
    strip_pem_material(&out)
}

fn strip_pem_material(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut in_block = false;
    for line in text.split_inclusive('\n') {
        let trimmed = line.trim_start();
        if trimmed.starts_with("-----BEGIN ") {
            in_block = true;
            out.push_str("[redacted]\n");
            continue;
        }
        if in_block {
            if trimmed.starts_with("-----END ") {
                in_block = false;
            }
            continue;
        }
        if line.contains("PRIVATE KEY") {
            out.push_str("[redacted]\n");
            continue;
        }
        out.push_str(line);
    }
    out
}

fn link_label(service: &str) -> &'static str {
    match service {
        "postgres" => "PostgreSQL",
        "pgbouncer" => "PgBouncer",
        "redis" => "Valkey",
        "garage" => "Garage S3",
        "smtp" => "SMTP relay",
        "otel-collector" => "OTel collector",
        "core-api" => "Core API internal seam",
        "worker" => "Worker internal seam",
        "ollama" => "Ollama internal seam",
        _ => "Transport service",
    }
}

fn contract_for(service: &str) -> Option<&'static ApplyContract> {
    core_tls::lifecycle::APPLY_CONTRACT
        .iter()
        .find(|entry| entry.leaf == service)
}

fn apply_action_word(action: ApplyAction) -> &'static str {
    match action {
        ApplyAction::Reload => "reload",
        ApplyAction::Restart => "restart",
        ApplyAction::Pending(_) => "pending",
    }
}

fn endpoint_of(contract: &ApplyContract) -> Option<String> {
    contract
        .proof
        .map(|LiveProof::CertificateFingerprint { connect, .. }| connect.to_string())
}

fn issuer_view(config: &Config) -> CertificateIssuerView {
    if config.tls_status_dir.is_none() {
        return CertificateIssuerView {
            mode: "not_configured".into(),
            managed_locally: false,
            actions_enabled: false,
            refusal_reason: Some(
                "this deployment has no local certificate status directory configured; set MARULA_TLS_STATUS_DIR to report certificate health".into(),
            ),
        };
    }
    match config.tls_issuer_mode {
        TlsIssuerMode::Local => CertificateIssuerView {
            mode: "local".into(),
            managed_locally: true,
            actions_enabled: true,
            refusal_reason: None,
        },
        TlsIssuerMode::External => CertificateIssuerView {
            mode: "external".into(),
            managed_locally: false,
            actions_enabled: false,
            refusal_reason: Some(
                "this deployment's transport certificates are issued externally or by a KMS; the management plane owns the issuer, so local lifecycle actions are refused".into(),
            ),
        },
    }
}

fn empty_ca(severity: &str, error: Option<String>) -> CertificateAuthorityView {
    CertificateAuthorityView {
        present: false,
        fingerprint_sha256: None,
        subject: None,
        not_before: None,
        not_after: None,
        days_remaining: None,
        expired: false,
        not_yet_valid: false,
        key_matches_cert: false,
        previous_fingerprints: Vec::new(),
        severity: severity.into(),
        error,
    }
}

fn empty_bundle() -> CertificateBundleView {
    CertificateBundleView {
        present: false,
        ok: false,
        carries_ca: false,
        carries_previous_ca: false,
        error: None,
    }
}

fn empty_rollover() -> CertificateRolloverView {
    CertificateRolloverView {
        state: "none".into(),
        old_fingerprint: None,
        new_fingerprint: None,
        staged_at: None,
        commit_after: None,
        committed_at: None,
        due: false,
    }
}

fn view_not_configured(org_id: Uuid, config: &Config) -> CertificateLifecycleView {
    CertificateLifecycleView {
        org_id,
        generated_at: Utc::now().to_rfc3339(),
        state: "not_configured".into(),
        ok: true,
        has_warnings: false,
        issuer: issuer_view(config),
        ca: empty_ca("ok", None),
        bundle: empty_bundle(),
        leaves: Vec::new(),
        rollover: empty_rollover(),
        schedule: None,
        last_renewal: None,
        last_apply: CertificateApplyStateView {
            active_generation: None,
            services_applied_generation: None,
            applied: true,
            pending_apply: false,
        },
        problems: Vec::new(),
        recommended_action: CertificateRecommendedAction {
            action: "configure_status".into(),
            summary: "Point MARULA_TLS_STATUS_DIR at this deployment's transport TLS directory to report certificate health.".into(),
            command: None,
        },
        docs_url: TLS_DOCS_URL.into(),
    }
}

fn ca_severity(status: &LifecycleStatus) -> &'static str {
    if !status.ca.present
        || !status.ca.key_matches_cert
        || status.ca.expired
        || status.ca.not_yet_valid
        || status.ca.error.is_some()
    {
        "failure"
    } else if status
        .ca
        .days_remaining
        .is_some_and(|days| days <= core_tls::cert::DEFAULT_RENEW_WITHIN_DAYS)
    {
        "warning"
    } else {
        "ok"
    }
}

fn leaf_recommended_action(severity: Severity, ca_present: bool, ca_usable: bool) -> &'static str {
    match severity {
        Severity::Ok => "none",
        Severity::Warning => "renew",
        Severity::Failure => {
            if !ca_present {
                "init"
            } else if !ca_usable {
                "stage_ca_rollover"
            } else {
                "renew"
            }
        }
    }
}

fn recommended_action(
    status: &LifecycleStatus,
    pending_apply: bool,
) -> CertificateRecommendedAction {
    let ca_usable = status.ca.present
        && status.ca.key_matches_cert
        && !status.ca.expired
        && !status.ca.not_yet_valid;
    if !status.ca.present {
        return CertificateRecommendedAction {
            action: "init".into(),
            summary: "The internal root CA is missing. Create it before serving transport TLS."
                .into(),
            command: Some("marula tls init --dir \"$TLS_DIR\"".into()),
        };
    }
    if !ca_usable {
        return CertificateRecommendedAction {
            action: "stage_ca_rollover".into(),
            summary: "The internal root CA is expired or does not match its key. Stage a dual-trust rollover with a new root.".into(),
            command: Some("marula tls ca rotate --stage --dir \"$TLS_DIR\"".into()),
        };
    }
    if status.rollover.state == "staged" && status.rollover.due {
        return CertificateRecommendedAction {
            action: "commit_ca_rollover".into(),
            summary: "The staged root rollover overlap has elapsed. Commit the rollover to retire the old root.".into(),
            command: Some("marula tls ca rotate --commit --dir \"$TLS_DIR\"".into()),
        };
    }
    if !status.ok || status.has_warnings {
        return CertificateRecommendedAction {
            action: "renew".into(),
            summary: if status.ok {
                "One or more certificates are inside the renewal window. Renew the leaves from the existing root.".into()
            } else {
                "One or more certificate checks failed. Renew the leaves from the existing root, or follow the problem list.".into()
            },
            command: Some(format!(
                "marula tls renew --dir \"$TLS_DIR\" --within {}",
                core_tls::cert::DEFAULT_RENEW_WITHIN_DAYS
            )),
        };
    }
    if pending_apply {
        return CertificateRecommendedAction {
            action: "apply".into(),
            summary: "A new certificate generation is published but the running services still load an older one. Apply the current generation.".into(),
            command: Some(apply_command()),
        };
    }
    CertificateRecommendedAction {
        action: "none".into(),
        summary:
            "Every certificate verifies, matches its SAN inventory and has time before expiry."
                .into(),
        command: None,
    }
}

fn apply_command() -> String {
    "marula tls renew --dir \"$TLS_DIR\" --apply --env-file \"$INSTALL/marula.env\" --compose-file deploy/docker-compose.yml --project marula".into()
}

fn backup_command() -> String {
    "MARULA_TLS_BACKUP_PASSPHRASE=... marula tls backup --dir \"$TLS_DIR\" --out ca-backup.json"
        .into()
}

fn restore_command() -> String {
    "MARULA_TLS_BACKUP_PASSPHRASE=... marula tls restore --dir \"$TLS_DIR\" --input ca-backup.json"
        .into()
}

fn view_from_status(
    org_id: Uuid,
    config: &Config,
    status: &LifecycleStatus,
    active_generation: Option<String>,
    services_applied_generation: Option<String>,
) -> CertificateLifecycleView {
    let dir = config.tls_status_dir.as_deref();
    let scrub = |text: &str| redact_text(text, dir);

    let rollover_due = status.rollover.state == "staged" && status.rollover.due;
    let has_warnings = status.has_warnings || rollover_due;
    let state = if !status.ok {
        "failure"
    } else if has_warnings {
        "warning"
    } else {
        "healthy"
    };
    let pending_apply = matches!(
        (&active_generation, &services_applied_generation),
        (Some(active), Some(applied)) if active != applied
    );
    let applied = active_generation.is_some() && active_generation == services_applied_generation;
    let ca_ok = status.ca.present
        && status.ca.key_matches_cert
        && !status.ca.expired
        && !status.ca.not_yet_valid;

    let leaves = status
        .leaves
        .iter()
        .map(|leaf| {
            let contract = contract_for(&leaf.service);
            let endpoint = contract.and_then(endpoint_of);
            let label = link_label(&leaf.service);
            let affected_link = match &endpoint {
                Some(endpoint) => format!("{label} ({endpoint})"),
                None => label.to_string(),
            };
            CertificateLeafView {
                service: leaf.service.clone(),
                affected_link,
                endpoint,
                apply_action: contract
                    .map(|entry| apply_action_word(entry.action).to_string())
                    .unwrap_or_else(|| "none".to_string()),
                apply_service: contract.map(|entry| entry.action_service.to_string()),
                copy_oneshot: contract.and_then(|entry| entry.copy_oneshot.map(str::to_string)),
                present: leaf.present,
                key_present: leaf.key_present,
                key_matches_cert: leaf.key_matches_cert,
                subject: leaf.subject.clone(),
                dns_names: leaf.dns_names.clone(),
                expected_dns_names: leaf.expected_dns_names.clone(),
                missing_dns_names: leaf.missing_dns_names.clone(),
                extra_dns_names: leaf.extra_dns_names.clone(),
                drift: leaf.drift,
                not_before: leaf.not_before.clone(),
                not_after: leaf.not_after.clone(),
                days_remaining: leaf.days_remaining,
                expired: leaf.expired,
                not_yet_valid: leaf.not_yet_valid,
                verifies_against_ca: leaf.verifies_against_ca,
                fingerprint_sha256: leaf.fingerprint_sha256.clone(),
                severity: severity_word(leaf.severity).into(),
                error: leaf.error.as_deref().map(scrub),
                recommended_action: leaf_recommended_action(
                    leaf.severity,
                    status.ca.present,
                    ca_ok,
                )
                .into(),
            }
        })
        .collect();

    let recommended = recommended_action(status, pending_apply);
    let recommended = CertificateRecommendedAction {
        action: recommended.action,
        summary: scrub(&recommended.summary),
        command: recommended.command.map(|command| scrub(&command)),
    };

    CertificateLifecycleView {
        org_id,
        generated_at: Utc::now().to_rfc3339(),
        state: state.into(),
        ok: status.ok,
        has_warnings,
        issuer: issuer_view(config),
        ca: CertificateAuthorityView {
            present: status.ca.present,
            fingerprint_sha256: status.ca.fingerprint_sha256.clone(),
            subject: status.ca.subject.clone(),
            not_before: status.ca.not_before.clone(),
            not_after: status.ca.not_after.clone(),
            days_remaining: status.ca.days_remaining,
            expired: status.ca.expired,
            not_yet_valid: status.ca.not_yet_valid,
            key_matches_cert: status.ca.key_matches_cert,
            previous_fingerprints: status.ca.previous_fingerprints.clone(),
            severity: ca_severity(status).into(),
            error: status.ca.error.as_deref().map(scrub),
        },
        bundle: CertificateBundleView {
            present: status.bundle.present,
            ok: status.bundle.ok,
            carries_ca: status.bundle.carries_ca,
            carries_previous_ca: status.bundle.carries_previous_ca,
            error: status.bundle.error.as_deref().map(scrub),
        },
        leaves,
        rollover: CertificateRolloverView {
            state: status.rollover.state.clone(),
            old_fingerprint: status.rollover.old_fingerprint.clone(),
            new_fingerprint: status.rollover.new_fingerprint.clone(),
            staged_at: status.rollover.staged_at.clone(),
            commit_after: status.rollover.commit_after.clone(),
            committed_at: status.rollover.committed_at.clone(),
            due: status.rollover.due,
        },
        schedule: status
            .schedule
            .as_ref()
            .map(|schedule| CertificateScheduleView {
                schedule: schedule.schedule.clone(),
                runner: schedule.runner.clone(),
                command: scrub(&schedule.command),
            }),
        last_renewal: status
            .last_renewal
            .as_ref()
            .map(|renewal| CertificateRenewalView {
                last_run: renewal.last_run.clone(),
                result: renewal.result.clone(),
                summary: scrub(&renewal.summary),
                renewed: renewal.renewed,
                ca_committed: renewal.ca_committed,
            }),
        last_apply: CertificateApplyStateView {
            applied,
            pending_apply,
            active_generation,
            services_applied_generation,
        },
        problems: status
            .problems
            .iter()
            .map(|problem| scrub(problem))
            .collect(),
        recommended_action: recommended,
        docs_url: TLS_DOCS_URL.into(),
    }
}

async fn load_view(state: &AppState, org_id: Uuid) -> ApiResult<CertificateLifecycleView> {
    let Some(dir) = state.config.tls_status_dir.clone() else {
        return Ok(view_not_configured(org_id, &state.config));
    };
    let dir_for_task = dir.clone();
    let (status, active_generation, services_applied_generation) =
        tokio::task::spawn_blocking(move || {
            let status = core_tls::lifecycle::status(&dir_for_task);
            let active_generation = core_tls::lifecycle::active_generation_id(&dir_for_task);
            let services_applied_generation =
                core_tls::lifecycle::services_applied_generation(&dir_for_task);
            (status, active_generation, services_applied_generation)
        })
        .await
        .map_err(|error| {
            ApiError::Internal(anyhow::anyhow!(
                "certificate status read task failed: {error}"
            ))
        })?;
    Ok(view_from_status(
        org_id,
        &state.config,
        &status,
        active_generation,
        services_applied_generation,
    ))
}

// --- read handlers -----------------------------------------------------------

/// `GET /api/v1/settings/certificates` — owner/admin certificate health.
#[utoipa::path(operation_id = "settings_certificates_get", get,
    path = "/api/settings/certificates", tag = "certificates",
    security(("bearer" = [])),
    responses(
        (status = 200, body = CertificateLifecycleView),
        (status = 401, description = "not authenticated"),
        (status = 403, description = "requires an org owner or admin")))]
pub async fn get_settings_certificates(
    State(state): State<AppState>,
    extensions: Extensions,
) -> ApiResult<Json<CertificateLifecycleView>> {
    let authed = authed::<AuthedUser>(&extensions)?;
    let org_id = authed.principal.user.org_id;
    require_certificate_read(&authed, org_id)?;
    Ok(Json(load_view(&state, org_id).await?))
}

/// `GET /api/v1/orgs/{org_id}/certificates` — the tenant-scoped control-plane
/// read seam. Owner/admin human or a service account holding
/// `certificates:read`.
#[utoipa::path(operation_id = "org_certificates_get", get,
    path = "/api/orgs/{org_id}/certificates", tag = "certificates",
    security(("bearer" = [])),
    params(("org_id" = Uuid, Path, description = "the org; must be the caller's own org")),
    responses(
        (status = 200, body = CertificateLifecycleView),
        (status = 401, description = "not authenticated"),
        (status = 403, description = "not an owner/admin or a service account without certificates:read"),
        (status = 404, description = "no such org for this caller")))]
pub async fn get_org_certificates(
    State(state): State<AppState>,
    extensions: Extensions,
    Path(org_id): Path<Uuid>,
) -> ApiResult<Json<CertificateLifecycleView>> {
    let authed = authed::<AuthedUser>(&extensions)?;
    require_certificate_read(&authed, org_id)?;
    Ok(Json(load_view(&state, org_id).await?))
}

// --- action handlers ---------------------------------------------------------

fn audit_actor(authed: &AuthedUser) -> Actor {
    if authed.via_api_key {
        Actor::Agent(format!("service-account:{}", authed.principal.user.id))
    } else {
        Actor::Human(authed.principal.user.id)
    }
}

fn audit_event(org_id: Uuid, actor: Actor, action: &str, detail: serde_json::Value) -> AuditEvent {
    AuditEvent {
        id: Uuid::now_v7(),
        org_id,
        actor,
        action: action.to_string(),
        entity_type: Some("certificate_lifecycle".to_string()),
        entity_id: Some(org_id.to_string()),
        detail,
        ip: None,
        occurred_at: Utc::now(),
    }
}

fn local_action_dir(config: &Config) -> Result<PathBuf, String> {
    let Some(dir) = config.tls_status_dir.clone() else {
        return Err(
            "this deployment has no local certificate status directory configured (set MARULA_TLS_STATUS_DIR); the management plane must manage the issuer"
                .into(),
        );
    };
    if config.tls_issuer_mode != TlsIssuerMode::Local {
        return Err(
            "this deployment's transport certificates are issued externally or by a KMS; the management plane owns the issuer and local lifecycle actions are refused"
                .into(),
        );
    }
    Ok(dir)
}

async fn audit_refusal(
    state: &AppState,
    authed: &AuthedUser,
    org_id: Uuid,
    action: CertificateActionKind,
    reason: &str,
) {
    let actor = audit_actor(authed);
    let event = audit_event(
        org_id,
        actor,
        "certificate.lifecycle_action_refused",
        serde_json::json!({
            "action": action.as_str(),
            "outcome": "refused",
            "reason": reason,
        }),
    );
    let user_id = authed.principal.user.id;
    let result = with_org_tx(state, org_id, user_id, |mut ctx| async move {
        core_db::audit::insert(&mut *ctx.tx, &event).await?;
        Ok((ctx, ()))
    })
    .await;
    if let Err(error) = result {
        tracing::warn!(%error, "certificate lifecycle refusal audit failed");
    }
}

struct ActionOutcome {
    status: &'static str,
    summary: String,
    command: Option<String>,
    generation: Option<String>,
    renewed: Option<bool>,
    reasons: Vec<String>,
    leaves: Vec<String>,
    ca_committed: bool,
}

impl ActionOutcome {
    fn requested(summary: String, command: String) -> Self {
        Self {
            status: "requested",
            summary,
            command: Some(command),
            generation: None,
            renewed: None,
            reasons: Vec::new(),
            leaves: Vec::new(),
            ca_committed: false,
        }
    }
}

fn action_error(dir: &FsPath, error: impl std::fmt::Display) -> ApiError {
    ApiError::Conflict(format!(
        "certificate lifecycle action failed: {}",
        redact_text(&error.to_string(), Some(dir))
    ))
}

fn run_local_action(
    dir: PathBuf,
    action: CertificateActionKind,
    within_days: i64,
    overlap_days: i64,
    force: bool,
) -> ApiResult<ActionOutcome> {
    match action {
        CertificateActionKind::Renew => {
            let outcome = core_tls::lifecycle::renew_now(&dir, within_days)
                .map_err(|error| action_error(&dir, error))?;
            let generation = core_tls::lifecycle::active_generation_id(&dir);
            Ok(ActionOutcome {
                status: "completed",
                summary: redact_text(&outcome.summary, Some(&dir)),
                command: None,
                generation,
                renewed: Some(outcome.renewed),
                reasons: outcome
                    .reasons
                    .iter()
                    .map(|reason| redact_text(reason, Some(&dir)))
                    .collect(),
                leaves: outcome.leaves,
                ca_committed: outcome.ca_committed,
            })
        }
        CertificateActionKind::Rotate => {
            let generation = core_tls::cert::rotate(&dir).map_err(|error| action_error(&dir, error))?;
            let active = core_tls::lifecycle::active_generation_id(&dir);
            Ok(ActionOutcome {
                status: "completed",
                summary: format!(
                    "Reissued {} leaves from the active root; the root did not change. Apply the new generation so running services load it.",
                    generation.leaves.len()
                ),
                command: Some(apply_command()),
                generation: active,
                renewed: Some(true),
                reasons: Vec::new(),
                leaves: generation
                    .leaves
                    .iter()
                    .map(|leaf| leaf.service.to_string())
                    .collect(),
                ca_committed: false,
            })
        }
        CertificateActionKind::StageCaRollover => {
            let generation = core_tls::lifecycle::stage_ca_rollover_now(&dir, overlap_days)
                .map_err(|error| action_error(&dir, error))?;
            let active = core_tls::lifecycle::active_generation_id(&dir);
            Ok(ActionOutcome {
                status: "completed",
                summary: format!(
                    "Staged a new internal root in generation {} with a {overlap_days}-day dual-trust overlap. Commit the rollover after the overlap and once services have applied the staged generation.",
                    generation
                        .dir
                        .file_name()
                        .map(|name| name.to_string_lossy().into_owned())
                        .unwrap_or_else(|| "current".to_string())
                ),
                command: Some("marula tls ca rotate --commit --dir \"$TLS_DIR\"".into()),
                generation: active,
                renewed: None,
                reasons: Vec::new(),
                leaves: generation
                    .leaves
                    .iter()
                    .map(|leaf| leaf.service.to_string())
                    .collect(),
                ca_committed: false,
            })
        }
        CertificateActionKind::CommitCaRollover => {
            let generation = core_tls::lifecycle::commit_ca_rollover_now(&dir, force)
                .map_err(|error| action_error(&dir, error))?;
            let active = core_tls::lifecycle::active_generation_id(&dir);
            Ok(ActionOutcome {
                status: "completed",
                summary: format!(
                    "Committed the CA rollover in generation {}. Apply the current generation so running services trust the new root alone.",
                    generation
                        .dir
                        .file_name()
                        .map(|name| name.to_string_lossy().into_owned())
                        .unwrap_or_else(|| "current".to_string())
                ),
                command: Some(apply_command()),
                generation: active,
                renewed: None,
                reasons: Vec::new(),
                leaves: generation
                    .leaves
                    .iter()
                    .map(|leaf| leaf.service.to_string())
                    .collect(),
                ca_committed: true,
            })
        }
        CertificateActionKind::Apply => Ok(ActionOutcome::requested(
            "Apply requested. Run the guided host command so running services copy and load the current generation and the served certificate fingerprints are verified.".into(),
            apply_command(),
        )),
        CertificateActionKind::Backup => Ok(ActionOutcome::requested(
            "CA backup requested. The host owns the encryption passphrase; run the guided command on the host. The API never receives or returns key material.".into(),
            backup_command(),
        )),
        CertificateActionKind::Restore => Ok(ActionOutcome::requested(
            "CA restore requested. Restore the encrypted backup with the host passphrase on a host without a live CA; the API never receives key material.".into(),
            restore_command(),
        )),
    }
}

async fn execute_action(
    dir: PathBuf,
    action: CertificateActionKind,
    within_days: i64,
    overlap_days: i64,
    force: bool,
) -> ApiResult<ActionOutcome> {
    match action {
        CertificateActionKind::Apply
        | CertificateActionKind::Backup
        | CertificateActionKind::Restore => {
            run_local_action(dir, action, within_days, overlap_days, force)
        }
        _ => {
            let dir_for_task = dir.clone();
            tokio::task::spawn_blocking(move || {
                run_local_action(dir_for_task, action, within_days, overlap_days, force)
            })
            .await
            .map_err(|error| {
                ApiError::Internal(anyhow::anyhow!(
                    "certificate lifecycle action task failed: {error}"
                ))
            })?
        }
    }
}

async fn perform_action(
    state: &AppState,
    authed: &AuthedUser,
    org_id: Uuid,
    headers: &HeaderMap,
    req: CertificateActionRequest,
) -> ApiResult<Json<CertificateActionResponse>> {
    let within_days = req
        .within_days
        .unwrap_or(core_tls::cert::DEFAULT_RENEW_WITHIN_DAYS);
    let overlap_days = req
        .overlap_days
        .unwrap_or(core_tls::cert::DEFAULT_CA_OVERLAP_DAYS);
    if !(1..=MAX_DAYS).contains(&within_days) {
        return Err(ApiError::Validation(format!(
            "within_days must be between 1 and {MAX_DAYS}"
        )));
    }
    if !(1..=MAX_DAYS).contains(&overlap_days) {
        return Err(ApiError::Validation(format!(
            "overlap_days must be between 1 and {MAX_DAYS}"
        )));
    }
    let header_key = headers
        .get("idempotency-key")
        .and_then(|value| value.to_str().ok())
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .map(str::to_string);
    let idempotency_key = header_key.or_else(|| {
        req.idempotency_key
            .as_deref()
            .map(str::trim)
            .filter(|value| !value.is_empty())
            .map(str::to_string)
    });

    let dir = match local_action_dir(&state.config) {
        Ok(dir) => dir,
        Err(reason) => {
            audit_refusal(state, authed, org_id, req.action, &reason).await;
            return Err(ApiError::Conflict(format!(
                "certificate issuer action refused: {reason}"
            )));
        }
    };

    let action = req.action;
    let force = req.force.unwrap_or(false);
    let fingerprint = serde_json::json!({
        "action": action,
        "within_days": within_days,
        "overlap_days": overlap_days,
        "force": force,
    });
    let user_id = authed.principal.user.id;
    let via_api_key = authed.via_api_key;
    let actor = audit_actor(authed);
    let key = idempotency_key.clone();

    let response = with_org_tx(state, org_id, user_id, |mut ctx| {
        let fingerprint = fingerprint.clone();
        let key = key.clone();
        let dir = dir.clone();
        let actor = actor.clone();
        async move {
            if let InstantClaim::Replay(value) = instant::claim(
                &mut ctx,
                ClaimSpec {
                    entity: ACTION_ENTITY,
                    entity_id: Some(org_id),
                    key: key.as_deref(),
                    fingerprint: &fingerprint,
                },
            )
            .await?
            {
                let response: CertificateActionResponse =
                    serde_json::from_value(value).map_err(|error| {
                        ApiError::Internal(anyhow::anyhow!(
                            "stored certificate action replay mismatch: {error}"
                        ))
                    })?;
                return Ok((ctx, response));
            }

            let outcome = execute_action(dir, action, within_days, overlap_days, force).await?;
            let response = CertificateActionResponse {
                org_id,
                action,
                status: outcome.status.to_string(),
                accepted: true,
                summary: outcome.summary,
                command: outcome.command,
                generation: outcome.generation,
                renewed: outcome.renewed,
                reasons: outcome.reasons,
                leaves: outcome.leaves,
                ca_committed: outcome.ca_committed,
                mutation: None,
            };
            let seq = instant::entity_seq(
                &mut ctx,
                SeqSpec {
                    entity: ACTION_ENTITY,
                    entity_id: org_id,
                    version: None,
                },
            )
            .await?;
            let now = Utc::now();
            let after = serde_json::to_value(&response)
                .map_err(|error| ApiError::Internal(anyhow::anyhow!("action snapshot: {error}")))?;
            let meta = instant::record(
                &mut ctx,
                RecordSpec {
                    entity: ACTION_ENTITY,
                    entity_id: org_id,
                    op: action.as_str(),
                    seq,
                    before: None,
                    after,
                    updated_at: now,
                    key: key.as_deref(),
                    payload: &response,
                    provenance: ProvenanceContext {
                        actor_kind: if via_api_key { Some("agent") } else { None },
                        ..ProvenanceContext::default()
                    },
                },
            )
            .await?;
            core_db::audit::insert(
                &mut *ctx.tx,
                &audit_event(
                    org_id,
                    actor,
                    "certificate.lifecycle_action",
                    serde_json::json!({
                        "action": action.as_str(),
                        "outcome": response.status,
                        "generation": response.generation,
                        "renewed": response.renewed,
                        "ca_committed": response.ca_committed,
                    }),
                ),
            )
            .await?;
            let mut response = response;
            response.mutation = Some(meta);
            Ok((ctx, response))
        }
    })
    .await?;

    Ok(Json(response))
}

/// `POST /api/v1/settings/certificates/actions` — owner/admin lifecycle action.
#[utoipa::path(operation_id = "settings_certificate_action_post", post,
    path = "/api/settings/certificates/actions", tag = "certificates",
    security(("bearer" = [])),
    request_body = CertificateActionRequest,
    responses(
        (status = 200, body = CertificateActionResponse),
        (status = 401, description = "not authenticated"),
        (status = 403, description = "requires an org owner or admin"),
        (status = 409, description = "issuer action refused or lifecycle operation failed"),
        (status = 422, description = "invalid action parameters or idempotency key reused")))]
pub async fn post_settings_certificate_action(
    State(state): State<AppState>,
    extensions: Extensions,
    headers: HeaderMap,
    Json(req): Json<CertificateActionRequest>,
) -> ApiResult<Json<CertificateActionResponse>> {
    let authed = authed::<AuthedUser>(&extensions)?;
    let org_id = authed.principal.user.org_id;
    require_certificate_manage(&authed, org_id)?;
    perform_action(&state, &authed, org_id, &headers, req).await
}

/// `POST /api/v1/orgs/{org_id}/certificates/actions` — the tenant-scoped
/// control-plane action seam. Owner/admin human or a service account holding
/// `certificates:manage`.
#[utoipa::path(operation_id = "org_certificate_action_post", post,
    path = "/api/orgs/{org_id}/certificates/actions", tag = "certificates",
    security(("bearer" = [])),
    params(("org_id" = Uuid, Path, description = "the org; must be the caller's own org")),
    request_body = CertificateActionRequest,
    responses(
        (status = 200, body = CertificateActionResponse),
        (status = 401, description = "not authenticated"),
        (status = 403, description = "not an owner/admin or a service account without certificates:manage"),
        (status = 404, description = "no such org for this caller"),
        (status = 409, description = "issuer action refused or lifecycle operation failed"),
        (status = 422, description = "invalid action parameters or idempotency key reused")))]
pub async fn post_org_certificate_action(
    State(state): State<AppState>,
    extensions: Extensions,
    Path(org_id): Path<Uuid>,
    headers: HeaderMap,
    Json(req): Json<CertificateActionRequest>,
) -> ApiResult<Json<CertificateActionResponse>> {
    let authed = authed::<AuthedUser>(&extensions)?;
    require_certificate_manage(&authed, org_id)?;
    perform_action(&state, &authed, org_id, &headers, req).await
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    fn local_config(dir: &FsPath) -> Config {
        let mut config = Config::test_with_secret("certificates-test-secret");
        config.tls_status_dir = Some(dir.to_path_buf());
        config.tls_issuer_mode = TlsIssuerMode::Local;
        config
    }

    fn fresh_dir() -> tempfile::TempDir {
        let dir = tempfile::tempdir().expect("tempdir");
        core_tls::cert::init(dir.path(), false).expect("init CA");
        dir
    }

    #[test]
    fn healthy_directory_maps_to_a_safe_green_view() {
        let dir = fresh_dir();
        let config = local_config(dir.path());
        let status = core_tls::lifecycle::status(dir.path());
        let active = core_tls::lifecycle::active_generation_id(dir.path());
        let applied = core_tls::lifecycle::services_applied_generation(dir.path());
        let view = view_from_status(Uuid::nil(), &config, &status, active, applied);
        assert_eq!(view.state, "healthy");
        assert!(view.ok);
        assert!(!view.has_warnings);
        assert_eq!(view.issuer.mode, "local");
        assert!(view.issuer.actions_enabled);
        assert_eq!(view.leaves.len(), core_tls::cert::SERVICES.len());
        assert!(view
            .leaves
            .iter()
            .all(|leaf| leaf.severity == "ok" && leaf.recommended_action == "none"));
        assert_eq!(view.recommended_action.action, "none");
        assert!(!view.last_apply.pending_apply);
        assert!(!view.last_apply.applied);
        assert_eq!(view.docs_url, TLS_DOCS_URL);
        // Every leaf carries an affected link and its apply contract.
        let postgres = view
            .leaves
            .iter()
            .find(|leaf| leaf.service == "postgres")
            .expect("postgres leaf");
        assert!(postgres.affected_link.contains("PostgreSQL"));
        assert_eq!(postgres.apply_action, "reload");
        assert_eq!(postgres.endpoint.as_deref(), Some("postgres:5432"));
        // No host path in the operator-facing view.
        let json = serde_json::to_string(&view).expect("view json");
        assert!(!json.contains(&dir.path().display().to_string()));
    }

    #[test]
    fn view_never_contains_private_key_material_or_leaf_paths() {
        let dir = fresh_dir();
        let ca_key = fs::read_to_string(core_tls::ca_key_path(dir.path())).expect("ca key");
        let leaf_key =
            fs::read_to_string(core_tls::leaf_key_path(dir.path(), "postgres")).expect("leaf key");
        let config = local_config(dir.path());
        let status = core_tls::lifecycle::status(dir.path());
        let view = view_from_status(Uuid::nil(), &config, &status, None, None);
        let json = serde_json::to_string(&view).expect("view json");
        assert!(!json.contains("PRIVATE KEY"));
        assert!(!json.contains("BEGIN CERTIFICATE"));
        assert!(!json.contains(&ca_key));
        assert!(!json.contains(&leaf_key));
        assert!(!json.contains("\"cert_path\""));
        assert!(!json.contains("\"key_path\""));
        assert!(!json.contains(&dir.path().display().to_string()));
    }

    #[test]
    fn missing_leaf_is_a_failure_that_recommends_renew() {
        let dir = fresh_dir();
        fs::remove_file(core_tls::leaf_cert_path(dir.path(), "redis")).expect("remove leaf");
        let config = local_config(dir.path());
        let status = core_tls::lifecycle::status(dir.path());
        let view = view_from_status(Uuid::nil(), &config, &status, None, None);
        assert_eq!(view.state, "failure");
        assert!(!view.ok);
        let redis = view
            .leaves
            .iter()
            .find(|leaf| leaf.service == "redis")
            .expect("redis leaf");
        assert_eq!(redis.severity, "failure");
        assert_eq!(redis.recommended_action, "renew");
        assert_eq!(view.recommended_action.action, "renew");
    }

    #[test]
    fn san_drift_names_the_missing_and_extra_names() {
        let dir = fresh_dir();
        let config = local_config(dir.path());
        let mut status = core_tls::lifecycle::status(dir.path());
        let redis = status
            .leaves
            .iter_mut()
            .find(|leaf| leaf.service == "redis")
            .expect("redis leaf");
        redis.drift = true;
        redis.missing_dns_names = vec!["redis".into(), "marula-redis".into()];
        redis.extra_dns_names = vec!["redis.example.test".into()];
        redis.severity = Severity::Failure;
        status.ok = false;
        let view = view_from_status(Uuid::nil(), &config, &status, None, None);
        let redis = view
            .leaves
            .iter()
            .find(|leaf| leaf.service == "redis")
            .expect("redis leaf");
        assert!(redis.drift);
        assert!(redis.missing_dns_names.contains(&"redis".to_string()));
        assert!(redis
            .extra_dns_names
            .contains(&"redis.example.test".to_string()));
        assert_eq!(redis.severity, "failure");
        assert_eq!(view.state, "failure");
        let json = serde_json::to_string(&view).expect("view json");
        assert!(!json.contains("PRIVATE KEY"));
    }

    #[test]
    fn not_configured_view_is_neutral_and_refuses_actions() {
        let config = Config::test_with_secret("certificates-test-secret");
        let view = view_not_configured(Uuid::nil(), &config);
        assert_eq!(view.state, "not_configured");
        assert!(view.ok);
        assert_eq!(view.issuer.mode, "not_configured");
        assert!(!view.issuer.actions_enabled);
        assert_eq!(view.recommended_action.action, "configure_status");
        assert!(local_action_dir(&config).is_err());
    }

    #[test]
    fn external_issuer_keeps_the_seam_read_only() {
        let dir = fresh_dir();
        let mut config = local_config(dir.path());
        config.tls_issuer_mode = TlsIssuerMode::External;
        let status = core_tls::lifecycle::status(dir.path());
        let view = view_from_status(Uuid::nil(), &config, &status, None, None);
        assert_eq!(view.issuer.mode, "external");
        assert!(!view.issuer.managed_locally);
        assert!(!view.issuer.actions_enabled);
        assert!(view.issuer.refusal_reason.is_some());
        let refusal = local_action_dir(&config).expect_err("external issuer refuses actions");
        assert!(refusal.contains("external") || refusal.contains("KMS"));
    }

    #[test]
    fn pending_apply_is_reported_and_recommended_when_healthy() {
        let dir = fresh_dir();
        let config = local_config(dir.path());
        let status = core_tls::lifecycle::status(dir.path());
        let active = core_tls::lifecycle::active_generation_id(dir.path());
        assert!(active.is_some());
        let view = view_from_status(
            Uuid::nil(),
            &config,
            &status,
            active,
            Some("older-generation".into()),
        );
        assert!(view.last_apply.pending_apply);
        assert!(!view.last_apply.applied);
        assert_eq!(view.recommended_action.action, "apply");
        assert!(view
            .recommended_action
            .command
            .as_deref()
            .is_some_and(|command| command.contains("--apply")));
    }

    #[test]
    fn renewal_and_rotation_actions_run_through_core_tls() {
        let dir = fresh_dir();
        // Make a leaf due by removing it, then renew through the seam helper.
        fs::remove_file(core_tls::leaf_cert_path(dir.path(), "redis")).expect("remove leaf");
        let renewed = run_local_action(
            dir.path().to_path_buf(),
            CertificateActionKind::Renew,
            30,
            7,
            false,
        )
        .expect("renew");
        assert_eq!(renewed.status, "completed");
        assert_eq!(renewed.renewed, Some(true));
        assert!(core_tls::leaf_cert_path(dir.path(), "redis").exists());
        assert!(core_tls::lifecycle::status(dir.path()).ok);

        // A rotate reissues leaves but keeps the root.
        let before = core_tls::lifecycle::status(dir.path())
            .ca
            .fingerprint_sha256
            .expect("ca fingerprint");
        let rotated = run_local_action(
            dir.path().to_path_buf(),
            CertificateActionKind::Rotate,
            30,
            7,
            false,
        )
        .expect("rotate");
        assert_eq!(rotated.status, "completed");
        let after = core_tls::lifecycle::status(dir.path())
            .ca
            .fingerprint_sha256
            .expect("ca fingerprint");
        assert_eq!(before, after, "leaf rotation keeps the root");
    }

    #[test]
    fn stage_then_commit_rollover_is_refused_until_ready() {
        let dir = fresh_dir();
        let staged = run_local_action(
            dir.path().to_path_buf(),
            CertificateActionKind::StageCaRollover,
            30,
            7,
            false,
        )
        .expect("stage");
        assert_eq!(staged.status, "completed");
        let status = core_tls::lifecycle::status(dir.path());
        assert_eq!(status.rollover.state, "staged");
        // Commit before the overlap and before services accepted the staged
        // generation is a clear conflict, not a silent overwrite.
        let refused = run_local_action(
            dir.path().to_path_buf(),
            CertificateActionKind::CommitCaRollover,
            30,
            7,
            false,
        );
        assert!(refused.is_err());
        // Force commits now; the root changes and the old root is retired.
        let committed = run_local_action(
            dir.path().to_path_buf(),
            CertificateActionKind::CommitCaRollover,
            30,
            7,
            true,
        )
        .expect("force commit");
        assert_eq!(committed.status, "completed");
        assert!(committed.ca_committed);
        assert_eq!(
            core_tls::lifecycle::status(dir.path()).rollover.state,
            "committed"
        );
    }

    #[test]
    fn apply_backup_and_restore_are_requests_with_guided_commands() {
        let dir = fresh_dir();
        for (action, needle) in [
            (CertificateActionKind::Apply, "--apply"),
            (
                CertificateActionKind::Backup,
                "MARULA_TLS_BACKUP_PASSPHRASE",
            ),
            (CertificateActionKind::Restore, "marula tls restore"),
        ] {
            let outcome =
                run_local_action(dir.path().to_path_buf(), action, 30, 7, false).expect("request");
            assert_eq!(outcome.status, "requested");
            assert!(outcome
                .command
                .as_deref()
                .is_some_and(|command| command.contains(needle)));
            assert!(!outcome.summary.contains("PRIVATE KEY"));
        }
    }

    #[test]
    fn redaction_scrubs_paths_pem_blocks_and_key_markers() {
        let dir = FsPath::new("/srv/secret-install/tls");
        let text = format!(
            "cannot read {}/ca.key\n-----BEGIN PRIVATE KEY-----\nMIIEvQIBADANBg\n-----END PRIVATE KEY-----\nPRIVATE KEY leak",
            dir.display()
        );
        let redacted = redact_text(&text, Some(dir));
        assert!(!redacted.contains("/srv/secret-install/tls"));
        assert!(!redacted.contains("MIIEvQIBADANBg"));
        assert!(!redacted.contains("PRIVATE KEY"));
        assert!(redacted.contains("$TLS_DIR"));
    }

    #[test]
    fn scope_parity_maps_the_certificate_pair_to_their_own_permissions() {
        assert_eq!(
            crate::routes::service_accounts::permission_from_key("certificates:read"),
            Some(Permission::ViewCertificateLifecycle)
        );
        assert_eq!(
            crate::routes::service_accounts::permission_from_key("certificates:manage"),
            Some(Permission::ManageCertificateLifecycle)
        );
        assert_eq!(
            Permission::ViewCertificateLifecycle.key(),
            "certificates:read"
        );
        assert_eq!(
            Permission::ManageCertificateLifecycle.key(),
            "certificates:manage"
        );
        let catalog_read = crate::api_scopes::get("certificates:read").expect("registered scope");
        let catalog_manage =
            crate::api_scopes::get("certificates:manage").expect("registered scope");
        assert_eq!(catalog_read.grants, &[Permission::ViewCertificateLifecycle]);
        assert_eq!(
            catalog_manage.grants,
            &[Permission::ManageCertificateLifecycle]
        );
    }
}
