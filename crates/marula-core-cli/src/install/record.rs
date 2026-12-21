//! The install record (lifecycle issue #268).
//!
//! Purpose: say what an install is and what it owns, so repair, reconfigure and
//! removal do not have to guess from whatever happens to be in the directory.
//!
//! The record holds no secret value. It holds the profile, the target, the
//! version, the image source and its digests, the restart choice, the Compose
//! project and file, and a SHA-256 for each file the install wrote. A hash can
//! prove a file changed; it cannot reconstruct a deleted secret, and this module
//! does not pretend it can.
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
    /// Where a registry install pulls from. `None` for a build install.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub image_base: Option<String>,
    /// One digest per application service, as `sha256:<hex>`. Empty for a
    /// build install, because a build has no digest to record.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub image_digests: BTreeMap<String, String>,
    pub restart: RestartPolicy,
    pub compose_project: String,
    pub compose_file: String,
    /// Owned files, relative to `dir`, each with a lowercase hex SHA-256.
    pub files: BTreeMap<String, String>,
}

impl InstallRecord {
    /// The record a successful plan writes.
    ///
    /// One argument per recorded field a plan always knows. The image base and
    /// digests are filled after this call, because only a registry install has
    /// them. A builder would hide the shape this is meant to make explicit.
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
            image_base: None,
            image_digests: BTreeMap::new(),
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
    /// `marula.env` exists with no record. The profile is `None` when the env
    /// file carries values but no shape marker, because split and demo cannot
    /// be told apart from values alone; the caller asks for `--profile` rather
    /// than guessing.
    Adopted {
        profile: Option<String>,
        /// The `VERSION` marker's value. `None` means the install never wrote
        /// one, so its version is unknown rather than this binary's.
        version: Option<String>,
    },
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
    detect_with_hash(dir, fallback_version).0
}

/// The detection, and the SHA-256 of the exact record bytes it parsed.
///
/// A caller that refuses a record changed between its plan and its write has to
/// hash the same bytes it read. Reading the file twice lets another apply swap
/// record A for B between the parse and the hash, and the plan would then carry
/// B's hash while it acted on A.
#[must_use]
pub fn detect_with_hash(dir: &Path, _fallback_version: &str) -> (Detection, Option<String>) {
    let path = dir.join(FILE_NAME);
    match regular_file(&path) {
        Ok(false) => {}
        Ok(true) => {
            let bytes = match std::fs::read(&path) {
                Ok(bytes) => bytes,
                Err(error) => {
                    return (
                        Detection::Refused {
                            reason: format!("{} is not readable: {error}", path.display()),
                        },
                        None,
                    )
                }
            };
            let record: InstallRecord = match serde_json::from_slice(&bytes) {
                Ok(record) => record,
                Err(error) => {
                    return (
                        Detection::Refused {
                            reason: format!("{} is not an install record: {error}", path.display()),
                        },
                        None,
                    )
                }
            };
            if record.schema_version != SCHEMA_VERSION {
                return (
                    Detection::Refused {
                        reason: format!(
                            "{} was written by record schema {}, and this build understands {SCHEMA_VERSION}",
                            path.display(),
                            record.schema_version
                        ),
                    },
                    None,
                );
            }
            if !same_dir(&record.dir, dir) {
                return (
                    Detection::Refused {
                        reason: format!(
                            "{} records {}, not {}; moving an install breaks its Compose project",
                            path.display(),
                            record.dir,
                            dir.display()
                        ),
                    },
                    None,
                );
            }
            // Repair reads, backs up and (with --restore-files) overwrites every
            // name in `files`, so a key the writer would never record is refused
            // here rather than followed out of the install directory.
            for name in record.files.keys() {
                if let Err(reason) = owned_path(dir, name) {
                    return (
                        Detection::Refused {
                            reason: format!("{}: {reason}", path.display()),
                        },
                        None,
                    );
                }
            }
            return (Detection::Recorded(record), Some(sha256_hex(&bytes)));
        }
        Err(reason) => return (Detection::Refused { reason }, None),
    }

    let env_path = dir.join("marula.env");
    match regular_file(&env_path) {
        Ok(false) => return (Detection::None, None),
        Ok(true) => {}
        Err(reason) => return (Detection::Refused { reason }, None),
    }
    let text = match std::fs::read_to_string(&env_path) {
        Ok(text) => text,
        Err(error) => {
            return (
                Detection::Refused {
                    reason: format!("{} is not readable: {error}", env_path.display()),
                },
                None,
            )
        }
    };
    let env = crate::install::doctor::parse_env_file(&text);
    let all_in_one = truthy(env.get("MARULA_ALL_IN_ONE"));
    let demo = truthy(env.get("MARULA_DEMO_MODE"));
    if all_in_one && demo {
        return (
            Detection::Refused {
                reason: format!(
                    "{} carries both MARULA_ALL_IN_ONE and MARULA_DEMO_MODE; the shape cannot be \
                     inferred until one of them is removed",
                    env_path.display()
                ),
            },
            None,
        );
    }
    let profile = if all_in_one {
        Some("all-in-one".to_string())
    } else if demo {
        Some("demo".to_string())
    } else {
        // A legacy demo writes MARULA_DEMO_MODE on the service, not in this
        // file, so an unmarked env could be either shape. Guessing split would
        // drop the demo overlay and its loopback binding.
        None
    };
    let version = std::fs::read_to_string(dir.join("VERSION"))
        .ok()
        .map(|text| text.trim().to_string())
        .filter(|text| !text.is_empty());
    (Detection::Adopted { profile, version }, None)
}

