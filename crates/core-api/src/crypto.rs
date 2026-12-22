//! At-rest secret encryption.
//!
//! Envelope format v1 (`MRSE1`) wraps a fresh per-object 256-bit data key
//! (DEK) under the active master key, then encrypts the plaintext under the
//! DEK. Both the DEK wrap and the body are AES-256-GCM with independent
//! random nonces and domain-separated AAD. The master key never encrypts the
//! plaintext directly, so a rotation rewraps the DEK instead of re-encrypting
//! the secret.
//!
//! Legacy ciphertexts written before envelope mode (`nonce || ciphertext`)
//! and legacy `[MRDV2]` chunked file frames still open; the operator rewrap
//! command migrates them to the current format. Every new write uses the
//! active master key.
//!
//! Reads try the active key and then each previous key from
//! `MARULA_SECRET_KEY_PREVIOUS`. Every candidate still authenticates the
//! ciphertext with GCM; a wrong key, a tampered byte or a mismatched AAD
//! fails closed.
//!
//! Scalar wire format `MRSE1`:
//!   magic (5) || wrap_nonce (12) || wrapped_dek (32 + 16 tag)
//!             || body_nonce (12) || body_ct (plaintext + 16 tag)
//!   wrap_aad = b"MRSE1:wrap"
//!   body_aad = b"MRSE1:body:" || caller_aad

use aes_gcm::aead::{Aead, KeyInit};
use aes_gcm::{Aes256Gcm, Nonce};
use uuid::Uuid;

#[derive(Debug, thiserror::Error)]
pub enum CryptoError {
    #[error("ciphertext malformed or tampered")]
    Corrupt,
    #[error("encryption unavailable")]
    Backend(String),
}

const NONCE_LEN: usize = 12;
const DEK_LEN: usize = 32;
const GCM_TAG_LEN: usize = 16;
const WRAPPED_DEK_LEN: usize = DEK_LEN + GCM_TAG_LEN;

/// Magic and version prefix of the scalar/AAD envelope format.
pub const ENVELOPE_MAGIC: [u8; 5] = *b"MRSE1";
const ENVELOPE_WRAP_AAD: &[u8] = b"MRSE1:wrap";
const ENVELOPE_BODY_AAD_PREFIX: &[u8] = b"MRSE1:body:";
const ENVELOPE_HEADER_LEN: usize = ENVELOPE_MAGIC.len() + NONCE_LEN + WRAPPED_DEK_LEN + NONCE_LEN;
const ENVELOPE_MIN_LEN: usize = ENVELOPE_HEADER_LEN + GCM_TAG_LEN;

/// A fresh byte array from the OS CSPRNG.
fn fresh_bytes<const N: usize>() -> Result<[u8; N], CryptoError> {
    use rand::TryRng;
    let mut bytes = [0u8; N];
    rand::rngs::SysRng
        .try_fill_bytes(&mut bytes)
        .map_err(|e| CryptoError::Backend(format!("OS CSPRNG unavailable: {e}")))?;
    Ok(bytes)
}

fn cipher_for(key: &[u8; 32]) -> Result<Aes256Gcm, CryptoError> {
    Aes256Gcm::new_from_slice(key).map_err(|e| CryptoError::Backend(e.to_string()))
}

fn envelope_body_aad(aad: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(ENVELOPE_BODY_AAD_PREFIX.len() + aad.len());
    out.extend_from_slice(ENVELOPE_BODY_AAD_PREFIX);
    out.extend_from_slice(aad);
    out
}

fn wrap_dek(
    master: &[u8; 32],
    dek: &[u8; DEK_LEN],
    nonce: &[u8; NONCE_LEN],
    aad: &[u8],
) -> Result<Vec<u8>, CryptoError> {
    let cipher = cipher_for(master)?;
    cipher
        .encrypt(
            &Nonce::from(*nonce),
            aes_gcm::aead::Payload {
                msg: dek.as_slice(),
                aad,
            },
        )
        .map_err(|e| CryptoError::Backend(e.to_string()))
}

fn unwrap_dek(
    master: &[u8; 32],
    nonce: &[u8; NONCE_LEN],
    wrapped: &[u8],
    aad: &[u8],
) -> Result<[u8; DEK_LEN], CryptoError> {
    if wrapped.len() != WRAPPED_DEK_LEN {
        return Err(CryptoError::Corrupt);
    }
    let cipher = cipher_for(master)?;
    let plain = cipher
        .decrypt(
            &Nonce::from(*nonce),
            aes_gcm::aead::Payload { msg: wrapped, aad },
        )
        .map_err(|_| CryptoError::Corrupt)?;
    plain
        .as_slice()
        .try_into()
        .map_err(|_| CryptoError::Corrupt)
}

struct EnvelopeParts<'a> {
    wrap_nonce: [u8; NONCE_LEN],
    wrapped_dek: &'a [u8],
    body_nonce: [u8; NONCE_LEN],
    body_ct: &'a [u8],
}

fn parse_envelope(sealed: &[u8]) -> Option<EnvelopeParts<'_>> {
    if !sealed.starts_with(&ENVELOPE_MAGIC) || sealed.len() < ENVELOPE_MIN_LEN {
        return None;
    }
    let mut at = ENVELOPE_MAGIC.len();
    let wrap_nonce: [u8; NONCE_LEN] = sealed.get(at..at + NONCE_LEN)?.try_into().ok()?;
    at += NONCE_LEN;
    let wrapped_dek = sealed.get(at..at + WRAPPED_DEK_LEN)?;
    at += WRAPPED_DEK_LEN;
    let body_nonce: [u8; NONCE_LEN] = sealed.get(at..at + NONCE_LEN)?.try_into().ok()?;
    at += NONCE_LEN;
    let body_ct = sealed.get(at..)?;
    Some(EnvelopeParts {
        wrap_nonce,
        wrapped_dek,
        body_nonce,
        body_ct,
    })
}

fn seal_envelope(active: &[u8; 32], plaintext: &[u8], aad: &[u8]) -> Result<Vec<u8>, CryptoError> {
    let dek = fresh_bytes::<DEK_LEN>()?;
    let wrap_nonce = fresh_bytes::<NONCE_LEN>()?;
    let body_nonce = fresh_bytes::<NONCE_LEN>()?;
    let wrapped_dek = wrap_dek(active, &dek, &wrap_nonce, ENVELOPE_WRAP_AAD)?;
    let body_aad = envelope_body_aad(aad);
    let cipher = cipher_for(&dek)?;
    let body_ct = cipher
        .encrypt(
            &Nonce::from(body_nonce),
            aes_gcm::aead::Payload {
                msg: plaintext,
                aad: &body_aad,
            },
        )
        .map_err(|e| CryptoError::Backend(e.to_string()))?;
    let mut out = Vec::with_capacity(ENVELOPE_HEADER_LEN + body_ct.len());
    out.extend_from_slice(&ENVELOPE_MAGIC);
    out.extend_from_slice(&wrap_nonce);
    out.extend_from_slice(&wrapped_dek);
    out.extend_from_slice(&body_nonce);
    out.extend_from_slice(&body_ct);
    debug_assert_eq!(out.len(), ENVELOPE_HEADER_LEN + body_ct.len());
    Ok(out)
}

