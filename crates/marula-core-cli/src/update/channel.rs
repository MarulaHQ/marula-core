//! The update channel a check may read (lifecycle issue #281).
//!
//! Purpose: turn an explicit "check for updates" into one HTTPS GET for a
//! signed release document, so an operator does not hand-copy a manifest and a
//! signature from a release page. Nothing here runs at start-up and nothing
//! here installs: the caller prints the answer and waits for a person.
//!
//! The request carries the platform and the installed version and nothing
//! else. It has no install id, no hostname, no username and no telemetry, which
//! is what makes an explicit check different from the background call ADR 0027
//! rules out.
//!
//! The reply is one JSON envelope:
//!
//! ```json
//! {
//!   "schema": "marula.channel/1",
//!   "manifest": "<the release.json bytes, as text>",
//!   "signature": "<the OpenSSH signature over those bytes>"
//! }
//! ```
//!
//! `204` means the channel has nothing new. A body that is not this envelope
//! is refused rather than guessed at, and the signature is verified over the
//! exact `manifest` bytes before anything parses them.

use std::path::Path;

use serde::Deserialize;

use super::artifact;

/// The host that serves the installer channel.
///
/// It is the same deployment the desktop updater uses (`updates.getmarula.com`,
/// ADR 0028 §5); the installer route is a path on it rather than a second
/// service. The path carries the channel, the platform and the installed
/// version, so the server can answer `204` without the client describing
/// itself beyond what the request already says.
pub const DEFAULT_BASE: &str = "https://updates.getmarula.com/installer";

/// The only envelope this build understands.
const CHANNEL_SCHEMA: &str = "marula.channel/1";

/// What a check needs from the operator.
#[derive(Debug, Clone)]
pub struct Request {
    pub channel: String,
    pub os: String,
    pub arch: String,
    pub installed: String,
    /// Overrides [`DEFAULT_BASE`]. A test or an air-gapped mirror names its own.
    pub base: String,
}

/// The signed document a channel answered with.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Fetched {
    pub manifest: String,
    pub signature: String,
    /// Optional second, post-quantum signature over the same manifest bytes.
    pub mldsa_signature: Option<String>,
}

/// The URL a check reads.
///
/// The platform and the installed version are query parameters, not a body, so
/// the request stays a `GET` that any cache or proxy can answer and the server
/// can reject a malformed one without reading it.
#[must_use]
pub fn endpoint(request: &Request) -> String {
    let base = request.base.trim_end_matches('/');
    format!(
        "{}/{}?platform={}-{}&version={}",
        base, request.channel, request.os, request.arch, request.installed
    )
}

/// Fetches the channel document. `Ok(None)` is a `204`: nothing published.
pub async fn fetch(request: &Request) -> Result<Option<Fetched>, String> {
    // The channel is a path segment, so it is a closed vocabulary rather than
    // free text: a `?` or `/` here would address a different document.
    if request.channel.is_empty()
        || !request
            .channel
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '-')
    {
        return Err(format!(
            "channel {:?} is not a channel name. Use letters, digits and hyphens, such as stable.",
            request.channel
        ));
    }
    let url = endpoint(request);
    let client = reqwest::Client::builder()
        .redirect(reqwest::redirect::Policy::limited(3))
        .build()
        .map_err(|error| format!("could not build the update client: {error}"))?;
    let response = client
        .get(&url)
        // The Accept header says what this reads. No User-Agent is set, because
        // a default one would be one more fact about the machine.
        .header(reqwest::header::ACCEPT, "application/json")
        .send()
        .await
        .map_err(|error| format!("could not reach {url}: {error}"))?;
    match response.status().as_u16() {
        204 => return Ok(None),
        200 => {}
        status => {
            return Err(format!(
                "{url} answered {status}. Nothing was read; try again later, or pass --manifest \
                 with a release document you downloaded."
            ))
        }
    }
    let body = response
        .text()
        .await
        .map_err(|error| format!("could not read the answer from {url}: {error}"))?;
    parse(&body).map(Some)
}

