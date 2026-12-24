//! `marula doctor` (Wave 60 lane W60-2).
//!
//! The same facts the planner uses, read back as a verdict. Every check says
//! what it looked at and what it found, and a failing check names the fix
//! rather than the symptom: "MARULA_SECRET_KEY is empty in marula.env" is
//! actionable, "configuration invalid" is not.

use std::collections::BTreeMap;
use std::net::TcpListener;

use crate::deploy::{DeployDescriptor, Profile};

use super::host::HostFacts;
use super::plan::{embedding_fits, missing_for};

/// One check's verdict.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Check {
    pub name: String,
    pub ok: bool,
    /// A passing check with something the operator should act on soon.
    pub warning: bool,
    pub detail: String,
}

impl Check {
    fn pass(name: impl Into<String>, detail: impl Into<String>) -> Self {
        Self {
            name: name.into(),
            ok: true,
            warning: false,
            detail: detail.into(),
        }
    }

    fn warn(name: impl Into<String>, detail: impl Into<String>) -> Self {
        Self {
            name: name.into(),
            ok: true,
            warning: true,
            detail: detail.into(),
        }
    }

    fn fail(name: impl Into<String>, detail: impl Into<String>) -> Self {
        Self {
            name: name.into(),
            ok: false,
            warning: false,
            detail: detail.into(),
        }
    }

    /// One line, prefixed so a reader can scan a list of them.
    #[must_use]
    pub fn render(&self) -> String {
        let mark = if !self.ok {
            "FAIL"
        } else if self.warning {
            "warn"
        } else {
            "ok  "
        };
        format!("  {mark} {:<28} {}", self.name, self.detail)
    }
}

/// Resolve the install's TLS directory, or `None` when TLS is off and no
/// certificate directory exists on this host.
pub fn resolve_tls_dir(
    install_dir: &std::path::Path,
    env: &BTreeMap<String, String>,
) -> Option<std::path::PathBuf> {
    let off = |value: &str| {
        matches!(
            value.trim().to_ascii_lowercase().as_str(),
            "off" | "0" | "false" | "no"
        )
    };
    let enabled = [
        "MARULA_POSTGRES_SSL",
        "MARULA_REDIS_SSL",
        "MARULA_S3_SSL",
        "MARULA_HTTP_TLS",
    ]
    .iter()
    .any(|name| env.get(*name).is_some_and(|value| !off(value)));
    let dir = match env
        .get("MARULA_TLS_DIR")
        .map(|value| value.trim())
        .filter(|value| !value.is_empty())
    {
        Some(value) => {
            let path = std::path::PathBuf::from(value);
            if path.is_absolute() {
                path
            } else {
                install_dir.join(path)
            }
        }
        None => install_dir.join("tls"),
    };
    if enabled {
        Some(dir)
    } else {
        None
    }
}

fn tls_detail(status: &core_tls::lifecycle::Status, dir: &std::path::Path) -> String {
    let mut parts = Vec::new();
    if let Some(fingerprint) = &status.ca.fingerprint_sha256 {
        parts.push(format!(
            "CA sha256:{} expires {}{}",
            &fingerprint[..fingerprint.len().min(12)],
            status.ca.not_after.as_deref().unwrap_or("unknown"),
            if status.ca.expired { " (expired)" } else { "" }
        ));
    }
    if let Some(days) = status.min_leaf_days() {
        parts.push(format!("nearest leaf expires in {days} day(s)"));
    }
    if let Some(schedule) = &status.schedule {
        parts.push(format!(
            "schedule {} ({})",
            schedule.schedule, schedule.runner
        ));
    } else {
        parts.push("no renewal schedule installed".to_string());
    }
    if let Some(last) = &status.last_renewal {
        parts.push(format!("last renewal {} {}", last.last_run, last.result));
    } else {
        parts.push("no renewal has run yet".to_string());
    }
    if let Some(rollover) = &status
        .rollover
        .state
        .eq(&"staged")
        .then_some(&status.rollover)
    {
        parts.push(format!(
            "CA rollover staged{}",
            if rollover.due { " and due" } else { "" }
        ));
    }
    if let Some(last) = core_tls::audit::latest(dir) {
        parts.push(format!(
            "last audit {} {} at {}",
            last.action, last.outcome, last.at
        ));
    }
    parts.join("; ")
}

