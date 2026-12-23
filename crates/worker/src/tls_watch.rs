//! worker/tls_watch — certificate expiry and validity gauges from the public
//! TLS directory.
//!
//! Purpose: expose the same facts `marula tls status` shows — CA and leaf
//! expiry, remaining lifetime, validity window, verification against the
//! active internal CA and SAN drift — as `marula.tls.*` metrics on the
//! worker's existing OTLP meter. The worker mounts the public certificate copy
//! (`MARULA_TLS_PUBLIC_DIR`, normally `<install>/tls/public`), which carries
//! `ca.crt` and the leaf certificates but no private key of any kind. The
//! snapshot reader never touches private keys, so a metrics-only mount needs
//! none of the host's custody files.
//!
//! The loop is off when `MARULA_TLS_PUBLIC_DIR` is unset: a checkout or a
//! plaintext install emits no certificate series rather than a fictitious
//! zero. When the variable is set but the directory has no `ca.crt`, the tick
//! logs at debug and emits nothing — absence is the honest reading for an
//! install that has not initialized TLS yet.
//!
//! Non-purpose: no rotation, no probe traffic and no key validation. The
//! host-side `marula tls status` and doctor still check that each leaf key
//! matches its certificate.

use std::path::{Path, PathBuf};
use std::time::Duration;

use tokio::sync::watch;

/// Environment variable naming the public certificate directory to sample.
pub const PUBLIC_DIR_ENV: &str = "MARULA_TLS_PUBLIC_DIR";

/// Environment variable overriding the sampling cadence in seconds.
pub const INTERVAL_ENV: &str = "MARULA_TLS_METRICS_INTERVAL_SECS";

/// Default cadence. Certificate expiry moves in days; a minute is frequent
/// enough for alerts and cheap: one small directory of PEM files.
pub const DEFAULT_INTERVAL_SECS: u64 = 60;

/// Minimum cadence, so a typo or a zero cannot spin on the filesystem.
pub const MIN_INTERVAL_SECS: u64 = 10;

/// The configured public certificate directory, or `None` when the metric
/// emitter is not wired on this process.
#[must_use]
pub fn public_dir() -> Option<PathBuf> {
    std::env::var(PUBLIC_DIR_ENV)
        .ok()
        .map(|value| value.trim().to_string())
        .filter(|value| !value.is_empty())
        .map(PathBuf::from)
}

/// Sampling cadence from `MARULA_TLS_METRICS_INTERVAL_SECS`.
#[must_use]
pub fn interval() -> Duration {
    let seconds = std::env::var(INTERVAL_ENV)
        .ok()
        .and_then(|value| value.trim().parse::<u64>().ok())
        .filter(|value| *value >= MIN_INTERVAL_SECS)
        .unwrap_or(DEFAULT_INTERVAL_SECS);
    Duration::from_secs(seconds)
}

/// Read `dir` once and emit the certificate gauges. Returns whether a
/// snapshot was present and emitted.
pub fn sample(dir: &Path) -> bool {
    let Some(snapshot) = core_tls::metrics::snapshot(dir) else {
        core_otel::metrics::clear_tls_snapshot();
        tracing::debug!(
            dir = %dir.display(),
            "TLS public directory has no readable ca.crt; certificate metrics not emitted"
        );
        return false;
    };
    core_otel::metrics::tls_snapshot(&snapshot);
    tracing::trace!(
        dir = %dir.display(),
        certificates = snapshot.certificates.len(),
        failures = snapshot.failures,
        "TLS certificate metrics sampled"
    );
    true
}

/// The housekeeping loop: sample immediately, then every `interval` until
/// shutdown. A read error is a debug log, not a crash; the next tick retries.
pub async fn run(dir: PathBuf, interval: Duration, mut shutdown: watch::Receiver<bool>) {
    loop {
        let tick_dir = dir.clone();
        let sampled = tokio::task::spawn_blocking(move || sample(&tick_dir))
            .await
            .unwrap_or(false);
        if !sampled {
            tracing::debug!(dir = %dir.display(), "TLS certificate metric tick emitted no series");
        }
        tokio::select! {
            _ = shutdown.changed() => return,
            _ = tokio::time::sleep(interval) => {}
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_fresh_public_directory_produces_a_snapshot() {
        let temp = tempfile::tempdir().expect("tempdir");
        let dir = temp.path().join("tls");
        core_tls::cert::init(&dir, false).expect("init");
        let public = dir.join(core_tls::PUBLIC_DIR);
        assert!(
            sample(&public),
            "the public certificate copy of a fresh CA emits a snapshot"
        );
        assert!(
            !public.join("ca.key").exists() && !public.join("postgres.key").exists(),
            "the public metrics copy never carries private keys"
        );
        assert!(sample(&dir), "the host directory also has ca.crt");
    }

    #[test]
    fn an_absent_ca_is_not_a_sampled_series() {
        let temp = tempfile::tempdir().expect("tempdir");
        assert!(!sample(temp.path()));
        assert!(!sample(&temp.path().join("missing")));
    }

    #[test]
    #[serial_test::serial]
    fn env_switches_are_trimmed_and_bounded() {
        unsafe {
            std::env::remove_var(PUBLIC_DIR_ENV);
            std::env::remove_var(INTERVAL_ENV);
        }
        assert_eq!(public_dir(), None);
        assert_eq!(interval(), Duration::from_secs(DEFAULT_INTERVAL_SECS));

        unsafe {
            std::env::set_var(PUBLIC_DIR_ENV, "  /etc/marula/tls-public  ");
            std::env::set_var(INTERVAL_ENV, "5");
        }
        assert_eq!(public_dir(), Some(PathBuf::from("/etc/marula/tls-public")));
        assert_eq!(
            interval(),
            Duration::from_secs(DEFAULT_INTERVAL_SECS),
            "below the floor falls back to the default"
        );
        unsafe { std::env::set_var(INTERVAL_ENV, "30") };
        assert_eq!(interval(), Duration::from_secs(30));
        unsafe { std::env::set_var(INTERVAL_ENV, "not-a-number") };
        assert_eq!(interval(), Duration::from_secs(DEFAULT_INTERVAL_SECS));
        unsafe {
            std::env::set_var(PUBLIC_DIR_ENV, "   ");
            std::env::remove_var(INTERVAL_ENV);
        }
        assert_eq!(public_dir(), None);
        unsafe { std::env::remove_var(PUBLIC_DIR_ENV) };
    }
}
