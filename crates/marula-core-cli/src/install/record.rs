//! The install record (lifecycle issue #268).
//!
//! Purpose: say what an install is and what it owns, so repair, reconfigure and
//! removal do not have to guess from whatever happens to be in the directory.
//!
//! The record holds no secret value. It holds the profile, the target, the
//! version, the image and restart choices, the Compose project and file, and a
//! SHA-256 for each file the install wrote. A hash can prove a file changed; it
//! cannot reconstruct a deleted secret, and this module does not pretend it can.
//!
//! The record is written by the plan, after the stack starts, and is included in
//! an update's backup. An install from an earlier release is `Adopted`, not
//! guessed: the caller names the profile and version it inferred and asks before
//! writing anything.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};
use sha2::{Digest as _, Sha256};

use crate::install::plan::{self, ImageSource, RestartPolicy, Step, StepKind};

/// The only record shape this build understands.
pub const SCHEMA_VERSION: u32 = 1;

/// The file, beside `marula.env`, that names the install.
pub const FILE_NAME: &str = "install.json";

/// What an install is, and what it owns.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct InstallRecord {
    pub schema_version: u32,
    /// The install directory, canonical when the plan could resolve it.
    pub dir: String,
    pub profile: String,
    pub target: String,
    pub version: String,
    pub images: ImageSource,
    pub restart: RestartPolicy,
    pub compose_project: String,
    pub compose_file: String,
    /// Owned files, relative to `dir`, each with a lowercase hex SHA-256.
    pub files: BTreeMap<String, String>,
}

impl InstallRecord {
    /// The record a successful plan writes.
    ///
    /// One argument per recorded field. A builder would hide the shape this is
    /// meant to make explicit.
    #[must_use]
    #[allow(clippy::too_many_arguments)]
    pub fn new(
        dir: &Path,
        profile: &str,
        target: &str,
        version: &str,
        images: ImageSource,
        restart: RestartPolicy,
        compose_file: &Path,
        files: BTreeMap<String, String>,
    ) -> Self {
        Self {
            schema_version: SCHEMA_VERSION,
            dir: canonical_dir(dir),
            profile: profile.to_string(),
            target: target.to_string(),
            version: version.to_string(),
            images,
            restart,
            compose_project: plan::COMPOSE_PROJECT.to_string(),
            compose_file: absolute_dir(compose_file).display().to_string(),
            files,
        }
    }

    /// The file's bytes, as the plan writes them.
    pub fn to_json(&self) -> Result<String, serde_json::Error> {
        let mut text = serde_json::to_string_pretty(self)?;
        text.push('\n');
        Ok(text)
    }
}

/// What is in a directory, as the first screen and the maintenance verbs see it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Detection {
    /// A record this build understands, in the directory it names.
    Recorded(InstallRecord),
    /// `marula.env` exists with no record. Profile and version were inferred.
    Adopted { profile: String, version: String },
    /// No install here.
    None,
    /// Something looks like an install, but the record cannot be trusted.
    Refused { reason: String },
}

/// Reads the record, or infers enough to ask about adoption.
///
/// `fallback_version` is the descriptor's core version, used when an adopted
/// install has no `VERSION` marker.
#[must_use]
pub fn detect(dir: &Path, fallback_version: &str) -> Detection {
    let path = dir.join(FILE_NAME);
    if path.is_file() {
        let text = match std::fs::read_to_string(&path) {
            Ok(text) => text,
            Err(error) => {
                return Detection::Refused {
                    reason: format!("{} is not readable: {error}", path.display()),
                }
            }
        };
        let record: InstallRecord = match serde_json::from_str(&text) {
            Ok(record) => record,
            Err(error) => {
                return Detection::Refused {
                    reason: format!("{} is not an install record: {error}", path.display()),
                }
            }
        };
        if record.schema_version != SCHEMA_VERSION {
            return Detection::Refused {
                reason: format!(
                    "{} was written by record schema {}, and this build understands {SCHEMA_VERSION}",
                    path.display(),
                    record.schema_version
                ),
            };
        }
        if !same_dir(&record.dir, dir) {
            return Detection::Refused {
                reason: format!(
                    "{} records {}, not {}; moving an install breaks its Compose project",
                    path.display(),
                    record.dir,
                    dir.display()
                ),
            };
        }
        return Detection::Recorded(record);
    }

    let env_path = dir.join("marula.env");
    if !env_path.is_file() {
        return Detection::None;
    }
    let text = match std::fs::read_to_string(&env_path) {
        Ok(text) => text,
        Err(error) => {
            return Detection::Refused {
                reason: format!("{} is not readable: {error}", env_path.display()),
            }
        }
    };
    let env = crate::install::doctor::parse_env_file(&text);
    let all_in_one = truthy(env.get("MARULA_ALL_IN_ONE"));
    let demo = truthy(env.get("MARULA_DEMO_MODE"));
    if all_in_one && demo {
        return Detection::Refused {
            reason: format!(
                "{} carries both MARULA_ALL_IN_ONE and MARULA_DEMO_MODE; the shape cannot be \
                 inferred until one of them is removed",
                env_path.display()
            ),
        };
    }
    let profile = if all_in_one {
        "all-in-one"
    } else if demo {
        "demo"
    } else {
        "split"
    };
    let version = std::fs::read_to_string(dir.join("VERSION"))
        .ok()
        .map(|text| text.trim().to_string())
        .filter(|text| !text.is_empty())
        .unwrap_or_else(|| fallback_version.to_string());
    Detection::Adopted {
        profile: profile.to_string(),
        version,
    }
}