fn open_envelope_with_master(
    master: &[u8; 32],
    parts: &EnvelopeParts<'_>,
    aad: &[u8],
) -> Result<Vec<u8>, CryptoError> {
    let dek = unwrap_dek(
        master,
        &parts.wrap_nonce,
        parts.wrapped_dek,
        ENVELOPE_WRAP_AAD,
    )?;
    let body_aad = envelope_body_aad(aad);
    let cipher = cipher_for(&dek)?;
    cipher
        .decrypt(
            &Nonce::from(parts.body_nonce),
            aes_gcm::aead::Payload {
                msg: parts.body_ct,
                aad: &body_aad,
            },
        )
        .map_err(|_| CryptoError::Corrupt)
}

fn open_legacy_with_master(
    master: &[u8; 32],
    sealed: &[u8],
    aad: &[u8],
) -> Result<Vec<u8>, CryptoError> {
    if sealed.len() <= NONCE_LEN {
        return Err(CryptoError::Corrupt);
    }
    let cipher = cipher_for(master)?;
    let (nonce_bytes, ct) = sealed.split_at(NONCE_LEN);
    let nonce = Nonce::try_from(nonce_bytes).map_err(|_| CryptoError::Corrupt)?;
    cipher
        .decrypt(&nonce, aes_gcm::aead::Payload { msg: ct, aad })
        .map_err(|_| CryptoError::Corrupt)
}

fn open_legacy_any(
    key: &crate::config::SecretKey,
    sealed: &[u8],
    aad: &[u8],
) -> Result<Vec<u8>, CryptoError> {
    for master in key.key_candidates() {
        if let Ok(plain) = open_legacy_with_master(master, sealed, aad) {
            return Ok(plain);
        }
    }
    Err(CryptoError::Corrupt)
}

fn open_value(
    key: &crate::config::SecretKey,
    sealed: &[u8],
    aad: &[u8],
) -> Result<Vec<u8>, CryptoError> {
    if sealed.starts_with(&ENVELOPE_MAGIC) {
        if let Some(parts) = parse_envelope(sealed) {
            for master in key.key_candidates() {
                if let Ok(plain) = open_envelope_with_master(master, &parts, aad) {
                    return Ok(plain);
                }
            }
        }
    }
    // A legacy ciphertext whose random nonce happens to start with the
    // envelope magic is still a legacy ciphertext; its GCM tag decides.
    open_legacy_any(key, sealed, aad)
}

/// Encrypts `plaintext` into an `MRSE1` envelope under the active master key.
pub fn seal(key: &crate::config::SecretKey, plaintext: &[u8]) -> Result<Vec<u8>, CryptoError> {
    seal_envelope(key.active_key(), plaintext, &[])
}

/// Decrypts a value produced by [`seal`], an AAD-less envelope, or a legacy
/// `nonce || ciphertext` value. Fails closed on any tampering.
pub fn open(key: &crate::config::SecretKey, sealed: &[u8]) -> Result<Vec<u8>, CryptoError> {
    open_value(key, sealed, &[])
}

/// Encrypts `plaintext` into an `MRSE1` envelope under the active master key,
/// binding the body ciphertext to the given ADDITIONAL AUTHENTICATED DATA
/// (secret vault fields bind `(org_id, record_id, field_key)` so bits cannot
/// be replayed across coordinates). The AAD is never stored; opening with a
/// different AAD fails authentication.
pub fn seal_with_aad(
    key: &crate::config::SecretKey,
    plaintext: &[u8],
    aad: &[u8],
) -> Result<Vec<u8>, CryptoError> {
    seal_envelope(key.active_key(), plaintext, aad)
}

/// Decrypts a value produced by [`seal_with_aad`], an AAD-bound legacy
/// ciphertext, or an AAD-bound envelope. Fails closed on any tampering or a
/// coordinate mismatch.
pub fn open_with_aad(
    key: &crate::config::SecretKey,
    sealed: &[u8],
    aad: &[u8],
) -> Result<Vec<u8>, CryptoError> {
    open_value(key, sealed, aad)
}

/// What a rotation rewrap did to one stored object.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RewrapOutcome {
    /// The object is already an envelope under the active master key.
    Unchanged,
    /// The body stayed as it was; only the wrapped DEK moved to the active key.
    Rewrapped(Vec<u8>),
    /// A legacy ciphertext was decrypted and re-sealed into an envelope.
    Migrated(Vec<u8>),
}

impl RewrapOutcome {
    /// True when the caller has new bytes to store.
    #[must_use]
    pub fn is_changed(&self) -> bool {
        !matches!(self, Self::Unchanged)
    }

    /// The new ciphertext bytes when the object changed.
    #[must_use]
    pub fn into_changed(self) -> Option<Vec<u8>> {
        match self {
            Self::Unchanged => None,
            Self::Rewrapped(bytes) | Self::Migrated(bytes) => Some(bytes),
        }
    }
}

fn rewrap_envelope(
    key: &crate::config::SecretKey,
    parts: &EnvelopeParts<'_>,
    aad: &[u8],
) -> Result<RewrapOutcome, CryptoError> {
    let body_aad = envelope_body_aad(aad);
    let active = key.active_key();
    if let Ok(dek) = unwrap_dek(
        active,
        &parts.wrap_nonce,
        parts.wrapped_dek,
        ENVELOPE_WRAP_AAD,
    ) {
        let cipher = cipher_for(&dek)?;
        cipher
            .decrypt(
                &Nonce::from(parts.body_nonce),
                aes_gcm::aead::Payload {
                    msg: parts.body_ct,
                    aad: &body_aad,
                },
            )
            .map_err(|_| CryptoError::Corrupt)?;
        return Ok(RewrapOutcome::Unchanged);
    }
    for master in key.previous_keys() {
        let Ok(dek) = unwrap_dek(
            master,
            &parts.wrap_nonce,
            parts.wrapped_dek,
            ENVELOPE_WRAP_AAD,
        ) else {
            continue;
        };
        let cipher = cipher_for(&dek)?;
        cipher
            .decrypt(
                &Nonce::from(parts.body_nonce),
                aes_gcm::aead::Payload {
                    msg: parts.body_ct,
                    aad: &body_aad,
                },
            )
            .map_err(|_| CryptoError::Corrupt)?;
        let wrap_nonce = fresh_bytes::<NONCE_LEN>()?;
        let wrapped_dek = wrap_dek(active, &dek, &wrap_nonce, ENVELOPE_WRAP_AAD)?;
        let mut out = Vec::with_capacity(ENVELOPE_HEADER_LEN + parts.body_ct.len());
        out.extend_from_slice(&ENVELOPE_MAGIC);
        out.extend_from_slice(&wrap_nonce);
        out.extend_from_slice(&wrapped_dek);
        out.extend_from_slice(&parts.body_nonce);
        out.extend_from_slice(parts.body_ct);
        return Ok(RewrapOutcome::Rewrapped(out));
    }
    Err(CryptoError::Corrupt)
}

/// Migrates one stored scalar/AAD ciphertext to the active master key.
///
/// Envelope objects only get a new wrapped DEK; the body ciphertext and its
/// nonce are preserved after authentication is verified. Legacy objects are
/// opened under the keyring and re-sealed into an envelope under the active
/// key. Plaintext never leaves this function.
pub fn rewrap(
    key: &crate::config::SecretKey,
    sealed: &[u8],
    aad: &[u8],
) -> Result<RewrapOutcome, CryptoError> {
    if sealed.starts_with(&ENVELOPE_MAGIC) {
        if let Some(parts) = parse_envelope(sealed) {
            match rewrap_envelope(key, &parts, aad) {
                Ok(outcome) => return Ok(outcome),
                Err(CryptoError::Corrupt) => {
                    if let Ok(plain) = open_legacy_any(key, sealed, aad) {
                        let out = seal_envelope(key.active_key(), &plain, aad)?;
                        return Ok(RewrapOutcome::Migrated(out));
                    }
                    return Err(CryptoError::Corrupt);
                }
                Err(other) => return Err(other),
            }
        }
    }
    let plain = open_legacy_any(key, sealed, aad)?;
    let out = seal_envelope(key.active_key(), &plain, aad)?;
    Ok(RewrapOutcome::Migrated(out))
}

