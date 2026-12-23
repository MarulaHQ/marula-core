//! The update engine (Wave 60 lane W60-5).
//!
//! Purpose: `marula update` reads a signed release document, says whether the
//! installed version is behind, backs the install up, applies through the same
//! [`DeploymentTarget`] the installer uses, verifies the result, and puts the
//! files back if either the apply or the verdict fails.
//!
//! Non-purpose: it does not fetch. The caller downloads the manifest and the
//! artifact; this module decides what they mean, and refuses a manifest whose
//! signature does not hold.
//!
//! The rollback is honest about what it can restore: this engine owns the files
//! an install writes (`marula.env`, the compose files beside it, and a `VERSION`
//! marker). It cannot restore a database or an object store, and the summary
//! says so rather than implying a time machine.

pub mod act;
pub mod artifact;
pub mod channel;
pub mod manifest;

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use thiserror::Error;

use crate::install::plan::Plan;
use crate::install::target::{Applied, DeploymentTarget};

pub use artifact::{
    checksum_file, digest_hex, mldsa_signature_beside, parse_sums, read_mldsa_public_key_files,
    read_mldsa_public_keys, read_public_key, verify_mldsa_signature, verify_signature,
    verify_signed_sums, verify_sums, SumEntry,
};
pub use manifest::{
    compare_versions, Advisory, Manifest, Release, Severity, RELEASE_SCHEMA, SCHEMA_VERSION,
};

#[derive(Debug, Error)]
pub enum UpdateError {
    #[error("the manifest is not readable: {0}")]
    Manifest(String),
    #[error("this build understands manifest schema {understood}, and the file says {found}")]
    Schema { found: u32, understood: u32 },
    #[error("the signature does not hold: {0}")]
    Signature(String),
    #[error("the ML-DSA-65 signature does not hold: {0}")]
    Mldsa(String),
    #[error("no trusted keys were supplied, so nothing can be verified")]
    NoTrustedKeys,
    #[error("a checksum is wrong: {0}")]
    Sums(String),
    #[error("could not read or write {path}: {error}")]
    Io { path: PathBuf, error: String },
    #[error("{0}")]
    Refused(String),
}

/// What a check found.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Check {
    pub installed: String,
    /// The newest release for this platform, when the manifest has one.
    pub latest: Option<String>,
    pub availability: Availability,
    /// Advisories that apply to the installed version, most urgent first.
    pub advisories: Vec<Advisory>,
    pub severity: Option<Severity>,
    /// The installed version is below the manifest's `revoked_below`.
    pub revoked: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Availability {
    UpToDate,
    Available,
    /// The manifest publishes no artifact for this platform.
    NoRelease,
}

impl Check {
    /// The sentence `--check` prints. A security update says so, because
    /// "an update is available" when the update closes a vulnerability is the
    /// sentence that gets deferred.
    #[must_use]
    pub fn sentence(&self) -> String {
        if self.revoked {
            return format!(
                "{} is revoked by the manifest: nothing below {} may run. Update now.",
                self.installed,
                self.latest.as_deref().unwrap_or("the current release")
            );
        }
        match self.availability {
            Availability::UpToDate => format!("{} is current.", self.installed),
            Availability::NoRelease => format!(
                "the manifest publishes no release for this platform, so {} cannot be updated from it.",
                self.installed
            ),
            Availability::Available => {
                let version = self.latest.as_deref().unwrap_or("a newer release");
                match self.severity {
                    Some(Severity::Security) => format!(
                        "a security update is available: {version} (from {}). {}",
                        self.installed,
                        self.advisories
                            .iter()
                            .map(|advisory| format!("{}: {}", advisory.id, advisory.summary))
                            .collect::<Vec<_>>()
                            .join(" · ")
                    ),
                    Some(Severity::High) => {
                        format!("a high-priority update is available: {version} (from {}).", self.installed)
                    }
                    _ => format!("an update is available: {version} (from {}).", self.installed),
                }
            }
        }
    }
}

/// Whether an update exists, and how urgent it is.
#[must_use]
pub fn check(manifest: &Manifest, installed: &str, os: &str, arch: &str) -> Check {
    let revoked = manifest
        .revoked_below
        .as_deref()
        .is_some_and(|floor| compare_versions(installed, floor).is_lt());
    let latest = manifest.latest_for(os, arch);
    let advisories: Vec<Advisory> = manifest
        .advisories_for(installed)
        .into_iter()
        .cloned()
        .collect();
    let severity = advisories.iter().map(|advisory| advisory.severity).max();

    let availability = match latest {
        None => Availability::NoRelease,
        Some(release) => {
            if compare_versions(&release.version, installed).is_gt() {
                Availability::Available
            } else {
                Availability::UpToDate
            }
        }
    };

    Check {
        installed: installed.to_string(),
        latest: latest.map(|release| release.version.clone()),
        availability,
        advisories,
        severity,
        revoked,
    }
}

/// The operating system this binary runs on, in the manifest's vocabulary.
#[must_use]
pub fn platform() -> (&'static str, &'static str) {
    let os = if cfg!(target_os = "macos") {
        "macos"
    } else if cfg!(target_os = "windows") {
        "windows"
    } else {
        "linux"
    };
    let arch = if cfg!(target_arch = "aarch64") {
        "arm64"
    } else {
        "x64"
    };
    (os, arch)
}

/// The version the install directory records, falling back to this binary's.
pub fn installed_version(dir: &Path) -> String {
    std::fs::read_to_string(dir.join("VERSION"))
        .ok()
        .map(|text| text.trim().to_string())
        .filter(|text| !text.is_empty())
        .unwrap_or_else(|| env!("CARGO_PKG_VERSION").to_string())
}

