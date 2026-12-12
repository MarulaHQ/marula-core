//! The signed update manifest, and what "a security update" means
//! (Wave 60 lane W60-5).
//!
//! Purpose: one file the release publishes and both `install` and `update`
//! read. It is signed, so an update is an instruction from the project rather
//! than from whatever answered the connection, and it carries advisories, so
//! `--check` can say "a security update is available" and quote the reason.
//!
//! Two shapes are accepted, and they are the same document at two stages:
//!
//! - the release-set `release.json` the pipeline writes (`schema:
//!   "marula.release/1"`): one version, one asset per platform with its archive
//!   URL and checksum, plus `channel`, `advisories` and `revoked_below`,
//! - the channel form (`schema_version: 1`) a publisher can assemble from
//!   several releases.
//!
//! The release document is the one the pipeline signs, so it is the one an
//! operator passes to `--manifest`. The converter below turns it into the same
//! [`Manifest`] the channel form parses, which is why `--check` reports its
//! advisories instead of refusing the file.
//!
//! Non-purpose: it does not download anything and it does not decide whether to
//! install. The verifier in [`crate::update::artifact`] checks the bytes, and
//! the caller decides.

use std::cmp::Ordering;
use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};

use crate::update::UpdateError;

/// The only manifest shape this build understands. A newer schema is refused
/// rather than half-read: a manifest that says something this binary cannot
/// parse is not a document to guess at.
pub const SCHEMA_VERSION: u32 = 1;

/// The release document's schema, as `scripts/release/assemble.mjs` writes it.
pub const RELEASE_SCHEMA: &str = "marula.release/1";

/// The channel a release belongs to when its document does not say.
const DEFAULT_CHANNEL: &str = "stable";

#[derive(Debug, Clone, Deserialize)]
pub struct Manifest {
    pub schema_version: u32,
    pub channel: String,
    /// Every published release. Newest first is the convention; the code sorts.
    pub releases: Vec<Release>,
    #[serde(default)]
    pub advisories: Vec<Advisory>,
    /// A version below this must not run an update, and should not keep running
    /// at all.
    #[serde(default)]
    pub revoked_below: Option<String>,
    /// The published images, as `<registry>/<image>@sha256:<hex>` per service.
    ///
    /// An update applies these digests, not the ones a local file claims: the
    /// document is what the release signed, and an unpacked directory that
    /// disagrees with it is refused.
    #[serde(default)]
    pub images: BTreeMap<String, String>,
}

/// Enough of either shape to choose the parser, and nothing else.
#[derive(Deserialize)]
struct Shape {
    #[serde(default)]
    schema: Option<String>,
}

/// The release-set document `scripts/release/assemble.mjs --manifest` writes.
#[derive(Deserialize)]
struct ReleaseDocument {
    version: String,
    #[serde(default)]
    channel: Option<String>,
    #[serde(default)]
    advisories: Vec<Advisory>,
    #[serde(default)]
    revoked_below: Option<String>,
    #[serde(default)]
    images: BTreeMap<String, String>,
    #[serde(default)]
    assets: BTreeMap<String, Asset>,
    /// A bundle's own document names one platform and no archive; it is read
    /// here only so the refusal can say which file the operator has.
    #[serde(default)]
    os: Option<String>,
    #[serde(default)]
    arch: Option<String>,
}

#[derive(Deserialize)]
struct Asset {
    archive: String,
    #[serde(default)]
    url: Option<String>,
    #[serde(default)]
    sha256: Option<String>,
    #[serde(default)]
    published: Option<String>,
}

#[derive(Debug, Clone, Deserialize)]
pub struct Release {
    pub version: String,
    pub os: String,
    pub arch: String,
    pub url: String,
    /// Lowercase hex SHA-256 of the artifact.
    pub sha256: String,
    #[serde(default)]
    pub published: Option<String>,
}