/// Whether a path is a regular file, without following a symlink.
///
/// `Path::is_file` answers `false` for a directory, a socket or a broken
/// symlink, which reads the same as "absent". An install directory with a
/// non-file `install.json` must be refused before Compose runs, not adopted.
fn regular_file(path: &Path) -> Result<bool, String> {
    match std::fs::symlink_metadata(path) {
        Ok(metadata) if metadata.file_type().is_file() => Ok(true),
        Ok(_) => Err(format!(
            "{} exists and is not a regular file",
            path.display()
        )),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(false),
        Err(error) => Err(format!("{} cannot be inspected: {error}", path.display())),
    }
}

/// The path an owned file's name resolves to, or why it cannot be used.
///
/// The record writer (`owned_files`) stores one bare file name per owned file,
/// written directly in the install directory. A key that is absolute, carries a
/// separator, or escapes the directory through a symlink was not written by a
/// plan this build ran, and repair must not read, back up or overwrite it: a
/// confirmed `--restore-files` would otherwise write outside the install.
pub(crate) fn owned_path(dir: &Path, name: &str) -> Result<PathBuf, String> {
    let mut parts = Path::new(name).components();
    let one_name =
        matches!(parts.next(), Some(std::path::Component::Normal(_))) && parts.next().is_none();
    if !one_name {
        return Err(format!(
            "{name} is not a file name a plan records: every owned file is one name beside \
             install.json, with no directory part"
        ));
    }
    // The writer leaves the record out of its own set, because the record names
    // the files rather than being one of them. Accepting it would let a restore
    // replace the record with a backup's copy while the plan was built against
    // the old one.
    if name == FILE_NAME {
        return Err(format!(
            "{name} is the record itself and cannot be an owned file; a restore must not replace \
             the record it was planned from"
        ));
    }
    let path = dir.join(name);
    let link = std::fs::symlink_metadata(&path)
        .map(|metadata| metadata.file_type().is_symlink())
        .unwrap_or(false);
    if link {
        let resolved = std::fs::canonicalize(&path)
            .map_err(|error| format!("{name} is a symlink that cannot be resolved: {error}"))?;
        let root = std::fs::canonicalize(dir).unwrap_or_else(|_| dir.to_path_buf());
        if !resolved.starts_with(&root) {
            return Err(format!(
                "{name} resolves to {}, outside {}. Repair only acts on files this install \
                 directory holds",
                resolved.display(),
                root.display()
            ));
        }
    }
    Ok(path)
}

/// What an existing install chose, so a later plan can keep it.
///
/// The record carries the shape and the image decisions. `marula.env` carries
/// the values. `baseline` reads both once, so `install --apply` and `update`
/// agree about what this install already is.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Baseline {
    /// `recorded`, `adopted`, or `None` when the directory holds no install.
    pub source: Option<&'static str>,
    pub profile: Option<String>,
    pub version: Option<String>,
    pub images: Option<ImageSource>,
    pub image_base: Option<String>,
    pub image_digests: BTreeMap<String, String>,
    pub restart: Option<RestartPolicy>,
    pub env: BTreeMap<String, String>,
    /// Why this install cannot be read. A caller refuses rather than guessing
    /// over a record it does not understand.
    pub refusal: Option<String>,
}

