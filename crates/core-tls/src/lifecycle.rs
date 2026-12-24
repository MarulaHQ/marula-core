//! Certificate lifecycle: status, renewal, root rollover, and CA backup.
//!
//! Purpose: answer whether the internal certificates are valid, when they
//! expire and whether they still name the services in the shipped inventory;
//! renew leaves inside the renewal window without touching the root; replace
//! the root through a staged dual-trust window; and back up or restore the CA
//! pair without ever printing private key material.

use std::collections::BTreeSet;
use std::fs;
use std::io::Write as _;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};
use time::format_description::well_known::Rfc3339;
use time::OffsetDateTime;

use crate::cert::{
    active_generation_root, bundle_pem, ca_cert_path, ca_key_path, cert_public_raw,
    current_generation_id, ensure_private_dir, generate_ca_at, is_generation_id, issue_all_into_at,
    leaf_cert_path, leaf_key_path, load_ca, lock_generations, pem_cert_blocks, prune_generations,
    public_root_count, rotate_generation_at_locked, stage_generation, to_generation,
    write_certificate, write_private, write_staging, Error, Generation, LoadedCa, Rotation,
    BUNDLE_FILE, CA_CERT_FILE, CA_KEY_FILE, DEFAULT_RENEW_WITHIN_DAYS, GENERATIONS_DIR,
    PREVIOUS_CA_FILE, RENEWAL_FILE, ROLLOVER_FILE, SCHEDULE_FILE, SERVICES,
};
use rcgen::{Issuer, KeyPair};

/// The severity of one certificate check.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Severity {
    #[default]
    Ok,
    Warning,
    Failure,
}

impl Severity {
    fn worst(self, other: Self) -> Self {
        match (self, other) {
            (Self::Failure, _) | (_, Self::Failure) => Self::Failure,
            (Self::Warning, _) | (_, Self::Warning) => Self::Warning,
            _ => Self::Ok,
        }
    }
}

/// What the active root CA looks like from the host directory.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CaStatus {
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
    pub error: Option<String>,
    #[serde(skip)]
    severity: Severity,
}

/// Whether `bundle.crt` is the public roots followed by the internal CA(s).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct BundleStatus {
    pub present: bool,
    pub ok: bool,
    pub carries_ca: bool,
    pub carries_previous_ca: bool,
    pub error: Option<String>,
}

/// One service leaf and its drift against the shipped inventory.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct LeafStatus {
    pub service: String,
    pub cert_path: String,
    pub key_path: String,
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
    pub severity: Severity,
    pub error: Option<String>,
}

impl LeafStatus {
    /// Whether this leaf makes the directory unsafe to serve.
    pub fn is_failure(&self) -> bool {
        self.severity == Severity::Failure
    }

    fn needs_renewal(&self, within_days: i64) -> bool {
        !self.present
            || !self.key_present
            || !self.key_matches_cert
            || self.error.is_some()
            || self.expired
            || self.not_yet_valid
            || !self.verifies_against_ca
            || self.drift
            || self.days_remaining.is_some_and(|days| days <= within_days)
    }
}

/// Staged or committed CA rollover metadata.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RolloverRecord {
    /// `staged` during the dual-trust window, `committed` after cutover.
    pub state: String,
    pub old_fingerprint: String,
    pub new_fingerprint: String,
    pub staged_at: String,
    pub commit_after: String,
    pub committed_at: Option<String>,
}

/// What `marula tls status` reports about a rollover.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RolloverStatus {
    /// `none`, `staged`, or `committed`.
    pub state: String,
    pub old_fingerprint: Option<String>,
    pub new_fingerprint: Option<String>,
    pub staged_at: Option<String>,
    pub commit_after: Option<String>,
    pub committed_at: Option<String>,
    pub due: bool,
}

/// The installed renewal schedule, as the installer recorded it.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct ScheduleInfo {
    pub schedule: String,
    pub runner: String,
    pub command: String,
}

/// The last renewal result, written by `marula tls renew`.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct RenewalRecord {
    pub last_run: String,
    pub result: String,
    pub summary: String,
    pub renewed: bool,
    #[serde(default)]
    pub ca_committed: bool,
}

/// The generation and active root the running services last loaded.
///
/// Kept beside the install rather than inside a generation: it describes what
/// the stack accepted, which can legitimately lag the host publication while
/// an apply is in flight or after a failed one.
#[derive(Debug, Clone, Serialize, Deserialize)]
struct AppliedState {
    generation: String,
    #[serde(default)]
    root_fingerprint: Option<String>,
}

const APPLIED_FILE: &str = "services-applied.json";

fn read_applied(dir: &Path) -> Option<AppliedState> {
    let text = fs::read_to_string(dir.join(APPLIED_FILE)).ok()?;
    let state: AppliedState = serde_json::from_str(&text).ok()?;
    if !is_generation_id(&state.generation)
        || !dir.join(GENERATIONS_DIR).join(&state.generation).is_dir()
    {
        return None;
    }
    Some(state)
}

fn generation_root_fingerprint(dir: &Path, generation: &str) -> Option<String> {
    let root = dir.join(GENERATIONS_DIR).join(generation);
    let text = fs::read_to_string(ca_cert_path(&root)).ok()?;
    fingerprint_pem(&text).ok()
}

/// Record the generation and active root the running services accepted.
pub fn record_services_applied(dir: &Path) -> Result<(), Error> {
    ensure_private_dir(dir)?;
    let generation = current_generation_id(dir).ok_or_else(|| Error::MissingGeneration {
        dir: dir.to_path_buf(),
        id: "current".to_string(),
    })?;
    let state = AppliedState {
        root_fingerprint: generation_root_fingerprint(dir, &generation),
        generation,
    };
    write_json_file(&dir.join(APPLIED_FILE), &state)
}

/// The generation the running services last accepted, when one is recorded and
/// still present on disk.
pub fn services_applied_generation(dir: &Path) -> Option<String> {
    read_applied(dir).map(|state| state.generation)
}

/// The generation `dir/current` points at, when the layout has one.
pub fn active_generation_id(dir: &Path) -> Option<String> {
    current_generation_id(dir)
}

fn record_stage_baseline_applied(
    dir: &Path,
    previous: Option<&str>,
    had_applied: bool,
) -> Result<(), Error> {
    if had_applied {
        return Ok(());
    }
    if let Some(previous) = previous {
        let state = AppliedState {
            generation: previous.to_string(),
            root_fingerprint: generation_root_fingerprint(dir, previous),
        };
        write_json_file(&dir.join(APPLIED_FILE), &state)?;
    }
    Ok(())
}

fn rollover_ready_for_auto_commit(dir: &Path, record: &RolloverRecord) -> bool {
    read_applied(dir)
        .and_then(|state| state.root_fingerprint)
        .is_some_and(|fingerprint| fingerprint == record.new_fingerprint)
}

/// Whether the staged rollover may be retired by an unattended renewal: the
/// services must have been applied after staging so they load the new root.
pub fn rollover_ready_to_commit(dir: &Path) -> bool {
    let Some(record) = read_rollover(dir) else {
        return false;
    };
    record.state == "staged" && rollover_ready_for_auto_commit(dir, &record)
}

/// The full certificate status of one host directory.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Status {
    pub dir: String,
    /// False when any failure was found.
    pub ok: bool,
    pub has_warnings: bool,
    pub ca: CaStatus,
    pub bundle: BundleStatus,
    pub leaves: Vec<LeafStatus>,
    pub rollover: RolloverStatus,
    pub schedule: Option<ScheduleInfo>,
    pub last_renewal: Option<RenewalRecord>,
    pub problems: Vec<String>,
    pub fix_command: String,
}

impl Status {
    /// Whether the leaf set should be reissued inside `within_days`.
    pub fn needs_renewal(&self, within_days: i64) -> bool {
        if !self.ca.present || !self.ca.key_matches_cert {
            return false;
        }
        self.leaves
            .iter()
            .any(|leaf| leaf.needs_renewal(within_days))
            || !self.bundle.ok
    }

    /// Every reason a renewal is needed, in operator language.
    pub fn renewal_reasons(&self, within_days: i64) -> Vec<String> {
        let mut reasons = Vec::new();
        for leaf in &self.leaves {
            if !leaf.present {
                reasons.push(format!("{}: leaf is missing", leaf.service));
            } else if !leaf.key_present {
                reasons.push(format!("{}: private key is missing", leaf.service));
            } else if !leaf.key_matches_cert {
                reasons.push(format!(
                    "{}: private key does not match the certificate",
                    leaf.service
                ));
            } else if leaf.error.is_some() {
                reasons.push(format!(
                    "{}: unreadable ({})",
                    leaf.service,
                    leaf.error.as_deref().unwrap_or("unknown error")
                ));
            } else if leaf.expired {
                reasons.push(format!("{}: expired", leaf.service));
            } else if leaf.not_yet_valid {
                reasons.push(format!("{}: not valid yet", leaf.service));
            } else if !leaf.verifies_against_ca {
                reasons.push(format!("{}: does not verify against the CA", leaf.service));
            } else if leaf.drift {
                reasons.push(format!(
                    "{}: SAN drift (missing: {}; extra: {})",
                    leaf.service,
                    join_or_none(&leaf.missing_dns_names),
                    join_or_none(&leaf.extra_dns_names)
                ));
            } else if leaf.days_remaining.is_some_and(|days| days <= within_days) {
                reasons.push(format!(
                    "{}: expires in {} day(s)",
                    leaf.service,
                    leaf.days_remaining.unwrap_or(0)
                ));
            }
        }
        if !self.bundle.ok {
            reasons.push(
                self.bundle
                    .error
                    .clone()
                    .unwrap_or_else(|| "bundle.crt is missing the internal CA".to_string()),
            );
        }
        reasons
    }

    /// The smallest remaining leaf lifetime, for a one-line summary.
    pub fn min_leaf_days(&self) -> Option<i64> {
        self.leaves
            .iter()
            .filter_map(|leaf| leaf.days_remaining)
            .min()
    }
}

fn join_or_none(names: &[String]) -> String {
    if names.is_empty() {
        "none".to_string()
    } else {
        names.join(", ")
    }
}

/// Status of `dir` at the current time and the default renewal window.
pub fn status(dir: &Path) -> Status {
    status_at(dir, OffsetDateTime::now_utc(), DEFAULT_RENEW_WITHIN_DAYS)
}

/// Status of `dir` at a fixed clock. `within_days` is the warning window.
///
/// The generation lock is taken when it can be, and every read below resolves
/// one `current` generation up front, so status never mixes files from two
/// generations during a concurrent rotation.
pub fn status_at(dir: &Path, now: OffsetDateTime, within_days: i64) -> Status {
    // Status is read-only: never create or tighten the directory just to take
    // its lock. An existing directory is protected for the whole snapshot.
    let _lock = if dir.is_dir() {
        lock_generations(dir).ok()
    } else {
        None
    };
    status_at_locked(dir, now, within_days)
}

/// Status while the caller already holds the generation lock (or accepts the
/// best-effort snapshot when the directory is not usable).
pub(crate) fn status_at_locked(dir: &Path, now: OffsetDateTime, within_days: i64) -> Status {
    let read_root = active_generation_root(dir);
    let mut problems = Vec::new();
    let (ca, ca_certs) = ca_status(dir, &read_root, now, &mut problems);
    let bundle = bundle_status(
        dir,
        &read_root,
        ca.fingerprint_sha256.as_deref(),
        &ca.previous_fingerprints,
        &mut problems,
    );
    let leaves = leaf_statuses(dir, &read_root, now, within_days, &ca_certs, &mut problems);
    let rollover = rollover_status(&read_root, now);
    let schedule = read_schedule(dir);
    let last_renewal = read_renewal(dir);

    let mut severity = Severity::Ok;
    if ca.severity == Severity::Failure || !bundle.ok {
        severity = Severity::Failure;
    }
    for leaf in &leaves {
        severity = severity.worst(leaf.severity);
    }
    if !ca.expired
        && !ca.not_yet_valid
        && ca
            .days_remaining
            .is_some_and(|days| days <= DEFAULT_RENEW_WITHIN_DAYS)
    {
        severity = severity.worst(Severity::Warning);
    }
    let fix_command = if !ca.present {
        format!("marula tls init --dir {}", dir.display())
    } else if !ca.key_matches_cert || ca.expired || ca.not_yet_valid {
        format!("marula tls ca rotate --stage --dir {}", dir.display())
    } else {
        format!("marula tls renew --dir {}", dir.display())
    };
    Status {
        dir: dir.display().to_string(),
        ok: severity != Severity::Failure,
        has_warnings: severity == Severity::Warning,
        ca,
        bundle,
        leaves,
        rollover,
        schedule,
        last_renewal,
        problems,
        fix_command,
    }
}