/// The transport-TLS doctor row, from the same status `marula tls status`
/// reads. Never prints key material.
pub fn tls_check(install_dir: &std::path::Path, env: &BTreeMap<String, String>) -> Option<Check> {
    let dir = resolve_tls_dir(install_dir, env)?;
    let status = core_tls::lifecycle::status(&dir);
    let detail = tls_detail(&status, &dir);
    let (trail, audit_read_warning) = match core_tls::audit::read(&dir) {
        Ok(trail) => (Some(trail), None),
        Err(error) => (
            None,
            Some(format!(
                "the TLS audit trail {}/{} could not be read: {error}",
                dir.display(),
                core_tls::audit::AUDIT_FILE
            )),
        ),
    };
    let last_audit = trail
        .as_ref()
        .and_then(|trail| trail.records.last().cloned());
    if !status.ok {
        let problems = if status.problems.is_empty() {
            "the certificate directory is not usable".to_string()
        } else {
            status
                .problems
                .iter()
                .take(2)
                .cloned()
                .collect::<Vec<_>>()
                .join("; ")
        };
        return Some(Check::fail(
            "transport TLS",
            format!("{problems}; run `{}`", status.fix_command),
        ));
    }
    let mut warnings = Vec::new();
    if status.has_warnings {
        warnings.push(format!(
            "certificate expires soon; run `{}`",
            status.fix_command
        ));
    }
    if status.schedule.is_none() {
        warnings.push(format!(
            "renewal schedule not installed; run `marula tls renew --dir {}` from cron, or re-apply the install to write the timer",
            dir.display()
        ));
    }
    if let Some(trail) = &trail {
        if !trail.damaged.is_empty() {
            warnings.push(format!(
                "{} TLS audit record(s) could not be parsed and were skipped; inspect `marula tls audit --dir {}`",
                trail.damaged.len(),
                dir.display()
            ));
        }
    }
    if let Some(warning) = audit_read_warning {
        warnings.push(format!(
            "{warning}; inspect `marula tls audit --dir {}` and the file permissions",
            dir.display()
        ));
    }
    if let Some(record) = last_audit.as_ref().filter(|record| record.outcome != "ok") {
        warnings.push(format!(
            "the last TLS lifecycle action ({}) ended {}; inspect `marula tls audit --dir {}`",
            record.action,
            record.outcome,
            dir.display()
        ));
    }
    if warnings.is_empty() {
        Some(Check::pass("transport TLS", detail))
    } else {
        Some(Check::warn(
            "transport TLS",
            format!("{} — {}", warnings.join("; "), detail),
        ))
    }
}

/// The ports a profile expects to be free before it starts.
#[must_use]
pub fn profile_ports(profile: &Profile) -> Vec<u16> {
    let mut ports: Vec<u16> = profile
        .services
        .iter()
        .flat_map(|service| service.ports.clone())
        .collect();
    ports.sort_unstable();
    ports.dedup();
    ports
}

/// Reads a `KEY=value` env file the way a shell would for the subset this file
/// contains: comments and blank lines skipped, no expansion.
#[must_use]
pub fn parse_env_file(text: &str) -> BTreeMap<String, String> {
    text.lines()
        .map(str::trim)
        .filter(|line| !line.is_empty() && !line.starts_with('#'))
        .filter_map(|line| line.split_once('='))
        .map(|(key, value)| (key.trim().to_string(), value.trim().to_string()))
        .collect()
}

/// Whether a port can be bound. Injected so a test does not depend on what the
/// machine running it happens to be listening on.
pub type PortProbe = fn(u16) -> Result<(), String>;

/// The real probe: try to bind loopback.
pub fn probe_port(port: u16) -> Result<(), String> {
    TcpListener::bind(("127.0.0.1", port))
        .map(|_| ())
        .map_err(|error| format!("held by another process ({error})"))
}

