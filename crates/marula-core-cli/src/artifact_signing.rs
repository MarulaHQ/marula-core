//! ML-DSA-65 key generation, detached signing, and plugin-statement signing.
//!
//! Purpose: the maintainer and publisher half of the post-quantum signature
//! path. Verification lives in `plugin_host::mldsa`; this module is the only
//! place a secret ML-DSA-65 key is read, and it never prints or logs it.
//!
//! Formats (documented in `docs/site/reference/release-signing.md`):
//! * secret key file: one line, either a 32-byte FIPS 204 seed (64 hex) or the
//!   expanded 4032-byte private key (8064 hex), optionally prefixed
//!   `mldsa65-seed:` or `mldsa65-sk:`. Comments and blank lines are ignored.
//! * detached signature: lowercase hex (6618 characters), optionally prefixed
//!   `mldsa65:`. The verifier accepts either spelling.
//! * public key: `mldsa65:` followed by 3904 hex characters.

use std::path::Path;

use fips204::ml_dsa_65::{self, PrivateKey, PublicKey};
use fips204::traits::{KeyGen as _, SerDes as _, Signer as _};

use anyhow::{bail, Context as _};

const SEED_PREFIX: &str = "mldsa65-seed:";
const SECRET_PREFIX: &str = "mldsa65-sk:";
const SEED_BYTES: usize = 32;

/// A parsed ML-DSA-65 secret key and its derived public key.
pub struct SecretKey {
    private: PrivateKey,
    public_hex: String,
}

impl std::fmt::Debug for SecretKey {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("SecretKey")
            .field("private", &"<redacted>")
            .field("public_hex", &self.public_hex)
            .finish()
    }
}

impl SecretKey {
    /// The derived public key as 3904 lowercase hex characters.
    #[must_use]
    pub fn public_key_hex(&self) -> &str {
        &self.public_hex
    }

    /// The canonical trust-anchor spelling: `mldsa65:<hex>`.
    #[must_use]
    pub fn public_key_anchor(&self) -> String {
        format!("mldsa65:{}", self.public_hex)
    }
}

/// Generates a fresh ML-DSA-65 key pair, writing the secret seed to `out`
/// (mode 0600 on Unix, refusing to overwrite an existing file) and the public
/// key to `public_out` when given. Returns the canonical public key line.
///
/// The secret key is returned only through the file path and is never printed
/// or embedded in an error message.
pub fn generate_keypair(out: &Path, public_out: Option<&Path>) -> anyhow::Result<String> {
    if out.exists() {
        bail!(
            "{} already exists; refusing to overwrite a secret key. Move it aside or choose a new path.",
            out.display()
        );
    }
    let seed: [u8; SEED_BYTES] = rand::random();
    let (public, _private) = ml_dsa_65::KG::keygen_from_seed(&seed);
    let public_hex = hex::encode(public.into_bytes());
    write_new_secret(out, &format!("{SEED_PREFIX}{}\n", hex::encode(seed)))?;
    let anchor = format!("mldsa65:{public_hex}");
    if let Some(path) = public_out {
        if path.exists() {
            bail!(
                "{} already exists; refusing to overwrite it",
                path.display()
            );
        }
        if let Some(parent) = path.parent() {
            if !parent.as_os_str().is_empty() {
                std::fs::create_dir_all(parent)
                    .with_context(|| format!("creating {}", parent.display()))?;
            }
        }
        std::fs::write(path, format!("{anchor}\n"))
            .with_context(|| format!("writing {}", path.display()))?;
    }
    Ok(anchor)
}

fn write_new_secret(path: &Path, text: &str) -> anyhow::Result<()> {
    if let Some(parent) = path.parent() {
        if !parent.as_os_str().is_empty() {
            std::fs::create_dir_all(parent)
                .with_context(|| format!("creating {}", parent.display()))?;
        }
    }
    let mut options = std::fs::OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt as _;
        options.mode(0o600);
    }
    let mut file = options
        .open(path)
        .with_context(|| format!("creating {}", path.display()))?;
    use std::io::Write as _;
    file.write_all(text.as_bytes())
        .with_context(|| format!("writing {}", path.display()))?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o600))
            .with_context(|| format!("setting permissions on {}", path.display()))?;
    }
    Ok(())
}

/// Reads and parses a secret key file. Error text names the file and the
/// expected format, never any part of the key.
pub fn read_secret_key(path: &Path) -> anyhow::Result<SecretKey> {
    let text = std::fs::read_to_string(path)
        .with_context(|| format!("reading the ML-DSA-65 secret key at {}", path.display()))?;
    parse_secret_key(&text).with_context(|| format!("in {}", path.display()))
}

