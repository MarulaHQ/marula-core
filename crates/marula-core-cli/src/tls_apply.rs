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
    ca_cert_path, leaf_cert_path, lock_dir, rollback_generation_locked,
    rotate_generation_keeping_locked, Rotation,
};
use core_tls::lifecycle::{
    active_generation_id, certificate_fingerprint, record_services_applied, renew_now_locked,
    rollover_ready_to_commit, services_applied_generation, ApplyAction, LiveProof, RenewOutcome,
    APPLY_CONTRACT,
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

/// Which transport links are switched on in the selected env file.
///
/// Compose defaults both switches to `off`; a missing switch is therefore
/// disabled, not enabled. Only when the env file cannot be read at all (the
/// test helper's case) does the active service list stand in for the switches.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct TlsSwitches {
    postgres: bool,
    redis: bool,
    s3: bool,
    http: bool,
}

impl TlsSwitches {
    fn resolve(options: &ApplyOptions, active: &BTreeSet<String>) -> Self {
        let Ok(text) = std::fs::read_to_string(&options.env_file) else {
            return Self {
                postgres: active.contains("postgres") || active.contains("pgbouncer"),
                redis: active.contains("redis"),
                s3: active.contains("s3-tls"),
                http: active.contains("http-proxy"),
            };
        };
        let value = |name: &str| {
            text.lines()
                .filter_map(|line| line.trim().strip_prefix(&format!("{name}=")))
                .map(|value| value.trim().trim_matches('"').trim_matches('\''))
                .next_back()
        };
        let on = |name: &str| {
            value(name).is_some_and(|value| {
                !matches!(
                    value.to_ascii_lowercase().as_str(),
                    "off" | "0" | "false" | "no"
                )
            })
        };
        Self {
            postgres: on("MARULA_POSTGRES_SSL"),
            redis: on("MARULA_REDIS_SSL"),
            s3: on("MARULA_S3_SSL"),
            http: on("MARULA_HTTP_TLS"),
        }
    }