/// Runs every check that needs no network call, against the real ports.
#[must_use]
pub fn run_default(
    desc: &DeployDescriptor,
    profile: &Profile,
    facts: &HostFacts,
    env: &BTreeMap<String, String>,
    expect_free_ports: bool,
) -> Vec<Check> {
    run(desc, profile, facts, env, probe_port, expect_free_ports)
}

/// Runs every check, with the port probe supplied by the caller.
///
/// `env` is the environment the install will run with: the parsed file when one
/// exists, or the process environment for a deployment that already runs.
#[must_use]
pub fn run(
    desc: &DeployDescriptor,
    profile: &Profile,
    facts: &HostFacts,
    env: &BTreeMap<String, String>,
    probe: PortProbe,
    expect_free_ports: bool,
) -> Vec<Check> {
    let mut checks = Vec::new();

    let missing = missing_for(profile, facts);
    checks.push(if missing.is_empty() {
        Check::pass(
            "host floors",
            format!(
                "{} cores, {} memory, {} free disk",
                facts.cores,
                facts
                    .ram_mb
                    .map_or("unknown".to_string(), |mb| format!("{mb} MB")),
                facts
                    .free_disk_gb
                    .map_or("unknown".to_string(), |gb| format!("{gb} GB"))
            ),
        )
    } else {
        Check::fail("host floors", missing.join("; "))
    });

    checks.push(match &facts.docker {
        Some(version) => Check::pass("docker", format!("server {version}")),
        None => Check::fail(
            "docker",
            "`docker version` did not answer; run the daemon, or install a binary target",
        ),
    });

    let required: Vec<&str> = desc
        .params
        .iter()
        .filter(|param| param.required)
        .map(|param| param.name)
        .collect();
    let empty: Vec<&str> = required
        .iter()
        .copied()
        .filter(|name| env.get(*name).is_none_or(|value| value.trim().is_empty()))
        .collect();
    checks.push(if empty.is_empty() {
        Check::pass("required values", format!("{} present", required.len()))
    } else {
        Check::fail(
            "required values",
            format!(
                "empty and the process will refuse to boot: {}",
                empty.join(", ")
            ),
        )
    });

    // Ports are a PREFLIGHT question. Against a running install they belong to
    // that install, so the check would fail the thing it is meant to confirm.
    // The caller says which question it is asking.
    if expect_free_ports {
        for port in profile_ports(profile) {
            checks.push(match probe(port) {
                Ok(()) => Check::pass(format!("port {port}"), "free"),
                Err(reason) => Check::fail(
                    format!("port {port}"),
                    format!("{reason}; stop it or choose another host"),
                ),
            });
        }
    } else {
        checks.push(Check::pass(
            "ports",
            "held by the running install, which is what they are for",
        ));
    }

    checks.push(if embedding_fits(profile, facts) {
        Check::pass(
            "embedding model",
            "the profile's local model fits this host",
        )
    } else {
        Check::fail(
            "embedding model",
            "the profile's local model needs more memory than this host reports; \
             set MARULA_EMBEDDING_PROVIDER=openai and an instance key, or raise the host",
        )
    });

    checks
}

/// Whether every check passed.
#[must_use]
pub fn all_ok(checks: &[Check]) -> bool {
    checks.iter().all(|check| check.ok)
}