/// The files a plan wrote under `dir`, as a relative path and a hash.
///
/// The record is always the last write, so it cannot include itself.
#[must_use]
pub fn owned_files(dir: &Path, steps: &[Step]) -> BTreeMap<String, String> {
    let mut files = BTreeMap::new();
    for step in steps {
        let StepKind::WriteFile { path, contents } = &step.kind else {
            continue;
        };
        if path.parent() != Some(dir) {
            continue;
        }
        let Some(name) = path.file_name().and_then(|name| name.to_str()) else {
            continue;
        };
        if name == FILE_NAME {
            continue;
        }
        files.insert(name.to_string(), sha256_hex(contents.as_bytes()));
    }
    files
}

/// A 32-byte hash, lowercase hex.
#[must_use]
pub fn sha256_hex(bytes: &[u8]) -> String {
    hex::encode(Sha256::digest(bytes))
}

/// The record as a renderer reads it.
#[derive(Debug, Clone, Serialize)]
pub struct InstallationView {
    /// `recorded`, `adopted`, `none` or `refused`.
    pub source: &'static str,
    pub profile: Option<String>,
    pub version: Option<String>,
    pub dir: String,
    pub target: Option<String>,
    pub compose_project: Option<String>,
    pub owned_files: Vec<String>,
    pub reason: Option<String>,
}

/// Projects a detection into the wire shape the two hosts share.
#[must_use]
pub fn view(detection: &Detection, dir: &Path) -> InstallationView {
    let at = dir.display().to_string();
    match detection {
        Detection::Recorded(record) => InstallationView {
            source: "recorded",
            profile: Some(record.profile.clone()),
            version: Some(record.version.clone()),
            dir: record.dir.clone(),
            target: Some(record.target.clone()),
            compose_project: Some(record.compose_project.clone()),
            owned_files: record.files.keys().cloned().collect(),
            reason: None,
        },
        Detection::Adopted { profile, version } => InstallationView {
            source: "adopted",
            profile: Some(profile.clone()),
            version: Some(version.clone()),
            dir: at,
            target: None,
            compose_project: Some(plan::COMPOSE_PROJECT.to_string()),
            owned_files: Vec::new(),
            reason: None,
        },
        Detection::None => InstallationView {
            source: "none",
            profile: None,
            version: None,
            dir: at,
            target: None,
            compose_project: None,
            owned_files: Vec::new(),
            reason: None,
        },
        Detection::Refused { reason } => InstallationView {
            source: "refused",
            profile: None,
            version: None,
            dir: at,
            target: None,
            compose_project: None,
            owned_files: Vec::new(),
            reason: Some(reason.clone()),
        },
    }
}

fn truthy(value: Option<&String>) -> bool {
    value.is_some_and(|value| {
        let value = value.trim();
        value.eq_ignore_ascii_case("1") || value.eq_ignore_ascii_case("true")
    })
}

fn canonical_dir(dir: &Path) -> String {
    absolute_dir(dir).display().to_string()
}

/// Resolves a directory even when it does not exist yet, which is the case
/// during a dry run. A relative path is resolved against the process's working
/// directory at plan time, so the record never stores a bare "." that means a
/// different directory later.
fn absolute_dir(dir: &Path) -> PathBuf {
    if let Ok(path) = std::fs::canonicalize(dir) {
        return path;
    }
    let absolute = if dir.is_absolute() {
        dir.to_path_buf()
    } else {
        std::env::current_dir()
            .unwrap_or_else(|_| PathBuf::from("."))
            .join(dir)
    };
    // Resolve the longest part of the path that already exists, so a symlinked
    // parent (`/tmp` on macOS) does not make the record disagree with the
    // directory after the install creates it.
    let mut missing = Vec::new();
    let mut current = absolute.as_path();
    loop {
        if let Ok(base) = std::fs::canonicalize(current) {
            let mut resolved = base;
            for part in missing.iter().rev() {
                resolved.push(Path::new(part));
            }
            return resolved;
        }
        let Some(name) = current.file_name() else {
            return absolute.clone();
        };
        missing.push(name.to_os_string());
        let Some(parent) = current.parent() else {
            return absolute.clone();
        };
        current = parent;
    }
}

