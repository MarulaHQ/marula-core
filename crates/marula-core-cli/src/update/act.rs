//! Applying a signed local release from the installer app.
//!
//! Purpose: the same signed-manifest update the terminal runs with `--manifest
//! --release`, behind one call the app's two hosts share. The app never fetches
//! an archive here: a person points at the release document and the unpacked
//! release directory, and this module verifies the signature before reading a
//! single value from the document.
//!
//! Non-purpose: no channel check (that is `super::channel`), no install, no
//! rollback of data. A rollback restores the files this engine wrote and says
//! what it could not restore.

use std::path::{Path, PathBuf};

use crate::deploy;
use crate::install::plan::{self, Plan, Selection};
use crate::install::record;
use crate::install::target::DeploymentTarget as _;
use crate::install::{self, ComposeTarget, HostFacts};
use crate::update::{self, Manifest};

/// Where a release document's detached signature sits when no path is given.
#[must_use]
pub fn signature_beside(manifest: &Path) -> Option<PathBuf> {
    let beside = PathBuf::from(format!("{}.sig", manifest.display()));
    beside.is_file().then_some(beside)
}

/// What the app sends to preview or apply a local release.
#[derive(Debug, Clone)]
pub struct LocalRequest {
    pub dir: PathBuf,
    pub manifest: PathBuf,
    pub release: PathBuf,
    pub profile: Option<String>,
    pub sets: Vec<String>,
    pub allow_unfit: bool,
    pub signature: Option<PathBuf>,
    pub keys: Vec<PathBuf>,
    pub identity: String,
}

impl LocalRequest {
    #[must_use]
    pub fn app(
        dir: impl Into<PathBuf>,
        manifest: impl Into<PathBuf>,
        release: impl Into<PathBuf>,
    ) -> Self {
        Self {
            dir: dir.into(),
            manifest: manifest.into(),
            release: release.into(),
            profile: None,
            sets: Vec::new(),
            allow_unfit: false,
            signature: None,
            keys: Vec::new(),
            identity: "releases@getmarula.com".to_string(),
        }
    }
}

/// Verifies the release document's detached signature.
///
/// The pinned release key is the trust root when no key file is named, per
/// ADR 0039; an `allowed_signers` beside the install overrides it. A local
/// manifest with no signature is refused for an apply, never guessed at.
pub fn verify_local(request: &LocalRequest) -> Result<(String, bool), String> {
    let text = std::fs::read_to_string(&request.manifest).map_err(|error| {
        format!(
            "reading the manifest at {}: {error}",
            request.manifest.display()
        )
    })?;
    let signature = request
        .signature
        .clone()
        .or_else(|| signature_beside(&request.manifest));
    let Some(signature) = signature else {
        return Ok((text, false));
    };
    let detached = std::fs::read_to_string(&signature)
        .map_err(|error| format!("reading the signature at {}: {error}", signature.display()))?;
    if update::artifact::is_ssh_signature(&detached) {
        let anchor = request.keys.first().cloned().or_else(|| {
            let bundled = request.dir.join("allowed_signers");
            bundled.is_file().then_some(bundled)
        });
        let fetched = update::channel::Fetched {
            manifest: text.clone(),
            signature: detached,
            mldsa_signature: None,
        };
        update::channel::verify(&fetched, anchor.as_deref(), &request.identity)?;
    } else {
        let trusted = request
            .keys
            .iter()
            .map(|path| update::read_public_key(path))
            .collect::<Result<Vec<_>, _>>()
            .map_err(|error| error.to_string())?;
        update::verify_signature(&trusted, text.as_bytes(), &detached)
            .map_err(|error| error.to_string())?;
    }
    Ok((text, true))
}

/// A verified, planned update, built once before anything is written.
pub struct Prepared {
    pub installed: String,
    pub version: String,
    pub profile: String,
    pub compose_file: PathBuf,
    pub target: ComposeTarget,
    pub plan: Plan,
    pub advisories: Vec<update::Advisory>,
}

/// What one update apply did.
pub struct AppliedUpdate {
    pub prepared: Prepared,
    pub backup_dir: PathBuf,
    pub backup_files: usize,
    pub outcome: update::Outcome,
    pub doctor: Option<crate::install::view::DoctorView>,
}

