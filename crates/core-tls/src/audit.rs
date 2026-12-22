//! Append-only certificate lifecycle audit trail.
//!
//! Purpose: leave one line of safe metadata for every issuance, rotation,
//! renewal, rollover, restore and apply — when it happened, which generation
//! and root fingerprint resulted, who or what asked for it, and whether it
//! succeeded. Operators read it with `marula tls audit`; a management-plane
//! seam reads the same JSONL through [`read`]. The file is opened with
//! `O_APPEND` and never truncated or rewritten, so history survives a failed
//! rotation and a rollback leaves both attempts visible.
//!
//! Only metadata is written. No private key, PEM block, passphrase or
//! connection secret enters a record; detail strings are flattened to one
//! bounded line and callers pass only status/error text.
//!
//! Who and from where: `MARULA_TLS_ACTOR` and `MARULA_TLS_SOURCE` override the
//! defaults (`$USER` / `lifecycle`), and a process can scope a call with
//! [`with_source`]. Both fields are trimmed to short tokens so a misconfigured
//! environment cannot write an unbounded value into every row.

use std::cell::RefCell;
use std::fs::{self, OpenOptions};
use std::io::Write as _;
use std::path::Path;

use serde::{Deserialize, Serialize};
use time::format_description::well_known::Rfc3339;
use time::OffsetDateTime;

/// File name inside the TLS directory (`$TLS_DIR/audit.jsonl`).
pub const AUDIT_FILE: &str = "audit.jsonl";

/// Environment variable naming the actor recorded on new rows.
pub const ACTOR_ENV: &str = "MARULA_TLS_ACTOR";

/// Environment variable naming the source recorded on new rows.
pub const SOURCE_ENV: &str = "MARULA_TLS_SOURCE";

/// Maximum characters kept for a token field (actor/source/action/outcome).
const MAX_TOKEN: usize = 64;

/// Maximum characters kept for a free-form detail string.
const MAX_DETAIL: usize = 240;

/// One append-only lifecycle event.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct AuditRecord {
    /// UTC timestamp in RFC 3339.
    pub at: String,
    /// Lifecycle action: `issue`, `rotate`, `renew`, `ca-stage`, `ca-commit`,
    /// `restore`, `backup`, `apply`, `rollback`.
    pub action: String,
    /// Who asked: `MARULA_TLS_ACTOR`, then `$USER`, then `unknown`.
    pub actor: String,
    /// Which path asked: `cli`, a schedule label, `apply`, or `lifecycle`.
    pub source: String,
    /// `ok`, `failed`, or `rolled-back`.
    pub outcome: String,
    /// Active generation id after the action, when there is one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub generation: Option<String>,
    /// The generation an apply or rollback moved away from, when known.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub previous_generation: Option<String>,
    /// SHA-256 of the active root CA certificate, never key material.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub root_fingerprint_sha256: Option<String>,
    /// One-line operator detail (reason, summary, failing service).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub detail: Option<String>,
}

/// Fields for one new audit row, before the clock and process identity are
/// attached.
#[derive(Debug, Clone, Copy, Default)]
pub struct AuditFields<'a> {
    pub action: &'a str,
    pub outcome: &'a str,
    pub generation: Option<&'a str>,
    pub previous_generation: Option<&'a str>,
    pub root_fingerprint_sha256: Option<&'a str>,
    pub detail: Option<&'a str>,
}

impl<'a> AuditFields<'a> {
    /// Start a row with the action and outcome.
    #[must_use]
    pub fn new(action: &'a str, outcome: &'a str) -> Self {
        Self {
            action,
            outcome,
            ..Self::default()
        }
    }

    #[must_use]
    pub fn generation(mut self, value: Option<&'a str>) -> Self {
        self.generation = value;
        self
    }

    #[must_use]
    pub fn previous_generation(mut self, value: Option<&'a str>) -> Self {
        self.previous_generation = value;
        self
    }

    #[must_use]
    pub fn root_fingerprint(mut self, value: Option<&'a str>) -> Self {
        self.root_fingerprint_sha256 = value;
        self
    }

    #[must_use]
    pub fn detail(mut self, value: Option<&'a str>) -> Self {
        self.detail = value;
        self
    }
}

/// Why the audit trail could not be read or appended.
#[derive(Debug, thiserror::Error)]
pub enum AuditError {
    /// A filesystem operation failed.
    #[error("audit trail {path}: {source}")]
    Io {
        path: std::path::PathBuf,
        #[source]
        source: std::io::Error,
    },
    /// A line in the append-only file is not a valid record.
    #[error("audit trail {path}: line {line} is not a valid record: {reason}")]
    Format {
        path: std::path::PathBuf,
        line: usize,
        reason: String,
    },
}

thread_local! {
    static SOURCE: RefCell<Option<String>> = const { RefCell::new(None) };
}