fn ca_status(
    dir: &Path,
    read_root: &Path,
    now: OffsetDateTime,
    problems: &mut Vec<String>,
) -> (CaStatus, Vec<Vec<u8>>) {
    let mut status = CaStatus {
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
        error: None,
        severity: Severity::Failure,
    };
    let cert_path = ca_cert_path(dir);
    let key_path = ca_key_path(dir);
    let cert_text = match snapshot_read(dir, read_root, CA_CERT_FILE) {
        Ok(text) => text,
        Err(error) => {
            status.error = Some(format!(
                "{} is missing or unreadable: {error}",
                cert_path.display()
            ));
            problems.push(status.error.clone().unwrap_or_default());
            return (status, Vec::new());
        }
    };
    let certs = match pem_cert_blocks(&cert_text) {
        Ok(certs) if !certs.is_empty() => certs,
        Ok(_) => {
            status.error = Some(format!("{} holds no certificate", cert_path.display()));
            problems.push(status.error.clone().unwrap_or_default());
            return (status, Vec::new());
        }
        Err(error) => {
            status.error = Some(error.to_string());
            problems.push(error.to_string());
            return (status, Vec::new());
        }
    };
    let ders: Vec<Vec<u8>> = certs.iter().map(|(_, der)| der.clone()).collect();
    let key_pem = snapshot_read(dir, read_root, CA_KEY_FILE);
    let active_idx = match &key_pem {
        Ok(text) => match KeyPair::from_pem(text) {
            Ok(key) => {
                let raw = key.public_key_raw().to_vec();
                let found = certs.iter().position(|(_, der)| {
                    cert_public_raw(der).ok().as_deref() == Some(raw.as_slice())
                });
                match found {
                    Some(index) => {
                        status.key_matches_cert = true;
                        index
                    }
                    None => {
                        status.error = Some(format!(
                            "{} does not match any certificate in {}",
                            key_path.display(),
                            cert_path.display()
                        ));
                        problems.push(status.error.clone().unwrap_or_default());
                        0
                    }
                }
            }
            Err(error) => {
                status.error = Some(format!(
                    "{} is not a usable private key: {error}",
                    key_path.display()
                ));
                problems.push(status.error.clone().unwrap_or_default());
                0
            }
        },
        Err(error) => {
            status.error = Some(format!(
                "{} is missing or unreadable: {error}",
                key_path.display()
            ));
            problems.push(status.error.clone().unwrap_or_default());
            0
        }
    };
    status.present = true;
    let active_der = &ders[active_idx];
    status.fingerprint_sha256 = Some(sha256_hex(active_der));
    for (index, (_, der)) in certs.iter().enumerate() {
        if index != active_idx {
            status.previous_fingerprints.push(sha256_hex(der));
        }
    }
    if let Ok((_, cert)) = x509_parser::parse_x509_certificate(active_der) {
        let c = cert;
        status.subject = Some(common_name(&c));
        let (not_before, not_after) = validity(&c);
        status.not_before = Some(format_time(not_before));
        status.not_after = Some(format_time(not_after));
        let days = days_between(now, not_after);
        status.days_remaining = Some(days);
        status.expired = now >= not_after;
        status.not_yet_valid = now < not_before;
        if status.expired {
            problems.push(format!(
                "the internal CA {} expired {}",
                status
                    .fingerprint_sha256
                    .as_deref()
                    .unwrap_or("unknown")
                    .chars()
                    .take(12)
                    .collect::<String>(),
                status.not_after.as_deref().unwrap_or("unknown")
            ));
        }
    } else {
        status.error = Some(format!(
            "{} is not a valid X.509 certificate",
            cert_path.display()
        ));
        problems.push(status.error.clone().unwrap_or_default());
    }
    if status.key_matches_cert && !status.expired && !status.not_yet_valid {
        status.severity = if status
            .days_remaining
            .is_some_and(|days| days <= DEFAULT_RENEW_WITHIN_DAYS)
        {
            Severity::Warning
        } else {
            Severity::Ok
        };
    }
    (status, ders)
}

fn bundle_status(
    dir: &Path,
    read_root: &Path,
    active_fingerprint: Option<&str>,
    previous_fingerprints: &[String],
    problems: &mut Vec<String>,
) -> BundleStatus {
    let path = dir.join(BUNDLE_FILE);
    let mut status = BundleStatus {
        present: false,
        ok: false,
        carries_ca: false,
        carries_previous_ca: false,
        error: None,
    };
    let text = match snapshot_read(dir, read_root, BUNDLE_FILE) {
        Ok(text) => text,
        Err(error) => {
            status.error = Some(format!(
                "{} is missing or unreadable: {error}",
                path.display()
            ));
            problems.push(status.error.clone().unwrap_or_default());
            return status;
        }
    };
    status.present = true;
    let blocks = match pem_cert_blocks(&text) {
        Ok(blocks) => blocks.into_iter().map(|(_, der)| der).collect::<Vec<_>>(),
        Err(error) => {
            status.error = Some(format!("{} is not usable PEM: {error}", path.display()));
            problems.push(status.error.clone().unwrap_or_default());
            return status;
        }
    };
    let public = public_root_count();
    let public_ok = blocks.len() >= public
        && blocks
            .iter()
            .take(public)
            .zip(webpki_root_certs::TLS_SERVER_ROOT_CERTS.iter())
            .all(|(block, expected)| block.as_slice() == expected.as_ref());
    if !public_ok {
        status.error = Some(format!(
            "{} does not start with the {} public roots",
            path.display(),
            public
        ));
        problems.push(status.error.clone().unwrap_or_default());
        return status;
    }
    let internal_hashes: Vec<String> = blocks[public..].iter().map(|der| sha256_hex(der)).collect();
    status.carries_ca =
        active_fingerprint.is_some_and(|fp| internal_hashes.iter().any(|h| h == fp));
    status.carries_previous_ca = !previous_fingerprints.is_empty()
        && previous_fingerprints
            .iter()
            .all(|fp| internal_hashes.iter().any(|h| h == fp));
    let previous_ok = previous_fingerprints.is_empty() || status.carries_previous_ca;
    let expected_count = 1 + previous_fingerprints.len();
    if status.carries_ca
        && previous_ok
        && internal_hashes.len() == expected_count
        && blocks.len() == public + expected_count
    {
        status.ok = true;
    } else if !status.carries_ca {
        status.error = Some(format!(
            "{} does not carry the internal CA after the public roots",
            path.display()
        ));
        problems.push(status.error.clone().unwrap_or_default());
    } else if !previous_ok {
        status.error = Some(format!(
            "{} does not carry the previous root during the rollover overlap",
            path.display()
        ));
        problems.push(status.error.clone().unwrap_or_default());
    } else {
        status.error = Some(format!(
            "{} carries {} internal CA(s), expected {}",
            path.display(),
            internal_hashes.len(),
            expected_count
        ));
        problems.push(status.error.clone().unwrap_or_default());
    }
    status
}

fn leaf_statuses(
    dir: &Path,
    read_root: &Path,
    now: OffsetDateTime,
    within_days: i64,
    ca_ders: &[Vec<u8>],
    problems: &mut Vec<String>,
) -> Vec<LeafStatus> {
    let mut out = Vec::with_capacity(SERVICES.len());
    for service in SERVICES {
        let cert_path = leaf_cert_path(dir, service.name);
        let key_path = leaf_key_path(dir, service.name);
        let cert_name = format!("{}.crt", service.name);
        let key_name = format!("{}.key", service.name);
        let expected: Vec<String> = service.dns_names.iter().map(|s| (*s).to_owned()).collect();
        let mut leaf = LeafStatus {
            service: service.name.to_string(),
            cert_path: cert_path.display().to_string(),
            key_path: key_path.display().to_string(),
            present: false,
            key_present: snapshot_exists(dir, read_root, &key_name),
            key_matches_cert: false,
            subject: None,
            dns_names: Vec::new(),
            expected_dns_names: expected,
            missing_dns_names: Vec::new(),
            extra_dns_names: Vec::new(),
            drift: false,
            not_before: None,
            not_after: None,
            days_remaining: None,
            expired: false,
            not_yet_valid: false,
            verifies_against_ca: false,
            fingerprint_sha256: None,
            severity: Severity::Ok,
            error: None,
        };
        let text = match snapshot_read(dir, read_root, &cert_name) {
            Ok(text) => {
                leaf.present = true;
                text
            }
            Err(error) => {
                leaf.error = Some(format!("missing or unreadable: {error}"));
                leaf.severity = Severity::Failure;
                problems.push(format!(
                    "{} leaf {}: {}",
                    service.name,
                    cert_path.display(),
                    error
                ));
                out.push(leaf);
                continue;
            }
        };
        let blocks = match pem_cert_blocks(&text) {
            Ok(blocks) if !blocks.is_empty() => blocks,
            Ok(_) => {
                leaf.error = Some("no certificate block".to_string());
                leaf.severity = Severity::Failure;
                problems.push(format!("{} leaf has no certificate block", service.name));
                out.push(leaf);
                continue;
            }
            Err(error) => {
                leaf.error = Some(error.to_string());
                leaf.severity = Severity::Failure;
                problems.push(format!("{} leaf: {error}", service.name));
                out.push(leaf);
                continue;
            }
        };
        let der = blocks[0].1.clone();
        leaf.fingerprint_sha256 = Some(sha256_hex(&der));
        if leaf.key_present {
            leaf.key_matches_cert = snapshot_read(dir, read_root, &key_name)
                .ok()
                .and_then(|text| KeyPair::from_pem(&text).ok())
                .and_then(|key| {
                    cert_public_raw(&der)
                        .ok()
                        .map(|raw| key.public_key_raw().to_vec() == raw)
                })
                .unwrap_or(false);
        }
        let parsed = match x509_parser::parse_x509_certificate(&der) {
            Ok((_, cert)) => cert,
            Err(error) => {
                leaf.error = Some(format!("not X.509: {error}"));
                leaf.severity = Severity::Failure;
                problems.push(format!(
                    "{} leaf: {}",
                    service.name,
                    leaf.error.clone().unwrap_or_default()
                ));
                out.push(leaf);
                continue;
            }
        };
        leaf.subject = Some(common_name(&parsed));
        leaf.dns_names = dns_names(&parsed);
        let actual: BTreeSet<&str> = leaf.dns_names.iter().map(String::as_str).collect();
        let wanted: BTreeSet<&str> = leaf.expected_dns_names.iter().map(String::as_str).collect();
        leaf.missing_dns_names = wanted
            .difference(&actual)
            .map(|s| (*s).to_owned())
            .collect();
        leaf.extra_dns_names = actual
            .difference(&wanted)
            .map(|s| (*s).to_owned())
            .collect();
        leaf.drift = !leaf.missing_dns_names.is_empty() || !leaf.extra_dns_names.is_empty();
        let (not_before, not_after) = validity(&parsed);
        leaf.not_before = Some(format_time(not_before));
        leaf.not_after = Some(format_time(not_after));
        leaf.days_remaining = Some(days_between(now, not_after));
        leaf.expired = now >= not_after;
        leaf.not_yet_valid = now < not_before;
        leaf.verifies_against_ca = ca_ders.iter().any(|ca_der| {
            x509_parser::parse_x509_certificate(ca_der)
                .ok()
                .is_some_and(|(_, ca)| parsed.verify_signature(Some(ca.public_key())).is_ok())
        });

        let mut severity = Severity::Ok;
        if !leaf.key_present {
            severity = Severity::Failure;
            problems.push(format!("{} leaf private key is missing", service.name));
        } else if !leaf.key_matches_cert {
            severity = Severity::Failure;
            problems.push(format!(
                "{} leaf private key does not match the certificate or is not a usable key",
                service.name
            ));
        }
        if !leaf.verifies_against_ca {
            severity = Severity::Failure;
            problems.push(format!(
                "{} leaf does not verify against the internal CA",
                service.name
            ));
        }
        if leaf.drift {
            severity = Severity::Failure;
            problems.push(format!(
                "{} leaf SAN drift: missing [{}], extra [{}]",
                service.name,
                join_or_none(&leaf.missing_dns_names),
                join_or_none(&leaf.extra_dns_names)
            ));
        }
        if leaf.expired {
            severity = Severity::Failure;
            problems.push(format!("{} leaf is expired", service.name));
        } else if leaf.not_yet_valid {
            severity = Severity::Failure;
            problems.push(format!("{} leaf is not valid yet", service.name));
        } else if leaf.days_remaining.is_some_and(|days| days <= within_days) {
            severity = severity.worst(Severity::Warning);
            problems.push(format!(
                "{} leaf expires in {} day(s)",
                service.name,
                leaf.days_remaining.unwrap_or(0)
            ));
        }
        leaf.severity = severity;
        out.push(leaf);
    }
    out
}

fn rollover_status(read_root: &Path, now: OffsetDateTime) -> RolloverStatus {
    let record = read_rollover_at(read_root);
    match record {
        Some(record) if record.state == "staged" => {
            let due = parse_time(&record.commit_after).is_some_and(|at| now >= at);
            RolloverStatus {
                state: "staged".to_string(),
                old_fingerprint: Some(record.old_fingerprint),
                new_fingerprint: Some(record.new_fingerprint),
                staged_at: Some(record.staged_at),
                commit_after: Some(record.commit_after),
                committed_at: None,
                due,
            }
        }
        Some(record) => RolloverStatus {
            state: "committed".to_string(),
            old_fingerprint: Some(record.old_fingerprint),
            new_fingerprint: Some(record.new_fingerprint),
            staged_at: Some(record.staged_at),
            commit_after: Some(record.commit_after),
            committed_at: record.committed_at,
            due: false,
        },
        None => {
            let has_previous = read_root.join(PREVIOUS_CA_FILE).exists();
            RolloverStatus {
                state: if has_previous { "staged" } else { "none" }.to_string(),
                old_fingerprint: None,
                new_fingerprint: None,
                staged_at: None,
                commit_after: None,
                committed_at: None,
                due: false,
            }
        }
    }
}

