//! Public certificate snapshot for expiry and validity metrics.
//!
//! Purpose: read the public certificate directory a container can mount
//! (`<tls>/public`, or another copy with `ca.crt` and the service leaf
//! certificates) and produce the same expiry, validity, verification and SAN
//! drift facts as `marula tls status`, without needing `ca.key` or any leaf
//! private key. The observability emitter turns this snapshot into
//! `marula.tls.*` gauges; the CLI and doctor keep reading the full host
//! directory with key-match checks.
//!
//! Non-purpose: no key material, no mutation, no schedule or rollover state.
//! An absent CA is `None` — the metric series stay absent on a plaintext
//! install rather than reporting a fictitious healthy or expired certificate.

use std::collections::BTreeSet;
use std::fs;
use std::path::{Path, PathBuf};

use time::OffsetDateTime;

use crate::cert::{ca_cert_path, leaf_cert_path, pem_cert_blocks, CA_CERT_FILE, SERVICES};
use crate::lifecycle::{dns_names, validity};

/// Label value for the active internal CA.
pub const KIND_CA: &str = "ca";

/// Label value for one service leaf.
pub const KIND_LEAF: &str = "leaf";

/// One certificate's public health facts.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CertificateMetric {
    /// `ca` or `leaf`.
    pub kind: &'static str,
    /// `ca` for the root, otherwise the inventory service name.
    pub service: String,
    /// Whether a certificate file was present and parseable.
    pub present: bool,
    /// Unix timestamp of `notAfter`, when the certificate parsed.
    pub expiry_timestamp_seconds: Option<i64>,
    /// Seconds until `notAfter` at the sample clock; negative once expired.
    pub remaining_seconds: Option<i64>,
    /// Within its own `notBefore`..`notAfter` window (and present).
    pub valid: bool,
    /// Parses and, for a leaf, verifies against the active internal CA. The CA
    /// itself is `true` when it parses, because verification is against itself.
    pub verified: bool,
    /// Leaf SAN list differs from the shipped inventory.
    pub san_drift: bool,
    /// Missing plus extra SAN names for a leaf; zero for the CA or no drift.
    pub san_drift_names: u64,
    /// Any failure: missing, unreadable, expired, not yet valid, unverified or
    /// drifted.
    pub failure: bool,
}

/// All certificates read from one public directory at one instant.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct CertificateSnapshot {
    pub certificates: Vec<CertificateMetric>,
    /// Count of certificates with [`CertificateMetric::failure`] true.
    pub failures: u64,
}

/// Snapshot at the current clock.
#[must_use]
pub fn snapshot(dir: &Path) -> Option<CertificateSnapshot> {
    snapshot_at(dir, OffsetDateTime::now_utc())
}

/// Resolve the generation directory a read should pin for the complete
/// snapshot. A stable root with its own `current` link (the host TLS directory
/// or the mounted public directory) resolves through that link once; a path
/// that is itself a symlink (a legacy public link or `public/current`) is
/// canonicalized once. Every file is then read from the returned directory, so
/// a publication swap cannot combine one generation's CA with another's leaf.
fn pinned_root(dir: &Path) -> Option<PathBuf> {
    let current = dir.join(crate::cert::CURRENT_LINK);
    if fs::symlink_metadata(&current).is_ok() {
        if let Ok(root) = fs::canonicalize(&current) {
            if root.is_dir() {
                return Some(root);
            }
        }
    }
    if let Ok(root) = fs::canonicalize(dir) {
        if root.is_dir() {
            return Some(root);
        }
    }
    if dir.is_dir() {
        return Some(dir.to_path_buf());
    }
    None
}

/// Snapshot at a fixed clock. Returns `None` when `dir` has no readable
/// `ca.crt` at all, which is the plaintext-install / no-series case.
#[must_use]
pub fn snapshot_at(dir: &Path, now: OffsetDateTime) -> Option<CertificateSnapshot> {
    let root = pinned_root(dir)?;
    let snapshot = read_snapshot_at(&root, now);
    // A publication can prune the pinned generation while it is being read.
    // If the active pointer moved, retry once against the newly resolved root;
    // if it did not, return what the pinned generation held.
    let after = pinned_root(dir);
    if after.as_deref() != Some(root.as_path()) {
        if let Some(fresh) = after {
            return read_snapshot_at(&fresh, now);
        }
    }
    snapshot
}

fn read_chain(path: &Path) -> Option<Vec<Vec<u8>>> {
    let text = fs::read_to_string(path).ok()?;
    let blocks = pem_cert_blocks(&text).ok()?;
    if blocks.is_empty() {
        return None;
    }
    Some(blocks.into_iter().map(|(_, der)| der).collect())
}

