//! `S3Store` — adapter for any S3-compatible endpoint: MinIO in
//! self-host compose, AWS S3, Cloudflare R2 (§2 Storage row).
//!
//! Crate choice (documented decision): the Apache-Arrow-maintained
//! `object_store` crate drives the wire protocol instead of a hand-rolled
//! SigV4 signer or the very heavy `aws-sdk-s3`. It is purpose-built,
//! streams bodies, supports endpoint override (MinIO/R2), and keeps its
//! types behind OUR [`ObjectStore`] trait — no vendor type leaks past the
//! boundary (§4.7).
//!
//! Non-purpose: no bucket creation, lifecycle rules, or multipart upload
//! sessions; objects are content-addressed and bounded by the API's size
//! cap, so single-shot PUTs cover every Marula write path.

use crate::{validate_key, GetObject, ObjectMeta, ObjectStore, S3Config, StoreError};
use async_trait::async_trait;
use bytes::Bytes;
use futures_util::StreamExt;
use object_store::{
    signer::Signer, Attribute, Attributes, ObjectStore as OsObjectStore, ObjectStoreExt,
    PutOptions, PutPayload,
};
use std::time::Duration;

/// S3-compatible adapter wrapping one bucket.
pub struct S3Store {
    inner: object_store::aws::AmazonS3,
    /// False when the endpoint is not a valid http(s) URL — every call
    /// then reports `Unavailable` WITHOUT touching the client (the
    /// underlying crate panics on malformed URIs, so we gate first).
    usable: bool,
}

impl S3Store {
    /// Builds from connection settings. Infallible by contract: a bad
    /// endpoint makes the instance permanently `Unavailable` (fail-closed,
    /// logged loudly at boot) rather than blocking startup or panicking.
    #[must_use]
    pub fn new(config: S3Config) -> Self {
        let allow_http = config
            .endpoint
            .as_deref()
            .is_some_and(|e| e.starts_with("http://"));
        let https = config
            .endpoint
            .as_deref()
            .and_then(|endpoint| reqwest::Url::parse(endpoint).ok())
            .is_some_and(|url| url.scheme() == "https");
        let usable = match &config.endpoint {
            None => true,
            Some(endpoint) => match reqwest::Url::parse(endpoint) {
                Ok(url) if matches!(url.scheme(), "http" | "https") && !url.cannot_be_a_base() => {
                    allow_http || url.scheme() == "https"
                }
                _ => false,
            },
        };
        let mut client_options = object_store::ClientOptions::default();
        if usable && https {
            if let Some(path) = config
                .ca_file
                .as_deref()
                .map(str::trim)
                .filter(|path| !path.is_empty())
            {
                match load_root_certificates(path) {
                    Ok(certificates) => {
                        for certificate in certificates {
                            client_options = client_options.with_root_certificate(certificate);
                        }
                    }
                    Err(error) => {
                        tracing::error!(error = %error, %path, "s3 store CA bundle is unusable");
                        return Self {
                            inner: placeholder_client(),
                            usable: false,
                        };
                    }
                }
            }
        }
        let mut builder = object_store::aws::AmazonS3Builder::new()
            .with_bucket_name(&config.bucket)
            .with_region(&config.region)
            .with_access_key_id(&config.access_key_id)
            .with_secret_access_key(&config.secret_access_key)
            // 0.13 moved `delete` off the client and onto `ObjectStoreExt`,
            // which routes it through `delete_stream`: one key becomes a
            // `DeleteObjects` batch (`POST /?delete`). Not every S3-compatible
            // endpoint implements that API, and a rejected batch is not a
            // missing object — the delete would surface as `Unavailable` and
            // the object would stay. Nothing here deletes in bulk, so this
            // keeps every delete a plain `DELETE /key`.
            .with_disable_bulk_delete(true)
            .with_client_options(client_options)
            .with_allow_http(allow_http);
        if let Some(endpoint) = &config.endpoint {
            builder = builder.with_endpoint(endpoint);
        }
        match builder.build() {
            Ok(inner) => Self { inner, usable },
            Err(e) => {
                // Deferred-failure contract: log loudly now; first use
                // reports Unavailable against a placeholder client.
                tracing::error!(error = %e, "s3 store misconfigured");
                Self {
                    inner: placeholder_client(),
                    usable: false,
                }
            }
        }
    }