/// Parses secret key text: one non-comment line, seed or expanded key.
pub fn parse_secret_key(text: &str) -> anyhow::Result<SecretKey> {
    let mut lines = text
        .lines()
        .map(str::trim)
        .filter(|line| !line.is_empty() && !line.starts_with('#'));
    let Some(line) = lines.next() else {
        bail!("the secret key file holds no key line");
    };
    if lines.next().is_some() {
        bail!("the secret key file holds more than one key line");
    }
    let (prefix_kind, body) = if let Some(rest) = line.strip_prefix(SEED_PREFIX) {
        (Some("seed"), rest.trim())
    } else if let Some(rest) = line.strip_prefix(SECRET_PREFIX) {
        (Some("expanded"), rest.trim())
    } else if line.contains(':') {
        bail!("the secret key names an unsupported algorithm; only ML-DSA-65 is accepted");
    } else {
        (None, line)
    };
    let private = match prefix_kind {
        Some("seed") => private_from_seed(hex_to_seed(body)?),
        Some("expanded") => private_from_expanded(body)?,
        _ => match body.len() {
            len if len == SEED_BYTES * 2 => private_from_seed(hex_to_seed(body)?),
            len if len == ml_dsa_65::SK_LEN * 2 => private_from_expanded(body)?,
            _ => bail!(
                "the ML-DSA-65 secret key is {} hex characters; expected {} (seed) or {} (expanded key)",
                body.len(),
                SEED_BYTES * 2,
                ml_dsa_65::SK_LEN * 2
            ),
        },
    };
    let public_hex = hex::encode(private.get_public_key().into_bytes());
    Ok(SecretKey {
        private,
        public_hex,
    })
}

fn hex_to_seed(body: &str) -> anyhow::Result<[u8; SEED_BYTES]> {
    let bytes =
        hex::decode(body).map_err(|_| anyhow::anyhow!("the ML-DSA-65 seed is not valid hex"))?;
    let seed: [u8; SEED_BYTES] = bytes
        .try_into()
        .map_err(|_| anyhow::anyhow!("the ML-DSA-65 seed must be {SEED_BYTES} bytes"))?;
    Ok(seed)
}

fn private_from_seed(seed: [u8; SEED_BYTES]) -> PrivateKey {
    let (_public, private) = ml_dsa_65::KG::keygen_from_seed(&seed);
    private
}

fn private_from_expanded(body: &str) -> anyhow::Result<PrivateKey> {
    let bytes = hex::decode(body)
        .map_err(|_| anyhow::anyhow!("the ML-DSA-65 private key is not valid hex"))?;
    if bytes.len() != ml_dsa_65::SK_LEN {
        bail!(
            "the ML-DSA-65 private key must be {} bytes, found {}",
            ml_dsa_65::SK_LEN,
            bytes.len()
        );
    }
    let array: [u8; ml_dsa_65::SK_LEN] = bytes
        .try_into()
        .map_err(|_| anyhow::anyhow!("the ML-DSA-65 private key length is invalid"))?;
    PrivateKey::try_from_bytes(array)
        .map_err(|_| anyhow::anyhow!("the ML-DSA-65 private key is malformed"))
}

/// Signs `message` with a hedged (randomized) ML-DSA-65 signature and returns
/// lowercase hex.
pub fn sign_message(secret: &SecretKey, message: &[u8]) -> anyhow::Result<String> {
    let rnd: [u8; 32] = rand::random();
    sign_message_with_rnd(&secret.private, &rnd, message)
}

/// Deterministic signing used by tests and shared vectors. Production callers
/// use [`sign_message`], which draws a fresh random signing seed.
pub fn sign_message_with_rnd(
    private: &PrivateKey,
    rnd: &[u8; 32],
    message: &[u8],
) -> anyhow::Result<String> {
    let signature = private
        .try_sign_with_seed(rnd, message, &[])
        .map_err(|_| anyhow::anyhow!("ML-DSA-65 signing failed"))?;
    Ok(hex::encode(signature))
}

/// Signs the plugin registry v2 statement for a catalog JSON document and
/// returns the ML-DSA-65 signature hex. This is the helper `plugin-kit` invokes
/// so Node publishers can add the second signature without a native ML-DSA
/// binding.
pub fn sign_catalog_statement(
    secret: &SecretKey,
    catalog: &serde_json::Value,
) -> anyhow::Result<String> {
    let object = catalog
        .as_object()
        .ok_or_else(|| anyhow::anyhow!("the catalog must be a JSON object"))?;
    let artifact = object
        .get("artifact")
        .and_then(|value| value.as_object())
        .ok_or_else(|| anyhow::anyhow!("the catalog must carry an `artifact` object"))?;
    let artifact_digest = artifact
        .get("digest")
        .and_then(|value| value.as_str())
        .ok_or_else(|| anyhow::anyhow!("the catalog must carry `artifact.digest`"))?;
    let manifest = object
        .get("manifest")
        .ok_or_else(|| anyhow::anyhow!("the catalog must carry a `manifest` object"))?;
    let manifest_sha256 =
        plugin_host::distribution::manifest_sha256(manifest).map_err(|reason| {
            anyhow::anyhow!("the catalog manifest is refused: {}", reason.as_str())
        })?;
    // A catalog that already declares a statement must agree with the manifest
    // beside it; signing a different digest would publish a signature over a
    // statement the publisher never wrote.
    if let Some(declared) = artifact
        .get("statement")
        .and_then(|statement| statement.get("manifest_sha256"))
        .and_then(|value| value.as_str())
    {
        if !declared.trim().eq_ignore_ascii_case(&manifest_sha256) {
            bail!(
                "the catalog's statement names manifest_sha256 {}, and the manifest beside it hashes to {manifest_sha256}",
                declared.trim()
            );
        }
    }
    let message = statement_message_checked(artifact_digest, &manifest_sha256)?;
    sign_message(secret, &message)
}