fn read_rollover_at(root: &Path) -> Option<RolloverRecord> {
    let text = fs::read_to_string(root.join(ROLLOVER_FILE)).ok()?;
    serde_json::from_str(&text).ok()
}

fn read_rollover(dir: &Path) -> Option<RolloverRecord> {
    let root = active_generation_root(dir);
    read_rollover_at(&root).or_else(|| {
        if root == dir {
            None
        } else {
            read_rollover_at(dir)
        }
    })
}

/// Read one top-level file from the selected generation, while refusing a
/// missing top-level link: services and containers reach the generation only
/// through those stable names, so a deleted link is a real status failure even
/// though the generation still holds the bytes.
fn snapshot_read(dir: &Path, read_root: &Path, name: &str) -> std::io::Result<String> {
    if read_root != dir {
        let top = dir.join(name);
        std::fs::symlink_metadata(&top)?;
    }
    fs::read_to_string(read_root.join(name))
}

fn snapshot_exists(dir: &Path, read_root: &Path, name: &str) -> bool {
    if read_root != dir && std::fs::symlink_metadata(dir.join(name)).is_err() {
        return false;
    }
    read_root.join(name).is_file()
}

fn read_schedule(dir: &Path) -> Option<ScheduleInfo> {
    let text = fs::read_to_string(dir.join(SCHEDULE_FILE)).ok()?;
    serde_json::from_str(&text).ok()
}

fn read_renewal(dir: &Path) -> Option<RenewalRecord> {
    let text = fs::read_to_string(dir.join(RENEWAL_FILE)).ok()?;
    serde_json::from_str(&text).ok()
}

pub(crate) fn common_name(cert: &x509_parser::certificate::X509Certificate<'_>) -> String {
    cert.subject()
        .iter_common_name()
        .next()
        .and_then(|attribute| attribute.as_str().ok())
        .map(str::to_owned)
        .unwrap_or_else(|| cert.subject().to_string())
}

pub(crate) fn dns_names(cert: &x509_parser::certificate::X509Certificate<'_>) -> Vec<String> {
    let mut out = Vec::new();
    if let Ok(Some(san)) = cert.subject_alternative_name() {
        for name in &san.value.general_names {
            if let x509_parser::extensions::GeneralName::DNSName(dns) = name {
                out.push((*dns).to_owned());
            }
        }
    }
    out.sort();
    out.dedup();
    out
}

pub(crate) fn validity(
    cert: &x509_parser::certificate::X509Certificate<'_>,
) -> (OffsetDateTime, OffsetDateTime) {
    (
        cert.validity().not_before.to_datetime(),
        cert.validity().not_after.to_datetime(),
    )
}

pub(crate) fn format_time(at: OffsetDateTime) -> String {
    at.format(&Rfc3339).unwrap_or_else(|_| at.to_string())
}

fn days_between(now: OffsetDateTime, then: OffsetDateTime) -> i64 {
    (then - now).whole_days()
}

pub(crate) fn parse_time(text: &str) -> Option<OffsetDateTime> {
    OffsetDateTime::parse(text, &Rfc3339).ok()
}

pub(crate) fn sha256_hex(bytes: &[u8]) -> String {
    use sha2::{Digest as _, Sha256};
    hex::encode(Sha256::digest(bytes))
}

fn fingerprint_pem(pem: &str) -> Result<String, Error> {
    let blocks = pem_cert_blocks(pem)?;
    blocks
        .first()
        .map(|(_, der)| sha256_hex(der))
        .ok_or_else(|| Error::Malformed {
            path: PathBuf::new(),
            kind: "certificate",
            reason: "no CERTIFICATE block".to_string(),
        })
}

/// Write the renewal schedule the installer configured.
pub fn write_schedule(dir: &Path, schedule: &ScheduleInfo) -> Result<(), Error> {
    ensure_private_dir(dir)?;
    write_json_file(&dir.join(SCHEDULE_FILE), schedule)
}

fn write_json_file<T: Serialize>(path: &Path, value: &T) -> Result<(), Error> {
    let text = serde_json::to_string_pretty(value).map_err(|error| Error::Malformed {
        path: path.to_path_buf(),
        kind: "lifecycle metadata",
        reason: error.to_string(),
    })?;
    let temporary = path.with_extension(format!("tmp-{}", std::process::id()));
    write_certificate(&temporary, &format!("{text}\n"))?;
    fs::rename(&temporary, path).map_err(|source| Error::Io {
        action: "write",
        path: path.to_path_buf(),
        source,
    })?;
    Ok(())
}

/// What one renewal run did.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RenewOutcome {
    pub renewed: bool,
    pub summary: String,
    pub reasons: Vec<String>,
    pub leaves: Vec<String>,
    pub ca_committed: bool,
    #[serde(skip)]
    pub previous_generation: Option<String>,
    /// Set when the audit receipt for this renewal could not be written.
    pub audit_warning: Option<String>,
    /// Set when the monitoring certificate copy could not be refreshed; the
    /// private generation was still published and can be applied.
    #[serde(skip)]
    pub public_warning: Option<String>,
}

/// Renew the leaves inside `within_days`, or repair missing/expired/drifted
/// leaves. Never replaces the root. When a staged rollover's overlap has
/// elapsed, the old root is retired as part of the run.
pub fn renew(dir: &Path, within_days: i64, now: OffsetDateTime) -> Result<RenewOutcome, Error> {
    if !dir.is_dir() {
        return Err(Error::MissingCa {
            dir: dir.to_path_buf(),
        });
    }
    ensure_private_dir(dir)?;
    let _lock = lock_generations(dir)?;
    renew_locked(dir, within_days, now)
}

/// The renewal body for a caller that already holds the directory lock.
pub fn renew_locked(
    dir: &Path,
    within_days: i64,
    now: OffsetDateTime,
) -> Result<RenewOutcome, Error> {
    let status = status_at_locked(dir, now, within_days);
    if !status.ca.present {
        return Err(Error::MissingCa {
            dir: dir.to_path_buf(),
        });
    }
    if !status.ca.key_matches_cert {
        return Err(Error::CaPairMismatch {
            cert: ca_cert_path(dir),
            key: ca_key_path(dir),
        });
    }
    if status.ca.expired {
        return Err(Error::CaExpired {
            dir: dir.to_path_buf(),
            when: status
                .ca
                .not_after
                .clone()
                .unwrap_or_else(|| "recently".to_string()),
        });
    }
    let reasons = status.renewal_reasons(within_days);
    // The generation a failed apply must return to is the one services
    // accepted, or the active generation when none was recorded. Retain it
    // across both publications a combined renewal and commit performs.
    let applied_before = services_applied_generation(dir);
    let original = current_generation_id(dir);
    let mut retain: Vec<&str> = Vec::new();
    if let Some(applied) = applied_before.as_deref() {
        retain.push(applied);
    }
    if let Some(original) = original.as_deref() {
        if !retain.contains(&original) {
            retain.push(original);
        }
    }
    let mut renewed = false;
    let mut previous_generation = None;
    let mut public_warning = None;
    if !reasons.is_empty() {
        let rotation = rotate_generation_at_locked(dir, now, &retain)?;
        previous_generation = rotation.previous;
        public_warning = rotation.generation.public_warning;
        renewed = true;
    }
    // A staged rollover becomes due on its own after the overlap. Re-read the
    // rollover state so a renewal that just rewrote the bundle still sees it.
    // Unattended renewal only retires the old root once services have been
    // applied since staging; otherwise the operator still owns the cutover.
    let record = read_rollover(dir);
    let mut ca_committed = false;
    if let Some(record) = record {
        if record.state == "staged"
            && parse_time(&record.commit_after).is_some_and(|at| now >= at)
            && rollover_ready_for_auto_commit(dir, &record)
        {
            let mut commit_retain = retain.clone();
            if let Some(previous) = previous_generation.as_deref() {
                if !commit_retain.contains(&previous) {
                    commit_retain.push(previous);
                }
            }
            let rotation = commit_ca_rollover_locked(dir, now, false, &commit_retain)?;
            if previous_generation.is_none() {
                previous_generation = rotation.previous;
            }
            public_warning = rotation.generation.public_warning;
            ca_committed = true;
        }
    }
    let summary = if renewed {
        let mut summary = format!(
            "renewed leaves: {}",
            if reasons.is_empty() {
                "bundle repaired".to_string()
            } else {
                reasons.join("; ")
            }
        );
        if ca_committed {
            summary.push_str("; committed the due CA rollover");
        }
        summary
    } else if ca_committed {
        format!(
            "no-op: every leaf is valid beyond {within_days} day(s); committed the due CA rollover"
        )
    } else {
        format!("no-op: every leaf is valid beyond {within_days} day(s) and matches the inventory")
    };
    let record = RenewalRecord {
        last_run: format_time(now),
        result: "ok".to_string(),
        summary: summary.clone(),
        renewed,
        ca_committed,
    };
    let mut outcome = RenewOutcome {
        renewed,
        summary,
        reasons,
        leaves: SERVICES.iter().map(|s| s.name.to_string()).collect(),
        ca_committed,
        previous_generation: previous_generation.clone(),
        audit_warning: None,
        public_warning,
    };
    if let Err(error) = write_json_file(&dir.join(RENEWAL_FILE), &record) {
        // The leaves or rollover are already published; keep that outcome so
        // the caller can still apply it and report the metadata failure.
        outcome.summary = format!(
            "{} (could not write {}: {error})",
            outcome.summary, RENEWAL_FILE
        );
    }
    let generation = current_generation_id(dir);
    let root_fingerprint = generation
        .as_deref()
        .and_then(|generation| generation_root_fingerprint(dir, generation));
    outcome.audit_warning = crate::audit::warning(crate::audit::record(
        dir,
        crate::audit::AuditFields::new("renew", "ok")
            .generation(generation.as_deref())
            .previous_generation(previous_generation.as_deref())
            .root_fingerprint(root_fingerprint.as_deref())
            .detail(Some(&outcome.summary)),
    ));
    Ok(outcome)
}

/// Renewal at the current clock, recording a failure for status and doctor.
pub fn renew_now(dir: &Path, within_days: i64) -> Result<RenewOutcome, Error> {
    let now = OffsetDateTime::now_utc();
    match renew(dir, within_days, now) {
        Ok(outcome) => Ok(outcome),
        Err(error) => {
            let warning = record_renewal_failure(dir, now, &error.to_string());
            Err(crate::cert::attach_warning(error, warning))
        }
    }
}

/// Renewal at the current clock for a caller that already holds the directory
/// lock, recording a failure for status and doctor.
pub fn renew_now_locked(dir: &Path, within_days: i64) -> Result<RenewOutcome, Error> {
    let now = OffsetDateTime::now_utc();
    match renew_locked(dir, within_days, now) {
        Ok(outcome) => Ok(outcome),
        Err(error) => {
            let warning = record_renewal_failure(dir, now, &error.to_string());
            Err(crate::cert::attach_warning(error, warning))
        }
    }
}

/// Stage a CA rollover at the current clock.
pub fn stage_ca_rollover_now(dir: &Path, overlap_days: i64) -> Result<Generation, Error> {
    stage_ca_rollover(dir, OffsetDateTime::now_utc(), overlap_days)
}

/// Commit a staged CA rollover at the current clock.
pub fn commit_ca_rollover_now(dir: &Path, force: bool) -> Result<Generation, Error> {
    commit_ca_rollover(dir, OffsetDateTime::now_utc(), force)
}

/// Record a failed renewal run at the current clock.
pub fn record_renewal_failure_now(dir: &Path, reason: &str) -> Option<String> {
    record_renewal_failure(dir, OffsetDateTime::now_utc(), reason)
}

/// Record a failed renewal run so the doctor and `tls status` can name it.
/// Returns the audit warning when that receipt could not be written.
pub fn record_renewal_failure(dir: &Path, now: OffsetDateTime, reason: &str) -> Option<String> {
    let record = RenewalRecord {
        last_run: format_time(now),
        result: "failed".to_string(),
        summary: reason.to_string(),
        renewed: false,
        ca_committed: false,
    };
    if ensure_private_dir(dir).is_ok() {
        let _ = write_json_file(&dir.join(RENEWAL_FILE), &record);
    }
    crate::audit::warning(crate::audit::record(
        dir,
        crate::audit::AuditFields::new("renew", "failed").detail(Some(reason)),
    ))
}