/// Records the version an update applied.
///
/// Without this the next `--check` compares the manifest against the *binary's*
/// own version, so a successful upgrade keeps offering itself: the W60-6 gate
/// read "a security update is available: 0.4.0 (from 0.3.1)" immediately after
/// applying 0.4.0. The file lands beside `marula.env`, is included in the
/// backup, and is restored if the update rolls back.
pub fn record_version(dir: &Path, version: &str) -> Result<(), UpdateError> {
    let path = dir.join("VERSION");
    std::fs::write(&path, format!("{version}\n")).map_err(|error| UpdateError::Io {
        path,
        error: error.to_string(),
    })
}

/// The images an unpacked release directory pins, tied to the signed version.
///
/// A registry update takes its compose files and its digests from the release
/// directory the operator unpacked, so the plan pulls the release's images and
/// never builds from source. The directory's own `release.json` is read by the
/// same parser the installer uses, which is what "one document" means here: an
/// update and a first install cannot disagree about what `release.json` says.
///
/// The version is checked here rather than in the caller because a digest from
/// another release is not evidence for this one: pinning 0.3.0's images while
/// recording 0.4.0 is an update the signed manifest did not describe.
pub fn release_dir(
    dir: &Path,
    version: &str,
) -> Result<crate::install::release::Images, UpdateError> {
    if !dir.is_dir() {
        return Err(UpdateError::Refused(format!(
            "{} is not a directory, so it is not an unpacked release",
            dir.display()
        )));
    }
    let compose = dir.join("deploy").join("docker-compose.yml");
    if !compose.is_file() {
        return Err(UpdateError::Refused(format!(
            "{} holds no deploy/docker-compose.yml, so it is not an unpacked release. Unpack the \
             release archive and point --release at the directory it made.",
            dir.display()
        )));
    }
    let images = crate::install::release::resolve(dir, Some(&dir.join("release.json")))
        .map_err(UpdateError::Refused)?
        .ok_or_else(|| {
            UpdateError::Refused(format!(
                "{} holds no release.json, so the release's image digests are not available. \
                 Unpack the release archive and point --release at it.",
                dir.display()
            ))
        })?;
    match images.version.as_deref() {
        Some(named) if named == version => Ok(images),
        Some(named) => Err(UpdateError::Refused(format!(
            "the release directory at {} describes {named}, but the signed manifest names \
             {version}. Refusing to pull images the signed update does not name.",
            dir.display()
        ))),
        None => Err(UpdateError::Refused(format!(
            "the release directory at {} does not name its version, so its image digests cannot \
             be tied to the signed {version} release",
            dir.display()
        ))),
    }
}

/// Checks that the images an update is about to run are the ones the signed
/// document names.
///
/// The version string is not an identity: a directory that calls itself 0.4.0
/// can carry another release's digests, and planning from it would record a
/// version the install is not running. The document is what the project signed,
/// so its `images` map decides. A document that names no images (a release cut
/// without published digests) leaves the bundle to describe itself, which is
/// the air-gapped case where the operator verified the archive by hand.
pub fn require_signed_digests(
    bundle: &crate::install::release::Images,
    signed: &BTreeMap<String, String>,
) -> Result<(), UpdateError> {
    // A partial map is worse than none: the services it names are checked while
    // the ones it omits are pulled from whatever the directory happens to hold.
    // When the document publishes images, it has to publish every one the plan
    // applies.
    if !signed.is_empty() {
        for service in bundle.digests.keys() {
            if !signed.contains_key(service) {
                return Err(UpdateError::Refused(format!(
                    "the release directory pins {service}, and the signed release does not name \
                     it. Refusing to pull an image the signed update does not authorize."
                )));
            }
        }
    }
    for (service, reference) in signed {
        let Some((_, digest)) = reference.rsplit_once('@') else {
            return Err(UpdateError::Refused(format!(
                "the signed release names {service} as {reference:?}, which pins no digest, so \
                 the unpacked release cannot be checked against it"
            )));
        };
        match bundle.digests.get(service) {
            Some(found) if found == digest => {}
            Some(found) => {
                return Err(UpdateError::Refused(format!(
                    "the release directory pins {service} at {found}, and the signed release \
                     names {digest}. Refusing to run images the signed update does not name."
                )))
            }
            None => {
                return Err(UpdateError::Refused(format!(
                    "the release directory does not pin {service}, and the signed release names \
                     it at {digest}. Unpack the archive the release published."
                )))
            }
        }
    }
    Ok(())
}

/// What a backup holds: the files an install owns, and where each came from.
#[derive(Debug, Clone)]
pub struct Backup {
    pub dir: PathBuf,
    files: Vec<(PathBuf, PathBuf)>,
    /// Owned files that did not exist before the update. A rollback removes
    /// them, so an adopted install does not keep a record or a version marker
    /// the update wrote and then failed to keep.
    absent: Vec<PathBuf>,
    /// Scheduler cleanup commands for a registration this update would create.
    scheduler_undo: Vec<(String, Vec<String>)>,
}

impl Backup {
    /// The files this backup would restore, for the summary a person reads.
    #[must_use]
    pub fn files(&self) -> Vec<String> {
        self.files
            .iter()
            .map(|(original, _)| original.display().to_string())
            .collect()
    }
}

/// Whether a path is a regular file, without reading it.
///
/// `Path::is_file` answers `false` for a directory, a socket or a broken
/// symlink, which reads the same as "absent". A backup that called a directory
/// absent schedules its removal on rollback, and the removal then fails on a
/// path that was never a file. Refusing the type before the apply is the only
/// answer that keeps the backup and the restore describing the same files.
fn classify(path: &Path) -> Result<bool, UpdateError> {
    match std::fs::symlink_metadata(path) {
        Ok(metadata) if metadata.file_type().is_file() => Ok(true),
        Ok(_) => Err(UpdateError::Refused(format!(
            "{} exists and is not a regular file, so it cannot be backed up or rewritten; move \
             it aside and run the update again",
            path.display()
        ))),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(false),
        Err(error) => Err(UpdateError::Io {
            path: path.to_path_buf(),
            error: error.to_string(),
        }),
    }
}

