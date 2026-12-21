//! Atomic leaf rotation with the per-service apply contract.
//!
//! Purpose: keep the host generation swap, the compose copy one-shots, the
//! per-service reload/restart action and the served-certificate proof in one
//! reviewed sequence under `marula tls rotate --apply` (and `tls renew --apply`),
//! with rollback to the previous generation when any service cannot load the
//! new leaf.

use std::collections::BTreeSet;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

use core_tls::cert::{
    leaf_cert_path, lock_dir, rollback_generation_locked, rotate_generation_locked, Rotation,
};
use core_tls::lifecycle::{
    certificate_fingerprint, renew_now_locked, ApplyAction, LiveProof, RenewOutcome, APPLY_CONTRACT,
};

/// Where compose lives for the apply steps.
#[derive(Debug, Clone)]
pub struct ApplyOptions {
    pub compose_file: PathBuf,
    pub env_file: PathBuf,
    pub project: String,
    /// The host TLS directory passed to compose as `MARULA_TLS_DIR` so the
    /// one-shots mount the same directory `--dir` names.
    pub tls_dir: Option<PathBuf>,
    /// Proof retry count and delay; tests set these low.
    pub proof_attempts: u32,
    pub proof_delay_ms: u64,
}

impl ApplyOptions {
    pub fn new(
        compose_file: impl Into<PathBuf>,
        env_file: impl Into<PathBuf>,
        project: impl Into<String>,
    ) -> Self {
        Self {
            compose_file: compose_file.into(),
            env_file: env_file.into(),
            project: project.into(),
            tls_dir: None,
            proof_attempts: 20,
            proof_delay_ms: 250,
        }
    }

    pub fn with_tls_dir(mut self, dir: impl Into<PathBuf>) -> Self {
        self.tls_dir = Some(dir.into());
        self
    }
}

/// Runs one compose (or docker) command and returns stdout on success.
pub trait Runner {
    fn run(&mut self, args: &[String]) -> Result<String, String>;

    /// Run with extra environment values, such as the compose TLS directory.
    fn run_with_env(&mut self, args: &[String], env: &[(&str, &str)]) -> Result<String, String> {
        let _ = env;
        self.run(args)
    }
}

/// The real command runner.
pub struct SystemRunner;

impl Runner for SystemRunner {
    fn run(&mut self, args: &[String]) -> Result<String, String> {
        self.run_with_env(args, &[])
    }

    fn run_with_env(&mut self, args: &[String], env: &[(&str, &str)]) -> Result<String, String> {
        let mut command = Command::new("docker");
        command
            .args(args)
            .stdin(Stdio::null())
            .env_remove("COMPOSE_PROJECT_NAME")
            .env_remove("COMPOSE_FILE");
        for (key, value) in env {
            command.env(key, value);
        }
        let output = command
            .output()
            .map_err(|error| format!("could not run docker: {error}"))?;
        if output.status.success() {
            Ok(String::from_utf8_lossy(&output.stdout).into_owned())
        } else {
            let tail = String::from_utf8_lossy(&output.stderr)
                .lines()
                .rev()
                .take(4)
                .collect::<Vec<_>>()
                .into_iter()
                .rev()
                .collect::<Vec<_>>()
                .join(" / ");
            Err(format!(
                "docker {} exited {}: {tail}",
                args.join(" "),
                output.status
            ))
        }
    }
}

/// One failed apply step, with the service that rejected the new leaf.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ApplyFailure {
    pub service: Option<String>,
    pub message: String,
}

impl std::fmt::Display for ApplyFailure {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match &self.service {
            Some(service) => write!(f, "{service}: {}", self.message),
            None => write!(f, "{}", self.message),
        }
    }
}

