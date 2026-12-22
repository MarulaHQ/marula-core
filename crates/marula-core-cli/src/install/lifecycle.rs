//! What the installer app's lifecycle home and update screen read.
//!
//! Purpose: one engine call behind the **Check for updates** action, so the
//! window and `marula update --check --channel` read the same signed document
//! through the same verifier. The app never checks on its own schedule: the
//! call happens when a person presses the button, and it installs nothing.
//!
//! Non-purpose: it does not download an archive, unpack a release or apply an
//! update. Applying needs an unpacked `--release` directory that a person
//! inspected, which is the CLI's contract, not a button that fetches an opaque
//! bundle.

use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use crate::update::{self, act as update_act, channel, Availability, Severity};

use super::{reconfigure, removal, repair};

/// One advisory, as the screen names it.
#[derive(Debug, Clone, Serialize)]
pub struct AdvisoryView {
    pub id: String,
    /// `normal`, `high` or `security`.
    pub severity: &'static str,
    pub summary: String,
    pub fixed_in: String,
}

/// The answer to an explicit check.
#[derive(Debug, Clone, Serialize)]
pub struct UpdateCheckView {
    pub installed: String,
    /// `current`, `available` or `none`.
    pub availability: &'static str,
    pub latest: Option<String>,
    /// `normal`, `high` or `security`, when a release is available.
    pub severity: Option<&'static str>,
    pub revoke: bool,
    pub advisories: Vec<AdvisoryView>,
    /// The same sentence the CLI prints.
    pub sentence: String,
    /// Why the check could not answer. Set instead of a sentence.
    pub error: Option<String>,
}

/// Fetches the channel and reports what it says. The caller prints the result.
pub async fn check_update(dir: &Path) -> UpdateCheckView {
    let (os, arch) = update::platform();
    let installed = update::installed_version(dir);
    let request = channel::Request {
        channel: "stable".to_string(),
        os: os.to_string(),
        arch: arch.to_string(),
        installed: installed.clone(),
        base: channel::DEFAULT_BASE.to_string(),
    };
    let fetched = match channel::fetch(&request).await {
        Ok(Some(fetched)) => fetched,
        Ok(None) => {
            return UpdateCheckView {
                installed: installed.clone(),
                availability: "none",
                latest: None,
                severity: None,
                revoke: false,
                advisories: Vec::new(),
                sentence: format!(
                    "no release is published on the stable channel for {os}-{arch} yet."
                ),
                error: None,
            }
        }
        Err(error) => {
            return UpdateCheckView {
                installed,
                availability: "none",
                latest: None,
                severity: None,
                revoke: false,
                advisories: Vec::new(),
                sentence: String::new(),
                error: Some(error),
            }
        }
    };
    if let Err(error) = channel::verify(&fetched, None, "releases@getmarula.com") {
        return UpdateCheckView {
            installed,
            availability: "none",
            latest: None,
            severity: None,
            revoke: false,
            advisories: Vec::new(),
            sentence: String::new(),
            error: Some(error),
        };
    }
    let manifest = match update::Manifest::parse(&fetched.manifest) {
        Ok(manifest) => manifest,
        Err(error) => {
            return UpdateCheckView {
                installed,
                availability: "none",
                latest: None,
                severity: None,
                revoke: false,
                advisories: Vec::new(),
                sentence: String::new(),
                error: Some(error.to_string()),
            }
        }
    };
    let report = update::check(&manifest, &installed, os, arch);
    let sentence = report.sentence();
    UpdateCheckView {
        installed,
        availability: match report.availability {
            Availability::UpToDate => "current",
            Availability::Available => "available",
            Availability::NoRelease => "none",
        },
        latest: report.latest,
        severity: report.severity.map(severity_word),
        revoke: report.revoked,
        advisories: report
            .advisories
            .iter()
            .map(|advisory| AdvisoryView {
                id: advisory.id.clone(),
                severity: severity_word(advisory.severity),
                summary: advisory.summary.clone(),
                fixed_in: advisory.fixed_in.clone(),
            })
            .collect(),
        sentence,
        error: None,
    }
}

/// What the Repair screen asks for. A plan and an apply share the shape; the
/// host decides whether the call writes.
#[derive(Debug, Clone, Default, Deserialize)]
pub struct RepairActRequest {
    /// Restore owned files from this backup directory. The only way repair
    /// overwrites drift, and a person confirms it in the screen first.
    #[serde(default)]
    pub restore_from: Option<String>,
    /// Report the host floors as waived instead of failing on them.
    #[serde(default)]
    pub allow_unfit: bool,
}

/// What the Configure screen sends: the changed values and, optionally, the
/// shape to move to.
#[derive(Debug, Clone, Default, Deserialize)]
pub struct ReconfigureActRequest {
    #[serde(default)]
    pub sets: Vec<String>,
    #[serde(default)]
    pub profile: Option<String>,
    #[serde(default)]
    pub allow_unfit: bool,
}

/// What the Remove screen sends. `confirm` is the typed directory name or
/// `delete`; the engine refuses a purge without a matching one.
#[derive(Debug, Clone, Default, Deserialize)]
pub struct UninstallActRequest {
    #[serde(default)]
    pub purge: bool,
    #[serde(default)]
    pub remove_images: bool,
    #[serde(default)]
    pub confirm: Option<String>,
    #[serde(default)]
    pub no_backup: bool,
}