/// Stage a new root with a dual-trust bundle and leaves issued from it.
pub fn stage_ca_rollover(
    dir: &Path,
    now: OffsetDateTime,
    overlap_days: i64,
) -> Result<Generation, Error> {
    ensure_private_dir(dir)?;
    let _lock = lock_generations(dir)?;
    if let Some(record) = read_rollover(dir) {
        if record.state == "staged" {
            return Err(Error::RolloverStaged {
                dir: dir.to_path_buf(),
            });
        }
    }
    let old = load_ca(dir)?;
    let old_active_pem = old.active_cert_pem.clone();
    let old_all_pem = old.all_cert_pem.clone();
    let old_fingerprint = fingerprint_pem(&old_active_pem)?;

    let (params, key) = generate_ca_at(now)?;
    let certificate = params.self_signed(&key)?;
    let new_pem = certificate.pem();
    let new_key_pem = key.serialize_pem();
    let issuer = Issuer::from_params(&params, key);
    let new_fingerprint = fingerprint_pem(&new_pem)?;
    let dual_pem = format!("{new_pem}{old_all_pem}");
    let commit_after = now + time::Duration::days(overlap_days.max(0));
    let record = RolloverRecord {
        state: "staged".to_string(),
        old_fingerprint,
        new_fingerprint: new_fingerprint.clone(),
        staged_at: format_time(now),
        commit_after: format_time(commit_after),
        committed_at: None,
    };
    let previous = current_generation_id(dir);
    let had_applied = read_applied(dir).is_some();
    // On an install that predates the applied record, the generation active
    // before staging is the one the running services were started with.
    record_stage_baseline_applied(dir, previous.as_deref(), had_applied)?;

    let staged = stage_generation(dir, |gen_dir| {
        write_private(&gen_dir.join(CA_KEY_FILE), new_key_pem.as_bytes())?;
        write_certificate(&gen_dir.join(CA_CERT_FILE), &dual_pem)?;
        write_certificate(&gen_dir.join(BUNDLE_FILE), &bundle_pem(&dual_pem))?;
        write_certificate(&gen_dir.join(PREVIOUS_CA_FILE), &old_all_pem)?;
        write_json_file(&gen_dir.join(ROLLOVER_FILE), &record)?;
        issue_all_into_at(gen_dir, &issuer, now)?;
        write_staging(gen_dir)?;
        Ok(())
    })?;
    // The old root key is retired from the active generation now; the
    // dual-trust certificate carries the old public root through the overlap.
    // Keep the pre-stage generation until services accept the new leaves so a
    // failed first apply can return to the leaves they were serving.
    let applied_before = read_applied(dir);
    let mut keep: Vec<&str> = vec![&staged.id];
    if let Some(previous) = previous.as_deref() {
        if is_generation_id(previous) {
            keep.push(previous);
        }
    }
    if let Some(applied) = applied_before.as_ref() {
        if is_generation_id(&applied.generation) && !keep.contains(&applied.generation.as_str()) {
            keep.push(&applied.generation);
        }
    }
    prune_generations(dir, &keep);
    let mut generation = to_generation(dir, &staged);
    generation.audit_warning = crate::audit::warning(crate::audit::record(
        dir,
        crate::audit::AuditFields::new("ca-stage", "ok")
            .generation(Some(&staged.id))
            .previous_generation(previous.as_deref())
            .root_fingerprint(Some(&new_fingerprint))
            .detail(Some(&format!(
                "staged a replacement root over {} until {}",
                record.old_fingerprint,
                format_time(commit_after)
            ))),
    ));
    Ok(generation)
}

/// Retire the old root after the overlap: rewrite the bundle and `ca.crt` to
/// the active root alone, keep the current leaves, and prune generations older
/// than the active one and the dual-trust generation kept for rollback.
pub fn commit_ca_rollover(
    dir: &Path,
    now: OffsetDateTime,
    force: bool,
) -> Result<Generation, Error> {
    Ok(commit_ca_rollover_rotation(dir, now, force)?.generation)
}

/// The same commit returning the active and retained previous generation names.
pub fn commit_ca_rollover_rotation(
    dir: &Path,
    now: OffsetDateTime,
    force: bool,
) -> Result<Rotation, Error> {
    ensure_private_dir(dir)?;
    let _lock = lock_generations(dir)?;
    commit_ca_rollover_locked(dir, now, force, &[])
}

fn commit_ca_rollover_locked(
    dir: &Path,
    now: OffsetDateTime,
    force: bool,
    retain: &[&str],
) -> Result<Rotation, Error> {
    let record = read_rollover(dir)
        .filter(|record| record.state == "staged")
        .ok_or_else(|| Error::RolloverNotStaged {
            dir: dir.to_path_buf(),
        })?;
    if !force && parse_time(&record.commit_after).is_some_and(|at| now < at) {
        return Err(Error::OverlapNotElapsed {
            until: record.commit_after,
        });
    }
    let ca = load_ca(dir)?;
    let live = active_generation_root(dir);
    if !leaves_ready_for_active_ca(dir, &live, &ca.active_cert_pem)? {
        return Err(Error::LeavesNotReady {
            dir: dir.to_path_buf(),
        });
    }
    let active_pem = ca.active_cert_pem.clone();
    let key_pem = ca.key_pem.clone();
    let previous = current_generation_id(dir);
    let old_fingerprint = record.old_fingerprint.clone();
    let committed = RolloverRecord {
        state: "committed".to_string(),
        committed_at: Some(format_time(now)),
        ..record
    };
    let staged = stage_generation(dir, |gen_dir| {
        write_private(&gen_dir.join(CA_KEY_FILE), key_pem.as_bytes())?;
        write_certificate(&gen_dir.join(CA_CERT_FILE), &active_pem)?;
        write_certificate(&gen_dir.join(BUNDLE_FILE), &bundle_pem(&active_pem))?;
        for service in SERVICES {
            let cert_source = leaf_cert_path(&live, service.name);
            let key_source = leaf_key_path(&live, service.name);
            if cert_source.is_file() {
                let bytes = fs::read(&cert_source).map_err(|source| Error::Io {
                    action: "read",
                    path: cert_source.clone(),
                    source,
                })?;
                write_certificate(
                    &gen_dir.join(format!("{}.crt", service.name)),
                    &String::from_utf8_lossy(&bytes),
                )?;
            }
            if key_source.is_file() {
                let bytes = fs::read(&key_source).map_err(|source| Error::Io {
                    action: "read",
                    path: key_source.clone(),
                    source,
                })?;
                write_private(&gen_dir.join(format!("{}.key", service.name)), &bytes)?;
            }
        }
        write_json_file(&gen_dir.join(ROLLOVER_FILE), &committed)?;
        write_staging(gen_dir)?;
        Ok(())
    })?;
    let mut keep: Vec<&str> = vec![&staged.id];
    if let Some(previous) = previous.as_deref() {
        if is_generation_id(previous) {
            keep.push(previous);
        }
    }
    for id in retain {
        if is_generation_id(id) && !keep.contains(id) {
            keep.push(id);
        }
    }
    prune_generations(dir, &keep);
    let root_fingerprint = certificate_fingerprint(&active_pem);
    let mut generation = to_generation(dir, &staged);
    generation.audit_warning = crate::audit::warning(crate::audit::record(
        dir,
        crate::audit::AuditFields::new("ca-commit", "ok")
            .generation(Some(&staged.id))
            .previous_generation(previous.as_deref())
            .root_fingerprint(root_fingerprint.as_deref())
            .detail(Some(&format!(
                "committed the rollover and retired {old_fingerprint}"
            ))),
    ));
    Ok(Rotation {
        generation,
        previous,
        current: staged.id,
    })
}

fn leaves_ready_for_active_ca(
    dir: &Path,
    read_root: &Path,
    active_pem: &str,
) -> Result<bool, Error> {
    let active_blocks = pem_cert_blocks(active_pem)?;
    let Some((_, active_der)) = active_blocks.first() else {
        return Ok(false);
    };
    let Ok((_, ca)) = x509_parser::parse_x509_certificate(active_der) else {
        return Ok(false);
    };
    for service in SERVICES {
        let cert_text = match snapshot_read(dir, read_root, &format!("{}.crt", service.name)) {
            Ok(text) => text,
            Err(_) => return Ok(false),
        };
        let blocks = pem_cert_blocks(&cert_text)?;
        let Some((_, der)) = blocks.first() else {
            return Ok(false);
        };
        let Ok((_, leaf)) = x509_parser::parse_x509_certificate(der) else {
            return Ok(false);
        };
        let key_text = match snapshot_read(dir, read_root, &format!("{}.key", service.name)) {
            Ok(text) => text,
            Err(_) => return Ok(false),
        };
        let Ok(key) = KeyPair::from_pem(&key_text) else {
            return Ok(false);
        };
        let Ok(cert_raw) = cert_public_raw(der) else {
            return Ok(false);
        };
        if key.public_key_raw() != cert_raw.as_slice() {
            return Ok(false);
        }
        if leaf.verify_signature(Some(ca.public_key())).is_err() {
            return Ok(false);
        }
        let actual: BTreeSet<String> = dns_names(&leaf).into_iter().collect();
        let expected: BTreeSet<String> = service
            .dns_names
            .iter()
            .map(|name| (*name).to_owned())
            .collect();
        if actual != expected {
            return Ok(false);
        }
    }
    Ok(true)
}

/// Validate that `cert_pem` is a CA certificate and `key_pem` its private key.
pub fn validate_ca_pair(cert_pem: &str, key_pem: &str) -> Result<(), Error> {
    let cert_path = PathBuf::from("ca.crt");
    let key_path = PathBuf::from("ca.key");
    let certs = pem_cert_blocks(cert_pem).map_err(|error| Error::Malformed {
        path: cert_path.clone(),
        kind: "CA certificate",
        reason: error.to_string(),
    })?;
    let Some((_, der)) = certs.first() else {
        return Err(Error::Malformed {
            path: cert_path,
            kind: "CA certificate",
            reason: "no CERTIFICATE block".to_string(),
        });
    };
    let key = KeyPair::from_pem(key_pem).map_err(|error| Error::Malformed {
        path: key_path.clone(),
        kind: "CA private key",
        reason: error.to_string(),
    })?;
    let public = cert_public_raw(der).map_err(|reason| Error::Malformed {
        path: cert_path.clone(),
        kind: "CA certificate",
        reason,
    })?;
    if key.public_key_raw() != public.as_slice() {
        return Err(Error::CaPairMismatch {
            cert: cert_path,
            key: key_path,
        });
    }
    let Ok((_, cert)) = x509_parser::parse_x509_certificate(der) else {
        return Err(Error::Malformed {
            path: cert_path,
            kind: "CA certificate",
            reason: "not X.509".to_string(),
        });
    };
    if !cert.is_ca() {
        return Err(Error::Malformed {
            path: cert_path,
            kind: "CA certificate",
            reason: "the certificate is not a CA".to_string(),
        });
    }
    Ok(())
}

/// Reinstates a backed-up CA pair on a replacement host. Refuses a mismatched
/// pair and refuses to overwrite a CA that is already present.
pub fn restore_ca(dir: &Path, cert_pem: &str, key_pem: &str) -> Result<Generation, Error> {
    validate_ca_pair(cert_pem, key_pem)?;
    ensure_private_dir(dir)?;
    let _lock = lock_generations(dir)?;
    // The no-overwrite check belongs under the lock: two concurrent restores
    // that both checked before taking it would otherwise publish in turn and
    // the second would silently replace the first CA. Check the selected
    // generation as well as the stable top-level links, so a missing link does
    // not make an existing CA look absent.
    let current = active_generation_root(dir);
    if ca_cert_path(dir).exists()
        || ca_key_path(dir).exists()
        || ca_cert_path(&current).exists()
        || ca_key_path(&current).exists()
    {
        return Err(Error::CaAlreadyPresent {
            dir: dir.to_path_buf(),
        });
    }
    let bundle = bundle_pem(cert_pem);
    let root_fingerprint = certificate_fingerprint(cert_pem);
    let staged = stage_generation(dir, |gen_dir| {
        write_private(&gen_dir.join(CA_KEY_FILE), key_pem.as_bytes())?;
        write_certificate(&gen_dir.join(CA_CERT_FILE), cert_pem)?;
        write_certificate(&gen_dir.join(BUNDLE_FILE), &bundle)?;
        write_staging(gen_dir)?;
        Ok(())
    })?;
    let mut generation = to_generation(dir, &staged);
    generation.audit_warning = crate::audit::warning(crate::audit::record(
        dir,
        crate::audit::AuditFields::new("restore", "ok")
            .generation(Some(&staged.id))
            .root_fingerprint(root_fingerprint.as_deref())
            .detail(Some("restored the CA pair from an encrypted backup")),
    ));
    Ok(generation)
}

/// Back up the active CA pair into an argon2id + AES-256-GCM envelope. The
/// returned text never contains the key outside the ciphertext.
pub fn backup_ca(dir: &Path, passphrase: &str) -> Result<String, Error> {
    let _lock = lock_generations(dir)?;
    let ca = load_ca(dir)?;
    backup_ca_envelope(&ca, dir, passphrase)
}