/// An advisory travels the same channel as a release. Severity is what makes
/// `--check` say the honest sentence.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub struct Advisory {
    pub id: String,
    pub severity: Severity,
    pub summary: String,
    /// Versions this advisory applies to. Empty means every release before
    /// `fixed_in`.
    #[serde(default)]
    pub affects: Vec<String>,
    pub fixed_in: String,
}

/// Least to most urgent: the ordering is what `max` picks.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Severity {
    Normal,
    High,
    Security,
}

impl Severity {
    #[must_use]
    pub fn word(self) -> &'static str {
        match self {
            Severity::Normal => "normal",
            Severity::High => "high",
            Severity::Security => "security",
        }
    }
}

impl Manifest {
    /// Parses a manifest that has already had its signature checked.
    ///
    /// The shape is chosen by the document, not by the caller: a file with
    /// `schema: "marula.release/1"` is the release the pipeline signed, and one
    /// with `schema_version` is a channel listing several releases.
    pub fn parse(text: &str) -> Result<Self, UpdateError> {
        let shape: Shape =
            serde_json::from_str(text).map_err(|error| UpdateError::Manifest(error.to_string()))?;
        if let Some(schema) = shape.schema {
            return Self::from_release_document(text, &schema);
        }
        let manifest: Manifest =
            serde_json::from_str(text).map_err(|error| UpdateError::Manifest(error.to_string()))?;
        if manifest.schema_version != SCHEMA_VERSION {
            return Err(UpdateError::Schema {
                found: manifest.schema_version,
                understood: SCHEMA_VERSION,
            });
        }
        if manifest.releases.is_empty() {
            return Err(UpdateError::Manifest(
                "the manifest describes no releases".to_string(),
            ));
        }
        Ok(manifest)
    }

    /// Reads the release document `assemble.mjs` writes as the same [`Manifest`]
    /// the channel form produces.
    ///
    /// The version and the per-platform assets are the two facts an update
    /// needs; `channel`, `advisories` and `revoked_below` travel with the
    /// release that publishes them, so `--check` can quote them. An asset
    /// without a download URL or a checksum is refused rather than offered: a
    /// release the operator cannot fetch or verify is not an available update.
    fn from_release_document(text: &str, schema: &str) -> Result<Self, UpdateError> {
        if schema != RELEASE_SCHEMA {
            return Err(UpdateError::Manifest(format!(
                "this file says schema {schema:?}, and this build reads {RELEASE_SCHEMA:?} or a \
                 channel manifest with schema_version {SCHEMA_VERSION}"
            )));
        }
        let document: ReleaseDocument =
            serde_json::from_str(text).map_err(|error| UpdateError::Manifest(error.to_string()))?;
        if document.version.trim().is_empty() {
            return Err(UpdateError::Manifest(
                "the release document names no version".to_string(),
            ));
        }
        if document.assets.is_empty() {
            return Err(UpdateError::Manifest(format!(
                "this release.json describes the {} bundle in this directory and names no archive, \
                 so it cannot say where a newer release is. Pass the release.json published beside \
                 the release archives.",
                match (&document.os, &document.arch) {
                    (Some(os), Some(arch)) => format!("{os}-{arch}"),
                    _ => "platform".to_string(),
                }
            )));
        }

        let mut releases = Vec::with_capacity(document.assets.len());
        for (platform, asset) in document.assets {
            let (os, arch) = platform.split_once('-').ok_or_else(|| {
                UpdateError::Manifest(format!(
                    "the release document names the asset {platform:?}, and a platform is \
                     `<os>-<arch>`"
                ))
            })?;
            let url = asset.url.ok_or_else(|| {
                UpdateError::Manifest(format!(
                    "the release document names no download URL for {platform}, so this update \
                     cannot offer the {} archive. Re-publish with the release assembler.",
                    asset.archive
                ))
            })?;
            let parsed = url::Url::parse(&url).map_err(|error| {
                UpdateError::Manifest(format!(
                    "the release document names {url:?} for {platform}, which is not an absolute \
                     http(s) address an operator can download from: {error}"
                ))
            })?;
            if !matches!(parsed.scheme(), "http" | "https")
                || parsed.host_str().is_none_or(str::is_empty)
            {
                return Err(UpdateError::Manifest(format!(
                    "the release document names {url:?} for {platform}, which has no host to \
                     download from. A release asset needs an absolute http(s) address."
                )));
            }
            let sha256 = asset.sha256.ok_or_else(|| {
                UpdateError::Manifest(format!(
                    "the release document names no checksum for {platform}, so the {} archive \
                     cannot be verified after download. Re-publish with the release assembler.",
                    asset.archive
                ))
            })?;
            if sha256.len() != 64 || !sha256.chars().all(|c| c.is_ascii_hexdigit()) {
                return Err(UpdateError::Manifest(format!(
                    "the release document names {sha256:?} for {platform}, which is not a sha256 \
                     digest"
                )));
            }
            releases.push(Release {
                version: document.version.trim().to_string(),
                os: os.to_string(),
                arch: arch.to_string(),
                url,
                sha256: sha256.to_ascii_lowercase(),
                published: asset.published,
            });
        }

        Ok(Self {
            schema_version: SCHEMA_VERSION,
            channel: document
                .channel
                .map(|channel| channel.trim().to_string())
                .filter(|channel| !channel.is_empty())
                .unwrap_or_else(|| DEFAULT_CHANNEL.to_string()),
            releases,
            advisories: document.advisories,
            revoked_below: document.revoked_below,
            images: document.images,
        })
    }