/// Run `body` with `source` as the recorded source for any audit row the call
/// writes on this thread. Restores the previous value afterwards.
pub fn with_source<T>(source: &str, body: impl FnOnce() -> T) -> T {
    let previous = SOURCE.with(|cell| cell.replace(Some(token(source, "lifecycle"))));
    let result = body();
    SOURCE.with(|cell| {
        *cell.borrow_mut() = previous;
    });
    result
}

fn token(value: &str, fallback: &str) -> String {
    let cleaned: String = value
        .chars()
        .map(|c| if c.is_control() { ' ' } else { c })
        .collect();
    let trimmed = cleaned.trim();
    let text = if trimmed.is_empty() {
        fallback
    } else {
        trimmed
    };
    text.chars().take(MAX_TOKEN).collect()
}

fn detail(value: &str) -> String {
    let flattened: String = value
        .chars()
        .map(|c| if c.is_control() { ' ' } else { c })
        .collect();
    let text = flattened.trim();
    text.chars().take(MAX_DETAIL).collect()
}

fn current_actor() -> String {
    let configured = std::env::var(ACTOR_ENV).ok();
    let user = std::env::var("USER").ok();
    configured
        .as_deref()
        .or(user.as_deref())
        .map(|value| token(value, "unknown"))
        .unwrap_or_else(|| "unknown".to_owned())
}

fn current_source(default: &str) -> String {
    if let Some(source) = SOURCE.with(|cell| cell.borrow().clone()) {
        return source;
    }
    std::env::var(SOURCE_ENV)
        .ok()
        .map(|value| token(&value, default))
        .unwrap_or_else(|| token(default, "lifecycle"))
}

/// Append one row at an explicit clock. Used by tests and by lifecycle code
/// that already holds a fixed timestamp.
pub fn append_at(
    dir: &Path,
    now: OffsetDateTime,
    fields: AuditFields<'_>,
) -> Result<(), AuditError> {
    crate::cert::ensure_private_dir(dir).map_err(|error| AuditError::Io {
        path: dir.to_path_buf(),
        source: std::io::Error::other(error.to_string()),
    })?;
    let record = AuditRecord {
        at: now.format(&Rfc3339).unwrap_or_else(|_| now.to_string()),
        action: token(fields.action, "unknown"),
        actor: current_actor(),
        source: current_source("lifecycle"),
        outcome: token(fields.outcome, "unknown"),
        generation: fields.generation.map(|value| token(value, "unknown")),
        previous_generation: fields
            .previous_generation
            .map(|value| token(value, "unknown")),
        root_fingerprint_sha256: fields
            .root_fingerprint_sha256
            .map(|value| token(value, "unknown")),
        detail: fields.detail.map(detail).filter(|value| !value.is_empty()),
    };
    let path = dir.join(AUDIT_FILE);
    let mut line = serde_json::to_string(&record).map_err(|error| AuditError::Format {
        path: path.clone(),
        line: 0,
        reason: error.to_string(),
    })?;
    line.push('\n');
    let mut options = OpenOptions::new();
    options.create(true).append(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt as _;
        options.mode(0o600);
    }
    let mut file = options.open(&path).map_err(|source| AuditError::Io {
        path: path.clone(),
        source,
    })?;
    file.write_all(line.as_bytes())
        .and_then(|()| file.flush())
        .map_err(|source| AuditError::Io { path, source })
}

/// Append one row at the current clock. Lifecycle operations call this
/// best-effort: a completed certificate swap stays completed even if the
/// audit write fails, because returning an error after publishing new leaves
/// would misdescribe the host.
pub fn record(dir: &Path, fields: AuditFields<'_>) {
    let _ = append_at(dir, OffsetDateTime::now_utc(), fields);
}

/// Read every record in append order. A missing file is an empty trail.
pub fn read(dir: &Path) -> Result<Vec<AuditRecord>, AuditError> {
    let path = dir.join(AUDIT_FILE);
    let text = match fs::read_to_string(&path) {
        Ok(text) => text,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(source) => return Err(AuditError::Io { path, source }),
    };
    let mut records = Vec::new();
    for (index, line) in text.lines().enumerate() {
        if line.trim().is_empty() {
            continue;
        }
        let record =
            serde_json::from_str::<AuditRecord>(line).map_err(|error| AuditError::Format {
                path: path.clone(),
                line: index + 1,
                reason: error.to_string(),
            })?;
        records.push(record);
    }
    Ok(records)
}

/// The newest record, when one has been written and the trail is readable.
#[must_use]
pub fn latest(dir: &Path) -> Option<AuditRecord> {
    read(dir)
        .ok()
        .and_then(|records| records.into_iter().next_back())
}