/// Reads the envelope. Kept separate so a fixture needs no socket.
pub fn parse(body: &str) -> Result<Fetched, String> {
    #[derive(Deserialize)]
    struct Envelope {
        schema: Option<String>,
        manifest: Option<String>,
        signature: Option<String>,
        mldsa_signature: Option<String>,
    }
    let envelope: Envelope = serde_json::from_str(body).map_err(|error| {
        format!(
            "the channel answer is not JSON ({error}). Nothing was read; pass --manifest instead."
        )
    })?;
    if envelope.schema.as_deref() != Some(CHANNEL_SCHEMA) {
        return Err(format!(
            "the channel answer names schema {}, and this build understands {CHANNEL_SCHEMA}",
            envelope.schema.as_deref().unwrap_or("none")
        ));
    }
    let manifest = envelope
        .manifest
        .filter(|text| !text.trim().is_empty())
        .ok_or_else(|| "the channel answer carries no manifest".to_string())?;
    let signature = envelope
        .signature
        .filter(|text| !text.trim().is_empty())
        .ok_or_else(|| "the channel answer carries no signature".to_string())?;
    let mldsa_signature = match envelope.mldsa_signature {
        None => None,
        Some(text) if text.trim().is_empty() => {
            return Err("the channel answer carries an empty ML-DSA-65 signature".to_string())
        }
        Some(text) => Some(text),
    };
    Ok(Fetched {
        manifest,
        signature,
        mldsa_signature,
    })
}

/// The release key the project ships in this binary.
///
/// It is the same committed `release-keys/allowed_signers` the release job
/// verifies its own signatures against, compiled in so a check needs no file
/// beside it. A key changed by a pull request is visible in that diff; a key
/// fetched from the host being checked would not be a trust root at all.
pub const PINNED_ALLOWED_SIGNERS: &str = include_str!("../../../../release-keys/allowed_signers");

/// Verifies the envelope's signature over its own manifest bytes.
///
/// The signature and, when the anchor is the pinned text, the allowed-signers
/// file are written to a private temporary directory so `ssh-keygen` reads the
/// same bytes the verifier checked; the manifest is verified from the string,
/// not from a file on disk, because that is what the envelope carried.
pub fn verify(
    fetched: &Fetched,
    allowed_signers: Option<&Path>,
    identity: &str,
) -> Result<(), String> {
    let dir = std::env::temp_dir().join(format!(
        "marula-channel-{}-{}",
        std::process::id(),
        uuid::Uuid::now_v7()
    ));
    std::fs::create_dir_all(&dir)
        .map_err(|error| format!("could not make {}: {error}", dir.display()))?;
    let manifest = dir.join("release.json");
    let signature = dir.join("release.json.sig");
    std::fs::write(&manifest, fetched.manifest.as_bytes())
        .map_err(|error| format!("could not write {}: {error}", manifest.display()))?;
    std::fs::write(&signature, fetched.signature.as_bytes())
        .map_err(|error| format!("could not write {}: {error}", signature.display()))?;
    let pinned;
    let anchor = match allowed_signers {
        Some(path) => path,
        None => {
            pinned = dir.join("allowed_signers");
            std::fs::write(&pinned, PINNED_ALLOWED_SIGNERS)
                .map_err(|error| format!("could not write {}: {error}", pinned.display()))?;
            &pinned
        }
    };
    let result = artifact::verify_ssh_signature(&manifest, &signature, anchor, identity)
        .map_err(|error| error.to_string());
    let _ = std::fs::remove_dir_all(&dir);
    result
}