/// Reads the signed document, verifies it, and builds the update plan without
/// writing anything.
pub fn prepare(request: &LocalRequest) -> Result<Prepared, String> {
    let (text, verified) = verify_local(request)?;
    if !verified {
        return Err(format!(
            "{} has no signature, so it is a suggestion, not an instruction. Download \
             release.json.sig beside it, or pass a signed release document.",
            request.manifest.display()
        ));
    }
    let manifest = Manifest::parse(&text).map_err(|error| error.to_string())?;
    let (os, arch) = update::platform();
    let installed = update::installed_version(&request.dir);
    let report = update::check(&manifest, &installed, os, arch);
    if report.availability != update::Availability::Available {
        return Err(format!(
            "nothing to apply: {}.",
            report.sentence().trim_end_matches('.')
        ));
    }
    let release_version = report.latest.clone().ok_or_else(|| {
        "the manifest reports an available update but names no release version".to_string()
    })?;

    let compose_file = request.compose_file_or_release();
    let baseline = record::baseline(&request.dir, deploy::descriptor().core_version);
    if let Some(reason) = baseline.refusal {
        return Err(format!(
            "this directory holds an install this build cannot read: {reason}"
        ));
    }
    let recorded_project = recorded_project(&request.dir)?;
    let profile = match (request.profile.clone(), baseline.profile.clone()) {
        (Some(asked), Some(found)) if asked != found => {
            return Err(format!(
                "the profile {asked} conflicts with {found}, the shape this install records. An \
                 update keeps the shape; change it with reconfigure or a deliberate install \
                 instead."
            ))
        }
        (Some(asked), _) => asked,
        (None, Some(found)) => found,
        (None, None) if baseline.source == Some("adopted") => {
            return Err(format!(
                "{} holds an install this build cannot name: marula.env carries no shape \
                 marker, so split and demo cannot be told apart. Install with a profile named \
                 first.",
                request.dir.display()
            ))
        }
        (None, None) => {
            return Err(format!(
                "{} holds no install to update: there is no install record and no marula.env.",
                request.dir.display()
            ))
        }
    };

    if baseline.images != Some(plan::ImageSource::Registry) {
        return Err(format!(
            "{} does not pull its images from a registry, so there is nothing in {} to pin. \
             A build install updates from a checkout.",
            request.dir.display(),
            request.release.display()
        ));
    }
    if !request
        .release
        .join("deploy")
        .join("docker-compose.yml")
        .is_file()
    {
        return Err(format!(
            "{} holds no deploy/docker-compose.yml, so it is not an unpacked release. Unpack \
             the release archive and point at the directory it made.",
            request.release.display()
        ));
    }

    let mut target = ComposeTarget::new(deploy::descriptor(), compose_file.clone())
        .with_env_file(request.dir.join("marula.env"))
        .with_version(release_version.clone())
        .with_baseline(baseline.clone());
    if let Some(project) = recorded_project {
        target = target.with_project(project);
    }
    let facts = HostFacts::detect(&request.dir);
    let mut selection = Selection::new(profile.clone(), &request.dir);
    baseline.apply_to(&mut selection);
    if selection.images == plan::ImageSource::Registry {
        let bundle = update::release_dir(&request.release, &release_version)
            .map_err(|error| error.to_string())?;
        update::require_signed_digests(&bundle, &manifest.images)
            .map_err(|error| error.to_string())?;
        let required = deploy::descriptor()
            .profiles
            .iter()
            .find(|shipped| shipped.name == profile)
            .map(install::compose::app_services)
            .unwrap_or_default();
        let missing: Vec<&str> = required
            .iter()
            .copied()
            .filter(|service| !bundle.digests.contains_key(*service))
            .collect();
        if !missing.is_empty() {
            return Err(format!(
                "the release does not pin {}. A registry update needs this release's digest for \
                 every image the {} shape starts.",
                missing.join(", "),
                profile
            ));
        }
        selection.image_base = baseline
            .image_base
            .clone()
            .or_else(|| Some(bundle.base.clone()));
        selection.image_digests = bundle.digests.clone();
    }
    for assignment in &request.sets {
        selection
            .set(assignment)
            .map_err(|error| error.to_string())?;
    }
    if plan::owner_password_change(&selection.overrides, &baseline.env) {
        return Err(
            "POSTGRES_PASSWORD is set when the data volume is first initialised, and changing it \
             on an existing install leaves Postgres with the old password. Change the role \
             password in Postgres first, or leave it unchanged."
                .to_string(),
        );
    }
    if plan::secret_changed("MARULA_APP_PASSWORD", &selection.overrides, &baseline.env) {
        return Err(
            "MARULA_APP_PASSWORD is applied to the database role when the stack starts, and a \
             rollback restores the env file but not the role. Rotate it with the procedure in \
             deploy/README.md and leave it unchanged in the update."
                .to_string(),
        );
    }
    selection.allow_unfit = request.allow_unfit;
    let plan = target
        .plan(&facts, &selection)
        .map_err(|error| error.to_string())?;
    Ok(Prepared {
        installed,
        version: release_version,
        profile,
        compose_file,
        target,
        plan,
        advisories: report.advisories.clone(),
    })
}