/// Migrates a coordinate-bound ciphertext that may predate AAD binding.
///
/// Vault fields written before the AAD upgrade (importer-forwarded rows) open
/// through the no-AAD fallback. A ciphertext that opens with `aad` is rewrapped
/// or migrated within that AAD; one that only opens without AAD is re-sealed
/// bound to `aad` under the active key, so the next read needs the coordinate.
pub fn rewrap_to_aad(
    key: &crate::config::SecretKey,
    sealed: &[u8],
    aad: &[u8],
) -> Result<RewrapOutcome, CryptoError> {
    match rewrap(key, sealed, aad) {
        Ok(outcome) => Ok(outcome),
        Err(CryptoError::Corrupt) => {
            let plain = open(key, sealed)?;
            let out = seal_envelope(key.active_key(), &plain, aad)?;
            Ok(RewrapOutcome::Migrated(out))
        }
        Err(other) => Err(other),
    }
}

/// Fresh identifier for a stored secret row.
pub fn new_id() -> Uuid {
    Uuid::now_v7()
}

// ---------------------------------------------------------------------------
// Chunked file framing: true streaming decryption for vault documents.
//
// FORMAT V2 ("MRDV2", legacy, still readable):
//   header (25 bytes) = magic "MRDV2" (5) || nonce_prefix (8, random)
//                       || plaintext_len (u64 BE) || chunk_size (u32 BE)
//   body              = per-chunk ciphertexts, one after another.
//
// FORMAT V3 ("MRDV3", envelope):
//   common (25 bytes) = magic "MRDV3" (5) || nonce_prefix (8, random)
//                       || plaintext_len (u64 BE) || chunk_size (u32 BE)
//   wrap              = wrap_nonce (12) || wrapped_dek (32 + 16 tag)
//   header (85 bytes) = common || wrap
//   body              = per-chunk ciphertexts encrypted under the object DEK.
//
// Per chunk i (0-based, nonce-derived):
//   nonce_i = nonce_prefix || u32 BE i          (unique — 2^32 chunk space)
//   aad_i   = base_aad || common || u32 BE i    (coordinate-, order- and
//                                               header-binding; common is 25
//                                               bytes in both formats)
//   ct_i    = AES-256-GCM(plaintext chunk i)    (ct includes the 16-byte
//                                               GCM tag, aead-crates
//                                               encrypt output)
//
// Authentication properties:
// * the common header is AAD of EVERY chunk — plaintext_len, chunk_size, and
//   the prefix cannot be forged or transplanted without breaking all chunks;
// * the chunk index is AAD — chunks cannot be reordered or replayed into
//   another index;
// * the base_aad `(org_id, record_id)` rides every chunk, so frames stay
//   coordinate-bound exactly like the legacy single-envelope seal;
// * truncation is caught at finish(): produced plaintext must equal the
//   authenticated `plaintext_len`;
// * in V3 the wrapped DEK authenticates the common header through its wrap
//   AAD, and rewrapping the DEK under a new master key does not change the
//   common header, so the body chunks stay valid without re-encryption;
// * the 12-byte nonce is fresh per object (8 random prefix || 4-byte
//   chunk counter) — no 96-bit-limit construction.
// ---------------------------------------------------------------------------

/// Legacy framed-file magic `MRDV2`. Reads accept it; new writes use
/// [`STREAM_ENVELOPE_MAGIC`].
pub const STREAM_MAGIC: [u8; 5] = *b"MRDV2";
/// Envelope framed-file magic `MRDV3`.
pub const STREAM_ENVELOPE_MAGIC: [u8; 5] = *b"MRDV3";
const STREAM_COMMON_HEADER_LEN: usize = 25;
const STREAM_HEADER_LEN: usize = STREAM_COMMON_HEADER_LEN;
/// Length of the envelope file-frame header (common 25 + wrap nonce 12 +
/// wrapped DEK 48).
pub const STREAM_ENVELOPE_HEADER_LEN: usize =
    STREAM_COMMON_HEADER_LEN + NONCE_LEN + WRAPPED_DEK_LEN;
const STREAM_WRAP_AAD_PREFIX: &[u8] = b"MRDV3:wrap";
const CHUNK_PLAIN: usize = 64 * 1024;

/// True when the 5-byte prefix is a known framed-file magic.
#[must_use]
pub fn is_stream_magic(prefix: &[u8]) -> bool {
    prefix == STREAM_MAGIC || prefix == STREAM_ENVELOPE_MAGIC
}

/// The header length for a framed-file magic, or `None` for an unknown one.
#[must_use]
pub fn stream_header_len(prefix: &[u8]) -> Option<usize> {
    if prefix == STREAM_MAGIC {
        Some(STREAM_HEADER_LEN)
    } else if prefix == STREAM_ENVELOPE_MAGIC {
        Some(STREAM_ENVELOPE_HEADER_LEN)
    } else {
        None
    }
}

/// AAD length of the shared route builder `file_aad()` (36-hex org +
/// 36-hex record + separator): carried here only for capacity pre-sizing,
/// the route's builder stays authoritative.
pub fn base_file_aad_len() -> usize {
    73
}

fn chunk_count_for(plain_len: u64, chunk_size: u32) -> u32 {
    if plain_len == 0 {
        1
    } else {
        u32::try_from(
            plain_len
                .saturating_sub(1)
                .saturating_div(u64::from(chunk_size))
                + 1,
        )
        .unwrap_or(u32::MAX)
    }
}

fn chunk_start(plain_len: u64, chunk_size: u32, chunk: u32) -> usize {
    let start = u64::from(chunk).saturating_mul(u64::from(chunk_size));
    usize::try_from(start.min(plain_len)).unwrap_or(usize::MAX)
}

fn chunk_nonce(prefix: &[u8; 8], chunk: u32) -> [u8; 12] {
    let mut n = [0u8; 12];
    n[..8].copy_from_slice(prefix);
    n[8..].copy_from_slice(&chunk.to_be_bytes());
    n
}

fn parse_stream_common(header: &[u8]) -> Result<([u8; 8], u64, u32), CryptoError> {
    if header.len() < STREAM_COMMON_HEADER_LEN {
        return Err(CryptoError::Corrupt);
    }
    let mut prefix = [0u8; 8];
    prefix.copy_from_slice(&header[5..13]);
    let plain_len = u64::from_be_bytes(
        header[13..21]
            .try_into()
            .map_err(|_| CryptoError::Corrupt)?,
    );
    let chunk_size = u32::from_be_bytes(
        header[21..25]
            .try_into()
            .map_err(|_| CryptoError::Corrupt)?,
    );
    if chunk_size == 0 {
        return Err(CryptoError::Corrupt);
    }
    Ok((prefix, plain_len, chunk_size))
}

fn stream_wrap_aad(common: &[u8]) -> Vec<u8> {
    let mut aad = Vec::with_capacity(STREAM_WRAP_AAD_PREFIX.len() + common.len());
    aad.extend_from_slice(STREAM_WRAP_AAD_PREFIX);
    aad.extend_from_slice(common);
    aad
}

