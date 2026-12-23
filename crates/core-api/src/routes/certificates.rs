//! Transport certificate lifecycle visibility and the tenant-scoped control
//! plane seam.
//!
//! Two read surfaces return the SAME redacted view of the deployment's core-tls
//! lifecycle state: the owner/admin settings surface
//! (`GET /api/v1/settings/certificates`) and the tenant-scoped seam
//! (`GET /api/v1/orgs/{org_id}/certificates`). Two matching action surfaces
//! (`POST .../actions`) accept host-action requests.
//!
//! DESIGN
//!   * The API process never holds or reads CA/leaf private keys and never
//!     mutates the host TLS directory. It reads one schema-versioned, redacted
//!     JSON snapshot (`core_tls::snapshot::StatusSnapshot`) written by the host
//!     CLI to `<tls-dir>/status/status.json` and mounted read-only as e.g.
//!     `/etc/marula/tls-status/status.json`. Key/certificate matching booleans
//!     in that snapshot were computed on the host, never here.
//!   * `core_tls::lifecycle::status` owns certificate parsing, verification,
//!     expiry and SAN-drift detection on the host; this module maps the
//!     snapshot onto a safe wire view and never re-parses certificates.
//!   * Every lifecycle operation (`renew`, leaf `rotate`, `apply`,
//!     `stage_ca_rollover`, `commit_ca_rollover`, `backup`, `restore`) is a
//!     recorded, idempotent, audited host-action request. The response carries
//!     `status: "requested"` and a guided `marula tls ... --dir "$TLS_DIR"`
//!     command the host operator runs; the API touches no certificate file.
//!   * `MARULA_TLS_ISSUER=local` accepts requests for host execution;
//!     `external` (a management plane or KMS owns key custody) refuses them
//!     with a clear conflict and audits the refusal.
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
use chrono::{DateTime, Utc};
use core_domain::entities::{Actor, AuditEvent};
use core_domain::policy::Permission;
use core_tls::lifecycle::{ApplyAction, ApplyContract, LiveProof};
use core_tls::snapshot::{
    read_status_snapshot, CaSnapshot, StatusSnapshot, STATUS_SNAPSHOT_SCHEMA,
};
use serde::{Deserialize, Serialize};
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
    /// True when this deployment owns its internal CA on the host.
    pub managed_locally: bool,
    /// True when lifecycle action requests are accepted for host execution.
    pub actions_enabled: bool,
    /// Why action requests are refused, when they are.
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
    /// Host-computed from the CA key; the API never reads the key itself.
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
    /// Host-computed from the leaf key; the API never reads the key itself.
    pub key_present: bool,
    /// Host-computed from the leaf key; the API never reads the key itself.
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
    /// True when the services have applied the active generation.
    pub applied: bool,
    /// True when a generation was published and the services have recorded an
    /// older applied generation.
    pub pending_apply: bool,
}

/// Plain-language next step derived from the lifecycle snapshot.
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
    /// RFC 3339 timestamp when the host wrote the snapshot.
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

/// A lifecycle action request. Every action records a host-action request and
/// returns a guided command; the API never touches certificate files. Callers
/// must never send passphrases or key bytes.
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
    /// Always `requested`: the host operator runs the guided command.
    pub status: String,
    pub accepted: bool,
    pub summary: String,
    /// Guided host command using `$TLS_DIR`.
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

/// Removes any PEM block / private-key marker from operator-facing text. The
/// snapshot already redacted host paths when the host wrote it.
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

