//! Redacted transport-TLS status snapshot shared by the host CLI and core-api.
//!
//! Purpose: the host operator's TLS directory holds `ca.key` and leaf private
//! keys, and those files must never be mounted into the API workload. This
//! module turns `lifecycle::status` into a schema-versioned JSON document that
//! carries only public lifecycle facts (fingerprints, expiry, verification,
//! SAN drift, rollover/apply/renewal/schedule state, and redacted problems) and
//! writes it atomically to `<tls-dir>/status/status.json`. The API reads that
//! file alone and never opens a key or the raw TLS directory.
//!
//! The snapshot keeps key/certificate match booleans because the host computed
//! them from the key files before redacting; the API carries those booleans
//! through without touching keys.
//!
//! Non-purpose: no certificate parsing (owned by `lifecycle::status`), no
//! private key material, and no host filesystem paths in the JSON.

use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};
use time::format_description::well_known::Rfc3339;
use time::OffsetDateTime;

use crate::lifecycle::{active_generation_id, services_applied_generation, Severity};

/// Schema identifier carried by every status snapshot.
pub const STATUS_SNAPSHOT_SCHEMA: &str = "marula-tls-status/1";
/// Directory beneath the host TLS directory that holds the public snapshot.
pub const STATUS_DIR: &str = "status";
/// The snapshot file name inside [`STATUS_DIR`].
pub const STATUS_FILE: &str = "status.json";

/// The snapshot path for a host TLS directory: `<dir>/status/status.json`.
#[must_use]
pub fn snapshot_path(dir: &Path) -> PathBuf {
    dir.join(STATUS_DIR).join(STATUS_FILE)
}

/// Why a status snapshot could not be written or read.
#[derive(Debug, thiserror::Error)]
pub enum SnapshotError {
    #[error("status snapshot {path} is missing or unreadable: {source}")]
    Io {
        path: PathBuf,
        #[source]
        source: std::io::Error,
    },
    #[error("status snapshot {path} is not valid JSON: {source}")]
    Json {
        path: PathBuf,
        #[source]
        source: serde_json::Error,
    },
    #[error("status snapshot {path} has unsupported schema {found:?} (expected {expected})")]
    Schema {
        path: PathBuf,
        found: String,
        expected: &'static str,
    },
}

impl SnapshotError {
    /// True when the snapshot file simply does not exist yet (a stack that has
    /// not written its status snapshot), so a reader can answer a graceful
    /// "not configured" state instead of an error.
    #[must_use]
    pub fn is_not_found(&self) -> bool {
        matches!(
            self,
            Self::Io { source, .. } if source.kind() == std::io::ErrorKind::NotFound
        )
    }
}

/// The active root CA's public status, as written by the host.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct CaSnapshot {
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
}

/// Whether `bundle.crt` carries the public roots followed by the internal CA.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct BundleSnapshot {
    pub present: bool,
    pub ok: bool,
    pub carries_ca: bool,
    pub carries_previous_ca: bool,
    pub error: Option<String>,
}

/// One leaf certificate's public status and host-computed checks.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct LeafSnapshot {
    pub service: String,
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
    /// `ok`, `warning`, or `failure`, computed by the host.
    pub severity: String,
    pub error: Option<String>,
}

/// Staged or committed CA rollover metadata.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct RolloverSnapshot {
    pub state: String,
    pub old_fingerprint: Option<String>,
    pub new_fingerprint: Option<String>,
    pub staged_at: Option<String>,
    pub commit_after: Option<String>,
    pub committed_at: Option<String>,
    pub due: bool,
}

/// The installed renewal schedule.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct ScheduleSnapshot {
    pub schedule: String,
    pub runner: String,
    pub command: String,
}

/// The last renewal result.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct RenewalSnapshot {
    pub last_run: String,
    pub result: String,
    pub summary: String,
    pub renewed: bool,
    pub ca_committed: bool,
}

/// Whether the running services have loaded the active generation.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct ApplySnapshot {
    pub active_generation: Option<String>,
    pub services_applied_generation: Option<String>,
    pub applied: bool,
    pub pending_apply: bool,
}