/// Computes the v2 statement message after checking both digests are sha256
/// hex, matching the Rust verifier and the Node signer byte for byte.
pub fn statement_message_checked(
    artifact_digest: &str,
    manifest_sha256: &str,
) -> anyhow::Result<[u8; 32]> {
    for (what, digest) in [
        ("artifact digest", artifact_digest.trim()),
        ("manifest sha256", manifest_sha256.trim()),
    ] {
        if digest.len() != 64 || !digest.bytes().all(|byte| byte.is_ascii_hexdigit()) {
            bail!("the {what} is not a sha256 hex digest");
        }
    }
    Ok(plugin_host::distribution::statement_message(
        artifact_digest,
        manifest_sha256,
    ))
}

/// Validates a public key spelling without exposing it in errors.
pub fn canonical_public_key(public_key: &str) -> Result<String, plugin_host::mldsa::MldsaError> {
    plugin_host::mldsa::canonical_public_key(public_key)
}

/// Exposes the derived public key bytes for `PublicKey` callers in tests.
#[must_use]
pub fn public_key_from_seed(seed: &[u8; 32]) -> PublicKey {
    let (public, _private) = ml_dsa_65::KG::keygen_from_seed(seed);
    public
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_generated_secret_key_signs_and_verifies_with_its_public_key() {
        let dir = std::env::temp_dir().join(format!("marula-mldsa-key-{}", uuid::Uuid::now_v7()));
        std::fs::create_dir_all(&dir).expect("scratch");
        let secret_path = dir.join("mldsa.secret");
        let public_path = dir.join("mldsa.pub");
        let anchor = generate_keypair(&secret_path, Some(&public_path)).expect("keygen");
        assert!(anchor.starts_with("mldsa65:"));
        assert_eq!(
            std::fs::read_to_string(&public_path).expect("pub").trim(),
            anchor
        );
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt as _;
            let mode = std::fs::metadata(&secret_path)
                .expect("metadata")
                .permissions()
                .mode();
            assert_eq!(mode & 0o777, 0o600, "the secret key file is private");
        }
        // Refuses to overwrite an existing secret key.
        assert!(generate_keypair(&secret_path, None).is_err());

        let secret = read_secret_key(&secret_path).expect("parse secret");
        assert_eq!(secret.public_key_anchor(), anchor);
        let message = b"detached artifact bytes";
        let signature = sign_message(&secret, message).expect("sign");
        plugin_host::mldsa::verify_mldsa65(&anchor, message, &signature)
            .expect("the signature verifies");
        assert!(!format!("{secret:?}").contains("mldsa65-seed"));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn malformed_secret_material_is_refused_without_echoing_it() {
        let two_lines = format!("{} {}", "aa".repeat(SEED_BYTES), "bb".repeat(SEED_BYTES));
        let short_seed = "ab".repeat(SEED_BYTES - 1);
        for bad in [
            "",
            "not hex",
            "abcd",
            "mldsa65-seed:zz",
            "ed25519:abcd",
            two_lines.as_str(),
            short_seed.as_str(),
        ] {
            let error = parse_secret_key(bad).expect_err("malformed secret refuses");
            assert!(!error.to_string().contains("not hex"), "{error}");
        }
    }

    #[test]
    fn a_catalog_statement_signs_the_same_message_the_host_verifies() {
        let seed = [7u8; 32];
        let secret = SecretKey {
            private: private_from_seed(seed),
            public_hex: hex::encode(public_key_from_seed(&seed).into_bytes()),
        };
        let manifest = serde_json::json!({
            "name": "Ticket Summarizer",
            "version": "1.4.0",
            "interface_version": 1,
            "description": "Drafts a summary",
            "capabilities": ["tickets.read"]
        });
        let manifest_sha = plugin_host::distribution::manifest_sha256(&manifest).unwrap();
        let artifact_digest = "a".repeat(64);
        let catalog = serde_json::json!({
            "slug": "ticket-summarizer",
            "tag": "v1.4.0",
            "artifact": {
                "digest": artifact_digest,
                "statement": { "version": 2, "manifest_sha256": manifest_sha },
            },
            "manifest": manifest,
        });
        let signature = sign_catalog_statement(&secret, &catalog).expect("sign");
        let message = plugin_host::distribution::statement_message(&artifact_digest, &manifest_sha);
        plugin_host::mldsa::verify_mldsa65(&secret.public_key_anchor(), &message, &signature)
            .expect("host verifier accepts the CLI statement signature");

        let mismatched = serde_json::json!({
            "slug": "ticket-summarizer",
            "tag": "v1.4.0",
            "artifact": {
                "digest": artifact_digest,
                "statement": { "version": 2, "manifest_sha256": "b".repeat(64) },
            },
            "manifest": catalog["manifest"],
        });
        assert!(sign_catalog_statement(&secret, &mismatched).is_err());
    }
}