impl LocalRequest {
    fn compose_file_or_release(&self) -> PathBuf {
        self.release.join("deploy").join("docker-compose.yml")
    }
}

/// The Compose project recorded for this install, refusing a malformed one.
pub(crate) fn recorded_project(dir: &Path) -> Result<Option<String>, String> {
    match record::detect(dir, deploy::descriptor().core_version) {
        record::Detection::Recorded(record) => {
            if !crate::install::compose::valid_project(&record.compose_project) {
                return Err(format!(
                    "install.json records the Compose project {:?}, which Compose does not \
                     accept; an update will not address a project it cannot name. Correct the \
                     record or reinstall.",
                    record.compose_project
                ));
            }
            Ok(Some(record.compose_project))
        }
        _ => Ok(None),
    }
}

/// Applies the plan: backup, apply through the target, doctor, rollback on
/// failure, and record the version inside the rollback-controlled window.
pub fn apply(request: &LocalRequest) -> Result<AppliedUpdate, String> {
    // The shared lifecycle lock covers the backup-to-rollback window, so a
    // reconfigure, repair or second installer cannot commit inside it.
    let _lock =
        crate::install::InstallLock::acquire(&request.dir).map_err(|error| error.to_string())?;
    let prepared = prepare(request)?;
    let backup = update::backup(&request.dir, &prepared.installed, &prepared.plan)
        .map_err(|error| error.to_string())?;
    let session = install::Session::new(request.dir.clone(), prepared.compose_file.clone(), None);
    let profile = prepared.profile.clone();
    let outcome = update::run(&prepared.target, &prepared.plan, &backup, || {
        match session.doctor(&profile) {
            Ok(verdict) if verdict.ok => {}
            Ok(verdict) => {
                return Err(format!(
                    "the doctor reports the install is not healthy after the update ({} checks \
                     failed)",
                    verdict.checks.iter().filter(|check| !check.ok).count()
                ))
            }
            Err(reason) => return Err(reason),
        }
        // A failed version write is a failed update: undo the files rather than
        // leaving the deployment and the version marker disagreeing.
        update::record_version(&request.dir, &prepared.version).map_err(|error| error.to_string())
    });
    let doctor = session.doctor(&prepared.profile).ok();
    Ok(AppliedUpdate {
        backup_dir: backup.dir.clone(),
        backup_files: backup.files().len(),
        prepared,
        outcome,
        doctor,
    })
}

fn steps(plan: &Plan) -> Vec<serde_json::Value> {
    plan.steps
        .iter()
        .enumerate()
        .map(|(index, step)| {
            serde_json::json!({
                "number": index + 1,
                "step": step.headline(),
                "reason": step.reason,
                "source": step.source,
            })
        })
        .collect()
}

/// The review page's data: what an apply would change, without writing.
pub fn plan_view(request: &LocalRequest) -> Result<serde_json::Value, String> {
    let prepared = prepare(request)?;
    Ok(serde_json::json!({
        "schema": "marula.update-apply/1",
        "installed": prepared.installed,
        "version": prepared.version,
        "profile": prepared.profile,
        "advisories": prepared.advisories.iter().map(|advisory| serde_json::json!({
            "id": advisory.id,
            "severity": advisory.severity.word(),
            "summary": advisory.summary,
            "fixed_in": advisory.fixed_in,
        })).collect::<Vec<_>>(),
        "plan": steps(&prepared.plan),
        "changes": steps(&prepared.plan),
        "keeps": [
            "every value in marula.env",
            "the shape and the compose project",
            "the volumes, the backups and the release directory",
        ],
        "manual": prepared.plan.manual.clone(),
        "notes": prepared.plan.notes.clone(),
        "backup": "backups/",
        "applied": [],
        "doctor": [],
        "error": serde_json::Value::Null,
    }))
}