/// The schema-versioned, redacted transport certificate status snapshot.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct StatusSnapshot {
    /// Always [`STATUS_SNAPSHOT_SCHEMA`] for this version.
    pub schema: String,
    /// RFC 3339 timestamp when the host wrote this snapshot.
    pub generated_at: String,
    /// `healthy`, `warning`, or `failure`.
    pub state: String,
    pub ok: bool,
    pub has_warnings: bool,
    pub ca: CaSnapshot,
    pub bundle: BundleSnapshot,
    pub leaves: Vec<LeafSnapshot>,
    pub rollover: RolloverSnapshot,
    pub schedule: Option<ScheduleSnapshot>,
    pub last_renewal: Option<RenewalSnapshot>,
    pub last_apply: ApplySnapshot,
    /// Redacted problem descriptions; host paths are `$TLS_DIR`.
    pub problems: Vec<String>,
}

fn severity_word(severity: Severity) -> &'static str {
    match severity {
        Severity::Ok => "ok",
        Severity::Warning => "warning",
        Severity::Failure => "failure",
    }
}

/// Replaces the host TLS directory path with `$TLS_DIR` and strips any PEM
/// block/private-key marker from operator-facing snapshot text.
#[must_use]
pub fn redact_status_text(text: &str, dir: &Path) -> String {
    let mut out = text.to_string();
    let raw = dir.display().to_string();
    // Replace the longer canonical path before the raw path: otherwise the raw
    // replacement rewrites the prefix and the canonical form can no longer match,
    // leaving the host's parent path in the snapshot.
    if let Ok(canonical) = fs::canonicalize(dir) {
        let canonical = canonical.display().to_string();
        if !canonical.is_empty() && canonical != raw {
            out = out.replace(&canonical, "$TLS_DIR");
        }
    }
    if !raw.is_empty() {
        out = out.replace(&raw, "$TLS_DIR");
    }
    let out = scrub_command_file_args(&out);
    let out = scrub_absolute_paths(&out);
    strip_pem_material(&out)
}

/// The command-flag names whose following argument is a host file path.
const COMMAND_FILE_FLAGS: [&str; 5] = [
    "--env-file",
    "-f",
    "--file",
    "--compose-file",
    "--project-directory",
];

/// Replaces path arguments after Compose/docker file flags in operator-facing
/// text with `$FILE`, so a failed discovery summary cannot leak host paths
/// outside the TLS directory (the status snapshot is world-readable).
fn scrub_command_file_args(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut scrub_next = false;
    for token in text.split_inclusive(char::is_whitespace) {
        let trimmed = token.trim_end();
        let trailing = &token[trimmed.len()..];
        if scrub_next && !trimmed.is_empty() {
            scrub_next = false;
            out.push_str("$FILE");
            out.push_str(trailing);
            continue;
        }
        if let Some((flag, _)) = trimmed.split_once('=') {
            if COMMAND_FILE_FLAGS.contains(&flag) {
                out.push_str(flag);
                out.push_str("=$FILE");
                out.push_str(trailing);
                continue;
            }
        }
        if COMMAND_FILE_FLAGS.contains(&trimmed) {
            scrub_next = true;
        }
        out.push_str(token);
    }
    out
}

/// Replaces any remaining absolute host path in operator-facing text with
/// `$FILE`. Command output from Docker or Compose often names a host path
/// without a preceding flag (for example `open /srv/marula/marula.env:
/// permission denied`), and the snapshot is world-readable.
fn scrub_absolute_paths(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for token in text.split_inclusive(char::is_whitespace) {
        let trimmed = token.trim_end();
        let trailing = &token[trimmed.len()..];
        out.push_str(&scrub_paths_in_token(trimmed));
        out.push_str(trailing);
    }
    out
}