fn backup_ca_envelope(ca: &LoadedCa, dir: &Path, passphrase: &str) -> Result<String, Error> {
    let payload = serde_json::json!({
        "version": 1,
        "ca_cert": ca.active_cert_pem,
        "ca_key": ca.key_pem,
    });
    let plaintext = serde_json::to_vec(&payload).map_err(|error| Error::Malformed {
        path: dir.to_path_buf(),
        kind: "CA backup",
        reason: error.to_string(),
    })?;
    let mut salt = [0u8; 16];
    let mut nonce = [0u8; 12];
    {
        use rand::TryRng;
        let mut rng = rand::rngs::SysRng;
        rng.try_fill_bytes(&mut salt)
            .map_err(|error| Error::Malformed {
                path: dir.to_path_buf(),
                kind: "backup salt",
                reason: error.to_string(),
            })?;
        rng.try_fill_bytes(&mut nonce)
            .map_err(|error| Error::Malformed {
                path: dir.to_path_buf(),
                kind: "backup nonce",
                reason: error.to_string(),
            })?;
    }
    let mut key = [0u8; 32];
    argon2::Argon2::default()
        .hash_password_into(passphrase.as_bytes(), &salt, &mut key)
        .map_err(|error| Error::Malformed {
            path: dir.to_path_buf(),
            kind: "backup key derivation",
            reason: error.to_string(),
        })?;
    use aes_gcm::aead::{Aead, KeyInit};
    let cipher = aes_gcm::Aes256Gcm::new_from_slice(&key).map_err(|error| Error::Malformed {
        path: dir.to_path_buf(),
        kind: "backup cipher",
        reason: error.to_string(),
    })?;
    let nonce = aes_gcm::Nonce::from(nonce);
    let ciphertext = cipher
        .encrypt(&nonce, plaintext.as_slice())
        .map_err(|_| Error::BackupDecrypt)?;
    let envelope = serde_json::json!({
        "format": "marula-tls-ca-backup/1",
        "kdf": "argon2id",
        "cipher": "aes-256-gcm",
        "salt": hex::encode(salt),
        "nonce": hex::encode(nonce),
        "ciphertext": hex::encode(ciphertext),
    });
    let envelope = serde_json::to_string_pretty(&envelope).map_err(|error| Error::Malformed {
        path: dir.to_path_buf(),
        kind: "CA backup",
        reason: error.to_string(),
    })?;
    Ok(envelope)
}

/// Write an encrypted CA backup to `out` and only then record `backup/ok`.
/// A failed output write leaves no success receipt in the audit trail. Returns
/// the audit warning when the output succeeded but its receipt could not be
/// appended.
pub fn write_ca_backup(dir: &Path, out: &Path, passphrase: &str) -> Result<Option<String>, Error> {
    // Read the pair and its fingerprint from the same generation under the
    // publication lock, then release the lock before touching the output file.
    let (fingerprint, envelope) = {
        let _lock = lock_generations(dir)?;
        let ca = load_ca(dir)?;
        let fingerprint = certificate_fingerprint(&ca.active_cert_pem);
        let envelope = backup_ca_envelope(&ca, dir, passphrase)?;
        (fingerprint, envelope)
    };
    if let Some(parent) = out.parent() {
        if !parent.as_os_str().is_empty() {
            std::fs::create_dir_all(parent).map_err(|source| Error::Io {
                action: "create the backup directory",
                path: parent.to_path_buf(),
                source,
            })?;
        }
    }
    let mut options = std::fs::OpenOptions::new();
    options.write(true).create(true).truncate(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt as _;
        options.mode(0o600);
    }
    let mut file = options.open(out).map_err(|source| Error::Io {
        action: "write",
        path: out.to_path_buf(),
        source,
    })?;
    file.write_all(envelope.as_bytes())
        .and_then(|()| file.flush())
        .map_err(|source| Error::Io {
            action: "write",
            path: out.to_path_buf(),
            source,
        })?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        std::fs::set_permissions(out, std::fs::Permissions::from_mode(0o600)).map_err(
            |source| Error::Io {
                action: "set permissions on",
                path: out.to_path_buf(),
                source,
            },
        )?;
    }
    Ok(crate::audit::warning(crate::audit::record(
        dir,
        crate::audit::AuditFields::new("backup", "ok")
            .root_fingerprint(fingerprint.as_deref())
            .detail(Some("wrote an encrypted CA backup")),
    )))
}

/// Decrypt a CA backup envelope into `(ca.crt PEM, ca.key PEM)`.
pub fn read_ca_backup(text: &str, passphrase: &str) -> Result<(String, String), Error> {
    let envelope: serde_json::Value =
        serde_json::from_str(text).map_err(|error| Error::BackupFormat {
            reason: format!("not JSON: {error}"),
        })?;
    let format = envelope.get("format").and_then(|v| v.as_str());
    if format != Some("marula-tls-ca-backup/1") {
        return Err(Error::BackupFormat {
            reason: "unknown backup format".to_string(),
        });
    }
    let salt = envelope
        .get("salt")
        .and_then(|v| v.as_str())
        .and_then(|s| hex::decode(s).ok())
        .ok_or_else(|| Error::BackupFormat {
            reason: "missing or malformed salt".to_string(),
        })?;
    let nonce = envelope
        .get("nonce")
        .and_then(|v| v.as_str())
        .and_then(|s| hex::decode(s).ok())
        .ok_or_else(|| Error::BackupFormat {
            reason: "missing or malformed nonce".to_string(),
        })?;
    let ciphertext = envelope
        .get("ciphertext")
        .and_then(|v| v.as_str())
        .and_then(|s| hex::decode(s).ok())
        .ok_or_else(|| Error::BackupFormat {
            reason: "missing or malformed ciphertext".to_string(),
        })?;
    if salt.len() != 16 || nonce.len() != 12 {
        return Err(Error::BackupFormat {
            reason: "wrong salt or nonce length".to_string(),
        });
    }
    let mut key = [0u8; 32];
    argon2::Argon2::default()
        .hash_password_into(passphrase.as_bytes(), &salt, &mut key)
        .map_err(|_| Error::BackupDecrypt)?;
    use aes_gcm::aead::{Aead, KeyInit};
    let cipher = aes_gcm::Aes256Gcm::new_from_slice(&key).map_err(|_| Error::BackupDecrypt)?;
    let nonce_array: [u8; 12] = nonce.try_into().map_err(|_| Error::BackupFormat {
        reason: "wrong nonce length".to_string(),
    })?;
    let nonce = aes_gcm::Nonce::from(nonce_array);
    let plaintext = cipher
        .decrypt(&nonce, ciphertext.as_slice())
        .map_err(|_| Error::BackupDecrypt)?;
    let payload: serde_json::Value =
        serde_json::from_slice(&plaintext).map_err(|_| Error::BackupFormat {
            reason: "decrypted payload is not JSON".to_string(),
        })?;
    let ca_cert = payload
        .get("ca_cert")
        .and_then(|v| v.as_str())
        .ok_or_else(|| Error::BackupFormat {
            reason: "backup carries no CA certificate".to_string(),
        })?
        .to_string();
    let ca_key = payload
        .get("ca_key")
        .and_then(|v| v.as_str())
        .ok_or_else(|| Error::BackupFormat {
            reason: "backup carries no CA key".to_string(),
        })?
        .to_string();
    Ok((ca_cert, ca_key))
}

/// The SHA-256 fingerprint of the first certificate in arbitrary text, such as
/// an `openssl s_client` transcript. Used to prove a service is serving the
/// leaf that was just installed.
pub fn certificate_fingerprint(text: &str) -> Option<String> {
    let marker = "-----BEGIN CERTIFICATE-----";
    let end_marker = "-----END CERTIFICATE-----";
    let start = text.find(marker)?;
    let rest = &text[start..];
    let end = rest.find(end_marker)? + end_marker.len();
    let block = pem::parse(&rest[..end]).ok()?;
    if block.tag() != "CERTIFICATE" {
        return None;
    }
    Some(sha256_hex(block.contents()))
}

