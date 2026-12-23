//! ML-DSA-65 (FIPS 204) detached signature verification.
//!
//! Purpose: one verifier for the post-quantum signature the release and plugin
//! paths publish as a second signature beside the Ed25519 one. Release
//! checksums and the release manifest carry a detached `<file>.mldsa` sidecar;
//! plugin catalogs carry `artifact.signature.mldsa_signature`. This module is
//! the cryptographic core both paths call, so there is one answer to "is this
//! ML-DSA signature good?" rather than two implementations that can disagree.
//!
//! Wire encoding: lowercase hex, optionally prefixed `mldsa65:`. A public key is
//! 1952 bytes (3904 hex characters); a signature is 3309 bytes (6618 hex
//! characters). The message is the exact bytes the signer signed — a release
//! list or manifest as published, or the 32-byte statement message a plugin
//! catalog signs. The empty context string is the FIPS 204 default.
//!
//! Refusals are typed and never carry key material: malformed hex, a wrong
//! length, a structurally invalid key, and a signature that does not verify are
//! distinct answers, and none echoes the supplied bytes.

use fips204::ml_dsa_65::{self, PublicKey};
use fips204::traits::{SerDes, Verifier};

/// The wire prefix that identifies an ML-DSA-65 value in a mixed trust store.
pub const ML_DSA_65_PREFIX: &str = "mldsa65:";

/// Public key length in bytes (FIPS 204 ML-DSA-65).
pub const ML_DSA_65_PUBLIC_KEY_BYTES: usize = ml_dsa_65::PK_LEN;

/// Detached signature length in bytes (FIPS 204 ML-DSA-65).
pub const ML_DSA_65_SIGNATURE_BYTES: usize = ml_dsa_65::SIG_LEN;

/// Why an ML-DSA-65 key or signature was refused.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MldsaError {
    /// The value names another algorithm (a prefix other than `mldsa65:`).
    UnsupportedAlgorithm,
    /// The public key is not decodable hex, is the wrong length, or is not a
    /// structurally valid ML-DSA-65 public key.
    MalformedKey,
    /// The signature is not decodable hex or is the wrong length.
    MalformedSignature,
    /// The signature is well formed and does not verify over this message.
    InvalidSignature,
}

impl MldsaError {
    /// Stable machine-readable refusal code.
    #[must_use]
    pub fn code(self) -> &'static str {
        match self {
            MldsaError::UnsupportedAlgorithm => "mldsa_algorithm_unsupported",
            MldsaError::MalformedKey => "mldsa_key_malformed",
            MldsaError::MalformedSignature => "mldsa_signature_malformed",
            MldsaError::InvalidSignature => "mldsa_signature_invalid",
        }
    }
}

impl std::fmt::Display for MldsaError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(match self {
            MldsaError::UnsupportedAlgorithm => "the value names an algorithm other than ML-DSA-65",
            MldsaError::MalformedKey => "the ML-DSA-65 public key is malformed",
            MldsaError::MalformedSignature => "the ML-DSA-65 signature is malformed",
            MldsaError::InvalidSignature => "the ML-DSA-65 signature does not verify",
        })
    }
}

impl std::error::Error for MldsaError {}

/// Whether a trust-store value carries the ML-DSA-65 prefix.
#[must_use]
pub fn is_mldsa65_key(value: &str) -> bool {
    value.trim().starts_with(ML_DSA_65_PREFIX)
}

/// Validates a public key value and returns its canonical lowercase
/// `mldsa65:<hex>` spelling. Bare hex is accepted; any other algorithm prefix
/// is [`MldsaError::UnsupportedAlgorithm`].
pub fn canonical_public_key(value: &str) -> Result<String, MldsaError> {
    let bytes = decode_public_key(value)?;
    Ok(format!(
        "{ML_DSA_65_PREFIX}{}",
        hex::encode(bytes.as_slice())
    ))
}

/// Verifies an ML-DSA-65 signature over `message` with one public key.
///
/// `public_key` is 3904 hex characters, optionally prefixed `mldsa65:`;
/// `signature_hex` is 6618 hex characters, optionally prefixed `mldsa65:`. The
/// message is not hashed here: pass the exact bytes the signer passed.
pub fn verify_mldsa65(
    public_key: &str,
    message: &[u8],
    signature_hex: &str,
) -> Result<(), MldsaError> {
    let key_bytes = decode_public_key(public_key)?;
    let key = PublicKey::try_from_bytes(key_bytes).map_err(|_| MldsaError::MalformedKey)?;
    let signature = decode_signature(signature_hex)?;
    if key.verify(message, &signature, &[]) {
        Ok(())
    } else {
        Err(MldsaError::InvalidSignature)
    }
}

fn decode_public_key(value: &str) -> Result<[u8; ML_DSA_65_PUBLIC_KEY_BYTES], MldsaError> {
    let token = strip_prefix(value)?;
    if token.len() != ML_DSA_65_PUBLIC_KEY_BYTES * 2 {
        return Err(MldsaError::MalformedKey);
    }
    let bytes = hex::decode(token).map_err(|_| MldsaError::MalformedKey)?;
    let array: [u8; ML_DSA_65_PUBLIC_KEY_BYTES] =
        bytes.try_into().map_err(|_| MldsaError::MalformedKey)?;
    Ok(array)
}