fn scrub_paths_in_token(token: &str) -> String {
    let chars: Vec<char> = token.chars().collect();
    let mut out = String::with_capacity(token.len());
    let mut i = 0;
    while i < chars.len() {
        let starts_path = chars[i] == '/'
            && i + 1 < chars.len()
            && (i == 0 || matches!(chars[i - 1], '=' | '"' | '\'' | '`' | '(' | '[' | '<'));
        if starts_path {
            let mut end = i + 1;
            while end < chars.len()
                && !matches!(
                    chars[end],
                    '"' | '\'' | '`' | ')' | ']' | '>' | ',' | ':' | ';'
                )
            {
                end += 1;
            }
            out.push_str("$FILE");
            i = end;
            continue;
        }
        out.push(chars[i]);
        i += 1;
    }
    out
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

/// The public template the snapshot exports in place of the installed scheduled
/// command. The installed command names host paths (executable, compose file,
/// env file); the snapshot exposes placeholders an operator can fill instead.
#[must_use]
pub fn schedule_command_template() -> String {
    format!(
        "marula tls renew --dir \"$TLS_DIR\" --within {} --apply --env-file \"$INSTALL/marula.env\" --compose-file deploy/docker-compose.yml --project marula",
        crate::cert::DEFAULT_RENEW_WITHIN_DAYS
    )
}

/// Builds the redacted snapshot from the host TLS directory. This reads the
/// host's key files through `lifecycle::status` and is for host use only.
#[must_use]
pub fn build_status_snapshot(dir: &Path) -> StatusSnapshot {
    let _lock = if dir.is_dir() {
        crate::cert::lock_dir(dir).ok()
    } else {
        None
    };
    build_status_snapshot_locked(dir)
}

fn build_status_snapshot_locked(dir: &Path) -> StatusSnapshot {
    let now = OffsetDateTime::now_utc();
    let status =
        crate::lifecycle::status_at_locked(dir, now, crate::cert::DEFAULT_RENEW_WITHIN_DAYS);
    let active_generation = active_generation_id(dir);
    let services_applied_generation = services_applied_generation(dir);
    let pending_apply =
        active_generation.is_some() && active_generation != services_applied_generation;
    let applied = active_generation.is_some() && active_generation == services_applied_generation;
    let rollover_due = status.rollover.state == "staged" && status.rollover.due;
    let has_warnings = status.has_warnings || rollover_due;
    let state = if !status.ok {
        "failure"
    } else if has_warnings {
        "warning"
    } else {
        "healthy"
    };
    let scrub = |text: &str| redact_status_text(text, dir);
    let generated_at = OffsetDateTime::now_utc()
        .format(&Rfc3339)
        .unwrap_or_else(|_| "1970-01-01T00:00:00Z".to_string());

    StatusSnapshot {
        schema: STATUS_SNAPSHOT_SCHEMA.to_string(),
        generated_at,
        state: state.to_string(),
        ok: status.ok,
        has_warnings,
        ca: CaSnapshot {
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
            error: status.ca.error.as_deref().map(&scrub),
        },
        bundle: BundleSnapshot {
            present: status.bundle.present,
            ok: status.bundle.ok,
            carries_ca: status.bundle.carries_ca,
            carries_previous_ca: status.bundle.carries_previous_ca,
            error: status.bundle.error.as_deref().map(&scrub),
        },
        leaves: status
            .leaves
            .iter()
            .map(|leaf| LeafSnapshot {
                service: leaf.service.clone(),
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
                severity: severity_word(leaf.severity).to_string(),
                error: leaf.error.as_deref().map(&scrub),
            })
            .collect(),
        rollover: RolloverSnapshot {
            state: status.rollover.state.clone(),
            old_fingerprint: status.rollover.old_fingerprint.clone(),
            new_fingerprint: status.rollover.new_fingerprint.clone(),
            staged_at: status.rollover.staged_at.clone(),
            commit_after: status.rollover.commit_after.clone(),
            committed_at: status.rollover.committed_at.clone(),
            due: status.rollover.due,
        },
        schedule: status.schedule.as_ref().map(|schedule| ScheduleSnapshot {
            schedule: schedule.schedule.clone(),
            runner: schedule.runner.clone(),
            command: schedule_command_template(),
        }),
        last_renewal: status.last_renewal.as_ref().map(|renewal| RenewalSnapshot {
            last_run: renewal.last_run.clone(),
            result: renewal.result.clone(),
            summary: scrub(&renewal.summary),
            renewed: renewal.renewed,
            ca_committed: renewal.ca_committed,
        }),
        last_apply: ApplySnapshot {
            active_generation,
            services_applied_generation,
            applied,
            pending_apply,
        },
        problems: status
            .problems
            .iter()
            .map(|problem| scrub(problem))
            .collect(),
    }
}

/// Writes `<dir>/status/status.json` atomically as directory 0755 and file
/// 0644, returning the snapshot written. Host CLI verbs call this after each
/// lifecycle change; the API only ever reads the result.
pub fn write_status_snapshot(dir: &Path) -> Result<StatusSnapshot, SnapshotError> {
    let _lock = if dir.is_dir() {
        crate::cert::lock_dir(dir).ok()
    } else {
        None
    };
    let snapshot = build_status_snapshot_locked(dir);
    let status_dir = dir.join(STATUS_DIR);
    fs::create_dir_all(&status_dir).map_err(|source| SnapshotError::Io {
        path: status_dir.clone(),
        source,
    })?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        fs::set_permissions(&status_dir, fs::Permissions::from_mode(0o755)).map_err(|source| {
            SnapshotError::Io {
                path: status_dir.clone(),
                source,
            }
        })?;
    }
    let path = status_dir.join(STATUS_FILE);
    let body = serde_json::to_vec_pretty(&snapshot).map_err(|source| SnapshotError::Json {
        path: path.clone(),
        source,
    })?;
    let stamp = OffsetDateTime::now_utc().unix_timestamp_nanos();
    let tmp = status_dir.join(format!(".status-{}-{stamp}.tmp", std::process::id()));
    let mut options = fs::OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt as _;
        options.mode(0o644);
    }
    let write_result = (|| -> Result<(), SnapshotError> {
        let mut file = options.open(&tmp).map_err(|source| SnapshotError::Io {
            path: tmp.clone(),
            source,
        })?;
        file.write_all(&body).map_err(|source| SnapshotError::Io {
            path: tmp.clone(),
            source,
        })?;
        file.sync_all().map_err(|source| SnapshotError::Io {
            path: tmp.clone(),
            source,
        })?;
        drop(file);
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt as _;
            fs::set_permissions(&tmp, fs::Permissions::from_mode(0o644)).map_err(|source| {
                SnapshotError::Io {
                    path: tmp.clone(),
                    source,
                }
            })?;
        }
        fs::rename(&tmp, &path).map_err(|source| SnapshotError::Io {
            path: path.clone(),
            source,
        })?;
        Ok(())
    })();
    if write_result.is_err() {
        let _ = fs::remove_file(&tmp);
    }
    write_result?;
    Ok(snapshot)
}