/// Seals `plaintext` into an `[MRDV3]` envelope frame bound to `base_aad`
/// (the PUT file path's AAD of `(org_id, record_id)`).
pub fn seal_file_frame(
    key: &crate::config::SecretKey,
    plaintext: &[u8],
    base_aad: &[u8],
) -> Result<Vec<u8>, CryptoError> {
    let active = key.active_key();
    let chunk_size = CHUNK_PLAIN as u32;
    let plain_len = plaintext.len() as u64;
    let total = chunk_count_for(plain_len, chunk_size);
    let fresh = fresh_bytes::<NONCE_LEN>()?;
    let mut prefix = [0u8; 8];
    prefix.copy_from_slice(&fresh[..8]);

    let mut common = Vec::with_capacity(STREAM_COMMON_HEADER_LEN);
    common.extend_from_slice(&STREAM_ENVELOPE_MAGIC);
    common.extend_from_slice(&prefix);
    common.extend_from_slice(&plain_len.to_be_bytes());
    common.extend_from_slice(&chunk_size.to_be_bytes());
    debug_assert_eq!(common.len(), STREAM_COMMON_HEADER_LEN);

    let dek = fresh_bytes::<DEK_LEN>()?;
    let wrap_nonce = fresh_bytes::<NONCE_LEN>()?;
    let wrap_aad = stream_wrap_aad(&common);
    let wrapped_dek = wrap_dek(active, &dek, &wrap_nonce, &wrap_aad)?;

    let cipher = cipher_for(&dek)?;
    #[allow(clippy::cast_possible_truncation)]
    let mut out = Vec::with_capacity(
        STREAM_ENVELOPE_HEADER_LEN + plaintext.len() + total as usize * GCM_TAG_LEN,
    );
    out.extend_from_slice(&common);
    out.extend_from_slice(&wrap_nonce);
    out.extend_from_slice(&wrapped_dek);
    debug_assert_eq!(out.len(), STREAM_ENVELOPE_HEADER_LEN);

    let aad_cap = base_aad.len() + common.len() + 4;
    let mut aad = Vec::with_capacity(aad_cap);
    aad.extend_from_slice(base_aad);
    aad.extend_from_slice(&common);
    let base_len = aad.len();
    for chunk in 0..total {
        aad.truncate(base_len);
        aad.extend_from_slice(&chunk.to_be_bytes());
        let from = chunk_start(plain_len, chunk_size, chunk);
        let to = match chunk.checked_add(1) {
            Some(next) if next < total => chunk_start(plain_len, chunk_size, next),
            _ => plain_len as usize,
        };
        let plain = &plaintext[from..to];
        let ct = cipher
            .encrypt(
                &Nonce::from(chunk_nonce(&prefix, chunk)),
                aes_gcm::aead::Payload {
                    msg: plain,
                    aad: aad.as_slice(),
                },
            )
            .map_err(|e| CryptoError::Backend(e.to_string()))?;
        out.extend_from_slice(&ct);
    }
    Ok(out)
}

/// Streaming decryptor for `[MRDV2]` and `[MRDV3]` file frames: feed
/// ciphertext bytes (any slicing — store chunks never align with frame
/// chunks); each `feed` call decrypts and returns the next chunk of plaintext
/// as soon as one whole envelope chunk is buffered. Finish with
/// [`Self::finish`] after the credential stream ends, confirming the produced
/// length equals the authenticated header length.
pub struct OpenStream {
    key: crate::config::SecretKey,
    base_aad: Vec<u8>,
    prefix: [u8; 8],
    plain_len: u64,
    chunk_size: u32,
    total: u32,
    next_chunk: u32,
    buf: Vec<u8>,
    produced: u64,
    header_read: bool,
    envelope_cipher: Option<Aes256Gcm>,
}

impl OpenStream {
    #[must_use]
    pub fn new(key: crate::config::SecretKey, base_aad: Vec<u8>) -> Self {
        Self {
            key,
            base_aad,
            prefix: [0u8; 8],
            plain_len: 0,
            chunk_size: 0,
            total: 0,
            next_chunk: 0,
            buf: Vec::new(),
            produced: 0,
            header_read: false,
            envelope_cipher: None,
        }
    }

    fn open_header(&mut self) -> Result<(), CryptoError> {
        if self.buf.len() < STREAM_MAGIC.len() {
            return Ok(());
        }
        let header_len =
            stream_header_len(&self.buf[..STREAM_MAGIC.len()]).ok_or(CryptoError::Corrupt)?;
        if self.buf.len() < header_len {
            return Ok(());
        }
        let (prefix, plain_len, chunk_size) =
            parse_stream_common(&self.buf[..STREAM_COMMON_HEADER_LEN])?;
        self.prefix = prefix;
        self.plain_len = plain_len;
        self.chunk_size = chunk_size;
        self.total = chunk_count_for(plain_len, chunk_size);
        // Both formats authenticate chunks with base_aad || common || index.
        self.base_aad
            .extend_from_slice(&self.buf[..STREAM_COMMON_HEADER_LEN]);
        if header_len == STREAM_ENVELOPE_HEADER_LEN {
            let mut wrap_nonce = [0u8; NONCE_LEN];
            wrap_nonce.copy_from_slice(
                &self.buf[STREAM_COMMON_HEADER_LEN..STREAM_COMMON_HEADER_LEN + NONCE_LEN],
            );
            let wrapped_dek =
                &self.buf[STREAM_COMMON_HEADER_LEN + NONCE_LEN..STREAM_ENVELOPE_HEADER_LEN];
            let wrap_aad = stream_wrap_aad(&self.buf[..STREAM_COMMON_HEADER_LEN]);
            let mut dek = None;
            for master in self.key.key_candidates() {
                if let Ok(found) = unwrap_dek(master, &wrap_nonce, wrapped_dek, &wrap_aad) {
                    dek = Some(found);
                    break;
                }
            }
            let dek = dek.ok_or(CryptoError::Corrupt)?;
            self.envelope_cipher = Some(cipher_for(&dek)?);
        }
        self.buf.drain(..header_len);
        self.header_read = true;
        Ok(())
    }

    /// `Ok(None)` — no whole chunk is buffered yet; push more ciphertext.
    pub fn feed(&mut self, ct: &[u8]) -> Result<Option<Vec<u8>>, CryptoError> {
        self.buf.extend_from_slice(ct);
        if !self.header_read {
            self.open_header()?;
            if !self.header_read {
                return Ok(None);
            }
        }
        if self.next_chunk >= self.total {
            return Ok(None);
        }
        // The LAST chunk's plaintext length comes from the header
        // (plain_len - consumed); the expected CIPHERTEXT length is
        // exactly that + the GCM tag — the final chunk is only
        // decryptable once whole, everything else is exact-sized.
        let is_last = self.next_chunk + 1 == self.total;
        let expect_plain = if is_last {
            self.plain_len
                .saturating_sub(u64::from(self.next_chunk) * u64::from(self.chunk_size))
        } else {
            u64::from(self.chunk_size)
        };
        let span = expect_plain as usize + GCM_TAG_LEN;
        if self.buf.len() < span {
            return Ok(None);
        }
        let ct_chunk: Vec<u8> = self.buf.drain(..span).collect();
        let mut aad = Vec::with_capacity(self.base_aad.len() + 4);
        aad.extend_from_slice(&self.base_aad);
        aad.extend_from_slice(&self.next_chunk.to_be_bytes());
        let nonce = Nonce::from(chunk_nonce(&self.prefix, self.next_chunk));
        let plain = if let Some(cipher) = &self.envelope_cipher {
            cipher
                .decrypt(
                    &nonce,
                    aes_gcm::aead::Payload {
                        msg: ct_chunk.as_ref(),
                        aad: aad.as_slice(),
                    },
                )
                .map_err(|_| CryptoError::Corrupt)?
        } else {
            let mut opened = None;
            for master in self.key.key_candidates() {
                let cipher = cipher_for(master)?;
                if let Ok(plain) = cipher.decrypt(
                    &nonce,
                    aes_gcm::aead::Payload {
                        msg: ct_chunk.as_ref(),
                        aad: aad.as_slice(),
                    },
                ) {
                    opened = Some(plain);
                    break;
                }
            }
            opened.ok_or(CryptoError::Corrupt)?
        };
        if plain.len() as u64 != expect_plain {
            return Err(CryptoError::Corrupt);
        }
        self.produced += plain.len() as u64;
        self.next_chunk += 1;
        Ok(Some(plain))
    }