    fn guard(&self) -> Result<(), StoreError> {
        if self.usable {
            Ok(())
        } else {
            Err(StoreError::Unavailable(
                "s3 store is misconfigured (invalid endpoint or credentials)".into(),
            ))
        }
    }

    fn path(&self, key: &str) -> Result<object_store::path::Path, StoreError> {
        validate_key(key)?;
        object_store::path::Path::parse(key)
            .map_err(|e| StoreError::InvalidKey(format!("{key}: {e}")))
    }
}

/// Reads the PEM roots an internal `https://` S3 endpoint should trust.
///
/// `with_root_certificate` adds the certificates to the platform trust store
/// rather than replacing it, so public endpoints still verify. A file with no
/// certificate block is refused instead of building a client that fails every
/// handshake later.
fn load_root_certificates(path: &str) -> Result<Vec<object_store::Certificate>, String> {
    let pem = std::fs::read(path).map_err(|error| format!("read CA bundle: {error}"))?;
    let certificates = object_store::Certificate::from_pem_bundle(&pem)
        .map_err(|error| format!("parse CA bundle: {error}"))?;
    if certificates.is_empty() {
        return Err("CA bundle contains no CERTIFICATE block".to_string());
    }
    Ok(certificates)
}

/// A syntactically-valid-but-unroutable client for the misconfigured
/// placeholder path (never dialed: `guard()` short-circuits first).
fn placeholder_client() -> object_store::aws::AmazonS3 {
    object_store::aws::AmazonS3Builder::new()
        .with_bucket_name("marula-invalid-bucket")
        .with_endpoint("http://127.0.0.1:1")
        .with_access_key_id("invalid")
        .with_secret_access_key("invalid")
        .build()
        .unwrap_or_else(|_| unreachable!("placeholder builder is static"))
}

fn map_err(key: &str, e: object_store::Error) -> StoreError {
    match e {
        object_store::Error::NotFound { .. } => StoreError::NotFound(key.to_string()),
        other => StoreError::Unavailable(format!("s3: {other}")),
    }
}