/// Marks a failing `host floors` check as waived, and counts how many moved.
///
/// A developer install is allowed to miss the floors; every other check still
/// gates it. Marking the check rather than dropping it keeps the output honest:
/// the host is still small, and the line says who waived that answer.
pub fn waive_floors(checks: &mut [Check]) -> usize {
    let mut waived = 0;
    for check in checks {
        if check.name == "host floors" && !check.ok {
            check.ok = true;
            check.detail = format!("waived by --allow-unfit: {}", check.detail);
            waived += 1;
        }
    }
    waived
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::deploy;

    fn profile(name: &str) -> crate::deploy::Profile {
        deploy::descriptor()
            .profiles
            .into_iter()
            .find(|profile| profile.name == name)
            .expect("a shipped profile")
    }

    fn facts(cores: u16, ram_mb: u32, docker: bool) -> HostFacts {
        HostFacts {
            cores,
            ram_mb: Some(ram_mb),
            free_disk_gb: Some(200),
            docker: docker.then(|| "27.0.0".to_string()),
            gpu: None,
        }
    }

    fn env_with_required() -> BTreeMap<String, String> {
        let desc = deploy::descriptor();
        desc.params
            .iter()
            .filter(|param| param.required)
            .map(|param| (param.name.to_string(), "x".repeat(64)))
            .collect()
    }

    #[test]
    fn an_env_file_parses_without_comments_or_expansion() {
        let parsed = parse_env_file(
            "# a comment\n\nMARULA_ALL_IN_ONE=1\nDATABASE_URL=postgres://x:${Y}@h/db\n",
        );
        assert_eq!(
            parsed.get("MARULA_ALL_IN_ONE").map(String::as_str),
            Some("1")
        );
        assert_eq!(
            parsed.get("DATABASE_URL").map(String::as_str),
            Some("postgres://x:${Y}@h/db"),
            "the value is data, not a template to expand"
        );
        assert_eq!(parsed.len(), 2);
    }

    #[test]
    fn a_healthy_install_passes_every_check() {
        let desc = deploy::descriptor();
        let checks = run(
            &desc,
            &profile("all-in-one"),
            &facts(8, 16384, true),
            &env_with_required(),
            |_| Ok(()),
            true,
        );
        assert!(
            all_ok(&checks),
            "{:?}",
            checks.iter().filter(|c| !c.ok).collect::<Vec<_>>()
        );
    }

    #[test]
    fn an_empty_required_value_fails_and_names_it() {
        let desc = deploy::descriptor();
        let mut env = env_with_required();
        env.insert("MARULA_SECRET_KEY".to_string(), String::new());
        let checks = run(
            &desc,
            &profile("all-in-one"),
            &facts(8, 16384, true),
            &env,
            |_| Ok(()),
            true,
        );
        let failed = checks.iter().find(|check| !check.ok).expect("a failure");
        assert!(
            failed.detail.contains("MARULA_SECRET_KEY"),
            "{}",
            failed.detail
        );
    }

    #[test]
    fn a_held_port_is_a_named_failure_with_the_way_out() {
        let desc = deploy::descriptor();
        let checks = run(
            &desc,
            &profile("all-in-one"),
            &facts(8, 16384, true),
            &env_with_required(),
            |port| Err(format!("held by test ({port})")),
            true,
        );
        let port = checks
            .iter()
            .find(|check| check.name == "port 8080")
            .expect("the 8080 check");
        assert!(!port.ok);
        assert!(port.detail.contains("stop it or choose another host"));
    }

    #[test]
    fn a_running_install_does_not_fail_on_its_own_ports() {
        let desc = deploy::descriptor();
        let checks = run(
            &desc,
            &profile("all-in-one"),
            &facts(8, 16384, true),
            &env_with_required(),
            |_| Err("held by this install".to_string()),
            false,
        );
        assert!(
            checks.iter().all(|check| check.ok),
            "a healthy running install must pass: {:?}",
            checks.iter().filter(|check| !check.ok).collect::<Vec<_>>()
        );
        assert!(checks.iter().any(|check| check.name == "ports"));
    }

    #[test]
    fn a_two_core_host_fails_the_floor_check_with_the_numbers() {
        let desc = deploy::descriptor();
        let checks = run(
            &desc,
            &profile("split"),
            &facts(2, 1024, true),
            &env_with_required(),
            |_| Ok(()),
            true,
        );
        let floors = checks
            .iter()
            .find(|check| check.name == "host floors")
            .expect("the floors check");
        assert!(!floors.ok);
        assert!(floors.detail.contains("cores"));
    }

    #[test]
    fn no_docker_is_a_named_failure_not_a_crash() {
        let desc = deploy::descriptor();
        let checks = run(
            &desc,
            &profile("all-in-one"),
            &facts(8, 16384, false),
            &env_with_required(),
            |_| Ok(()),
            true,
        );
        let docker = checks
            .iter()
            .find(|check| check.name == "docker")
            .expect("the docker check");
        assert!(!docker.ok);
        assert!(docker.detail.contains("daemon"));
    }

    #[test]
    fn the_floor_waiver_marks_the_check_and_leaves_every_other_failure() {
        let desc = deploy::descriptor();
        let mut checks = run(
            &desc,
            &profile("split"),
            &facts(2, 1024, true),
            &env_with_required(),
            |_| Ok(()),
            true,
        );
        // Make another check fail so the waiver is proved to be scoped.
        if let Some(docker) = checks.iter_mut().find(|check| check.name == "docker") {
            docker.ok = false;
        }
        assert_eq!(waive_floors(&mut checks), 1);
        let floors = checks
            .iter()
            .find(|check| check.name == "host floors")
            .expect("the floors check");
        assert!(floors.ok);
        assert!(floors.detail.contains("waived by --allow-unfit"));
        assert!(floors.detail.contains("cores"), "{}", floors.detail);
        assert!(
            checks
                .iter()
                .any(|check| check.name == "docker" && !check.ok),
            "only the floors are waived"
        );
    }

    #[test]
    fn a_fresh_tls_directory_passes_and_an_expired_or_drifted_one_fails() {
        use crate::deploy;
        let temp = tempfile::tempdir().expect("tempdir");
        let install = temp.path();
        let tls_dir = install.join("tls");
        core_tls::cert::init(&tls_dir, false).expect("init");
        let mut env = env_with_required();
        env.insert("MARULA_TLS_DIR".to_string(), tls_dir.display().to_string());
        env.insert("MARULA_POSTGRES_SSL".to_string(), "on".to_string());
        let check = tls_check(install, &env).expect("tls row");
        assert!(check.ok, "{}", check.detail);
        assert!(
            check.warning,
            "an install with no schedule yet warns: {}",
            check.detail
        );
        assert!(
            check.detail.contains("nearest leaf expires"),
            "{}",
            check.detail
        );

        core_tls::lifecycle::write_schedule(
            &tls_dir,
            &core_tls::lifecycle::ScheduleInfo {
                schedule: "daily 03:17".to_string(),
                runner: "systemd user timer".to_string(),
                command: "marula tls renew".to_string(),
            },
        )
        .expect("schedule");
        let check = tls_check(install, &env).expect("tls row");
        assert!(check.ok && !check.warning, "{}", check.detail);
        assert!(
            check.detail.contains("schedule daily 03:17"),
            "{}",
            check.detail
        );
        assert!(
            check.detail.contains("last audit issue ok"),
            "the doctor row carries the latest audit event: {}",
            check.detail
        );

        let audit_path = tls_dir.join(core_tls::audit::AUDIT_FILE);
        std::fs::remove_file(&audit_path).expect("remove audit trail");
        std::fs::create_dir(&audit_path).expect("make audit trail unreadable");
        let check = tls_check(install, &env).expect("tls row");
        assert!(check.ok, "{}", check.detail);
        assert!(check.warning, "{}", check.detail);
        assert!(
            check.detail.contains("could not be read"),
            "an unreadable audit trail is an operator warning: {}",
            check.detail
        );

        std::fs::remove_file(core_tls::leaf_cert_path(&tls_dir, "redis")).expect("remove leaf");
        let check = tls_check(install, &env).expect("tls row");
        assert!(!check.ok, "{}", check.detail);
        assert!(
            check.detail.contains("marula tls renew"),
            "{}",
            check.detail
        );

        // The healthy doctor suite keeps passing without a TLS row when TLS
        // was never configured.
        let desc = deploy::descriptor();
        let checks = run(
            &desc,
            &profile("all-in-one"),
            &facts(8, 16384, true),
            &env_with_required(),
            |_| Ok(()),
            true,
        );
        assert!(checks.iter().all(|check| !check.warning));
    }
}