fn read_snapshot_at(root: &Path, now: OffsetDateTime) -> Option<CertificateSnapshot> {
    let ca_text = fs::read_to_string(root.join(CA_CERT_FILE))
        .or_else(|_| fs::read_to_string(ca_cert_path(root)))
        .ok()?;
    let ca_blocks = pem_cert_blocks(&ca_text).unwrap_or_default();
    let ca_ders: Vec<Vec<u8>> = ca_blocks.iter().map(|(_, der)| der.clone()).collect();

    let mut certificates = Vec::with_capacity(SERVICES.len() + 1);
    let ca_der = ca_ders.first().map(|der| vec![der.clone()]);
    let ca_metric = measure(KIND_CA, "ca", ca_der.as_deref(), &ca_ders, None, now);
    certificates.push(ca_metric);

    for service in SERVICES {
        let expected: BTreeSet<&str> = service.dns_names.iter().copied().collect();
        let chain = read_chain(&leaf_cert_path(root, service.name));
        certificates.push(measure(
            KIND_LEAF,
            service.name,
            chain.as_deref(),
            &ca_ders,
            Some(&expected),
            now,
        ));
    }

    let failures = certificates
        .iter()
        .filter(|certificate| certificate.failure)
        .count() as u64;
    Some(CertificateSnapshot {
        certificates,
        failures,
    })
}

fn measure(
    kind: &'static str,
    service: &str,
    chain: Option<&[Vec<u8>]>,
    ca_ders: &[Vec<u8>],
    expected_sans: Option<&BTreeSet<&str>>,
    now: OffsetDateTime,
) -> CertificateMetric {
    let mut metric = CertificateMetric {
        kind,
        service: service.to_owned(),
        present: chain.is_some_and(|blocks| !blocks.is_empty()),
        expiry_timestamp_seconds: None,
        remaining_seconds: None,
        valid: false,
        verified: false,
        san_drift: false,
        san_drift_names: 0,
        failure: true,
    };
    let Some(der) = chain.and_then(|blocks| blocks.first()) else {
        return metric;
    };
    let Ok((_, parsed)) = x509_parser::parse_x509_certificate(der) else {
        return metric;
    };
    let (not_before, not_after) = validity(&parsed);
    metric.expiry_timestamp_seconds = Some(not_after.unix_timestamp());
    metric.remaining_seconds = Some((not_after - now).whole_seconds());
    metric.valid = now >= not_before && now < not_after;
    metric.verified = if kind == KIND_CA {
        true
    } else {
        // A leaf verifies through any intermediates it was issued through to
        // any root still trusted in the active bundle (dual trust during a
        // staged rollover; a fleet chain carries its intermediate beside the
        // leaf).
        let intermediates = chain.map_or(&[][..], |blocks| &blocks[1..]);
        verifies_via_chain(der, intermediates, ca_ders, now)
    };
    if let Some(expected) = expected_sans {
        let actual = dns_names(&parsed);
        let actual: BTreeSet<&str> = actual.iter().map(String::as_str).collect();
        let missing = expected.difference(&actual).count();
        let extra = actual.difference(expected).count();
        metric.san_drift_names = (missing + extra) as u64;
        metric.san_drift = metric.san_drift_names > 0;
    }
    metric.failure = !metric.valid || !metric.verified || metric.san_drift;
    metric
}