#[async_trait]
impl ObjectStore for S3Store {
    fn name(&self) -> &'static str {
        "s3"
    }

    async fn put(
        &self,
        key: &str,
        content_type: &str,
        body: Bytes,
    ) -> Result<ObjectMeta, StoreError> {
        self.guard()?;
        let path = self.path(key)?;
        let size_bytes = body.len() as u64;
        let opts = PutOptions {
            attributes: Attributes::from_iter([(Attribute::ContentType, content_type.to_string())]),
            ..PutOptions::default()
        };
        self.inner
            .put_opts(&path, PutPayload::from_bytes(body), opts)
            .await
            .map_err(|e| map_err(key, e))?;
        Ok(ObjectMeta {
            key: key.to_string(),
            size_bytes,
            content_type: content_type.to_string(),
            last_modified: std::time::SystemTime::now().into(),
        })
    }

    async fn get(&self, key: &str) -> Result<GetObject, StoreError> {
        self.guard()?;
        let path = self.path(key)?;
        let key = key.to_string();
        let result = self.inner.get(&path).await.map_err(|e| map_err(&key, e))?;
        let size_bytes = result.meta.size;
        let content_type = result
            .attributes
            .get(&Attribute::ContentType)
            .map(|v| v.as_ref().to_string())
            .unwrap_or_else(|| "application/octet-stream".to_string());
        let stream = result
            .into_stream()
            .map(move |chunk| chunk.map_err(|e| map_err(&key, e)));
        Ok(GetObject {
            size_bytes,
            content_type,
            stream: Box::pin(stream),
        })
    }

    async fn delete(&self, key: &str) -> Result<(), StoreError> {
        self.guard()?;
        let path = self.path(key)?;
        match self.inner.delete(&path).await {
            Ok(()) => Ok(()),
            // Idempotent by trait contract.
            Err(object_store::Error::NotFound { .. }) => Ok(()),
            Err(e) => Err(map_err(key, e)),
        }
    }

    async fn presign_get(&self, key: &str, ttl: Duration) -> Result<Option<String>, StoreError> {
        self.guard()?;
        let path = self.path(key)?;
        let url = self
            .inner
            .signed_url(reqwest::Method::GET, &path, ttl)
            .await
            .map_err(|e| map_err(key, e))?;
        Ok(Some(url.to_string()))
    }

    async fn list(&self, prefix: &str) -> Result<Vec<ObjectMeta>, StoreError> {
        self.guard()?;
        let prefix = prefix.trim_end_matches('/');
        let root = if prefix.is_empty() {
            None
        } else {
            Some(
                object_store::path::Path::parse(prefix)
                    .map_err(|e| StoreError::InvalidKey(format!("{prefix}: {e}")))?,
            )
        };
        let mut stream = self.inner.list(root.as_ref());
        let mut out = Vec::new();
        while let Some(item) = stream.next().await {
            let meta = item.map_err(|e| map_err(prefix, e))?;
            out.push(ObjectMeta {
                key: meta.location.to_string(),
                size_bytes: meta.size,
                // Listings do not carry user metadata, so the content type is
                // not known here without one HEAD per object. The integrity
                // sweep — the only consumer — needs the key, the size and the
                // age; a caller that needs the real type asks `get`.
                content_type: "application/octet-stream".to_string(),
                // The S3 listing timestamp is whole seconds since the epoch;
                // a pre-1970 value cannot be represented, and no object Marula
                // wrote has one.
                last_modified: u64::try_from(meta.last_modified.timestamp())
                    .ok()
                    .map(|secs| std::time::SystemTime::UNIX_EPOCH + Duration::from_secs(secs)),
            });
        }
        out.sort_by(|a, b| a.key.cmp(&b.key));
        Ok(out)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Misconfiguration must NOT crash boot: the deferred-failure contract
    /// surfaces Unavailable on first use instead.
    #[tokio::test]
    async fn bad_endpoint_fails_unavailable_not_panic() {
        let st = S3Store::new(S3Config {
            endpoint: Some("not a url".into()),
            bucket: "b".into(),
            region: "us-east-1".into(),
            access_key_id: "k".into(),
            secret_access_key: "s".into(),
            ca_file: None,
        });
        let err = st
            .get("org/x/attachments/abc")
            .await
            .expect_err("deferred failure");
        assert!(matches!(err, StoreError::Unavailable(_)));
    }

    async fn build_store(config: S3Config) -> S3Store {
        tokio::task::spawn_blocking(move || S3Store::new(config))
            .await
            .expect("store builder thread")
    }

    /// A missing CA file on an `https://` endpoint is a misconfiguration: the
    /// store degrades to Unavailable instead of trusting the platform store by
    /// accident or panicking at boot.
    #[tokio::test]
    async fn missing_ca_file_on_https_is_unavailable() {
        let directory = tokio::task::spawn_blocking(|| tempfile::tempdir().expect("tempdir"))
            .await
            .expect("fixture thread");
        let missing = directory.path().join("missing-ca.crt");
        let st = build_store(S3Config {
            endpoint: Some("https://garage:3900".into()),
            bucket: "b".into(),
            region: "us-east-1".into(),
            access_key_id: "k".into(),
            secret_access_key: "s".into(),
            ca_file: Some(missing.display().to_string()),
        })
        .await;
        let err = st
            .get("org/x/attachments/abc")
            .await
            .expect_err("an unusable CA bundle fails closed");
        assert!(matches!(err, StoreError::Unavailable(_)), "{err:?}");
    }

    /// A PEM with no certificate block must not leave a client that looks
    /// usable and fails every request with a TLS error.
    #[tokio::test]
    async fn ca_file_without_a_certificate_is_unavailable() {
        let (directory, ca_path) = tokio::task::spawn_blocking(|| {
            let directory = tempfile::tempdir().expect("tempdir");
            let ca = directory.path().join("ca.crt");
            std::fs::write(&ca, "not a certificate\n").expect("write");
            let path = ca.display().to_string();
            (directory, path)
        })
        .await
        .expect("fixture thread");
        let _keep_dir = directory;
        let st = build_store(S3Config {
            endpoint: Some("https://garage:3900".into()),
            bucket: "b".into(),
            region: "us-east-1".into(),
            access_key_id: "k".into(),
            secret_access_key: "s".into(),
            ca_file: Some(ca_path),
        })
        .await;
        let err = st
            .get("org/x/attachments/abc")
            .await
            .expect_err("an invalid CA bundle fails closed");
        assert!(matches!(err, StoreError::Unavailable(_)), "{err:?}");
    }

    /// A plain `http://` endpoint never reads the CA path: the checkout and
    /// the test stack have no internal CA and must keep using plaintext.
    #[tokio::test]
    async fn http_endpoint_ignores_a_missing_ca_file() {
        let (port, stub) = tokio::task::spawn_blocking(|| {
            let listener = std::net::TcpListener::bind("127.0.0.1:0").expect("bind stub");
            let port = listener.local_addr().expect("stub addr").port();
            let stub = std::thread::spawn(move || {
                use std::io::{BufRead, BufReader, Write};
                let (mut stream, _) = listener.accept().expect("accept");
                let mut reader = BufReader::new(stream.try_clone().expect("clone"));
                let mut line = String::new();
                let _ = reader.read_line(&mut line);
                loop {
                    let mut header = String::new();
                    if reader.read_line(&mut header).unwrap_or(0) == 0 || header == "\r\n" {
                        break;
                    }
                }
                let _ = stream.write_all(
                    b"HTTP/1.1 204 No Content\r\nContent-Length: 0\r\nConnection: close\r\n\r\n",
                );
            });
            (port, stub)
        })
        .await
        .expect("stub setup thread");
        let store = build_store(S3Config {
            endpoint: Some(format!("http://127.0.0.1:{port}")),
            bucket: "marula".into(),
            region: "us-east-1".into(),
            access_key_id: "key".into(),
            secret_access_key: "secret".into(),
            ca_file: Some("/nonexistent/ca.crt".into()),
        })
        .await;
        store.delete("org/x/attachments/abc").await.expect("delete");
        tokio::task::spawn_blocking(move || stub.join().expect("stub thread"))
            .await
            .expect("join thread");
    }

    /// One-link proof against a local HTTPS endpoint: the internal CA passed
    /// through `ClientOptions::with_root_certificate` is honoured when the
    /// endpoint is set, and a store with no CA does not trust the same leaf.
    #[tokio::test]
    async fn https_endpoint_verifies_the_configured_ca() {
        use std::sync::atomic::{AtomicUsize, Ordering};
        use std::sync::Arc;
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        use tokio_rustls::TlsAcceptor;

        let (directory, ca_path, server_config) = tokio::task::spawn_blocking(|| {
            use rustls::pki_types::{CertificateDer, PrivatePkcs8KeyDer};
            let _ = rustls::crypto::aws_lc_rs::default_provider().install_default();
            let directory = tempfile::tempdir().expect("tempdir");
            let generated =
                rcgen::generate_simple_self_signed(vec!["localhost".to_string()]).expect("cert");
            let ca = directory.path().join("ca.crt");
            std::fs::write(&ca, generated.cert.pem()).expect("write ca");
            let cert = CertificateDer::from(generated.cert.der().to_vec());
            let key = PrivatePkcs8KeyDer::from(generated.signing_key.serialize_der());
            let config = rustls::ServerConfig::builder_with_provider(Arc::new(
                rustls::crypto::aws_lc_rs::default_provider(),
            ))
            .with_safe_default_protocol_versions()
            .expect("versions")
            .with_no_client_auth()
            .with_single_cert(vec![cert], key.into())
            .expect("server config");
            (directory, ca.display().to_string(), config)
        })
        .await
        .expect("fixture thread");
        let _keep_dir = directory;
        let acceptor = TlsAcceptor::from(Arc::new(server_config));
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
            .await
            .expect("bind");
        let port = listener.local_addr().expect("addr").port();
        let hits = Arc::new(AtomicUsize::new(0));
        let server_hits = hits.clone();
        let server = tokio::spawn(async move {
            loop {
                let Ok((stream, _)) = listener.accept().await else {
                    break;
                };
                let acceptor = acceptor.clone();
                let hits = server_hits.clone();
                tokio::spawn(async move {
                    let Ok(mut tls) = acceptor.accept(stream).await else {
                        return;
                    };
                    let mut buf = [0u8; 2048];
                    let _ = tls.read(&mut buf).await;
                    hits.fetch_add(1, Ordering::SeqCst);
                    let _ = tls
                        .write_all(
                            b"HTTP/1.1 204 No Content\r\nContent-Length: 0\r\nConnection: close\r\n\r\n",
                        )
                        .await;
                    let _ = tls.shutdown().await;
                });
            }
        });

        let config = |ca_file: Option<String>| S3Config {
            endpoint: Some(format!("https://localhost:{port}")),
            bucket: "marula".into(),
            region: "us-east-1".into(),
            access_key_id: "key".into(),
            secret_access_key: "secret".into(),
            ca_file,
        };
        let trusted = build_store(config(Some(ca_path))).await;
        trusted
            .delete("org/x/attachments/abc")
            .await
            .expect("the configured internal CA verifies the endpoint");
        assert_eq!(hits.load(Ordering::SeqCst), 1);

        let untrusted = build_store(config(None)).await;
        let error = untrusted
            .delete("org/x/attachments/abc")
            .await
            .expect_err("without the CA the leaf is not trusted");
        assert!(matches!(error, StoreError::Unavailable(_)), "{error:?}");
        server.abort();
    }

    /// Live smoke against a real MinIO (`--ignored`; see crate README).
    #[cfg(feature = "live-s3")]
    #[tokio::test]
    #[ignore = "requires a running MinIO; env-driven, run manually"]
    async fn s3_live_roundtrip_against_minio() {
        let cfg = S3Config {
            endpoint: std::env::var("S3_ENDPOINT").ok(),
            bucket: std::env::var("S3_BUCKET").unwrap_or_else(|_| "marula".into()),
            region: std::env::var("S3_REGION").unwrap_or_else(|_| "us-east-1".into()),
            access_key_id: std::env::var("S3_ACCESS_KEY_ID").expect("access key"),
            secret_access_key: std::env::var("S3_SECRET_ACCESS_KEY").expect("secret"),
            ca_file: std::env::var("MARULA_S3_TLS_CA").ok(),
        };
        let st = S3Store::new(cfg);
        let key = format!("smoke/{}", uuid::Uuid::now_v7());
        let payload = Bytes::from_static(b"marula-live");
        // Derived from the payload rather than written out: the literal is 11
        // bytes, so the 13 this used to assert could never hold, which is why
        // this smoke has never passed for anyone who ran it.
        let expected_len = payload.len() as u64;
        st.put(&key, "text/plain", payload).await.expect("put");
        let obj = st.get(&key).await.expect("get");
        assert_eq!(obj.size_bytes, expected_len);
        st.delete(&key).await.expect("delete");
        assert!(matches!(
            st.get(&key).await.expect_err("gone"),
            StoreError::NotFound(_)
        ));
    }

    /// The bulk-delete opt-out is invisible until an endpoint that lacks
    /// `DeleteObjects` refuses the batch, and by then the object is already
    /// undeleted. Assert the wire shape directly instead: deleting one key must
    /// be one `DELETE /key`, never a `POST /?delete` batch. A stub socket
    /// stands in for S3 so this runs everywhere, including CI.
    #[tokio::test]
    async fn delete_issues_a_single_object_request_not_a_batch() {
        use std::io::{BufRead, BufReader, Write};
        use std::net::TcpListener;
        use std::sync::mpsc;

        let listener = TcpListener::bind("127.0.0.1:0").expect("bind stub");
        let port = listener.local_addr().expect("stub addr").port();
        let (record, recorded) = mpsc::channel::<String>();
        let stub = std::thread::spawn(move || {
            // One connection carrying one request is all a single delete needs.
            let (mut stream, _) = listener.accept().expect("accept");
            let mut reader = BufReader::new(stream.try_clone().expect("clone"));
            let mut request_line = String::new();
            reader.read_line(&mut request_line).expect("request line");
            record
                .send(request_line.trim().to_string())
                .expect("record");
            loop {
                let mut header = String::new();
                if reader.read_line(&mut header).unwrap_or(0) == 0 || header == "\r\n" {
                    break;
                }
            }
            stream
                .write_all(
                    b"HTTP/1.1 204 No Content\r\nContent-Length: 0\r\nConnection: close\r\n\r\n",
                )
                .expect("respond");
        });

        let store = S3Store::new(S3Config {
            endpoint: Some(format!("http://127.0.0.1:{port}")),
            bucket: "marula".into(),
            region: "us-east-1".into(),
            access_key_id: "key".into(),
            secret_access_key: "secret".into(),
            ca_file: None,
        });
        let deleted = store.delete("org/x/attachments/abc").await;

        let request_line = recorded.recv().expect("the delete must reach S3");
        stub.join().expect("stub thread");
        // Assert the shape before the outcome. If the bulk path ever comes
        // back, the client's own error ("invalid DeleteObjects response") says
        // nothing about which request it sent, and that is what is worth
        // naming in the failure.
        assert!(
            request_line.starts_with("DELETE /marula/org/x/attachments/abc"),
            "a single-key delete must be DELETE /key, saw: {request_line}"
        );
        assert!(
            !request_line.contains("?delete"),
            "must not use the bulk DeleteObjects endpoint, saw: {request_line}"
        );
        deleted.expect("delete");
    }
}