/// One human-readable line for `marula tls audit`.
#[must_use]
pub fn render(record: &AuditRecord) -> String {
    let mut line = format!(
        "{}  {:<10} {:<8} {:<10} {}",
        record.at, record.action, record.outcome, record.source, record.actor
    );
    if let Some(generation) = &record.generation {
        line.push_str(&format!("  gen {generation}"));
    }
    if let Some(previous) = &record.previous_generation {
        line.push_str(&format!("  prev {previous}"));
    }
    if let Some(fingerprint) = &record.root_fingerprint_sha256 {
        let short: String = fingerprint.chars().take(12).collect();
        line.push_str(&format!("  root {short}"));
    }
    if let Some(detail) = &record.detail {
        line.push_str(&format!("  {detail}"));
    }
    line
}

#[cfg(test)]
mod tests {
    use super::*;

    fn at(rfc3339: &str) -> OffsetDateTime {
        OffsetDateTime::parse(rfc3339, &Rfc3339).expect("timestamp")
    }

    #[test]
    fn appends_are_ordered_and_read_back() {
        let temp = tempfile::tempdir().expect("tempdir");
        let dir = temp.path().join("tls");
        let first = at("2026-12-22T10:00:00Z");
        let second = at("2026-12-22T10:01:00Z");
        append_at(
            &dir,
            first,
            AuditFields::new("issue", "ok")
                .generation(Some("20261222100000000001"))
                .root_fingerprint(Some("abcdef0123456789"))
                .detail(Some("generated the internal CA")),
        )
        .expect("first row");
        append_at(
            &dir,
            second,
            AuditFields::new("rotate", "ok")
                .generation(Some("20261222100100000002"))
                .previous_generation(Some("20261222100000000001"))
                .root_fingerprint(Some("abcdef0123456789"))
                .detail(Some("reissued every leaf")),
        )
        .expect("second row");

        let rows = read(&dir).expect("read");
        assert_eq!(rows.len(), 2);
        assert_eq!(rows[0].action, "issue");
        assert_eq!(rows[1].action, "rotate");
        assert_eq!(
            rows[1].previous_generation.as_deref(),
            Some("20261222100000000001")
        );
        assert_eq!(
            rows[1].root_fingerprint_sha256.as_deref(),
            Some("abcdef0123456789")
        );
        assert_eq!(
            latest(&dir).map(|row| row.action),
            Some("rotate".to_owned())
        );
    }

    #[test]
    fn details_are_one_bounded_line_and_never_carry_key_material() {
        let temp = tempfile::tempdir().expect("tempdir");
        let dir = temp.path().join("tls");
        append_at(
            &dir,
            at("2026-12-22T10:00:00Z"),
            AuditFields::new("apply", "failed")
                .generation(Some("gen-1"))
                .detail(Some(&format!("line one\nline two\t{}", "x".repeat(500)))),
        )
        .expect("row");
        let raw = fs::read_to_string(dir.join(AUDIT_FILE)).expect("raw");
        assert_eq!(raw.lines().count(), 1, "one physical line per record");
        assert!(!raw.contains('\t'));
        let row = &read(&dir).expect("read")[0];
        let detail = row.detail.as_deref().expect("detail");
        assert!(detail.len() <= MAX_DETAIL);
        assert!(detail.starts_with("line one line two"));
    }

    #[test]
    fn a_missing_trail_reads_empty_and_a_corrupt_line_is_named() {
        let temp = tempfile::tempdir().expect("tempdir");
        let dir = temp.path().join("tls");
        assert!(read(&dir).expect("missing is empty").is_empty());
        assert_eq!(latest(&dir), None);

        fs::create_dir_all(&dir).expect("dir");
        fs::write(dir.join(AUDIT_FILE), "{not json}\n").expect("corrupt");
        match read(&dir) {
            Err(AuditError::Format { line, .. }) => assert_eq!(line, 1),
            other => panic!("expected a format error, got {other:?}"),
        }
    }

    #[test]
    fn source_override_is_scoped_to_the_call() {
        let source = with_source("cli", || current_source("lifecycle"));
        assert_eq!(source, "cli");
        assert_eq!(current_source("lifecycle"), "lifecycle");
    }

    #[test]
    fn tokens_are_trimmed_and_bounded() {
        assert_eq!(
            token("  operator@example.test \n", "unknown"),
            "operator@example.test"
        );
        assert_eq!(token("   ", "unknown"), "unknown");
        assert_eq!(token(&"a".repeat(200), "unknown").len(), MAX_TOKEN);
    }

    #[cfg(unix)]
    #[test]
    fn the_trail_is_created_private() {
        use std::os::unix::fs::PermissionsExt as _;
        let temp = tempfile::tempdir().expect("tempdir");
        let dir = temp.path().join("tls");
        append_at(
            &dir,
            at("2026-12-22T10:00:00Z"),
            AuditFields::new("issue", "ok"),
        )
        .expect("row");
        let mode = fs::metadata(dir.join(AUDIT_FILE))
            .expect("metadata")
            .permissions()
            .mode()
            & 0o777;
        assert_eq!(
            mode, 0o600,
            "the audit trail follows the TLS directory mode"
        );
    }
}