fn compose_prefix(options: &ApplyOptions) -> Vec<String> {
    let mut args = vec![
        "compose".to_string(),
        "--project-name".to_string(),
        options.project.clone(),
        "--env-file".to_string(),
        options.env_file.display().to_string(),
        "-f".to_string(),
        options.compose_file.display().to_string(),
    ];
    let install_dir = options
        .env_file
        .parent()
        .filter(|parent| !parent.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."));
    for overlay in ["marula.restart.yml", "marula.images.yml"] {
        let path = install_dir.join(overlay);
        if path.is_file() {
            args.push("-f".to_string());
            args.push(path.display().to_string());
        }
    }
    args.push("--profile".to_string());
    args.push("pooler".to_string());
    args
}

fn run_tls(
    runner: &mut dyn Runner,
    options: &ApplyOptions,
    args: &[String],
) -> Result<String, String> {
    if let Some(dir) = &options.tls_dir {
        let dir = dir.display().to_string();
        runner.run_with_env(args, &[("MARULA_TLS_DIR", dir.as_str())])
    } else {
        runner.run(args)
    }
}

fn compose_args(options: &ApplyOptions, tail: &[&str]) -> Vec<String> {
    let mut args = compose_prefix(options);
    args.extend(tail.iter().map(|arg| (*arg).to_string()));
    args
}

/// Ask compose which services are running; a service that is not running is
/// not restarted or probed.
pub fn query_active_services(
    runner: &mut dyn Runner,
    options: &ApplyOptions,
) -> Result<BTreeSet<String>, String> {
    let args = compose_args(options, &["ps", "--services", "--filter", "status=running"]);
    let output = run_tls(runner, options, &args)?;
    Ok(output
        .lines()
        .map(str::trim)
        .filter(|line| !line.is_empty())
        .map(str::to_owned)
        .collect())
}

/// Drop services whose transport TLS switch is explicitly off in the env
/// file, so an install that turns only one link on is not restarted or proven
/// on the plaintext one. A missing env file leaves the active set unchanged.
fn filter_enabled_services(options: &ApplyOptions, active: BTreeSet<String>) -> BTreeSet<String> {
    let Ok(text) = std::fs::read_to_string(&options.env_file) else {
        return active;
    };
    let value = |name: &str| {
        text.lines()
            .filter_map(|line| line.trim().strip_prefix(&format!("{name}=")))
            .map(|value| value.trim().trim_matches('"').trim_matches('\''))
            .next_back()
    };
    let off = |name: &str| {
        value(name).is_some_and(|value| {
            matches!(
                value.to_ascii_lowercase().as_str(),
                "off" | "0" | "false" | "no"
            )
        })
    };
    let postgres_off = off("MARULA_POSTGRES_SSL");
    let redis_off = off("MARULA_REDIS_SSL");
    active
        .into_iter()
        .filter(|service| match service.as_str() {
            "postgres" | "pgbouncer" => !postgres_off,
            "redis" => !redis_off,
            _ => true,
        })
        .collect()
}

/// The one-shots the active services need, in contract order, deduplicated.
fn copy_oneshots(active: &BTreeSet<String>) -> Vec<&'static str> {
    let mut out = Vec::new();
    for entry in APPLY_CONTRACT {
        if !active.contains(entry.service) {
            continue;
        }
        if let Some(oneshot) = entry.copy_oneshot {
            if !out.contains(&oneshot) {
                out.push(oneshot);
            }
        }
    }
    out
}

fn action_text(entry: &core_tls::lifecycle::ApplyContract) -> String {
    match entry.action {
        ApplyAction::Reload if entry.service == "postgres" => {
            "reload (select pg_reload_conf())".to_string()
        }
        ApplyAction::Reload => format!("reload {}", entry.service),
        ApplyAction::Restart => format!("restart {}", entry.service),
        ApplyAction::Pending(note) => format!("pending: {note}"),
    }
}

/// Every service and action the rotation would take, before anything is
/// written. Used by `marula tls rotate --dry-run`.
pub fn dry_run_text() -> String {
    let mut out = String::new();
    out.push_str("rotation apply contract (no files written):\n");
    for entry in APPLY_CONTRACT {
        let copy = match entry.copy_oneshot {
            Some(oneshot) => format!("copy via {oneshot}"),
            None => "no copy yet".to_string(),
        };
        let proof = match entry.proof {
            Some(LiveProof::CertificateFingerprint { connect, .. }) => {
                format!("verify served certificate fingerprint at {connect}")
            }
            None => "no proof yet".to_string(),
        };
        out.push_str(&format!(
            "  {}: {}; {}; {}\n",
            entry.service,
            copy,
            action_text(entry),
            proof
        ));
    }
    out
}