fn decode_signature(value: &str) -> Result<[u8; ML_DSA_65_SIGNATURE_BYTES], MldsaError> {
    let token = strip_prefix(value)?;
    if token.len() != ML_DSA_65_SIGNATURE_BYTES * 2 {
        return Err(MldsaError::MalformedSignature);
    }
    let bytes = hex::decode(token).map_err(|_| MldsaError::MalformedSignature)?;
    let array: [u8; ML_DSA_65_SIGNATURE_BYTES] = bytes
        .try_into()
        .map_err(|_| MldsaError::MalformedSignature)?;
    Ok(array)
}

/// Strips the optional `mldsa65:` prefix and surrounding whitespace. A value
/// that carries some other `algorithm:` prefix is refused rather than read as
/// hex.
fn strip_prefix(value: &str) -> Result<&str, MldsaError> {
    let trimmed = value.trim();
    if let Some(rest) = trimmed.strip_prefix(ML_DSA_65_PREFIX) {
        return Ok(rest.trim());
    }
    if trimmed.contains(':') {
        return Err(MldsaError::UnsupportedAlgorithm);
    }
    Ok(trimmed)
}

#[cfg(test)]
mod tests {
    use super::*;
    use fips204::traits::{KeyGen, SerDes, Signer};

    fn key_from_seed(seed: u8) -> (String, String) {
        let (pk, sk) = ml_dsa_65::KG::keygen_from_seed(&[seed; 32]);
        let public = hex::encode(pk.into_bytes());
        // The serialized private key is used only to make a deterministic test
        // signature; it never appears in a production path or a fixture.
        let secret = hex::encode(sk.into_bytes());
        (public, secret)
    }

    fn sign(secret_hex: &str, message: &[u8]) -> String {
        let bytes: [u8; ml_dsa_65::SK_LEN] = hex::decode(secret_hex)
            .expect("test secret hex")
            .try_into()
            .expect("test secret length");
        let sk = ml_dsa_65::PrivateKey::try_from_bytes(bytes).expect("test private key");
        let signature = sk
            .try_sign_with_seed(&[0x11; 32], message, &[])
            .expect("test signature");
        hex::encode(signature)
    }

    #[test]
    fn a_valid_signature_verifies_with_or_without_the_prefix() {
        let (public, secret) = key_from_seed(7);
        let message = b"release checksum list bytes";
        let signature = sign(&secret, message);
        verify_mldsa65(&public, message, &signature).expect("bare key and signature verify");
        verify_mldsa65(
            &format!("mldsa65:{public}"),
            message,
            &format!("mldsa65:{signature}"),
        )
        .expect("prefixed key and signature verify");
        assert_eq!(
            canonical_public_key(&public).expect("canonical"),
            format!("mldsa65:{public}")
        );
    }

    #[test]
    fn a_changed_message_or_signature_is_invalid_not_malformed() {
        let (public, secret) = key_from_seed(7);
        let message = b"release checksum list bytes";
        let mut signature = hex::decode(sign(&secret, message)).expect("hex");
        assert_eq!(
            verify_mldsa65(&public, b"different bytes", &hex::encode(&signature)),
            Err(MldsaError::InvalidSignature)
        );
        signature[16] ^= 0x01;
        assert_eq!(
            verify_mldsa65(&public, message, &hex::encode(&signature)),
            Err(MldsaError::InvalidSignature)
        );
    }

    #[test]
    fn malformed_keys_and_signatures_are_typed_and_never_echo_material() {
        let (public, _secret) = key_from_seed(7);
        let short_key = "a".repeat(ml_dsa_65::PK_LEN * 2 - 2);
        for bad in ["", "zz", "abcd", short_key.as_str()] {
            let err = verify_mldsa65(bad, b"message", &"0".repeat(ml_dsa_65::SIG_LEN * 2))
                .expect_err("a malformed key refuses");
            assert_eq!(err, MldsaError::MalformedKey, "input length {}", bad.len());
            if !bad.is_empty() {
                assert!(!err.to_string().contains(bad), "no key material in error");
            }
        }
        assert_eq!(
            verify_mldsa65(
                "ed25519:abcd",
                b"message",
                &"0".repeat(ml_dsa_65::SIG_LEN * 2)
            ),
            Err(MldsaError::UnsupportedAlgorithm)
        );

        let signature = "0".repeat(ml_dsa_65::SIG_LEN * 2);
        let short_signature = signature[..signature.len() - 2].to_string();
        for bad in ["", "zz", "1234", short_signature.as_str()] {
            assert_eq!(
                verify_mldsa65(&public, b"message", bad),
                Err(MldsaError::MalformedSignature),
                "bad signature length {}",
                bad.len()
            );
        }
        assert_eq!(
            verify_mldsa65(&public, b"message", &format!("ed25519:{signature}")),
            Err(MldsaError::UnsupportedAlgorithm)
        );
        assert_eq!(MldsaError::MalformedKey.code(), "mldsa_key_malformed");
        assert_eq!(
            MldsaError::MalformedSignature.code(),
            "mldsa_signature_malformed"
        );
    }
}