/// What the Update screen sends when a person points it at a signed release
/// document and the unpacked release directory.
#[derive(Debug, Clone, Default, Deserialize)]
pub struct UpdateActRequest {
    pub manifest: String,
    pub release: String,
    #[serde(default)]
    pub profile: Option<String>,
}

/// Runs repair as a plan or an apply and returns the same object the terminal
/// prints with `--json`.
pub fn repair_request(dir: &Path, request: &RepairActRequest, apply: bool) -> serde_json::Value {
    let restore = request.restore_from.as_ref().map(PathBuf::from);
    let repair = repair::Request {
        apply,
        plan_only: false,
        json: true,
        restore_files: restore.is_some(),
        from: restore,
        // The screen asks for confirmation before it submits a restore; the
        // engine still refuses an unconfirmed restore from any other caller.
        yes: apply,
        no_input: true,
        allow_unfit: request.allow_unfit,
        output: super::grammar::Output::default(),
    };
    repair::execute(dir, &repair).json_value()
}

/// Runs reconfigure as a plan (the reviewed diff) or an apply.
pub fn reconfigure_request(
    dir: &Path,
    request: &ReconfigureActRequest,
    apply: bool,
) -> serde_json::Value {
    let reconfigure = reconfigure::Request {
        apply,
        plan_only: false,
        json: true,
        sets: request.sets.clone(),
        profile: request.profile.clone(),
        allow_unfit: request.allow_unfit,
        output: super::grammar::Output::default(),
    };
    reconfigure::execute(dir, &reconfigure).json_value()
}

/// Runs uninstall as a ledger preview or an applied removal.
pub fn uninstall_request(
    dir: &Path,
    request: &UninstallActRequest,
    apply: bool,
) -> serde_json::Value {
    let uninstall = removal::Request {
        apply,
        plan_only: false,
        json: true,
        purge: request.purge,
        remove_images: request.remove_images,
        yes: false,
        confirm: request.confirm.clone(),
        no_input: true,
        no_backup: request.no_backup,
        receipt: None,
        output: super::grammar::Output::default(),
    };
    let mut seam = removal::ProcessSeam;
    removal::execute(dir, &uninstall, &mut seam).json_value()
}

fn local_update(dir: &Path, request: &UpdateActRequest) -> update_act::LocalRequest {
    let mut local = update_act::LocalRequest::app(
        dir,
        PathBuf::from(&request.manifest),
        PathBuf::from(&request.release),
    );
    local.profile = request.profile.clone();
    local
}

/// The update review: what applying these paths would change, without writing.
#[must_use]
pub fn update_plan_request(dir: &Path, request: &UpdateActRequest) -> serde_json::Value {
    let local = local_update(dir, request);
    update_act::plan_view(&local).unwrap_or_else(|error| update_act::error_view(&error))
}

/// Applies a signed local release from the unpacked directory.
#[must_use]
pub fn update_apply_request(dir: &Path, request: &UpdateActRequest) -> serde_json::Value {
    let local = local_update(dir, request);
    update_act::apply_view(&local).unwrap_or_else(|error| update_act::error_view(&error))
}

fn severity_word(severity: Severity) -> &'static str {
    severity.word()
}

/// A stable digest of a reviewed plan, used by the Session to reject an apply
/// whose inputs no longer produce the plan the operator saw.
///
/// Purge plans name a fresh timestamped backup leaf each time they are built,
/// so that one path is normalised before hashing; every other field, including
/// the presence of a backup and the resource list, stays part of the digest.
pub(crate) fn plan_fingerprint(view: &serde_json::Value) -> String {
    let mut copy = view.clone();
    if let Some(backup) = copy
        .get("backup")
        .and_then(serde_json::Value::as_str)
        .map(str::to_string)
    {
        if let Some(object) = copy.as_object_mut() {
            object.insert(
                "backup".to_string(),
                serde_json::Value::String("<backup>".to_string()),
            );
        }
        let text = copy.to_string().replace(&backup, "<backup>");
        return super::record::sha256_hex(text.as_bytes());
    }
    super::record::sha256_hex(copy.to_string().as_bytes())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn severity_words_match_the_descriptor() {
        assert_eq!(severity_word(Severity::Normal), "normal");
        assert_eq!(severity_word(Severity::High), "high");
        assert_eq!(severity_word(Severity::Security), "security");
    }

    #[test]
    fn a_plan_fingerprint_normalises_only_the_backup_path() {
        let first = serde_json::json!({
            "reach": "purge",
            "backup": "/srv/marula/backups/uninstall-20261221T120000Z",
            "plan": [{"action": "create /srv/marula/backups/uninstall-20261221T120000Z"}],
        });
        let second = serde_json::json!({
            "reach": "purge",
            "backup": "/srv/marula/backups/uninstall-20261221T120001Z",
            "plan": [{"action": "create /srv/marula/backups/uninstall-20261221T120001Z"}],
        });
        assert_eq!(plan_fingerprint(&first), plan_fingerprint(&second));
        let changed = serde_json::json!({
            "reach": "purge",
            "backup": "/srv/marula/backups/uninstall-20261221T120000Z",
            "plan": [{"action": "dump"}],
        });
        assert_ne!(plan_fingerprint(&first), plan_fingerprint(&changed));
    }
}