/// The result of applying a local release, as one stable object.
pub fn apply_view(request: &LocalRequest) -> Result<serde_json::Value, String> {
    let applied = apply(request)?;
    let failed = applied.outcome.applied.failed.clone();
    let rolled_back = applied.outcome.rolled_back.clone();
    let error = match (&rolled_back, &applied.outcome.restore_error) {
        (Some(reason), Some(restore)) => serde_json::json!({
            "kind": "failed",
            "message": format!("update rolled back: {reason}; the files could not all be restored: {restore}")
        }),
        (Some(reason), None) => serde_json::json!({
            "kind": "failed",
            "message": format!("update rolled back: {reason}")
        }),
        (None, _) => serde_json::Value::Null,
    };
    let doctor = applied.doctor.as_ref().map_or_else(Vec::new, |view| {
        view.checks
            .iter()
            .map(|check| {
                serde_json::json!({
                    "name": check.name,
                    "ok": check.ok,
                    "detail": check.detail,
                })
            })
            .collect()
    });
    Ok(serde_json::json!({
        "schema": "marula.update-apply/1",
        "installed": applied.prepared.installed,
        "version": applied.prepared.version,
        "profile": applied.prepared.profile,
        "advisories": applied.prepared.advisories.iter().map(|advisory| serde_json::json!({
            "id": advisory.id,
            "severity": advisory.severity.word(),
            "summary": advisory.summary,
            "fixed_in": advisory.fixed_in,
        })).collect::<Vec<_>>(),
        "plan": steps(&applied.prepared.plan),
        "changes": steps(&applied.prepared.plan),
        "keeps": [
            "every value in marula.env",
            "the shape and the compose project",
            "the volumes, the backups and the release directory",
        ],
        "manual": applied.outcome.manual,
        "notes": applied.prepared.plan.notes,
        "backup": applied.backup_dir.display().to_string(),
        "backup_files": applied.backup_files,
        "applied": applied.outcome.applied.done,
        "failed": failed,
        "rolled_back": rolled_back,
        "restored": applied.outcome.restored,
        "restore_error": applied.outcome.restore_error,
        "doctor": doctor,
        "error": error,
    }))
}

/// Turns a library error into the same error object the screens read from a
/// refusal.
#[must_use]
pub fn error_view(message: &str) -> serde_json::Value {
    serde_json::json!({
        "schema": "marula.update-apply/1",
        "installed": "",
        "version": "",
        "profile": "",
        "advisories": [],
        "plan": [],
        "changes": [],
        "keeps": [],
        "manual": [],
        "notes": [],
        "backup": null,
        "applied": [],
        "failed": null,
        "rolled_back": null,
        "restored": [],
        "restore_error": null,
        "doctor": [],
        "error": { "kind": "refused", "message": message },
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_manifest_without_a_signature_is_refused_for_apply() {
        let dir = std::env::temp_dir().join(format!("marula-update-act-{}", uuid::Uuid::now_v7()));
        std::fs::create_dir_all(&dir).expect("scratch");
        let manifest = dir.join("release.json");
        std::fs::write(&manifest, "{}").expect("manifest");
        let request = LocalRequest::app(&dir, &manifest, &dir);
        let (_, verified) = verify_local(&request).expect("readable manifest");
        assert!(!verified);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_recorded_compose_project_is_preserved_and_validated() {
        let dir =
            std::env::temp_dir().join(format!("marula-update-project-{}", uuid::Uuid::now_v7()));
        std::fs::create_dir_all(&dir).expect("scratch");
        let compose = dir.join("docker-compose.yml");
        std::fs::write(&compose, "services: {}\n").expect("compose");
        let mut record = record::InstallRecord::new(
            &dir,
            "split",
            "compose",
            deploy::descriptor().core_version,
            plan::ImageSource::Build,
            crate::install::plan::RestartPolicy::UnlessStopped,
            &compose,
            std::collections::BTreeMap::new(),
        );
        record.compose_project = "staged".to_string();
        std::fs::write(dir.join(record::FILE_NAME), record.to_json().expect("json"))
            .expect("record");
        assert_eq!(recorded_project(&dir), Ok(Some("staged".to_string())));
        record.compose_project = "bad project!".to_string();
        std::fs::write(dir.join(record::FILE_NAME), record.to_json().expect("json"))
            .expect("record");
        let error = recorded_project(&dir).expect_err("invalid project");
        assert!(error.contains("bad project!"), "{error}");
        let _ = std::fs::remove_dir_all(&dir);
    }
}