/// Reads and validates a status snapshot file. This opens only `path`; it
/// never touches the host TLS directory or any key file.
pub fn read_status_snapshot(path: &Path) -> Result<StatusSnapshot, SnapshotError> {
    let text = fs::read_to_string(path).map_err(|source| SnapshotError::Io {
        path: path.to_path_buf(),
        source,
    })?;
    let snapshot: StatusSnapshot =
        serde_json::from_str(&text).map_err(|source| SnapshotError::Json {
            path: path.to_path_buf(),
            source,
        })?;
    if snapshot.schema != STATUS_SNAPSHOT_SCHEMA {
        return Err(SnapshotError::Schema {
            path: path.to_path_buf(),
            found: snapshot.schema,
            expected: STATUS_SNAPSHOT_SCHEMA,
        });
    }
    Ok(snapshot)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::cert::init;

    fn fresh_dir() -> tempfile::TempDir {
        let dir = tempfile::tempdir().expect("tempdir");
        init(dir.path(), false).expect("init CA");
        dir
    }

    #[test]
    fn snapshot_round_trips_without_paths_or_key_material() {
        let dir = fresh_dir();
        let written = write_status_snapshot(dir.path()).expect("write snapshot");
        let path = snapshot_path(dir.path());
        assert!(path.is_file());
        let read = read_status_snapshot(&path).expect("read snapshot");
        assert_eq!(read, written);
        assert_eq!(read.schema, STATUS_SNAPSHOT_SCHEMA);
        assert_eq!(read.state, "healthy");
        assert_eq!(read.leaves.len(), crate::cert::SERVICES.len());
        assert!(read
            .ca
            .fingerprint_sha256
            .as_deref()
            .is_some_and(|fp| fp.len() == 64));

        let raw = fs::read_to_string(&path).expect("snapshot text");
        assert!(!raw.contains("PRIVATE KEY"));
        assert!(!raw.contains("BEGIN CERTIFICATE"));
        assert!(!raw.contains(&dir.path().display().to_string()));
        let ca_key = fs::read_to_string(crate::ca_key_path(dir.path())).expect("ca key");
        assert!(!raw.contains(&ca_key));
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt as _;
            let dir_mode = fs::metadata(path.parent().expect("status dir"))
                .expect("dir metadata")
                .permissions()
                .mode()
                & 0o777;
            let file_mode = fs::metadata(&path)
                .expect("file metadata")
                .permissions()
                .mode()
                & 0o777;
            assert_eq!(dir_mode, 0o755, "snapshot dir is world-readable");
            assert_eq!(file_mode, 0o644, "snapshot file is world-readable");
        }
    }

    #[test]
    fn snapshot_redacts_host_paths_and_exports_a_schedule_command_template() {
        let dir = fresh_dir();
        fs::remove_file(crate::leaf_cert_path(dir.path(), "redis")).expect("remove leaf");
        let host_root = dir.path().parent().expect("parent").join("marula-release");
        crate::lifecycle::write_schedule(
            dir.path(),
            &crate::lifecycle::ScheduleInfo {
                schedule: "daily".into(),
                runner: "cron".into(),
                command: format!(
                    "{}/marula-installer tls renew --dir {} --within 30 --apply --compose-file {}/deploy/docker-compose.yml --env-file {}/marula.env --project marula",
                    host_root.display(),
                    dir.path().display(),
                    host_root.display(),
                    host_root.display()
                ),
            },
        )
        .expect("schedule");
        let snapshot = write_status_snapshot(dir.path()).expect("write snapshot");
        assert_eq!(snapshot.state, "failure");
        assert!(!snapshot.ok);
        assert!(snapshot
            .problems
            .iter()
            .any(|problem| problem.contains("$TLS_DIR")));
        let raw = fs::read_to_string(snapshot_path(dir.path())).expect("snapshot text");
        assert!(!raw.contains(&dir.path().display().to_string()));
        assert!(!raw.contains(&host_root.display().to_string()));
        let command = &snapshot.schedule.as_ref().expect("schedule").command;
        assert!(command.contains("$TLS_DIR"));
        assert!(command.contains("$INSTALL/marula.env"));
        assert!(command.contains("deploy/docker-compose.yml"));
        assert!(!command.contains("marula-installer"));
    }

    #[test]
    fn schedule_template_never_exposes_installed_host_paths() {
        let dir = fresh_dir();
        crate::lifecycle::write_schedule(
            dir.path(),
            &crate::lifecycle::ScheduleInfo {
                schedule: "daily".into(),
                runner: "systemd user timer".into(),
                command: "/opt/marula/bin/marula tls renew --dir /srv/marula/tls --within 30 --apply --compose-file /srv/marula/deploy/docker-compose.yml --env-file /srv/marula/marula.env --project marula".into(),
            },
        )
        .expect("schedule");
        let snapshot = build_status_snapshot(dir.path());
        let command = &snapshot.schedule.as_ref().expect("schedule").command;
        assert_eq!(command, &schedule_command_template());
        assert!(!command.contains("/opt/"));
        assert!(!command.contains("/srv/"));
    }

    #[test]
    fn redaction_replaces_the_canonical_path_before_the_relative_path() {
        let unique = format!(
            "target/snapshot-redact-{}-{}",
            std::process::id(),
            OffsetDateTime::now_utc().unix_timestamp_nanos()
        );
        let root = PathBuf::from(&unique);
        let dir = root.join("deploy").join("tls");
        fs::create_dir_all(&dir).expect("create");
        let canonical = fs::canonicalize(&dir).expect("canonicalize");
        let text = format!("error reading {}/leaf.crt", canonical.display());
        let redacted = redact_status_text(&text, &dir);
        let _ = fs::remove_dir_all(&root);
        assert!(!redacted.contains(&canonical.display().to_string()));
        assert!(redacted.contains("$TLS_DIR/leaf.crt"), "{redacted}");
    }

    #[test]
    fn renewal_failure_summaries_redact_compose_file_arguments() {
        let dir = fresh_dir();
        let summary = format!(
            "renewal discovery for {} failed: docker compose --project-name marula --env-file /srv/marula/marula.env -f /srv/marula/deploy/docker-compose.yml ps exited 1: permission denied",
            dir.path().display()
        );
        let _ = crate::lifecycle::record_renewal_failure_now(dir.path(), &summary);
        let snapshot = write_status_snapshot(dir.path()).expect("snapshot");
        let stored = &snapshot.last_renewal.as_ref().expect("renewal").summary;
        assert!(!stored.contains("/srv/marula/marula.env"), "{stored}");
        assert!(!stored.contains("/srv/marula/deploy"), "{stored}");
        assert!(stored.contains("--env-file $FILE"), "{stored}");
        assert!(stored.contains("-f $FILE"), "{stored}");
        assert!(stored.contains("permission denied"), "{stored}");
        assert!(stored.contains("$TLS_DIR"), "{stored}");
    }

    #[test]
    fn renewal_failure_summaries_redact_unflagged_host_paths_in_stderr() {
        let dir = fresh_dir();
        let summary = format!(
            "renewal for {} failed: open /srv/marula/marula.env: permission denied; stat \"/var/lib/docker/volumes/marula-certs\" refused",
            dir.path().display()
        );
        let _ = crate::lifecycle::record_renewal_failure_now(dir.path(), &summary);
        let snapshot = write_status_snapshot(dir.path()).expect("snapshot");
        let stored = &snapshot.last_renewal.as_ref().expect("renewal").summary;
        assert!(!stored.contains("/srv/marula"), "{stored}");
        assert!(!stored.contains("/var/lib/docker"), "{stored}");
        assert!(stored.contains("open $FILE: permission denied"), "{stored}");
        assert!(stored.contains("\"$FILE\""), "{stored}");
        assert!(stored.contains("$TLS_DIR"), "{stored}");
    }

    #[test]
    fn pending_apply_is_true_when_an_active_generation_has_no_applied_record() {
        let dir = fresh_dir();
        let snapshot = write_status_snapshot(dir.path()).expect("snapshot");
        let active = snapshot
            .last_apply
            .active_generation
            .clone()
            .expect("fresh init publishes an active generation");
        assert!(snapshot.last_apply.pending_apply);
        assert!(!snapshot.last_apply.applied);
        crate::lifecycle::record_services_applied(dir.path()).expect("record applied");
        let applied = write_status_snapshot(dir.path()).expect("snapshot applied");
        assert_eq!(
            applied.last_apply.services_applied_generation.as_deref(),
            Some(active.as_str())
        );
        assert!(!applied.last_apply.pending_apply);
        assert!(applied.last_apply.applied);
    }

    #[test]
    fn read_reports_missing_file_and_rejects_unknown_schema() {
        let dir = tempfile::tempdir().expect("tempdir");
        let missing = snapshot_path(dir.path());
        let error = read_status_snapshot(&missing).expect_err("missing snapshot");
        assert!(error.is_not_found());
        let path = dir.path().join("status.json");
        fs::write(
            &path,
            r#"{"schema":"other/9","generated_at":"x","state":"healthy","ok":true,"has_warnings":false,"ca":{"present":false,"fingerprint_sha256":null,"subject":null,"not_before":null,"not_after":null,"days_remaining":null,"expired":false,"not_yet_valid":false,"key_matches_cert":false,"previous_fingerprints":[],"error":null},"bundle":{"present":false,"ok":false,"carries_ca":false,"carries_previous_ca":false,"error":null},"leaves":[],"rollover":{"state":"none","old_fingerprint":null,"new_fingerprint":null,"staged_at":null,"commit_after":null,"committed_at":null,"due":false},"schedule":null,"last_renewal":null,"last_apply":{"active_generation":null,"services_applied_generation":null,"applied":false,"pending_apply":false},"problems":[]}"#,
        )
        .expect("write");
        let error = read_status_snapshot(&path).expect_err("wrong schema");
        assert!(matches!(error, SnapshotError::Schema { .. }));
    }
}