/// The apply contract for a leaf rotation, in one place. Every landed link
/// names how its material is copied, how the process loads it, and what proves
/// the new leaf is live. The unlanded services stay as explicit slots.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ApplyAction {
    Reload,
    Restart,
    Pending(&'static str),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LiveProof {
    CertificateFingerprint {
        client_service: &'static str,
        connect: &'static str,
        servername: &'static str,
        starttls: Option<&'static str>,
    },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ApplyContract {
    /// The leaf and contract name: `leaf_cert_path(dir, service)`.
    pub service: &'static str,
    /// The compose service that loads the leaf. It differs from `service`
    /// when a terminator serves the leaf in front of the backend.
    pub action_service: &'static str,
    /// The leaf file stem this entry applies (`<leaf>.crt` / `<leaf>.key`).
    /// Equal to `service` where the service reads its own leaf; the shared
    /// `http-proxy` carries four leaves, one per internal HTTP seam.
    pub leaf: &'static str,
    pub copy_oneshot: Option<&'static str>,
    pub action: ApplyAction,
    pub proof: Option<LiveProof>,
}

/// The per-service apply contract.
pub const APPLY_CONTRACT: &[ApplyContract] = &[
    ApplyContract {
        service: "postgres",
        action_service: "postgres",
        leaf: "postgres",
        copy_oneshot: Some("postgres-tls"),
        action: ApplyAction::Reload,
        proof: Some(LiveProof::CertificateFingerprint {
            client_service: "postgres",
            connect: "postgres:5432",
            servername: "postgres",
            starttls: Some("postgres"),
        }),
    },
    ApplyContract {
        service: "pgbouncer",
        action_service: "pgbouncer",
        leaf: "pgbouncer",
        copy_oneshot: Some("postgres-tls"),
        action: ApplyAction::Restart,
        proof: Some(LiveProof::CertificateFingerprint {
            client_service: "postgres",
            connect: "pgbouncer:6432",
            servername: "pgbouncer",
            starttls: Some("postgres"),
        }),
    },
    ApplyContract {
        service: "redis",
        action_service: "redis",
        leaf: "redis",
        copy_oneshot: Some("valkey-tls"),
        action: ApplyAction::Restart,
        proof: Some(LiveProof::CertificateFingerprint {
            client_service: "postgres",
            connect: "redis:6380",
            servername: "redis",
            starttls: None,
        }),
    },
    ApplyContract {
        // The garage leaf is served by the Caddy terminator (`s3-tls`), not by
        // the Garage backend. The proof dials the shipped S3 hostname,
        // which resolves to the terminator on the compose network.
        service: "garage",
        action_service: "s3-tls",
        leaf: "garage",
        copy_oneshot: Some("garage-tls"),
        action: ApplyAction::Restart,
        proof: Some(LiveProof::CertificateFingerprint {
            client_service: "postgres",
            connect: "garage:3900",
            servername: "garage",
            starttls: None,
        }),
    },
    ApplyContract {
        service: "smtp",
        action_service: "smtp",
        leaf: "smtp",
        copy_oneshot: None,
        action: ApplyAction::Pending("SMTP STARTTLS not yet wired"),
        proof: None,
    },
    ApplyContract {
        service: "http-proxy",
        action_service: "http-proxy",
        leaf: "otel-collector",
        copy_oneshot: Some("http-tls"),
        action: ApplyAction::Restart,
        proof: Some(LiveProof::CertificateFingerprint {
            client_service: "postgres",
            connect: "otel-collector-tls:8443",
            servername: "otel-collector-tls",
            starttls: None,
        }),
    },
    ApplyContract {
        service: "http-proxy",
        action_service: "http-proxy",
        leaf: "core-api",
        copy_oneshot: Some("http-tls"),
        action: ApplyAction::Restart,
        proof: Some(LiveProof::CertificateFingerprint {
            client_service: "postgres",
            connect: "core-api-tls:8443",
            servername: "core-api-tls",
            starttls: None,
        }),
    },
    ApplyContract {
        service: "http-proxy",
        action_service: "http-proxy",
        leaf: "worker",
        copy_oneshot: Some("http-tls"),
        action: ApplyAction::Restart,
        proof: Some(LiveProof::CertificateFingerprint {
            client_service: "postgres",
            connect: "worker-tls:8443",
            servername: "worker-tls",
            starttls: None,
        }),
    },
    ApplyContract {
        service: "http-proxy",
        action_service: "http-proxy",
        leaf: "ollama",
        copy_oneshot: Some("http-tls"),
        action: ApplyAction::Restart,
        proof: Some(LiveProof::CertificateFingerprint {
            client_service: "postgres",
            connect: "ollama-tls:8443",
            servername: "ollama-tls",
            starttls: None,
        }),
    },
];

#[cfg(test)]
mod tests {
    use super::*;
    use crate::cert::{init, rotate, sync_staging};
    use rcgen::Certificate;
    use std::collections::BTreeMap;

    fn tempdir() -> tempfile::TempDir {
        tempfile::tempdir().expect("temporary directory")
    }

    fn now() -> OffsetDateTime {
        OffsetDateTime::now_utc()
    }

    fn leaf_paths(dir: &Path) -> BTreeMap<&'static str, Vec<u8>> {
        SERVICES
            .iter()
            .map(|service| {
                (
                    service.name,
                    fs::read(leaf_cert_path(dir, service.name)).expect("leaf"),
                )
            })
            .collect()
    }

    fn write_leaf_with_sans(dir: &Path, service: &str, sans: &[&str]) {
        let key_pem = fs::read_to_string(ca_key_path(dir)).expect("key");
        let active = load_ca(dir).expect("load ca");
        let issuer_key = KeyPair::from_pem(&key_pem).expect("key");
        let issuer = Issuer::from_ca_cert_pem(&active.active_cert_pem, issuer_key).expect("issuer");
        let mut params =
            rcgen::CertificateParams::new(sans.iter().map(|s| (*s).to_owned()).collect::<Vec<_>>())
                .expect("params");
        params.is_ca = rcgen::IsCa::NoCa;
        params.key_usages = vec![rcgen::KeyUsagePurpose::DigitalSignature];
        params.extended_key_usages = vec![rcgen::ExtendedKeyUsagePurpose::ServerAuth];
        let leaf_key = KeyPair::generate().expect("leaf key");
        let cert: Certificate = params.signed_by(&leaf_key, &issuer).expect("signed");
        fs::write(leaf_cert_path(dir, service), cert.pem()).expect("write leaf");
        fs::write(leaf_key_path(dir, service), leaf_key.serialize_pem()).expect("write leaf key");
    }

    #[test]
    fn fresh_directory_is_valid_and_matches_the_inventory() {
        let dir = tempdir();
        init(dir.path(), false).expect("init");
        let status = status_at(dir.path(), now(), DEFAULT_RENEW_WITHIN_DAYS);
        assert!(status.ok, "{:?}", status.problems);
        assert!(!status.has_warnings, "{:?}", status.problems);
        assert!(status.ca.present);
        assert!(status.ca.key_matches_cert);
        assert_eq!(
            status.ca.fingerprint_sha256.as_deref().map(str::len),
            Some(64)
        );
        assert!(status.bundle.ok);
        assert!(status.bundle.carries_ca);
        assert_eq!(status.leaves.len(), SERVICES.len());
        assert!(status
            .leaves
            .iter()
            .all(|leaf| leaf.severity == Severity::Ok));
        assert!(status.leaves.iter().all(|leaf| leaf.verifies_against_ca));
        assert!(status
            .leaves
            .iter()
            .all(|leaf| leaf.days_remaining.unwrap() > 80));
    }

    #[test]
    fn expired_leaf_is_a_failure_under_a_fixed_clock() {
        let dir = tempdir();
        init(dir.path(), false).expect("init");
        let later = now() + time::Duration::days(100);
        let status = status_at(dir.path(), later, DEFAULT_RENEW_WITHIN_DAYS);
        assert!(!status.ok);
        assert!(status.leaves.iter().any(|leaf| leaf.expired));
        assert!(status
            .leaves
            .iter()
            .all(|leaf| leaf.severity == Severity::Failure));
    }

    #[test]
    fn renewal_window_is_a_warning_and_due() {
        let dir = tempdir();
        init(dir.path(), false).expect("init");
        let later = now() + time::Duration::days(70);
        let status = status_at(dir.path(), later, DEFAULT_RENEW_WITHIN_DAYS);
        assert!(status.ok);
        assert!(status.has_warnings);
        assert!(status.needs_renewal(DEFAULT_RENEW_WITHIN_DAYS));
    }

    #[test]
    fn san_drift_names_the_missing_and_extra_names() {
        let dir = tempdir();
        init(dir.path(), false).expect("init");
        write_leaf_with_sans(dir.path(), "postgres", &["postgres", "localhost", "extra"]);
        let status = status_at(dir.path(), now(), DEFAULT_RENEW_WITHIN_DAYS);
        assert!(!status.ok);
        let postgres = status
            .leaves
            .iter()
            .find(|leaf| leaf.service == "postgres")
            .expect("postgres leaf");
        assert!(postgres.drift);
        assert!(postgres
            .missing_dns_names
            .contains(&"marula-postgres".to_string()));
        assert!(postgres.extra_dns_names.contains(&"extra".to_string()));
    }

    #[test]
    fn missing_leaf_is_a_failure_and_names_the_service() {
        let dir = tempdir();
        init(dir.path(), false).expect("init");
        fs::remove_file(leaf_cert_path(dir.path(), "redis")).expect("remove cert");
        let status = status_at(dir.path(), now(), DEFAULT_RENEW_WITHIN_DAYS);
        assert!(!status.ok);
        let redis = status
            .leaves
            .iter()
            .find(|leaf| leaf.service == "redis")
            .expect("redis leaf");
        assert!(!redis.present);
        assert_eq!(redis.severity, Severity::Failure);
    }

    #[test]
    fn missing_or_mismatched_ca_is_reported() {
        let dir = tempdir();
        init(dir.path(), false).expect("init");
        let mut status = status_at(dir.path(), now(), DEFAULT_RENEW_WITHIN_DAYS);
        assert!(status.ok);

        // Replace the CA certificate with another root's certificate while the
        // key stays the original: the pair no longer matches.
        let other = tempdir();
        init(other.path(), false).expect("init other");
        let other_ca = fs::read_to_string(ca_cert_path(other.path())).expect("other ca");
        fs::write(ca_cert_path(dir.path()), &other_ca).expect("overwrite ca");
        status = status_at(dir.path(), now(), DEFAULT_RENEW_WITHIN_DAYS);
        assert!(!status.ok);
        assert!(status.ca.present);
        assert!(!status.ca.key_matches_cert);
        assert!(status.problems.iter().any(|p| p.contains("does not match")));

        let dir2 = tempdir();
        init(dir2.path(), false).expect("init dir2");
        fs::remove_file(ca_cert_path(dir2.path())).expect("remove ca");
        let status2 = status_at(dir2.path(), now(), DEFAULT_RENEW_WITHIN_DAYS);
        assert!(!status2.ok);
        assert!(!status2.ca.present);
    }

    #[test]
    fn renew_is_idempotent_and_reissues_only_when_due() {
        let dir = tempdir();
        init(dir.path(), false).expect("init");
        let ca_before = fs::read(ca_cert_path(dir.path())).expect("ca");
        let first = renew(dir.path(), DEFAULT_RENEW_WITHIN_DAYS, now()).expect("renew");
        assert!(!first.renewed);
        let leaves_before = leaf_paths(dir.path());
        let noop = renew(dir.path(), DEFAULT_RENEW_WITHIN_DAYS, now()).expect("renew again");
        assert!(!noop.renewed);
        assert_eq!(leaf_paths(dir.path()), leaves_before);

        let later = now() + time::Duration::days(70);
        let due = renew(dir.path(), DEFAULT_RENEW_WITHIN_DAYS, later).expect("renew due");
        assert!(due.renewed);
        let leaves_after = leaf_paths(dir.path());
        assert_ne!(leaves_after, leaves_before);
        assert_eq!(fs::read(ca_cert_path(dir.path())).expect("ca"), ca_before);
        let reset = renew(dir.path(), DEFAULT_RENEW_WITHIN_DAYS, later).expect("renew reset");
        assert!(!reset.renewed);
        let status = status_at(dir.path(), later, DEFAULT_RENEW_WITHIN_DAYS);
        assert_eq!(status.last_renewal.as_ref().map(|r| r.renewed), Some(false));
    }

    #[test]
    fn renew_reissues_on_san_drift_and_missing_leaf_without_touching_the_root() {
        let dir = tempdir();
        init(dir.path(), false).expect("init");
        let ca_before = fs::read(ca_cert_path(dir.path())).expect("ca");
        let key_before = fs::read(ca_key_path(dir.path())).expect("ca key");
        write_leaf_with_sans(dir.path(), "postgres", &["postgres", "localhost", "extra"]);
        let outcome = renew(dir.path(), DEFAULT_RENEW_WITHIN_DAYS, now()).expect("renew");
        assert!(outcome.renewed);
        assert!(outcome.reasons.iter().any(|r| r.contains("SAN drift")));
        assert_eq!(fs::read(ca_cert_path(dir.path())).expect("ca"), ca_before);
        assert_eq!(
            fs::read(ca_key_path(dir.path())).expect("ca key"),
            key_before
        );
        assert!(!status_at(dir.path(), now(), DEFAULT_RENEW_WITHIN_DAYS).needs_renewal(30));

        fs::remove_file(leaf_cert_path(dir.path(), "redis")).expect("remove leaf");
        let outcome = renew(dir.path(), DEFAULT_RENEW_WITHIN_DAYS, now()).expect("renew missing");
        assert!(outcome.renewed);
        assert!(outcome.reasons.iter().any(|r| r.contains("missing")));
        assert!(!status_at(dir.path(), now(), DEFAULT_RENEW_WITHIN_DAYS).needs_renewal(30));
    }

    #[test]
    fn renew_refuses_an_expired_ca_and_names_the_rollover() {
        let dir = tempdir();
        init(dir.path(), false).expect("init");
        let later = now() + time::Duration::days(4000);
        let error = renew(dir.path(), DEFAULT_RENEW_WITHIN_DAYS, later).expect_err("expired ca");
        assert!(matches!(error, Error::CaExpired { .. }), "{error}");
        assert!(error.to_string().contains("ca rotate --stage"));
    }

    #[test]
    fn rotate_is_atomic_and_rollback_restores_the_previous_generation() {
        let dir = tempdir();
        init(dir.path(), false).expect("init");
        let before = leaf_paths(dir.path());
        let rotation = crate::cert::rotate_generation(dir.path()).expect("rotate");
        let after = leaf_paths(dir.path());
        assert_ne!(before, after);
        let previous = rotation.previous.expect("previous generation");
        let warning = crate::cert::rollback_generation(dir.path(), &previous).expect("rollback");
        assert!(warning.is_none(), "{warning:?}");
        assert_eq!(leaf_paths(dir.path()), before);
        assert!(status_at(dir.path(), now(), DEFAULT_RENEW_WITHIN_DAYS).ok);
    }

    #[test]
    fn staging_carries_leaves_and_ca_but_never_the_ca_key() {
        let dir = tempdir();
        init(dir.path(), false).expect("init");
        let warning = sync_staging(dir.path()).expect("sync staging");
        assert!(warning.is_none(), "{warning:?}");
        let staging = dir.path().join("staging");
        assert!(staging.join("ca.crt").is_file());
        assert!(staging.join("bundle.crt").is_file());
        assert!(staging.join("postgres.crt").is_file());
        assert!(staging.join("postgres.key").is_file());
        assert!(!staging.join("ca.key").exists());
        assert!(!staging.join("ca.previous.crt").exists());

        let public = dir.path().join(crate::cert::PUBLIC_DIR);
        assert!(public.join("ca.crt").is_file());
        assert!(public.join("postgres.crt").is_file());
        assert!(public.join("redis.crt").is_file());
        assert!(!public.join("postgres.key").exists());
        assert!(!public.join("ca.key").exists());
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt as _;
            let dir_mode = std::fs::metadata(&public)
                .expect("public metadata")
                .permissions()
                .mode()
                & 0o777;
            let file_mode = std::fs::metadata(public.join("postgres.crt"))
                .expect("public leaf metadata")
                .permissions()
                .mode()
                & 0o777;
            assert_eq!(dir_mode, 0o755, "the worker can traverse the public copy");
            assert_eq!(file_mode, 0o644, "the public leaf is readable, not private");
        }
    }

    #[test]
    fn public_mount_directory_stays_stable_across_rotation_and_sync() {
        let dir = tempdir();
        init(dir.path(), false).expect("init");
        let public = dir.path().join(crate::cert::PUBLIC_DIR);
        let before_leaf = fs::read(public.join("postgres.crt")).expect("before leaf");
        #[cfg(unix)]
        let before_inode = {
            use std::os::unix::fs::MetadataExt as _;
            fs::metadata(&public).expect("public metadata").ino()
        };

        crate::cert::rotate(dir.path()).expect("rotate");
        let rotated_leaf = fs::read(public.join("postgres.crt")).expect("rotated leaf");
        assert_ne!(before_leaf, rotated_leaf);
        assert!(public.join("current").is_symlink());
        #[cfg(unix)]
        {
            use std::os::unix::fs::MetadataExt as _;
            assert_eq!(
                fs::metadata(&public).expect("public metadata").ino(),
                before_inode,
                "rotation must not replace the directory the worker mounts"
            );
        }

        let warning = crate::cert::sync_staging(dir.path()).expect("sync");
        assert!(warning.is_none(), "{warning:?}");
        let synced_leaf = fs::read(public.join("postgres.crt")).expect("synced leaf");
        assert_eq!(
            synced_leaf, rotated_leaf,
            "sync republishes the active generation's public certificates"
        );
        #[cfg(unix)]
        {
            use std::os::unix::fs::MetadataExt as _;
            assert_eq!(
                fs::metadata(&public).expect("public metadata").ino(),
                before_inode,
                "sync must not replace the directory the worker mounts"
            );
        }
    }

    #[test]
    fn a_stale_monitoring_copy_does_not_block_rotation_or_rollback() {
        let dir = tempdir();
        init(dir.path(), false).expect("init");
        let before = leaf_paths(dir.path());
        let public_generations = dir.path().join(crate::cert::PUBLIC_DIR).join("generations");
        fs::remove_dir_all(&public_generations).expect("remove public generations");
        fs::write(&public_generations, b"blocked").expect("block public generations path");

        let rotation = crate::cert::rotate_generation(dir.path())
            .expect("private rotation succeeds without the monitoring copy");
        assert_ne!(leaf_paths(dir.path()), before);
        assert!(
            rotation
                .generation
                .public_warning
                .as_deref()
                .is_some_and(|warning| warning.contains("public TLS certificate copy")),
            "the operator must be told the monitoring copy was not refreshed: {:?}",
            rotation.generation.public_warning
        );
        let sync_warning = crate::cert::sync_staging(dir.path())
            .expect("staging sync succeeds without the monitoring copy");
        assert!(
            sync_warning
                .as_deref()
                .is_some_and(|warning| warning.contains("public TLS certificate copy")),
            "sync reports the monitoring copy warning instead of failing: {sync_warning:?}"
        );

        let previous = rotation.previous.expect("previous generation");
        let rollback_warning = crate::cert::rollback_generation(dir.path(), &previous)
            .expect("private rollback succeeds without the monitoring copy");
        assert!(
            rollback_warning
                .as_deref()
                .is_some_and(|warning| warning.contains("public TLS certificate copy")),
            "rollback returns the monitoring copy warning: {rollback_warning:?}"
        );
        assert_eq!(leaf_paths(dir.path()), before);
    }

    #[test]
    fn legacy_migration_public_warning_survives_a_later_rotation_failure() {
        let source = tempdir();
        init(source.path(), false).expect("init source");
        let legacy = tempdir();
        for (from, to) in [
            (ca_cert_path(source.path()), ca_cert_path(legacy.path())),
            (ca_key_path(source.path()), ca_key_path(legacy.path())),
            (
                crate::cert::bundle_path(source.path()),
                crate::cert::bundle_path(legacy.path()),
            ),
        ] {
            fs::write(to, fs::read(from).expect("read source")).expect("copy flat legacy file");
        }
        for service in SERVICES {
            for (from, to) in [
                (
                    leaf_cert_path(source.path(), service.name),
                    leaf_cert_path(legacy.path(), service.name),
                ),
                (
                    leaf_key_path(source.path(), service.name),
                    leaf_key_path(legacy.path(), service.name),
                ),
            ] {
                fs::write(to, fs::read(from).expect("read source leaf"))
                    .expect("copy flat legacy leaf");
            }
        }
        fs::write(ca_key_path(legacy.path()), "not a private key").expect("corrupt legacy key");
        fs::create_dir_all(legacy.path().join(crate::cert::PUBLIC_DIR)).expect("public root");
        fs::write(
            legacy
                .path()
                .join(crate::cert::PUBLIC_DIR)
                .join("generations"),
            b"blocked",
        )
        .expect("block public generations");

        let error = crate::cert::rotate_generation(legacy.path())
            .expect_err("the migrated layout carries an unusable key");
        assert!(
            matches!(error, Error::WithWarning { .. }),
            "the migration warning must accompany the later failure: {error:?}"
        );
        let text = error.to_string();
        assert!(text.contains("public TLS certificate copy"), "{text}");
        assert!(text.contains("CA key"), "{text}");
    }

    #[test]
    fn backup_success_is_recorded_only_after_the_output_file_is_written() {
        let dir = tempdir();
        let tls = dir.path().join("tls");
        init(&tls, false).expect("init");
        let out_dir = dir.path().join("backup-target-is-a-directory");
        fs::create_dir_all(&out_dir).expect("directory output");
        let error = write_ca_backup(&tls, &out_dir, "passphrase")
            .expect_err("writing over a directory must fail");
        assert!(
            error.to_string().contains("backup-target-is-a-directory"),
            "{error}"
        );
        let trail = crate::audit::read(&tls).expect("audit trail");
        assert!(
            trail.records.iter().all(|row| row.action != "backup"),
            "a failed output write must not leave a backup/ok receipt: {:?}",
            trail.records
        );

        let out = dir.path().join("nested").join("ca-backup.json");
        let warning = write_ca_backup(&tls, &out, "passphrase").expect("backup written");
        assert!(
            warning.is_none(),
            "audit receipt should be written: {warning:?}"
        );
        assert!(out.is_file());
        let trail = crate::audit::read(&tls).expect("audit trail");
        let backup = trail
            .records
            .iter()
            .find(|row| row.action == "backup" && row.outcome == "ok")
            .expect("backup/ok row");
        let active_fingerprint =
            certificate_fingerprint(&fs::read_to_string(ca_cert_path(&tls)).expect("active CA"));
        assert_eq!(
            backup.root_fingerprint_sha256, active_fingerprint,
            "the backup receipt names the same active root the envelope carries"
        );
    }

    #[test]
    fn ca_rollover_stages_dual_trust_and_commits_to_the_new_root() {
        let dir = tempdir();
        init(dir.path(), false).expect("init");
        let old_ca = ca_cert_path(dir.path());
        let old_leaf_der = pem_cert_blocks(
            &fs::read_to_string(leaf_cert_path(dir.path(), "postgres")).expect("old leaf"),
        )
        .expect("pem")[0]
            .1
            .clone();
        let old_ca_der = pem_cert_blocks(&fs::read_to_string(&old_ca).expect("old ca"))
            .expect("pem")[0]
            .1
            .clone();

        let staged_at = now();
        stage_ca_rollover(dir.path(), staged_at, 7).expect("stage");
        let status = status_at(dir.path(), staged_at, DEFAULT_RENEW_WITHIN_DAYS);
        assert!(status.ok, "{:?}", status.problems);
        assert_eq!(status.rollover.state, "staged");
        assert!(!status.rollover.due);
        assert_eq!(status.ca.previous_fingerprints.len(), 1);
        assert!(status.bundle.carries_previous_ca);
        assert!(status.bundle.ok);

        // Old leaf still verifies under the old root carried in the dual-trust
        // ca.crt; the new leaf verifies under the active new root.
        let dual_text = fs::read_to_string(&old_ca).expect("dual ca");
        let dual = pem_cert_blocks(&dual_text).expect("pem");
        assert_eq!(dual.len(), 2);
        let (_, old_root) = x509_parser::parse_x509_certificate(&old_ca_der).expect("old root");
        let (_, old_leaf) = x509_parser::parse_x509_certificate(&old_leaf_der).expect("old leaf");
        assert!(old_leaf
            .verify_signature(Some(old_root.public_key()))
            .is_ok());
        let new_leaf_text =
            fs::read_to_string(leaf_cert_path(dir.path(), "postgres")).expect("new leaf");
        let new_leaf_der = pem_cert_blocks(&new_leaf_text).expect("pem")[0].1.clone();
        // Active new root is the one that is not the old root.
        let new_root_der = dual
            .iter()
            .find(|(_, der)| der != &old_ca_der)
            .expect("new root")
            .1
            .clone();
        let (_, new_root) = x509_parser::parse_x509_certificate(&new_root_der).expect("new root");
        let (_, new_leaf) = x509_parser::parse_x509_certificate(&new_leaf_der).expect("new leaf");
        assert!(new_leaf
            .verify_signature(Some(new_root.public_key()))
            .is_ok());

        // Before the overlap elapses commit refuses.
        let early = commit_ca_rollover(dir.path(), staged_at, false).expect_err("early commit");
        assert!(matches!(early, Error::OverlapNotElapsed { .. }));

        // The overlap elapsing is not enough: unattended renewal will not
        // retire the old root until services have been applied since staging.
        let after_overlap = staged_at + time::Duration::days(8);
        let unapplied =
            renew(dir.path(), DEFAULT_RENEW_WITHIN_DAYS, after_overlap).expect("renew unapplied");
        assert!(!unapplied.ca_committed);
        assert_eq!(
            status_at(dir.path(), after_overlap, DEFAULT_RENEW_WITHIN_DAYS)
                .rollover
                .state,
            "staged"
        );

        // Once the staged root has been handed to services, renewal commits
        // automatically after the overlap.
        record_services_applied(dir.path()).expect("record applied");
        let outcome = renew(dir.path(), DEFAULT_RENEW_WITHIN_DAYS, after_overlap).expect("renew");
        assert!(outcome.ca_committed);
        let previous = outcome
            .previous_generation
            .clone()
            .expect("rollback generation retained");
        assert!(dir.path().join("generations").join(&previous).is_dir());
        let status = status_at(dir.path(), after_overlap, DEFAULT_RENEW_WITHIN_DAYS);
        assert!(status.ok);
        assert_eq!(status.rollover.state, "committed");
        assert_eq!(status.ca.previous_fingerprints.len(), 0);
        assert!(!status.bundle.carries_previous_ca);
        let committed_ca = fs::read_to_string(&old_ca).expect("committed ca");
        let committed = pem_cert_blocks(&committed_ca).expect("pem");
        assert_eq!(committed.len(), 1);
        assert_eq!(committed[0].1, new_root_der);
        let (_, old_root) = x509_parser::parse_x509_certificate(&old_ca_der).expect("old root");
        let (_, old_leaf) = x509_parser::parse_x509_certificate(&old_leaf_der).expect("old leaf");
        assert!(
            old_leaf
                .verify_signature(Some(old_root.public_key()))
                .is_err()
                || old_ca_der != committed[0].1,
            "the committed trust store is the new root alone"
        );
    }

    #[test]
    fn second_stage_is_refused_until_commit() {
        let dir = tempdir();
        init(dir.path(), false).expect("init");
        stage_ca_rollover(dir.path(), now(), 7).expect("stage");
        let error = stage_ca_rollover(dir.path(), now(), 7).expect_err("second stage");
        assert!(matches!(error, Error::RolloverStaged { .. }));
    }

    #[test]
    fn backup_round_trips_and_refuses_wrong_passphrase_or_mismatched_pair() {
        let dir = tempdir();
        init(dir.path(), false).expect("init");
        let backup = backup_ca(dir.path(), "correct horse battery staple").expect("backup");
        assert!(!backup.contains("PRIVATE KEY"));
        assert!(!backup.contains(&fs::read_to_string(ca_key_path(dir.path())).expect("key")));

        let (cert, key) = read_ca_backup(&backup, "correct horse battery staple").expect("read");
        let restored = tempdir();
        restore_ca(restored.path(), &cert, &key).expect("restore");
        let status = status_at(restored.path(), now(), DEFAULT_RENEW_WITHIN_DAYS);
        assert!(status.ca.present);
        assert!(status.ca.key_matches_cert);
        assert!(status.leaves.iter().all(|leaf| !leaf.present));

        assert!(matches!(
            read_ca_backup(&backup, "wrong"),
            Err(Error::BackupDecrypt)
        ));

        // A certificate from one CA plus another CA's key is refused.
        let other = tempdir();
        init(other.path(), false).expect("init other");
        let other_key = fs::read_to_string(ca_key_path(other.path())).expect("other key");
        let mismatch = validate_ca_pair(&cert, &other_key).expect_err("mismatch");
        assert!(matches!(mismatch, Error::CaPairMismatch { .. }));
        let error = restore_ca(other.path(), &cert, &other_key).expect_err("mismatch restore");
        assert!(matches!(error, Error::CaPairMismatch { .. }));
        let existing = restore_ca(dir.path(), &cert, &key).expect_err("existing ca");
        assert!(matches!(existing, Error::CaAlreadyPresent { .. }));
    }

    #[test]
    fn apply_contract_covers_landed_links_and_keeps_explicit_slots() {
        let services: Vec<&str> = APPLY_CONTRACT.iter().map(|entry| entry.service).collect();
        for required in [
            "postgres",
            "pgbouncer",
            "redis",
            "garage",
            "smtp",
            "http-proxy",
        ] {
            assert!(
                services.contains(&required),
                "missing contract entry {required}"
            );
        }
        let postgres = APPLY_CONTRACT
            .iter()
            .find(|entry| entry.service == "postgres")
            .expect("postgres");
        assert_eq!(postgres.action, ApplyAction::Reload);
        assert_eq!(postgres.copy_oneshot, Some("postgres-tls"));
        assert!(postgres.proof.is_some());
        let garage = APPLY_CONTRACT
            .iter()
            .find(|entry| entry.service == "garage")
            .expect("garage");
        assert_eq!(garage.copy_oneshot, Some("garage-tls"));
        assert_eq!(garage.action, ApplyAction::Restart);
        assert_eq!(garage.action_service, "s3-tls");
        assert_eq!(garage.leaf, "garage");
        assert!(garage.proof.is_some());
        let smtp = APPLY_CONTRACT
            .iter()
            .find(|entry| entry.service == "smtp")
            .expect("smtp");
        assert!(matches!(smtp.action, ApplyAction::Pending(_)));
        let http: Vec<&ApplyContract> = APPLY_CONTRACT
            .iter()
            .filter(|entry| entry.service == "http-proxy")
            .collect();
        assert_eq!(http.len(), 4, "one verified leaf per HTTP seam");
        for leaf in ["core-api", "worker", "ollama", "otel-collector"] {
            let entry = http
                .iter()
                .find(|entry| entry.leaf == leaf)
                .unwrap_or_else(|| panic!("missing HTTP leaf {leaf}"));
            assert_eq!(entry.action_service, "http-proxy");
            assert_eq!(entry.copy_oneshot, Some("http-tls"));
            assert_eq!(entry.action, ApplyAction::Restart);
            assert!(entry.proof.is_some(), "no proof for {leaf}");
        }
        for entry in APPLY_CONTRACT {
            assert!(
                SERVICES.iter().any(|service| service.name == entry.leaf),
                "{} names a leaf absent from the inventory",
                entry.leaf
            );
            if entry.service != "http-proxy" {
                assert_eq!(entry.leaf, entry.service, "one leaf per service");
            }
        }
    }

    #[test]
    fn rotate_does_not_change_the_root_and_keeps_a_previous_generation() {
        let dir = tempdir();
        let before = init(dir.path(), false).expect("init");
        let ca_before = fs::read(&before.ca_cert).expect("ca");
        let _ = rotate(dir.path()).expect("rotate");
        let status = status_at(dir.path(), now(), DEFAULT_RENEW_WITHIN_DAYS);
        assert!(status.ok);
        assert_eq!(fs::read(&before.ca_cert).expect("ca"), ca_before);
    }

    #[test]
    fn expiry_leaf_after_rotate_under_fixed_clock_renews() {
        let dir = tempdir();
        init(dir.path(), false).expect("init");
        let later = now() + time::Duration::days(100);
        let outcome = renew(dir.path(), DEFAULT_RENEW_WITHIN_DAYS, later).expect("renew");
        assert!(outcome.renewed);
        assert!(outcome
            .reasons
            .iter()
            .any(|reason| reason.contains("expired")));
    }

    #[test]
    fn commit_refuses_until_every_leaf_matches_the_new_root() {
        let dir = tempdir();
        init(dir.path(), false).expect("init");
        let staged_at = now();
        stage_ca_rollover(dir.path(), staged_at, 0).expect("stage");
        // Replacing a leaf with one signed by the retired root (or any leaf
        // not issued from the active root) makes commit refuse.
        fs::remove_file(leaf_cert_path(dir.path(), "redis")).expect("remove leaf");
        let error = commit_ca_rollover(dir.path(), staged_at, true).expect_err("missing leaf");
        assert!(matches!(error, Error::LeavesNotReady { .. }), "{error}");
        assert_eq!(
            read_rollover(dir.path()).map(|r| r.state),
            Some("staged".to_string())
        );
    }

    #[test]
    fn restore_rejects_a_leaf_pair_as_a_ca_pair() {
        let dir = tempdir();
        init(dir.path(), false).expect("init");
        let leaf_cert = fs::read_to_string(leaf_cert_path(dir.path(), "postgres")).expect("leaf");
        let leaf_key = fs::read_to_string(leaf_key_path(dir.path(), "postgres")).expect("leaf key");
        let error = validate_ca_pair(&leaf_cert, &leaf_key).expect_err("leaf is not a CA");
        assert!(matches!(error, Error::Malformed { .. }), "{error}");
        let restored = tempdir();
        let error = restore_ca(restored.path(), &leaf_cert, &leaf_key).expect_err("leaf restore");
        assert!(matches!(error, Error::Malformed { .. }), "{error}");
    }

    #[test]
    fn an_expired_root_is_replaced_through_the_staged_rollover() {
        let dir = tempdir();
        init(dir.path(), false).expect("init");
        let old_key = fs::read_to_string(ca_key_path(dir.path())).expect("old key");
        let later = now() + time::Duration::days(4000);
        stage_ca_rollover(dir.path(), later, 0).expect("stage replaces an expired root");
        let status = status_at(dir.path(), later, DEFAULT_RENEW_WITHIN_DAYS);
        assert!(status.ok, "{:?}", status.problems);
        assert_eq!(status.rollover.state, "staged");
        assert!(status.ca.days_remaining.unwrap() > 3000);
        commit_ca_rollover(dir.path(), later, true).expect("commit");
        let status = status_at(dir.path(), later, DEFAULT_RENEW_WITHIN_DAYS);
        assert_eq!(status.rollover.state, "committed");
        assert!(status.ok);
        // The retired root key does not survive in any retained generation.
        let generations = dir.path().join("generations");
        for entry in fs::read_dir(&generations).expect("generations").flatten() {
            let key = entry.path().join("ca.key");
            if key.is_file() {
                let retained = fs::read_to_string(&key).unwrap_or_default();
                assert_ne!(
                    retained,
                    old_key,
                    "old CA key survived in {}",
                    key.display()
                );
            }
        }
    }

    #[test]
    fn a_mismatched_or_corrupt_leaf_key_is_reported_and_renewed() {
        let dir = tempdir();
        init(dir.path(), false).expect("init");
        fs::write(leaf_key_path(dir.path(), "redis"), "not a private key\n").expect("corrupt key");
        let status = status_at(dir.path(), now(), DEFAULT_RENEW_WITHIN_DAYS);
        assert!(!status.ok);
        let redis = status
            .leaves
            .iter()
            .find(|leaf| leaf.service == "redis")
            .expect("redis leaf");
        assert!(redis.key_present);
        assert!(!redis.key_matches_cert);
        assert_eq!(redis.severity, Severity::Failure);
        assert!(status.needs_renewal(DEFAULT_RENEW_WITHIN_DAYS));
        let outcome = renew(dir.path(), DEFAULT_RENEW_WITHIN_DAYS, now()).expect("renew");
        assert!(outcome.renewed);
        assert!(outcome
            .reasons
            .iter()
            .any(|reason| reason.contains("private key")));
        let status = status_at(dir.path(), now(), DEFAULT_RENEW_WITHIN_DAYS);
        assert!(status.ok, "{:?}", status.problems);
    }

    #[test]
    fn commit_refuses_a_corrupt_leaf_key() {
        let dir = tempdir();
        init(dir.path(), false).expect("init");
        let staged_at = now();
        stage_ca_rollover(dir.path(), staged_at, 0).expect("stage");
        fs::write(leaf_key_path(dir.path(), "postgres"), "not a private key\n").expect("key");
        let error = commit_ca_rollover(dir.path(), staged_at, true).expect_err("bad key");
        assert!(matches!(error, Error::LeavesNotReady { .. }), "{error}");
    }

    #[test]
    fn concurrent_rotations_do_not_prune_the_active_generation() {
        let dir = tempdir();
        init(dir.path(), false).expect("init");
        let barrier = std::sync::Arc::new(std::sync::Barrier::new(4));
        let mut handles = Vec::new();
        for _ in 0..4 {
            let path = dir.path().to_path_buf();
            let barrier = barrier.clone();
            handles.push(std::thread::spawn(move || {
                barrier.wait();
                crate::cert::rotate_generation(&path).map(|rotation| rotation.current)
            }));
        }
        for handle in handles {
            handle.join().expect("thread").expect("rotation");
        }
        let current = crate::cert::current_generation_id(dir.path()).expect("current");
        assert!(
            dir.path().join("generations").join(&current).is_dir(),
            "the active generation survived concurrent pruning"
        );
        let status = status_at(dir.path(), now(), DEFAULT_RENEW_WITHIN_DAYS);
        assert!(status.ok, "{:?}", status.problems);
    }

    #[test]
    fn rollback_restores_the_staged_rollover_record_and_retries_commit() {
        let dir = tempdir();
        init(dir.path(), false).expect("init");
        let staged_at = now();
        stage_ca_rollover(dir.path(), staged_at, 0).expect("stage");
        let staged_generation = current_generation_id(dir.path()).expect("staged generation");
        commit_ca_rollover(dir.path(), staged_at, true).expect("commit");
        let status = status_at(dir.path(), staged_at, DEFAULT_RENEW_WITHIN_DAYS);
        assert_eq!(status.rollover.state, "committed");

        // Rolling back to the retained staged generation restores its staged
        // record too, so a retry can commit without being told it is not staged.
        let warning =
            crate::cert::rollback_generation(dir.path(), &staged_generation).expect("rollback");
        assert!(warning.is_none(), "{warning:?}");
        let status = status_at(dir.path(), staged_at, DEFAULT_RENEW_WITHIN_DAYS);
        assert_eq!(status.rollover.state, "staged");
        commit_ca_rollover(dir.path(), staged_at, true).expect("retry commit");
        assert_eq!(
            status_at(dir.path(), staged_at, DEFAULT_RENEW_WITHIN_DAYS)
                .rollover
                .state,
            "committed"
        );
    }

    #[test]
    fn renewal_and_commit_keep_the_pre_renewal_generation_for_rollback() {
        let dir = tempdir();
        init(dir.path(), false).expect("init");
        let staged_at = now();
        stage_ca_rollover(dir.path(), staged_at, 0).expect("stage");
        record_services_applied(dir.path()).expect("services accepted the staged root");
        let before_renewal = current_generation_id(dir.path()).expect("generation before renewal");

        let later = staged_at + time::Duration::days(70);
        let outcome = renew(dir.path(), DEFAULT_RENEW_WITHIN_DAYS, later).expect("renew");
        assert!(
            outcome.renewed,
            "the staged leaves entered the renewal window"
        );
        assert!(
            outcome.ca_committed,
            "the elapsed overlap commits in the same run"
        );
        assert_eq!(
            outcome.previous_generation.as_deref(),
            Some(before_renewal.as_str())
        );
        assert!(
            dir.path()
                .join(GENERATIONS_DIR)
                .join(&before_renewal)
                .is_dir(),
            "the pre-renewal generation survives both publications until application succeeds"
        );
        let warning = crate::cert::rollback_generation(dir.path(), &before_renewal)
            .expect("a failed apply can restore the pre-renewal generation");
        assert!(warning.is_none(), "{warning:?}");
    }

    #[test]
    fn renewal_failure_keeps_the_audit_warning_when_its_receipt_is_unwritable() {
        let dir = tempdir();
        let tls = dir.path().join("tls");
        fs::create_dir_all(tls.join(crate::audit::AUDIT_FILE)).expect("block audit path");
        let error = renew_now(&tls, 30).expect_err("renewal needs a CA");
        assert!(
            matches!(error, Error::WithWarning { .. }),
            "the audit warning must be attached to the renewal error: {error:?}"
        );
        assert!(error.to_string().contains("no internal CA"), "{error}");
        assert!(
            error.to_string().contains("audit trail not updated"),
            "{error}"
        );

        let locked = dir.path().join("locked");
        fs::create_dir_all(locked.join(crate::audit::AUDIT_FILE)).expect("block locked audit");
        {
            let _lock = lock_generations(&locked).expect("lock");
            let error = renew_now_locked(&locked, 30).expect_err("locked renewal needs a CA");
            assert!(matches!(error, Error::WithWarning { .. }), "{error:?}");
            assert!(
                error.to_string().contains("audit trail not updated"),
                "{error}"
            );
        }
    }

    #[test]
    fn concurrent_restores_publish_only_one_ca() {
        let source = tempdir();
        init(source.path(), false).expect("init source");
        let backup = backup_ca(source.path(), "long backup passphrase").expect("backup");
        let (cert, key) = read_ca_backup(&backup, "long backup passphrase").expect("read");
        let target = tempdir();
        let barrier = std::sync::Arc::new(std::sync::Barrier::new(2));
        let mut handles = Vec::new();
        for _ in 0..2 {
            let dir = target.path().to_path_buf();
            let cert = cert.clone();
            let key = key.clone();
            let barrier = barrier.clone();
            handles.push(std::thread::spawn(move || {
                barrier.wait();
                restore_ca(&dir, &cert, &key)
            }));
        }
        let results: Vec<_> = handles
            .into_iter()
            .map(|handle| handle.join().expect("thread"))
            .collect();
        assert_eq!(results.iter().filter(|result| result.is_ok()).count(), 1);
        assert_eq!(
            results
                .iter()
                .filter(|result| matches!(result, Err(Error::CaAlreadyPresent { .. })))
                .count(),
            1
        );
    }

    #[test]
    fn issuance_rotation_and_rollover_leave_an_append_only_audit_trail() {
        let dir = tempdir();
        let tls = dir.path().join("tls");
        init(&tls, false).expect("init");
        rotate(&tls).expect("rotate");
        let staged = stage_ca_rollover_now(&tls, 7).expect("stage");
        let committed = commit_ca_rollover_now(&tls, true).expect("commit");
        let _ = committed;
        assert!(staged.leaves.iter().all(|leaf| leaf.cert.is_file()));

        let rows = crate::audit::read(&tls).expect("audit trail").records;
        let actions: Vec<&str> = rows.iter().map(|row| row.action.as_str()).collect();
        for expected in ["issue", "rotate", "ca-stage", "ca-commit"] {
            assert!(
                actions.contains(&expected),
                "missing {expected}: {actions:?}"
            );
        }
        assert!(
            rows.iter().all(|row| row.outcome == "ok"),
            "every lifecycle row should pass: {rows:?}"
        );
        assert!(
            rows.iter().any(|row| row.action == "ca-stage"
                && row
                    .root_fingerprint_sha256
                    .as_deref()
                    .is_some_and(|value| value.len() == 64)),
            "the rollover row carries the new root fingerprint"
        );
        let raw = std::fs::read_to_string(tls.join(crate::audit::AUDIT_FILE)).expect("raw audit");
        for forbidden in ["PRIVATE KEY", "BEGIN CERTIFICATE", "BEGIN EC PRIVATE KEY"] {
            assert!(!raw.contains(forbidden), "audit leaked {forbidden}");
        }
    }

    #[test]
    fn status_reports_one_generation_while_rotations_run() {
        let dir = tempdir();
        init(dir.path(), false).expect("init");
        let path = dir.path().to_path_buf();
        let stop = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
        let worker_stop = stop.clone();
        let writer = std::thread::spawn(move || {
            for _ in 0..20 {
                crate::cert::rotate_generation(&path).expect("rotate");
            }
            worker_stop.store(true, std::sync::atomic::Ordering::SeqCst);
        });
        while !stop.load(std::sync::atomic::Ordering::SeqCst) {
            let status = status_at(dir.path(), now(), DEFAULT_RENEW_WITHIN_DAYS);
            assert!(status.ok, "mixed-generation read: {:?}", status.problems);
            assert!(
                status
                    .leaves
                    .iter()
                    .all(|leaf| leaf.key_matches_cert && leaf.verifies_against_ca),
                "status mixed a certificate from one generation with a key from another: {:?}",
                status.problems
            );
        }
        writer.join().expect("writer");
    }
}