    fn filter_active(self, active: BTreeSet<String>) -> BTreeSet<String> {
        active
            .into_iter()
            .filter(|service| match service.as_str() {
                "postgres" | "pgbouncer" => self.postgres,
                "redis" => self.redis,
                "garage" | "s3-tls" => self.s3,
                "http-proxy" => self.http,
                _ => true,
            })
            .collect()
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

fn docker_command(args: &[String], env: &[(&str, &str)]) -> Command {
    let mut command = Command::new("docker");
    command.args(args).stdin(Stdio::null());
    // Remove every shell copy of a value the selected env file owns before
    // adding the explicit overrides, so Compose mirrors the file the copy
    // and restart steps read.
    crate::install::compose::scrub_environment(&mut command);
    for (key, value) in env {
        command.env(key, value);
    }
    command
}

impl Runner for SystemRunner {
    fn run(&mut self, args: &[String]) -> Result<String, String> {
        self.run_with_env(args, &[])
    }

    fn run_with_env(&mut self, args: &[String], env: &[(&str, &str)]) -> Result<String, String> {
        let output = docker_command(args, env)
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

/// Resolve a relative TLS directory against the process working directory so
/// Compose and the exported `MARULA_TLS_DIR` name one absolute directory.
fn absolute_dir(dir: &Path) -> PathBuf {
    if let Ok(path) = std::fs::canonicalize(dir) {
        return path;
    }
    if dir.is_absolute() {
        dir.to_path_buf()
    } else {
        std::env::current_dir()
            .unwrap_or_else(|_| PathBuf::from("."))
            .join(dir)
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

/// Drop services whose transport TLS link is disabled in the env file, so an
/// install that turns only one link on is not restarted or proven on the
/// plaintext one. A missing env file leaves the active set unchanged.
fn filter_enabled_services(
    options: &ApplyOptions,
    active: BTreeSet<String>,
) -> (BTreeSet<String>, TlsSwitches) {
    let switches = TlsSwitches::resolve(options, &active);
    (switches.filter_active(active), switches)
}

/// The one-shots the active services and trust anchor need, in contract order,
/// deduplicated.
///
/// `postgres-tls` also publishes the shared CA that the application clients
/// and the TLS probes verify against, so Valkey or S3 TLS keeps it even when
/// PostgreSQL itself is plaintext.
fn copy_oneshots(active: &BTreeSet<String>, switches: TlsSwitches) -> Vec<&'static str> {
    let mut out = Vec::new();
    if (switches.redis || switches.s3 || switches.http) && !out.contains(&"postgres-tls") {
        out.push("postgres-tls");
    }
    for entry in APPLY_CONTRACT {
        if !active.contains(entry.action_service) {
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
        ApplyAction::Reload => format!("reload {}", entry.action_service),
        ApplyAction::Restart => format!("restart {}", entry.action_service),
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
        let label = if entry.leaf == entry.service {
            entry.service.to_string()
        } else {
            format!("{} ({})", entry.service, entry.leaf)
        };
        out.push_str(&format!(
            "  {label}: {copy}; {}; {proof}\n",
            action_text(entry)
        ));
    }
    out
}

fn run_action(
    runner: &mut dyn Runner,
    options: &ApplyOptions,
    entry: &core_tls::lifecycle::ApplyContract,
) -> Result<(), ApplyFailure> {
    let service = entry.action_service;
    match entry.action {
        ApplyAction::Reload if entry.service == "postgres" => {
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
        _ => {
            let args = compose_args(options, &["restart", service]);
            run_tls(runner, options, &args).map_err(|message| ApplyFailure {
                service: Some(service.to_string()),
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
    leaf: &str,
    proof: LiveProof,
) -> Result<(), ApplyFailure> {
    let LiveProof::CertificateFingerprint {
        client_service,
        connect,
        servername,
        starttls,
    } = proof;
    let expected = std::fs::read_to_string(leaf_cert_path(dir, leaf))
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
    switches: TlsSwitches,
) -> Result<Vec<String>, ApplyFailure> {
    let mut done = Vec::new();
    let mut restarted: BTreeSet<&str> = BTreeSet::new();
    for oneshot in copy_oneshots(active, switches) {
        let args = compose_args(options, &["run", "--rm", oneshot]);
        run_tls(runner, options, &args).map_err(|message| ApplyFailure {
            service: None,
            message: format!("copy via {oneshot} failed: {message}"),
        })?;
        done.push(format!("copied via {oneshot}"));
    }
    for entry in APPLY_CONTRACT {
        if !active.contains(entry.action_service) || matches!(entry.action, ApplyAction::Pending(_))
        {
            continue;
        }
        if restarted.insert(entry.action_service) {
            run_action(runner, options, entry)?;
            done.push(action_text(entry));
        }
        if let Some(proof) = entry.proof {
            verify_proof(runner, options, dir, entry.service, entry.leaf, proof)?;
            done.push(format!("verified {}", entry.leaf));
        }
    }
    // core-api and the worker hold clients built from the CA bytes they read
    // at start (Valkey for the worker, S3 for both). A CA rollover replaces
    // that file in the shared volume without changing their processes, so
    // restart the holding processes after the copy to rebuild trust.
    let mut restart = BTreeSet::new();
    if switches.redis && active.contains("worker") {
        restart.insert("worker");
    }
    if switches.s3 || switches.http {
        for service in ["core-api", "worker"] {
            if active.contains(service) {
                restart.insert(service);
            }
        }
    }
    for service in restart {
        let args = compose_args(options, &["restart", service]);
        run_tls(runner, options, &args).map_err(|message| ApplyFailure {
            service: Some(service.to_string()),
            message: format!("restart failed: {message}"),
        })?;
        done.push(format!("restart {service}"));
    }
    Ok(done)
}

fn rollback_services(
    runner: &mut dyn Runner,
    options: &ApplyOptions,
    dir: &Path,
    previous: Option<&str>,
    active: &BTreeSet<String>,
    switches: TlsSwitches,
) -> (String, bool, Option<String>) {
    let mut notes: Vec<String> = Vec::new();
    let Some(previous) = previous else {
        notes.push("no previous generation was retained".to_string());
        return (notes.join("; "), false, None);
    };
    let public_warning = match rollback_generation_locked(dir, previous) {
        Ok(warning) => {
            notes.push(format!("restored generation {previous}"));
            warning
        }
        Err(error) => {
            notes.push(format!("could not restore generation {previous}: {error}"));
            // Do not copy/reload services against a host tree that is still the
            // new generation while calling it a rollback.
            return (notes.join("; "), false, None);
        }
    };
    match apply_active(runner, options, dir, active, switches) {
        Ok(done) => {
            notes.push(format!(
                "services reloaded and verified the previous generation: {}",
                done.join(", ")
            ));
            (notes.join("; "), true, public_warning)
        }
        Err(failure) => {
            notes.push(format!("services may still hold the new leaf: {failure}"));
            (notes.join("; "), false, public_warning)
        }
    }
}

fn audit_target(dir: &Path) -> (Option<String>, Option<String>) {
    let generation = active_generation_id(dir);
    let fingerprint = std::fs::read_to_string(ca_cert_path(dir))
        .ok()
        .and_then(|text| certificate_fingerprint(&text));
    (generation, fingerprint)
}

fn record_apply_at(
    dir: &Path,
    outcome: &str,
    generation: Option<&str>,
    previous_generation: Option<&str>,
    fingerprint: Option<&str>,
    detail: &str,
) -> Option<String> {
    core_tls::audit::warning(core_tls::audit::record(
        dir,
        core_tls::audit::AuditFields::new("apply", outcome)
            .generation(generation)
            .previous_generation(previous_generation)
            .root_fingerprint(fingerprint)
            .detail(Some(detail)),
    ))
}

fn record_apply_warning(
    dir: &Path,
    outcome: &str,
    previous_generation: Option<&str>,
    detail: &str,
) -> Option<String> {
    let (generation, fingerprint) = audit_target(dir);
    record_apply_at(
        dir,
        outcome,
        generation.as_deref(),
        previous_generation,
        fingerprint.as_deref(),
        detail,
    )
}

fn append_warning(message: &mut String, warning: Option<String>) {
    if let Some(warning) = warning {
        message.push_str(&format!(" ({warning})"));
    }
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
    let absolute = absolute_dir(dir);
    let dir = absolute.as_path();
    let options = options.clone().with_tls_dir(dir);
    let lock = lock_dir(dir).map_err(|error| error.to_string())?;
    let active = match active {
        Some(active) => active,
        None => match query_active_services(runner, &options) {
            Ok(active) => active,
            Err(error) => {
                let detail = format!("service discovery failed: {error}");
                let mut message = error;
                append_warning(
                    &mut message,
                    record_apply_warning(dir, "failed", None, &detail),
                );
                return Err(message);
            }
        },
    };
    let (active, switches) = filter_enabled_services(&options, active);
    let applied_before = services_applied_generation(dir);
    let retain: Vec<&str> = applied_before.as_deref().into_iter().collect();
    let rotation: Rotation = match rotate_generation_keeping_locked(dir, &retain) {
        Ok(rotation) => rotation,
        Err(error) => {
            let detail = format!("rotation failed: {error}");
            let mut message = error.to_string();
            append_warning(
                &mut message,
                record_apply_warning(dir, "failed", applied_before.as_deref(), &detail),
            );
            return Err(message);
        }
    };
    if active.is_empty() {
        // No service accepted this generation, so this is not a deployment
        // receipt; report the host rotation without recording an apply/ok row.
        let mut message = format!(
            "rotated every leaf in {}; no running compose services matched, so nothing was reloaded",
            dir.display()
        );
        append_warning(&mut message, rotation.generation.audit_warning.clone());
        append_warning(&mut message, rotation.generation.public_warning.clone());
        drop(lock);
        let _ = core_tls::snapshot::write_status_snapshot(dir);
        return Ok(message);
    }
    match apply_active(runner, &options, dir, &active, switches) {
        Ok(done) => {
            if done.is_empty() {
                // Running services matched discovery but none had a TLS action,
                // so no service accepted this generation: do not write a
                // deployment receipt or advance the applied marker.
                let mut message = format!(
                    "rotated every leaf in {}; no running compose service matched a TLS action, so nothing was reloaded",
                    dir.display()
                );
                append_warning(&mut message, rotation.generation.audit_warning.clone());
                append_warning(&mut message, rotation.generation.public_warning.clone());
                drop(lock);
                let _ = core_tls::snapshot::write_status_snapshot(dir);
                return Ok(message);
            }
            let recorded = record_services_applied(dir);
            let mut message = format!(
                "rotated every leaf in {}; {}",
                dir.display(),
                done.join(", ")
            );
            if let Err(error) = recorded {
                message.push_str(&format!(
                    " (services applied, but the applied generation could not be recorded: {error})"
                ));
            }
            append_warning(&mut message, rotation.generation.audit_warning.clone());
            append_warning(&mut message, rotation.generation.public_warning.clone());
            let apply_warning =
                record_apply_warning(dir, "ok", rotation.previous.as_deref(), &message);
            append_warning(&mut message, apply_warning);
            drop(lock);
            let _ = core_tls::snapshot::write_status_snapshot(dir);
            Ok(message)
        }
        Err(failure) => {
            let rollback_target = applied_before.as_deref().or(rotation.previous.as_deref());
            // Capture the generation and its root fingerprint before the
            // rollback restores the destination, so the failed-apply row names
            // the generation whose application failed.
            let (failed_generation, failed_fingerprint) = audit_target(dir);
            let (rollback, restored, rollback_public_warning) =
                rollback_services(runner, &options, dir, rollback_target, &active, switches);
            let rollback = match rollback_public_warning {
                Some(warning) => format!("{warning}; {rollback}"),
                None => rollback,
            };
            if restored {
                let _ = record_services_applied(dir);
            }
            let detail = format!("{failure}; rollback: {rollback}");
            let mut audit_warnings = Vec::new();
            if let Some(warning) = rotation.generation.audit_warning.clone() {
                audit_warnings.push(warning);
            }
            if let Some(warning) = rotation.generation.public_warning.clone() {
                audit_warnings.push(warning);
            }
            if let Some(warning) = record_apply_at(
                dir,
                "failed",
                failed_generation.as_deref(),
                rollback_target,
                failed_fingerprint.as_deref(),
                &detail,
            ) {
                audit_warnings.push(warning);
            }
            let (generation, fingerprint) = audit_target(dir);
            if let Some(warning) = core_tls::audit::warning(core_tls::audit::record(
                dir,
                core_tls::audit::AuditFields::new(
                    "rollback",
                    if restored { "rolled-back" } else { "failed" },
                )
                .generation(generation.as_deref())
                .previous_generation(failed_generation.as_deref())
                .root_fingerprint(fingerprint.as_deref())
                .detail(Some(&rollback)),
            )) {
                audit_warnings.push(warning);
            }
            drop(lock);
            let _ = core_tls::snapshot::write_status_snapshot(dir);
            let mut message = format!(
                "rotation of {} failed: {failure}; rollback: {rollback}",
                dir.display()
            );
            for warning in audit_warnings {
                append_warning(&mut message, Some(warning));
            }
            Err(message)
        }
    }
}

/// Renew inside the window and apply when leaves were reissued, a due CA
/// rollover committed, or a previous publication was never loaded by services.
pub fn perform_renewal(
    dir: &Path,
    runner: &mut dyn Runner,
    options: &ApplyOptions,
    active: Option<BTreeSet<String>>,
    dry_run: bool,
    within_days: i64,
) -> Result<String, String> {
    let absolute = absolute_dir(dir);
    let dir = absolute.as_path();
    if dry_run {
        let status = core_tls::lifecycle::status(dir);
        let reasons = status.renewal_reasons(within_days);
        let due = status.rollover.state == "staged" && status.rollover.due;
        let ready = due && rollover_ready_to_commit(dir);
        if reasons.is_empty() && !due {
            return Ok(format!(
                "renewal dry run: no-op (every leaf is valid beyond {within_days} day(s))"
            ));
        }
        let mut actions = Vec::new();
        if !reasons.is_empty() {
            actions.push(format!("reissue leaves ({})", reasons.join("; ")));
        }
        if ready {
            actions
                .push("commit the staged CA rollover and apply the new trust material".to_string());
        } else if due {
            actions.push(
                "apply the staged generation; the CA rollover commits on the next renewal after \
                 the services have been applied since staging"
                    .to_string(),
            );
        }
        return Ok(format!(
            "renewal dry run: would {}\n{}",
            actions.join("; "),
            dry_run_text()
        ));
    }
    let options = options.clone().with_tls_dir(dir);
    let lock = lock_dir(dir).map_err(|error| error.to_string())?;
    // Discover before mutating: a failed discovery leaves the leaves due for
    // the next run instead of renewing them without applying to services.
    let active = match active {
        Some(active) => active,
        None => match query_active_services(runner, &options) {
            Ok(active) => active,
            Err(error) => {
                let message = format!("renewal discovery for {} failed: {error}", dir.display());
                let warning = core_tls::lifecycle::record_renewal_failure_now(dir, &message);
                drop(lock);
                let _ = core_tls::snapshot::write_status_snapshot(dir);
                let mut message = message;
                append_warning(&mut message, warning);
                return Err(message);
            }
        },
    };
    let (active, switches) = filter_enabled_services(&options, active);
    let applied_before = services_applied_generation(dir);
    let outcome: RenewOutcome =
        renew_now_locked(dir, within_days).map_err(|error| error.to_string())?;
    let active_host = active_generation_id(dir);
    let pending = active_host.is_some()
        && services_applied_generation(dir).as_deref() != active_host.as_deref();
    if !outcome.renewed && !outcome.ca_committed && !pending {
        drop(lock);
        let _ = core_tls::snapshot::write_status_snapshot(dir);
        let mut message = outcome.summary;
        append_warning(&mut message, outcome.audit_warning);
        append_warning(&mut message, outcome.public_warning);
        return Ok(message);
    }
    if active.is_empty() {
        drop(lock);
        let _ = core_tls::snapshot::write_status_snapshot(dir);
        let mut message = format!(
            "{}; no running compose services matched, so nothing was reloaded",
            outcome.summary
        );
        append_warning(&mut message, outcome.audit_warning);
        append_warning(&mut message, outcome.public_warning);
        return Ok(message);
    }
    match apply_active(runner, &options, dir, &active, switches) {
        Ok(done) => {
            if done.is_empty() {
                let mut message = format!(
                    "{}; no running compose service matched a TLS action, so nothing was reloaded",
                    outcome.summary
                );
                append_warning(&mut message, outcome.audit_warning);
                append_warning(&mut message, outcome.public_warning);
                drop(lock);
                let _ = core_tls::snapshot::write_status_snapshot(dir);
                return Ok(message);
            }
            let recorded = record_services_applied(dir);
            let summary = if outcome.renewed || outcome.ca_committed {
                outcome.summary.clone()
            } else {
                "reconciled the pending host generation with the running services".to_string()
            };
            let mut message = format!("{}; {}", summary, done.join(", "));
            if let Err(error) = recorded {
                message.push_str(&format!(
                    " (services applied, but the applied generation could not be recorded: {error})"
                ));
            }
            append_warning(&mut message, outcome.audit_warning.clone());
            append_warning(&mut message, outcome.public_warning.clone());
            let apply_warning =
                record_apply_warning(dir, "ok", outcome.previous_generation.as_deref(), &message);
            append_warning(&mut message, apply_warning);
            drop(lock);
            let _ = core_tls::snapshot::write_status_snapshot(dir);
            Ok(message)
        }
        Err(failure) => {
            let rollback_target = applied_before
                .as_deref()
                .or(outcome.previous_generation.as_deref());
            let (failed_generation, failed_fingerprint) = audit_target(dir);
            let (rollback, restored, rollback_public_warning) =
                rollback_services(runner, &options, dir, rollback_target, &active, switches);
            let rollback = match rollback_public_warning {
                Some(warning) => format!("{warning}; {rollback}"),
                None => rollback,
            };
            let message = format!(
                "renewal apply for {} failed: {failure}; rollback: {rollback}",
                dir.display()
            );
            let mut audit_warnings = Vec::new();
            if let Some(warning) = outcome.audit_warning.clone() {
                audit_warnings.push(warning);
            }
            if let Some(warning) = outcome.public_warning.clone() {
                audit_warnings.push(warning);
            }
            if let Some(warning) = core_tls::lifecycle::record_renewal_failure_now(dir, &message) {
                audit_warnings.push(warning);
            }
            let detail = format!("{failure}; rollback: {rollback}");
            if let Some(warning) = record_apply_at(
                dir,
                "failed",
                failed_generation.as_deref(),
                rollback_target,
                failed_fingerprint.as_deref(),
                &detail,
            ) {
                audit_warnings.push(warning);
            }
            let (generation, fingerprint) = audit_target(dir);
            if let Some(warning) = core_tls::audit::warning(core_tls::audit::record(
                dir,
                core_tls::audit::AuditFields::new(
                    "rollback",
                    if restored { "rolled-back" } else { "failed" },
                )
                .generation(generation.as_deref())
                .previous_generation(failed_generation.as_deref())
                .root_fingerprint(fingerprint.as_deref())
                .detail(Some(&rollback)),
            )) {
                audit_warnings.push(warning);
            }
            if restored {
                let _ = record_services_applied(dir);
            }
            drop(lock);
            let _ = core_tls::snapshot::write_status_snapshot(dir);
            let mut message = message;
            for warning in audit_warnings {
                append_warning(&mut message, Some(warning));
            }
            Err(message)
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
        break_public_on_fail: bool,
    }

    impl FakeRunner {
        fn new(dir: &Path) -> Self {
            Self {
                dir: dir.to_path_buf(),
                calls: Vec::new(),
                env_calls: Vec::new(),
                fail_on: None,
                failed_once: false,
                break_public_on_fail: false,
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
                    if self.break_public_on_fail {
                        block_public_generations(&self.dir);
                    }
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
                let host = connect.split(':').next().unwrap_or("");
                let leaf = host.strip_suffix("-tls").unwrap_or(host);
                let cert = fs::read_to_string(leaf_cert_path(&self.dir, leaf))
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
            "garage: copy via garage-tls; restart s3-tls; verify served certificate fingerprint at garage:3900",
            "smtp: no copy yet; pending: SMTP STARTTLS",
            "http-proxy (otel-collector): copy via http-tls; restart http-proxy; verify served certificate fingerprint",
            "http-proxy (core-api): copy via http-tls; restart http-proxy; verify served certificate fingerprint",
            "http-proxy (worker): copy via http-tls; restart http-proxy; verify served certificate fingerprint",
            "http-proxy (ollama): copy via http-tls; restart http-proxy; verify served certificate fingerprint",
        ] {
            assert!(text.contains(expected), "missing {expected:?} in:\n{text}");
        }
    }

    #[test]
    fn the_http_proxy_restarts_once_and_proves_every_seam_leaf() {
        let temp = tempfile::tempdir().expect("tempdir");
        let dir = temp.path().join("tls");
        init(&dir, false).expect("init");
        let env_path = temp.path().join("marula.env");
        std::fs::write(&env_path, "MARULA_HTTP_TLS=on\n").expect("env");
        let options = env_options(&env_path);
        let mut runner = FakeRunner::new(&dir);
        let active: BTreeSet<String> = ["core-api", "worker", "http-proxy"]
            .into_iter()
            .map(str::to_string)
            .collect();
        let result = perform_rotation(&dir, &mut runner, &options, Some(active), false)
            .expect("http seam rotation succeeds");
        for leaf in ["core-api", "worker", "ollama", "otel-collector"] {
            assert!(result.contains(&format!("verified {leaf}")), "{result}");
        }
        assert_eq!(
            runner
                .calls
                .iter()
                .filter(|call| call.contains("restart http-proxy"))
                .count(),
            1,
            "one restart reloads every leaf the shared proxy serves: {:?}",
            runner.calls
        );
        assert_eq!(
            runner
                .calls
                .iter()
                .filter(|call| call.contains("run --rm http-tls"))
                .count(),
            1,
            "one copy publishes every HTTP leaf: {:?}",
            runner.calls
        );
        assert!(runner
            .calls
            .iter()
            .any(|call| call.contains("s_client -connect core-api-tls:8443")));
        assert!(runner
            .calls
            .iter()
            .any(|call| call.contains("s_client -connect otel-collector-tls:8443")));
        assert!(
            runner
                .calls
                .iter()
                .any(|call| call.contains("restart core-api")),
            "HTTP CA rollover refreshes the API's retained clients: {:?}",
            runner.calls
        );
        assert!(
            runner
                .calls
                .iter()
                .any(|call| call.contains("restart worker")),
            "HTTP CA rollover refreshes the worker's retained clients: {:?}",
            runner.calls
        );
    }

    #[test]
    fn an_absent_http_switch_leaves_the_proxy_out_of_the_rotation() {
        let temp = tempfile::tempdir().expect("tempdir");
        let dir = temp.path().join("tls");
        init(&dir, false).expect("init");
        let env_path = temp.path().join("marula.env");
        std::fs::write(&env_path, "MARULA_POSTGRES_SSL=on\n").expect("env");
        let options = env_options(&env_path);
        let mut runner = FakeRunner::new(&dir);
        let active: BTreeSet<String> = ["postgres", "http-proxy"]
            .into_iter()
            .map(str::to_string)
            .collect();
        let result = perform_rotation(&dir, &mut runner, &options, Some(active), false)
            .expect("postgres rotation succeeds");
        assert!(!result.contains("http-proxy"), "{result}");
        assert!(
            !runner
                .calls
                .iter()
                .any(|call| call.contains("http-tls") || call.contains("http-proxy")),
            "{:?}",
            runner.calls
        );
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
        let last = core_tls::lifecycle::status(&dir)
            .last_renewal
            .expect("failed discovery is recorded");
        assert_eq!(last.result, "failed");
        assert!(last.summary.contains("discovery"), "{}", last.summary);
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

    fn env_options(path: &Path) -> ApplyOptions {
        let mut options = options();
        options.env_file = path.to_path_buf();
        options
    }

    #[test]
    fn docker_command_scrubs_file_owned_values_before_overrides() {
        let args = vec!["compose".to_string(), "ps".to_string()];
        let command = docker_command(&args, &[("MARULA_TLS_DIR", "/srv/marula/tls")]);
        let envs: std::collections::BTreeMap<String, Option<String>> = command
            .get_envs()
            .map(|(key, value)| {
                (
                    key.to_string_lossy().into_owned(),
                    value.map(|value| value.to_string_lossy().into_owned()),
                )
            })
            .collect();
        assert_eq!(
            envs.get("MARULA_REDIS_SSL"),
            Some(&None),
            "the shell's switch is removed so the env file owns it"
        );
        assert_eq!(
            envs.get("MARULA_TLS_DIR"),
            Some(&Some("/srv/marula/tls".to_string())),
            "the explicit TLS directory is set after scrubbing"
        );
        assert_eq!(
            envs.get("COMPOSE_PROJECT_NAME"),
            Some(&None),
            "the shell's compose project does not beat --project-name"
        );
    }

    #[test]
    fn relative_tls_directory_resolves_to_an_absolute_path() {
        let resolved = absolute_dir(Path::new("deploy/tls"));
        assert!(resolved.is_absolute(), "{}", resolved.display());
        assert!(resolved.ends_with("deploy/tls"), "{}", resolved.display());
    }

    #[test]
    fn absent_switch_is_disabled_and_redis_only_still_publishes_the_shared_ca() {
        let temp = tempfile::tempdir().expect("tempdir");
        let dir = temp.path().join("tls");
        init(&dir, false).expect("init");
        let env_path = temp.path().join("marula.env");
        std::fs::write(&env_path, "MARULA_REDIS_SSL=on\n").expect("env");
        let options = env_options(&env_path);
        let mut runner = FakeRunner::new(&dir);
        let active: BTreeSet<String> = ["postgres", "pgbouncer", "redis", "worker"]
            .into_iter()
            .map(str::to_string)
            .collect();
        let result = perform_rotation(&dir, &mut runner, &options, Some(active), false)
            .expect("redis rotation succeeds");
        assert!(result.contains("verified redis"), "{result}");
        assert!(
            !runner
                .calls
                .iter()
                .any(|call| call.contains("pg_reload_conf")),
            "an absent Postgres switch is disabled, matching Compose: {:?}",
            runner.calls
        );
        assert!(
            !runner
                .calls
                .iter()
                .any(|call| call.contains("restart pgbouncer")),
            "PgBouncer stays untouched with its switch absent: {:?}",
            runner.calls
        );
        assert!(
            !runner
                .calls
                .iter()
                .any(|call| call.contains("postgres:5432")),
            "plaintext PostgreSQL is not probed: {:?}",
            runner.calls
        );
        assert!(
            runner
                .calls
                .iter()
                .any(|call| call.contains("run --rm postgres-tls")),
            "the shared CA the Redis probe and app clients mount still refreshes: {:?}",
            runner.calls
        );
        assert!(runner
            .calls
            .iter()
            .any(|call| call.contains("run --rm valkey-tls")));
        assert!(
            runner
                .calls
                .iter()
                .any(|call| call.contains("restart worker")),
            "the worker rebuilds its Valkey client from the refreshed CA: {:?}",
            runner.calls
        );
        let envs = runner.env_calls.last().expect("compose env");
        assert!(
            envs.iter().any(|(key, value)| {
                key == "MARULA_TLS_DIR"
                    && Path::new(value).is_absolute()
                    && Path::new(value) == absolute_dir(&dir)
            }),
            "the exported TLS directory is the absolute directory Compose mounts: {envs:?}"
        );
    }

    #[test]
    fn s3_rotation_copies_the_garage_leaf_restarts_the_terminator_and_application_clients() {
        let temp = tempfile::tempdir().expect("tempdir");
        let dir = temp.path().join("tls");
        init(&dir, false).expect("init");
        let env_path = temp.path().join("marula.env");
        std::fs::write(
            &env_path,
            "MARULA_TLS_DIR=/srv/marula/tls\nMARULA_S3_SSL=on\n",
        )
        .expect("env");
        let options = env_options(&env_path);
        let mut runner = FakeRunner::new(&dir);
        let active: BTreeSet<String> = ["postgres", "s3-tls", "core-api", "worker"]
            .into_iter()
            .map(str::to_string)
            .collect();
        let result = perform_rotation(&dir, &mut runner, &options, Some(active), false)
            .expect("s3 rotation succeeds");
        assert!(result.contains("verified garage"), "{result}");
        assert!(runner
            .calls
            .iter()
            .any(|call| call.contains("run --rm postgres-tls")));
        assert!(runner
            .calls
            .iter()
            .any(|call| call.contains("run --rm garage-tls")));
        assert!(runner
            .calls
            .iter()
            .any(|call| call.contains("restart s3-tls")));
        assert!(
            !runner
                .calls
                .iter()
                .any(|call| call.contains("restart garage")),
            "the backend Garage service does not serve the leaf: {:?}",
            runner.calls
        );
        assert!(runner
            .calls
            .iter()
            .any(|call| call.contains("s_client -connect garage:3900")));
        assert!(runner
            .calls
            .iter()
            .any(|call| call.contains("restart core-api")));
        assert!(runner
            .calls
            .iter()
            .any(|call| call.contains("restart worker")));
        assert!(
            !runner
                .calls
                .iter()
                .any(|call| call.contains("pg_reload_conf")),
            "an absent Postgres switch is not reloaded: {:?}",
            runner.calls
        );
    }

    #[test]
    fn absent_s3_switch_leaves_the_terminator_untouched() {
        let temp = tempfile::tempdir().expect("tempdir");
        let dir = temp.path().join("tls");
        init(&dir, false).expect("init");
        let env_path = temp.path().join("marula.env");
        std::fs::write(&env_path, "MARULA_POSTGRES_SSL=on\nMARULA_REDIS_SSL=on\n").expect("env");
        let options = env_options(&env_path);
        let mut runner = FakeRunner::new(&dir);
        let active: BTreeSet<String> = ["postgres", "redis", "s3-tls", "garage"]
            .into_iter()
            .map(str::to_string)
            .collect();
        perform_rotation(&dir, &mut runner, &options, Some(active), false)
            .expect("rotation succeeds");
        assert!(
            !runner
                .calls
                .iter()
                .any(|call| call.contains("garage-tls") || call.contains("s3-tls")),
            "S3 TLS is off, so neither the copy nor the terminator restart runs: {:?}",
            runner.calls
        );
    }

    #[test]
    fn apply_paths_write_the_redacted_status_snapshot() {
        let temp = tempfile::tempdir().expect("tempdir");
        let dir = temp.path().join("tls");
        init(&dir, false).expect("init");
        let snapshot_path = core_tls::snapshot::snapshot_path(&dir);
        assert!(!snapshot_path.exists());
        let mut runner = FakeRunner::new(&dir);
        let empty: BTreeSet<String> = BTreeSet::new();
        let message = perform_rotation(&dir, &mut runner, &options(), Some(empty), false)
            .expect("rotation with no active services");
        assert!(message.contains("nothing was reloaded"), "{message}");
        let trail = core_tls::audit::read(&dir).expect("audit trail");
        assert!(
            trail.records.iter().all(|row| row.action != "apply"),
            "no deployment receipt is written when no service matched: {:?}",
            trail.records
        );
        assert!(
            snapshot_path.is_file(),
            "rotate --apply writes the status snapshot"
        );
        let snapshot = core_tls::snapshot::read_status_snapshot(&snapshot_path).expect("snapshot");
        assert_eq!(snapshot.schema, core_tls::snapshot::STATUS_SNAPSHOT_SCHEMA);
        let raw = fs::read_to_string(&snapshot_path).expect("snapshot text");
        assert!(!raw.contains("PRIVATE KEY"));
        assert!(!raw.contains(&dir.display().to_string()));
    }

    fn block_public_generations(dir: &Path) {
        let public_generations = dir.join(core_tls::PUBLIC_DIR).join("generations");
        fs::remove_dir_all(&public_generations).expect("remove public generations");
        fs::write(&public_generations, b"blocked").expect("block public generations path");
    }

    #[test]
    fn rotation_apply_continues_when_the_monitoring_copy_cannot_refresh() {
        let temp = tempfile::tempdir().expect("tempdir");
        let dir = temp.path().join("tls");
        init(&dir, false).expect("init");
        block_public_generations(&dir);
        let before = leaf_bytes(&dir);
        let mut runner = FakeRunner::new(&dir);
        let result = perform_rotation(&dir, &mut runner, &options(), Some(active()), false)
            .expect("rotation applies despite the monitoring copy failure");
        assert!(result.contains("public TLS certificate copy"), "{result}");
        assert_ne!(leaf_bytes(&dir), before);
        assert!(runner
            .calls
            .iter()
            .any(|call| call.contains("s_client -connect postgres:5432")));
        let trail = core_tls::audit::read(&dir).expect("audit trail");
        assert!(trail
            .records
            .iter()
            .any(|row| row.action == "apply" && row.outcome == "ok"));
    }

    #[test]
    fn renewal_apply_continues_when_the_monitoring_copy_cannot_refresh() {
        let temp = tempfile::tempdir().expect("tempdir");
        let dir = temp.path().join("tls");
        init(&dir, false).expect("init");
        std::fs::remove_file(leaf_cert_path(&dir, "redis")).expect("remove leaf");
        block_public_generations(&dir);
        let mut runner = FakeRunner::new(&dir);
        let result = perform_renewal(&dir, &mut runner, &options(), Some(active()), false, 30)
            .expect("renewal applies despite the monitoring copy failure");
        assert!(result.contains("public TLS certificate copy"), "{result}");
        assert!(leaf_cert_path(&dir, "redis").is_file());
    }

    #[test]
    fn failed_renewal_reports_rollback_public_copy_warning() {
        let temp = tempfile::tempdir().expect("tempdir");
        let dir = temp.path().join("tls");
        init(&dir, false).expect("init");
        std::fs::remove_file(leaf_cert_path(&dir, "redis")).expect("remove leaf");
        let mut runner = FakeRunner::new(&dir);
        runner.fail_on = Some("restart pgbouncer".to_string());
        runner.break_public_on_fail = true;
        let error = perform_renewal(&dir, &mut runner, &options(), Some(active()), false, 30)
            .expect_err("pgbouncer rejects the renewed leaf");
        assert!(
            error.contains("public TLS certificate copy"),
            "the rollback warning reaches the operator: {error}"
        );
        assert_eq!(
            error.matches("public TLS certificate copy").count(),
            1,
            "the rollback warning is reported once: {error}"
        );
        let trail = core_tls::audit::read(&dir).expect("audit trail");
        let rollback = trail
            .records
            .iter()
            .rev()
            .find(|row| row.action == "rollback")
            .expect("rollback audit row");
        assert!(
            rollback
                .detail
                .as_deref()
                .is_some_and(|detail| detail.contains("public TLS certificate copy")),
            "the rollback audit detail names the monitoring copy warning: {:?}",
            rollback.detail
        );
    }

    #[test]
    fn rotation_with_no_tls_action_writes_no_apply_receipt_or_marker() {
        let temp = tempfile::tempdir().expect("tempdir");
        let dir = temp.path().join("tls");
        init(&dir, false).expect("init");
        let env_path = temp.path().join("marula.env");
        fs::write(
            &env_path,
            "MARULA_POSTGRES_SSL=off\nMARULA_REDIS_SSL=off\nMARULA_S3_SSL=off\nMARULA_HTTP_TLS=off\n",
        )
        .expect("env");
        let options = env_options(&env_path);
        let running: BTreeSet<String> = ["core-api"].into_iter().map(str::to_string).collect();
        let mut runner = FakeRunner::new(&dir);
        let result = perform_rotation(&dir, &mut runner, &options, Some(running), false)
            .expect("rotation completes without a TLS action");
        assert!(result.contains("matched a TLS action"), "{result}");
        assert!(runner.calls.is_empty(), "{:?}", runner.calls);
        let trail = core_tls::audit::read(&dir).expect("audit trail");
        assert!(
            trail.records.iter().all(|row| row.action != "apply"),
            "no deployment receipt is written without a service action: {:?}",
            trail.records
        );
        assert!(
            core_tls::lifecycle::services_applied_generation(&dir).is_none(),
            "the applied marker must not advance without a service acceptance"
        );
    }

    #[test]
    fn renewal_with_no_tls_action_writes_no_apply_receipt_or_marker() {
        let temp = tempfile::tempdir().expect("tempdir");
        let dir = temp.path().join("tls");
        init(&dir, false).expect("init");
        std::fs::remove_file(leaf_cert_path(&dir, "redis")).expect("remove leaf");
        let env_path = temp.path().join("marula.env");
        fs::write(
            &env_path,
            "MARULA_POSTGRES_SSL=off\nMARULA_REDIS_SSL=off\nMARULA_S3_SSL=off\nMARULA_HTTP_TLS=off\n",
        )
        .expect("env");
        let options = env_options(&env_path);
        let running: BTreeSet<String> = ["core-api"].into_iter().map(str::to_string).collect();
        let mut runner = FakeRunner::new(&dir);
        let result = perform_renewal(&dir, &mut runner, &options, Some(running), false, 30)
            .expect("renewal completes without a TLS action");
        assert!(result.contains("matched a TLS action"), "{result}");
        assert!(runner.calls.is_empty(), "{:?}", runner.calls);
        let trail = core_tls::audit::read(&dir).expect("audit trail");
        assert!(
            trail.records.iter().all(|row| row.action != "apply"),
            "no deployment receipt is written without a service action: {:?}",
            trail.records
        );
        assert!(
            core_tls::lifecycle::services_applied_generation(&dir).is_none(),
            "the applied marker must not advance without a service acceptance"
        );
    }

    #[test]
    fn failed_apply_reports_rollback_public_copy_warning() {
        let temp = tempfile::tempdir().expect("tempdir");
        let dir = temp.path().join("tls");
        init(&dir, false).expect("init");
        let mut runner = FakeRunner::new(&dir);
        runner.fail_on = Some("restart pgbouncer".to_string());
        runner.break_public_on_fail = true;
        let error = perform_rotation(&dir, &mut runner, &options(), Some(active()), false)
            .expect_err("pgbouncer rejects the new leaf");
        assert!(error.contains("rollback:"), "{error}");
        assert!(
            error.contains("public TLS certificate copy"),
            "the rollback warning reaches the operator: {error}"
        );
        assert_eq!(
            error.matches("public TLS certificate copy").count(),
            1,
            "the rollback warning is reported once: {error}"
        );
        let trail = core_tls::audit::read(&dir).expect("audit trail");
        let rollback = trail
            .records
            .iter()
            .rev()
            .find(|row| row.action == "rollback")
            .expect("rollback audit row");
        assert!(
            rollback
                .detail
                .as_deref()
                .is_some_and(|detail| detail.contains("public TLS certificate copy")),
            "the rollback audit detail names the monitoring copy warning: {:?}",
            rollback.detail
        );
    }

    #[test]
    fn renewal_reconciles_a_host_generation_services_never_accepted() {
        let temp = tempfile::tempdir().expect("tempdir");
        let dir = temp.path().join("tls");
        init(&dir, false).expect("init");
        let before = leaf_bytes(&dir);
        let mut runner = FakeRunner::new(&dir);
        let result = perform_renewal(&dir, &mut runner, &options(), Some(active()), false, 30)
            .expect("renewal reconciles");
        assert!(result.contains("reconciled"), "{result}");
        assert_eq!(leaf_bytes(&dir), before, "no leaf was due for reissue");
        assert!(runner
            .calls
            .iter()
            .any(|call| call.contains("s_client -connect postgres:5432")));
        assert_eq!(
            core_tls::lifecycle::services_applied_generation(&dir),
            core_tls::lifecycle::active_generation_id(&dir)
        );
        let calls = runner.calls.len();
        let second = perform_renewal(&dir, &mut runner, &options(), Some(active()), false, 30)
            .expect("second renewal");
        assert!(second.contains("no-op"), "{second}");
        assert_eq!(
            runner.calls.len(),
            calls,
            "an applied generation is a no-op"
        );
    }

    #[test]
    fn renewal_records_application_failure_after_rollback() {
        let temp = tempfile::tempdir().expect("tempdir");
        let dir = temp.path().join("tls");
        init(&dir, false).expect("init");
        std::fs::remove_file(leaf_cert_path(&dir, "redis")).expect("remove leaf");
        let env_path = temp.path().join("marula.env");
        std::fs::write(&env_path, "MARULA_POSTGRES_SSL=on\nMARULA_REDIS_SSL=on\n").expect("env");
        let options = env_options(&env_path);
        let mut runner = FakeRunner::new(&dir);
        runner.fail_on = Some("restart pgbouncer".to_string());
        let error = perform_renewal(&dir, &mut runner, &options, Some(active()), false, 30)
            .expect_err("pgbouncer rejects the new leaf");
        assert!(error.contains("rollback"), "{error}");
        let status = core_tls::lifecycle::status(&dir);
        let last = status.last_renewal.expect("renewal record");
        assert_eq!(last.result, "failed", "{}", last.summary);
        assert!(last.summary.contains("renewal apply"), "{}", last.summary);
        assert!(
            leaf_cert_path(&dir, "redis").is_file(),
            "rollback restored the leaf"
        );
        let trail = core_tls::audit::read(&dir).expect("audit trail");
        let rollback = trail
            .records
            .iter()
            .rev()
            .find(|row| row.action == "rollback")
            .expect("rollback audit row");
        assert_eq!(
            rollback.generation.as_deref(),
            core_tls::lifecycle::active_generation_id(&dir).as_deref(),
            "the rollback row names the restored destination generation"
        );
        assert!(
            rollback.previous_generation.is_some()
                && rollback.previous_generation != rollback.generation,
            "the rollback row must name the failed generation it moved away from: {rollback:?}"
        );
        let failed_apply = trail
            .records
            .iter()
            .rev()
            .find(|row| row.action == "apply" && row.outcome == "failed")
            .expect("failed apply audit row");
        assert_eq!(
            failed_apply.generation, rollback.previous_generation,
            "the failed apply row names the generation whose application failed"
        );
        assert_eq!(
            failed_apply.previous_generation, rollback.generation,
            "the failed apply row names the rollback target as its predecessor"
        );
    }

    #[test]
    fn renewal_preview_names_a_due_rollover_commit() {
        let temp = tempfile::tempdir().expect("tempdir");
        let dir = temp.path().join("tls");
        init(&dir, false).expect("init");
        core_tls::lifecycle::stage_ca_rollover_now(&dir, 0).expect("stage");
        core_tls::lifecycle::record_services_applied(&dir)
            .expect("services accepted the staged root");
        let mut runner = FakeRunner::new(&dir);
        let text = perform_renewal(&dir, &mut runner, &options(), None, true, 30).expect("dry run");
        assert!(!text.contains("no-op"), "{text}");
        assert!(text.contains("commit the staged CA rollover"), "{text}");
        assert!(text.contains("apply the new trust material"), "{text}");
        assert!(runner.calls.is_empty(), "dry run writes and runs nothing");
    }

    #[test]
    fn failed_apply_after_staging_rolls_back_to_the_generation_services_accepted() {
        let temp = tempfile::tempdir().expect("tempdir");
        let dir = temp.path().join("tls");
        init(&dir, false).expect("init");
        let old_leaf = leaf_bytes(&dir);
        let old_root = std::fs::read(core_tls::ca_cert_path(&dir)).expect("old root");
        core_tls::lifecycle::record_services_applied(&dir)
            .expect("services accepted the first root");
        core_tls::lifecycle::stage_ca_rollover_now(&dir, 7).expect("stage");
        assert_ne!(
            leaf_bytes(&dir),
            old_leaf,
            "stage published a new-root leaf"
        );
        let mut runner = FakeRunner::new(&dir);
        runner.fail_on = Some("restart pgbouncer".to_string());
        let error = perform_rotation(&dir, &mut runner, &options(), Some(active()), false)
            .expect_err("pgbouncer rejects the staged root leaf");
        assert!(error.contains("rollback"), "{error}");
        assert_eq!(
            leaf_bytes(&dir),
            old_leaf,
            "rollback targeted the old-root generation services last accepted, not the staged one"
        );
        assert_eq!(
            std::fs::read(core_tls::ca_cert_path(&dir)).expect("restored root"),
            old_root
        );
        assert_eq!(
            core_tls::lifecycle::services_applied_generation(&dir),
            core_tls::lifecycle::active_generation_id(&dir),
            "the restored services are recorded as the accepted generation"
        );
        let trail = core_tls::audit::read(&dir).expect("audit trail");
        let rollback = trail
            .records
            .iter()
            .rev()
            .find(|row| row.action == "rollback")
            .expect("rollback audit row");
        assert_eq!(
            rollback.generation.as_deref(),
            core_tls::lifecycle::active_generation_id(&dir).as_deref()
        );
        assert!(
            rollback.previous_generation.is_some()
                && rollback.previous_generation != rollback.generation,
            "rotation rollback records the failed generation, not the destination: {rollback:?}"
        );
        let failed_apply = trail
            .records
            .iter()
            .rev()
            .find(|row| row.action == "apply" && row.outcome == "failed")
            .expect("failed apply audit row");
        assert_eq!(
            failed_apply.generation, rollback.previous_generation,
            "the failed apply row names the staged generation that failed to apply"
        );
        assert_eq!(
            failed_apply.previous_generation, rollback.generation,
            "the failed apply row names the restored generation as its predecessor"
        );
        assert_ne!(
            failed_apply.root_fingerprint_sha256, rollback.root_fingerprint_sha256,
            "the failed apply row keeps the staged root fingerprint rather than the restored one"
        );
    }

    #[test]
    fn rollback_does_not_claim_success_when_the_generation_is_missing() {
        let temp = tempfile::tempdir().expect("tempdir");
        let dir = temp.path().join("tls");
        init(&dir, false).expect("init");
        let mut runner = FakeRunner::new(&dir);
        let switches = TlsSwitches {
            postgres: true,
            redis: true,
            s3: false,
            http: false,
        };
        let (notes, restored, _) = rollback_services(
            &mut runner,
            &options(),
            &dir,
            Some("missing-generation"),
            &active(),
            switches,
        );
        assert!(!restored);
        assert!(notes.contains("could not restore generation"), "{notes}");
        assert!(
            runner.calls.is_empty(),
            "services are not reloaded against an unrestored host tree: {:?}",
            runner.calls
        );
    }
}