/// Verify `leaf_der` through each intermediate in order to any trusted root.
fn verifies_via_chain(
    leaf_der: &[u8],
    intermediates: &[Vec<u8>],
    roots: &[Vec<u8>],
    now: OffsetDateTime,
) -> bool {
    let mut current_der = leaf_der;
    for intermediate_der in intermediates {
        let Ok((_, issuer)) = x509_parser::parse_x509_certificate(intermediate_der) else {
            return false;
        };
        if !issuer.is_ca() {
            return false;
        }
        let (not_before, not_after) = validity(&issuer);
        if now < not_before || now >= not_after {
            return false;
        }
        let Ok((_, subject)) = x509_parser::parse_x509_certificate(current_der) else {
            return false;
        };
        if subject.verify_signature(Some(issuer.public_key())).is_err() {
            return false;
        }
        current_der = intermediate_der;
    }
    let Ok((_, subject)) = x509_parser::parse_x509_certificate(current_der) else {
        return false;
    };
    roots.iter().any(|root_der| {
        x509_parser::parse_x509_certificate(root_der)
            .ok()
            .is_some_and(|(_, root)| subject.verify_signature(Some(root.public_key())).is_ok())
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::cert;
    use time::Duration;

    #[test]
    fn a_fresh_directory_reports_every_ca_and_leaf_valid_and_verified() {
        let temp = tempfile::tempdir().expect("tempdir");
        let dir = temp.path().join("tls");
        cert::init(&dir, false).expect("init");
        let snapshot = snapshot_at(&dir, OffsetDateTime::now_utc()).expect("snapshot");
        assert_eq!(snapshot.failures, 0, "{snapshot:?}");
        assert_eq!(snapshot.certificates.len(), SERVICES.len() + 1);
        let ca = &snapshot.certificates[0];
        assert_eq!(ca.kind, KIND_CA);
        assert_eq!(ca.service, "ca");
        assert!(ca.present && ca.valid && ca.verified && !ca.san_drift);
        assert!(ca.expiry_timestamp_seconds.is_some_and(|value| value > 0));
        assert!(ca.remaining_seconds.is_some_and(|value| value > 0));
        for leaf in &snapshot.certificates[1..] {
            assert_eq!(leaf.kind, KIND_LEAF);
            assert!(leaf.present && leaf.valid && leaf.verified, "{leaf:?}");
            assert!(!leaf.san_drift && leaf.san_drift_names == 0, "{leaf:?}");
            assert!(!leaf.failure, "{leaf:?}");
        }
    }

    #[test]
    fn a_fixed_clock_after_the_leaf_lifetime_reports_expiry() {
        let temp = tempfile::tempdir().expect("tempdir");
        let dir = temp.path().join("tls");
        let now = OffsetDateTime::now_utc();
        cert::init(&dir, false).expect("init");
        let later = snapshot_at(&dir, now + Duration::days(95)).expect("snapshot");
        let ca = &later.certificates[0];
        assert!(
            ca.valid,
            "the ten-year CA is still valid while the 90-day leaves expired"
        );
        assert_eq!(later.failures, SERVICES.len() as u64);
        for leaf in &later.certificates[1..] {
            assert!(!leaf.valid && leaf.failure, "{leaf:?}");
            assert!(leaf.remaining_seconds.is_some_and(|value| value < 0));
        }
    }

    #[test]
    fn a_missing_leaf_is_a_failure_not_an_absent_series() {
        let temp = tempfile::tempdir().expect("tempdir");
        let dir = temp.path().join("tls");
        cert::init(&dir, false).expect("init");
        fs::remove_file(dir.join(crate::cert::CURRENT_LINK).join("redis.crt"))
            .expect("remove leaf from active generation");
        let snapshot = snapshot_at(&dir, OffsetDateTime::now_utc()).expect("snapshot");
        let redis = snapshot
            .certificates
            .iter()
            .find(|entry| entry.service == "redis")
            .expect("redis entry");
        assert!(!redis.present && !redis.valid && !redis.verified && redis.failure);
        assert_eq!(snapshot.failures, 1);
    }

    #[test]
    fn a_leaf_signed_for_another_service_is_san_drift() {
        let temp = tempfile::tempdir().expect("tempdir");
        let dir = temp.path().join("tls");
        cert::init(&dir, false).expect("init");
        let redis = fs::read(leaf_cert_path(&dir, "redis")).expect("redis cert");
        fs::write(leaf_cert_path(&dir, "postgres"), redis).expect("copy wrong leaf");
        let snapshot = snapshot_at(&dir, OffsetDateTime::now_utc()).expect("snapshot");
        let postgres = snapshot
            .certificates
            .iter()
            .find(|entry| entry.service == "postgres")
            .expect("postgres entry");
        assert!(
            postgres.present && postgres.valid && postgres.verified,
            "{postgres:?}"
        );
        assert!(postgres.san_drift, "{postgres:?}");
        assert!(postgres.san_drift_names > 0);
        assert!(postgres.failure);
    }

    #[test]
    fn no_ca_means_no_snapshot() {
        let temp = tempfile::tempdir().expect("tempdir");
        assert!(snapshot_at(temp.path(), OffsetDateTime::now_utc()).is_none());
    }

    #[test]
    fn a_fleet_chain_verifies_through_its_intermediate_certificate() {
        use rcgen::{
            BasicConstraints, CertificateParams, DnType, IsCa, Issuer, KeyPair, KeyUsagePurpose,
        };
        let temp = tempfile::tempdir().expect("tempdir");
        let dir = temp.path();
        let now = OffsetDateTime::now_utc();
        let mut root_params = CertificateParams::default();
        root_params.is_ca = IsCa::Ca(BasicConstraints::Unconstrained);
        root_params.key_usages = vec![KeyUsagePurpose::KeyCertSign, KeyUsagePurpose::CrlSign];
        root_params
            .distinguished_name
            .push(DnType::CommonName, "Fleet Root");
        root_params.not_before = now - Duration::hours(1);
        root_params.not_after = now + Duration::days(3650);
        let root_key = KeyPair::generate().expect("root key");
        let root_cert = root_params.self_signed(&root_key).expect("root cert");
        let root_issuer = Issuer::from_params(&root_params, root_key);

        let mut inter_params = CertificateParams::default();
        inter_params.is_ca = IsCa::Ca(BasicConstraints::Constrained(0));
        inter_params.key_usages = vec![KeyUsagePurpose::KeyCertSign, KeyUsagePurpose::CrlSign];
        inter_params
            .distinguished_name
            .push(DnType::CommonName, "Fleet Intermediate");
        inter_params.not_before = now - Duration::hours(1);
        inter_params.not_after = now + Duration::days(3650);
        let inter_key = KeyPair::generate().expect("intermediate key");
        let inter_cert = inter_params
            .signed_by(&inter_key, &root_issuer)
            .expect("intermediate cert");
        let inter_issuer = Issuer::from_params(&inter_params, inter_key);

        let postgres = SERVICES
            .iter()
            .find(|service| service.name == "postgres")
            .expect("postgres inventory entry");
        let mut leaf_params = CertificateParams::new(
            postgres
                .dns_names
                .iter()
                .map(|name| (*name).to_owned())
                .collect::<Vec<_>>(),
        )
        .expect("leaf params");
        leaf_params.not_before = now - Duration::hours(1);
        leaf_params.not_after = now + Duration::days(90);
        let leaf_key = KeyPair::generate().expect("leaf key");
        let leaf_cert = leaf_params
            .signed_by(&leaf_key, &inter_issuer)
            .expect("leaf cert");

        fs::write(dir.join(ca_cert_path(dir)), root_cert.pem()).expect("write root");
        fs::write(
            leaf_cert_path(dir, "postgres"),
            format!("{}{}", leaf_cert.pem(), inter_cert.pem()),
        )
        .expect("write fleet chain");
        let snapshot = snapshot_at(dir, now).expect("snapshot");
        let postgres_metric = snapshot
            .certificates
            .iter()
            .find(|certificate| certificate.kind == KIND_LEAF && certificate.service == "postgres")
            .expect("postgres metric");
        assert!(
            postgres_metric.present && postgres_metric.valid && postgres_metric.verified,
            "the retained intermediate must complete the chain: {postgres_metric:?}"
        );
        assert!(!postgres_metric.san_drift);

        fs::write(leaf_cert_path(dir, "postgres"), leaf_cert.pem()).expect("drop intermediate");
        let without_intermediate = snapshot_at(dir, now).expect("snapshot without intermediate");
        let postgres_metric = without_intermediate
            .certificates
            .iter()
            .find(|certificate| certificate.kind == KIND_LEAF && certificate.service == "postgres")
            .expect("postgres metric");
        assert!(
            !postgres_metric.verified,
            "a leaf alone cannot verify directly against the root: {postgres_metric:?}"
        );

        let mut expired_inter_params = CertificateParams::default();
        expired_inter_params.is_ca = IsCa::Ca(BasicConstraints::Constrained(0));
        expired_inter_params.key_usages =
            vec![KeyUsagePurpose::KeyCertSign, KeyUsagePurpose::CrlSign];
        expired_inter_params
            .distinguished_name
            .push(DnType::CommonName, "Expired Intermediate");
        expired_inter_params.not_before = now - Duration::days(30);
        expired_inter_params.not_after = now - Duration::days(1);
        let expired_inter_key = KeyPair::generate().expect("expired intermediate key");
        let expired_inter_cert = expired_inter_params
            .signed_by(&expired_inter_key, &root_issuer)
            .expect("expired intermediate cert");
        let expired_inter_issuer = Issuer::from_params(&expired_inter_params, expired_inter_key);
        let mut expired_leaf_params = CertificateParams::new(
            postgres
                .dns_names
                .iter()
                .map(|name| (*name).to_owned())
                .collect::<Vec<_>>(),
        )
        .expect("expired-chain leaf params");
        expired_leaf_params.not_before = now - Duration::hours(1);
        expired_leaf_params.not_after = now + Duration::days(90);
        let expired_leaf_key = KeyPair::generate().expect("expired-chain leaf key");
        let expired_leaf_cert = expired_leaf_params
            .signed_by(&expired_leaf_key, &expired_inter_issuer)
            .expect("expired-chain leaf cert");
        fs::write(
            leaf_cert_path(dir, "postgres"),
            format!("{}{}", expired_leaf_cert.pem(), expired_inter_cert.pem()),
        )
        .expect("write chain with expired intermediate");
        let snapshot = snapshot_at(dir, now).expect("snapshot with expired intermediate");
        let postgres_metric = snapshot
            .certificates
            .iter()
            .find(|certificate| certificate.kind == KIND_LEAF && certificate.service == "postgres")
            .expect("postgres metric");
        assert!(
            postgres_metric.valid && !postgres_metric.verified,
            "an expired intermediate must fail chain verification: {postgres_metric:?}"
        );
    }
}