    #[must_use]
    pub fn produced_len(&self) -> u64 {
        self.produced
    }

    /// Steals any trailing buffered bytes: after the store stream ends,
    /// bytes beyond the authenticated length are tampering.
    pub fn finish(&mut self) -> Result<(), CryptoError> {
        if !self.header_read || self.produced != self.plain_len || !self.buf.is_empty() {
            return Err(CryptoError::Corrupt);
        }
        Ok(())
    }
}

fn open_stream_all(
    key: &crate::config::SecretKey,
    sealed: &[u8],
    base_aad: &[u8],
) -> Result<Vec<u8>, CryptoError> {
    let mut decryptor = OpenStream::new(key.clone(), base_aad.to_vec());
    let mut produced = Vec::new();
    for slice in sealed.chunks(16 * 1024) {
        if let Some(chunk) = decryptor.feed(slice)? {
            produced.extend_from_slice(&chunk);
        }
        while let Some(chunk) = decryptor.feed(&[])? {
            produced.extend_from_slice(&chunk);
        }
    }
    while let Some(chunk) = decryptor.feed(&[])? {
        produced.extend_from_slice(&chunk);
    }
    decryptor.finish()?;
    Ok(produced)
}

fn verify_stream(
    key: &crate::config::SecretKey,
    sealed: &[u8],
    base_aad: &[u8],
) -> Result<(), CryptoError> {
    let mut decryptor = OpenStream::new(key.clone(), base_aad.to_vec());
    for slice in sealed.chunks(16 * 1024) {
        let _ = decryptor.feed(slice)?;
        while decryptor.feed(&[])?.is_some() {}
    }
    while decryptor.feed(&[])?.is_some() {}
    decryptor.finish()
}

struct StreamEnvelopeHeader<'a> {
    common: &'a [u8],
    wrap_nonce: [u8; NONCE_LEN],
    wrapped_dek: &'a [u8],
}

fn parse_stream_envelope_header(frame: &[u8]) -> Result<StreamEnvelopeHeader<'_>, CryptoError> {
    if frame.len() < STREAM_ENVELOPE_HEADER_LEN
        || frame[..STREAM_ENVELOPE_MAGIC.len()] != STREAM_ENVELOPE_MAGIC
    {
        return Err(CryptoError::Corrupt);
    }
    let common = &frame[..STREAM_COMMON_HEADER_LEN];
    parse_stream_common(common)?;
    let mut wrap_nonce = [0u8; NONCE_LEN];
    wrap_nonce
        .copy_from_slice(&frame[STREAM_COMMON_HEADER_LEN..STREAM_COMMON_HEADER_LEN + NONCE_LEN]);
    let wrapped_dek = &frame[STREAM_COMMON_HEADER_LEN + NONCE_LEN..STREAM_ENVELOPE_HEADER_LEN];
    Ok(StreamEnvelopeHeader {
        common,
        wrap_nonce,
        wrapped_dek,
    })
}

