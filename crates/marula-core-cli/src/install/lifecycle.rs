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

use std::path::Path;

use serde::Serialize;

use crate::update::{self, channel, Availability, Severity};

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

fn severity_word(severity: Severity) -> &'static str {
    severity.word()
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
}
