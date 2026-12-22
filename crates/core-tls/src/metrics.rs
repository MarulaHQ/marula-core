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
use std::path::Path;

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

/// Snapshot at a fixed clock. Returns `None` when `dir` has no readable
/// `ca.crt` at all, which is the plaintext-install / no-series case.
#[must_use]
pub fn snapshot_at(dir: &Path, now: OffsetDateTime) -> Option<CertificateSnapshot> {
    let ca_text = fs::read_to_string(dir.join(CA_CERT_FILE))
        .or_else(|_| fs::read_to_string(ca_cert_path(dir)))
        .ok()?;
    let ca_blocks = pem_cert_blocks(&ca_text).unwrap_or_default();
    let ca_ders: Vec<Vec<u8>> = ca_blocks.iter().map(|(_, der)| der.clone()).collect();

    let mut certificates = Vec::with_capacity(SERVICES.len() + 1);
    let ca_der = ca_ders.first();
    let ca_metric = measure(KIND_CA, "ca", ca_der, &ca_ders, None, now);
    certificates.push(ca_metric);

    for service in SERVICES {
        let expected: BTreeSet<&str> = service.dns_names.iter().copied().collect();
        let text = fs::read_to_string(leaf_cert_path(dir, service.name)).ok();
        let der = text
            .as_deref()
            .and_then(|text| pem_cert_blocks(text).ok())
            .and_then(|blocks| blocks.into_iter().next().map(|(_, der)| der));
        certificates.push(measure(
            KIND_LEAF,
            service.name,
            der.as_ref(),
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
    der: Option<&Vec<u8>>,
    ca_ders: &[Vec<u8>],
    expected_sans: Option<&BTreeSet<&str>>,
    now: OffsetDateTime,
) -> CertificateMetric {
    let mut metric = CertificateMetric {
        kind,
        service: service.to_owned(),
        present: der.is_some(),
        expiry_timestamp_seconds: None,
        remaining_seconds: None,
        valid: false,
        verified: false,
        san_drift: false,
        san_drift_names: 0,
        failure: true,
    };
    let Some(der) = der else {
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
        // A leaf verifies against any root still trusted in the active bundle
        // (the dual-trust overlap carries two roots during a staged rollover).
        ca_ders.iter().any(|ca_der| {
            x509_parser::parse_x509_certificate(ca_der)
                .ok()
                .is_some_and(|(_, ca)| parsed.verify_signature(Some(ca.public_key())).is_ok())
        })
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
        fs::remove_file(leaf_cert_path(&dir, "redis")).expect("remove leaf");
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
}
