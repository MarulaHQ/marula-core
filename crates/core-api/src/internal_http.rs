//! Trust for the internal HTTP seams core-api calls (worker health, Ollama).
//!
//! An `https://` URL adds the deployment's internal CA to reqwest's built-in
//! public roots so hostname verification succeeds without replacing the
//! platform trust store (no `SSL_CERT_FILE`). An `http://` URL is a checkout
//! or test-stack default and needs no CA. A missing CA for an `https://` URL
//! is logged and leaves the handshake to fail verification, never to downgrade
//! to plaintext.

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