fn run_action(
    runner: &mut dyn Runner,
    options: &ApplyOptions,
    service: &str,
) -> Result<(), ApplyFailure> {
    match service {
        "postgres" => {
            let args = compose_args(
                options,
                &[
                    "exec",
                    "-T",
                    "postgres",
                    "psql",
                    "-U",
                    "marula",
                    "-d",
                    "marula",
                    "-tAc",
                    "select pg_reload_conf()",
                ],
            );
            run_tls(runner, options, &args).map_err(|message| ApplyFailure {
                service: Some("postgres".to_string()),
                message: format!("reload failed: {message}"),
            })?;
        }
        other => {
            let args = compose_args(options, &["restart", other]);
            run_tls(runner, options, &args).map_err(|message| ApplyFailure {
                service: Some(other.to_string()),
                message: format!("restart failed: {message}"),
            })?;
        }
    }
    Ok(())
}

fn verify_proof(
    runner: &mut dyn Runner,
    options: &ApplyOptions,
    dir: &Path,
    service: &str,
    proof: LiveProof,
) -> Result<(), ApplyFailure> {
    let LiveProof::CertificateFingerprint {
        client_service,
        connect,
        servername,
        starttls,
    } = proof;
    let expected = std::fs::read_to_string(leaf_cert_path(dir, service))
        .ok()
        .and_then(|text| certificate_fingerprint(&text))
        .ok_or_else(|| ApplyFailure {
            service: Some(service.to_string()),
            message: "could not read the expected leaf fingerprint".to_string(),
        })?;
    let mut args = compose_args(
        options,
        &[
            "run",
            "--rm",
            "--no-deps",
            "-T",
            "--entrypoint",
            "openssl",
            client_service,
            "s_client",
            "-connect",
            connect,
            "-servername",
            servername,
            "-verify_hostname",
            servername,
        ],
    );
    if let Some(protocol) = starttls {
        args.push("-starttls".to_string());
        args.push(protocol.to_string());
    }
    args.push("-CAfile".to_string());
    args.push("/etc/marula/tls/ca.crt".to_string());
    args.push("-verify_return_error".to_string());
    let attempts = options.proof_attempts.max(1);
    let mut last = "no proof attempt ran".to_string();
    for attempt in 0..attempts {
        match run_tls(runner, options, &args) {
            Ok(output) => match certificate_fingerprint(&output) {
                Some(found) if found == expected => return Ok(()),
                Some(found) => {
                    last = format!("served certificate fingerprint {found}, expected {expected}");
                }
                None => {
                    last = "the handshake returned no certificate".to_string();
                }
            },
            Err(error) => last = error,
        }
        if attempt + 1 < attempts && options.proof_delay_ms > 0 {
            std::thread::sleep(std::time::Duration::from_millis(options.proof_delay_ms));
        }
    }
    Err(ApplyFailure {
        service: Some(service.to_string()),
        message: format!("served certificate is not the new leaf: {last}"),
    })
}

/// Copy, reload/restart and verify every active service.
fn apply_active(
    runner: &mut dyn Runner,
    options: &ApplyOptions,
    dir: &Path,
    active: &BTreeSet<String>,
    rollback: bool,
) -> Result<Vec<String>, ApplyFailure> {
    let mut done = Vec::new();
    for oneshot in copy_oneshots(active) {
        let args = compose_args(options, &["run", "--rm", oneshot]);
        run_tls(runner, options, &args).map_err(|message| ApplyFailure {
            service: None,
            message: format!("copy via {oneshot} failed: {message}"),
        })?;
        done.push(format!("copied via {oneshot}"));
    }
    for entry in APPLY_CONTRACT {
        if !active.contains(entry.service) || matches!(entry.action, ApplyAction::Pending(_)) {
            continue;
        }
        run_action(runner, options, entry.service)?;
        done.push(format!("{} {}", action_text(entry), entry.service));
        if !rollback {
            if let Some(proof) = entry.proof {
                verify_proof(runner, options, dir, entry.service, proof)?;
                done.push(format!("verified {}", entry.service));
            }
        }
    }
    Ok(done)
}