    /// The newest release for one platform, by the version comparator below.
    #[must_use]
    pub fn latest_for(&self, os: &str, arch: &str) -> Option<&Release> {
        self.releases
            .iter()
            .filter(|release| release.os == os && release.arch == arch)
            .max_by(|left, right| compare_versions(&left.version, &right.version))
    }

    /// Advisories that apply to `installed` and are fixed by `fixed_in`.
    #[must_use]
    pub fn advisories_for(&self, installed: &str) -> Vec<&Advisory> {
        self.advisories
            .iter()
            .filter(|advisory| {
                if compare_versions(&advisory.fixed_in, installed) != Ordering::Greater {
                    return false;
                }
                advisory.affects.is_empty()
                    || advisory
                        .affects
                        .iter()
                        .any(|version| compare_versions(version, installed) == Ordering::Equal)
            })
            .collect()
    }

    /// The most urgent severity among the advisories that apply.
    #[must_use]
    pub fn worst_severity(&self, installed: &str) -> Option<Severity> {
        self.advisories_for(installed)
            .into_iter()
            .map(|advisory| advisory.severity)
            .max()
    }
}

/// Compares two dotted versions numerically.
///
/// Purpose: `0.10.0` is newer than `0.9.0`, which a string comparison gets
/// backwards, and a pre-release suffix (`-rc.1`) sorts before the release it
/// previews.
///
/// Non-purpose: it is not semver's full grammar. This project ships `0.x`
/// releases with numeric components; a build metadatum is ignored, and a
/// component that is not a number is compared as text so an unexpected tag still
/// orders consistently instead of panicking.
#[must_use]
pub fn compare_versions(left: &str, right: &str) -> Ordering {
    let (left_core, left_pre) = split_prerelease(left);
    let (right_core, right_pre) = split_prerelease(right);

    let mut left_parts = left_core.split('.');
    let mut right_parts = right_core.split('.');
    loop {
        match (left_parts.next(), right_parts.next()) {
            (None, None) => break,
            (Some(_), None) => return Ordering::Greater,
            (None, Some(_)) => return Ordering::Less,
            (Some(left), Some(right)) => {
                let ordering = match (left.parse::<u64>(), right.parse::<u64>()) {
                    (Ok(left), Ok(right)) => left.cmp(&right),
                    _ => left.cmp(right),
                };
                if ordering != Ordering::Equal {
                    return ordering;
                }
            }
        }
    }

    // A release outranks its own pre-release.
    match (left_pre, right_pre) {
        (None, None) => Ordering::Equal,
        (None, Some(_)) => Ordering::Greater,
        (Some(_), None) => Ordering::Less,
        (Some(left), Some(right)) => left.cmp(right),
    }
}