/// Migrates one stored vault document to the active master key.
///
/// `MRDV3` frames get a new wrapped DEK while the body stays byte-for-byte
/// unchanged. Legacy `MRDV2` frames and legacy single-envelope files are
/// opened under the keyring and re-sealed as an `MRDV3` frame under the
/// active key. Plaintext never leaves this function.
pub fn rewrap_file(
    key: &crate::config::SecretKey,
    sealed: &[u8],
    base_aad: &[u8],
) -> Result<RewrapOutcome, CryptoError> {
    if sealed.starts_with(&STREAM_ENVELOPE_MAGIC) {
        let header = parse_stream_envelope_header(sealed)?;
        verify_stream(key, sealed, base_aad)?;
        let wrap_aad = stream_wrap_aad(header.common);
        let active = key.active_key();
        if unwrap_dek(active, &header.wrap_nonce, header.wrapped_dek, &wrap_aad).is_ok() {
            return Ok(RewrapOutcome::Unchanged);
        }
        let mut dek = None;
        for master in key.previous_keys() {
            if let Ok(found) = unwrap_dek(master, &header.wrap_nonce, header.wrapped_dek, &wrap_aad)
            {
                dek = Some(found);
                break;
            }
        }
        let dek = dek.ok_or(CryptoError::Corrupt)?;
        let wrap_nonce = fresh_bytes::<NONCE_LEN>()?;
        let wrapped_dek = wrap_dek(active, &dek, &wrap_nonce, &wrap_aad)?;
        let mut out = Vec::with_capacity(sealed.len());
        out.extend_from_slice(header.common);
        out.extend_from_slice(&wrap_nonce);
        out.extend_from_slice(&wrapped_dek);
        out.extend_from_slice(&sealed[STREAM_ENVELOPE_HEADER_LEN..]);
        return Ok(RewrapOutcome::Rewrapped(out));
    }
    if sealed.starts_with(&STREAM_MAGIC) {
        let plain = open_stream_all(key, sealed, base_aad)?;
        let out = seal_file_frame(key, &plain, base_aad)?;
        return Ok(RewrapOutcome::Migrated(out));
    }
    let plain = open_value(key, sealed, base_aad)?;
    let out = seal_file_frame(key, &plain, base_aad)?;
    Ok(RewrapOutcome::Migrated(out))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn key() -> crate::config::SecretKey {
        crate::config::SecretKey::new([7u8; 32])
    }

    fn keyring(active: [u8; 32], previous: &[[u8; 32]]) -> crate::config::SecretKey {
        crate::config::SecretKey::with_previous(active, previous.to_vec())
    }

    fn legacy_seal(active: &[u8; 32], plaintext: &[u8]) -> Vec<u8> {
        let cipher = cipher_for(active).unwrap();
        let nonce = fresh_bytes::<NONCE_LEN>().unwrap();
        let ct = cipher
            .encrypt(&Nonce::from(nonce), plaintext)
            .expect("legacy seal");
        let mut out = Vec::with_capacity(NONCE_LEN + ct.len());
        out.extend_from_slice(&nonce);
        out.extend_from_slice(&ct);
        out
    }

    fn legacy_seal_aad(active: &[u8; 32], plaintext: &[u8], aad: &[u8]) -> Vec<u8> {
        let cipher = cipher_for(active).unwrap();
        let nonce = fresh_bytes::<NONCE_LEN>().unwrap();
        let ct = cipher
            .encrypt(
                &Nonce::from(nonce),
                aes_gcm::aead::Payload {
                    msg: plaintext,
                    aad,
                },
            )
            .expect("legacy seal");
        let mut out = Vec::with_capacity(NONCE_LEN + ct.len());
        out.extend_from_slice(&nonce);
        out.extend_from_slice(&ct);
        out
    }

    #[test]
    fn seal_open_roundtrip() {
        let sealed = seal(&key(), b"top-secret-value").unwrap();
        assert_ne!(sealed, b"top-secret-value");
        assert!(sealed.starts_with(&ENVELOPE_MAGIC));
        assert_eq!(open(&key(), &sealed).unwrap(), b"top-secret-value");
    }

    #[test]
    fn tampered_ciphertext_is_rejected() {
        let mut sealed = seal(&key(), b"payload").unwrap();
        let last = sealed.len() - 1;
        sealed[last] ^= 0xFF;
        assert!(matches!(open(&key(), &sealed), Err(CryptoError::Corrupt)));
    }

    #[test]
    fn wrong_key_is_rejected() {
        let sealed = seal(&key(), b"payload").unwrap();
        let other = crate::config::SecretKey::new([9u8; 32]);
        assert!(matches!(open(&other, &sealed), Err(CryptoError::Corrupt)));
    }

    #[test]
    fn fresh_dek_and_nonces_per_seal() {
        let a = seal(&key(), b"same").unwrap();
        let b = seal(&key(), b"same").unwrap();
        assert_ne!(a, b, "fresh DEK and nonces must differ per seal");
        assert_ne!(a[17..65], b[17..65], "wrapped DEK must be fresh per object");
    }

    #[test]
    fn legacy_scalar_opens_under_active_and_previous() {
        let old = [3u8; 32];
        let new = [4u8; 32];
        let legacy = legacy_seal(&old, b"legacy-secret");
        assert_eq!(open(&keyring(old, &[]), &legacy).unwrap(), b"legacy-secret");
        assert_eq!(
            open(&keyring(new, &[old]), &legacy).unwrap(),
            b"legacy-secret"
        );
        assert!(matches!(
            open(&keyring(new, &[]), &legacy),
            Err(CryptoError::Corrupt)
        ));
        assert!(matches!(
            open(&keyring(new, &[[5u8; 32]]), &legacy),
            Err(CryptoError::Corrupt)
        ));
    }

    #[test]
    fn legacy_aad_opens_with_aad_and_refuses_wrong_aad() {
        let old = [3u8; 32];
        let new = [4u8; 32];
        let legacy = legacy_seal_aad(&old, b"bound", b"coordinate");
        let ring = keyring(new, &[old]);
        assert_eq!(
            open_with_aad(&ring, &legacy, b"coordinate").unwrap(),
            b"bound"
        );
        assert!(matches!(
            open_with_aad(&ring, &legacy, b"other"),
            Err(CryptoError::Corrupt)
        ));
        assert!(matches!(open(&ring, &legacy), Err(CryptoError::Corrupt)));
    }

    #[test]
    fn envelope_previous_generation_opens_under_new_keyring() {
        let old = [3u8; 32];
        let new = [4u8; 32];
        let sealed = seal(&keyring(old, &[]), b"wrapped-by-old").unwrap();
        let ring = keyring(new, &[old]);
        assert_eq!(open(&ring, &sealed).unwrap(), b"wrapped-by-old");
        assert!(matches!(
            open(&keyring(new, &[]), &sealed),
            Err(CryptoError::Corrupt)
        ));
        // New writes always use the active (new) key.
        let fresh = seal(&ring, b"new-write").unwrap();
        assert_eq!(open(&keyring(new, &[]), &fresh).unwrap(), b"new-write");
        assert!(matches!(open(&keyring(old, &[new]), &fresh).is_ok(), true));
    }

    #[test]
    fn envelope_aad_is_bound_and_tamper_refused() {
        let ring = keyring([4u8; 32], &[[3u8; 32]]);
        let sealed = seal_with_aad(&ring, b"field-value", b"secret_field:org:rec:secret").unwrap();
        assert_eq!(
            open_with_aad(&ring, &sealed, b"secret_field:org:rec:secret").unwrap(),
            b"field-value"
        );
        assert!(matches!(
            open_with_aad(&ring, &sealed, b"secret_field:org:rec:notes"),
            Err(CryptoError::Corrupt)
        ));
        assert!(matches!(open(&ring, &sealed), Err(CryptoError::Corrupt)));

        for pos in [0usize, 6, 18, 40, ENVELOPE_HEADER_LEN - 1, sealed.len() - 1] {
            let mut tampered = sealed.clone();
            tampered[pos] ^= 0x01;
            assert!(
                matches!(
                    open_with_aad(&ring, &tampered, b"secret_field:org:rec:secret"),
                    Err(CryptoError::Corrupt)
                ),
                "tamper at byte {pos} must fail closed"
            );
        }
    }

    #[test]
    fn envelope_body_cannot_be_transplanted_between_objects() {
        let ring = keyring([4u8; 32], &[]);
        let a = seal(&ring, b"alpha").unwrap();
        let b = seal(&ring, b"beta").unwrap();
        // Keep A's wrapped DEK but B's body; the body is encrypted under a
        // different DEK, so it cannot authenticate.
        let mut spliced = a[..65].to_vec();
        spliced.extend_from_slice(&b[65..]);
        assert!(matches!(open(&ring, &spliced), Err(CryptoError::Corrupt)));
    }

    #[test]
    fn mixed_generations_open_and_rewrap_under_multiple_previous_keys() {
        let gen1 = [1u8; 32];
        let gen2 = [2u8; 32];
        let gen3 = [3u8; 32];
        let ring = keyring(gen3, &[gen2, gen1]);
        let legacy = legacy_seal(&gen1, b"oldest");
        let middle = seal_with_aad(&keyring(gen2, &[]), b"middle", b"aad").unwrap();
        let newest = seal(&ring, b"newest").unwrap();
        assert_eq!(open(&ring, &legacy).unwrap(), b"oldest");
        assert_eq!(open_with_aad(&ring, &middle, b"aad").unwrap(), b"middle");
        assert_eq!(open(&ring, &newest).unwrap(), b"newest");
        assert!(matches!(
            open(&keyring(gen3, &[gen1]), &middle),
            Err(CryptoError::Corrupt)
        ));
        let migrated = rewrap(&ring, &legacy, &[]).unwrap().into_changed().unwrap();
        let rewrapped = rewrap(&ring, &middle, b"aad")
            .unwrap()
            .into_changed()
            .unwrap();
        let active_only = keyring(gen3, &[]);
        assert_eq!(open(&active_only, &migrated).unwrap(), b"oldest");
        assert_eq!(
            open_with_aad(&active_only, &rewrapped, b"aad").unwrap(),
            b"middle"
        );
    }

    #[test]
    fn rewrap_migrates_legacy_and_rewraps_envelope() {
        let old = [3u8; 32];
        let new = [4u8; 32];
        let ring = keyring(new, &[old]);
        let legacy = legacy_seal_aad(&old, b"old-legacy", b"aad");
        let migrated = rewrap(&ring, &legacy, b"aad").unwrap();
        let bytes = match migrated {
            RewrapOutcome::Migrated(bytes) => bytes,
            other => panic!("expected migration, got {other:?}"),
        };
        assert!(bytes.starts_with(&ENVELOPE_MAGIC));
        assert_eq!(open_with_aad(&ring, &bytes, b"aad").unwrap(), b"old-legacy");
        assert_eq!(
            rewrap(&ring, &bytes, b"aad").unwrap(),
            RewrapOutcome::Unchanged
        );

        let old_env = seal_with_aad(&keyring(old, &[]), b"old-envelope", b"aad").unwrap();
        let rewrapped = rewrap(&ring, &old_env, b"aad").unwrap();
        let bytes = match rewrapped {
            RewrapOutcome::Rewrapped(bytes) => bytes,
            other => panic!("expected rewrap, got {other:?}"),
        };
        assert_eq!(bytes[65..], old_env[65..], "body must stay byte-identical");
        assert_eq!(
            open_with_aad(&ring, &bytes, b"aad").unwrap(),
            b"old-envelope"
        );
        assert_eq!(
            open_with_aad(&keyring(new, &[]), &bytes, b"aad").unwrap(),
            b"old-envelope"
        );
    }

    #[test]
    fn rewrap_to_aad_binds_legacy_no_aad_rows_to_their_coordinate() {
        let old = [3u8; 32];
        let new = [4u8; 32];
        let ring = keyring(new, &[old]);
        let legacy_no_aad = legacy_seal(&old, b"importer-row");
        let outcome = rewrap_to_aad(&ring, &legacy_no_aad, b"coordinate").unwrap();
        let bytes = match outcome {
            RewrapOutcome::Migrated(bytes) => bytes,
            other => panic!("expected migration, got {other:?}"),
        };
        assert_eq!(
            open_with_aad(&keyring(new, &[]), &bytes, b"coordinate").unwrap(),
            b"importer-row"
        );
        assert!(open(&keyring(new, &[]), &bytes).is_err());
        assert!(matches!(
            rewrap_to_aad(&ring, &bytes, b"other-coordinate"),
            Err(CryptoError::Corrupt)
        ));
        assert_eq!(
            rewrap_to_aad(&ring, &bytes, b"coordinate").unwrap(),
            RewrapOutcome::Unchanged
        );
    }

    #[test]
    fn rewrap_refuses_tamper_and_missing_previous() {
        let old = [3u8; 32];
        let new = [4u8; 32];
        let sealed = seal_with_aad(&keyring(old, &[]), b"secret", b"aad").unwrap();
        assert!(matches!(
            rewrap(&keyring(new, &[]), &sealed, b"aad"),
            Err(CryptoError::Corrupt)
        ));
        let mut tampered = sealed;
        let last = tampered.len() - 1;
        tampered[last] ^= 0xFF;
        assert!(matches!(
            rewrap(&keyring(new, &[old]), &tampered, b"aad"),
            Err(CryptoError::Corrupt)
        ));
    }

    #[test]
    fn file_frame_roundtrip_exact_multi_of_64k() {
        let key = key();
        let base_aad = file_aad();
        let plain = vec![b'Q'; 4 * 64 * 1024];
        let frame = seal_file_frame(&key, &plain, &base_aad).unwrap();
        let mut decryptor = OpenStream::new(key, base_aad);
        let mut produced = decryptor.feed(&frame).unwrap().unwrap();
        while let Ok(Some(chunk)) = decryptor.feed(&[]) {
            produced.extend_from_slice(&chunk);
        }
        decryptor.finish().unwrap();
        assert_eq!(produced, plain);
    }

    #[test]
    fn nonces_are_fresh_per_seal() {
        let a = seal(&key(), b"same").unwrap();
        let b = seal(&key(), b"same").unwrap();
        assert_ne!(a, b, "nonce reuse would break GCM security");
    }

    /// Byte-range swap helper for tamper tests: moves range
    /// [a..a+len) up to [b..b+len) (callers guarantee a+len <= b).
    fn swap_ranges(bytes: &mut [u8], a: usize, b: usize, len: usize) -> Result<(), ()> {
        if bytes.len() < b + len || a + len > b {
            return Err(());
        }
        let (left, right) = bytes.split_at_mut(b);
        left[a..a + len].swap_with_slice(&mut right[..len]);
        Ok(())
    }

    fn file_aad() -> Vec<u8> {
        // The route's shared builder `file_aad()` shape: two 36-char
        // hex uuids (76 bytes in total keyed by the route).
        format!("{:>036}{:>036}", "org", "record").into_bytes()
    }

    fn stream_decrypt_all(
        key: &crate::config::SecretKey,
        base_aad: Vec<u8>,
        frame: &[u8],
        feed_size: usize,
    ) -> Result<Vec<u8>, CryptoError> {
        let mut decryptor = OpenStream::new(key.clone(), base_aad);
        let mut produced = Vec::new();
        for slice in frame.chunks(feed_size.max(1)) {
            if let Some(chunk) = decryptor.feed(slice)? {
                produced.extend_from_slice(&chunk);
            }
        }
        while let Some(chunk) = decryptor.feed(&[])? {
            produced.extend_from_slice(&chunk);
        }
        decryptor.finish()?;
        Ok(produced)
    }

    fn legacy_mrdv2_frame(active: &[u8; 32], plaintext: &[u8], base_aad: &[u8]) -> Vec<u8> {
        let chunk_size = CHUNK_PLAIN as u32;
        let plain_len = plaintext.len() as u64;
        let total = chunk_count_for(plain_len, chunk_size);
        let fresh = fresh_bytes::<NONCE_LEN>().unwrap();
        let mut prefix = [0u8; 8];
        prefix.copy_from_slice(&fresh[..8]);
        let mut header = Vec::with_capacity(STREAM_HEADER_LEN);
        header.extend_from_slice(&STREAM_MAGIC);
        header.extend_from_slice(&prefix);
        header.extend_from_slice(&plain_len.to_be_bytes());
        header.extend_from_slice(&chunk_size.to_be_bytes());
        let cipher = cipher_for(active).unwrap();
        let mut out = Vec::new();
        out.extend_from_slice(&header);
        let mut aad = Vec::new();
        aad.extend_from_slice(base_aad);
        aad.extend_from_slice(&header);
        let base_len = aad.len();
        for chunk in 0..total {
            aad.truncate(base_len);
            aad.extend_from_slice(&chunk.to_be_bytes());
            let from = chunk_start(plain_len, chunk_size, chunk);
            let to = match chunk.checked_add(1) {
                Some(next) if next < total => chunk_start(plain_len, chunk_size, next),
                _ => plain_len as usize,
            };
            let ct = cipher
                .encrypt(
                    &Nonce::from(chunk_nonce(&prefix, chunk)),
                    aes_gcm::aead::Payload {
                        msg: &plaintext[from..to],
                        aad: aad.as_slice(),
                    },
                )
                .expect("legacy frame chunk");
            out.extend_from_slice(&ct);
        }
        out
    }

    #[test]
    fn file_frame_roundtrip_multi_chunk() {
        let key = key();
        let base_aad = file_aad();
        let mut plain = Vec::new();
        for i in 0..70_000u32 {
            plain.extend_from_slice(format!("block-{i};").as_bytes());
        }
        let frame = seal_file_frame(&key, &plain, &base_aad).unwrap();
        assert_eq!(
            &frame[..5],
            &STREAM_ENVELOPE_MAGIC,
            "new frames must open with the envelope magic"
        );
        // Feed store-chunk style: odd slicing far off the 64KiB body
        // chunks forces the buffered path many times.
        let round = stream_decrypt_all(&key, base_aad.clone(), &frame, 1000).unwrap();
        assert_eq!(round, plain);
        // Feed again but SPREAD apart bigger than the cipher chunk.
        let bigger = stream_decrypt_all(&key, base_aad, &frame, 2_000_000).unwrap();
        assert_eq!(bigger, plain);
    }

    #[test]
    fn file_frame_legacy_mrdv2_opens_under_active_and_previous() {
        let old = [3u8; 32];
        let new = [4u8; 32];
        let base_aad = file_aad();
        let plain = vec![b'L'; 90_000];
        let frame = legacy_mrdv2_frame(&old, &plain, &base_aad);
        assert_eq!(
            stream_decrypt_all(&keyring(old, &[]), base_aad.clone(), &frame, 777).unwrap(),
            plain
        );
        assert_eq!(
            stream_decrypt_all(&keyring(new, &[old]), base_aad.clone(), &frame, 777).unwrap(),
            plain
        );
        assert!(stream_decrypt_all(&keyring(new, &[]), base_aad, &frame, 777).is_err());
    }

    #[test]
    fn file_frame_envelope_opens_under_active_and_previous() {
        let old = [3u8; 32];
        let new = [4u8; 32];
        let base_aad = file_aad();
        let plain = vec![b'E'; 150_000];
        let frame = seal_file_frame(&keyring(old, &[]), &plain, &base_aad).unwrap();
        assert_eq!(
            stream_decrypt_all(&keyring(new, &[old]), base_aad.clone(), &frame, 5000).unwrap(),
            plain
        );
        assert!(stream_decrypt_all(&keyring(new, &[]), base_aad, &frame, 5000).is_err());
    }

    #[test]
    fn file_frame_tampered_chunk_is_rejected() {
        let key = key();
        let frame = seal_file_frame(&key, &[b'x'; 80_000], &file_aad()).unwrap();
        let mid = frame.len() / 2;
        let mut tampered = frame;
        tampered[mid] ^= 0x01;
        let mut decryptor = OpenStream::new(key, file_aad());
        let mut saw_corrupt = false;
        for slice in tampered.chunks(4096) {
            if decryptor.feed(slice).is_err() {
                saw_corrupt = true;
                break;
            }
        }
        assert!(saw_corrupt, "bit flip in the body must fail closed");
    }

    #[test]
    fn file_frame_tampered_header_or_wrapped_dek_is_rejected() {
        let key = key();
        let frame = seal_file_frame(&key, &[b'h'; 100_000], &file_aad()).unwrap();
        for pos in [5usize, 13, 22, 30, 50, 80] {
            let mut tampered = frame.clone();
            tampered[pos] ^= 0x01;
            assert!(
                stream_decrypt_all(&key, file_aad(), &tampered, 4096).is_err(),
                "tamper at header byte {pos} must fail closed"
            );
        }
    }

    #[test]
    fn file_frame_truncation_is_rejected_at_finish() {
        let key = key();
        let frame = seal_file_frame(&key, &[b'y'; 10_000], &file_aad()).unwrap();
        let cut = &frame[..frame.len() - 40];
        let mut decryptor = OpenStream::new(key, file_aad());
        for slice in cut.chunks(2048) {
            while decryptor.feed(slice).unwrap().is_some() {}
        }
        assert!(matches!(decryptor.finish(), Err(CryptoError::Corrupt)));
    }

    #[test]
    fn file_frame_reordered_chunk_is_rejected() {
        let key = key();
        let frame = seal_file_frame(&key, &[b'z'; 200_000], &file_aad()).unwrap();
        // Swap the first and second whole body ciphertexts — every
        // chunk's plaintext is exactly 64KiB here, so the swap keeps
        // byte-length unnoticeable and is STILL rejected (index AAD).
        let chunk_len = 64 * 1024 + 16;
        let mut reordered = frame.clone();
        swap_ranges(
            &mut reordered,
            STREAM_ENVELOPE_HEADER_LEN,
            STREAM_ENVELOPE_HEADER_LEN + chunk_len,
            chunk_len,
        )
        .unwrap();
        let mut decryptor = OpenStream::new(key, file_aad());
        let mut saw_corrupt = false;
        for slice in reordered.chunks(4096) {
            if decryptor.feed(slice).is_err() {
                saw_corrupt = true;
                break;
            }
        }
        assert!(saw_corrupt, "chunk swap must fail closed");
    }

    #[test]
    fn file_frame_cannot_open_under_wrong_aad() {
        let key = key();
        let frame = seal_file_frame(&key, b"secret-bytes", &file_aad()).unwrap();
        let mut decryptor = OpenStream::new(key, format!("{:>072}", "other").into_bytes());
        let mut saw_corrupt = false;
        for slice in frame.chunks(4096) {
            if decryptor.feed(slice).is_err() {
                saw_corrupt = true;
                break;
            }
        }
        assert!(saw_corrupt, "coordinate mismatch must fail closed");
    }

    #[test]
    fn rewrap_file_rewraps_envelope_body_without_re_encrypting() {
        let old = [3u8; 32];
        let new = [4u8; 32];
        let ring = keyring(new, &[old]);
        let base_aad = file_aad();
        let plain = vec![b'R'; 220_000];
        let frame = seal_file_frame(&keyring(old, &[]), &plain, &base_aad).unwrap();
        let outcome = rewrap_file(&ring, &frame, &base_aad).unwrap();
        let rewrapped = match outcome {
            RewrapOutcome::Rewrapped(bytes) => bytes,
            other => panic!("expected rewrap, got {other:?}"),
        };
        assert_eq!(
            rewrapped[STREAM_ENVELOPE_HEADER_LEN..],
            frame[STREAM_ENVELOPE_HEADER_LEN..],
            "body chunks must be preserved across DEK rewrap"
        );
        assert_eq!(
            stream_decrypt_all(&keyring(new, &[]), base_aad.clone(), &rewrapped, 4096).unwrap(),
            plain
        );
        assert_eq!(
            rewrap_file(&ring, &rewrapped, &base_aad).unwrap(),
            RewrapOutcome::Unchanged
        );
    }

    #[test]
    fn rewrap_file_migrates_legacy_frames_and_scalars() {
        let old = [3u8; 32];
        let new = [4u8; 32];
        let ring = keyring(new, &[old]);
        let base_aad = file_aad();
        let plain = vec![b'M'; 140_000];
        let legacy_frame = legacy_mrdv2_frame(&old, &plain, &base_aad);
        let migrated = match rewrap_file(&ring, &legacy_frame, &base_aad).unwrap() {
            RewrapOutcome::Migrated(bytes) => bytes,
            other => panic!("expected migration, got {other:?}"),
        };
        assert!(migrated.starts_with(&STREAM_ENVELOPE_MAGIC));
        assert_eq!(
            stream_decrypt_all(&keyring(new, &[]), base_aad.clone(), &migrated, 4096).unwrap(),
            plain
        );

        let legacy_scalar = legacy_seal_aad(&old, b"legacy-file", &base_aad);
        let migrated = match rewrap_file(&ring, &legacy_scalar, &base_aad).unwrap() {
            RewrapOutcome::Migrated(bytes) => bytes,
            other => panic!("expected scalar migration, got {other:?}"),
        };
        assert!(migrated.starts_with(&STREAM_ENVELOPE_MAGIC));
        assert_eq!(
            stream_decrypt_all(&keyring(new, &[]), base_aad.clone(), &migrated, 4096).unwrap(),
            b"legacy-file"
        );
    }

    #[test]
    fn rewrap_file_refuses_tamper_without_changing_bytes() {
        let old = [3u8; 32];
        let new = [4u8; 32];
        let ring = keyring(new, &[old]);
        let base_aad = file_aad();
        let mut frame = seal_file_frame(&keyring(old, &[]), &[b'T'; 100_000], &base_aad).unwrap();
        let mid = frame.len() / 2;
        frame[mid] ^= 0x01;
        assert!(matches!(
            rewrap_file(&ring, &frame, &base_aad),
            Err(CryptoError::Corrupt)
        ));
    }
}