/// Copies the install's own files into `<dir>/backups/<version>-<stamp>/`.
///
/// A directory with no `marula.env` is refused: backing up nothing and then
/// calling it a safety net is worse than saying there is nothing to update.
pub fn backup(dir: &Path, version: &str, plan: &Plan) -> Result<Backup, UpdateError> {
    let env = dir.join("marula.env");
    if !classify(&env)? {
        return Err(UpdateError::Refused(format!(
            "{} holds no marula.env, so there is no install to update",
            dir.display()
        )));
    }
    let stamp = chrono::Utc::now().format("%Y%m%dT%H%M%SZ").to_string();
    let target = dir.join("backups").join(format!("{version}-{stamp}"));
    std::fs::create_dir_all(&target).map_err(|error| UpdateError::Io {
        path: target.clone(),
        error: error.to_string(),
    })?;

    let mut files = Vec::new();
    let mut candidates = vec![env.clone()];
    let mut absent = Vec::new();
    // A rollback removes only a file this update could have created. The plan's
    // writes are that set; a file that is merely absent (an overlay this shape
    // never writes) is not something the failed apply created, and removing it
    // would delete the operator's own file.
    let plan_writes = plan.writes();
    let written: std::collections::BTreeSet<PathBuf> = plan_writes
        .iter()
        .map(|(path, _)| path.to_path_buf())
        .collect();
    let mut paths: Vec<PathBuf> = vec![
        dir.join("deploy/docker-compose.yml"),
        dir.join("deploy/docker-compose.all-in-one.yml"),
        dir.join("VERSION"),
        dir.join(crate::install::record::FILE_NAME),
        // The plan rewrites these on every apply. A rollback that restored the
        // env and the record but left the new digests or restart policy in place
        // would report an undo it did not perform.
        dir.join("marula.images.yml"),
        dir.join("marula.restart.yml"),
        dir.join("marula-tls-renew.sh"),
        dir.join("marula-tls-renew.service"),
        dir.join("marula-tls-renew.timer"),
        dir.join("marula-tls-renew.cron"),
    ];
    // The renewal runner and schedule can carry an installation key or live
    // outside the install directory under a custom MARULA_TLS_DIR. Take their
    // actual paths from the plan instead of assuming `<dir>/tls/schedule.json`.
    for (path, _) in &plan_writes {
        let name = path
            .file_name()
            .and_then(|name| name.to_str())
            .unwrap_or("");
        if name.starts_with("marula-tls-renew") || name == core_tls::SCHEDULE_FILE {
            paths.push(path.to_path_buf());
        }
    }
    let default_schedule = dir.join("tls").join(core_tls::SCHEDULE_FILE);
    if !paths.contains(&default_schedule) {
        paths.push(default_schedule);
    }
    let mut unique_paths: Vec<PathBuf> = Vec::new();
    for path in paths {
        if !unique_paths.contains(&path) {
            unique_paths.push(path);
        }
    }
    for path in unique_paths {
        if classify(&path)? {
            candidates.push(path);
        } else if written.contains(&path) {
            absent.push(path);
        }
    }
    // A rollback cannot know which credentials a running PgBouncer loaded: the
    // update may have restarted it with the new ones before failing. Clearing
    // the fingerprint makes the next plan restart the pooler instead of
    // trusting a marker that describes an env file the rollback put back. A
    // directory or symlink at that path is refused here, before any step runs,
    // because the plan's write and the rollback's removal would both fail on it.
    let marker = dir.join(crate::install::POOLER_MARKER);
    classify(&marker)?;
    absent.push(marker);
    for (index, original) in candidates.into_iter().enumerate() {
        let relative = match original.strip_prefix(dir) {
            Ok(relative) if !relative.as_os_str().is_empty() => relative.to_path_buf(),
            _ => PathBuf::from("external").join(format!(
                "{index}-{}",
                original
                    .file_name()
                    .and_then(|name| name.to_str())
                    .unwrap_or("file")
            )),
        };
        let copy = target.join(&relative);
        if let Some(parent) = copy.parent() {
            std::fs::create_dir_all(parent).map_err(|error| UpdateError::Io {
                path: parent.to_path_buf(),
                error: error.to_string(),
            })?;
        }
        std::fs::copy(&original, &copy).map_err(|error| UpdateError::Io {
            path: copy.clone(),
            error: error.to_string(),
        })?;
        files.push((original, copy));
    }
    let scheduler_undo = crate::install::compose::tls_scheduler_undo_for(dir, &plan.steps);

    Ok(Backup {
        dir: target,
        files,
        absent,
        scheduler_undo,
    })
}

/// Puts every backed-up file back where it came from, and removes the owned
/// files the update created that were not there before.
pub fn restore(backup: &Backup) -> Result<(), UpdateError> {
    for (original, copy) in &backup.files {
        replace_from(copy, original)?;
    }
    for path in &backup.absent {
        match std::fs::remove_file(path) {
            Ok(()) => {}
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
            Err(error) => {
                return Err(UpdateError::Io {
                    path: path.clone(),
                    error: error.to_string(),
                })
            }
        }
    }
    crate::install::compose::run_scheduler_undo(&backup.scheduler_undo).map_err(|error| {
        UpdateError::Refused(format!(
            "the files were restored, but undoing the TLS renewal scheduler registration \
                 failed: {error}. Remove this install's renewal timer or cron entry before \
                 updating again."
        ))
    })?;
    Ok(())
}