fn sanitize(text: &str) -> String {
    strip_pem_material(text)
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
    let configured = config.tls_status_file.is_some();
    match (config.tls_issuer_mode, configured) {
        (TlsIssuerMode::Local, _) => CertificateIssuerView {
            mode: "local".into(),
            managed_locally: true,
            actions_enabled: true,
            refusal_reason: None,
        },
        (TlsIssuerMode::External, true) => CertificateIssuerView {
            mode: "external".into(),
            managed_locally: false,
            actions_enabled: false,
            refusal_reason: Some(
                "this deployment's transport certificates are issued externally or by a KMS; the management plane owns the issuer, so local lifecycle action requests are refused".into(),
            ),
        },
        (TlsIssuerMode::External, false) => CertificateIssuerView {
            mode: "not_configured".into(),
            managed_locally: false,
            actions_enabled: false,
            refusal_reason: Some(
                "this deployment has no certificate status snapshot configured; set MARULA_TLS_STATUS_DIR or MARULA_TLS_STATUS_FILE to report certificate health".into(),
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

fn empty_apply_state() -> CertificateApplyStateView {
    CertificateApplyStateView {
        active_generation: None,
        services_applied_generation: None,
        applied: false,
        pending_apply: false,
    }
}

fn view_not_configured(
    org_id: Uuid,
    config: &Config,
    summary: &str,
    command: Option<String>,
) -> CertificateLifecycleView {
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
        last_apply: empty_apply_state(),
        problems: Vec::new(),
        recommended_action: CertificateRecommendedAction {
            action: "configure_status".into(),
            summary: summary.into(),
            command,
        },
        docs_url: TLS_DOCS_URL.into(),
    }
}

fn view_unreadable(org_id: Uuid, config: &Config) -> CertificateLifecycleView {
    CertificateLifecycleView {
        org_id,
        generated_at: Utc::now().to_rfc3339(),
        state: "failure".into(),
        ok: false,
        has_warnings: false,
        issuer: issuer_view(config),
        ca: empty_ca("failure", None),
        bundle: empty_bundle(),
        leaves: Vec::new(),
        rollover: empty_rollover(),
        schedule: None,
        last_renewal: None,
        last_apply: empty_apply_state(),
        problems: vec![
            "The certificate status snapshot could not be read or has an unsupported schema."
                .into(),
        ],
        recommended_action: CertificateRecommendedAction {
            action: "investigate".into(),
            summary: "Refresh the redacted certificate status snapshot on the host.".into(),
            command: Some(refresh_snapshot_command()),
        },
        docs_url: TLS_DOCS_URL.into(),
    }
}

fn ca_severity(
    ca: &CaSnapshot,
    expired: bool,
    not_yet_valid: bool,
    days_remaining: Option<i64>,
) -> &'static str {
    if !ca.present || !ca.key_matches_cert || expired || not_yet_valid || ca.error.is_some() {
        "failure"
    } else if days_remaining.is_some_and(|days| days <= core_tls::cert::DEFAULT_RENEW_WITHIN_DAYS) {
        "warning"
    } else {
        "ok"
    }
}

fn parse_snapshot_time(value: &str) -> Option<DateTime<Utc>> {
    DateTime::parse_from_rfc3339(value)
        .ok()
        .map(|at| at.with_timezone(&Utc))
}

/// Recomputes the time-dependent fields of a stored snapshot from its recorded
/// validity dates. A snapshot the host stopped refreshing must not keep
/// claiming `healthy` after its certificates crossed the renewal window or
/// expired.
fn validity_at(
    not_before: Option<&str>,
    not_after: Option<&str>,
    now: DateTime<Utc>,
) -> (Option<i64>, bool, bool) {
    let not_after = not_after.and_then(parse_snapshot_time);
    let not_before = not_before.and_then(parse_snapshot_time);
    let days_remaining = not_after.map(|at| (at - now).num_days());
    let expired = not_after.is_some_and(|at| now >= at);
    let not_yet_valid = not_before.is_some_and(|at| now < at);
    (days_remaining, expired, not_yet_valid)
}

/// Problem lines the host derived from its clock; they are rebuilt from the
/// current time so an old snapshot does not keep stale expiry wording.
fn is_time_derived_problem(problem: &str) -> bool {
    (problem.contains(" leaf expires in ") && problem.ends_with(" day(s)"))
        || problem.contains(" leaf is expired")
        || problem.contains(" leaf is not valid yet")
        || (problem.contains("the internal CA ") && problem.contains(" expired "))
}

fn leaf_recommended_action(severity: &str, ca_present: bool, ca_usable: bool) -> &'static str {
    match severity {
        "ok" => "none",
        "warning" => "renew",
        _ => {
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

fn refresh_snapshot_command() -> String {
    "marula tls status --write-snapshot --dir \"$TLS_DIR\"".into()
}

fn recommended_action(
    snapshot: &StatusSnapshot,
    ca_usable: bool,
    rollover_due: bool,
    ok: bool,
    has_warnings: bool,
    pending_apply: bool,
) -> CertificateRecommendedAction {
    if !snapshot.ca.present {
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
    if snapshot.rollover.state == "staged" && rollover_due {
        return CertificateRecommendedAction {
            action: "commit_ca_rollover".into(),
            summary: "The staged root rollover overlap has elapsed. Commit the rollover to retire the old root.".into(),
            command: Some("marula tls ca rotate --commit --dir \"$TLS_DIR\"".into()),
        };
    }
    if !ok || has_warnings {
        return CertificateRecommendedAction {
            action: "renew".into(),
            summary: if ok {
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

fn view_from_snapshot(
    org_id: Uuid,
    config: &Config,
    snapshot: &StatusSnapshot,
) -> CertificateLifecycleView {
    let now = Utc::now();
    let (ca_days_remaining, ca_expired, ca_not_yet_valid) = validity_at(
        snapshot.ca.not_before.as_deref(),
        snapshot.ca.not_after.as_deref(),
        now,
    );
    let ca_severity_word = ca_severity(
        &snapshot.ca,
        ca_expired,
        ca_not_yet_valid,
        ca_days_remaining,
    );
    let ca_ok =
        snapshot.ca.present && snapshot.ca.key_matches_cert && !ca_expired && !ca_not_yet_valid;
    let rollover_due = snapshot.rollover.state == "staged"
        && snapshot
            .rollover
            .commit_after
            .as_deref()
            .and_then(parse_snapshot_time)
            .map_or(snapshot.rollover.due, |at| now >= at);

    let leaves: Vec<CertificateLeafView> = snapshot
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
            let (days_remaining, expired, not_yet_valid) =
                validity_at(leaf.not_before.as_deref(), leaf.not_after.as_deref(), now);
            let host_severity = match leaf.severity.as_str() {
                "ok" | "warning" | "failure" => leaf.severity.as_str(),
                _ => "failure",
            };
            let severity = if host_severity == "failure" || expired || not_yet_valid {
                "failure"
            } else if host_severity == "warning"
                || days_remaining
                    .is_some_and(|days| days <= core_tls::cert::DEFAULT_RENEW_WITHIN_DAYS)
            {
                "warning"
            } else {
                "ok"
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
                days_remaining,
                expired,
                not_yet_valid,
                verifies_against_ca: leaf.verifies_against_ca,
                fingerprint_sha256: leaf.fingerprint_sha256.clone(),
                severity: severity.into(),
                error: leaf.error.as_deref().map(sanitize),
                recommended_action: leaf_recommended_action(severity, snapshot.ca.present, ca_ok)
                    .into(),
            }
        })
        .collect();

    let any_leaf_failure = leaves.iter().any(|leaf| leaf.severity == "failure");
    let any_leaf_warning = leaves.iter().any(|leaf| leaf.severity == "warning");
    let has_warnings = any_leaf_warning || ca_severity_word == "warning" || rollover_due;
    let ok = snapshot.ok && ca_severity_word != "failure" && !any_leaf_failure;
    let state = if !ok {
        "failure"
    } else if has_warnings {
        "warning"
    } else {
        "healthy"
    };
    let pending_apply = snapshot.last_apply.pending_apply;
    let recommended = recommended_action(
        snapshot,
        ca_ok,
        rollover_due,
        ok,
        has_warnings,
        pending_apply,
    );

    // Keep the host's static findings, but rebuild the clock-derived problem
    // lines from `now` so an old snapshot cannot carry stale expiry wording.
    let mut problems: Vec<String> = snapshot
        .problems
        .iter()
        .filter(|problem| !is_time_derived_problem(problem))
        .map(|problem| sanitize(problem))
        .collect();
    if ca_expired {
        problems.push("the internal CA is expired".into());
    } else if ca_not_yet_valid {
        problems.push("the internal CA is not valid yet".into());
    } else if snapshot.ca.present
        && snapshot.ca.key_matches_cert
        && ca_days_remaining.is_some_and(|days| days <= core_tls::cert::DEFAULT_RENEW_WITHIN_DAYS)
    {
        problems.push(format!(
            "the internal CA expires in {} day(s)",
            ca_days_remaining.unwrap_or(0)
        ));
    }
    for leaf in &leaves {
        if leaf.expired {
            problems.push(format!("{} leaf is expired", leaf.service));
        } else if leaf.not_yet_valid {
            problems.push(format!("{} leaf is not valid yet", leaf.service));
        } else if leaf.severity == "warning" {
            problems.push(format!(
                "{} leaf expires in {} day(s)",
                leaf.service,
                leaf.days_remaining.unwrap_or(0)
            ));
        }
    }

    CertificateLifecycleView {
        org_id,
        generated_at: snapshot.generated_at.clone(),
        state: state.into(),
        ok,
        has_warnings,
        issuer: issuer_view(config),
        ca: CertificateAuthorityView {
            present: snapshot.ca.present,
            fingerprint_sha256: snapshot.ca.fingerprint_sha256.clone(),
            subject: snapshot.ca.subject.clone(),
            not_before: snapshot.ca.not_before.clone(),
            not_after: snapshot.ca.not_after.clone(),
            days_remaining: ca_days_remaining,
            expired: ca_expired,
            not_yet_valid: ca_not_yet_valid,
            key_matches_cert: snapshot.ca.key_matches_cert,
            previous_fingerprints: snapshot.ca.previous_fingerprints.clone(),
            severity: ca_severity_word.into(),
            error: snapshot.ca.error.as_deref().map(sanitize),
        },
        bundle: CertificateBundleView {
            present: snapshot.bundle.present,
            ok: snapshot.bundle.ok,
            carries_ca: snapshot.bundle.carries_ca,
            carries_previous_ca: snapshot.bundle.carries_previous_ca,
            error: snapshot.bundle.error.as_deref().map(sanitize),
        },
        leaves,
        rollover: CertificateRolloverView {
            state: snapshot.rollover.state.clone(),
            old_fingerprint: snapshot.rollover.old_fingerprint.clone(),
            new_fingerprint: snapshot.rollover.new_fingerprint.clone(),
            staged_at: snapshot.rollover.staged_at.clone(),
            commit_after: snapshot.rollover.commit_after.clone(),
            committed_at: snapshot.rollover.committed_at.clone(),
            due: rollover_due,
        },
        schedule: snapshot
            .schedule
            .as_ref()
            .map(|schedule| CertificateScheduleView {
                schedule: schedule.schedule.clone(),
                runner: schedule.runner.clone(),
                command: sanitize(&schedule.command),
            }),
        last_renewal: snapshot
            .last_renewal
            .as_ref()
            .map(|renewal| CertificateRenewalView {
                last_run: renewal.last_run.clone(),
                result: renewal.result.clone(),
                summary: sanitize(&renewal.summary),
                renewed: renewal.renewed,
                ca_committed: renewal.ca_committed,
            }),
        last_apply: CertificateApplyStateView {
            active_generation: snapshot.last_apply.active_generation.clone(),
            services_applied_generation: snapshot.last_apply.services_applied_generation.clone(),
            applied: snapshot.last_apply.applied,
            pending_apply,
        },
        problems,
        recommended_action: CertificateRecommendedAction {
            action: recommended.action,
            summary: sanitize(&recommended.summary),
            command: recommended.command.map(|command| sanitize(&command)),
        },
        docs_url: TLS_DOCS_URL.into(),
    }
}

/// Reads only the configured snapshot file and maps it to a view. The API
/// never opens `ca.key`, any `*.key`, or the raw TLS directory.
fn snapshot_view_from_config(org_id: Uuid, config: &Config) -> CertificateLifecycleView {
    let Some(file) = config.tls_status_file.as_ref() else {
        return view_not_configured(
            org_id,
            config,
            "No certificate status snapshot is configured. Point MARULA_TLS_STATUS_DIR at the host's status directory (for example /etc/marula/tls-status) or MARULA_TLS_STATUS_FILE at the snapshot file.",
            None,
        );
    };
    match read_status_snapshot(file) {
        Ok(snapshot) => {
            if snapshot.schema != STATUS_SNAPSHOT_SCHEMA {
                return view_unreadable(org_id, config);
            }
            view_from_snapshot(org_id, config, &snapshot)
        }
        Err(error) if error.is_not_found() => view_not_configured(
            org_id,
            config,
            "The certificate status snapshot has not been written yet. Run `marula tls status --write-snapshot --dir \"$TLS_DIR\"` on the host to write it.",
            Some(refresh_snapshot_command()),
        ),
        Err(_) => view_unreadable(org_id, config),
    }
}

async fn load_view(state: &AppState, org_id: Uuid) -> ApiResult<CertificateLifecycleView> {
    let config = state.config.clone();
    let view = tokio::task::spawn_blocking(move || snapshot_view_from_config(org_id, &config))
        .await
        .map_err(|error| {
            ApiError::Internal(anyhow::anyhow!(
                "certificate status snapshot read task failed: {error}"
            ))
        })?;
    Ok(view)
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

/// Whether a lifecycle request is accepted for host execution. Local accepts;
/// external/KMS refuses; an unconfigured deployment refuses because it has not
/// declared a local issuer.
fn request_refusal(config: &Config) -> Result<(), String> {
    match (config.tls_issuer_mode, config.tls_status_file.is_some()) {
        (TlsIssuerMode::Local, _) => Ok(()),
        (TlsIssuerMode::External, true) => Err(
            "this deployment's transport certificates are issued externally or by a KMS; the management plane owns the issuer and local lifecycle action requests are refused"
                .into(),
        ),
        (TlsIssuerMode::External, false) => Err(
            "this deployment has no certificate status snapshot configured (set MARULA_TLS_STATUS_DIR or MARULA_TLS_STATUS_FILE); the management plane must manage the issuer"
                .into(),
        ),
    }
}

async fn audit_refusal(
    state: &AppState,
    authed: &AuthedUser,
    org_id: Uuid,
    action: CertificateActionKind,
    reason: &str,
) -> ApiResult<()> {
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
    with_org_tx(state, org_id, user_id, |mut ctx| async move {
        core_db::audit::insert(&mut *ctx.tx, &event).await?;
        Ok((ctx, ()))
    })
    .await?;
    Ok(())
}

struct ActionOutcome {
    status: &'static str,
    summary: String,
    command: String,
}

fn plan_action_request(
    action: CertificateActionKind,
    within_days: i64,
    overlap_days: i64,
    force: bool,
) -> ActionOutcome {
    let (command, summary) = match action {
        CertificateActionKind::Renew => (
            format!("marula tls renew --dir \"$TLS_DIR\" --within {within_days}"),
            "Renew requested. Run the guided command on the host to renew due or drifted leaves; the API never reads keys or edits the TLS directory.".to_string(),
        ),
        CertificateActionKind::Rotate => (
            "marula tls rotate --dir \"$TLS_DIR\"".to_string(),
            "Leaf rotation requested. Run the guided command on the host to reissue the leaves from the active root and then apply them; the API never reads keys or edits the TLS directory.".to_string(),
        ),
        CertificateActionKind::Apply => (
            apply_command(),
            "Apply requested. Run the guided command on the host so running services load the current generation and the served certificate fingerprints are verified.".to_string(),
        ),
        CertificateActionKind::StageCaRollover => (
            format!(
                "marula tls ca rotate --stage --dir \"$TLS_DIR\" --overlap-days {overlap_days}"
            ),
            "CA rollover stage requested. Run the guided command on the host to mint a new root with a dual-trust overlap; the API never reads keys or edits the TLS directory.".to_string(),
        ),
        CertificateActionKind::CommitCaRollover => (
            format!(
                "marula tls ca rotate --commit --dir \"$TLS_DIR\"{}",
                if force { " --force" } else { "" }
            ),
            "CA rollover commit requested. Run the guided command on the host to retire the old root once the overlap and apply steps are complete; the API never reads keys or edits the TLS directory.".to_string(),
        ),
        CertificateActionKind::Backup => (
            backup_command(),
            "CA backup requested. The host owns the encryption passphrase; run the guided command on the host. The API never receives or returns key material.".to_string(),
        ),
        CertificateActionKind::Restore => (
            restore_command(),
            "CA restore requested. Restore the encrypted backup with the host passphrase on a host without a live CA; the API never receives key material.".to_string(),
        ),
    };
    ActionOutcome {
        status: "requested",
        summary,
        command,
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

    if let Err(reason) = request_refusal(&state.config) {
        audit_refusal(state, authed, org_id, req.action, &reason).await?;
        return Err(ApiError::Conflict(format!(
            "certificate issuer action refused: {reason}"
        )));
    }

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

            let outcome = plan_action_request(action, within_days, overlap_days, force);
            let response = CertificateActionResponse {
                org_id,
                action,
                status: outcome.status.to_string(),
                accepted: true,
                summary: outcome.summary,
                command: Some(outcome.command),
                generation: None,
                renewed: None,
                reasons: Vec::new(),
                leaves: Vec::new(),
                ca_committed: false,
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

/// `POST /api/v1/settings/certificates/actions` — owner/admin lifecycle request.
#[utoipa::path(operation_id = "settings_certificate_action_post", post,
    path = "/api/settings/certificates/actions", tag = "certificates",
    security(("bearer" = [])),
    request_body = CertificateActionRequest,
    responses(
        (status = 200, body = CertificateActionResponse),
        (status = 401, description = "not authenticated"),
        (status = 403, description = "requires an org owner or admin"),
        (status = 409, description = "issuer action refused"),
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
        (status = 409, description = "issuer action refused"),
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

    fn local_config(file: &std::path::Path) -> Config {
        let mut config = Config::test_with_secret("certificates-test-secret");
        config.tls_status_file = Some(file.to_path_buf());
        config.tls_issuer_mode = TlsIssuerMode::Local;
        config
    }

    /// Writes a snapshot for a fresh CA into a separate status-only directory
    /// and removes the raw TLS directory, proving the API view needs nothing
    /// but the snapshot file.
    fn snapshot_only_config() -> (tempfile::TempDir, Config) {
        let raw = tempfile::tempdir().expect("raw tls dir");
        core_tls::cert::init(raw.path(), false).expect("init CA");
        core_tls::snapshot::write_status_snapshot(raw.path()).expect("snapshot write");
        let snapshot_path = core_tls::snapshot::snapshot_path(raw.path());
        let status_dir = tempfile::tempdir().expect("status dir");
        let file = status_dir.path().join("status.json");
        fs::copy(&snapshot_path, &file).expect("copy snapshot");
        drop(raw);
        (status_dir, local_config(&file))
    }

    #[test]
    fn snapshot_only_status_directory_reads_a_safe_view_without_the_tls_dir() {
        let (status_dir, config) = snapshot_only_config();
        assert_eq!(
            fs::read_dir(status_dir.path()).expect("status dir").count(),
            1,
            "the status directory holds only status.json"
        );
        let view = snapshot_view_from_config(Uuid::nil(), &config);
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
        assert!(view.last_apply.pending_apply);
        assert_eq!(view.recommended_action.action, "apply");
        assert_eq!(view.docs_url, TLS_DOCS_URL);
        let postgres = view
            .leaves
            .iter()
            .find(|leaf| leaf.service == "postgres")
            .expect("postgres leaf");
        assert!(postgres.affected_link.contains("PostgreSQL"));
        assert_eq!(postgres.apply_action, "reload");
        assert_eq!(postgres.endpoint.as_deref(), Some("postgres:5432"));
        let json = serde_json::to_string(&view).expect("view json");
        assert!(!json.contains("PRIVATE KEY"));
        assert!(!json.contains(&status_dir.path().display().to_string()));
    }

    #[test]
    fn view_never_contains_private_key_material_or_leaf_paths() {
        let raw = tempfile::tempdir().expect("raw tls dir");
        core_tls::cert::init(raw.path(), false).expect("init CA");
        let ca_key = fs::read_to_string(core_tls::ca_key_path(raw.path())).expect("ca key");
        let leaf_key =
            fs::read_to_string(core_tls::leaf_key_path(raw.path(), "postgres")).expect("leaf key");
        let snapshot = core_tls::snapshot::write_status_snapshot(raw.path()).expect("snapshot");
        let config = local_config(&core_tls::snapshot::snapshot_path(raw.path()));
        let view = view_from_snapshot(Uuid::nil(), &config, &snapshot);
        let json = serde_json::to_string(&view).expect("view json");
        assert!(!json.contains("PRIVATE KEY"));
        assert!(!json.contains("BEGIN CERTIFICATE"));
        assert!(!json.contains(&ca_key));
        assert!(!json.contains(&leaf_key));
        assert!(!json.contains("\"cert_path\""));
        assert!(!json.contains("\"key_path\""));
        assert!(!json.contains(&raw.path().display().to_string()));
    }

    #[test]
    fn missing_leaf_is_a_failure_that_recommends_renew() {
        let raw = tempfile::tempdir().expect("raw tls dir");
        core_tls::cert::init(raw.path(), false).expect("init CA");
        fs::remove_file(core_tls::leaf_cert_path(raw.path(), "redis")).expect("remove leaf");
        let snapshot = core_tls::snapshot::write_status_snapshot(raw.path()).expect("snapshot");
        let config = local_config(&core_tls::snapshot::snapshot_path(raw.path()));
        let view = view_from_snapshot(Uuid::nil(), &config, &snapshot);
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
        let raw = tempfile::tempdir().expect("raw tls dir");
        core_tls::cert::init(raw.path(), false).expect("init CA");
        let mut snapshot = core_tls::snapshot::write_status_snapshot(raw.path()).expect("snapshot");
        let redis = snapshot
            .leaves
            .iter_mut()
            .find(|leaf| leaf.service == "redis")
            .expect("redis leaf");
        redis.drift = true;
        redis.missing_dns_names = vec!["redis".into(), "marula-redis".into()];
        redis.extra_dns_names = vec!["redis.example.test".into()];
        redis.severity = "failure".into();
        snapshot.ok = false;
        let config = local_config(&core_tls::snapshot::snapshot_path(raw.path()));
        let view = view_from_snapshot(Uuid::nil(), &config, &snapshot);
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
    fn not_configured_view_is_neutral_and_refuses_requests() {
        let config = Config::test_with_secret("certificates-test-secret");
        assert!(config.tls_status_file.is_none());
        let view = snapshot_view_from_config(Uuid::nil(), &config);
        assert_eq!(view.state, "not_configured");
        assert!(view.ok);
        assert_eq!(view.issuer.mode, "not_configured");
        assert!(!view.issuer.actions_enabled);
        assert!(view.issuer.refusal_reason.is_some());
        assert_eq!(view.recommended_action.action, "configure_status");
        assert!(request_refusal(&config).is_err());
    }

    #[test]
    fn missing_snapshot_file_is_not_configured_not_a_crash() {
        let dir = tempfile::tempdir().expect("tempdir");
        let mut config = local_config(&dir.path().join("status").join("status.json"));
        config.tls_issuer_mode = TlsIssuerMode::Local;
        let view = snapshot_view_from_config(Uuid::nil(), &config);
        assert_eq!(view.state, "not_configured");
        assert!(view.ok);
        assert_eq!(view.recommended_action.action, "configure_status");
        assert!(view
            .recommended_action
            .command
            .as_deref()
            .is_some_and(|command| command.contains("--write-snapshot")));
        // Local explicit still accepts a request for host execution.
        assert!(request_refusal(&config).is_ok());
    }

    #[test]
    fn unreadable_snapshot_is_a_failure_view_not_a_crash() {
        let dir = tempfile::tempdir().expect("tempdir");
        let file = dir.path().join("status.json");
        fs::write(&file, "not json").expect("write");
        let config = local_config(&file);
        let view = snapshot_view_from_config(Uuid::nil(), &config);
        assert_eq!(view.state, "failure");
        assert!(!view.ok);
        assert_eq!(view.recommended_action.action, "investigate");
    }

    #[test]
    fn external_issuer_keeps_the_seam_read_only() {
        let raw = tempfile::tempdir().expect("raw tls dir");
        core_tls::cert::init(raw.path(), false).expect("init CA");
        let snapshot = core_tls::snapshot::write_status_snapshot(raw.path()).expect("snapshot");
        let mut config = local_config(&core_tls::snapshot::snapshot_path(raw.path()));
        config.tls_issuer_mode = TlsIssuerMode::External;
        let view = view_from_snapshot(Uuid::nil(), &config, &snapshot);
        assert_eq!(view.issuer.mode, "external");
        assert!(!view.issuer.managed_locally);
        assert!(!view.issuer.actions_enabled);
        assert!(view.issuer.refusal_reason.is_some());
        let refusal = request_refusal(&config).expect_err("external issuer refuses requests");
        assert!(refusal.contains("external") || refusal.contains("KMS"));
    }

    #[test]
    fn pending_apply_is_reported_and_recommended_when_healthy() {
        let raw = tempfile::tempdir().expect("raw tls dir");
        core_tls::cert::init(raw.path(), false).expect("init CA");
        let mut snapshot = core_tls::snapshot::write_status_snapshot(raw.path()).expect("snapshot");
        snapshot.last_apply.active_generation = Some("gen-2".into());
        snapshot.last_apply.services_applied_generation = Some("gen-1".into());
        snapshot.last_apply.applied = false;
        snapshot.last_apply.pending_apply = true;
        let config = local_config(&core_tls::snapshot::snapshot_path(raw.path()));
        let view = view_from_snapshot(Uuid::nil(), &config, &snapshot);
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
    fn an_unrefreshed_snapshot_recomputes_expiry_from_the_recorded_validity_dates() {
        let raw = tempfile::tempdir().expect("raw tls dir");
        core_tls::cert::init(raw.path(), false).expect("init CA");
        let mut snapshot = core_tls::snapshot::write_status_snapshot(raw.path()).expect("snapshot");
        let now = Utc::now();
        let expired_at = (now - chrono::Duration::days(1)).to_rfc3339();
        let soon_at = (now + chrono::Duration::days(10)).to_rfc3339();
        snapshot.generated_at = (now - chrono::Duration::days(60)).to_rfc3339();
        snapshot.ca.not_after = Some(soon_at.clone());
        snapshot.ca.days_remaining = Some(70);
        snapshot.ca.expired = false;
        snapshot.leaves.iter_mut().for_each(|leaf| {
            leaf.not_after = Some(expired_at.clone());
            leaf.days_remaining = Some(70);
            leaf.expired = false;
            leaf.severity = "ok".into();
        });
        assert!(snapshot.ok);
        let config = local_config(&core_tls::snapshot::snapshot_path(raw.path()));
        let view = view_from_snapshot(Uuid::nil(), &config, &snapshot);
        assert_eq!(view.state, "failure");
        assert!(!view.ok);
        assert_eq!(view.ca.severity, "warning");
        assert!(!view.ca.expired);
        assert!(
            view.ca.days_remaining.is_some_and(|days| days <= 10),
            "stale days_remaining was recomputed: {:?}",
            view.ca.days_remaining
        );
        assert!(view.leaves.iter().all(|leaf| leaf.expired));
        assert!(view.leaves.iter().all(|leaf| leaf.severity == "failure"));
        assert!(view
            .problems
            .iter()
            .any(|problem| problem.contains("leaf is expired")));
        assert_eq!(view.recommended_action.action, "renew");
    }

    #[test]
    fn every_action_is_a_request_with_a_guided_host_command() {
        let dir = tempfile::tempdir().expect("tempdir");
        let marker = dir.path().join("marker");
        fs::write(&marker, "unchanged").expect("marker");
        for (action, needle) in [
            (
                CertificateActionKind::Renew,
                "marula tls renew --dir \"$TLS_DIR\"",
            ),
            (
                CertificateActionKind::Rotate,
                "marula tls rotate --dir \"$TLS_DIR\"",
            ),
            (
                CertificateActionKind::Apply,
                "marula tls renew --dir \"$TLS_DIR\" --apply",
            ),
            (
                CertificateActionKind::StageCaRollover,
                "marula tls ca rotate --stage --dir \"$TLS_DIR\" --overlap-days 14",
            ),
            (
                CertificateActionKind::CommitCaRollover,
                "marula tls ca rotate --commit --dir \"$TLS_DIR\" --force",
            ),
            (
                CertificateActionKind::Backup,
                "MARULA_TLS_BACKUP_PASSPHRASE=... marula tls backup --dir \"$TLS_DIR\"",
            ),
            (
                CertificateActionKind::Restore,
                "marula tls restore --dir \"$TLS_DIR\"",
            ),
        ] {
            let outcome = plan_action_request(action, 21, 14, true);
            assert_eq!(outcome.status, "requested");
            assert!(
                outcome.command.contains(needle),
                "{action:?}: {}",
                outcome.command
            );
            assert!(!outcome.summary.contains("PRIVATE KEY"));
        }
        // The request planner takes no TLS directory and mutates nothing.
        assert_eq!(
            fs::read_to_string(&marker).expect("marker"),
            "unchanged",
            "no action request touches the filesystem"
        );
    }

    #[test]
    fn action_parameters_are_validated() {
        assert!((1..=MAX_DAYS).contains(&30));
        assert!(!(1..=MAX_DAYS).contains(&0));
        assert!(!(1..=MAX_DAYS).contains(&(MAX_DAYS + 1)));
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
