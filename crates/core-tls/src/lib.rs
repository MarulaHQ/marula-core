//! Process-wide TLS provider selection, the internal certificate contract,
//! and a live handshake probe.
//!
//! Purpose: install rustls' aws-lc-rs provider before any TLS client is
//! built, so the process offers the hybrid post-quantum group
//! `X25519MLKEM768` and prefers it over X25519; generate and rotate the
//! internal CA and leaf certificates the internal links will trust; and prove
//! a live endpoint negotiated the hybrid group from this process's provider.
//!
//! Why this is a crate instead of one line in each `main`: reqwest's
//! `rustls-tls` feature compiles the ring provider, and hyper-rustls installs
//! ring as the process default on first use. Ring has no ML-KEM, so a process
//! that lets ring install first silently negotiates classical key exchange
//! even though the build carries aws-lc-rs. Installing here first is what
//! makes the hybrid group real.
//!
//! Non-purpose: constructing clients. reqwest and sqlx own that; this module
//! only picks the provider every client will use, defines the certificate
//! artefacts they will trust, and offers a probe for the operator.

pub mod audit;
pub mod cert;
pub mod lifecycle;
pub mod links;
pub mod metrics;
pub mod probe;
pub mod snapshot;
pub mod trust;

pub use cert::{
    bundle_path, ca_cert_path, ca_key_path, leaf_cert_path, leaf_key_path, BUNDLE_FILE,
    CA_CERT_FILE, CA_KEY_FILE, CONTAINER_TLS_DIR, HOST_TLS_DIR, PREVIOUS_CA_FILE, PUBLIC_DIR,
    RENEWAL_FILE, ROLLOVER_FILE, SCHEDULE_FILE, STAGING_DIR,
};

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
    if rustls::crypto::aws_lc_rs::default_provider()
        .install_default()
        .is_err()
    {
        // `install_default` hands back the provider it was asked to install,
        // not the one that won. Read the process default so the diagnostic
        // names the provider that is actually in use.
        let first = rustls::crypto::CryptoProvider::get_default()
            .and_then(|provider| {
                provider
                    .kx_groups
                    .first()
                    .map(|group| format!("{:?}", group.name()))
            })
            .unwrap_or_else(|| "none".to_owned());
        return Err(ProviderAlreadyInstalled { first });
    }
    Ok(())
}

/// The group the compiled provider must prefer.
pub const REQUIRED_KX_GROUP: rustls::NamedGroup = rustls::NamedGroup::X25519MLKEM768;

/// The same group's wire/debug name, for messages a person reads. Kept beside
/// the enum so a rustls rename shows up in one place.
pub const REQUIRED_KX_GROUP_NAME: &str = "X25519MLKEM768";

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

    /// The rejection path names the provider that actually won.
    /// `install_default` returns the provider it was asked to install, so
    /// reading that error would report aws-lc-rs even when ring is the
    /// installed one.
    // rustls deprecated the ring provider because it lacks post-quantum support;
    // this test installs ring deliberately to prove the rejection names the winner.
    #[allow(deprecated)]
    #[test]
    fn error_names_the_installed_provider() {
        let provider = rustls::crypto::ring::default_provider();
        let expected = provider
            .kx_groups
            .first()
            .map(|group| format!("{:?}", group.name()))
            .expect("ring ships at least one key-exchange group");
        let _ = provider.install_default();
        let err = install().expect_err("a second provider must be rejected");
        assert_eq!(err.first, expected);
    }

    /// The readable name a probe prints and an error quotes must be the group
    /// the enum actually installs, not a transcript that drifted from it.
    #[test]
    fn required_group_name_matches_the_enum() {
        assert_eq!(format!("{:?}", REQUIRED_KX_GROUP), REQUIRED_KX_GROUP_NAME);
    }
}