fn rollback_services(
    runner: &mut dyn Runner,
    options: &ApplyOptions,
    dir: &Path,
    previous: Option<&str>,
    active: &BTreeSet<String>,
) -> String {
    let mut notes: Vec<String> = Vec::new();
    if let Some(previous) = previous {
        match rollback_generation_locked(dir, previous) {
            Ok(()) => notes.push(format!("restored generation {previous}")),
            Err(error) => notes.push(format!("could not restore generation {previous}: {error}")),
        }
    } else {
        notes.push("no previous generation was retained".to_string());
    }
    if let Err(failure) = apply_active(runner, options, dir, active, true) {
        notes.push(format!("services may still hold the new leaf: {failure}"));
    } else {
        notes.push("services reloaded the previous generation".to_string());
    }
    notes.join("; ")
}

/// Rotate every leaf and apply the result to the running compose stack.
pub fn perform_rotation(
    dir: &Path,
    runner: &mut dyn Runner,
    options: &ApplyOptions,
    active: Option<BTreeSet<String>>,
    dry_run: bool,
) -> Result<String, String> {
    if dry_run {
        return Ok(dry_run_text());
    }
    let options = options.clone().with_tls_dir(dir);
    let _lock = lock_dir(dir).map_err(|error| error.to_string())?;
    let active = match active {
        Some(active) => active,
        None => query_active_services(runner, &options)?,
    };
    let active = filter_enabled_services(&options, active);
    let rotation: Rotation = rotate_generation_locked(dir).map_err(|error| error.to_string())?;
    if active.is_empty() {
        return Ok(format!(
            "rotated every leaf in {}; no running compose services matched, so nothing was reloaded",
            dir.display()
        ));
    }
    match apply_active(runner, &options, dir, &active, false) {
        Ok(done) => Ok(format!(
            "rotated every leaf in {}; {}",
            dir.display(),
            done.join(", ")
        )),
        Err(failure) => {
            let rollback =
                rollback_services(runner, &options, dir, rotation.previous.as_deref(), &active);
            Err(format!(
                "rotation of {} failed: {failure}; rollback: {rollback}",
                dir.display()
            ))
        }
    }
}