/// The registry location and digests a plan should use.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ImageChoices {
    pub base: Option<String>,
    pub digests: BTreeMap<String, String>,
}

impl Baseline {
    /// Fills a selection with what the install already chose.
    ///
    /// Explicit flags and `--set` apply afterwards and win. The image base and
    /// digests are deliberately *not* copied here: a release bundle's digests
    /// are newer than the record's, and the caller has to resolve the bundle
    /// before deciding which to use. Use [`merge_images`] for that.
    pub fn apply_to(&self, selection: &mut crate::install::plan::Selection) {
        if let Some(images) = self.images {
            selection.images = images;
        }
        if let Some(restart) = self.restart {
            selection.restart = restart;
        }
        selection.installed_profile = self.profile.clone();
    }
}

/// Merges the three places an image identity can come from.
///
/// The prefix is a location the operator chose: an explicit `--image-base` wins,
/// then the record (a mirror stays a mirror), then the bundle. A digest is the
/// release's content: an explicit `--image-digest` wins, then the bundle (this
/// update's images), then the record (the fallback when no bundle is present).
/// Reading the bundle's digest only after the record's is what makes an upgrade
/// actually change the images.
#[must_use]
pub fn merge_images(
    explicit_base: Option<String>,
    explicit_digests: &[(String, String)],
    record: &Baseline,
    bundle: Option<crate::install::release::Images>,
) -> ImageChoices {
    let mut choices = ImageChoices {
        base: explicit_base.or_else(|| record.image_base.clone()),
        digests: record.image_digests.clone(),
    };
    if let Some(bundle) = bundle {
        if choices.base.is_none() {
            choices.base = Some(bundle.base);
        }
        for (service, digest) in bundle.digests {
            choices.digests.insert(service, digest);
        }
    }
    for (service, digest) in explicit_digests {
        choices.digests.insert(service.clone(), digest.clone());
    }
    choices
}

/// Reads what this directory already holds.
///
/// An adopted install has a profile but no record, so its image source and
/// restart policy are unknown. The caller keeps the documented defaults there;
/// guessing a registry install from an env file that does not name one is the
/// kind of guess that fails during the pull.
#[must_use]
pub fn baseline(dir: &Path, fallback_version: &str) -> Baseline {
    let env = match read_existing_env(dir) {
        Ok(env) => env,
        Err(reason) => {
            return Baseline {
                refusal: Some(reason),
                ..Baseline::default()
            }
        }
    };
    match detect(dir, fallback_version) {
        Detection::Recorded(record) => Baseline {
            source: Some("recorded"),
            profile: Some(record.profile),
            version: Some(record.version),
            images: Some(record.images),
            image_base: record
                .image_base
                .map(|base| base.trim().to_string())
                .filter(|base| !base.is_empty()),
            image_digests: record.image_digests,
            restart: Some(record.restart),
            env,
            refusal: None,
        },
        Detection::Adopted { profile, version } => {
            let (images, image_base, image_digests) = match adopted_images(dir) {
                Ok(found) => found,
                Err(reason) => {
                    return Baseline {
                        env,
                        refusal: Some(reason),
                        ..Baseline::default()
                    }
                }
            };
            let restart = match adopted_restart(dir) {
                Ok(found) => found,
                Err(reason) => {
                    return Baseline {
                        env,
                        refusal: Some(reason),
                        ..Baseline::default()
                    }
                }
            };
            Baseline {
                source: Some("adopted"),
                profile,
                version,
                images,
                image_base,
                image_digests,
                restart,
                env,
                refusal: None,
            }
        }
        Detection::None => Baseline {
            env,
            ..Baseline::default()
        },
        Detection::Refused { reason } => Baseline {
            env,
            refusal: Some(reason),
            ..Baseline::default()
        },
    }
}

/// Reads the env file an install left behind.
///
/// Missing is an empty map — a fresh install has none. Present but unreadable is
/// a refusal: planning over an empty map would replace the operator's settings
/// and generate new secrets, and the failure would arrive from Compose later.
pub(crate) fn read_existing_env(dir: &Path) -> Result<BTreeMap<String, String>, String> {
    let path = dir.join("marula.env");
    match regular_file(&path)? {
        false => Ok(BTreeMap::new()),
        true => std::fs::read_to_string(&path)
            .map(|text| crate::install::doctor::parse_env_file(&text))
            .map_err(|error| format!("{} is not readable: {error}", path.display())),
    }
}

