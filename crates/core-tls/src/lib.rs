//! Process-wide TLS provider selection.
//!
//! Purpose: install rustls' aws-lc-rs provider before any TLS client is
//! built, so the process offers the hybrid post-quantum group
//! `X25519MLKEM768` and prefers it over X25519.
//!
//! Why this is a crate instead of one line in each `main`: reqwest's
//! `rustls-tls` feature compiles the ring provider, and hyper-rustls installs
//! ring as the process default on first use. Ring has no ML-KEM, so a process
//! that lets ring install first silently negotiates classical key exchange
//! even though the build carries aws-lc-rs. Installing here first is what
//! makes the hybrid group real.
//!
//! Non-purpose: constructing clients. reqwest and sqlx own that; this module
//! only picks the provider every client will use.

/// Why the process could not install the PQ-capable provider.
#[derive(Debug, thiserror::Error)]
#[error(
    "a TLS provider was installed before core-tls (first key-exchange group: {first}); \
     hybrid post-quantum key exchange would be off"
)]
pub struct ProviderAlreadyInstalled {
    /// The first key-exchange group the winning provider offers.
    pub first: String,
}

/// Installs the PQ-capable provider.
///
/// Returns an error if a provider is already installed: that means an earlier
/// initialiser won the race, and continuing would run classical key exchange
/// while looking healthy. The caller stops at boot rather than serving traffic
/// with a silently downgraded handshake.
pub fn install() -> Result<(), ProviderAlreadyInstalled> {
    if let Err(existing) = rustls::crypto::aws_lc_rs::default_provider().install_default() {
        let first = existing
            .kx_groups
            .first()
            .map(|group| format!("{:?}", group.name()))
            .unwrap_or_else(|| "none".to_owned());
        return Err(ProviderAlreadyInstalled { first });
    }
    Ok(())
}

/// The group the compiled provider must prefer.
pub const REQUIRED_KX_GROUP: rustls::NamedGroup = rustls::NamedGroup::X25519MLKEM768;

#[cfg(test)]
mod tests {
    use super::*;

    /// Pins the two things that make the hybrid group real: rustls was built
    /// with `prefer-post-quantum`, and the aws-lc-rs provider is the one that
    /// ships. Removing either fails this test instead of quietly reordering
    /// every handshake back to X25519.
    #[test]
    fn provider_prefers_the_hybrid_group() {
        let provider = rustls::crypto::aws_lc_rs::default_provider();
        assert_eq!(
            provider.kx_groups.first().map(|group| group.name()),
            Some(REQUIRED_KX_GROUP)
        );
        assert!(provider
            .kx_groups
            .iter()
            .any(|group| group.name() == REQUIRED_KX_GROUP));
    }
}