/// Copies a backup file over its original through a temporary file and a rename.
///
/// A direct `copy` truncates the destination before it writes it, so a failure
/// half way leaves a partial record or env file behind. The rename replaces the
/// live file only after the complete copy is on disk in the same directory.
fn replace_from(copy: &Path, original: &Path) -> Result<(), UpdateError> {
    let parent = original.parent().unwrap_or_else(|| Path::new("."));
    std::fs::create_dir_all(parent).map_err(|error| UpdateError::Io {
        path: parent.to_path_buf(),
        error: error.to_string(),
    })?;
    let name = original
        .file_name()
        .and_then(|name| name.to_str())
        .unwrap_or("marula");
    let temporary = parent.join(format!(".{name}.{}.restore.tmp", std::process::id()));
    let _ = std::fs::remove_file(&temporary);
    if let Err(error) = std::fs::copy(copy, &temporary) {
        let _ = std::fs::remove_file(&temporary);
        return Err(UpdateError::Io {
            path: temporary,
            error: error.to_string(),
        });
    }
    if let Ok(file) = std::fs::OpenOptions::new().write(true).open(&temporary) {
        let _ = file.sync_all();
    }
    if let Err(error) = std::fs::rename(&temporary, original) {
        let _ = std::fs::remove_file(&temporary);
        return Err(UpdateError::Io {
            path: original.to_path_buf(),
            error: error.to_string(),
        });
    }
    Ok(())
}

/// What an update did.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Outcome {
    pub applied: Applied,
    /// `Some` when the change was undone, with the reason.
    pub rolled_back: Option<String>,
    /// What a rollback restored, when one ran to completion.
    pub restored: Vec<String>,
    /// Why a rollback could not restore every file. `restored` is empty when
    /// this is set, so the caller never claims an undo it did not finish.
    pub restore_error: Option<String>,
    /// What still depends on a person, from the plan.
    pub manual: Vec<String>,
}

/// Undoes an update and records exactly what happened.
fn undone(applied: Applied, reason: String, backup: &Backup, manual: Vec<String>) -> Outcome {
    let (restored, restore_error) = match restore(backup) {
        Ok(()) => (backup.files(), None),
        Err(error) => (Vec::new(), Some(error.to_string())),
    };
    Outcome {
        applied,
        rolled_back: Some(reason),
        restored,
        restore_error,
        manual,
    }
}