/// The image source, registry prefix and digests an install left behind.
type AdoptedImages = (
    Option<ImageSource>,
    Option<String>,
    BTreeMap<String, String>,
);

/// The image decisions an install without a record left behind.
///
/// A registry install writes `marula.images.yml` beside `marula.env`. Reading
/// it back is what lets an install from before `install.json` update by digest
/// instead of falling back to a build the release bundle cannot run. A file that
/// exists but does not describe images is refused: guessing `build` there is the
/// failure this function exists to prevent.
fn adopted_images(dir: &Path) -> Result<AdoptedImages, String> {
    let path = dir.join("marula.images.yml");
    if !regular_file(&path)? {
        return Ok((None, None, BTreeMap::new()));
    }
    let text = std::fs::read_to_string(&path)
        .map_err(|error| format!("{} is not readable: {error}", path.display()))?;
    let mut base: Option<String> = None;
    let mut digests = BTreeMap::new();
    let mut service: Option<String> = None;
    for line in text.lines() {
        if !line.starts_with("  ") {
            service = None;
            continue;
        }
        if let Some(name) = line
            .strip_prefix("  ")
            .filter(|rest| !rest.starts_with(' '))
            .and_then(|rest| rest.strip_suffix(':'))
        {
            let name = name.trim();
            if !name.is_empty() {
                service = Some(name.to_string());
            }
            continue;
        }
        let Some(current) = service.as_deref() else {
            continue;
        };
        let Some(reference) = line.trim_start().strip_prefix("image:") else {
            continue;
        };
        let reference = reference.trim();
        let (repository, digest) = reference.split_once('@').ok_or_else(|| {
            format!(
                "{} names {reference:?}, which has no digest: a registry install pins one",
                path.display()
            )
        })?;
        if !is_sha256_digest(digest) {
            return Err(format!(
                "{} names {digest:?} for {current}, which is not sha256:<64 hex>",
                path.display()
            ));
        }
        let (registry, image) = repository.rsplit_once('/').ok_or_else(|| {
            format!(
                "{} names {reference:?}, which has no registry",
                path.display()
            )
        })?;
        let suffix = format!("-{current}");
        let stem = image.strip_suffix(&suffix).ok_or_else(|| {
            format!(
                "{} names {image:?} for {current}, which is not `<prefix>{suffix}`",
                path.display()
            )
        })?;
        let candidate = format!("{registry}/{stem}");
        match &base {
            Some(seen) if seen != &candidate => {
                return Err(format!(
                    "{} mixes registries: {seen} and {candidate}",
                    path.display()
                ))
            }
            Some(_) => {}
            None => base = Some(candidate),
        }
        digests.insert(current.to_string(), digest.to_string());
    }
    if digests.is_empty() {
        return Err(format!(
            "{} names no application image; repair the override or move it aside before installing",
            path.display()
        ));
    }
    Ok((Some(ImageSource::Registry), base, digests))
}

/// The restart policy an install without a record left behind.
///
/// `marula.restart.yml` is one block per long-running service, all written with
/// the same policy. A file that disagrees with itself is not a decision: the
/// caller keeps the default rather than picking one block. A file that cannot be
/// read is refused, because treating it as absent would silently replace a
/// policy the operator may have set.
fn adopted_restart(dir: &Path) -> Result<Option<RestartPolicy>, String> {
    let path = dir.join("marula.restart.yml");
    let text = match std::fs::read_to_string(&path) {
        Ok(text) => text,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(error) => {
            return Err(format!("{} is not readable: {error}", path.display()));
        }
    };
    let mut policies = text
        .lines()
        .filter_map(|line| line.trim().strip_prefix("restart:"))
        .map(|value| value.trim().trim_matches('"'))
        .filter(|value| !value.is_empty());
    let Some(first) = policies.next().and_then(RestartPolicy::parse) else {
        return Ok(None);
    };
    if policies.all(|value| RestartPolicy::parse(value) == Some(first)) {
        Ok(Some(first))
    } else {
        Ok(None)
    }
}

fn is_sha256_digest(value: &str) -> bool {
    value
        .strip_prefix("sha256:")
        .is_some_and(|hex| hex.len() == 64 && hex.chars().all(|c| c.is_ascii_hexdigit()))
}