/// Renew inside the window and apply when leaves were reissued or a due CA
/// rollover committed.
pub fn perform_renewal(
    dir: &Path,
    runner: &mut dyn Runner,
    options: &ApplyOptions,
    active: Option<BTreeSet<String>>,
    dry_run: bool,
    within_days: i64,
) -> Result<String, String> {
    if dry_run {
        let status = core_tls::lifecycle::status(dir);
        let reasons = status.renewal_reasons(within_days);
        if reasons.is_empty() {
            return Ok(format!(
                "renewal dry run: no-op (every leaf is valid beyond {within_days} day(s))"
            ));
        }
        return Ok(format!(
            "renewal dry run: would reissue leaves ({})\n{}",
            reasons.join("; "),
            dry_run_text()
        ));
    }
    let options = options.clone().with_tls_dir(dir);
    let _lock = lock_dir(dir).map_err(|error| error.to_string())?;
    // Discover before mutating: a failed discovery leaves the leaves due for
    // the next run instead of renewing them without applying to services.
    let active = match active {
        Some(active) => active,
        None => query_active_services(runner, &options)?,
    };
    let active = filter_enabled_services(&options, active);
    let outcome: RenewOutcome =
        renew_now_locked(dir, within_days).map_err(|error| error.to_string())?;
    if !outcome.renewed && !outcome.ca_committed {
        return Ok(outcome.summary);
    }
    if active.is_empty() {
        return Ok(format!(
            "{}; no running compose services matched, so nothing was reloaded",
            outcome.summary
        ));
    }
    match apply_active(runner, &options, dir, &active, false) {
        Ok(done) => Ok(format!("{}; {}", outcome.summary, done.join(", "))),
        Err(failure) => {
            let rollback = rollback_services(
                runner,
                &options,
                dir,
                outcome.previous_generation.as_deref(),
                &active,
            );
            Err(format!(
                "renewal apply for {} failed: {failure}; rollback: {rollback}",
                dir.display()
            ))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use core_tls::cert::init;
    use std::fs;

    struct FakeRunner {
        dir: PathBuf,
        calls: Vec<String>,
        env_calls: Vec<Vec<(String, String)>>,
        fail_on: Option<String>,
        failed_once: bool,
    }

    impl FakeRunner {
        fn new(dir: &Path) -> Self {
            Self {
                dir: dir.to_path_buf(),
                calls: Vec::new(),
                env_calls: Vec::new(),
                fail_on: None,
                failed_once: false,
            }
        }
    }

    impl Runner for FakeRunner {
        fn run_with_env(
            &mut self,
            args: &[String],
            env: &[(&str, &str)],
        ) -> Result<String, String> {
            self.env_calls.push(
                env.iter()
                    .map(|(key, value)| ((*key).to_string(), (*value).to_string()))
                    .collect(),
            );
            self.run(args)
        }

        fn run(&mut self, args: &[String]) -> Result<String, String> {
            let line = args.join(" ");
            self.calls.push(line.clone());
            if let Some(fail_on) = &self.fail_on {
                if !self.failed_once && line.contains(fail_on) {
                    self.failed_once = true;
                    return Err(format!("simulated failure on {fail_on}"));
                }
            }
            if line.contains("s_client") {
                let connect = args
                    .iter()
                    .position(|arg| arg == "-connect")
                    .and_then(|index| args.get(index + 1))
                    .cloned()
                    .unwrap_or_default();
                let service = connect.split(':').next().unwrap_or("");
                let cert = fs::read_to_string(leaf_cert_path(&self.dir, service))
                    .map_err(|error| error.to_string())?;
                return Ok(format!("CONNECTED\n{cert}\n"));
            }
            Ok(String::new())
        }
    }

    fn options() -> ApplyOptions {
        let mut options = ApplyOptions::new("deploy/docker-compose.yml", "marula.env", "marula");
        options.proof_attempts = 1;
        options.proof_delay_ms = 0;
        options
    }

    fn active() -> BTreeSet<String> {
        ["postgres", "pgbouncer", "redis"]
            .into_iter()
            .map(str::to_string)
            .collect()
    }

    fn leaf_bytes(dir: &Path) -> Vec<u8> {
        fs::read(leaf_cert_path(dir, "postgres")).expect("postgres leaf")
    }

    #[test]
    fn dry_run_names_every_service_and_action_without_writing() {
        let text = dry_run_text();
        for expected in [
            "postgres: copy via postgres-tls; reload (select pg_reload_conf()); verify served certificate fingerprint",
            "pgbouncer: copy via postgres-tls; restart pgbouncer; verify served certificate fingerprint",
            "redis: copy via valkey-tls; restart redis; verify served certificate fingerprint",
            "garage: no copy yet; pending: S3 terminator",
            "smtp: no copy yet; pending: SMTP STARTTLS",
            "otel-collector: no copy yet; pending: otel-collector OTLP listener not yet served over TLS",
            "http-listeners: no copy yet; pending: HTTP listeners not yet served over TLS",
        ] {
            assert!(text.contains(expected), "missing {expected:?} in:\n{text}");
        }
    }

    #[test]
    fn successful_rotation_applies_and_proves_each_service() {
        let temp = tempfile::tempdir().expect("tempdir");
        let dir = temp.path().join("tls");
        init(&dir, false).expect("init");
        let before = leaf_bytes(&dir);
        let mut runner = FakeRunner::new(&dir);
        let result =
            perform_rotation(&dir, &mut runner, &options(), Some(active()), false).expect("rotate");
        assert!(result.contains("verified postgres"), "{result}");
        assert!(result.contains("verified pgbouncer"), "{result}");
        assert!(result.contains("verified redis"), "{result}");
        assert_ne!(leaf_bytes(&dir), before);
        assert!(runner
            .calls
            .iter()
            .any(|call| call.contains("run --rm postgres-tls")));
        assert!(runner
            .calls
            .iter()
            .any(|call| call.contains("run --rm valkey-tls")));
        assert!(runner
            .calls
            .iter()
            .any(|call| call.contains("select pg_reload_conf()")));
        assert!(runner
            .calls
            .iter()
            .any(|call| call.contains("restart pgbouncer")));
        assert!(runner
            .calls
            .iter()
            .any(|call| call.contains("restart redis")));
        assert!(runner
            .calls
            .iter()
            .any(|call| call.contains("s_client -connect redis:6380")));
    }

    #[test]
    fn restart_failure_rolls_back_the_host_generation_and_services() {
        let temp = tempfile::tempdir().expect("tempdir");
        let dir = temp.path().join("tls");
        init(&dir, false).expect("init");
        let before = leaf_bytes(&dir);
        let mut runner = FakeRunner::new(&dir);
        runner.fail_on = Some("restart pgbouncer".to_string());
        let error = perform_rotation(&dir, &mut runner, &options(), Some(active()), false)
            .expect_err("pgbouncer restart fails");
        assert!(error.contains("pgbouncer"), "{error}");
        assert!(error.contains("rollback"), "{error}");
        assert_eq!(
            leaf_bytes(&dir),
            before,
            "the previous generation is active again"
        );
        assert!(
            runner
                .calls
                .iter()
                .filter(|call| call.contains("run --rm postgres-tls"))
                .count()
                >= 2,
            "rollback re-copies the previous generation: {:?}",
            runner.calls
        );
        assert!(
            runner
                .calls
                .iter()
                .any(|call| call.contains("restart postgres")
                    || call.contains("select pg_reload_conf()")),
            "rollback reloads the services it touched"
        );
    }

    #[test]
    fn partial_copy_failure_rolls_back_before_any_service_action() {
        let temp = tempfile::tempdir().expect("tempdir");
        let dir = temp.path().join("tls");
        init(&dir, false).expect("init");
        let before = leaf_bytes(&dir);
        let mut runner = FakeRunner::new(&dir);
        runner.fail_on = Some("run --rm postgres-tls".to_string());
        let error = perform_rotation(&dir, &mut runner, &options(), Some(active()), false)
            .expect_err("copy fails");
        assert!(error.contains("postgres-tls"), "{error}");
        assert_eq!(leaf_bytes(&dir), before);
        let first_action = runner
            .calls
            .iter()
            .position(|call| {
                call.contains("select pg_reload_conf()")
                    || call.contains("restart pgbouncer")
                    || call.contains("restart redis")
            })
            .expect("rollback reloaded the services");
        assert!(
            first_action >= 2,
            "no action runs before the failed copy is rolled back: {:?}",
            runner.calls
        );
        assert!(runner.calls[0].contains("run --rm postgres-tls"));
        assert!(runner.calls[1].contains("run --rm postgres-tls"));
        assert!(runner.calls[1].contains("rollback") || runner.calls[1].contains("postgres-tls"));
    }

    #[test]
    fn dry_run_rotation_changes_nothing() {
        let temp = tempfile::tempdir().expect("tempdir");
        let dir = temp.path().join("tls");
        init(&dir, false).expect("init");
        let before = leaf_bytes(&dir);
        let mut runner = FakeRunner::new(&dir);
        let text =
            perform_rotation(&dir, &mut runner, &options(), Some(active()), true).expect("dry run");
        assert!(text.contains("no files written"));
        assert_eq!(leaf_bytes(&dir), before);
        assert!(runner.calls.is_empty());
    }

    #[test]
    fn renewal_discovers_services_before_mutating_certificates() {
        let temp = tempfile::tempdir().expect("tempdir");
        let dir = temp.path().join("tls");
        init(&dir, false).expect("init");
        std::fs::remove_file(leaf_cert_path(&dir, "redis")).expect("remove leaf");
        let mut runner = FakeRunner::new(&dir);
        runner.fail_on = Some("ps --services".to_string());
        let error = perform_renewal(&dir, &mut runner, &options(), None, false, 30)
            .expect_err("discovery fails");
        assert!(error.contains("ps --services"), "{error}");
        assert!(
            !leaf_cert_path(&dir, "redis").exists(),
            "the failed discovery leaves the renewal due for the next attempt"
        );
    }

    #[test]
    fn compose_apply_includes_generated_overrides_beside_the_env_file() {
        let temp = tempfile::tempdir().expect("tempdir");
        std::fs::write(temp.path().join("marula.images.yml"), "services: {}\n").expect("image");
        let options = ApplyOptions::new(
            "deploy/docker-compose.yml",
            temp.path().join("marula.env"),
            "marula",
        );
        let args = compose_args(&options, &["ps"]);
        let text = args.join(" ");
        assert!(
            text.contains(&format!(
                "-f {}",
                temp.path().join("marula.images.yml").display()
            )),
            "the install's image override is included: {text}"
        );
    }
}