/// Applies a plan, verifies it, and undoes it if either step fails.
///
/// The order is the point: the backup is taken before the target is touched, the
/// verdict is taken before the update is called done, and a failure restores the
/// files rather than leaving a half-updated install behind a green message.
pub fn run(
    target: &dyn DeploymentTarget,
    plan: &Plan,
    backup: &Backup,
    verify: impl Fn() -> Result<(), String>,
) -> Outcome {
    let applied = target.apply(plan);
    if let Some(failed) = applied.failed.clone() {
        return undone(applied, failed, backup, plan.manual.clone());
    }

    if let Err(reason) = verify() {
        return undone(applied, reason, backup, plan.manual.clone());
    }

    Outcome {
        applied,
        rolled_back: None,
        restored: Vec::new(),
        restore_error: None,
        manual: plan.manual.clone(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::install::host::HostFacts;
    use crate::install::plan::{Plan, Step};
    use crate::install::target::Status;

    fn manifest() -> Manifest {
        Manifest::parse(
            r#"{
              "schema_version": 1,
              "channel": "stable",
              "revoked_below": "0.9.0",
              "releases": [
                {"version":"0.10.0","os":"macos","arch":"arm64","url":"https://x/a","sha256":"aa"}
              ],
              "advisories": [
                {"id":"M-1","severity":"security","summary":"token leak","affects":[],"fixed_in":"0.10.0"}
              ]
            }"#,
        )
        .expect("a manifest")
    }

    #[test]
    fn an_older_install_is_told_which_version_and_why_it_matters() {
        let check = check(&manifest(), "0.9.0", "macos", "arm64");
        assert_eq!(check.availability, Availability::Available);
        assert_eq!(check.severity, Some(Severity::Security));
        let sentence = check.sentence();
        assert!(sentence.contains("security update"), "{sentence}");
        assert!(sentence.contains("M-1"), "{sentence}");
    }

    #[test]
    fn a_current_install_says_so_in_five_words() {
        let check = check(&manifest(), "0.10.0", "macos", "arm64");
        assert_eq!(check.availability, Availability::UpToDate);
        assert_eq!(check.sentence(), "0.10.0 is current.");
    }

    #[test]
    fn an_install_below_the_revocation_floor_is_told_to_update_now() {
        let check = check(&manifest(), "0.8.0", "macos", "arm64");
        assert!(check.revoked);
        assert!(check.sentence().contains("revoked"), "{}", check.sentence());
    }

    #[test]
    fn a_platform_with_no_artifact_says_that_rather_than_offering_one() {
        let check = check(&manifest(), "0.9.0", "windows", "x64");
        assert_eq!(check.availability, Availability::NoRelease);
    }

    fn scratch() -> PathBuf {
        let dir = std::env::temp_dir().join(format!("marula-update-{}", uuid::Uuid::now_v7()));
        std::fs::create_dir_all(dir.join("deploy")).expect("a scratch dir");
        std::fs::write(dir.join("marula.env"), "MARULA_SECRET_KEY=old\n").expect("env");
        std::fs::write(dir.join("VERSION"), "0.9.0\n").expect("version");
        dir
    }

    /// The gate that found this: 0.4.0 applied, doctor green, and `--check`
    /// still said "0.4.0 (from 0.3.1)" because no VERSION was ever written.
    #[test]
    fn the_version_an_update_applied_is_the_one_the_next_check_reads() {
        let dir = scratch();
        assert_eq!(installed_version(&dir), "0.9.0");
        record_version(&dir, "1.2.3").expect("record");
        assert_eq!(installed_version(&dir), "1.2.3");
    }

    /// A rollback restores the files it backed up, so the version it restored
    /// must be the one the install had, not the one the update wanted.
    #[test]
    fn a_rolled_back_update_keeps_the_version_the_backup_holds() {
        let dir = scratch();
        let backup = backup(&dir, "1.2.3", &plan_at(&dir)).expect("backup");
        record_version(&dir, "1.2.3").expect("record");
        restore(&backup).expect("restore");
        assert_eq!(installed_version(&dir), "0.9.0");
    }

    #[test]
    fn a_failure_after_writing_version_restores_the_previous_version() {
        let dir = scratch();
        let backup = backup(&dir, "1.2.3", &plan_at(&dir)).expect("backup");
        let outcome = run(&FakeTarget { fail: false }, &plan_at(&dir), &backup, || {
            record_version(&dir, "1.2.3").map_err(|error| error.to_string())?;
            Err("doctor failed".to_string())
        });
        assert!(outcome.rolled_back.is_some(), "{outcome:?}");
        assert_eq!(installed_version(&dir), "0.9.0");
    }

    fn plan() -> Plan {
        Plan {
            target: "compose",
            profile: "split".to_string(),
            facts: HostFacts {
                cores: 4,
                ram_mb: Some(8192),
                free_disk_gb: Some(80),
                docker: Some("29.0".to_string()),
                gpu: None,
            },
            steps: vec![Step {
                kind: crate::install::plan::StepKind::Run {
                    program: "docker".to_string(),
                    args: vec!["compose".to_string(), "up".to_string()],
                },
                reason: "restart the stack".to_string(),
                source: "profiles.split".to_string(),
            }],
            manual: vec!["the backup destination".to_string()],
            notes: Vec::new(),
            secret_names: vec!["MARULA_SECRET_KEY".to_string()],
            dropped: Vec::new(),
        }
    }

    /// A plan that writes the generated files, so the backup can tell which
    /// absent paths a failed apply could have created.
    fn plan_at(dir: &Path) -> Plan {
        let mut plan = plan();
        for name in [
            "marula.env",
            "marula.images.yml",
            "marula.restart.yml",
            "marula.pooler-auth",
            crate::install::record::FILE_NAME,
        ] {
            plan.steps.push(Step {
                kind: crate::install::plan::StepKind::WriteFile {
                    path: dir.join(name),
                    contents: String::new(),
                },
                reason: "test write".to_string(),
                source: "test".to_string(),
            });
        }
        plan
    }

    struct FakeTarget {
        fail: bool,
    }

    impl DeploymentTarget for FakeTarget {
        fn name(&self) -> &'static str {
            "fake"
        }
        fn available(&self, _host: &HostFacts) -> Result<(), crate::install::plan::PlanError> {
            Ok(())
        }
        fn plan(
            &self,
            _host: &HostFacts,
            _selection: &crate::install::plan::Selection,
        ) -> Result<Plan, crate::install::plan::PlanError> {
            Ok(plan())
        }
        fn apply(&self, plan: &Plan) -> Applied {
            if self.fail {
                Applied {
                    done: vec!["write marula.env".to_string()],
                    failed: Some("docker compose up exited 1".to_string()),
                    manual: plan.manual.clone(),
                }
            } else {
                Applied {
                    done: vec![
                        "write marula.env".to_string(),
                        "docker compose up".to_string(),
                    ],
                    failed: None,
                    manual: plan.manual.clone(),
                }
            }
        }
        fn status(&self) -> Status {
            Status {
                target: "fake",
                services: Vec::new(),
                error: None,
            }
        }
    }

    #[test]
    fn a_rollback_clears_the_pooler_marker_even_when_one_existed() {
        let dir = scratch();
        let marker = dir.join("marula.pooler-auth");
        let first = backup(&dir, "0.9.0", &plan_at(&dir)).expect("a backup");
        std::fs::write(&marker, "created by the failed update\n").expect("marker");
        restore(&first).expect("restore");
        assert!(
            !marker.exists(),
            "the update created the marker, so the rollback removes it"
        );

        std::fs::write(&marker, "what PgBouncer loaded\n").expect("marker");
        let second = backup(&dir, "0.9.0", &plan_at(&dir)).expect("a backup");
        std::fs::write(&marker, "new credentials\n").expect("rotate");
        restore(&second).expect("restore");
        assert!(
            !marker.exists(),
            "a failed update may have restarted the pooler with the new \
             credentials, so the rollback cannot leave any fingerprint behind"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_backup_copies_the_install_and_a_restore_puts_it_back() {
        let dir = scratch();
        let backup = backup(&dir, "0.9.0", &plan_at(&dir)).expect("a backup");
        assert!(backup
            .files()
            .iter()
            .any(|path| path.ends_with("marula.env")));

        std::fs::write(dir.join("marula.env"), "MARULA_SECRET_KEY=new\n").expect("update");
        restore(&backup).expect("restore");
        let restored = std::fs::read_to_string(dir.join("marula.env")).expect("env");
        assert_eq!(restored, "MARULA_SECRET_KEY=old\n");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_rollback_removes_the_record_a_failed_update_wrote() {
        let dir = scratch();
        let backup = backup(&dir, "0.9.0", &plan_at(&dir)).expect("a backup");
        let record = dir.join(crate::install::record::FILE_NAME);
        std::fs::write(&record, "{\"schema_version\":1}\n").expect("a record written by an update");

        restore(&backup).expect("restore");

        assert!(
            !record.exists(),
            "the record did not exist before the update, so a rollback removes it"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_rollback_restores_the_generated_overrides() {
        let dir = scratch();
        std::fs::write(dir.join("marula.images.yml"), "old images\n").expect("old images");
        std::fs::write(dir.join("marula.restart.yml"), "old restart\n").expect("old restart");
        let backup = backup(&dir, "0.9.0", &plan_at(&dir)).expect("a backup");

        std::fs::write(dir.join("marula.images.yml"), "new images\n").expect("new images");
        std::fs::write(dir.join("marula.restart.yml"), "new restart\n").expect("new restart");
        restore(&backup).expect("restore");

        assert_eq!(
            std::fs::read_to_string(dir.join("marula.images.yml")).expect("images"),
            "old images\n",
            "the previous digests come back with the env and the record"
        );
        assert_eq!(
            std::fs::read_to_string(dir.join("marula.restart.yml")).expect("restart"),
            "old restart\n"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_rollback_removes_an_override_the_update_created() {
        let dir = scratch();
        let backup = backup(&dir, "0.9.0", &plan_at(&dir)).expect("a backup");

        std::fs::write(dir.join("marula.images.yml"), "new images\n").expect("new images");
        std::fs::write(dir.join("marula.restart.yml"), "new restart\n").expect("new restart");
        restore(&backup).expect("restore");

        assert!(!dir.join("marula.images.yml").exists());
        assert!(!dir.join("marula.restart.yml").exists());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_directory_without_an_install_cannot_be_backed_up() {
        let dir = std::env::temp_dir().join(format!("marula-empty-{}", uuid::Uuid::now_v7()));
        std::fs::create_dir_all(&dir).expect("a scratch dir");
        assert!(backup(&dir, "0.9.0", &plan_at(&dir)).is_err());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_non_file_override_is_refused_before_the_apply() {
        let dir = scratch();
        std::fs::create_dir(dir.join("marula.restart.yml"))
            .expect("a directory at the override path");
        let error =
            backup(&dir, "0.9.0", &plan_at(&dir)).expect_err("a directory cannot be backed up");
        assert!(
            error.to_string().contains("not a regular file"),
            "the reason names the type: {error}"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_non_file_pooler_marker_is_refused_before_the_apply() {
        let dir = scratch();
        std::fs::create_dir(dir.join("marula.pooler-auth"))
            .expect("a directory at the marker path");
        let error =
            backup(&dir, "0.9.0", &plan_at(&dir)).expect_err("a directory cannot be cleared");
        assert!(
            error.to_string().contains("not a regular file"),
            "the reason names the type: {error}"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_restore_that_fails_is_reported_rather_than_called_done() {
        let dir = scratch();
        let backup = backup(&dir, "0.9.0", &plan_at(&dir)).expect("a backup");
        std::fs::remove_file(backup.dir.join("marula.env")).expect("drop a backup copy");

        let outcome = run(&FakeTarget { fail: true }, &plan(), &backup, || Ok(()));
        assert!(outcome.rolled_back.is_some());
        assert!(
            outcome.restored.is_empty(),
            "nothing is claimed as restored"
        );
        assert!(
            outcome.restore_error.is_some(),
            "the failed restore is surfaced, not swallowed"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_rollback_keeps_a_file_the_plan_never_writes() {
        let dir = scratch();
        let backup = backup(&dir, "0.9.0", &plan()).expect("a backup");
        let overlay = dir.join("deploy/docker-compose.all-in-one.yml");
        std::fs::write(&overlay, "services: {}\n").expect("an operator's overlay");

        restore(&backup).expect("restore");

        assert!(
            overlay.exists(),
            "an absent path the plan never writes is not something the failed apply created"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_failed_apply_restores_the_files_and_says_why() {
        let dir = scratch();
        let backup = backup(&dir, "0.9.0", &plan_at(&dir)).expect("a backup");
        std::fs::write(dir.join("marula.env"), "MARULA_SECRET_KEY=new\n").expect("update");

        let outcome = run(&FakeTarget { fail: true }, &plan(), &backup, || Ok(()));
        assert!(outcome.rolled_back.is_some());
        assert!(!outcome.restored.is_empty());
        assert_eq!(
            std::fs::read_to_string(dir.join("marula.env")).expect("env"),
            "MARULA_SECRET_KEY=old\n"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_failing_verdict_rolls_back_a_successful_apply() {
        let dir = scratch();
        let backup = backup(&dir, "0.9.0", &plan_at(&dir)).expect("a backup");
        std::fs::write(dir.join("marula.env"), "MARULA_SECRET_KEY=new\n").expect("update");

        let outcome = run(&FakeTarget { fail: false }, &plan(), &backup, || {
            Err("the doctor says the API is down".to_string())
        });
        assert_eq!(
            outcome.rolled_back.as_deref(),
            Some("the doctor says the API is down")
        );
        assert_eq!(
            std::fs::read_to_string(dir.join("marula.env")).expect("env"),
            "MARULA_SECRET_KEY=old\n"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_clean_apply_and_verdict_leaves_the_files_alone() {
        let dir = scratch();
        let backup = backup(&dir, "0.9.0", &plan_at(&dir)).expect("a backup");
        let outcome = run(&FakeTarget { fail: false }, &plan(), &backup, || Ok(()));
        assert!(outcome.rolled_back.is_none());
        assert!(outcome.restored.is_empty());
        assert_eq!(outcome.manual, vec!["the backup destination".to_string()]);
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// The document the release pipeline signs, produced by
    /// `scripts/release/assemble.mjs` (see `tests/fixtures/README.md`).
    const FIXTURE: &str = include_str!(concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/tests/fixtures/release.json"
    ));

    /// `--check` on the pipeline's document says what is available and quotes
    /// the advisory that makes it urgent. This is the end-to-end case the issue
    /// describes: no converter, no second file to fetch.
    #[test]
    fn the_release_document_is_checked_and_its_advisory_is_quoted() {
        let manifest = Manifest::parse(FIXTURE).expect("the pipeline's document");
        let check = check(&manifest, "0.3.0", "linux", "x64");
        assert_eq!(check.availability, Availability::Available);
        assert_eq!(check.latest.as_deref(), Some("0.4.0"));
        assert_eq!(check.severity, Some(Severity::Security));
        assert_eq!(check.advisories.len(), 1);
        let sentence = check.sentence();
        assert!(sentence.contains("security update"), "{sentence}");
        assert!(sentence.contains("M-1"), "{sentence}");
        assert!(sentence.contains("0.3.0"), "{sentence}");
    }

    /// The floor travels with the release too: an install the document revokes
    /// is told to update now, not offered an upgrade.
    #[test]
    fn a_release_document_below_its_floor_revokes_the_install() {
        let manifest = Manifest::parse(FIXTURE).expect("the pipeline's document");
        let check = check(&manifest, "0.2.0", "linux", "x64");
        assert!(check.revoked);
        assert!(check.sentence().contains("revoked"), "{}", check.sentence());
    }

    /// A manifest whose bytes changed after signing is refused. The release job
    /// signs `release.json` on its own, so this is the check that stops a
    /// modified document reaching the plan.
    #[test]
    fn a_manifest_that_changed_after_signing_is_refused() {
        use ed25519_dalek::Signer as _;
        use plugin_host::distribution::TrustedSigningKey;

        let signing = ed25519_dalek::SigningKey::from_bytes(&[7_u8; 32]);
        let signature = hex::encode(signing.sign(FIXTURE.as_bytes()).to_bytes());
        let trusted = TrustedSigningKey {
            key_id: "test".to_string(),
            public_key: hex::encode(signing.verifying_key().to_bytes()),
        };
        verify_signature(
            std::slice::from_ref(&trusted),
            FIXTURE.as_bytes(),
            &signature,
        )
        .expect("the signature over the document");

        let tampered = FIXTURE.replace("\"version\": \"0.4.0\"", "\"version\": \"0.5.0\"");
        assert_ne!(tampered, FIXTURE, "the fixture names a version to change");
        let refused = verify_signature(&[trusted], tampered.as_bytes(), &signature)
            .expect_err("a changed document is not the one that was signed");
        assert!(
            matches!(refused, UpdateError::Signature(_)),
            "refused as a signature failure: {refused}"
        );
    }

    /// The release directory holds the images and the compose files. The
    /// fixtures here are the document and a compose file, which is the shape a
    /// person unpacks.
    fn release_fixture_dir(version: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("marula-release-dir-{}", uuid::Uuid::now_v7()));
        std::fs::create_dir_all(dir.join("deploy")).expect("a deploy directory");
        std::fs::write(dir.join("deploy/docker-compose.yml"), "services: {}\n")
            .expect("a compose file");
        std::fs::write(
            dir.join("release.json"),
            FIXTURE.replace(
                "\"version\": \"0.4.0\"",
                &format!("\"version\": \"{version}\""),
            ),
        )
        .expect("a release document");
        dir
    }

    #[test]
    fn a_release_directory_yields_the_digests_the_document_pins() {
        let dir = release_fixture_dir("0.4.0");
        let images = release_dir(&dir, "0.4.0").expect("the release's images");
        assert_eq!(images.base, "ghcr.io/marulahq/marula");
        assert_eq!(images.digests.len(), 4);
        assert_eq!(
            images.digests["core-api"],
            "sha256:1111111111111111111111111111111111111111111111111111111111111111"
        );
        let signed = Manifest::parse(FIXTURE).expect("the document");
        require_signed_digests(&images, &signed.images).expect("the document names these digests");
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// The version string is not an identity. A directory that carries another
    /// release's digest under the right version is refused before the backup,
    /// because the signed document, not the local file, says what to pull.
    #[test]
    fn a_same_version_directory_with_a_substituted_digest_is_refused() {
        let dir = release_fixture_dir("0.4.0");
        std::fs::write(
            dir.join("release.json"),
            FIXTURE.replace(
                "marula-core-api@sha256:1111111111111111111111111111111111111111111111111111111111111111",
                "marula-core-api@sha256:9999999999999999999999999999999999999999999999999999999999999999",
            ),
        )
        .expect("a tampered bundle");
        let images = release_dir(&dir, "0.4.0").expect("the directory still names the version");
        let signed = Manifest::parse(FIXTURE).expect("the document");
        let refused = require_signed_digests(&images, &signed.images)
            .expect_err("the document names a different digest");
        assert!(refused.to_string().contains("core-api"), "{refused}");
        assert!(refused.to_string().contains("signed release"), "{refused}");
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// A document that names some of the images is not coverage for the rest.
    /// A same-version directory could otherwise supply its own digest for a
    /// service the signed map never mentioned.
    #[test]
    fn a_partial_signed_image_map_does_not_authorize_the_others() {
        let dir = release_fixture_dir("0.4.0");
        let images = release_dir(&dir, "0.4.0").expect("the release's images");
        let mut value: serde_json::Value =
            serde_json::from_str(FIXTURE).expect("the fixture parses as JSON");
        value["images"]
            .as_object_mut()
            .expect("images")
            .remove("worker");
        let partial = Manifest::parse(&value.to_string()).expect("the document still parses");

        let refused = require_signed_digests(&images, &partial.images)
            .expect_err("worker is not authorized by the document");
        assert!(refused.to_string().contains("worker"), "{refused}");
        assert!(refused.to_string().contains("does not name"), "{refused}");
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// The published document is signed with `ssh-keygen`, not with a hex
    /// signature. A real OpenSSH signature over its bytes verifies, and one
    /// byte changed after signing is refused.
    #[test]
    fn an_openssh_signature_over_the_release_document_holds_until_the_document_changes() {
        let dir = std::env::temp_dir().join(format!("marula-doc-sig-{}", uuid::Uuid::now_v7()));
        std::fs::create_dir_all(&dir).expect("a scratch directory");
        let key = dir.join("release-key");
        let generated = std::process::Command::new("ssh-keygen")
            .args(["-t", "ed25519", "-N", "", "-f"])
            .arg(&key)
            .output();
        let Ok(generated) = generated else {
            eprintln!("skipping: ssh-keygen is not on this machine");
            return;
        };
        if !generated.status.success() {
            eprintln!("skipping: ssh-keygen could not create a key");
            return;
        }

        let document = dir.join("release.json");
        std::fs::write(&document, FIXTURE).expect("the document");
        let signed = std::process::Command::new("ssh-keygen")
            .args(["-Y", "sign", "-f"])
            .arg(&key)
            .args(["-n", "file"])
            .arg(&document)
            .output()
            .expect("sign");
        assert!(signed.status.success(), "{signed:?}");

        let public = std::process::Command::new("ssh-keygen")
            .args(["-y", "-f"])
            .arg(&key)
            .output()
            .expect("public key");
        let allowed = dir.join("allowed_signers");
        std::fs::write(
            &allowed,
            format!(
                "releases@getmarula.com {}\n",
                String::from_utf8_lossy(&public.stdout).trim()
            ),
        )
        .expect("allowed signers");
        let signature = dir.join("release.json.sig");

        crate::update::artifact::verify_ssh_signature(
            &document,
            &signature,
            &allowed,
            "releases@getmarula.com",
        )
        .expect("the published signature format verifies");

        std::fs::write(&document, FIXTURE.replace("\"0.4.0\"", "\"0.5.0\"")).expect("tamper");
        assert!(
            crate::update::artifact::verify_ssh_signature(
                &document,
                &signature,
                &allowed,
                "releases@getmarula.com"
            )
            .is_err(),
            "a document changed after signing is refused"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// A directory that describes another release is not evidence for this one.
    #[test]
    fn a_release_directory_that_names_another_version_is_refused() {
        let dir = release_fixture_dir("0.5.0");
        let refused = release_dir(&dir, "0.4.0").expect_err("a digest from another release");
        assert!(refused.to_string().contains("0.5.0"), "{refused}");
        assert!(refused.to_string().contains("0.4.0"), "{refused}");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_directory_that_is_not_an_unpacked_release_is_refused() {
        let dir = std::env::temp_dir().join(format!("marula-no-release-{}", uuid::Uuid::now_v7()));
        std::fs::create_dir_all(&dir).expect("a scratch directory");
        let refused = release_dir(&dir, "0.4.0").expect_err("no archive was unpacked here");
        assert!(
            refused.to_string().contains("docker-compose.yml"),
            "{refused}"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// The digest plan: a registry install updated to the release document's
    /// images writes an override that names every new digest and drops every
    /// build, and the record it writes names the new version.
    #[test]
    fn a_registry_update_plans_the_release_digests_and_the_new_version() {
        let install_dir =
            std::env::temp_dir().join(format!("marula-update-plan-{}", uuid::Uuid::now_v7()));
        std::fs::create_dir_all(&install_dir).expect("an install directory");
        std::fs::write(install_dir.join("marula.env"), "MARULA_PROFILE=split\n").expect("an env");

        let release = release_fixture_dir("0.4.0");
        let images = release_dir(&release, "0.4.0").expect("the release's images");
        let choices = crate::install::record::merge_images(
            None,
            &[],
            &crate::install::record::Baseline::default(),
            Some(images),
        );
        assert_eq!(
            choices.base.as_deref(),
            Some("ghcr.io/marulahq/marula"),
            "the prefix comes from the release"
        );

        let mut selection = crate::install::plan::Selection::new("split", &install_dir);
        selection.images = crate::install::plan::ImageSource::Registry;
        selection.image_base = choices.base;
        selection.image_digests = choices.digests;
        let plan = crate::install::compose::ComposeTarget::new(
            crate::deploy::descriptor(),
            release.join("deploy/docker-compose.yml"),
        )
        .with_version("0.4.0")
        .plan(
            &HostFacts {
                cores: 8,
                ram_mb: Some(16384),
                free_disk_gb: Some(100),
                docker: Some("27.0.0".to_string()),
                gpu: None,
            },
            &selection,
        )
        .expect("a plan");

        let writes = plan.writes();
        let images_override = writes
            .iter()
            .find(|(path, _)| path.ends_with("marula.images.yml"))
            .expect("the generated images override")
            .1;
        for (service, digest) in [
            ("core-api", "sha256:1111"),
            ("worker", "sha256:4444"),
            ("migrate", "sha256:2222"),
            ("web", "sha256:3333"),
        ] {
            assert!(
                images_override.contains(&format!(
                    "image: ghcr.io/marulahq/marula-{service}@{digest}"
                )),
                "{service} is pinned to the release's digest: {images_override}"
            );
        }
        assert_eq!(
            images_override.matches("build: !reset null").count(),
            4,
            "no service builds on a server: {images_override}"
        );

        let record = writes
            .iter()
            .find(|(path, _)| path.ends_with("install.json"))
            .expect("the install record")
            .1;
        assert!(record.contains("\"version\": \"0.4.0\""), "{record}");
        assert!(record.contains("\"core-api\": \"sha256:1111"), "{record}");
        let _ = std::fs::remove_dir_all(&install_dir);
        let _ = std::fs::remove_dir_all(&release);
    }

    #[test]
    fn an_update_backs_up_the_schedule_at_its_resolved_tls_directory() {
        let dir = scratch();
        let external_dir =
            std::env::temp_dir().join(format!("marula-update-schedule-{}", uuid::Uuid::now_v7()));
        std::fs::create_dir_all(&external_dir).expect("external tls dir");
        let schedule = external_dir.join(core_tls::SCHEDULE_FILE);
        std::fs::write(&schedule, "old-schedule").expect("schedule");
        let mut custom = plan_at(&dir);
        custom.steps.push(Step {
            kind: crate::install::plan::StepKind::WriteFile {
                path: schedule.clone(),
                contents: "new-schedule".to_string(),
            },
            reason: "test schedule".to_string(),
            source: "test".to_string(),
        });
        let backup = backup(&dir, "0.9.0", &custom).expect("backup");
        assert!(
            backup
                .files()
                .iter()
                .any(|path| path == &schedule.display().to_string()),
            "the custom schedule path is backed up: {:?}",
            backup.files()
        );
        std::fs::write(&schedule, "new-schedule").expect("overwrite schedule");
        restore(&backup).expect("restore");
        assert_eq!(
            std::fs::read_to_string(&schedule).expect("restored schedule"),
            "old-schedule"
        );
        let _ = std::fs::remove_dir_all(&external_dir);
        let _ = std::fs::remove_dir_all(&dir);
    }
}