/// The TLS renewal runner files are rewritten by a re-apply and can be rebuilt
/// from the plan, so repair does not own them.
fn is_renewal_runner_file(name: &str) -> bool {
    matches!(
        name,
        "marula-tls-renew.sh"
            | "marula-tls-renew.service"
            | "marula-tls-renew.timer"
            | "marula-tls-renew.cron"
    ) || (name.starts_with("marula-tls-renew-")
        && (name.ends_with(".service") || name.ends_with(".timer")))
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
        if name == FILE_NAME || is_renewal_runner_file(name) {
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
            profile: profile.clone(),
            version: version.clone(),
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
pub(crate) fn absolute_dir(dir: &Path) -> PathBuf {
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

    /// The hash a plan carries has to describe the bytes it parsed, not a later
    /// read: a second read can be another apply's replacement record.
    #[test]
    fn detection_hashes_the_bytes_it_parsed() {
        let dir = dir("record-hash");
        let record = record(&dir);
        let text = record.to_json().expect("json");
        std::fs::write(dir.join(FILE_NAME), &text).expect("write");

        let (detection, hash) = detect_with_hash(&dir, "9.9.9");
        assert_eq!(detection, Detection::Recorded(record));
        assert_eq!(
            hash.as_deref(),
            Some(sha256_hex(text.as_bytes()).as_str()),
            "the hash is the parsed snapshot"
        );
    }

    #[test]
    fn a_baseline_fills_the_shape_and_leaves_images_for_the_bundle() {
        let dir = dir("baseline-selection");
        let mut record = record(&dir);
        record.images = ImageSource::Registry;
        record.image_base = Some("ghcr.io/marulahq/marula".to_string());
        record.image_digests.insert(
            "core-api".to_string(),
            "sha256:2222222222222222222222222222222222222222222222222222222222222222".to_string(),
        );
        record.restart = RestartPolicy::No;
        std::fs::write(dir.join(FILE_NAME), record.to_json().expect("json")).expect("write");

        let baseline = baseline(&dir, "9.9.9");
        let mut selection = crate::install::plan::Selection::new("split", &dir);
        baseline.apply_to(&mut selection);

        assert_eq!(selection.images, ImageSource::Registry);
        assert_eq!(selection.restart, RestartPolicy::No);
        assert_eq!(selection.installed_profile.as_deref(), Some("split"));
        // The image location and digests stay on the baseline until the caller
        // has resolved the new release's bundle.
        assert!(selection.image_base.is_none());
        assert!(selection.image_digests.is_empty());
        assert_eq!(
            baseline.image_base.as_deref(),
            Some("ghcr.io/marulahq/marula")
        );
        assert_eq!(
            baseline.image_digests.get("core-api").map(String::as_str),
            Some("sha256:2222222222222222222222222222222222222222222222222222222222222222")
        );
    }

    #[test]
    fn a_bundle_replaces_the_recorded_digests_and_keeps_a_mirror() {
        let baseline = Baseline {
            image_base: Some("mirror.example/marula".to_string()),
            image_digests: BTreeMap::from([("core-api".to_string(), "sha256:0000".to_string())]),
            ..Baseline::default()
        };
        let bundle = crate::install::release::Images {
            base: "ghcr.io/marulahq/marula".to_string(),
            digests: BTreeMap::from([
                ("core-api".to_string(), "sha256:1111".to_string()),
                ("web".to_string(), "sha256:2222".to_string()),
            ]),
            version: None,
        };

        let choices = merge_images(None, &[], &baseline, Some(bundle));
        // A mirror stays the source; the new release's content replaces the
        // recorded digest, and a service the record never saw is added.
        assert_eq!(choices.base.as_deref(), Some("mirror.example/marula"));
        assert_eq!(
            choices.digests.get("core-api").map(String::as_str),
            Some("sha256:1111")
        );
        assert_eq!(
            choices.digests.get("web").map(String::as_str),
            Some("sha256:2222")
        );
    }

    #[test]
    fn an_explicit_image_choice_wins_over_the_bundle_and_the_record() {
        let baseline = Baseline {
            image_base: Some("mirror.example/marula".to_string()),
            image_digests: BTreeMap::from([("core-api".to_string(), "sha256:0000".to_string())]),
            ..Baseline::default()
        };
        let bundle = crate::install::release::Images {
            base: "ghcr.io/marulahq/marula".to_string(),
            digests: BTreeMap::from([("core-api".to_string(), "sha256:1111".to_string())]),
            version: None,
        };

        let explicit = [("core-api".to_string(), "sha256:3333".to_string())];
        let choices = merge_images(
            Some("ghcr.io/other/marula".to_string()),
            &explicit,
            &baseline,
            Some(bundle),
        );
        assert_eq!(choices.base.as_deref(), Some("ghcr.io/other/marula"));
        assert_eq!(
            choices.digests.get("core-api").map(String::as_str),
            Some("sha256:3333")
        );
    }

    #[test]
    fn an_explicit_digest_that_matches_the_record_leaves_the_images_unchanged() {
        let baseline = Baseline {
            image_base: Some("ghcr.io/marulahq/marula".to_string()),
            image_digests: BTreeMap::from([("core-api".to_string(), "sha256:0000".to_string())]),
            ..Baseline::default()
        };
        let recorded = [("core-api".to_string(), "sha256:0000".to_string())];

        // `install --apply` compares this result with the record to decide
        // whether the images changed; naming the digest an install already runs
        // is not a change, so it stays an ordinary re-apply.
        let choices = merge_images(None, &recorded, &baseline, None);
        assert_eq!(choices.digests, baseline.image_digests);

        let newer = [("core-api".to_string(), "sha256:1111".to_string())];
        let choices = merge_images(None, &newer, &baseline, None);
        assert_ne!(choices.digests, baseline.image_digests);
    }

    #[test]
    fn without_a_bundle_the_record_is_the_fallback() {
        let baseline = Baseline {
            image_base: Some("mirror.example/marula".to_string()),
            image_digests: BTreeMap::from([("core-api".to_string(), "sha256:0000".to_string())]),
            ..Baseline::default()
        };
        let choices = merge_images(None, &[], &baseline, None);
        assert_eq!(choices.base.as_deref(), Some("mirror.example/marula"));
        assert_eq!(
            choices.digests.get("core-api").map(String::as_str),
            Some("sha256:0000")
        );
    }

    #[test]
    fn an_adopted_registry_install_is_read_from_its_override_files() {
        let dir = dir("adopted-registry");
        std::fs::write(
            dir.join("marula.env"),
            "MARULA_APP_PASSWORD=secret\nDATABASE_URL=postgres://marula_app:secret@postgres:5432/marula\n",
        )
        .expect("env");
        std::fs::write(
            dir.join("marula.images.yml"),
            "services:\n  core-api:\n    image: ghcr.io/marulahq/marula-core-api@sha256:3333333333333333333333333333333333333333333333333333333333333333\n    pull_policy: always\n    build: !reset null\n  web:\n    image: ghcr.io/marulahq/marula-web@sha256:4444444444444444444444444444444444444444444444444444444444444444\n    pull_policy: always\n    build: !reset null\n",
        )
        .expect("images");
        std::fs::write(
            dir.join("marula.restart.yml"),
            "services:\n  core-api:\n    restart: \"no\"\n  worker:\n    restart: \"no\"\n",
        )
        .expect("restart");

        let baseline = baseline(&dir, "9.9.9");
        assert_eq!(baseline.source, Some("adopted"));
        assert_eq!(baseline.images, Some(ImageSource::Registry));
        assert_eq!(
            baseline.image_base.as_deref(),
            Some("ghcr.io/marulahq/marula")
        );
        assert_eq!(
            baseline.image_digests.get("core-api").map(String::as_str),
            Some("sha256:3333333333333333333333333333333333333333333333333333333333333333")
        );
        assert_eq!(baseline.restart, Some(RestartPolicy::No));
    }

    #[test]
    fn an_adopted_registry_install_with_a_broken_override_is_refused() {
        let dir = dir("adopted-broken-images");
        std::fs::write(dir.join("marula.env"), "MARULA_ALL_IN_ONE=1\n").expect("env");
        std::fs::write(
            dir.join("marula.images.yml"),
            "services:\n  core-api:\n    image: ghcr.io/marulahq/marula-core-api:latest\n",
        )
        .expect("images");

        let baseline = baseline(&dir, "9.9.9");
        assert!(baseline.refusal.is_some(), "{baseline:?}");
        assert!(
            baseline
                .refusal
                .as_deref()
                .is_some_and(|reason| reason.contains("no digest")),
            "{baseline:?}"
        );
    }

    #[test]
    fn an_explicit_flag_applied_after_a_baseline_wins() {
        let dir = dir("baseline-explicit");
        let mut record = record(&dir);
        record.images = ImageSource::Registry;
        record.restart = RestartPolicy::Always;
        std::fs::write(dir.join(FILE_NAME), record.to_json().expect("json")).expect("write");

        let baseline = baseline(&dir, "9.9.9");
        let mut selection = crate::install::plan::Selection::new("split", &dir);
        // The caller's order: keep the install, then apply what this run says.
        baseline.apply_to(&mut selection);
        selection.images = ImageSource::Build;
        selection.restart = RestartPolicy::No;

        assert_eq!(selection.images, ImageSource::Build);
        assert_eq!(selection.restart, RestartPolicy::No);
    }

    #[test]
    fn an_older_record_without_image_fields_still_reads() {
        let dir = dir("older-record");
        let text = record(&dir).to_json().expect("json");
        // The fields are additive and optional, so a record written before they
        // existed must not be refused as an unknown shape.
        assert!(!text.contains("image_base"));
        std::fs::write(dir.join(FILE_NAME), text).expect("write");
        assert!(matches!(detect(&dir, "9.9.9"), Detection::Recorded(_)));
    }

    #[test]
    fn a_registry_record_keeps_its_base_and_digests() {
        let dir = dir("registry");
        let mut record = record(&dir);
        record.images = ImageSource::Registry;
        record.image_base = Some("ghcr.io/marulahq/marula".to_string());
        record.image_digests.insert(
            "core-api".to_string(),
            "sha256:1111111111111111111111111111111111111111111111111111111111111111".to_string(),
        );
        std::fs::write(dir.join(FILE_NAME), record.to_json().expect("json")).expect("write");

        let baseline = baseline(&dir, "9.9.9");
        assert_eq!(baseline.source, Some("recorded"));
        assert_eq!(baseline.images, Some(ImageSource::Registry));
        assert_eq!(
            baseline.image_base.as_deref(),
            Some("ghcr.io/marulahq/marula")
        );
        assert_eq!(
            baseline.image_digests.get("core-api").map(String::as_str),
            Some("sha256:1111111111111111111111111111111111111111111111111111111111111111")
        );
        assert_eq!(baseline.restart, Some(RestartPolicy::Always));
    }

    #[test]
    fn an_adopted_install_names_its_profile_and_keeps_its_values() {
        let dir = dir("adopted-baseline");
        std::fs::write(
            dir.join("marula.env"),
            "MARULA_ALL_IN_ONE=1\nPUBLIC_BASE_URL=https://marula.example\n",
        )
        .expect("env");
        let baseline = baseline(&dir, "9.9.9");
        assert_eq!(baseline.source, Some("adopted"));
        assert_eq!(baseline.profile.as_deref(), Some("all-in-one"));
        assert_eq!(
            baseline.env.get("PUBLIC_BASE_URL").map(String::as_str),
            Some("https://marula.example")
        );
        assert_eq!(baseline.images, None);
        assert_eq!(baseline.restart, None);
    }

    #[test]
    fn an_unreadable_restart_override_is_refused_rather_than_defaulted() {
        let dir = dir("adopted-bad-restart");
        std::fs::write(dir.join("marula.env"), "MARULA_ALL_IN_ONE=1\n").expect("env");
        std::fs::write(dir.join("marula.restart.yml"), [0x66, 0x6f, 0x6f, 0xff])
            .expect("restart override");
        let baseline = baseline(&dir, "9.9.9");
        assert_eq!(baseline.source, None, "a refusal carries no baseline");
        assert!(
            baseline
                .refusal
                .as_deref()
                .is_some_and(|reason| reason.contains("marula.restart.yml")),
            "the reason names the file: {:?}",
            baseline.refusal
        );
    }

    #[test]
    fn an_unreadable_env_is_refused_even_behind_a_valid_record() {
        let dir = dir("record-bad-env");
        let record = record(&dir);
        std::fs::write(dir.join(FILE_NAME), record.to_json().expect("json")).expect("record");
        std::fs::write(dir.join("marula.env"), [0xff, 0xfe, 0x00]).expect("env");

        let baseline = baseline(&dir, "9.9.9");
        assert!(baseline.source.is_none());
        assert!(
            baseline
                .refusal
                .as_deref()
                .is_some_and(|reason| reason.contains("marula.env")),
            "the reason names the file: {:?}",
            baseline.refusal
        );
    }

    #[test]
    fn a_non_file_image_override_is_refused_during_adoption() {
        let dir = dir("adopted-image-directory");
        std::fs::write(dir.join("marula.env"), "MARULA_ALL_IN_ONE=1\n").expect("env");
        std::fs::create_dir(dir.join("marula.images.yml"))
            .expect("a directory at the override path");

        let baseline = baseline(&dir, "9.9.9");
        assert!(baseline.source.is_none());
        assert!(
            baseline
                .refusal
                .as_deref()
                .is_some_and(|reason| reason.contains("marula.images.yml")),
            "the reason names the file: {:?}",
            baseline.refusal
        );
    }

    #[test]
    fn an_empty_directory_has_no_baseline() {
        let dir = dir("empty-baseline");
        let baseline = baseline(&dir, "9.9.9");
        assert_eq!(baseline.source, None);
        assert!(baseline.profile.is_none());
        assert!(baseline.env.is_empty());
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
                profile: Some("all-in-one".to_string()),
                version: Some("0.8.1".to_string())
            }
        );
    }

    #[test]
    fn an_unmarked_legacy_install_has_no_inferred_profile() {
        // A legacy demo writes its marker on the service, not in `marula.env`,
        // so an unmarked file could be either split or demo. Reporting `None`
        // is what lets the CLI ask for `--profile` instead of dropping the demo
        // overlay.
        let dir = dir("adopted-ambiguous");
        std::fs::write(
            dir.join("marula.env"),
            "PUBLIC_BASE_URL=https://marula.example\n",
        )
        .expect("env");
        assert_eq!(
            detect(&dir, "9.9.9"),
            Detection::Adopted {
                profile: None,
                version: None
            }
        );
        let baseline = baseline(&dir, "9.9.9");
        assert_eq!(baseline.source, Some("adopted"));
        assert!(baseline.profile.is_none());
        assert!(baseline.refusal.is_none(), "adoption is not a refusal");
    }

    #[test]
    fn a_non_file_record_is_refused_rather_than_adopted() {
        let dir = dir("record-directory");
        std::fs::create_dir(dir.join(FILE_NAME)).expect("directory at the record path");
        std::fs::write(dir.join("marula.env"), "MARULA_ALL_IN_ONE=1\n").expect("env");
        assert!(matches!(detect(&dir, "9.9.9"), Detection::Refused { .. }));
    }

    #[test]
    fn a_non_file_env_is_refused_rather_than_read_as_absent() {
        let dir = dir("env-directory");
        std::fs::create_dir(dir.join("marula.env")).expect("directory at the env path");
        assert!(matches!(detect(&dir, "9.9.9"), Detection::Refused { .. }));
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
    fn an_owned_file_name_outside_the_install_is_refused() {
        let dir = dir("escape");
        let mut record = record(&dir);
        std::fs::write(dir.join("marula.env"), "A=1\n").expect("env");
        for name in [
            "../marula.env",
            "/etc/passwd",
            "deploy/docker-compose.yml",
            ".",
        ] {
            record.files.insert(name.to_string(), "0".repeat(64));
            std::fs::write(dir.join(FILE_NAME), record.to_json().expect("json"))
                .expect("write the record");
            assert!(
                matches!(detect(&dir, "9.9.9"), Detection::Refused { .. }),
                "{name} is not a name the writer records"
            );
            record.files.remove(name);
        }
    }

    #[cfg(unix)]
    #[test]
    fn an_owned_file_that_resolves_outside_the_install_is_refused() {
        let dir = dir("symlink");
        let outside = self::dir("symlink-target");
        std::fs::write(outside.join("marula.env"), "A=1\n").expect("the target");
        let mut record = record(&dir);
        record
            .files
            .insert("marula.env".to_string(), "0".repeat(64));
        std::os::unix::fs::symlink(outside.join("marula.env"), dir.join("marula.env"))
            .expect("the symlink");
        std::fs::write(dir.join(FILE_NAME), record.to_json().expect("json")).expect("write");

        assert!(
            matches!(detect(&dir, "9.9.9"), Detection::Refused { .. }),
            "a restore must not follow an owned name out of the install"
        );
        let _ = std::fs::remove_dir_all(&outside);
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