fn split_prerelease(version: &str) -> (&str, Option<&str>) {
    let version = version.split('+').next().unwrap_or(version);
    match version.split_once('-') {
        Some((core, pre)) => (core, Some(pre)),
        None => (version, None),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn manifest() -> Manifest {
        Manifest::parse(
            r#"{
              "schema_version": 1,
              "channel": "stable",
              "releases": [
                {"version":"0.9.0","os":"macos","arch":"arm64","url":"https://x/0.9.0","sha256":"aa"},
                {"version":"0.10.0","os":"macos","arch":"arm64","url":"https://x/0.10.0","sha256":"bb"},
                {"version":"0.10.0","os":"linux","arch":"x64","url":"https://x/0.10.0-l","sha256":"cc"}
              ],
              "advisories": [
                {"id":"M-1","severity":"security","summary":"token leak in the worker","affects":["0.9.0"],"fixed_in":"0.10.0"},
                {"id":"M-2","severity":"high","summary":"slow sweep","affects":[],"fixed_in":"0.10.0"}
              ]
            }"#,
        )
        .expect("a manifest")
    }

    #[test]
    fn a_dotted_version_compares_numerically() {
        assert_eq!(compare_versions("0.10.0", "0.9.0"), Ordering::Greater);
        assert_eq!(compare_versions("1.0.0", "1.0.0"), Ordering::Equal);
        assert_eq!(compare_versions("1.0.0-rc.1", "1.0.0"), Ordering::Less);
        assert_eq!(compare_versions("0.3.1", "0.3.1+build.7"), Ordering::Equal);
    }

    #[test]
    fn the_latest_release_is_found_per_platform() {
        let manifest = manifest();
        assert_eq!(
            manifest
                .latest_for("macos", "arm64")
                .map(|r| r.version.as_str()),
            Some("0.10.0")
        );
        assert_eq!(
            manifest
                .latest_for("linux", "x64")
                .map(|r| r.version.as_str()),
            Some("0.10.0")
        );
        assert!(manifest.latest_for("windows", "x64").is_none());
    }

    #[test]
    fn a_security_advisory_outranks_a_high_one() {
        let manifest = manifest();
        assert_eq!(manifest.worst_severity("0.9.0"), Some(Severity::Security));
    }

    #[test]
    fn an_advisory_the_installed_version_is_past_does_not_apply() {
        let manifest = manifest();
        assert!(manifest.advisories_for("0.10.0").is_empty());
        assert!(manifest.worst_severity("0.10.0").is_none());
    }

    #[test]
    fn a_manifest_from_a_newer_schema_is_refused_rather_than_half_read() {
        let refused = Manifest::parse(r#"{"schema_version":9,"channel":"stable","releases":[]}"#);
        assert!(matches!(refused, Err(UpdateError::Schema { found: 9, .. })));
    }

    #[test]
    fn a_manifest_with_no_releases_is_refused() {
        let refused = Manifest::parse(r#"{"schema_version":1,"channel":"stable","releases":[]}"#);
        assert!(refused.is_err());
    }

    /// The release-set document the pipeline writes is the one the operator
    /// passes to `--manifest`. The fixture is that document, produced by
    /// `scripts/release/assemble.mjs` (see `tests/fixtures/README.md`).
    const FIXTURE: &str = include_str!(concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/tests/fixtures/release.json"
    ));

    #[test]
    fn the_release_document_the_pipeline_writes_is_a_manifest() {
        let manifest = Manifest::parse(FIXTURE).expect("the pipeline's document");
        assert_eq!(manifest.schema_version, SCHEMA_VERSION);
        assert_eq!(manifest.channel, "stable");
        assert_eq!(manifest.revoked_below.as_deref(), Some("0.3.0"));
        assert_eq!(manifest.advisories.len(), 1);
        assert_eq!(manifest.advisories[0].id, "M-1");
        assert_eq!(manifest.images.len(), 4);
        assert_eq!(
            manifest.images["core-api"],
            "ghcr.io/marulahq/marula-core-api@sha256:1111111111111111111111111111111111111111111111111111111111111111"
        );

        let latest = manifest
            .latest_for("linux", "x64")
            .expect("the linux archive");
        assert_eq!(latest.version, "0.4.0");
        assert_eq!(
            latest.url,
            "https://github.com/MarulaHQ/marula-core/releases/download/v0.4.0/marula-0.4.0-linux-x64.tar.gz"
        );
        assert_eq!(latest.sha256.len(), 64);
        assert!(manifest.latest_for("macos", "arm64").is_some());
    }

    /// The release document publishes where each archive lives and what it
    /// hashes to. Without either, `--check` would offer an update the operator
    /// cannot fetch or verify, so the document is refused instead.
    #[test]
    fn a_release_document_without_an_address_or_checksum_is_refused() {
        let mut value: serde_json::Value =
            serde_json::from_str(FIXTURE).expect("the fixture parses as JSON");
        let asset = value["assets"]["linux-x64"]
            .as_object_mut()
            .expect("the linux asset");
        asset.remove("url");
        let refused = Manifest::parse(&value.to_string()).expect_err("no address");
        assert!(refused.to_string().contains("download URL"), "{refused}");

        let mut value: serde_json::Value =
            serde_json::from_str(FIXTURE).expect("the fixture parses as JSON");
        let asset = value["assets"]["linux-x64"]
            .as_object_mut()
            .expect("the linux asset");
        asset.remove("sha256");
        let refused = Manifest::parse(&value.to_string()).expect_err("no checksum");
        assert!(refused.to_string().contains("checksum"), "{refused}");

        let mut value: serde_json::Value =
            serde_json::from_str(FIXTURE).expect("the fixture parses as JSON");
        value["assets"]["linux-x64"]["sha256"] = serde_json::json!("not-a-digest");
        let refused = Manifest::parse(&value.to_string()).expect_err("not a digest");
        assert!(refused.to_string().contains("sha256 digest"), "{refused}");

        // A URL an operator cannot address is not a download, and a mirror that
        // resolves the archive to a bare path would publish one.
        let mut value: serde_json::Value =
            serde_json::from_str(FIXTURE).expect("the fixture parses as JSON");
        value["assets"]["linux-x64"]["url"] = serde_json::json!("marula-0.4.0-linux-x64.tar.gz");
        let refused = Manifest::parse(&value.to_string()).expect_err("a relative address");
        assert!(refused.to_string().contains("absolute"), "{refused}");

        // A scheme with no host is not an address either.
        let mut value: serde_json::Value =
            serde_json::from_str(FIXTURE).expect("the fixture parses as JSON");
        value["assets"]["linux-x64"]["url"] = serde_json::json!("https://");
        let refused = Manifest::parse(&value.to_string()).expect_err("no host");
        assert!(refused.to_string().contains("host"), "{refused}");
    }

    /// A bundle's own `release.json` names one platform's images and no
    /// archive. Pointing `--manifest` at it is a common mistake, so the refusal
    /// names the file the operator needs instead.
    #[test]
    fn a_bundle_release_json_says_which_document_to_pass_instead() {
        let refused = Manifest::parse(
            r#"{"schema":"marula.release/1","version":"0.4.0","os":"linux","arch":"x64","assets":{}}"#,
        )
        .expect_err("a bundle document names no archive");
        let text = refused.to_string();
        assert!(text.contains("linux-x64"), "{text}");
        assert!(
            text.contains("published beside the release archives"),
            "{text}"
        );
    }

    #[test]
    fn a_release_document_from_an_unknown_schema_is_refused() {
        let refused =
            Manifest::parse(r#"{"schema":"marula.release/9","version":"0.4.0","assets":{}}"#)
                .expect_err("a newer document shape is not guessed at");
        assert!(
            refused.to_string().contains("marula.release/9"),
            "{refused}"
        );
    }
}