fn same_dir(recorded: &str, dir: &Path) -> bool {
    absolute_dir(Path::new(recorded)) == absolute_dir(dir)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn dir(name: &str) -> PathBuf {
        let path =
            std::env::temp_dir().join(format!("marula-record-{name}-{}", uuid::Uuid::now_v7()));
        std::fs::create_dir_all(&path).expect("temp dir");
        path
    }

    fn record(dir: &Path) -> InstallRecord {
        let mut files = BTreeMap::new();
        files.insert("marula.env".to_string(), "a".repeat(64));
        InstallRecord::new(
            dir,
            "split",
            "compose",
            "0.9.0",
            ImageSource::Registry,
            RestartPolicy::Always,
            Path::new("deploy/docker-compose.yml"),
            files,
        )
    }

    #[test]
    fn a_record_round_trips() {
        let dir = dir("round-trip");
        let record = record(&dir);
        std::fs::write(dir.join(FILE_NAME), record.to_json().expect("json")).expect("write");
        assert_eq!(detect(&dir, "9.9.9"), Detection::Recorded(record));
    }

    #[test]
    fn the_record_carries_no_secret() {
        let dir = dir("secret");
        let text = record(&dir).to_json().expect("json");
        assert!(!text.contains("POSTGRES_PASSWORD"));
        assert!(!text.contains("hunter2"));
        assert!(!text.contains("MARULA_SECRET_KEY"));
    }

    #[test]
    fn an_install_without_a_record_is_adopted() {
        let dir = dir("adopted");
        std::fs::write(dir.join("marula.env"), "MARULA_ALL_IN_ONE=1\n").expect("env");
        std::fs::write(dir.join("VERSION"), "0.8.1\n").expect("version");
        assert_eq!(
            detect(&dir, "9.9.9"),
            Detection::Adopted {
                profile: "all-in-one".to_string(),
                version: "0.8.1".to_string()
            }
        );
    }

    #[test]
    fn demo_and_all_in_one_together_are_refused() {
        let dir = dir("conflict");
        std::fs::write(
            dir.join("marula.env"),
            "MARULA_ALL_IN_ONE=1\nMARULA_DEMO_MODE=1\n",
        )
        .expect("env");
        assert!(matches!(detect(&dir, "9.9.9"), Detection::Refused { .. }));
    }

    #[test]
    fn a_newer_record_schema_is_refused() {
        let dir = dir("schema");
        let mut record = record(&dir);
        record.schema_version = SCHEMA_VERSION + 1;
        std::fs::write(dir.join(FILE_NAME), record.to_json().expect("json")).expect("write");
        assert!(matches!(detect(&dir, "9.9.9"), Detection::Refused { .. }));
    }

    #[test]
    fn a_record_for_another_directory_is_refused() {
        let dir = dir("other-dir");
        let mut record = record(&dir);
        record.dir = "/somewhere/else".to_string();
        std::fs::write(dir.join(FILE_NAME), record.to_json().expect("json")).expect("write");
        assert!(matches!(detect(&dir, "9.9.9"), Detection::Refused { .. }));
    }

    #[test]
    fn an_empty_directory_has_no_install() {
        let dir = dir("empty");
        assert_eq!(detect(&dir, "9.9.9"), Detection::None);
    }

    #[test]
    fn owned_files_hash_what_the_plan_wrote() {
        let dir = Path::new("/tmp/marula-owned");
        let steps = vec![
            Step {
                kind: StepKind::WriteFile {
                    path: dir.join("marula.env"),
                    contents: "A=1\n".to_string(),
                },
                reason: "env".to_string(),
                source: "test".to_string(),
            },
            Step {
                kind: StepKind::WriteFile {
                    path: dir.join(FILE_NAME),
                    contents: "{}".to_string(),
                },
                reason: "record".to_string(),
                source: "test".to_string(),
            },
        ];
        let files = owned_files(dir, &steps);
        assert_eq!(files.len(), 1);
        assert_eq!(files.get("marula.env"), Some(&sha256_hex(b"A=1\n")));
    }
}
