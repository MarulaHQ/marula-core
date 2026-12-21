//! Trust for the internal HTTP seams the worker calls on core-api.
//!
//! The worker dials `CORE_API_URL` and `INTERNAL_API_URL` with the shared
//! internal token. An `https://` URL adds the internal CA to reqwest's
//! compiled-in public roots; an `http://` URL (a checkout or the test stack)
//! needs none. The CA never replaces the platform store, and a missing CA
//! leaves the handshake to fail verification rather than downgrade.

/// Adds the internal CA to a client builder when `url` is HTTPS.
pub fn add_internal_ca(builder: reqwest::ClientBuilder, url: &str) -> reqwest::ClientBuilder {
    match core_tls::trust::reqwest_internal_ca(url) {
        Ok(Some(certificate)) => builder.add_root_certificate(certificate),
        Ok(None) => builder,
        Err(error) => {
            tracing::error!(
                %error,
                "internal CA unavailable for an HTTPS internal client; its requests will fail certificate verification"
            );
            builder
        }
    }
}

/// A default client that trusts the internal CA for an HTTPS `url`.
pub fn client_for(url: &str) -> reqwest::Client {
    add_internal_ca(reqwest::Client::builder(), url)
        .build()
        .unwrap_or_else(|_| reqwest::Client::new())
}