/// Verifies the envelope's optional ML-DSA-65 signature over its exact manifest
/// bytes. When an ML-DSA-65 trust anchor is configured the field is REQUIRED:
/// a channel answer without it refuses rather than counting as verified.
pub fn verify_mldsa(
    fetched: &Fetched,
    keys: &[plugin_host::distribution::TrustedSigningKey],
) -> Result<(), String> {
    let Some(signature) = fetched.mldsa_signature.as_deref() else {
        return Err(
            "the channel answer carries no ML-DSA-65 signature, and --mldsa-key requires one"
                .to_string(),
        );
    };
    artifact::verify_mldsa_signature(keys, fetched.manifest.as_bytes(), signature)
        .map_err(|error| error.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn request(base: &str) -> Request {
        Request {
            channel: "stable".to_string(),
            os: "linux".to_string(),
            arch: "x64".to_string(),
            installed: "0.8.0".to_string(),
            base: base.to_string(),
        }
    }

    #[test]
    fn the_endpoint_carries_only_the_platform_and_the_version() {
        let url = endpoint(&request("https://example.test/installer/"));
        assert_eq!(
            url,
            "https://example.test/installer/stable?platform=linux-x64&version=0.8.0"
        );
        assert!(!url.contains("user"));
        assert!(!url.contains("host"));
    }

    #[tokio::test]
    async fn a_channel_name_is_a_closed_vocabulary() {
        let mut request = request("https://example.test/installer");
        request.channel = "stable?platform=other".to_string();
        let check = fetch(&request).await;
        assert!(check
            .expect_err("a channel with a query")
            .contains("not a channel name"));
    }

    #[test]
    fn the_envelope_round_trips() {
        let body = r#"{
            "schema": "marula.channel/1",
            "manifest": "{\"version\":\"0.9.0\"}",
            "signature": "-----BEGIN SSH SIGNATURE-----\nabc\n-----END SSH SIGNATURE-----"
        }"#;
        let fetched = parse(body).expect("the envelope");
        assert_eq!(fetched.manifest, r#"{"version":"0.9.0"}"#);
    }

    #[test]
    fn the_envelope_carries_an_optional_mldsa_signature() {
        let body = r#"{
            "schema": "marula.channel/1",
            "manifest": "{\"version\":\"0.9.0\"}",
            "signature": "-----BEGIN SSH SIGNATURE-----\nabc\n-----END SSH SIGNATURE-----",
            "mldsa_signature": "00ff"
        }"#;
        let fetched = parse(body).expect("the envelope");
        assert_eq!(fetched.mldsa_signature.as_deref(), Some("00ff"));

        let refused = parse(
            r#"{"schema":"marula.channel/1","manifest":"{}","signature":"x","mldsa_signature":"  "}"#,
        )
        .expect_err("an empty ML-DSA signature refuses");
        assert!(refused.contains("empty ML-DSA-65"), "{refused}");
    }

    #[test]
    fn an_mldsa_key_makes_the_channel_signature_required_and_verifying() {
        let secret = crate::artifact_signing::parse_secret_key(&format!(
            "mldsa65-seed:{}",
            hex::encode([7u8; 32])
        ))
        .expect("test key");
        let key_path =
            std::env::temp_dir().join(format!("marula-channel-mldsa-{}.pub", uuid::Uuid::now_v7()));
        std::fs::write(&key_path, format!("{}\n", secret.public_key_anchor())).expect("anchor");
        let keys = [crate::update::read_mldsa_public_key(&key_path).expect("key")];
        let manifest = r#"{"version":"0.9.0"}"#;
        let signature =
            crate::artifact_signing::sign_message(&secret, manifest.as_bytes()).expect("sign");
        let fetched = Fetched {
            manifest: manifest.to_string(),
            signature: "-----BEGIN SSH SIGNATURE-----\nabc".to_string(),
            mldsa_signature: Some(signature),
        };
        verify_mldsa(&fetched, &keys).expect("the ML-DSA signature verifies");

        let missing = Fetched {
            mldsa_signature: None,
            ..fetched.clone()
        };
        let refused = verify_mldsa(&missing, &keys).expect_err("missing refuses");
        assert!(refused.contains("no ML-DSA-65 signature"), "{refused}");

        let tampered = Fetched {
            manifest: manifest.replace("0.9.0", "0.9.1"),
            ..fetched
        };
        assert!(verify_mldsa(&tampered, &keys).is_err());
        let _ = std::fs::remove_file(&key_path);
    }

    #[test]
    fn another_schema_is_refused() {
        let body = r#"{"schema":"marula.channel/2","manifest":"{}","signature":"x"}"#;
        let refused = parse(body).expect_err("a newer schema");
        assert!(refused.contains("marula.channel/1"), "{refused}");
    }

    #[test]
    fn an_envelope_without_a_signature_is_refused() {
        let body = r#"{"schema":"marula.channel/1","manifest":"{}"}"#;
        let refused = parse(body).expect_err("no signature");
        assert!(refused.contains("no signature"), "{refused}");
    }

    /// A fixture endpoint stands in for the host: the client sends the query
    /// this test asserts, and reads the envelope it serves.
    #[tokio::test]
    async fn a_fixture_endpoint_is_read_with_its_query() {
        use axum::extract::Query;
        use axum::routing::get;
        use axum::Router;
        use std::collections::BTreeMap;
        use std::sync::{Arc, Mutex};

        let seen: Arc<Mutex<BTreeMap<String, String>>> = Arc::new(Mutex::new(BTreeMap::new()));
        let recorder = Arc::clone(&seen);
        let app = Router::new().route(
            "/installer/stable",
            get(move |Query(query): Query<BTreeMap<String, String>>| {
                let recorder = Arc::clone(&recorder);
                async move {
                    *recorder.lock().expect("the recorder") = query;
                    axum::Json(serde_json::json!({
                        "schema": "marula.channel/1",
                        "manifest": "{\"version\":\"0.9.0\"}",
                        "signature": "-----BEGIN SSH SIGNATURE-----\nabc\n-----END SSH SIGNATURE-----",
                    }))
                }
            }),
        );
        let listener = tokio::net::TcpListener::bind(("127.0.0.1", 0))
            .await
            .expect("a port");
        let addr = listener.local_addr().expect("an address");
        tokio::spawn(async move {
            let _ = axum::serve(listener, app).await;
        });

        let fetched = fetch(&request(&format!("http://{addr}/installer")))
            .await
            .expect("the fixture")
            .expect("a document");
        assert_eq!(fetched.manifest, r#"{"version":"0.9.0"}"#);
        let query = seen.lock().expect("the recorder").clone();
        assert_eq!(
            query.keys().cloned().collect::<Vec<_>>(),
            vec!["platform".to_string(), "version".to_string()],
            "the request carries the platform and the version and nothing else"
        );
        assert_eq!(query.get("platform").map(String::as_str), Some("linux-x64"));
        assert_eq!(query.get("version").map(String::as_str), Some("0.8.0"));
    }

    /// A channel document changed after signing is refused. The release key is
    /// generated here, so the test needs no project secret.
    #[test]
    fn a_tampered_channel_document_is_refused() {
        let dir =
            std::env::temp_dir().join(format!("marula-channel-test-{}", uuid::Uuid::now_v7()));
        std::fs::create_dir_all(&dir).expect("a scratch dir");
        let key = dir.join("release_key");
        let generated = std::process::Command::new("ssh-keygen")
            .args(["-t", "ed25519", "-N", "", "-f"])
            .arg(&key)
            .output();
        match generated {
            Ok(output) if output.status.success() => {}
            _ => {
                eprintln!("skipping: ssh-keygen could not create a key");
                let _ = std::fs::remove_dir_all(&dir);
                return;
            }
        }
        let manifest = r#"{"schema":"marula.release/1","version":"0.9.0"}"#;
        let document = dir.join("release.json");
        std::fs::write(&document, manifest).expect("the document");
        let signed = std::process::Command::new("ssh-keygen")
            .args(["-Y", "sign", "-f"])
            .arg(&key)
            .args(["-n", "file"])
            .arg(&document)
            .output()
            .expect("sign");
        assert!(signed.status.success(), "{signed:?}");
        let signature =
            std::fs::read_to_string(format!("{}.sig", document.display())).expect("the signature");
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

        let fetched = Fetched {
            manifest: manifest.to_string(),
            signature: signature.clone(),
            mldsa_signature: None,
        };
        verify(&fetched, Some(&allowed), "releases@getmarula.com")
            .expect("the published signature");

        let tampered = Fetched {
            manifest: manifest.replace("0.9.0", "0.9.1"),
            signature,
            mldsa_signature: None,
        };
        assert!(
            verify(&tampered, Some(&allowed), "releases@getmarula.com").is_err(),
            "a document changed after signing is refused"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }
}
