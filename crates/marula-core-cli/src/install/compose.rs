//! The compose target (Wave 60 lane W60-2).
//!
//! The shipped topology. `--apply` writes the env file, the generated restart
//! and image overrides, and the install record, then runs
//! `docker compose up -d --wait`, which returns only when the healthchecks the
//! profile names are passing. Nothing else in the tree is written: the compose
//! file, the pooler config and the images come from the release, and this
//! target's job is the environment that binds them together and the record of
//! what it wrote.

use std::path::{Path, PathBuf};
use std::process::Command;

use std::collections::BTreeMap;

use crate::deploy::{DeployDescriptor, Profile};
use crate::install::plan::{ImageSource, RestartPolicy};

use super::host::HostFacts;
use super::plan::{missing_for, render_env, Plan, PlanError, Selection, Step, StepKind};
use super::record;
use super::target::{Applied, DeploymentTarget, Status};

/// The source every rotation step names, so a caller can find the pooler
/// sequence in a plan without matching a sentence.
pub(crate) const POOLER_ROTATION_SOURCE: &str = "deploy/README.md#rotating-a-database-password";

/// Whether the caller already checked the registry pin file's bytes.
///
/// `up` passes `marula.images.yml` only when that file is the one the record
/// names: a drifted file would pin a digest install.json does not carry, and a
/// missing one would let Compose build the base definitions. A plan compares
/// the bytes once and hands that decision here, so the start cannot re-read a
/// file an editor briefly replaced; a caller that did not check (repair) lets
/// the start compare the bytes itself.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum PinsValidated {
    /// The plan compared the file with the record and the apply re-checks it.
    PlanChecked,
    /// The caller did not compare; the start may pass it only when the bytes
    /// still match the record.
    Recorded,
}

/// The compose target.
#[derive(Debug, Clone)]
pub struct ComposeTarget {
    /// The descriptor the plan explains itself from.
    pub descriptor: DeployDescriptor,
    /// The compose file this target runs.
    pub compose_file: PathBuf,
    /// The env file an install wrote, when one exists. Compose refuses to
    /// interpolate without it, so `status` needs it for the same reason
    /// `apply` does.
    pub env_file: Option<PathBuf>,
    /// The version the record names, when it is not this binary's.
    ///
    /// An update is applied by the installed binary but installs the release the
    /// signed manifest names, and `VERSION` records that release. The record has
    /// to name the same one, or the installer state reports the older binary
    /// while the install runs the newer release.
    pub version: Option<String>,
    /// The install this plan was selected from, when the caller already read it.
    ///
    /// A command that resolves a profile from `install.json` must plan from that
    /// same snapshot. Re-reading here would let a record written in between turn
    /// the plan into a shape change nobody asked for.
    pub baseline: Option<record::Baseline>,
    /// The Compose project every container and volume belongs to.
    ///
    /// Compose reads an inherited `COMPOSE_PROJECT_NAME` before the file's own
    /// `name:`, so a shell that exports it can point a probe, a start or a
    /// doctor reading at another project that happens to run the same services.
    /// The prefix names this project explicitly, so the identity comes from the
    /// record rather than the operator's environment.
    pub project: String,
}

impl ComposeTarget {
    #[must_use]
    pub fn new(descriptor: DeployDescriptor, compose_file: impl Into<PathBuf>) -> Self {
        Self {
            descriptor,
            compose_file: compose_file.into(),
            env_file: None,
            version: None,
            baseline: None,
            project: super::plan::COMPOSE_PROJECT.to_string(),
        }
    }

    /// Points the target at the project the record names.
    ///
    /// The caller validates the recorded name first ([`valid_project`]): a
    /// blank name is refused rather than replaced with the shipped default,
    /// which would address one project while the volume probe read another.
    #[must_use]
    pub fn with_project(mut self, project: impl Into<String>) -> Self {
        self.project = project.into();
        self
    }

    /// Points the target at the env file an install wrote.
    #[must_use]
    pub fn with_env_file(mut self, env_file: impl Into<PathBuf>) -> Self {
        self.env_file = Some(env_file.into());
        self
    }

    /// Records the release an update applies rather than this binary's version.
    #[must_use]
    pub fn with_version(mut self, version: impl Into<String>) -> Self {
        let version = version.into();
        self.version = (!version.trim().is_empty()).then_some(version);
        self
    }

    /// Plans from the baseline the caller already read, instead of reading the
    /// directory again.
    #[must_use]
    pub fn with_baseline(mut self, baseline: record::Baseline) -> Self {
        self.baseline = Some(baseline);
        self
    }

    /// The compose overlays a profile needs beyond the base file.
    ///
    /// `all-in-one` is one process rather than two, and the repository ships
    /// that shape as an override (`deploy/docker-compose.all-in-one.yml`). A
    /// plan that started only the base file would run the split topology under
    /// an `MARULA_ALL_IN_ONE=1` environment, which is neither shape.
    fn overlays(&self, profile: &Profile) -> Vec<PathBuf> {
        let base = self.compose_file.parent().unwrap_or_else(|| Path::new("."));
        match profile.name {
            "all-in-one" => vec![base.join("docker-compose.all-in-one.yml")],
            // The demo overlay is the documented posture: loopback-pinned API,
            // the dev surface mounted, a one-shot seed before core-api.
            "demo" => vec![base.join("docker-compose.demo.yml")],
            _ => Vec::new(),
        }
    }

    /// The services this profile starts, by name.
    ///
    /// The profile's own services, the infrastructure each one declares it
    /// needs, and the two compose services every install runs: `migrate` (the
    /// schema one-shot) and `web` (the browser client). Naming them is not a
    /// convenience: `all-in-one` replaces the split worker with loops inside
    /// core-api, so starting the merged file's `worker` as well gives two
    /// processes fighting for port 8082. The override's own header says to
    /// start only its listed services, and this is that list.
    pub(crate) fn service_list(
        &self,
        profile: &Profile,
        pooled: bool,
        http_tls: bool,
    ) -> Vec<String> {
        let mut services: Vec<String> = Vec::new();
        let mut push = |name: &str| {
            if !services.iter().any(|kept| kept == name) {
                services.push(name.to_string());
            }
        };
        for service in &profile.services {
            push(service.name);
            for need in &service.needs {
                push(need);
            }
        }
        // The TLS terminator is a long-running service only when the HTTP seam
        // switch is on. Off, it is not part of the expected set and exits 0 if
        // someone starts the whole base file.
        if http_tls {
            push("http-proxy");
        }
        // The pooler is two services: a one-shot that renders the auth file and
        // the pooler that reads it. A pooled install keeps both, because the
        // application URLs name `pgbouncer:6432` and nothing would answer.
        if pooled {
            push("pooler-auth");
            push("pgbouncer");
        }
        push("migrate");
        push("web");
        services
    }

    /// The profile the selection names, or a typed refusal.
    fn profile(&self, selection: &Selection) -> Result<&Profile, PlanError> {
        self.descriptor
            .profiles
            .iter()
            .find(|profile| profile.name == selection.profile)
            .ok_or_else(|| PlanError::UnknownProfile {
                asked: selection.profile.clone(),
                known: self
                    .descriptor
                    .profiles
                    .iter()
                    .map(|profile| profile.name.to_string())
                    .collect(),
            })
    }

    /// Refuses when a Compose file the selected profile needs is not there.
    ///
    /// A missing demo or all-in-one overlay is not an optional extra: the demo's
    /// loopback binding and seed ordering, and the all-in-one shape itself, live
    /// in that file. Without this check the prefix silently drops the absent
    /// `-f` and the start runs the base configuration, which is a different
    /// install from the one the plan just described. It runs before any write,
    /// so a repair cannot overwrite files for a start it is about to misstate.
    pub(crate) fn ensure_required_files(&self, profile: &Profile) -> Result<(), PlanError> {
        let mut required = vec![self.compose_file.clone()];
        required.extend(self.overlays(profile));
        for path in required {
            if !path.is_file() {
                return Err(PlanError::TargetUnavailable {
                    target: "compose",
                    reason: format!(
                        "the {} profile needs {}, and it is not here. Unpack the release beside \
                         the compose file and run again",
                        profile.name,
                        path.display()
                    ),
                });
            }
        }
        Ok(())
    }
}

/// Services that run once and exit. A repair does not treat an exited one-shot
/// as a stopped install, and it never expects one to stay up.
const ONE_SHOTS: &[&str] = &[
    "migrate",
    "postgres-tls",
    "valkey-tls",
    "garage-init",
    "garage-tls",
    "http-tls",
    "pooler-auth",
    "dev-posture",
    "app-role-password",
    "object-init",
    "db-grants",
    "demo-seed",
    "ollama-model",
];

/// Each service's readiness, as Compose reports it.
type ServiceStates = BTreeMap<String, String>;

/// Each service's published `(container, host)` port pairs.
type PublishedPorts = BTreeMap<String, Vec<(u16, u16)>>;

impl ComposeTarget {
    /// The profile a record names, or the refusal that lists the shipped ones.
    pub(crate) fn recorded_profile(
        &self,
        record: &record::InstallRecord,
    ) -> Result<&Profile, PlanError> {
        self.descriptor
            .profiles
            .iter()
            .find(|profile| profile.name == record.profile)
            .ok_or_else(|| PlanError::UnknownProfile {
                asked: record.profile.clone(),
                known: self
                    .descriptor
                    .profiles
                    .iter()
                    .map(|profile| profile.name.to_string())
                    .collect(),
            })
    }

    /// The values a recorded install holds, expanded the way the plan expands
    /// them, so a URL that names `pgbouncer:6432` is recognised after `${…}`.
    pub(crate) fn recorded_env(
        &self,
        record: &record::InstallRecord,
    ) -> Result<BTreeMap<String, String>, PlanError> {
        let mut env =
            record::read_existing_env(Path::new(&record.dir)).map_err(PlanError::Record)?;
        crate::install::plan::expand(&mut env);
        Ok(env)
    }

    pub(crate) fn recorded_pooled(
        &self,
        profile: &Profile,
        env: &BTreeMap<String, String>,
    ) -> bool {
        profile.name == "split" && env_dials_bundled_pooler(env)
    }

    /// The services that have to be up for the install to be healthy.
    ///
    /// `env` is the map the plan will leave in place. A restore can change
    /// which shape dials the pooler, so the caller passes the resolved map
    /// rather than letting this read the live file.
    pub(crate) fn recorded_long_running_in(
        &self,
        record: &record::InstallRecord,
        env: &BTreeMap<String, String>,
    ) -> Result<Vec<String>, PlanError> {
        let profile = self.recorded_profile(record)?;
        let pooled = self.recorded_pooled(profile, env);
        Ok(self.long_running_in(profile, pooled, http_tls_enabled(env)))
    }

    /// The services that stay up for a shape, without needing a record.
    ///
    /// A reconfigure plans a shape the record does not name yet, so it reads the
    /// list from the descriptor rather than from `install.json`. One rule, one
    /// place: [`Self::recorded_long_running_in`] is this function for a shape the
    /// record does name.
    pub(crate) fn long_running_in(
        &self,
        profile: &Profile,
        pooled: bool,
        http_tls: bool,
    ) -> Vec<String> {
        self.service_list(profile, pooled, http_tls)
            .into_iter()
            .filter(|name| !ONE_SHOTS.contains(&name.as_str()))
            .collect()
    }

    /// What Compose reports for each service, as readiness rather than raw state.
    ///
    /// `running` means running *and* past its healthcheck: a core-api that
    /// answers `running` while its container reports `unhealthy` is a failed
    /// start, and treating it as settled would let a retry exit zero without
    /// running the doctor. A service with no healthcheck reads `running` when
    /// its state is running.
    ///
    /// `--all` matters: a completed `migrate` is absent from a plain `ps`, and
    /// reading that absence as a stopped service would make every repair plan a
    /// start it does not need.
    pub(crate) fn recorded_states(
        &self,
        record: &record::InstallRecord,
    ) -> Result<BTreeMap<String, String>, PlanError> {
        let env = self.recorded_env(record)?;
        let path = Path::new(&record.dir).join("marula.env");
        self.recorded_states_in(record, &env, &path)
    }

    /// The same probe with the env the caller resolved.
    ///
    /// A restore replaces `marula.env`, so it probes with the backup's bytes:
    /// the live file may be the damaged thing the restore is for, and the
    /// services it asks about are the same ones either way.
    pub(crate) fn recorded_states_in(
        &self,
        record: &record::InstallRecord,
        env: &BTreeMap<String, String>,
        env_path: &Path,
    ) -> Result<ServiceStates, PlanError> {
        Ok(self.recorded_snapshot_in(record, env, env_path)?.0)
    }

    /// Readiness and published ports from one `ps`, for a caller that needs both.
    pub(crate) fn recorded_snapshot_in(
        &self,
        record: &record::InstallRecord,
        env: &BTreeMap<String, String>,
        env_path: &Path,
    ) -> Result<(ServiceStates, PublishedPorts), PlanError> {
        let rows = self.ps_rows(record, env, env_path)?;
        let mut states = BTreeMap::new();
        let mut ports = BTreeMap::new();
        for row in &rows {
            readiness_row(row, &mut states);
            let Some(service) = row.get("Service").and_then(|value| value.as_str()) else {
                continue;
            };
            if row
                .get("Name")
                .and_then(|value| value.as_str())
                .is_some_and(|container| container.contains("-run-"))
            {
                continue;
            }
            let publishers = row.get("Publishers").and_then(|value| value.as_array());
            let Some(publishers) = publishers else {
                continue;
            };
            let entry = ports.entry(service.to_string()).or_insert_with(Vec::new);
            for publisher in publishers {
                let target = publisher
                    .get("TargetPort")
                    .and_then(serde_json::Value::as_u64);
                let published = publisher
                    .get("PublishedPort")
                    .and_then(serde_json::Value::as_u64);
                if let (Some(target), Some(published)) = (target, published) {
                    // Zero means the port is exposed but not published, and a
                    // dual-stack publish lists the same pair once per address;
                    // neither is a different host port to compare against.
                    if published == 0 {
                        continue;
                    }
                    if let (Ok(target), Ok(published)) =
                        (u16::try_from(target), u16::try_from(published))
                    {
                        entry.push((target, published));
                    }
                }
            }
            entry.sort_unstable();
            entry.dedup();
        }
        Ok((states, ports))
    }

    /// `docker compose ps --all --format json`, as parsed rows.
    fn ps_rows(
        &self,
        record: &record::InstallRecord,
        env: &BTreeMap<String, String>,
        env_path: &Path,
    ) -> Result<Vec<serde_json::Value>, PlanError> {
        let profile = self.recorded_profile(record)?;
        let pooled = self.recorded_pooled(profile, env);
        // Compose loads `--env-file` before it does anything, and refuses when
        // the file is gone. That is exactly the state repair is for, so a
        // missing env defers the probe instead of failing it: the plan either
        // restores the file first or refuses and names a backup.
        if !env_path.is_file() {
            return Ok(Vec::new());
        }
        let mut args = self.compose_prefix(env_path, profile, pooled);
        args.extend([
            "ps".to_string(),
            "--all".to_string(),
            "--format".to_string(),
            "json".to_string(),
        ]);
        let mut command = Command::new("docker");
        scrub_environment(&mut command);
        let output = command.args(&args).output();
        let output = match output {
            Ok(output) if output.status.success() => output,
            Ok(output) => {
                return Err(PlanError::Record(format!(
                    "docker compose ps exited {}: {}",
                    output.status,
                    String::from_utf8_lossy(&output.stderr).trim()
                )))
            }
            Err(error) => return Err(PlanError::Record(format!("could not run docker: {error}"))),
        };
        let mut rows = Vec::new();
        for line in String::from_utf8_lossy(&output.stdout).lines() {
            let line = line.trim();
            if line.is_empty() {
                continue;
            }
            let Ok(value) = serde_json::from_str::<serde_json::Value>(line) else {
                continue;
            };
            // Compose prints one object per line here. A version that prints a
            // single array is read the same way rather than as "nothing ran",
            // which would make every repair plan a start it does not need.
            match value {
                serde_json::Value::Array(items) => rows.extend(items),
                other => rows.push(other),
            }
        }
        Ok(rows)
    }

    /// The step that starts whatever a recorded install should be running.
    ///
    /// It uses the record's compose file and the generated overrides the
    /// install owns, so a repair starts the stack the record describes, not
    /// whichever bundle the operator happens to be standing in. `env` is the
    /// map the plan will leave in place (the live file, or the backup a restore
    /// writes), and `planned` names the overlays the plan writes before this
    /// step, so a regenerated `marula.images.yml` is passed here rather than
    /// tested for a file that does not exist yet.
    pub(crate) fn repair_up_step(
        &self,
        record: &record::InstallRecord,
        env: &BTreeMap<String, String>,
        planned: &[String],
    ) -> Result<Step, PlanError> {
        self.up_step_for(record, env, planned, PinsValidated::Recorded)
    }

    /// The start step.
    ///
    /// Repair converges and never removes: a container the record does not name
    /// but the operator started is not repair's to delete. Neither does a
    /// reconfigure remove by omission: the project may also run an operator's
    /// edge overlay, and `--remove-orphans` would delete the TLS proxy because
    /// this file set does not define it. A service the shape transition retires
    /// is removed by name, in [`Self::retire_step`], so only that service goes.
    /// One implementation, so the two verbs cannot start different stacks.
    pub(crate) fn up_step_for(
        &self,
        record: &record::InstallRecord,
        env: &BTreeMap<String, String>,
        planned: &[String],
        pins: PinsValidated,
    ) -> Result<Step, PlanError> {
        let profile = self.recorded_profile(record)?;
        let pooled = self.recorded_pooled(profile, env);
        let mut args = self.start_file_args(record, env, planned, pins)?;
        args.extend(["up".to_string(), "-d".to_string(), "--wait".to_string()]);
        args.extend(self.service_list(profile, pooled, http_tls_enabled(env)));
        Ok(Step {
            kind: StepKind::Run {
                program: "docker".to_string(),
                args,
            },
            reason: "starts the services the record names and waits for their healthchecks"
                .to_string(),
            source: "install.json".to_string(),
        })
    }

    /// The compose invocation with every file the install's start reads.
    ///
    /// Shared by the full start and the recovery start, so a registry install's
    /// pin file or a restart override cannot be present in one and missing from
    /// the other.
    fn start_file_args(
        &self,
        record: &record::InstallRecord,
        env: &BTreeMap<String, String>,
        planned: &[String],
        pins: PinsValidated,
    ) -> Result<Vec<String>, PlanError> {
        let profile = self.recorded_profile(record)?;
        let pooled = self.recorded_pooled(profile, env);
        let dir = Path::new(&record.dir);
        let mut args = self.compose_prefix(&dir.join("marula.env"), profile, pooled);
        // The restart policy is written for every install; the image override
        // only for a registry one. A file left behind by an earlier registry
        // install must not be passed to a build install, where it would pin
        // digests and drop the build the record names.
        if dir.join("marula.restart.yml").is_file()
            || planned
                .iter()
                .any(|written| written == "marula.restart.yml")
        {
            args.push("-f".to_string());
            args.push(dir.join("marula.restart.yml").display().to_string());
        }
        // A drifted image override would pin a digest install.json does not
        // name. The reconfigure planner compares the file with the record once
        // and hands that decision here, so a replacement between the plan and
        // the start cannot make the command omit a file the apply already
        // checked; the apply's own hash check refuses the replacement.
        let images_match = match pins {
            PinsValidated::PlanChecked => true,
            PinsValidated::Recorded => {
                record
                    .files
                    .get("marula.images.yml")
                    .is_some_and(|recorded| {
                        std::fs::read(dir.join("marula.images.yml"))
                            .map(|bytes| record::sha256_hex(&bytes) == *recorded)
                            .unwrap_or(false)
                    })
            }
        };
        if record.images == ImageSource::Registry
            && (images_match || planned.iter().any(|written| written == "marula.images.yml"))
        {
            args.push("-f".to_string());
            args.push(dir.join("marula.images.yml").display().to_string());
        }
        Ok(args)
    }

    /// The step that recreates named services from the env file as it is.
    ///
    /// A reconfigure that stopped at a container step restored `marula.env` but
    /// not the container. Recreating the services that step touched is what
    /// makes the stack read the values on disk again, and it is the documented
    /// recovery path. The named services are the failed step's own, recorded in
    /// the pending marker; they are never inferred from the profile, so a
    /// retired service is not started again.
    pub(crate) fn recreate_services_step(
        &self,
        record: &record::InstallRecord,
        env: &BTreeMap<String, String>,
        services: &[String],
        pins: PinsValidated,
    ) -> Result<Step, PlanError> {
        let mut args = self.start_file_args(record, env, &[], pins)?;
        args.extend([
            "up".to_string(),
            "-d".to_string(),
            "--force-recreate".to_string(),
            "--wait".to_string(),
        ]);
        args.extend(services.iter().cloned());
        Ok(Step {
            kind: StepKind::Run {
                program: "docker".to_string(),
                args,
            },
            reason:
                "recreates the services a failed reconfigure touched, from the values that are \
                     on disk now"
                    .to_string(),
            source: "reconfigure.pending".to_string(),
        })
    }

    /// The step that removes the containers a shape transition retires.
    ///
    /// `docker compose rm --stop --force <service>` addresses the named
    /// service in this install's project, so a container the old shape started
    /// goes while anything else running in the project (an operator's edge
    /// proxy, for example) stays. `--remove-orphans` on `up` cannot promise
    /// that: its file set is this install's, and a service from another overlay
    /// is an orphan to it.
    pub(crate) fn retire_step(
        &self,
        record: &record::InstallRecord,
        env: &BTreeMap<String, String>,
        services: &[String],
        reason: &str,
    ) -> Result<Step, PlanError> {
        let profile = self.recorded_profile(record)?;
        let pooled = self.recorded_pooled(profile, env);
        let dir = Path::new(&record.dir);
        let mut args = self.compose_prefix(&dir.join("marula.env"), profile, pooled);
        args.extend([
            "rm".to_string(),
            "--stop".to_string(),
            "--force".to_string(),
        ]);
        args.extend(services.iter().cloned());
        Ok(Step {
            kind: StepKind::Run {
                program: "docker".to_string(),
                args,
            },
            reason: reason.to_string(),
            source: "install.json".to_string(),
        })
    }

    /// The step that stops one service of the shape the record names.
    ///
    /// A shape change moves a port from one service to another, and `up` does
    /// not stop a container it no longer starts. The install plan stops the
    /// service by name for the same reason; this is the same step for a shape
    /// the record names rather than one a selection asks for.
    pub(crate) fn stop_step(
        &self,
        record: &record::InstallRecord,
        env: &BTreeMap<String, String>,
        service: &str,
        reason: &str,
    ) -> Result<Step, PlanError> {
        let profile = self.recorded_profile(record)?;
        let pooled = self.recorded_pooled(profile, env);
        let dir = Path::new(&record.dir);
        let mut args = self.compose_prefix(&dir.join("marula.env"), profile, pooled);
        args.extend(["stop".to_string(), service.to_string()]);
        Ok(Step {
            kind: StepKind::Run {
                program: "docker".to_string(),
                args,
            },
            reason: reason.to_string(),
            source: "install.json".to_string(),
        })
    }

    /// The step that makes PgBouncer load the auth file a start re-rendered.
    ///
    /// The repository's rotation procedure is render, then an explicit restart:
    /// a running pooler keeps the credentials it loaded at start, so the marker
    /// that records them is written only behind this step.
    pub(crate) fn repair_pooler_restart_step(
        &self,
        record: &record::InstallRecord,
        env: &BTreeMap<String, String>,
    ) -> Result<Step, PlanError> {
        let profile = self.recorded_profile(record)?;
        let pooled = self.recorded_pooled(profile, env);
        let dir = Path::new(&record.dir);
        Ok(self.pooler_restart_step_at(&dir.join("marula.env"), profile, pooled))
    }

    /// Regenerates a generated owned file from the record.
    ///
    /// `None` means this build cannot reconstruct the file: a value the record
    /// deliberately does not hold (a secret) or a file this build did not write.
    /// The caller refuses and names `--restore-files` instead of guessing.
    pub(crate) fn regenerate(
        &self,
        record: &record::InstallRecord,
        name: &str,
        env: &BTreeMap<String, String>,
    ) -> Result<Option<String>, PlanError> {
        match name {
            "marula.restart.yml" => {
                let profile = self.recorded_profile(record)?;
                let pooled = self.recorded_pooled(profile, env);
                let mut services = long_running(profile, http_tls_enabled(env));
                if pooled && !services.contains(&"pgbouncer") {
                    services.push("pgbouncer");
                }
                Ok(Some(restart_override(&services, record.restart)))
            }
            "marula.images.yml" => match record.images {
                ImageSource::Registry => {
                    let base = record
                        .image_base
                        .clone()
                        .filter(|base| !base.trim().is_empty())
                        .ok_or(PlanError::ImageBaseMissing)?;
                    let profile = self.recorded_profile(record)?;
                    Ok(Some(images_override(
                        &base,
                        &app_services(profile),
                        &record.image_digests,
                    )?))
                }
                ImageSource::Build => Ok(None),
            },
            "VERSION" => Ok(Some(format!("{}\n", record.version))),
            // The marker states what the running PgBouncer loaded, and no env
            // file can prove that: a rotation rewrites `marula.env` before the
            // pooler is restarted, so a hash computed here would let the next
            // install skip the restart that loads the new credentials. Repair
            // writes it after its own restart ([`pooler_fingerprint`]); nothing
            // regenerates it from values alone.
            "marula.pooler-auth" => Ok(None),
            _ => Ok(None),
        }
    }
}

/// Whether a recorded Compose project name is one Compose accepts.
///
/// The record writer stores the shipped name, so a name that is empty or
/// carries anything Compose would read as a flag or a path came from an edited
/// record. Repair refuses it instead of falling back to the default, because
/// the fallback would start one project while the volume probe read another.
#[must_use]
pub fn valid_project(project: &str) -> bool {
    !project.is_empty()
        && project.len() <= 63
        && project.chars().all(|character| {
            character.is_ascii_lowercase()
                || character.is_ascii_digit()
                || character == '-'
                || character == '_'
        })
        && !project.starts_with('-')
}

/// Adds one `ps` row to the readiness map.
///
/// The value is readiness, not raw state: `running` means running and past its
/// healthcheck, and any other value is the state or health that is not settled.
fn readiness_row(row: &serde_json::Value, states: &mut BTreeMap<String, String>) {
    let Some(name) = row.get("Service").and_then(|value| value.as_str()) else {
        return;
    };
    // `ps --all` also lists containers `compose run` left behind, and their
    // name carries the service: an exited `core-api-run-…` would otherwise
    // overwrite the real `core-api` row and read as a service that is down.
    if row
        .get("Name")
        .and_then(|value| value.as_str())
        .is_some_and(|container| container.contains("-run-"))
    {
        return;
    }
    let state = row
        .get("State")
        .and_then(|value| value.as_str())
        .unwrap_or("")
        .to_ascii_lowercase();
    let health = row
        .get("Health")
        .and_then(|value| value.as_str())
        .unwrap_or("")
        .to_ascii_lowercase();
    let readiness = if state != "running" {
        state
    } else if health.is_empty() || health == "healthy" {
        "running".to_string()
    } else {
        health
    };
    states.insert(name.to_string(), readiness);
}

/// The Compose settings the installer controls for every invocation.
///
/// Compose interpolates from the process environment before it reads
/// `--env-file`, so a shell copy of a value the install owns would outrank the
/// file the plan read. The rest of the owned names are the descriptor's own
/// parameters and infrastructure values, read below, so a lever added to the
/// catalogue is scrubbed the day it is added instead of the day someone
/// notices. Docker connection settings (`DOCKER_HOST`, `DOCKER_TLS_VERIFY`,
/// …) are deliberately not in either list: they belong to the child process
/// and the installer never writes them into the file.
const FILE_OWNED: &[&str] = &[
    "COMPOSE_FILE",
    "COMPOSE_ENV_FILES",
    "COMPOSE_PROFILES",
    "COMPOSE_PROJECT_NAME",
    // The shape marker is not a catalogue lever, and the base file interpolates
    // it into the dev-posture one-shot.
    "MARULA_DEMO_MODE",
    // The base file passes these through as the API and worker connection URLs,
    // so a shell copy would outrank the file the plan read.
    "MARULA_APP_DATABASE_URL",
    "MARULA_WORKER_APP_DATABASE_URL",
    // The transport-TLS switches and the values `ComposeState::resolve` derives
    // from them are written into the env file, not inherited from the shell: a
    // shell copy of the switch could make the one-shot render a plaintext
    // config while the derived client URL still points at the TLS listener.
    "MARULA_TLS_DIR",
    "MARULA_TLS_STATUS_DIR",
    "MARULA_TLS_ISSUER",
    "MARULA_POSTGRES_SSL",
    "MARULA_POSTGRES_TLS_PARAMS",
    "MARULA_REDIS_SSL",
    "MARULA_REDIS_TLS_URL",
    "MARULA_GLITCHTIP_REDIS_URL",
    "MARULA_REDIS_PUBLISH_PORT",
    "MARULA_S3_SSL",
    "MARULA_S3_TLS_URL",
    "MARULA_S3_TLS_CA",
    "MARULA_REQUIRE_TRANSPORT_TLS",
    "MARULA_HTTP_TLS",
    "MARULA_HTTP_TLS_CA",
    "MARULA_CORE_API_TLS_URL",
    "MARULA_WORKER_INTERNAL_TLS_URL",
    "MARULA_OLLAMA_TLS_URL",
    "MARULA_OTEL_TLS_ENDPOINT",
];

/// Removes the shell's copies of the values the env file owns.
///
/// Applies to every Compose command this target runs, so the plan it printed
/// and the stack it starts read one set of values. The names come from the
/// descriptor's catalogue projection rather than a hand copy, which is what
/// keeps a signing key such as `JWT_SECRET` or `MARULA_SECRET_KEY` from being
/// inherited over the value the reviewed plan wrote. The projection deliberately
/// skips the descriptor's embedding section: it resolves host capacity, and
/// this runs for every child process.
pub fn scrub_environment(command: &mut Command) {
    for name in FILE_OWNED {
        command.env_remove(name);
    }
    for name in crate::deploy::parameter_names() {
        command.env_remove(name);
    }
    for (name, _, _) in super::plan::infra_requirements() {
        command.env_remove(name);
    }
    // The image overrides are a closed set the plan publishes, so the list is
    // read from there rather than copied: a new image variable is scrubbed the
    // day it is added.
    for (name, _) in super::plan::optional_image_vars() {
        command.env_remove(name);
    }
}

/// Runs one plan step, retrying a Compose start that failed while pulling an
/// image once, scoped to the services the step names.
///
/// A registry can answer a transient 404 for a digest it served a moment ago.
/// `docker compose up` pulls every missing image in one command, so one bad
/// answer stops the whole start, and a second attempt usually passes. The retry
/// runs `docker compose pull` for the same files and services and then the
/// start again. When the pull itself fails, its stderr names the image the
/// start's parallel progress output can bury.
///
/// Returns the arguments of the command whose output this is, so a failed pull
/// reports the pull rather than the start.
fn run_step(
    program: &str,
    args: &[String],
) -> (Vec<String>, std::io::Result<std::process::Output>) {
    let first = run_command(program, args);
    let retry = match &first {
        Ok(output) if !output.status.success() && program == "docker" => {
            retry_pull_args(args, &output.stderr)
        }
        _ => None,
    };
    let Some(pull_args) = retry else {
        return (args.to_vec(), first);
    };
    match run_command(program, &pull_args) {
        Ok(pull) if pull.status.success() => (args.to_vec(), run_command(program, args)),
        other => (pull_args, other),
    }
}

fn run_command(program: &str, args: &[String]) -> std::io::Result<std::process::Output> {
    let mut command = Command::new(program);
    scrub_environment(&mut command);
    command.args(args).output()
}

/// The pull that retries a failed Compose start, when the failure is one a
/// retry can fix.
fn retry_pull_args(args: &[String], stderr: &[u8]) -> Option<Vec<String>> {
    if !pull_failure(&String::from_utf8_lossy(stderr)) {
        return None;
    }
    compose_pull_args(args)
}

/// Whether a failed Compose start failed while resolving or pulling an image.
///
/// Only this class is retried: a configuration error, a port conflict or a
/// healthcheck timeout fails again for the same reason. The list stays narrow
/// on purpose; a bare `not found` counts only when it comes from the daemon or
/// names an image, because Compose uses the same words for other mistakes.
fn pull_failure(stderr: &str) -> bool {
    const PULL: &[&str] = &[
        "failed to resolve reference",
        "error pulling image",
        "pull access denied",
        "manifest unknown",
        "toomanyrequests",
        "i/o timeout",
        "tls handshake timeout",
        "connection reset",
    ];
    // A bare `not found` is how Docker also reports a missing network, volume
    // or container. Count it only on a line that also names an image or ends in
    // the daemon's registry answer: an `Image ... Pulled` progress line beside
    // an unrelated network error must not look like a pull failure.
    stderr.lines().any(|line| {
        let lower = line.to_ascii_lowercase();
        PULL.iter().any(|needle| lower.contains(needle))
            || (lower.contains("not found")
                && (lower.contains("image")
                    || lower.contains("error response from daemon: unknown: not found")))
    })
}

/// The index of the Compose subcommand: the first argument that is not an
/// option or an option's value.
///
/// Scanning for the literal `up` is not enough: `--project-name up` is a
/// valid project name, and the first `up` in the command would be its value.
fn compose_subcommand_index(args: &[String]) -> Option<usize> {
    if args.first().map(String::as_str) != Some("compose") {
        return None;
    }
    let mut rest = args.iter().enumerate().skip(1);
    while let Some((index, arg)) = rest.next() {
        if arg.starts_with('-') {
            if matches!(
                arg.as_str(),
                "--project-name"
                    | "-p"
                    | "--profile"
                    | "--env-file"
                    | "-f"
                    | "--file"
                    | "--project-directory"
                    | "--ansi"
                    | "--progress"
            ) {
                let _ = rest.next();
            }
            continue;
        }
        return Some(index);
    }
    None
}

/// The index of `up` in a Compose command, when the command is one.
fn compose_up_index(args: &[String]) -> Option<usize> {
    let index = compose_subcommand_index(args)?;
    (args.get(index).map(String::as_str) == Some("up")).then_some(index)
}

/// The `docker compose pull` that retries a failed Compose start.
///
/// The prefix is the start's own, so the project name, profiles, env file and
/// every `-f` overlay (including the digest pins) stay identical. The service
/// list is the start's own trailing arguments, so the pull asks only for the
/// services this step was starting.
fn compose_pull_args(args: &[String]) -> Option<Vec<String>> {
    let up = compose_up_index(args)?;
    let mut pull = args[..up].to_vec();
    // `--ignore-buildable` keeps a source install from asking a registry for a
    // service it builds. A registry install's `marula.images.yml` resets the
    // build section, so its application images are still pulled.
    pull.extend(["pull".to_string(), "--ignore-buildable".to_string()]);
    pull.extend(compose_up_services(args));
    Some(pull)
}

/// The service names a Compose `up` command starts.
fn compose_up_services(args: &[String]) -> Vec<String> {
    let Some(up) = compose_up_index(args) else {
        return Vec::new();
    };
    let mut services = Vec::new();
    let mut rest = args[up + 1..].iter();
    while let Some(arg) = rest.next() {
        if arg.starts_with('-') {
            // Flags that take a value would otherwise name the value as a
            // service. The plan writes none of these today; the guard keeps a
            // future one from turning into a pull for the wrong name.
            if matches!(
                arg.as_str(),
                "--wait-timeout" | "-t" | "--timeout" | "--scale"
            ) {
                let _ = rest.next();
            }
            continue;
        }
        services.push(arg.clone());
    }
    services
}

/// The lines of a failed command's stderr worth showing in a one-line error.
///
/// The last three lines alone can be `Service Error ... / Service Interrupted /
/// Error response from daemon: ...` with the image that failed already scrolled
/// past. Keep the lines that name an image or an error plus the last three
/// lines as context, deduplicated and capped so one failure cannot flood the
/// terminal.
pub(crate) fn failure_tail(stderr: &str) -> String {
    const SCAN: usize = 40;
    const TAIL: usize = 3;
    const KEEP: usize = 12;
    let lines: Vec<&str> = stderr
        .lines()
        .map(str::trim)
        .filter(|line| !line.is_empty())
        .collect();
    if lines.is_empty() {
        return String::new();
    }
    let start = lines.len().saturating_sub(SCAN);
    let meaningful = |line: &str| {
        let lower = line.to_ascii_lowercase();
        lower.contains("image")
            || lower.contains("error")
            || lower.contains("failed")
            || lower.contains("not found")
            || lower.contains("denied")
            || lower.contains("timeout")
            || lower.contains("interrupted")
    };
    // Keep the matched diagnostics and the terminal lines, in the order the
    // command printed them. Deduplicate before the cap, so repeated generic
    // daemon lines cannot push a distinct image line out.
    let mut selected: Vec<usize> = (start..lines.len())
        .filter(|&index| meaningful(lines[index]))
        .collect();
    for index in lines.len().saturating_sub(TAIL)..lines.len() {
        if !selected.contains(&index) {
            selected.push(index);
        }
    }
    selected.sort_unstable();
    let mut kept: Vec<&str> = Vec::new();
    for index in selected {
        let line = lines[index];
        if !kept.contains(&line) {
            kept.push(line);
        }
    }
    if kept.len() > KEEP {
        kept = kept[kept.len() - KEEP..].to_vec();
    }
    kept.join(" / ")
}

impl ComposeTarget {
    /// Whether the effective env dials the bundled pooler.
    pub(crate) fn uses_bundled_pooler(
        &self,
        record: &record::InstallRecord,
        env: &BTreeMap<String, String>,
    ) -> Result<bool, PlanError> {
        let profile = self.recorded_profile(record)?;
        Ok(self.recorded_pooled(profile, env))
    }

    /// The step that renders the pooler's auth file from the effective env.
    ///
    /// `up` re-runs the one-shot too, but a repair that has to reload the
    /// credentials must do it *before* the start: a healthcheck that dials the
    /// pooler with the new password would otherwise wait on a pooler that still
    /// holds the old one, and the start would fail before the restart ran.
    pub(crate) fn pooler_render_step(
        &self,
        record: &record::InstallRecord,
        env: &BTreeMap<String, String>,
    ) -> Result<Step, PlanError> {
        let profile = self.recorded_profile(record)?;
        let pooled = self.recorded_pooled(profile, env);
        let dir = Path::new(&record.dir);
        Ok(self.pooler_auth_step_at(&dir.join("marula.env"), profile, pooled))
    }

    /// The step that copies the CA and leaves into the pooler's volume.
    ///
    /// A switch change can be the first run with a key, and the restart that
    /// reads it comes before `up` starts the copy one-shot. Run the copy here so
    /// the restart has something to load.
    fn tls_copy_step_at(&self, env_path: &Path, profile: &Profile, pooled: bool) -> Step {
        let mut args = self.compose_prefix(env_path, profile, pooled);
        args.extend([
            "run".to_string(),
            "--rm".to_string(),
            "postgres-tls".to_string(),
        ]);
        Step {
            kind: StepKind::Run {
                program: "docker".to_string(),
                args,
            },
            reason: "copies the CA and leaves into the volumes the pooler reads before it restarts"
                .to_string(),
            source: "deploy/docker-compose.yml#postgres-tls".to_string(),
        }
    }

    /// The config-render step for a caller that has the record but no env path.
    pub(crate) fn pooler_config_render_step(
        &self,
        record: &record::InstallRecord,
        env: &BTreeMap<String, String>,
    ) -> Result<Step, PlanError> {
        let profile = self.recorded_profile(record)?;
        let pooled = self.recorded_pooled(profile, env);
        let dir = Path::new(&record.dir);
        Ok(self.pooler_config_step_at(&dir.join("marula.env"), profile, pooled))
    }

    /// The copy step for a caller that has the record but no env path.
    pub(crate) fn tls_copy_step(
        &self,
        record: &record::InstallRecord,
        env: &BTreeMap<String, String>,
    ) -> Result<Step, PlanError> {
        let profile = self.recorded_profile(record)?;
        let pooled = self.recorded_pooled(profile, env);
        let dir = Path::new(&record.dir);
        Ok(self.tls_copy_step_at(&dir.join("marula.env"), profile, pooled))
    }

    /// The step that renders PgBouncer's ini for the current TLS switch.
    ///
    /// The shipped file is copied through the same one-shot `up` starts, run
    /// early so a switch change reaches the pooler before its restart.
    fn pooler_config_step_at(&self, env_path: &Path, profile: &Profile, pooled: bool) -> Step {
        let mut args = self.compose_prefix(env_path, profile, pooled);
        args.extend([
            "run".to_string(),
            "--rm".to_string(),
            "pooler-config".to_string(),
        ]);
        Step {
            kind: StepKind::Run {
                program: "docker".to_string(),
                args,
            },
            reason: "renders the pooler's config from the switch in marula.env before the restart that reads it"
                .to_string(),
            source: POOLER_ROTATION_SOURCE.to_string(),
        }
    }

    /// The auth-render step for a caller that has the files but no record yet.
    fn pooler_auth_step_at(&self, env_path: &Path, profile: &Profile, pooled: bool) -> Step {
        let mut args = self.compose_prefix(env_path, profile, pooled);
        args.extend([
            "run".to_string(),
            "--rm".to_string(),
            "pooler-auth".to_string(),
        ]);
        Step {
            kind: StepKind::Run {
                program: "docker".to_string(),
                args,
            },
            reason: "renders the pooler's auth file from the credentials in marula.env before anything dials it"
                .to_string(),
            source: POOLER_ROTATION_SOURCE.to_string(),
        }
    }

    /// The step that restarts PgBouncer so it reads the rendered auth file.
    ///
    /// Shared by the rotation path in all three verbs, so an install, a repair
    /// and a reconfigure cannot order the reload differently.
    fn pooler_restart_step_at(&self, env_path: &Path, profile: &Profile, pooled: bool) -> Step {
        let mut args = self.compose_prefix(env_path, profile, pooled);
        args.extend(["restart".to_string(), "pgbouncer".to_string()]);
        Step {
            kind: StepKind::Run {
                program: "docker".to_string(),
                args,
            },
            reason: "makes PgBouncer read the auth file this run re-rendered, so the credentials \
                     in marula.env are the ones it holds"
                .to_string(),
            source: POOLER_ROTATION_SOURCE.to_string(),
        }
    }

    /// The step that restarts long-running services whose healthcheck failed.
    ///
    /// `up` leaves an unchanged container running, so a service that reports
    /// `unhealthy` would stay unhealthy and the start's wait would time out.
    pub(crate) fn repair_restart_step(
        &self,
        record: &record::InstallRecord,
        env: &BTreeMap<String, String>,
        services: &[&str],
    ) -> Result<Step, PlanError> {
        let profile = self.recorded_profile(record)?;
        let pooled = self.recorded_pooled(profile, env);
        let dir = Path::new(&record.dir);
        let mut args = self.compose_prefix(&dir.join("marula.env"), profile, pooled);
        args.push("restart".to_string());
        args.extend(services.iter().map(|service| (*service).to_string()));
        Ok(Step {
            kind: StepKind::Run {
                program: "docker".to_string(),
                args,
            },
            reason: "restarts the services whose healthcheck failed; a start alone leaves a \
                     running container as it is"
                .to_string(),
            source: "install.json".to_string(),
        })
    }
}

/// The marker's contents for the credentials and transport-TLS settings in
/// `env`, when both passwords are present.
///
/// The file is a statement about the running pooler, so a plan writes it only
/// after the restart that makes the statement true. `None` means the env does
/// not carry both passwords, and the caller leaves the marker alone.
#[must_use]
pub(crate) fn pooler_fingerprint(env: &BTreeMap<String, String>) -> Option<String> {
    let owner = env
        .get("POSTGRES_PASSWORD")
        .filter(|value| !value.trim().is_empty())?;
    let app = env
        .get("MARULA_APP_PASSWORD")
        .filter(|value| !value.trim().is_empty())?;
    let tls = env
        .get("MARULA_POSTGRES_SSL")
        .is_some_and(|value| value.trim() == "on");
    Some(format!(
        "{}\n",
        pooler_fingerprint_of(
            owner,
            app,
            tls,
            env.get(crate::install::plan::POSTGRES_TLS_PARAMS_NAME)
                .map(String::as_str)
                .unwrap_or(""),
        )
    ))
}

/// The bare hash for one set of credentials and one transport-TLS setting.
///
/// The plan has the switch and the parameters in its own state rather than in
/// the env map, so it calls this directly; both writers have to agree or an
/// apply and a repair would disagree about whether the running pooler is
/// current. The plan compares it against the trimmed marker.
fn pooler_fingerprint_of(owner: &str, app: &str, tls: bool, params: &str) -> String {
    record::sha256_hex(format!("{owner}\n{app}\n{tls}\n{params}\n").as_bytes())
}

impl DeploymentTarget for ComposeTarget {
    fn name(&self) -> &'static str {
        "compose"
    }

    fn available(&self, host: &HostFacts) -> Result<(), PlanError> {
        if host.docker.is_none() {
            return Err(PlanError::TargetUnavailable {
                target: "compose",
                reason: "the Docker server did not answer `docker version`".to_string(),
            });
        }
        if !self.compose_file.exists() {
            return Err(PlanError::TargetUnavailable {
                target: "compose",
                reason: format!("{} is not here", self.compose_file.display()),
            });
        }
        Ok(())
    }

    fn plan(&self, host: &HostFacts, selection: &Selection) -> Result<Plan, PlanError> {
        // The descriptor is the plan's only source of truth, so a build whose
        // descriptor contradicts itself cannot produce a plan. The check is the
        // same one `deploy describe --json` refuses on (Wave 60 lane W60-1).
        let violations = crate::deploy_check::check(&self.descriptor);
        if !violations.is_empty() {
            return Err(PlanError::Descriptor(
                violations
                    .iter()
                    .map(|violation| violation.sentence())
                    .collect::<Vec<_>>()
                    .join("; "),
            ));
        }
        let profile = self.profile(selection)?;
        let missing = missing_for(profile, host);
        // A developer install may plan past the floors. It still gets the list
        // of what is short, so the review can say what this machine will be
        // asked to do that it may not manage.
        let floor_waiver = if missing.is_empty() {
            None
        } else if !selection.allow_unfit {
            return Err(PlanError::FloorsNotMet {
                profile: profile.name.to_string(),
                missing,
            });
        } else {
            Some(missing)
        };
        // A lever is either published in the catalogue, named as an
        // infrastructure requirement, or one of the exact mirror variables. One
        // check for all three: the carry policy uses the same function, so a
        // value the plan keeps is a value `--set` can replace.
        for name in selection.overrides.keys() {
            if !crate::install::plan::is_published(&self.descriptor, name) {
                return Err(PlanError::UnknownLever {
                    name: name.clone(),
                    suggestion: crate::install::plan::suggest_lever(&self.descriptor, name),
                });
            }
        }
        // A published name is not yet a value the process accepts, and it is
        // not a value the selected overlay reads either: the overlay writes
        // its own literal into the service environment, which wins over
        // `marula.env`. Refusing says so before anything is written.
        for name in selection.overrides.keys() {
            if crate::install::plan::overlay_pinned(profile.name).contains(&name.as_str()) {
                return Err(PlanError::OverlayPinned {
                    profile: profile.name.to_string(),
                    name: name.clone(),
                });
            }
        }
        // A published name is not yet a value the process accepts: the levers
        // with a closed vocabulary are checked against it, because a value
        // outside the set is one the process ignores or falls back from. The
        // typed kinds are checked too: a lever whose kind is integer is parsed
        // here, so a non-number or a port outside Compose's range is refused
        // before any file is written.
        for (name, value) in &selection.overrides {
            crate::install::plan::check_closed_value(&self.descriptor, name, value)?;
            crate::install::plan::check_value_kind(&self.descriptor, name, value)?;
        }
        // A URL override the selected overlay replaces does not reach the
        // service either: the overlay writes the container's own connection
        // string, and the value in `marula.env` would be inert.
        for name in selection.overrides.keys() {
            crate::install::plan::check_overlay_reads_url(profile.name, name)?;
        }
        // A profile whose overlay is absent is refused before a single write:
        // dropping the missing `-f` would start the base configuration and
        // report a shape the plan did not reach.
        self.ensure_required_files(profile)?;

        let env_path = selection.dir.join("marula.env");
        // What this directory already is. A record this build cannot read is a
        // refusal: planning over it would write a second shape's files into an
        // install nobody can name. A caller that already read the install passes
        // that snapshot in, so the profile it selected and the profile this plan
        // carries cannot come from two different records.
        let baseline = self
            .baseline
            .clone()
            .unwrap_or_else(|| record::baseline(&selection.dir, self.descriptor.core_version));
        if let Some(reason) = &baseline.refusal {
            return Err(PlanError::InstallRefused(reason.clone()));
        }
        // Reuse what an earlier apply wrote. Rotating a signing key or the
        // database password on a re-run would be a different, worse operation
        // than the one the operator asked for. The baseline read validated the
        // file, so this is the same snapshot the refusal decision used.
        let existing = baseline.env.clone();
        // A mirror is a deliberate operator choice. Carry it across a re-apply
        // from the env file, so a second plan does not drop the operator back to
        // the public registry. An explicit --set wins.
        let selection = {
            let mut selection = selection.clone();
            for (variable, _) in crate::install::plan::optional_image_vars() {
                if selection.overrides.contains_key(*variable) {
                    continue;
                }
                if let Some(value) = existing.get(*variable) {
                    selection
                        .overrides
                        .insert((*variable).to_string(), value.clone());
                }
            }
            selection
        };
        // A volume from an earlier install already holds the owner password, and
        // Postgres never resets it. Writing a second one produces an install
        // whose API is healthy and whose migrate step fails authentication —
        // the shape of failure that cost W60-6 a full day. Refuse before
        // anything is written, and name the volume and the way out.
        let generates_password = selection
            .overrides
            .get("POSTGRES_PASSWORD")
            .map(|value| value.trim().is_empty())
            .unwrap_or_else(|| {
                existing
                    .get("POSTGRES_PASSWORD")
                    .map(|value| value.trim().is_empty())
                    .unwrap_or(true)
            });
        let volume = crate::install::plan::postgres_volume();
        if selection.probe_volumes
            && crate::install::plan::volume_conflicts(
                generates_password,
                crate::install::plan::volume_present(&volume),
            )
        {
            return Err(PlanError::VolumeHoldsAnotherPassword { volume });
        }
        let resolved =
            crate::install::plan::resolve_required(&self.descriptor, &selection, &existing);
        // What the install already holds, minus what this run overrides. A
        // deliberate shape change rebuilds the old shape's tuned values from the
        // new profile instead of carrying a topology's settings into another.
        let carried = crate::install::plan::carry_existing(
            &self.descriptor,
            profile,
            baseline.profile.as_deref(),
            &selection.overrides,
            &existing,
        );
        let mut selection = selection.clone();
        selection.installed_profile = baseline.profile.clone();
        selection.carried = carried.values.clone();
        // The compose file's two transport-TLS values, resolved against the
        // same carried set the env file will write. This is what decides
        // whether the plan mints a CA, so the step and the file agree.
        let compose_state = crate::install::plan::ComposeState::resolve(
            profile.name,
            &selection.dir,
            &selection.overrides,
            &selection.carried,
        );
        // Compose reads this file unquoted: a `$` would interpolate and ` #`
        // would start a comment, so either would point the server at a
        // different path from the one the plan mints into. Refuse before any
        // write rather than add a quoting dialect every reader would need.
        for (name, value) in &compose_state.values {
            if !crate::install::plan::env_value_is_literal(value) {
                return Err(PlanError::UnrepresentableEnvValue {
                    name: (*name).to_string(),
                    value: value.clone(),
                });
            }
        }
        let mut notes = Vec::new();
        if let Some(missing) = &floor_waiver {
            notes.push(format!(
                "host floors waived by --allow-unfit: {}",
                missing.join("; ")
            ));
        }
        if !carried.dropped.is_empty() {
            notes.push(format!(
                "the shape changes from {} to {}; these shape-tuned values are rebuilt from the new profile: {}",
                baseline.profile.as_deref().unwrap_or("the installed shape"),
                profile.name,
                carried.dropped.join(", ")
            ));
        }
        if carried.pooler_cache_defaulted {
            notes.push(
                "the pooled database URL overrides had no MARULA_DB_STATEMENT_CACHE; wrote 0 to keep the transaction-pooler-safe default (64 is for unpooled installs)"
                    .to_string(),
            );
        }
        if !carried.unknown.is_empty() {
            notes.push(format!(
                "kept from the previous install; this build's catalogue does not describe these \
                 names: {}",
                carried.unknown.join(", ")
            ));
        }
        // A URL that names `pgbouncer:6432` names the compose service, so a
        // pooled install includes the pooler in this plan. Without it the
        // services are recreated against a host that is not running, and the
        // failure arrives as a health-check timeout several steps later.
        let mut effective =
            crate::install::plan::effective_env(&self.descriptor, profile, &selection);
        for (name, value) in &resolved {
            effective.insert(name.clone(), value.clone());
        }
        crate::install::plan::expand(&mut effective);
        let pooled_urls: Vec<&str> = ["MARULA_APP_DATABASE_URL", "MARULA_WORKER_APP_DATABASE_URL"]
            .into_iter()
            .filter(|name| {
                effective
                    .get(*name)
                    .is_some_and(|url| is_bundled_pooler(url))
            })
            .collect();
        let pooled = profile.name == "split" && !pooled_urls.is_empty();
        if !pooled && !pooled_urls.is_empty() {
            // The all-in-one and demo overlays set the database URLs on the
            // service itself, and a service value beats the env file. Starting
            // the pooler there would be a container nothing dials. Say what the
            // operator can do about it, not only what is happening.
            notes.push(format!(
                "{} points at pgbouncer:6432, but the {} overlay sets its own database URLs, \
                 so the bundled pooler is not started and this value is not dialed. Use the \
                 split shape if you need the pooler, or set the URL to the direct Postgres \
                 address this shape dials.",
                pooled_urls.join(" and "),
                profile.name
            ));
        }
        if compose_state.postgres_tls
            || compose_state.redis_tls
            || compose_state.s3_tls
            || compose_state.http_tls
            || compose_state.tls_dir.exists()
        {
            let tls_status = core_tls::lifecycle::status(&compose_state.tls_dir);
            if tls_status.ca.present || tls_status.leaves.iter().any(|leaf| leaf.present) {
                if !tls_status.ok {
                    notes.push(format!(
                        "failure: transport TLS check failed: {}; run `{}`",
                        tls_status
                            .problems
                            .first()
                            .cloned()
                            .unwrap_or_else(|| "certificate directory is not usable".to_string()),
                        tls_status.fix_command
                    ));
                } else if tls_status.has_warnings {
                    notes.push(format!(
                        "warning: transport TLS: {}; run `{}`",
                        tls_status.problems.first().cloned().unwrap_or_else(|| {
                            "a certificate is inside the renewal window".to_string()
                        }),
                        tls_status.fix_command
                    ));
                }
                if tls_status.ca.present
                    && tls_status.ca.key_matches_cert
                    && !tls_status.ca.expired
                    && tls_status.needs_renewal(core_tls::cert::DEFAULT_RENEW_WITHIN_DAYS)
                {
                    notes.push(format!(
                        "the update renews the transport TLS leaves: {}",
                        tls_status
                            .renewal_reasons(core_tls::cert::DEFAULT_RENEW_WITHIN_DAYS)
                            .join("; ")
                    ));
                }
            }
        }
        let mut steps = tls_steps(
            &compose_state,
            &selection.dir,
            &TlsApply {
                env_file: env_path.clone(),
                compose_file: self.compose_file.clone(),
                project: self.project.clone(),
                apply_now: env_path.is_file() && tls_switches_on(&existing),
            },
        );
        steps.push(Step {
            kind: StepKind::WriteFile {
                path: env_path.clone(),
                contents: render_env(
                    &self.descriptor,
                    profile,
                    &selection,
                    &resolved,
                    &compose_state,
                ),
            },
            reason: "the environment every service reads: the profile's presets, your overrides, and the four values the process refuses to boot without".to_string(),
            source: format!("profiles.{}.sets, params.*", profile.name),
        });
        // Two decisions that are not environment: what Docker does with an exit,
        // and where the application images come from. Both are written as
        // generated overrides beside the env file, so the plan says what it did
        // and a person can read the file it added.
        let restart_path = selection.dir.join("marula.restart.yml");
        // The pooler is part of a pooled stack, so the operator's restart policy
        // applies to it too. `pooler-auth` is a one-shot and never gets one.
        let mut restarted = long_running(profile, compose_state.http_tls);
        if pooled && !restarted.contains(&"pgbouncer") {
            restarted.push("pgbouncer");
        }
        steps.push(Step {
            kind: StepKind::WriteFile {
                path: restart_path.clone(),
                contents: restart_override(&restarted, selection.restart),
            },
            reason: "sets what the long-running services do after an exit; a one-shot is never given a policy"
                .to_string(),
            source: "profiles.*.services".to_string(),
        });

        let mut overrides = vec![restart_path];
        if selection.images == ImageSource::Registry {
            // `demo-seed` has a `build:` and no published image, so a registry
            // install of the demo shape would still compile it from a directory
            // that carries no sources. Refusing here beats failing in a build.
            if profile.name == super::plan::DEMO_PROFILE {
                return Err(PlanError::DemoNeedsSources);
            }
            let base = selection
                .image_base
                .clone()
                .filter(|base| !base.trim().is_empty())
                .ok_or(PlanError::ImageBaseMissing)?;
            let images_path = selection.dir.join("marula.images.yml");
            steps.push(Step {
                kind: StepKind::WriteFile {
                    path: images_path.clone(),
                    contents: images_override(&base, &app_services(profile), &selection.image_digests)?,
                },
                reason: "pins the application images to the release's digests and stops Compose from building them"
                    .to_string(),
                source: "the signed release manifest".to_string(),
            });
            overrides.push(images_path);
        }

        // A split install still runs `worker` under the same Compose project.
        // The all-in-one overlay replaces it with loops inside core-api, and
        // `up` does not stop a service the new file set no longer names, so the
        // old worker would keep port 8082 and the plan would report a shape it
        // did not reach. Stopping it first is the difference between a shape
        // change and two processes fighting for one port.
        let leaves_split_worker = profile.name == "all-in-one"
            && baseline.source.is_some()
            && selection.installed_profile.as_deref() != Some("all-in-one");
        if leaves_split_worker {
            let mut args = self.compose_prefix(&env_path, profile, pooled);
            args.extend(["stop".to_string(), "worker".to_string()]);
            steps.push(Step {
                kind: StepKind::Run {
                    program: "docker".to_string(),
                    args,
                },
                reason: "stops the split worker the all-in-one shape replaces, so it cannot keep port 8082"
                    .to_string(),
                source: "profiles.all-in-one.services".to_string(),
            });
        }

        // The reverse shape change has the same port problem. The all-in-one
        // API publishes 8082 for the embedded worker loops, and the split worker
        // binds it too. `up` does not stop the container the new file set no
        // longer starts, and Compose does not order `worker` after it, so the
        // old API must be stopped before the new services start.
        let leaves_all_in_one = baseline.source.is_some()
            && selection.installed_profile.as_deref() == Some("all-in-one")
            && profile.name != "all-in-one";
        if leaves_all_in_one {
            let mut args = self.compose_prefix(&env_path, profile, pooled);
            args.extend(["stop".to_string(), "core-api".to_string()]);
            steps.push(Step {
                kind: StepKind::Run {
                    program: "docker".to_string(),
                    args,
                },
                reason: "stops the all-in-one API, which still publishes port 8082, before the split worker starts"
                    .to_string(),
                source: "deploy/docker-compose.all-in-one.yml".to_string(),
            });
        }

        // `pooler-auth` re-renders the auth file and `pooler-config` rewrites
        // the ini, but a running PgBouncer keeps both as it loaded them at
        // start. The repository's rotation procedure (`deploy/README.md`) is
        // render, then an explicit restart, and both happen *before* the
        // start: a healthcheck that dials the pooler with the new password or
        // the new TLS posture would otherwise wait on a pooler that still holds
        // the old one, and the start would fail before the restart ran.
        //
        // The fingerprint covers what those two one-shots write: the
        // credentials and the transport-TLS switch (whose value is in the
        // generated ini). It is what makes a failed restart retryable: it is
        // written only after the restart step succeeds, so an apply that dies at
        // the restart leaves the old fingerprint behind and the next plan still
        // sees work to do. An ordinary re-apply matches the fingerprint and adds
        // no step.
        let credential_fingerprint = pooler_fingerprint_of(
            effective
                .get("POSTGRES_PASSWORD")
                .map(String::as_str)
                .unwrap_or(""),
            effective
                .get("MARULA_APP_PASSWORD")
                .map(String::as_str)
                .unwrap_or(""),
            compose_state.postgres_tls,
            compose_state
                .values
                .get(crate::install::plan::POSTGRES_TLS_PARAMS_NAME)
                .map(String::as_str)
                .unwrap_or(""),
        );
        let marker_path = selection.dir.join(super::POOLER_MARKER);
        let recorded_fingerprint = std::fs::read_to_string(&marker_path)
            .ok()
            .map(|text| text.trim().to_string())
            .filter(|text| !text.is_empty());
        let existing_install =
            baseline.source.is_some() || existing.values().any(|value| !value.trim().is_empty());
        let reload_pooler = pooled
            && existing_install
            && recorded_fingerprint.as_deref() != Some(credential_fingerprint.as_str());
        if reload_pooler {
            steps.push(self.tls_copy_step_at(&env_path, profile, pooled));
            steps.push(self.pooler_config_step_at(&env_path, profile, pooled));
            steps.push(self.pooler_auth_step_at(&env_path, profile, pooled));
            steps.push(self.pooler_restart_step_at(&env_path, profile, pooled));
        }

        let mut args = self.compose_prefix(&env_path, profile, pooled);
        for overlay in &overrides {
            args.push("-f".to_string());
            args.push(overlay.display().to_string());
        }
        args.extend(["up".to_string(), "-d".to_string(), "--wait".to_string()]);
        args.extend(self.service_list(profile, pooled, compose_state.http_tls));
        steps.push(Step {
            kind: StepKind::Run {
                program: "docker".to_string(),
                args,
            },
            reason: "starts the profile's services and returns only when their healthchecks pass"
                .to_string(),
            source: format!("profiles.{}.services", profile.name),
        });

        // The marker is written after the restart and the start, so it names
        // the credentials the pooler loaded, not the ones a plan intended.
        if pooled {
            steps.push(Step {
                kind: StepKind::WriteFile {
                    path: marker_path,
                    contents: format!("{credential_fingerprint}\n"),
                },
                reason: "records the credentials and transport TLS PgBouncer has loaded, so a failed restart is retried and an ordinary re-apply is not"
                    .to_string(),
                source: "the pooler's rendered auth file".to_string(),
            });
        }

        // A demo is not a demo until it has something to show, and the seed
        // needs the owner connection the migrate one-shot already holds. It runs
        // in that container rather than from the host, because the stack does
        // not publish Postgres and should not start doing so for this.
        //
        // `MARULA_DEV_TOOLS=1` is passed to this one container and to nothing
        // else: the long-running services never see it, so the dev router stays
        // unmounted and the secret fallbacks stay off. The flag here exists only
        // because the seeder refuses to run without it.
        // No seed step: the demo overlay's `demo-seed` service runs before
        // core-api and is a dependency of it, so `up` seeds and the plan cannot
        // get the order wrong. A second seed path here would be a second answer
        // to "what is in this demo".

        // The record is the last write, after `up` has returned healthy. A
        // failed apply therefore never leaves a record claiming an install that
        // does not exist. It hashes the files this plan wrote; the record itself
        // is not in the set, because it is being written now.
        let mut record = record::InstallRecord::new(
            &selection.dir,
            profile.name,
            self.name(),
            self.version
                .as_deref()
                .unwrap_or(self.descriptor.core_version),
            selection.images,
            selection.restart,
            &self.compose_file,
            record::owned_files(&selection.dir, &steps),
        );
        // The project this plan starts is the one the next repair has to read.
        record.compose_project = self.project.clone();
        if selection.images == ImageSource::Registry {
            record.image_base = selection.image_base.clone();
            record.image_digests = selection.image_digests.clone();
        }
        let contents = record
            .to_json()
            .map_err(|error| PlanError::Record(error.to_string()))?;
        steps.push(Step {
            kind: StepKind::WriteFile {
                path: selection.dir.join(record::FILE_NAME),
                contents,
            },
            reason: "records the profile, version and files this install owns, so repair and removal do not have to guess"
                .to_string(),
            source: "the plan that ran".to_string(),
        });

        // A value this build's catalogue does not describe cannot be classified
        // as secret or not, and it was written to `marula.env` by an operator
        // who may have put a token there. Mask it by name in every rendering
        // rather than print it because the descriptor never heard of it.
        let mut hidden = secret_names(&self.descriptor);
        hidden.extend(carried.unknown.iter().cloned());
        // A database URL carries its own password in the userinfo, and a
        // hand-set URL may use a different one from the password line. Mask the
        // whole value in both renderers rather than rely on the value set
        // matching it.
        hidden.extend([
            "MARULA_APP_DATABASE_URL".to_string(),
            "MARULA_WORKER_APP_DATABASE_URL".to_string(),
            "MARULA_LISTEN_DATABASE_URL".to_string(),
            "DATABASE_URL".to_string(),
        ]);
        hidden.sort();
        hidden.dedup();

        Ok(Plan {
            target: self.name(),
            profile: profile.name.to_string(),
            facts: host.clone(),
            steps,
            manual: manual_items(profile),
            notes,
            secret_names: hidden,
            dropped: carried.dropped.clone(),
        })
    }

    fn apply(&self, plan: &Plan) -> Applied {
        let mut done = Vec::new();
        for step in &plan.steps {
            match &step.kind {
                StepKind::WriteFile { path, contents } => {
                    if let Err(error) = write_file(path, contents) {
                        return Applied {
                            done,
                            failed: Some(format!("write {}: {error}", path.display())),
                            manual: plan.manual.clone(),
                        };
                    }
                    done.push(format!("wrote {}", path.display()));
                }
                StepKind::CreateDir { path, mode } => {
                    if let Err(error) = create_dir_with_mode(path, *mode) {
                        return Applied {
                            done,
                            failed: Some(format!("create {}: {error}", path.display())),
                            manual: plan.manual.clone(),
                        };
                    }
                    done.push(format!("created {}", path.display()));
                }
                StepKind::Run { program, args } => {
                    let (args, output) = run_step(program, args);
                    match output {
                        Ok(output) if output.status.success() => {
                            done.push(format!("{program} {}", args.join(" ")));
                        }
                        Ok(output) => {
                            let tail = failure_tail(&String::from_utf8_lossy(&output.stderr));
                            return Applied {
                                done,
                                failed: Some(format!(
                                    "{program} {} exited {}: {tail}",
                                    args.join(" "),
                                    output.status
                                )),
                                manual: plan.manual.clone(),
                            };
                        }
                        Err(error) => {
                            return Applied {
                                done,
                                failed: Some(format!("could not run {program}: {error}")),
                                manual: plan.manual.clone(),
                            };
                        }
                    }
                }
            }
        }
        Applied {
            done,
            failed: None,
            manual: plan.manual.clone(),
        }
    }

    fn status(&self) -> Status {
        let mut args: Vec<String> = vec!["compose".to_string()];
        // The same project every other Compose call names, so a doctor reading
        // describes this install rather than an inherited project's containers.
        args.extend(["--project-name".to_string(), self.project.clone()]);
        if let Some(env_file) = &self.env_file {
            args.push("--env-file".to_string());
            args.push(env_file.display().to_string());
        }
        args.push("-f".to_string());
        args.push(self.compose_file.display().to_string());
        args.push("ps".to_string());
        args.push("--format".to_string());
        args.push("{{.Service}} {{.State}}".to_string());
        let mut command = Command::new("docker");
        scrub_environment(&mut command);
        let output = command.args(&args).output();
        match output {
            Ok(output) if output.status.success() => Status {
                target: self.name(),
                // `ps` is asked for `{{.Service}} {{.State}}`, one line per
                // container. The state is the readiness question the doctor
                // asks; the name is what the expected-service comparison and
                // both hosts need. Keeping the whole line here made a healthy
                // install read as `needs repair` in `marula status`.
                services: running_services(&String::from_utf8_lossy(&output.stdout)),
                error: None,
            },
            Ok(output) => Status {
                target: self.name(),
                services: Vec::new(),
                error: Some(format!("docker compose ps exited {}", output.status)),
            },
            Err(error) => Status {
                target: self.name(),
                services: Vec::new(),
                error: Some(format!("could not run docker: {error}")),
            },
        }
    }
}

/// The service names in `docker compose ps` output.
///
/// The format is `{{.Service}} {{.State}}`. Both hosts and the expected-service
/// comparison want the name, but only a container in state `running` counts as
/// up: Docker keeps `Running=true` for a paused container, and `compose ps`
/// lists it, so an unfiltered name would let `health()` call a paused stack
/// healthy.
fn running_services(stdout: &str) -> Vec<String> {
    stdout
        .lines()
        .filter_map(|line| {
            let mut fields = line.split_whitespace();
            let service = fields.next()?;
            let state = fields.next()?;
            (state == "running").then(|| service.to_string())
        })
        .collect()
}

/// Every name whose value is a credential: the descriptor's secrets and the
/// values the process refuses to boot without, plus the four infrastructure
/// values the compose file requires.
/// The services that stay up. A one-shot (`migrate`, `app-role-password`) is
/// excluded on purpose: restarting it repeats work, or fails forever.
fn long_running(profile: &Profile, http_tls: bool) -> Vec<&'static str> {
    let mut names: Vec<&'static str> = vec!["core-api"];
    if profile
        .services
        .iter()
        .any(|service| service.name == "worker")
    {
        names.push("worker");
    }
    names.push("web");
    if profile
        .services
        .iter()
        .any(|service| service.role == "pooler")
    {
        names.push("pgbouncer");
    }
    if http_tls {
        names.push("http-proxy");
    }
    names
}

/// The services built from this repository: the ones a registry install pins.
/// Whether a database URL names the bundled PgBouncer, not a host that happens
/// to contain the same text.
///
/// `external-pgbouncer:6432` is a different server; starting this stack's
/// pooler for it would be a container nothing dials. The host must be exactly
/// `pgbouncer` and the port exactly `6432`, which is the service and port the
/// shipped compose file declares.
fn is_bundled_pooler(value: &str) -> bool {
    let Some(scheme_end) = value.find("://").map(|index| index + 3) else {
        return false;
    };
    let rest = &value[scheme_end..];
    let authority = rest.split(['/', '?', '#']).next().unwrap_or(rest);
    // The password may contain an `@`, so the last one separates the userinfo.
    let host_port = authority.rsplit('@').next().unwrap_or(authority);
    let Some((host, port)) = host_port.rsplit_once(':') else {
        return false;
    };
    host.eq_ignore_ascii_case("pgbouncer") && port == "6432"
}

/// Whether the install's env turns the internal HTTP seam TLS on. An absent
/// switch reads as off here, matching the compose default and an older install.
pub(crate) fn http_tls_enabled(env: &BTreeMap<String, String>) -> bool {
    env.get("MARULA_HTTP_TLS").is_some_and(|value| {
        matches!(
            value.trim().to_ascii_lowercase().as_str(),
            "on" | "1" | "true" | "yes"
        )
    })
}

/// Whether a set of values names this stack's own pooler.
///
/// The install plan, the repair path and the uninstall all have to agree on
/// this: the pooler pair is a Compose profile, so a verb that does not pass
/// `--profile pooler` addresses a stack with no pooler in it — and a `down`
/// that skips it leaves the containers and the network they hold behind.
pub(crate) fn env_dials_bundled_pooler(env: &BTreeMap<String, String>) -> bool {
    ["MARULA_APP_DATABASE_URL", "MARULA_WORKER_APP_DATABASE_URL"]
        .into_iter()
        .any(|name| env.get(name).is_some_and(|url| is_bundled_pooler(url)))
}

/// Whether the env file in `dir` dials the bundled pooler.
///
/// A file that cannot be read answers `false`: Compose will refuse the same
/// bytes, and the teardown reports that failure rather than guessing a shape.
pub(crate) fn env_file_dials_bundled_pooler(dir: &Path) -> bool {
    match crate::install::record::read_existing_env(dir) {
        Ok(mut env) => {
            crate::install::plan::expand(&mut env);
            env_dials_bundled_pooler(&env)
        }
        Err(_) => false,
    }
}

/// The application images a shape starts, by service name.
///
/// Public because the update path checks that a release bundle pins every one of
/// them before it plans, the same list the registry override writes.
#[must_use]
pub fn app_services(profile: &Profile) -> Vec<&'static str> {
    let mut names: Vec<&'static str> = vec!["core-api"];
    if profile
        .services
        .iter()
        .any(|service| service.name == "worker")
    {
        names.push("worker");
    }
    // `migrate` runs once and exits, so it is not in the profile's service list.
    // It is still built from this repository's Dockerfile, so leaving it out of
    // the override left a registry install compiling that one image on the
    // target — which fails outright on a release bundle, because the sources are
    // not in it. Every image the release publishes gets pinned here.
    names.push("migrate");
    names.push("web");
    names
}

fn restart_override(services: &[&str], policy: RestartPolicy) -> String {
    let mut out = String::from(
        "# Generated by marula install: what the long-running services do after an exit.\n\
         # A one-shot (migrate, app-role-password) is never given one. This file is\n\
         # rewritten on every apply, so edit the install's decision, not this.\n\
         services:\n",
    );
    for service in services {
        out.push_str(&format!(
            "  {service}:\n    restart: {}\n",
            policy.as_compose()
        ));
    }
    out
}

/// Pins each application image to the release's digest and removes the build.
///
/// `build: !reset null` is the only way an override removes a `build:` from the
/// base file; without it Compose builds the service and ignores the image. The
/// `!reset` tag needs Compose 2.24 or newer, which the doctor's version check
/// already requires.
fn images_override(
    base: &str,
    services: &[&str],
    digests: &BTreeMap<String, String>,
) -> Result<String, PlanError> {
    let mut out = String::from(
        "# Generated by marula install: the release's application images, pinned by\n\
         # digest. A tag can be moved; a digest is what the release signed.\n\
         services:\n",
    );
    for service in services {
        let digest = digests
            .get(*service)
            .ok_or_else(|| PlanError::ImageDigestMissing {
                service: (*service).to_string(),
            })?;
        let repository = format!("{}-{}", base.trim_end_matches('/'), service);
        out.push_str(&format!(
            "  {service}:\n    image: {repository}@{digest}\n    pull_policy: always\n    build: !reset null\n"
        ));
    }
    Ok(out)
}

pub(crate) fn secret_names(descriptor: &DeployDescriptor) -> Vec<String> {
    let mut names: Vec<String> = descriptor
        .params
        .iter()
        .filter(|param| param.secret || param.required)
        .map(|param| param.name.to_string())
        .collect();
    names.extend(
        crate::install::plan::infra_requirements()
            .iter()
            .map(|(name, _, _)| (*name).to_string()),
    );
    names
}

/// Creates a directory owned by the installing user with the requested mode.
/// `0700` is for private TLS material; `0755` is for the redacted status
/// snapshot mount source that the API container must search.
fn create_dir_with_mode(path: &Path, mode: u32) -> std::io::Result<()> {
    std::fs::create_dir_all(path)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        std::fs::set_permissions(path, std::fs::Permissions::from_mode(mode))?;
    }
    #[cfg(not(unix))]
    let _ = mode;
    Ok(())
}

pub(crate) fn write_file(path: &Path, contents: &str) -> std::io::Result<()> {
    write_bytes(path, contents.as_bytes())
}

/// The same atomic, owner-only write, for bytes that are already bytes.
///
/// A backup copy holds the file's secrets, so it needs the mode and the
/// all-or-nothing rename just as much as the live file does.
pub(crate) fn write_bytes(path: &Path, contents: &[u8]) -> std::io::Result<()> {
    let parent = path.parent().unwrap_or_else(|| Path::new("."));
    std::fs::create_dir_all(parent)?;
    // `marula.env` holds the eight secrets, and a stock umask would leave a new
    // one at 0644. The bytes are written to an owner-only temporary file in the
    // same directory and renamed over the target only after the whole write
    // succeeds. A crash mid-write therefore leaves the previous file intact
    // instead of a truncated one, and a new file is never briefly readable by
    // another user of this host.
    let name = path
        .file_name()
        .and_then(|name| name.to_str())
        .unwrap_or("marula");
    let temporary = parent.join(format!(".{name}.{}.tmp", std::process::id()));
    let _ = std::fs::remove_file(&temporary);

    #[cfg(unix)]
    let mut file = {
        use std::os::unix::fs::OpenOptionsExt;
        std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(&temporary)?
    };
    #[cfg(not(unix))]
    let mut file = std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&temporary)?;

    let written = (|| {
        use std::io::Write as _;
        file.write_all(contents)?;
        file.sync_all()
    })();
    drop(file);
    if let Err(error) = written {
        let _ = std::fs::remove_file(&temporary);
        return Err(error);
    }
    if let Err(error) = std::fs::rename(&temporary, path) {
        let _ = std::fs::remove_file(&temporary);
        return Err(error);
    }
    Ok(())
}

/// What the installer deliberately leaves to a person, named rather than
/// implied (W60-3 renders the same list).
impl ComposeTarget {
    /// The `docker compose` command that seeds or reseeds the demo org.
    ///
    /// Public because `marula demo reset` runs exactly this, and a second copy
    /// of the overlay rules is how the terminal and the installer drift apart.
    /// The dev-tools flag goes to this one container: the long-running services
    /// never see it, so the dev router stays unmounted and the secret fallbacks
    /// stay off while the seeder still refuses to run without it.
    #[must_use]
    pub fn demo_seed_args(
        &self,
        env_path: &std::path::Path,
        profile: &Profile,
        overrides: &[std::path::PathBuf],
    ) -> Vec<String> {
        let mut seed = self.compose_prefix(env_path, profile, false);
        for overlay in overrides {
            seed.push("-f".to_string());
            seed.push(overlay.display().to_string());
        }
        // `run` replaces the service's command, so the command is spelled out:
        // the seeder, forced. The service already carries the owner connection,
        // the dev flag and the object volume that the seeder needs.
        seed.extend([
            "run".to_string(),
            "--rm".to_string(),
            "demo-seed".to_string(),
            "seed-demo".to_string(),
            "--force".to_string(),
        ]);
        seed
    }

    /// `docker compose` with the env file, the base file and the profile's own
    /// overlays. Shared by the `up` step and the demo seed so the two cannot
    /// disagree about which files define this install.
    fn compose_prefix(
        &self,
        env_path: &std::path::Path,
        profile: &Profile,
        pooled: bool,
    ) -> Vec<String> {
        let mut args = vec!["compose".to_string()];
        // An inherited COMPOSE_PROJECT_NAME outranks the file's `name:`, so the
        // project is passed explicitly: a probe or a start must address this
        // install's containers and volumes, not whichever project the shell
        // exports.
        args.extend(["--project-name".to_string(), self.project.clone()]);
        // The demo overlay puts `demo-seed` and its other one-shots behind a
        // compose profile, so the flag is part of running it, not a preference.
        if profile.name == crate::install::plan::DEMO_PROFILE {
            args.extend(["--profile".to_string(), "demo".to_string()]);
        }
        // A pooled install names `pgbouncer:6432` in its application URLs, so
        // the pooler is part of the stack, not an optional extra. Starting it
        // here is what keeps an upgrade from recreating the services against a
        // host that is not running.
        if pooled {
            args.extend(["--profile".to_string(), "pooler".to_string()]);
        }
        args.extend([
            "--env-file".to_string(),
            env_path.display().to_string(),
            "-f".to_string(),
            self.compose_file.display().to_string(),
        ]);
        // Every file the profile needs is passed, whether or not it is on disk
        // right now: the plan refused without it, and dropping one that vanished
        // in between would run a different configuration. Compose fails on a
        // missing file, which is the honest answer.
        for overlay in self.overlays(profile) {
            args.push("-f".to_string());
            args.push(overlay.display().to_string());
        }
        args
    }
}

/// Where the rotation and schedule commands point compose.
pub(crate) struct TlsApply {
    pub env_file: PathBuf,
    pub compose_file: PathBuf,
    pub project: String,
    /// Apply through compose only when the running install already serves TLS
    /// and its env file exists; a fresh or plaintext install lets `up` load the
    /// new leaves instead of restarting a plaintext server.
    pub apply_now: bool,
}

/// Whether any transport TLS switch in an env map is on.
pub(crate) fn tls_switches_on(env: &BTreeMap<String, String>) -> bool {
    [
        "MARULA_POSTGRES_SSL",
        "MARULA_REDIS_SSL",
        "MARULA_S3_SSL",
        "MARULA_HTTP_TLS",
    ]
    .iter()
    .any(|name| {
        env.get(*name).is_some_and(|value| {
            !matches!(
                value.trim().to_ascii_lowercase().as_str(),
                "off" | "0" | "false" | "no"
            )
        })
    })
}

/// Resolve the `marula` CLI that accepts `tls` subcommands. The desktop
/// installer binary is not the CLI; use the `marula` binary the install
/// exposes (or on PATH) instead.
fn cli_executable() -> String {
    if let Ok(exe) = std::env::current_exe() {
        if exe.file_name().and_then(|name| name.to_str()) == Some("marula") {
            return exe.display().to_string();
        }
        let sibling = exe.with_file_name("marula");
        if sibling.is_file() {
            return std::fs::canonicalize(&sibling)
                .unwrap_or(sibling)
                .display()
                .to_string();
        }
    }
    if let Some(path) = std::env::var_os("PATH") {
        for dir in std::env::split_paths(&path) {
            let candidate = dir.join("marula");
            if candidate.is_file() {
                return std::fs::canonicalize(&candidate)
                    .unwrap_or(candidate)
                    .display()
                    .to_string();
            }
        }
    }
    "marula".to_string()
}

fn shell_quote(value: &str) -> String {
    format!("'{}'", value.replace('\'', "'\\''"))
}

fn user_lingering_enabled() -> bool {
    let Ok(user) = std::env::var("USER").or_else(|_| std::env::var("LOGNAME")) else {
        return false;
    };
    Command::new("loginctl")
        .args(["show-user", &user, "--property=Linger", "--value"])
        .output()
        .is_ok_and(|output| {
            output.status.success() && String::from_utf8_lossy(&output.stdout).trim() == "yes"
        })
}

fn linux_user_systemd_available() -> bool {
    if !cfg!(target_os = "linux") {
        return false;
    }
    // A user manager that answers now can still exit at logout. The timer only
    // survives unattended when lingering is already enabled; the installer
    // does not enable it on the operator's behalf and selects cron instead.
    let manager = Command::new("systemctl")
        .args(["--user", "show-environment"])
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .status()
        .is_ok_and(|status| status.success());
    manager && user_lingering_enabled()
}

fn crontab_available() -> bool {
    Command::new("crontab")
        .arg("-l")
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .output()
        .is_ok()
}

fn systemd_user_unit_enabled(unit: &str) -> bool {
    Command::new("systemctl")
        .args(["--user", "is-enabled", unit])
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .status()
        .is_ok_and(|status| status.success())
}

fn systemd_user_unit_registered(unit: &str) -> bool {
    Command::new("systemctl")
        .args(["--user", "show", unit, "--property=LoadState", "--value"])
        .output()
        .is_ok_and(|output| {
            output.status.success()
                && !matches!(
                    String::from_utf8_lossy(&output.stdout).trim(),
                    "" | "not-found"
                )
        })
}

fn crontab_contains(script: &Path) -> bool {
    let needle = script.display().to_string();
    Command::new("crontab")
        .arg("-l")
        .output()
        .is_ok_and(|output| {
            output.status.success()
                && String::from_utf8_lossy(&output.stdout)
                    .lines()
                    .any(|line| line.contains(&needle))
        })
}

/// The renewal runner files owned by one install directory.
///
/// Script and cron file live inside the install directory so they are already
/// installation-scoped. Systemd user units share one manager across every
/// install under the same Unix user, so their names carry a short key derived
/// from the absolute install directory.
struct TlsSchedulerPaths {
    install_dir: PathBuf,
    script: PathBuf,
    service: PathBuf,
    timer: PathBuf,
    cron: PathBuf,
    timer_unit: String,
}

fn tls_scheduler_paths(install_dir: &Path) -> TlsSchedulerPaths {
    let install_dir = crate::install::record::absolute_dir(install_dir);
    let key = crate::install::record::sha256_hex(install_dir.display().to_string().as_bytes());
    let key: String = key.chars().take(8).collect();
    let script = install_dir.join("marula-tls-renew.sh");
    let service = install_dir.join(format!("marula-tls-renew-{key}.service"));
    let timer = install_dir.join(format!("marula-tls-renew-{key}.timer"));
    let timer_unit = timer
        .file_name()
        .and_then(|name| name.to_str())
        .unwrap_or("marula-tls-renew.timer")
        .to_string();
    let cron = install_dir.join("marula-tls-renew.cron");
    TlsSchedulerPaths {
        install_dir,
        script,
        service,
        timer,
        cron,
        timer_unit,
    }
}

/// The command that removes only this install's cron line on rollback.
fn cron_install_command(paths: &TlsSchedulerPaths) -> String {
    let script = shell_quote(&paths.script.display().to_string());
    let cron = shell_quote(&paths.cron.display().to_string());
    format!(
        "status=0; tmp=$(mktemp); old=$(mktemp); if crontab -l >\"$tmp\" 2>/dev/null; then awk -v script={script} 'index($0, script) == 0' \"$tmp\" >\"$old\"; else : >\"$old\"; fi; cat \"$old\" {cron} | crontab - || status=$?; rm -f \"$tmp\" \"$old\"; exit \"$status\""
    )
}

/// Rollback steps for a scheduler registration the plan would create, when it
/// was not already registered before the plan. Empty when the plan installs no
/// registration or the registration already existed.
pub(crate) fn tls_scheduler_undo_for(
    install_dir: &Path,
    steps: &[Step],
) -> Vec<(String, Vec<String>)> {
    let paths = tls_scheduler_paths(install_dir);
    let installs_systemd = steps.iter().any(|step| {
        matches!(
            &step.kind,
            StepKind::Run { program, args }
                if program == "systemctl" && args.iter().any(|arg| arg == "enable")
        )
    });
    if installs_systemd && linux_user_systemd_available() {
        if systemd_user_unit_enabled(&paths.timer_unit)
            || systemd_user_unit_registered(&paths.timer_unit)
        {
            return Vec::new();
        }
        let unit = shell_quote(&paths.timer_unit);
        let service = shell_quote(&paths.service.display().to_string());
        let timer = shell_quote(&paths.timer.display().to_string());
        let script = format!(
            "if systemctl --user is-enabled {unit} >/dev/null 2>&1; then systemctl --user disable --now {unit} || exit 1; fi\nsystemctl --user unlink {service} {timer} 2>/dev/null || true\nsystemctl --user daemon-reload"
        );
        return vec![("/bin/sh".to_string(), vec!["-c".to_string(), script])];
    }
    let installs_cron = steps.iter().any(|step| {
        matches!(
            &step.kind,
            StepKind::Run { program, args }
                if program == "/bin/sh"
                    && args
                        .get(1)
                        .is_some_and(|script| script.contains("crontab -"))
        )
    });
    if installs_cron && crontab_available() && !crontab_contains(&paths.script) {
        let script = shell_quote(&paths.script.display().to_string());
        let command = format!(
            "status=0; tmp=$(mktemp); if crontab -l >\"$tmp\" 2>/dev/null; then awk -v script={script} 'index($0, script) == 0' \"$tmp\" | crontab - || status=$?; fi; rm -f \"$tmp\"; exit \"$status\""
        );
        return vec![("/bin/sh".to_string(), vec!["-c".to_string(), command])];
    }
    Vec::new()
}

/// Runs scheduler rollback commands, stopping at the first failure.
pub(crate) fn run_scheduler_undo(commands: &[(String, Vec<String>)]) -> Result<(), String> {
    for (program, args) in commands {
        let output = Command::new(program)
            .args(args)
            .output()
            .map_err(|error| format!("could not run {program}: {error}"))?;
        if !output.status.success() {
            let tail = String::from_utf8_lossy(&output.stderr)
                .lines()
                .rev()
                .take(3)
                .collect::<Vec<_>>()
                .into_iter()
                .rev()
                .collect::<Vec<_>>()
                .join(" / ");
            return Err(format!(
                "{program} {} exited {}: {tail}",
                args.join(" "),
                output.status
            ));
        }
    }
    Ok(())
}

fn tls_schedule_steps(
    compose_state: &crate::install::plan::ComposeState,
    install_dir: &Path,
    apply: &TlsApply,
    exe: &str,
) -> (Vec<Step>, core_tls::lifecycle::ScheduleInfo) {
    let paths = tls_scheduler_paths(install_dir);
    let tls_dir = crate::install::record::absolute_dir(&compose_state.tls_dir);
    let compose_file = crate::install::record::absolute_dir(&apply.compose_file);
    let env_file = crate::install::record::absolute_dir(&apply.env_file);
    let log = paths.install_dir.join("tls-renew.log");
    let seconds = format!(
        "{} tls renew --dir {} --within {} --apply --compose-file {} --env-file {} --project {}",
        shell_quote(exe),
        shell_quote(&tls_dir.display().to_string()),
        core_tls::cert::DEFAULT_RENEW_WITHIN_DAYS,
        shell_quote(&compose_file.display().to_string()),
        shell_quote(&env_file.display().to_string()),
        shell_quote(&apply.project),
    );
    let mut steps = Vec::new();
    steps.push(Step {
        kind: StepKind::WriteFile {
            path: paths.script.clone(),
            contents: format!(
                "#!/bin/sh\nset -eu\n# Renew the internal transport TLS leaves when due or drifted.\nexec {seconds} >> {} 2>&1\n",
                shell_quote(&log.display().to_string())
            ),
        },
        reason: "the scheduled renewal runner: reissues due or drifted leaves and reloads the running services"
            .to_string(),
        source: "transport TLS renewal schedule".to_string(),
    });
    steps.push(Step {
        kind: StepKind::WriteFile {
            path: paths.service.clone(),
            contents: format!(
                "[Unit]\nDescription=Marula transport TLS leaf renewal\n\n[Service]\nType=oneshot\nExecStart=/bin/sh {}\n",
                shell_quote(&paths.script.display().to_string())
            ),
        },
        reason: "systemd user unit for the scheduled TLS renewal".to_string(),
        source: "transport TLS renewal schedule".to_string(),
    });
    steps.push(Step {
        kind: StepKind::WriteFile {
            path: paths.timer.clone(),
            contents: "[Unit]\nDescription=Run the Marula transport TLS leaf renewal daily\n\n[Timer]\nOnCalendar=*-*-* 03:17:00\nPersistent=true\nRandomizedDelaySec=300\n\n[Install]\nWantedBy=timers.target\n"
                .to_string(),
        },
        reason: "systemd user timer that runs the TLS renewal daily and after boot if missed"
            .to_string(),
        source: "transport TLS renewal schedule".to_string(),
    });
    steps.push(Step {
        kind: StepKind::WriteFile {
            path: paths.cron.clone(),
            contents: format!(
                "17 3 * * * /bin/sh {}\n",
                shell_quote(&paths.script.display().to_string())
            ),
        },
        reason: "documented cron entry for hosts that do not run a user systemd timer".to_string(),
        source: "transport TLS renewal schedule".to_string(),
    });
    let (runner, install_steps) = if linux_user_systemd_available() {
        let timer_unit = paths.timer_unit.clone();
        let runs = vec![
            Step {
                kind: StepKind::Run {
                    program: "systemctl".to_string(),
                    args: vec![
                        "--user".to_string(),
                        "link".to_string(),
                        paths.service.display().to_string(),
                        paths.timer.display().to_string(),
                    ],
                },
                reason: "links the TLS renewal service and timer into the user systemd manager"
                    .to_string(),
                source: "transport TLS renewal schedule".to_string(),
            },
            Step {
                kind: StepKind::Run {
                    program: "systemctl".to_string(),
                    args: vec!["--user".to_string(), "daemon-reload".to_string()],
                },
                reason: "reloads the user systemd units before enabling the timer".to_string(),
                source: "transport TLS renewal schedule".to_string(),
            },
            Step {
                kind: StepKind::Run {
                    program: "systemctl".to_string(),
                    args: vec![
                        "--user".to_string(),
                        "enable".to_string(),
                        "--now".to_string(),
                        timer_unit,
                    ],
                },
                reason: "enables the daily TLS renewal timer so a self-hosted box renews without a person remembering"
                    .to_string(),
                source: "transport TLS renewal schedule".to_string(),
            },
        ];
        ("systemd user timer", runs)
    } else if crontab_available() {
        let crontab_line = cron_install_command(&paths);
        let runs = vec![Step {
            kind: StepKind::Run {
                program: "/bin/sh".to_string(),
                args: vec!["-c".to_string(), crontab_line],
            },
            reason: "installs the daily TLS renewal cron entry for this user".to_string(),
            source: "transport TLS renewal schedule".to_string(),
        }];
        ("cron entry", runs)
    } else {
        ("manual cron entry", Vec::new())
    };
    steps.extend(install_steps);
    let command = seconds.clone();
    let info = core_tls::lifecycle::ScheduleInfo {
        schedule: "daily at 03:17 (persistent)".to_string(),
        runner: runner.to_string(),
        command,
    };
    let schedule_path = tls_dir.join(core_tls::SCHEDULE_FILE);
    steps.push(Step {
        kind: StepKind::WriteFile {
            path: schedule_path,
            contents: format!(
                "{}\n",
                serde_json::to_string_pretty(&info).unwrap_or_else(|_| "{}".to_string())
            ),
        },
        reason: "records the renewal schedule and command the doctor and status read".to_string(),
        source: "transport TLS renewal schedule".to_string(),
    });
    (steps, info)
}

fn staging_is_current(tls_dir: &Path) -> bool {
    let staging = tls_dir.join(core_tls::STAGING_DIR);
    if !staging.is_dir() {
        return false;
    }
    let same = |source: &Path, staged: &Path| {
        source.is_file() && std::fs::read(source).ok() == std::fs::read(staged).ok()
    };
    if !same(
        &core_tls::ca_cert_path(tls_dir),
        &staging.join(core_tls::CA_CERT_FILE),
    ) {
        return false;
    }
    if !same(
        &core_tls::bundle_path(tls_dir),
        &staging.join(core_tls::BUNDLE_FILE),
    ) {
        return false;
    }
    for service in core_tls::cert::SERVICES {
        let cert = core_tls::leaf_cert_path(tls_dir, service.name);
        let key = core_tls::leaf_key_path(tls_dir, service.name);
        let staged_cert = staging.join(format!("{}.crt", service.name));
        let staged_key = staging.join(format!("{}.key", service.name));
        if cert.is_file() && !same(&cert, &staged_cert) {
            return false;
        }
        if key.is_file() && !same(&key, &staged_key) {
            return false;
        }
    }
    true
}

/// The steps that make the transport TLS switches true on this host.
///
/// Shared by the install plan, reconfigure and update: the verb that turns TLS
/// on mints the same anchor and leaf, an existing install reissues leaves when
/// they are inside the renewal window or drifted and applies them through the
/// same `marula tls rotate --apply` contract the CLI uses, and the schedule the
/// doctor reads is written beside the install.
pub(crate) fn tls_steps(
    compose_state: &crate::install::plan::ComposeState,
    install_dir: &Path,
    apply: &TlsApply,
) -> Vec<Step> {
    let mut steps = Vec::new();
    // Create the TLS directory as the installing user before any Docker
    // bind mount could create it as root. Without this, a stack that starts
    // with TLS off leaves a root-owned directory behind, and a later switch
    // to TLS cannot write a certificate into it.
    if !compose_state.tls_dir.exists() {
        steps.push(Step {
            kind: StepKind::CreateDir {
                path: compose_state.tls_dir.clone(),
                mode: 0o700,
            },
            reason: "creates the TLS directory as the installing user and private, before a compose bind mount could create it owned by root"
                .to_string(),
            source: "MARULA_TLS_DIR".to_string(),
        });
    }
    let exe = cli_executable();
    if compose_state.postgres_tls
        || compose_state.redis_tls
        || compose_state.s3_tls
        || compose_state.http_tls
    {
        let tls_dir = &compose_state.tls_dir;
        let anchor = core_tls::cert::ca_cert_path(tls_dir).exists();
        let leaf = |service: &str| {
            core_tls::cert::leaf_cert_path(tls_dir, service).exists()
                && core_tls::cert::leaf_key_path(tls_dir, service).exists()
        };
        let has_leaves = (!compose_state.postgres_tls || leaf("postgres"))
            && (!compose_state.redis_tls || leaf("redis"))
            && (!compose_state.s3_tls || leaf("garage"))
            && (!compose_state.http_tls
                || ["core-api", "worker", "ollama", "otel-collector"]
                    .iter()
                    .all(|service| leaf(service)));
        if !anchor {
            steps.push(Step {
                kind: StepKind::Run {
                    program: exe.clone(),
                    args: vec![
                        "tls".to_string(),
                        "init".to_string(),
                        "--dir".to_string(),
                        tls_dir.display().to_string(),
                    ],
                },
                reason: "mints the internal CA and the service leaves the switches name, before the environment that points at it and the start that reads it"
                    .to_string(),
                source:
                    "MARULA_POSTGRES_SSL=on, MARULA_REDIS_SSL=on, MARULA_S3_SSL=on or MARULA_HTTP_TLS=on with no complete leaf in MARULA_TLS_DIR"
                        .to_string(),
            });
        } else {
            let status = core_tls::lifecycle::status(tls_dir);
            let ca_usable = status.ca.present
                && status.ca.key_matches_cert
                && !status.ca.expired
                && !status.ca.not_yet_valid;
            let needs_rotation = !has_leaves
                || (ca_usable && status.needs_renewal(core_tls::cert::DEFAULT_RENEW_WITHIN_DAYS));
            if needs_rotation {
                let reasons = if has_leaves {
                    status.renewal_reasons(core_tls::cert::DEFAULT_RENEW_WITHIN_DAYS)
                } else {
                    vec!["a leaf the enabled switches name is missing".to_string()]
                };
                let mut args = vec![
                    "tls".to_string(),
                    "rotate".to_string(),
                    "--dir".to_string(),
                    tls_dir.display().to_string(),
                ];
                let reason = if apply.apply_now {
                    args.extend([
                        "--apply".to_string(),
                        "--compose-file".to_string(),
                        apply.compose_file.display().to_string(),
                        "--env-file".to_string(),
                        apply.env_file.display().to_string(),
                        "--project".to_string(),
                        apply.project.clone(),
                    ]);
                    format!(
                        "reissues the transport TLS leaves and applies them through the same verified reload and rollback the CLI uses: {}",
                        reasons.join("; ")
                    )
                } else {
                    format!(
                        "reissues the transport TLS leaves before the start loads them; no running TLS services are reloaded yet: {}",
                        reasons.join("; ")
                    )
                };
                steps.push(Step {
                    kind: StepKind::Run {
                        program: exe.clone(),
                        args,
                    },
                    reason,
                    source: "transport TLS renewal window, SAN drift or missing leaf".to_string(),
                });
            } else if !staging_is_current(tls_dir) {
                steps.push(Step {
                    kind: StepKind::Run {
                        program: exe.clone(),
                        args: vec![
                            "tls".to_string(),
                            "sync".to_string(),
                            "--dir".to_string(),
                            tls_dir.display().to_string(),
                        ],
                    },
                    reason: "synchronizes the public staging directory the TLS copy one-shots mount when it is missing, incomplete or stale, without reissuing any leaf"
                        .to_string(),
                    source: "transport TLS staging directory".to_string(),
                });
            }
        }
        let (mut schedule_steps, _info) =
            tls_schedule_steps(compose_state, install_dir, apply, &exe);
        steps.append(&mut schedule_steps);
        // Write the redacted status snapshot after the schedule file is current
        // and after any mint/rotate/sync so the read-only mount
        // `${MARULA_TLS_DIR}/status:${MARULA_TLS_STATUS_DIR}:ro` always carries
        // a fresh snapshot with the installed renewal schedule. `--allow-unhealthy`
        // records an unhealthy status without turning snapshot publication into a
        // new health gate on install/reconfigure.
        steps.push(Step {
            kind: StepKind::Run {
                program: exe.clone(),
                args: vec![
                    "tls".to_string(),
                    "status".to_string(),
                    "--write-snapshot".to_string(),
                    "--allow-unhealthy".to_string(),
                    "--dir".to_string(),
                    tls_dir.display().to_string(),
                ],
            },
            reason: "writes the redacted certificate status snapshot the admin certificate view reads; the API container mounts only this snapshot directory and never ca.key or leaf keys"
                .to_string(),
            source: "MARULA_TLS_STATUS_DIR".to_string(),
        });
    } else {
        let tls_status_dir = compose_state.tls_dir.join(core_tls::snapshot::STATUS_DIR);
        if std::fs::symlink_metadata(&tls_status_dir).is_err() {
            steps.push(Step {
                kind: StepKind::CreateDir {
                    path: tls_status_dir,
                    mode: 0o755,
                },
                reason: "creates the certificate status mount source as the installing user before Compose could create it owned by root"
                    .to_string(),
                source: "MARULA_TLS_STATUS_DIR".to_string(),
            });
        }
        let staging = compose_state.tls_dir.join(core_tls::STAGING_DIR);
        if std::fs::symlink_metadata(&staging).is_err() {
            steps.push(Step {
                kind: StepKind::CreateDir {
                    path: staging,
                    mode: 0o700,
                },
                reason: "creates the TLS staging directory the copy one-shots mount, so Compose cannot create it as root"
                    .to_string(),
                source: "MARULA_TLS_DIR".to_string(),
            });
        }
    }
    steps
}

fn manual_items(profile: &Profile) -> Vec<String> {
    // A demo answers different questions from a production install: it needs no
    // certificate, because the overlay refuses a public binding, and its data is
    // meant to be thrown away.
    if profile.name == crate::install::plan::DEMO_PROFILE {
        return vec![
            "the demo sign-in: owner@demo.local, password demo-password-123. It is published on \
             purpose, which is why the API is pinned to loopback"
                .to_string(),
            "how you reach it: an SSH tunnel or a proxy on the same host. Do not widen the \
             binding: the reset surface it carries has no authentication"
                .to_string(),
        ];
    }
    let mut items = vec![
        "a TLS certificate and the public hostname it is issued for".to_string(),
        "the backup destination and its retention window".to_string(),
        "an alert receiver, if you want one".to_string(),
    ];
    if profile.sets.contains_key("MARULA_ALL_IN_ONE") {
        items.push("a second machine before the box has to scale past one process".to_string());
    }
    items
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::deploy;
    use crate::install::plan::recommend;

    fn facts(cores: u16, ram_mb: u32, disk_gb: u32, docker: bool) -> HostFacts {
        HostFacts {
            cores,
            ram_mb: Some(ram_mb),
            free_disk_gb: Some(disk_gb),
            docker: docker.then(|| "27.0.0".to_string()),
            gpu: None,
        }
    }

    fn target(dir: &Path) -> ComposeTarget {
        std::fs::create_dir_all(dir).expect("temp dir");
        let compose = dir.join("docker-compose.yml");
        std::fs::write(&compose, "services: {}\n").expect("compose file");
        // The release ships the overlays beside the base file, and a plan for
        // those shapes is refused without them; a test target is an unpacked
        // release, not a lone file.
        for overlay in ["docker-compose.all-in-one.yml", "docker-compose.demo.yml"] {
            std::fs::write(dir.join(overlay), "services: {}\n").expect("overlay");
        }
        ComposeTarget::new(deploy::descriptor(), compose)
    }

    fn env_contents(plan: &Plan) -> String {
        plan.writes()
            .into_iter()
            .find(|(path, _)| path.ends_with("marula.env"))
            .map(|(_, contents)| contents.to_string())
            .expect("the env file")
    }

    fn temp(name: &str) -> PathBuf {
        std::env::temp_dir().join(format!("marula-{name}-{}", uuid::Uuid::now_v7()))
    }

    /// The marker a finished apply writes for a pooled install that carries
    /// these two passwords and the default transport setting (TLS on).
    fn pooler_marker(owner: &str, app: &str) -> String {
        let env = BTreeMap::from([
            ("POSTGRES_PASSWORD".to_string(), owner.to_string()),
            ("MARULA_APP_PASSWORD".to_string(), app.to_string()),
            ("MARULA_POSTGRES_SSL".to_string(), "on".to_string()),
            (
                crate::install::plan::POSTGRES_TLS_PARAMS_NAME.to_string(),
                crate::install::plan::POSTGRES_TLS_PARAMS.to_string(),
            ),
        ]);
        pooler_fingerprint(&env).expect("the marker a finished apply writes")
    }

    /// Whether a plan runs `marula tls init`.
    fn mints_a_ca(plan: &Plan) -> bool {
        plan.steps.iter().any(|step| {
            matches!(
                &step.kind,
                StepKind::Run { program, args }
                    if program != "docker"
                        && args.first().is_some_and(|arg| arg == "tls")
            )
        })
    }

    fn issues_tls_verb(plan: &Plan, verb: &str) -> bool {
        plan.steps.iter().any(|step| {
            matches!(
                &step.kind,
                StepKind::Run { program, args }
                    if program != "docker"
                        && args.first().is_some_and(|arg| arg == "tls")
                        && args.get(1).is_some_and(|arg| arg == verb)
            )
        })
    }

    #[test]
    fn a_fresh_install_mints_the_ca_and_turns_postgres_tls_on() {
        let dir = temp("pg-tls-fresh");
        let target = target(&dir);
        let plan = target
            .plan(&facts(8, 16384, 100, true), &Selection::new("split", &dir))
            .expect("a plan");

        let env = env_contents(&plan);
        let tls_dir = crate::install::record::absolute_dir(&dir).join("tls");
        assert!(
            env.contains(&format!("MARULA_TLS_DIR={}\n", tls_dir.display())),
            "the CA lives outside the unpacked release: {env}"
        );
        assert!(
            env.contains("MARULA_POSTGRES_SSL=on"),
            "a new install offers TLS by default: {env}"
        );
        assert!(
            env.contains(
                "MARULA_POSTGRES_TLS_PARAMS=?sslmode=verify-full&sslrootcert=/etc/marula/tls/ca.crt"
            ),
            "the clients verify the server and the peer it names: {env}"
        );
        assert!(
            env.contains("MARULA_REQUIRE_TRANSPORT_TLS=1"),
            "a new install's processes refuse a URL that would connect in plaintext: {env}"
        );
        assert!(
            env.contains("MARULA_REDIS_SSL=on"),
            "a new install offers Valkey TLS by default: {env}"
        );
        assert!(
            env.contains("MARULA_REDIS_TLS_URL=rediss://redis:6380/0"),
            "the cache clients dial the TLS listener: {env}"
        );
        assert!(
            env.contains("MARULA_GLITCHTIP_REDIS_URL=rediss://redis:6380/1"),
            "the optional GlitchTip cache follows the switch on its own database: {env}"
        );
        assert!(
            env.contains("MARULA_REDIS_PUBLISH_PORT=6380"),
            "the published host port follows the listener: {env}"
        );
        assert!(
            env.contains("MARULA_S3_SSL=on"),
            "a new install serves S3 TLS by default: {env}"
        );
        assert!(
            env.contains("MARULA_S3_TLS_URL=https://garage:3900"),
            "the S3 clients dial the HTTPS terminator: {env}"
        );
        assert!(mints_a_ca(&plan), "the plan mints the leaf it names");
        assert!(
            plan.steps
                .iter()
                .any(|step| matches!(&step.kind, StepKind::CreateDir { .. })),
            "the TLS directory is created as the operator before Docker can make it root-owned"
        );
        assert!(
            env.contains("MARULA_HTTP_TLS=on"),
            "a new install serves the internal HTTP seams over TLS: {env}"
        );
        assert!(
            env.contains("MARULA_CORE_API_TLS_URL=https://core-api-tls:8443"),
            "the API and worker loops dial the HTTPS alias: {env}"
        );
        assert!(
            env.contains("MARULA_WORKER_INTERNAL_TLS_URL=https://worker-tls:8443"),
            "the split shape dials the worker alias: {env}"
        );
        assert!(
            env.contains("MARULA_OLLAMA_TLS_URL=https://ollama-tls:8443"),
            "the local model dials the HTTPS alias: {env}"
        );
        assert!(
            env.contains("MARULA_OTEL_TLS_ENDPOINT=https://otel-collector-tls:8443"),
            "the collector endpoint defaults to HTTPS: {env}"
        );
        assert!(
            env.contains("MARULA_HTTP_TLS_CA=/etc/marula/tls/ca.crt"),
            "the HTTP seam clients name the in-container CA when the switch is on: {env}"
        );
        let up = plan
            .steps
            .iter()
            .find_map(|step| match &step.kind {
                StepKind::Run { program, args }
                    if program == "docker" && args.contains(&"up".to_string()) =>
                {
                    Some(args.clone())
                }
                _ => None,
            })
            .expect("the start step");
        assert!(
            up.iter().any(|arg| arg == "http-proxy"),
            "the start brings the terminator up with the stack: {up:?}"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn an_all_in_one_install_dials_the_embedded_worker_on_its_own_https_port() {
        let dir = temp("all-in-one-http-tls");
        let target = target(&dir);
        let plan = target
            .plan(
                &facts(8, 16384, 100, true),
                &Selection::new("all-in-one", &dir),
            )
            .expect("a plan");
        let env = env_contents(&plan);
        assert!(
            env.contains("MARULA_WORKER_INTERNAL_TLS_URL=https://core-api-tls:8444"),
            "the all-in-one worker health seam uses the second proxy port: {env}"
        );
        assert!(
            env.contains("MARULA_CORE_API_TLS_URL=https://core-api-tls:8443"),
            "{env}"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn the_listen_preset_carries_the_parameters_the_switch_writes() {
        // The split profile writes `MARULA_LISTEN_DATABASE_URL`, and that name
        // is also the value Compose interpolates, so the preset reaches the
        // container whole and the compose default's suffix never runs. Without
        // the suffix the one LISTEN connection stays plaintext while the pool
        // is verified.
        let dir = temp("pg-tls-listen");
        let target = target(&dir);
        let plan = target
            .plan(&facts(8, 16384, 100, true), &Selection::new("split", &dir))
            .expect("a plan");
        let env = env_contents(&plan);
        let listen = env
            .lines()
            .find(|line| line.starts_with("MARULA_LISTEN_DATABASE_URL="))
            .expect("the preset");
        assert!(
            listen.ends_with("?sslmode=verify-full&sslrootcert=/etc/marula/tls/ca.crt"),
            "the preset names the CA: {listen}"
        );
        assert!(
            !listen.contains("MARULA_POSTGRES_TLS_PARAMS"),
            "the suffix is written, not the variable: {listen}"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn the_listen_preset_follows_the_switch_on_an_apply_over_an_install() {
        // An install that predates the client parameters carries the plaintext
        // preset, and the switch off has to take them back off again. Only a
        // value equal to the preset is rewritten: a URL that names another
        // host is the operator's.
        let dir = temp("pg-tls-listen-upgrade");
        let target = target(&dir);
        std::fs::write(
            dir.join("marula.env"),
            "MARULA_APP_PASSWORD=appsecret\n\
             MARULA_TLS_DIR=/srv/marula/tls\n\
             MARULA_POSTGRES_SSL=on\n\
             MARULA_LISTEN_DATABASE_URL=postgres://marula_app:appsecret@postgres:5432/marula\n",
        )
        .expect("an existing env");

        let plan = target
            .plan(&facts(8, 16384, 100, true), &Selection::new("split", &dir))
            .expect("a plan");
        let env = env_contents(&plan);
        assert!(
            env.contains(
                "MARULA_LISTEN_DATABASE_URL=postgres://marula_app:appsecret@postgres:5432/marula?sslmode=verify-full&sslrootcert=/etc/marula/tls/ca.crt"
            ),
            "the carried preset takes the suffix: {env}"
        );

        std::fs::write(
            dir.join("marula.env"),
            "MARULA_APP_PASSWORD=appsecret\n\
             MARULA_TLS_DIR=/srv/marula/tls\n\
             MARULA_POSTGRES_SSL=off\n\
             MARULA_LISTEN_DATABASE_URL=postgres://marula_app:appsecret@postgres:5432/marula?sslmode=verify-full&sslrootcert=/etc/marula/tls/ca.crt\n",
        )
        .expect("an env after the switch turned off");
        let plan = target
            .plan(&facts(8, 16384, 100, true), &Selection::new("split", &dir))
            .expect("a plan");
        let env = env_contents(&plan);
        assert!(
            env.contains(
                "MARULA_LISTEN_DATABASE_URL=postgres://marula_app:appsecret@postgres:5432/marula\n"
            ),
            "the switch off strips the suffix: {env}"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn an_existing_ca_and_leaf_are_not_replaced_by_a_re_apply() {
        let dir = temp("pg-tls-existing");
        let target = target(&dir);
        std::fs::create_dir_all(dir.join("tls")).expect("tls dir");
        for name in [
            "ca.crt",
            "postgres.crt",
            "postgres.key",
            "redis.crt",
            "redis.key",
            "garage.crt",
            "garage.key",
            "core-api.crt",
            "core-api.key",
            "worker.crt",
            "worker.key",
            "ollama.crt",
            "ollama.key",
            "otel-collector.crt",
            "otel-collector.key",
        ] {
            std::fs::write(dir.join("tls").join(name), "an existing file\n").expect("file");
        }

        let plan = target
            .plan(&facts(8, 16384, 100, true), &Selection::new("split", &dir))
            .expect("a plan");
        assert!(
            !issues_tls_verb(&plan, "init") && !issues_tls_verb(&plan, "rotate"),
            "init refuses to replace a root, so the plan must not ask it to: {:?}",
            plan.steps
        );
        assert!(env_contents(&plan).contains("MARULA_POSTGRES_SSL=on"));
        assert!(env_contents(&plan).contains("MARULA_REDIS_SSL=on"));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_ca_without_its_leaf_is_reissued_rather_than_replaced() {
        let dir = temp("pg-tls-partial");
        let target = target(&dir);
        std::fs::create_dir_all(dir.join("tls")).expect("tls dir");
        std::fs::write(dir.join("tls/ca.crt"), "an existing root\n").expect("ca");

        let plan = target
            .plan(&facts(8, 16384, 100, true), &Selection::new("split", &dir))
            .expect("a plan");
        let run = plan
            .steps
            .iter()
            .find_map(|step| match &step.kind {
                StepKind::Run { program, args } if program != "docker" => Some(args.clone()),
                _ => None,
            })
            .expect("a step that repairs the leaf");
        assert_eq!(
            run.first().map(String::as_str),
            Some("tls"),
            "the repair is the TLS verb: {run:?}"
        );
        assert_eq!(run.get(1).map(String::as_str), Some("rotate"), "{run:?}");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_tls_directory_the_env_file_cannot_carry_is_refused() {
        // A `#` after whitespace starts a comment in the env file, so the
        // container would mount a different path from the one `tls init` used.
        let dir = temp("pg tls #1");
        let target = target(&dir);
        let err = target
            .plan(&facts(8, 16384, 100, true), &Selection::new("split", &dir))
            .expect_err("the path cannot be written unquoted");
        assert!(
            matches!(
                err,
                PlanError::UnrepresentableEnvValue { ref name, .. } if name == "MARULA_TLS_DIR"
            ),
            "{err}"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_re_apply_regenerates_the_client_parameters_without_calling_them_lost() {
        // The env a previous apply wrote carries the derived value. An upgrade
        // must rewrite it, not report that this release stopped describing a
        // lever the operator never set.
        let dir = temp("pg-tls-reapply");
        let target = target(&dir);
        std::fs::write(
            dir.join("marula.env"),
            "MARULA_TLS_DIR=/srv/marula/tls\n\
             MARULA_POSTGRES_SSL=on\n\
             MARULA_POSTGRES_TLS_PARAMS=?sslmode=verify-full&sslrootcert=/etc/marula/tls/ca.crt\n\
             MARULA_REQUIRE_TRANSPORT_TLS=1\n",
        )
        .expect("an existing env");

        let plan = target
            .plan(&facts(8, 16384, 100, true), &Selection::new("split", &dir))
            .expect("a plan");
        assert!(
            !plan.notes.iter().any(|note| {
                note.contains("MARULA_POSTGRES_TLS_PARAMS")
                    || note.contains("MARULA_REQUIRE_TRANSPORT_TLS")
            }),
            "the plan derives both values, so neither is an unknown lever: {:?}",
            plan.notes
        );
        let env = env_contents(&plan);
        assert_eq!(
            env.matches("MARULA_POSTGRES_TLS_PARAMS=").count(),
            1,
            "written once, by the state block: {env}"
        );
        assert_eq!(
            env.matches("MARULA_REQUIRE_TRANSPORT_TLS=").count(),
            1,
            "written once, by the state block: {env}"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn turning_postgres_tls_off_skips_the_ca_and_writes_the_switch() {
        let dir = temp("pg-tls-off");
        let target = target(&dir);
        let mut selection = Selection::new("split", &dir);
        selection.set("MARULA_POSTGRES_SSL=off").expect("a boolean");
        selection.set("MARULA_REDIS_SSL=off").expect("a boolean");
        selection.set("MARULA_S3_SSL=off").expect("a boolean");
        selection.set("MARULA_HTTP_TLS=off").expect("a boolean");

        let plan = target
            .plan(&facts(8, 16384, 100, true), &selection)
            .expect("a plan");
        assert!(!mints_a_ca(&plan), "nothing would read the leaf");
        let env = env_contents(&plan);
        assert!(env.contains("MARULA_POSTGRES_SSL=off"));
        assert!(env.contains("MARULA_REDIS_SSL=off"));
        assert!(env.contains("MARULA_S3_SSL=off"));
        assert!(
            !env.contains("MARULA_S3_TLS_URL"),
            "a plaintext S3 install names no TLS terminator URL: {env}"
        );
        assert!(env.contains("MARULA_HTTP_TLS=off"));
        assert!(
            !env.contains("MARULA_HTTP_TLS_CA"),
            "a plaintext HTTP install leaves the HTTP CA unset so a public collector uses public roots: {env}"
        );
        assert!(
            !env.contains("MARULA_CORE_API_TLS_URL"),
            "a plaintext HTTP install names no TLS URLs: {env}"
        );
        assert!(
            !env.contains("MARULA_OTEL_TLS_ENDPOINT"),
            "a plaintext HTTP install arms no TLS endpoint: {env}"
        );
        assert!(
            !env.contains("MARULA_POSTGRES_TLS_PARAMS"),
            "a plaintext install names no certificate file: {env}"
        );
        assert!(
            !env.contains("MARULA_REDIS_TLS_URL"),
            "a plaintext cache install names no TLS URL: {env}"
        );
        assert!(
            !env.contains("MARULA_GLITCHTIP_REDIS_URL"),
            "a plaintext cache install names no GlitchTip TLS URL: {env}"
        );
        assert!(
            !env.contains("MARULA_REQUIRE_TRANSPORT_TLS"),
            "a plaintext install does not arm the boot check: {env}"
        );
        assert!(
            plan.steps
                .iter()
                .any(|step| matches!(&step.kind, StepKind::CreateDir { .. })),
            "a TLS-off install still creates the directory as the operator"
        );
        let status_mode = plan
            .steps
            .iter()
            .find_map(|step| match &step.kind {
                StepKind::CreateDir { path, mode } if path.ends_with("status") => Some(*mode),
                _ => None,
            })
            .expect("the TLS-off plan creates the status mount source");
        assert_eq!(
            status_mode, 0o755,
            "the redacted status directory must be searchable by the API container"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn http_ca_follows_the_switch_and_keeps_an_explicit_path() {
        let dir = temp("http-ca-follows");
        let compose_target = target(&dir);

        // A previous install wrote the derived path; turning HTTP TLS off drops
        // it instead of leaving a private CA path for a plaintext stack.
        std::fs::write(
            dir.join("marula.env"),
            "MARULA_TLS_DIR=/srv/marula/tls\n\
             MARULA_HTTP_TLS=on\n\
             MARULA_HTTP_TLS_CA=/etc/marula/tls/ca.crt\n",
        )
        .expect("an existing env");
        let mut selection = Selection::new("split", &dir);
        selection.set("MARULA_HTTP_TLS=off").expect("a boolean");
        let plan = compose_target
            .plan(&facts(8, 16384, 100, true), &selection)
            .expect("a plan");
        let env = env_contents(&plan);
        assert!(env.contains("MARULA_HTTP_TLS=off"), "{env}");
        assert!(
            !env.contains("MARULA_HTTP_TLS_CA"),
            "the derived CA path must not survive the switch off: {env}"
        );
        let _ = std::fs::remove_dir_all(&dir);

        // An explicit path is the operator's and is kept whether the switch is
        // off or on.
        let dir = temp("http-ca-explicit");
        let compose_target = target(&dir);
        std::fs::write(
            dir.join("marula.env"),
            "MARULA_TLS_DIR=/srv/marula/tls\n\
             MARULA_HTTP_TLS=off\n\
             MARULA_HTTP_TLS_CA=/etc/marula/public-bundle.pem\n",
        )
        .expect("an existing env");
        let plan = compose_target
            .plan(&facts(8, 16384, 100, true), &Selection::new("split", &dir))
            .expect("a plan");
        let env = env_contents(&plan);
        assert!(
            env.contains("MARULA_HTTP_TLS_CA=/etc/marula/public-bundle.pem"),
            "an explicit CA path is never replaced: {env}"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn turning_valkey_tls_off_drops_its_url_and_the_boot_check_but_keeps_postgres_tls() {
        let dir = temp("valkey-tls-turn-off");
        let target = target(&dir);
        std::fs::write(
            dir.join("marula.env"),
            "MARULA_TLS_DIR=/srv/marula/tls\n\
             MARULA_POSTGRES_SSL=on\n\
             MARULA_POSTGRES_TLS_PARAMS=?sslmode=verify-full&sslrootcert=/etc/marula/tls/ca.crt\n\
             MARULA_REDIS_SSL=on\n\
             MARULA_REDIS_TLS_URL=rediss://redis:6380/0\n\
             MARULA_GLITCHTIP_REDIS_URL=rediss://redis:6380/1\n\
             MARULA_REDIS_PUBLISH_PORT=6380\n\
             MARULA_REQUIRE_TRANSPORT_TLS=1\n",
        )
        .expect("an existing env");
        let mut selection = Selection::new("split", &dir);
        selection.set("MARULA_REDIS_SSL=off").expect("a boolean");

        let plan = target
            .plan(&facts(8, 16384, 100, true), &selection)
            .expect("a plan");
        let env = env_contents(&plan);
        assert!(env.contains("MARULA_REDIS_SSL=off"), "{env}");
        assert!(!env.contains("MARULA_REDIS_TLS_URL"), "{env}");
        assert!(!env.contains("MARULA_GLITCHTIP_REDIS_URL"), "{env}");
        assert!(!env.contains("MARULA_REDIS_PUBLISH_PORT"), "{env}");
        assert!(
            !env.contains("MARULA_REQUIRE_TRANSPORT_TLS"),
            "the boot check would refuse the plaintext Valkey URL: {env}"
        );
        assert!(env.contains("MARULA_POSTGRES_TLS_PARAMS"), "{env}");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_hand_set_redis_url_is_kept_whole_across_the_switch() {
        let dir = temp("valkey-url-custom");
        let target = target(&dir);
        std::fs::write(
            dir.join("marula.env"),
            "MARULA_APP_PASSWORD=appsecret\n\
             REDIS_URL=rediss://cache.internal:6380/0\n",
        )
        .expect("an existing env");

        let plan = target
            .plan(&facts(8, 16384, 100, true), &Selection::new("split", &dir))
            .expect("a plan");
        let env = env_contents(&plan);
        assert!(
            env.contains("REDIS_URL=rediss://cache.internal:6380/0"),
            "the operator's URL is not replaced: {env}"
        );
        assert!(
            !env.contains("MARULA_REDIS_TLS_URL"),
            "no derived URL is written over the operator's: {env}"
        );
        assert!(env.contains("MARULA_REQUIRE_TRANSPORT_TLS=1"), "{env}");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn turning_the_switch_off_drops_the_client_parameters_and_boot_check_an_earlier_apply_wrote() {
        // The plan writes both values from the switch. Leaving the parameters
        // behind would make every client verify a server that no longer serves
        // TLS, which is a boot failure with an env file that looks deliberate.
        let dir = temp("pg-tls-turn-off");
        let target = target(&dir);
        std::fs::write(
            dir.join("marula.env"),
            "MARULA_TLS_DIR=/srv/marula/tls\n\
             MARULA_POSTGRES_SSL=on\n\
             MARULA_POSTGRES_TLS_PARAMS=?sslmode=verify-full&sslrootcert=/etc/marula/tls/ca.crt\n\
             MARULA_REQUIRE_TRANSPORT_TLS=1\n",
        )
        .expect("an existing env");
        let mut selection = Selection::new("split", &dir);
        selection.set("MARULA_POSTGRES_SSL=off").expect("a boolean");

        let plan = target
            .plan(&facts(8, 16384, 100, true), &selection)
            .expect("a plan");
        let env = env_contents(&plan);
        assert!(
            !env.contains("MARULA_POSTGRES_TLS_PARAMS"),
            "the derived parameters go with the switch: {env}"
        );
        assert!(
            !env.contains("MARULA_REQUIRE_TRANSPORT_TLS"),
            "a plaintext install must not carry a check that refuses its own URLs: {env}"
        );
        assert!(env.contains("MARULA_POSTGRES_SSL=off"), "{env}");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn turning_postgres_or_valkey_off_keeps_s3_tls_and_a_hand_set_s3_endpoint_wins() {
        let dir = temp("s3-tls-endpoint");
        let split_target = target(&dir);
        std::fs::write(
            dir.join("marula.env"),
            "MARULA_TLS_DIR=/srv/marula/tls\n\
             MARULA_POSTGRES_SSL=on\n\
             MARULA_REDIS_SSL=on\n\
             MARULA_S3_SSL=on\n\
             MARULA_S3_TLS_URL=https://garage:3900\n\
             MARULA_REQUIRE_TRANSPORT_TLS=1\n",
        )
        .expect("an existing env");
        let plan = split_target
            .plan(&facts(8, 16384, 100, true), &Selection::new("split", &dir))
            .expect("a plan");
        let env = env_contents(&plan);
        assert!(env.contains("MARULA_S3_SSL=on"), "{env}");
        assert!(
            env.contains("MARULA_S3_TLS_URL=https://garage:3900"),
            "{env}"
        );
        assert_eq!(env.matches("MARULA_S3_TLS_URL=").count(), 1, "{env}");
        assert_eq!(
            env.matches("MARULA_REQUIRE_TRANSPORT_TLS=").count(),
            1,
            "{env}"
        );

        let custom_dir = temp("s3-tls-custom");
        let custom_target = target(&custom_dir);
        std::fs::write(
            custom_dir.join("marula.env"),
            "MARULA_APP_PASSWORD=appsecret\n\
             S3_ENDPOINT=https://s3.internal:9000\n",
        )
        .expect("an existing env");
        let custom = custom_target
            .plan(
                &facts(8, 16384, 100, true),
                &Selection::new("split", &custom_dir),
            )
            .expect("a plan");
        let custom_env = env_contents(&custom);
        assert!(
            custom_env.contains("S3_ENDPOINT=https://s3.internal:9000"),
            "the operator's endpoint is kept whole: {custom_env}"
        );
        assert!(
            !custom_env.contains("MARULA_S3_TLS_URL"),
            "no derived URL is written over the operator's: {custom_env}"
        );
        let _ = std::fs::remove_dir_all(&dir);
        let _ = std::fs::remove_dir_all(&custom_dir);
    }

    #[test]
    fn turning_s3_tls_off_drops_its_url_and_the_boot_check() {
        let dir = temp("s3-tls-turn-off");
        let target = target(&dir);
        std::fs::write(
            dir.join("marula.env"),
            "MARULA_TLS_DIR=/srv/marula/tls\n\
             MARULA_POSTGRES_SSL=on\n\
             MARULA_POSTGRES_TLS_PARAMS=?sslmode=verify-full&sslrootcert=/etc/marula/tls/ca.crt\n\
             MARULA_REDIS_SSL=on\n\
             MARULA_REDIS_TLS_URL=rediss://redis:6380/0\n\
             MARULA_REDIS_PUBLISH_PORT=6380\n\
             MARULA_S3_SSL=on\n\
             MARULA_S3_TLS_URL=https://garage:3900\n\
             MARULA_REQUIRE_TRANSPORT_TLS=1\n",
        )
        .expect("an existing env");
        let mut selection = Selection::new("split", &dir);
        selection.set("MARULA_S3_SSL=off").expect("a boolean");
        let plan = target
            .plan(&facts(8, 16384, 100, true), &selection)
            .expect("a plan");
        let env = env_contents(&plan);
        assert!(env.contains("MARULA_S3_SSL=off"), "{env}");
        assert!(!env.contains("MARULA_S3_TLS_URL"), "{env}");
        assert!(
            !env.contains("MARULA_REQUIRE_TRANSPORT_TLS"),
            "the boot check would refuse the plaintext S3 URL: {env}"
        );
        assert!(env.contains("MARULA_REDIS_TLS_URL"), "{env}");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn turning_postgres_off_while_valkey_stays_on_keeps_the_ca_for_valkey() {
        let dir = temp("pg-off-valkey-on");
        let target = target(&dir);
        let mut selection = Selection::new("split", &dir);
        selection.set("MARULA_POSTGRES_SSL=off").expect("a boolean");

        let plan = target
            .plan(&facts(8, 16384, 100, true), &selection)
            .expect("a plan");
        assert!(mints_a_ca(&plan), "Valkey still names the CA");
        let env = env_contents(&plan);
        assert!(env.contains("MARULA_POSTGRES_SSL=off"), "{env}");
        assert!(env.contains("MARULA_REDIS_SSL=on"), "{env}");
        assert!(
            env.contains("MARULA_REDIS_TLS_URL=rediss://redis:6380/0"),
            "{env}"
        );
        assert!(
            !env.contains("MARULA_REQUIRE_TRANSPORT_TLS"),
            "one plaintext link turns the shared posture off: {env}"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_re_apply_keeps_the_values_the_operator_set() {
        let dir = temp("keep-values");
        let target = target(&dir);
        std::fs::write(
            dir.join("marula.env"),
            "PUBLIC_BASE_URL=https://marula.example\n\
             CORS_ORIGIN=https://app.example\n\
             MARULA_EMBEDDING_PROVIDER=openai\n",
        )
        .expect("an existing env");

        let plan = target
            .plan(&facts(8, 16384, 100, true), &Selection::new("split", &dir))
            .expect("a plan");
        let env = env_contents(&plan);
        for line in [
            "PUBLIC_BASE_URL=https://marula.example",
            "CORS_ORIGIN=https://app.example",
            "MARULA_EMBEDDING_PROVIDER=openai",
        ] {
            assert!(env.contains(line), "{line} did not survive: {env}");
        }
    }

    #[test]
    fn an_explicit_override_is_the_only_value_that_changes() {
        let dir = temp("override-wins");
        let target = target(&dir);
        std::fs::write(
            dir.join("marula.env"),
            "PUBLIC_BASE_URL=https://old.example\nCORS_ORIGIN=https://app.example\n",
        )
        .expect("an existing env");

        let mut selection = Selection::new("split", &dir);
        selection
            .set("PUBLIC_BASE_URL=https://new.example")
            .expect("a published lever");
        let plan = target
            .plan(&facts(8, 16384, 100, true), &selection)
            .expect("a plan");
        let env = env_contents(&plan);
        assert!(env.contains("PUBLIC_BASE_URL=https://new.example"), "{env}");
        assert!(
            !env.contains("PUBLIC_BASE_URL=https://old.example"),
            "{env}"
        );
        assert!(env.contains("CORS_ORIGIN=https://app.example"), "{env}");
    }

    #[test]
    fn a_shape_change_rebuilds_the_old_shapes_values_and_names_them() {
        let dir = temp("shape-change");
        let target = target(&dir);
        std::fs::write(
            dir.join("marula.env"),
            "MARULA_ALL_IN_ONE=1\nQUEUE_IDLE_MS=60000\nPUBLIC_BASE_URL=https://marula.example\n",
        )
        .expect("an all-in-one env");

        // No --profile in this plan: the env file says all-in-one, and this
        // selection deliberately asks for split.
        let plan = target
            .plan(&facts(8, 16384, 100, true), &Selection::new("split", &dir))
            .expect("a plan");
        let env = env_contents(&plan);
        assert!(!env.contains("MARULA_ALL_IN_ONE=1"), "{env}");
        assert!(!env.contains("QUEUE_IDLE_MS=60000"), "{env}");
        assert!(
            env.contains("PUBLIC_BASE_URL=https://marula.example"),
            "{env}"
        );
        let note = plan
            .notes
            .iter()
            .find(|note| note.contains("shape changes from all-in-one to split"))
            .expect("the shape change is named");
        assert!(note.contains("QUEUE_IDLE_MS"), "{note}");
    }

    #[test]
    fn a_lever_this_build_no_longer_publishes_is_kept_and_named() {
        let dir = temp("unknown-lever");
        let target = target(&dir);
        std::fs::write(
            dir.join("marula.env"),
            "FUTURE_LEVER=on\nFUTURE_API_KEY=abcdefghij\n",
        )
        .expect("an existing env");

        let plan = target
            .plan(&facts(8, 16384, 100, true), &Selection::new("split", &dir))
            .expect("a plan");
        assert!(env_contents(&plan).contains("FUTURE_LEVER=on"));
        assert!(
            plan.notes.iter().any(|note| note.contains("FUTURE_LEVER")),
            "{:?}",
            plan.notes
        );
        // The build cannot classify an unknown name, so it masks it rather than
        // print what may be a token.
        let rendered = plan.render();
        assert!(rendered.contains("FUTURE_API_KEY=****"), "{rendered}");
        assert!(!rendered.contains("abcdefghij"), "{rendered}");
    }

    #[test]
    fn a_password_rotation_rebuilds_the_urls_that_carry_it() {
        let dir = temp("rotate-password");
        let target = target(&dir);
        std::fs::write(
            dir.join("marula.env"),
            "MARULA_APP_PASSWORD=oldpassword\n\
             DATABASE_URL=postgres://marula_app:oldpassword@postgres:5432/marula\n\
             MARULA_LISTEN_DATABASE_URL=postgres://marula_app:oldpassword@postgres:5432/marula\n",
        )
        .expect("an existing env");

        let mut selection = Selection::new("split", &dir);
        selection
            .set("MARULA_APP_PASSWORD=newpassword")
            .expect("a URL-safe password");
        let plan = target
            .plan(&facts(8, 16384, 100, true), &selection)
            .expect("a plan");
        let env = env_contents(&plan);
        assert!(
            env.contains("DATABASE_URL=postgres://marula_app:newpassword@postgres:5432/marula"),
            "{env}"
        );
        assert!(
            env.contains(
                "MARULA_LISTEN_DATABASE_URL=postgres://marula_app:newpassword@postgres:5432/marula"
            ),
            "{env}"
        );
        assert!(!env.contains("oldpassword"), "{env}");
    }

    #[test]
    fn a_pooled_install_keeps_the_pooler() {
        let dir = temp("pooled-url");
        let target = target(&dir);
        std::fs::write(
            dir.join("marula.env"),
            "MARULA_APP_DATABASE_URL=postgres://marula_app:secret@pgbouncer:6432/marula\n",
        )
        .expect("an existing env");

        let plan = target
            .plan(&facts(8, 16384, 100, true), &Selection::new("split", &dir))
            .expect("a plan");
        let args = plan
            .steps
            .iter()
            .find_map(|step| match &step.kind {
                StepKind::Run { program, args }
                    if program == "docker" && args.iter().any(|arg| arg == "up") =>
                {
                    Some(args.clone())
                }
                _ => None,
            })
            .expect("a run step");
        assert!(
            args.windows(2).any(|pair| pair == ["--profile", "pooler"]),
            "the plan starts the pooler: {args:?}"
        );
        for service in ["pgbouncer", "pooler-auth"] {
            assert!(
                args.iter().any(|arg| arg == service),
                "{service} is started: {args:?}"
            );
        }
        assert_eq!(
            plan.notes.len(),
            1,
            "the only note is the preserved cache default: {:?}",
            plan.notes
        );
        assert!(
            plan.notes[0].contains("MARULA_DB_STATEMENT_CACHE"),
            "{:?}",
            plan.notes
        );
        let env = env_contents(&plan);
        assert!(
            env.contains("MARULA_DB_STATEMENT_CACHE=0"),
            "the pooled install keeps the old cache default: {env}"
        );
        // The operator's restart policy applies to the pooler too; the one-shot
        // that renders its auth file never gets one.
        let restart = plan
            .writes()
            .into_iter()
            .find(|(path, _)| path.ends_with("marula.restart.yml"))
            .map(|(_, contents)| contents)
            .expect("the restart override");
        assert!(restart.contains("pgbouncer:"), "{restart}");
        assert!(!restart.contains("pooler-auth:"), "{restart}");
    }

    #[test]
    fn a_pooled_rotation_renders_and_restarts_the_pooler_before_the_start() {
        let dir = temp("pooled-rotation");
        let target = target(&dir);
        std::fs::write(
            dir.join("marula.env"),
            "MARULA_APP_PASSWORD=oldpassword\n\
             MARULA_APP_DATABASE_URL=postgres://marula_app:oldpassword@pgbouncer:6432/marula\n",
        )
        .expect("an existing env");

        let mut selection = Selection::new("split", &dir);
        selection
            .set("MARULA_APP_PASSWORD=newpassword")
            .expect("a URL-safe password");
        let plan = target
            .plan(&facts(8, 16384, 100, true), &selection)
            .expect("a plan");

        let render = plan
            .steps
            .iter()
            .position(|step| {
                matches!(
                    &step.kind,
                    StepKind::Run { args, .. }
                        if args.len() >= 2
                            && args[args.len() - 2] == "--rm"
                            && args[args.len() - 1] == "pooler-auth"
                )
            })
            .expect("the auth file is rendered from the new password");
        let restart = plan
            .steps
            .iter()
            .position(|step| {
                matches!(
                    &step.kind,
                    StepKind::Run { args, .. }
                        if args.len() >= 2
                            && args[args.len() - 2] == "restart"
                            && args[args.len() - 1] == "pgbouncer"
                )
            })
            .expect("the pooler is restarted after the auth file changes");
        let started = plan
            .steps
            .iter()
            .position(|step| match &step.kind {
                StepKind::Run { args, .. } => args.contains(&"up".to_string()),
                StepKind::WriteFile { .. } | StepKind::CreateDir { .. } => false,
            })
            .expect("an up step");
        assert!(
            render < restart && restart < started,
            "the auth file is rendered, the pooler reloads it, and only then does the start wait \
             on clients: render {render}, restart {restart}, up {started}"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_pooled_install_restarts_the_pooler_when_the_tls_switch_changes() {
        // `pooler-config` rewrites the ini with the TLS block when the switch
        // changes, and a running PgBouncer keeps the config it loaded at start.
        // The credentials do not change here, so only a fingerprint that covers
        // the switch makes the plan restart it.
        let dir = temp("pooled-tls-toggle");
        let target = target(&dir);
        std::fs::write(
            dir.join("marula.env"),
            "POSTGRES_PASSWORD=ownersecret\n\
             MARULA_APP_PASSWORD=appsecret\n\
             MARULA_POSTGRES_SSL=off\n\
             MARULA_APP_DATABASE_URL=postgres://marula_app:appsecret@pgbouncer:6432/marula\n",
        )
        .expect("an existing env");
        let old: BTreeMap<String, String> = [
            ("POSTGRES_PASSWORD", "ownersecret"),
            ("MARULA_APP_PASSWORD", "appsecret"),
            ("MARULA_POSTGRES_SSL", "off"),
        ]
        .into_iter()
        .map(|(name, value)| (name.to_string(), value.to_string()))
        .collect();
        std::fs::write(
            dir.join(crate::install::POOLER_MARKER),
            pooler_fingerprint(&old).expect("the marker the last apply wrote"),
        )
        .expect("the marker");

        let mut selection = Selection::new("split", &dir);
        selection.set("MARULA_POSTGRES_SSL=on").expect("a boolean");
        let plan = target
            .plan(&facts(8, 16384, 100, true), &selection)
            .expect("a plan");

        let copied = plan
            .steps
            .iter()
            .position(|step| {
                matches!(
                    &step.kind,
                    StepKind::Run { args, .. }
                        if args.len() >= 2
                            && args[args.len() - 2] == "--rm"
                            && args[args.len() - 1] == "postgres-tls"
                )
            })
            .expect("the leaves are copied before the pooler reads them");
        let render = plan
            .steps
            .iter()
            .position(|step| {
                matches!(
                    &step.kind,
                    StepKind::Run { args, .. }
                        if args.len() >= 2
                            && args[args.len() - 2] == "--rm"
                            && args[args.len() - 1] == "pooler-config"
                )
            })
            .expect("the config is rendered with the new switch");
        let restart = plan
            .steps
            .iter()
            .position(|step| {
                matches!(
                    &step.kind,
                    StepKind::Run { args, .. }
                        if args.last().map(String::as_str) == Some("pgbouncer")
                            && args.iter().any(|arg| arg == "restart")
                )
            })
            .expect("the switch change restarts the pooler");
        let started = plan
            .steps
            .iter()
            .position(|step| matches!(&step.kind, StepKind::Run { args, .. } if args.contains(&"up".to_string())))
            .expect("an up step");
        assert!(
            copied < render && render < restart && restart < started,
            "the leaves are copied, the config is rendered, the pooler reloads it, and only then \
             does the start wait on clients: copy {copied}, render {render}, restart {restart}, up \
             {started}"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn an_ordinary_pooled_reapply_does_not_restart_the_pooler() {
        let dir = temp("pooled-no-rotation");
        let target = target(&dir);
        std::fs::write(
            dir.join("marula.env"),
            "POSTGRES_PASSWORD=ownerpassword\n\
             MARULA_APP_PASSWORD=oldpassword\n\
             MARULA_APP_DATABASE_URL=postgres://marula_app:oldpassword@pgbouncer:6432/marula\n",
        )
        .expect("an existing env");
        // The marker records what PgBouncer loaded. A matching marker means the
        // previous apply finished, so an ordinary re-apply has nothing to do.
        std::fs::write(
            dir.join("marula.pooler-auth"),
            format!("{}\n", pooler_marker("ownerpassword", "oldpassword")),
        )
        .expect("the fingerprint");

        let plan = target
            .plan(&facts(8, 16384, 100, true), &Selection::new("split", &dir))
            .expect("a plan");
        assert!(
            !plan.steps.iter().any(|step| matches!(
                &step.kind,
                StepKind::Run { args, .. } if args.iter().any(|arg| arg == "restart")
            )),
            "an unchanged password adds no restart: {:?}",
            plan.steps
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_rollback_leaves_no_fingerprint_so_the_next_plan_restarts_the_pooler() {
        let dir = temp("pooled-rollback");
        let target = target(&dir);
        std::fs::write(
            dir.join("marula.env"),
            "POSTGRES_PASSWORD=ownerpassword\n\
             MARULA_APP_PASSWORD=oldpassword\n\
             MARULA_APP_DATABASE_URL=postgres://marula_app:oldpassword@pgbouncer:6432/marula\n",
        )
        .expect("an existing env");
        std::fs::write(
            dir.join("marula.pooler-auth"),
            format!("{}\n", pooler_marker("ownerpassword", "oldpassword")),
        )
        .expect("the fingerprint");
        let plan = target
            .plan(&facts(8, 16384, 100, true), &Selection::new("split", &dir))
            .expect("a plan");
        let backup = crate::update::backup(&dir, "0.9.0", &plan).expect("a backup");

        // The failed update restarted PgBouncer with the new password before
        // something else failed; the rollback restores the env but cannot
        // unload the credentials the running pooler holds.
        std::fs::write(dir.join("marula.pooler-auth"), "new credentials\n").expect("rotate");
        crate::update::restore(&backup).expect("restore");
        assert!(
            !dir.join("marula.pooler-auth").exists(),
            "the rollback leaves no fingerprint to trust"
        );

        let retry = target
            .plan(&facts(8, 16384, 100, true), &Selection::new("split", &dir))
            .expect("a retry plan");
        assert!(
            retry.steps.iter().any(|step| matches!(
                &step.kind,
                StepKind::Run { args, .. } if args.iter().any(|arg| arg == "restart")
            )),
            "with no fingerprint, the next plan restarts PgBouncer: {:?}",
            retry.steps
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_split_install_changing_to_all_in_one_stops_the_old_worker() {
        let dir = temp("stop-worker");
        let target = target(&dir);
        std::fs::write(
            dir.join("marula.env"),
            "PUBLIC_BASE_URL=https://marula.example\n",
        )
        .expect("an existing env");
        let record = crate::install::record::InstallRecord::new(
            &dir,
            "split",
            "compose",
            deploy::descriptor().core_version,
            ImageSource::Build,
            RestartPolicy::UnlessStopped,
            &dir.join("docker-compose.yml"),
            BTreeMap::new(),
        );
        std::fs::write(dir.join(record::FILE_NAME), record.to_json().expect("json"))
            .expect("the record");

        let plan = target
            .plan(
                &facts(8, 16384, 100, true),
                &Selection::new("all-in-one", &dir),
            )
            .expect("a plan");
        let stop = plan
            .steps
            .iter()
            .position(|step| {
                matches!(
                    &step.kind,
                    StepKind::Run { args, .. }
                        if args.len() >= 2
                            && args[args.len() - 2] == "stop"
                            && args[args.len() - 1] == "worker"
                )
            })
            .expect("the old worker is stopped");
        let started = plan
            .steps
            .iter()
            .position(|step| {
                matches!(
                    &step.kind,
                    StepKind::Run { args, .. } if args.contains(&"up".to_string())
                )
            })
            .expect("an up step");
        assert!(
            stop < started,
            "the port is freed before the new shape starts"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_fresh_all_in_one_install_does_not_stop_a_worker() {
        let dir = temp("fresh-all-in-one");
        let target = target(&dir);
        let plan = target
            .plan(
                &facts(8, 16384, 100, true),
                &Selection::new("all-in-one", &dir),
            )
            .expect("a plan");
        assert!(
            !plan.steps.iter().any(|step| matches!(
                &step.kind,
                StepKind::Run { args, .. } if args.iter().any(|arg| arg == "worker")
            )),
            "a fresh install has no worker to stop: {:?}",
            plan.steps
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_url_to_another_pooler_host_does_not_start_this_one() {
        let dir = temp("external-pooler");
        let target = target(&dir);
        std::fs::write(
            dir.join("marula.env"),
            "MARULA_APP_DATABASE_URL=postgres://marula_app:secret@external-pgbouncer:6432/marula\n",
        )
        .expect("an existing env");

        let plan = target
            .plan(&facts(8, 16384, 100, true), &Selection::new("split", &dir))
            .expect("a plan");
        assert!(
            !plan.steps.iter().any(|step| matches!(
                &step.kind,
                StepKind::Run { args, .. } if args.iter().any(|arg| arg == "pgbouncer")
            )),
            "a different host is not this stack's pooler: {:?}",
            plan.steps
        );
    }

    #[test]
    fn leaving_all_in_one_stops_the_api_before_the_split_worker_starts() {
        let dir = temp("leave-all-in-one");
        let target = target(&dir);
        std::fs::write(dir.join("marula.env"), "MARULA_ALL_IN_ONE=1\n").expect("an all-in-one env");
        let record = crate::install::record::InstallRecord::new(
            &dir,
            "all-in-one",
            "compose",
            deploy::descriptor().core_version,
            ImageSource::Build,
            RestartPolicy::UnlessStopped,
            &dir.join("docker-compose.yml"),
            BTreeMap::new(),
        );
        std::fs::write(dir.join(record::FILE_NAME), record.to_json().expect("json"))
            .expect("the record");

        let plan = target
            .plan(&facts(8, 16384, 100, true), &Selection::new("split", &dir))
            .expect("a plan");
        let stop = plan
            .steps
            .iter()
            .position(|step| {
                matches!(
                    &step.kind,
                    StepKind::Run { args, .. }
                        if args.len() >= 2
                            && args[args.len() - 2] == "stop"
                            && args[args.len() - 1] == "core-api"
                )
            })
            .expect("the old API is stopped");
        let started = plan
            .steps
            .iter()
            .position(|step| {
                matches!(
                    &step.kind,
                    StepKind::Run { args, .. } if args.contains(&"up".to_string())
                )
            })
            .expect("an up step");
        assert!(stop < started, "port 8082 is freed before the split stack");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_pooled_url_on_a_shape_that_does_not_dial_it_is_named() {
        let dir = temp("pooled-unused");
        let target = target(&dir);
        std::fs::write(
            dir.join("marula.env"),
            "MARULA_ALL_IN_ONE=1\n\
             MARULA_APP_DATABASE_URL=postgres://marula_app:secret@pgbouncer:6432/marula\n",
        )
        .expect("an existing env");

        let plan = target
            .plan(
                &facts(8, 16384, 100, true),
                &Selection::new("all-in-one", &dir),
            )
            .expect("a plan");
        let note = plan
            .notes
            .iter()
            .find(|note| note.contains("MARULA_APP_DATABASE_URL"))
            .expect("the unused pooled URL is named");
        assert!(note.contains("all-in-one overlay"), "{note}");
        assert!(note.contains("not started"), "{note}");
        assert!(note.contains("split shape"), "the remedy is named: {note}");
    }

    #[test]
    fn a_record_this_build_cannot_read_is_refused() {
        let dir = temp("bad-record");
        let target = target(&dir);
        std::fs::write(dir.join("marula.env"), "A=1\n").expect("an env");
        std::fs::write(dir.join("install.json"), "{ not json").expect("a broken record");

        let error = target
            .plan(&facts(8, 16384, 100, true), &Selection::new("split", &dir))
            .expect_err("a broken record is not guessed over");
        assert!(error.to_string().contains("cannot read"), "{error}");
    }

    #[test]
    fn a_small_host_is_refused_by_the_floors_it_misses() {
        let dir = std::env::temp_dir().join(format!("marula-plan-{}", uuid::Uuid::now_v7()));
        let target = target(&dir);
        let selection = Selection::new("split", &dir);
        let error = target
            .plan(&facts(2, 1024, 5, true), &selection)
            .expect_err("a two-core box cannot run split");
        let message = error.to_string();
        assert!(message.contains("cores"), "{message}");
        assert!(message.contains("memory"), "{message}");
        assert!(message.contains("disk"), "{message}");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn the_plan_writes_one_env_file_and_runs_compose_with_it() {
        let dir = std::env::temp_dir().join(format!("marula-plan-{}", uuid::Uuid::now_v7()));
        let target = target(&dir);
        let selection = Selection::new("all-in-one", &dir);
        let plan = target
            .plan(&facts(8, 16384, 100, true), &selection)
            .expect("an eight-core box fits");

        let writes = plan.writes();
        let env_write = writes
            .iter()
            .position(|(path, _)| path.ends_with("marula.env"))
            .expect("the env file is written");
        let restart_write = writes
            .iter()
            .position(|(path, _)| path.ends_with("marula.restart.yml"))
            .expect("the restart override is written");
        let record_write = writes
            .iter()
            .position(|(path, _)| path.ends_with("install.json"))
            .expect("the install record is written");
        assert!(env_write < restart_write && restart_write < record_write);
        assert!(writes.iter().any(|(path, _)| {
            path.file_name()
                .and_then(|name| name.to_str())
                .is_some_and(|name| {
                    name.starts_with("marula-tls-renew-") && name.ends_with(".timer")
                })
        }));
        assert!(writes
            .iter()
            .any(|(path, _)| path.ends_with("tls/schedule.json")));
        assert_eq!(
            writes
                .iter()
                .filter(|(path, _)| {
                    let text = path.display().to_string();
                    text.ends_with("marula.env")
                        || text.ends_with("marula.restart.yml")
                        || text.ends_with("install.json")
                })
                .count(),
            3,
            "the env file, the restart override and the install record"
        );
        assert!(
            writes
                .last()
                .is_some_and(|(path, _)| path.ends_with(crate::install::record::FILE_NAME)),
            "the record is written last: {:?}",
            writes.last().map(|(path, _)| path)
        );
        let env_text = &writes[env_write].1;
        assert!(
            env_text.contains("MARULA_ALL_IN_ONE=1"),
            "the profile's presets are in the file"
        );
        assert!(
            env_text.contains("# "),
            "every written lever carries its consequence"
        );

        let run = plan
            .steps
            .iter()
            .find_map(|step| match &step.kind {
                StepKind::Run { program, args } if program == "docker" => Some(args.clone()),
                _ => None,
            })
            .expect("a run step");
        assert!(
            run.contains(&"--wait".to_string()),
            "apply waits for health"
        );
        assert!(run.contains(&"--env-file".to_string()));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[cfg(unix)]
    #[test]
    fn the_files_the_plan_writes_are_owner_only() {
        use std::os::unix::fs::PermissionsExt;

        let dir = std::env::temp_dir().join(format!("marula-mode-{}", uuid::Uuid::now_v7()));
        let path = dir.join("install.json");
        write_file(&path, "{}\n").expect("write");
        let mode = std::fs::metadata(&path)
            .expect("metadata")
            .permissions()
            .mode()
            & 0o777;
        assert_eq!(mode, 0o600, "the record is owner-only");
        // The write goes through a temporary file and is renamed into place, so
        // nothing with the temporary name is left behind.
        let leftovers: Vec<_> = std::fs::read_dir(&dir)
            .expect("read the directory")
            .filter_map(Result::ok)
            .map(|entry| entry.file_name().to_string_lossy().to_string())
            .filter(|name| name.contains(".tmp"))
            .collect();
        assert!(
            leftovers.is_empty(),
            "temporary files remain: {leftovers:?}"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn rewriting_a_file_replaces_it_whole() {
        let dir = std::env::temp_dir().join(format!("marula-rewrite-{}", uuid::Uuid::now_v7()));
        let path = dir.join("marula.env");
        write_file(&path, "A=1\nB=2\n").expect("first write");
        write_file(&path, "C=3\n").expect("second write");
        assert_eq!(
            std::fs::read_to_string(&path).expect("read"),
            "C=3\n",
            "the new bytes are the whole file, not appended to the old"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn an_update_records_the_version_the_release_names() {
        let dir = std::env::temp_dir().join(format!("marula-version-{}", uuid::Uuid::now_v7()));
        let target = target(&dir).with_version("0.11.0");
        let plan = target
            .plan(
                &facts(8, 16384, 100, true),
                &Selection::new("all-in-one", &dir),
            )
            .expect("a plan");
        let contents = plan
            .writes()
            .into_iter()
            .find(|(path, _)| path.ends_with(crate::install::record::FILE_NAME))
            .map(|(_, contents)| contents)
            .expect("a record step");
        let record: crate::install::record::InstallRecord =
            serde_json::from_str(contents).expect("the record parses");
        assert_eq!(
            record.version, "0.11.0",
            "the record names the release the update applies, not the older binary"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn the_install_record_is_written_after_the_stack_starts() {
        let dir = std::env::temp_dir().join(format!("marula-plan-{}", uuid::Uuid::now_v7()));
        let target = target(&dir);
        let plan = target
            .plan(
                &facts(8, 16384, 100, true),
                &Selection::new("all-in-one", &dir),
            )
            .expect("a plan");

        let record_index = plan
            .steps
            .iter()
            .position(|step| {
                matches!(
                    &step.kind,
                    StepKind::WriteFile { path, .. }
                        if path.ends_with(crate::install::record::FILE_NAME)
                )
            })
            .expect("a record step");
        let run_index = plan
            .steps
            .iter()
            .rposition(|step| matches!(&step.kind, StepKind::Run { .. }))
            .expect("a run step");
        assert!(
            record_index > run_index,
            "the record must follow the stack start, not precede it"
        );

        let contents = match &plan.steps[record_index].kind {
            StepKind::WriteFile { contents, .. } => contents,
            StepKind::Run { .. } | StepKind::CreateDir { .. } => {
                unreachable!("the record is a write")
            }
        };
        let record: crate::install::record::InstallRecord =
            serde_json::from_str(contents).expect("the record parses");
        assert_eq!(record.profile, "all-in-one");
        assert_eq!(record.version.as_str(), deploy::descriptor().core_version);
        assert!(
            record.files.contains_key("marula.env"),
            "the env file is owned: {:?}",
            record.files
        );
        assert!(
            !record.files.contains_key(crate::install::record::FILE_NAME),
            "the record does not hash itself"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn an_all_in_one_plan_names_its_overlay_and_a_split_plan_does_not() {
        let dir = std::env::temp_dir().join(format!("marula-plan-{}", uuid::Uuid::now_v7()));
        let target = target(&dir);
        // The overlay ships beside the base file; the test creates the same
        // shape so the plan's existence rule is what decides.
        std::fs::write(dir.join("docker-compose.all-in-one.yml"), "services: {}\n")
            .expect("overlay");

        let all_in_one = target
            .plan(
                &facts(8, 16384, 100, true),
                &Selection::new("all-in-one", &dir),
            )
            .expect("a plan");
        let args = all_in_one
            .steps
            .iter()
            .find_map(|step| match &step.kind {
                StepKind::Run { program, args } if program == "docker" => Some(args.clone()),
                _ => None,
            })
            .expect("a run step");
        assert!(
            args.iter()
                .any(|arg| arg.ends_with("docker-compose.all-in-one.yml")),
            "the all-in-one plan must run its overlay: {args:?}"
        );

        let split = target
            .plan(&facts(8, 16384, 100, true), &Selection::new("split", &dir))
            .expect("a plan");
        let split_args = split
            .steps
            .iter()
            .find_map(|step| match &step.kind {
                StepKind::Run { program, args } if program == "docker" => Some(args.clone()),
                _ => None,
            })
            .expect("a run step");
        assert_eq!(
            split_args.iter().filter(|arg| *arg == "-f").count(),
            2,
            "split runs the base file and the generated restart override: {split_args:?}"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn an_all_in_one_plan_starts_the_services_that_override_names() {
        let dir = std::env::temp_dir().join(format!("marula-plan-{}", uuid::Uuid::now_v7()));
        let target = target(&dir);
        let plan = target
            .plan(
                &facts(8, 16384, 100, true),
                &Selection::new("all-in-one", &dir),
            )
            .expect("a plan");
        let args = plan
            .steps
            .iter()
            .find_map(|step| match &step.kind {
                StepKind::Run { program, args } if program == "docker" => Some(args.clone()),
                _ => None,
            })
            .expect("a run step");
        assert!(
            !args.iter().any(|arg| arg == "worker"),
            "all-in-one must not start the split worker: the loops live in core-api: {args:?}"
        );
        for named in ["core-api", "postgres", "redis", "migrate", "web"] {
            assert!(
                args.iter().any(|arg| arg == named),
                "{named} is missing: {args:?}"
            );
        }

        let split = target
            .plan(&facts(8, 16384, 100, true), &Selection::new("split", &dir))
            .expect("a plan");
        let split_args = split
            .steps
            .iter()
            .find_map(|step| match &step.kind {
                StepKind::Run { program, args } if program == "docker" => Some(args.clone()),
                _ => None,
            })
            .expect("a run step");
        // The split shape dials Postgres directly: the pooler is the opt-in
        // compose profile, so a default install that started it would be
        // starting a service the profile never asked for.
        for named in ["core-api", "worker", "migrate", "web"] {
            assert!(
                split_args.iter().any(|arg| arg == named),
                "{named} is missing from the split plan: {split_args:?}"
            );
        }
        assert!(
            !split_args.iter().any(|arg| arg == "pgbouncer"),
            "the pooler is opt-in and must not start by default: {split_args:?}"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn an_unknown_lever_is_refused_before_anything_is_written() {
        let dir = std::env::temp_dir().join(format!("marula-plan-{}", uuid::Uuid::now_v7()));
        let target = target(&dir);
        let mut selection = Selection::new("all-in-one", &dir);
        selection.set("MARULA_NOT_A_LEVER=1").expect("parsed");
        let error = target
            .plan(&facts(8, 16384, 100, true), &selection)
            .expect_err("an unpublished lever is refused");
        assert!(matches!(error, PlanError::UnknownLever { .. }));
        assert!(!dir.exists() || !dir.join("marula.env").exists());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_host_without_docker_is_refused_by_the_target_not_the_plan() {
        let dir = std::env::temp_dir().join(format!("marula-plan-{}", uuid::Uuid::now_v7()));
        let target = target(&dir);
        let error = target
            .available(&facts(8, 16384, 100, false))
            .expect_err("no docker, no compose target");
        assert!(error.to_string().contains("Docker"));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn the_recommendation_prefers_split_and_names_what_all_in_one_saves() {
        let desc = deploy::descriptor();
        let big = recommend(&desc, &facts(8, 16384, 100, true));
        assert_eq!(big.profile.as_deref(), Some("split"));
        assert!(big.embedding_fits);

        // Eight cores and 16 GB clear both profiles; the smaller profile exists
        // for a box that cannot host the split shape's services independently.
        let small = recommend(&desc, &facts(4, 8192, 100, true));
        assert_eq!(
            small.profile.as_deref(),
            Some("split"),
            "split's floors are met, so the shipped topology wins"
        );

        // Thirty gigabytes is below split's disk floor, so the one-process
        // shape is the answer even though split's cores and memory are met.
        let low_disk = recommend(&desc, &facts(4, 8192, 30, true));
        assert_eq!(low_disk.profile.as_deref(), Some("all-in-one"));

        let none = recommend(&desc, &facts(1, 512, 2, true));
        assert_eq!(none.profile, None);
        let shortfall = none.shortfall.expect("a shortfall is reported");
        assert!(shortfall.needs.iter().any(|need| need.contains("cores")));
    }

    #[test]
    fn the_restart_policy_is_written_for_the_services_that_stay_up() {
        let dir = std::env::temp_dir().join(format!("marula-restart-{}", uuid::Uuid::now_v7()));
        let target = target(&dir);
        let mut selection = Selection::new("split", &dir);
        selection.restart = RestartPolicy::No;
        let plan = target
            .plan(&facts(8, 16384, 100, true), &selection)
            .expect("a plan");
        let restart = plan
            .writes()
            .into_iter()
            .find(|(path, _)| path.ends_with("marula.restart.yml"))
            .expect("the restart override");
        assert!(restart.1.contains("core-api:"), "{}", restart.1);
        assert!(restart.1.contains("worker:"), "{}", restart.1);
        assert!(restart.1.contains("web:"), "{}", restart.1);
        assert!(
            restart.1.contains("http-proxy:"),
            "the enabled HTTP proxy keeps the stack's restart policy: {}",
            restart.1
        );
        assert!(restart.1.contains("restart: no"), "{}", restart.1);
        assert!(
            !restart.1.contains("migrate:"),
            "a one-shot is never given a restart policy: {}",
            restart.1
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_mirror_image_override_is_accepted_and_written() {
        let dir = std::env::temp_dir().join(format!("marula-mirror-{}", uuid::Uuid::now_v7()));
        let target = target(&dir);
        let mut selection = Selection::new("all-in-one", &dir);
        selection
            .set("MARULA_IMAGE_PGVECTOR=mirror.example/pgvector:0.8-pg18")
            .expect("a mirror image is a published override");

        let plan = target
            .plan(&facts(8, 16384, 100, true), &selection)
            .expect("a plan");
        let env = plan
            .writes()
            .into_iter()
            .find(|(path, _)| path.ends_with("marula.env"))
            .expect("the env file");
        assert!(
            env.1
                .contains("MARULA_IMAGE_PGVECTOR=mirror.example/pgvector:0.8-pg18"),
            "the mirror override is written: {}",
            env.1
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_mirror_image_in_the_existing_env_survives_a_re_apply() {
        let dir = std::env::temp_dir().join(format!("marula-mirror-{}", uuid::Uuid::now_v7()));
        let target = target(&dir);
        std::fs::write(
            dir.join("marula.env"),
            "MARULA_IMAGE_PGVECTOR=mirror.example/pgvector:0.8-pg18\n",
        )
        .expect("an existing env");

        let plan = target
            .plan(
                &facts(8, 16384, 100, true),
                &Selection::new("all-in-one", &dir),
            )
            .expect("a plan");
        let env = plan
            .writes()
            .into_iter()
            .find(|(path, _)| path.ends_with("marula.env"))
            .expect("the env file");
        assert!(
            env.1
                .contains("MARULA_IMAGE_PGVECTOR=mirror.example/pgvector:0.8-pg18"),
            "a re-apply keeps the operator's mirror: {}",
            env.1
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_registry_install_pins_digests_and_stops_compose_building() {
        let dir = std::env::temp_dir().join(format!("marula-images-{}", uuid::Uuid::now_v7()));
        let target = target(&dir);
        let mut selection = Selection::new("split", &dir);
        selection.images = ImageSource::Registry;
        selection.image_base = Some("ghcr.io/marulahq/marula".to_string());
        for service in ["core-api", "worker", "migrate", "web"] {
            selection.image_digests.insert(
                service.to_string(),
                "sha256:1111111111111111111111111111111111111111111111111111111111111111"
                    .to_string(),
            );
        }
        let plan = target
            .plan(&facts(8, 16384, 100, true), &selection)
            .expect("a plan");
        let images = plan
            .writes()
            .into_iter()
            .find(|(path, _)| path.ends_with("marula.images.yml"))
            .expect("the images override");
        assert!(
            images
                .1
                .contains("image: ghcr.io/marulahq/marula-core-api@sha256:1111"),
            "{}",
            images.1
        );
        assert!(
            images.1.matches("build: !reset null").count() == 4,
            "every pinned service drops its build, migrate included: {}",
            images.1
        );
        assert!(
            images
                .1
                .contains("image: ghcr.io/marulahq/marula-migrate@sha256:1111"),
            "the one-shot migration image is pinned too: {}",
            images.1
        );
        assert!(images.1.contains("pull_policy: always"), "{}", images.1);

        // The record is what the next run reads, so the image decisions travel
        // with it. Without them, an update of a registry install would plan a
        // build and pull nothing.
        let record = plan
            .writes()
            .into_iter()
            .find(|(path, _)| path.ends_with("install.json"))
            .expect("the install record")
            .1;
        assert!(
            record.contains("\"image_base\": \"ghcr.io/marulahq/marula\""),
            "{record}"
        );
        assert!(record.contains("\"core-api\": \"sha256:1111"), "{record}");
        assert!(record.contains("\"images\": \"registry\""), "{record}");

        let args = plan
            .steps
            .iter()
            .find_map(|step| match &step.kind {
                StepKind::Run { program, args } if program == "docker" => Some(args.clone()),
                _ => None,
            })
            .expect("a run step");
        assert!(
            args.iter().any(|arg| arg.ends_with("marula.images.yml")),
            "{args:?}"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_registry_install_without_a_digest_names_the_service_it_cannot_pin() {
        let dir = std::env::temp_dir().join(format!("marula-images-{}", uuid::Uuid::now_v7()));
        let target = target(&dir);
        let mut selection = Selection::new("split", &dir);
        selection.images = ImageSource::Registry;
        selection.image_base = Some("ghcr.io/marulahq/marula".to_string());
        selection
            .image_digests
            .insert("core-api".to_string(), "sha256:22".to_string());
        let refused = target
            .plan(&facts(8, 16384, 100, true), &selection)
            .expect_err("a missing digest is a refusal");
        let message = refused.to_string();
        assert!(
            message.contains("worker") || message.contains("web"),
            "{message}"
        );

        let mut no_base = Selection::new("split", &dir);
        no_base.images = ImageSource::Registry;
        let refused = target
            .plan(&facts(8, 16384, 100, true), &no_base)
            .expect_err("a registry install needs a base");
        assert!(refused.to_string().contains("image-base"), "{refused}");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn every_compose_command_names_the_project_it_plans_for() {
        let dir = temp("project-name");
        let target = target(&dir).with_project("staged");
        let plan = target
            .plan(&facts(8, 16384, 100, true), &Selection::new("split", &dir))
            .expect("a plan");

        let runs: Vec<&Vec<String>> = plan
            .steps
            .iter()
            .filter_map(|step| match &step.kind {
                StepKind::Run { program, args } if program == "docker" => Some(args),
                _ => None,
            })
            .collect();
        assert!(!runs.is_empty(), "{:?}", plan.steps);
        for args in runs {
            assert!(
                args.windows(2)
                    .any(|pair| pair == ["--project-name", "staged"]),
                "an inherited COMPOSE_PROJECT_NAME must not decide the project: {args:?}"
            );
        }
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn the_record_names_the_project_the_plan_starts() {
        let dir = temp("record-project");
        let staged = target(&dir).with_project("staged");
        let plan = staged
            .plan(&facts(8, 16384, 100, true), &Selection::new("split", &dir))
            .expect("a plan");
        let record = plan
            .writes()
            .into_iter()
            .find(|(path, _)| path.ends_with(crate::install::record::FILE_NAME))
            .map(|(_, contents)| contents)
            .expect("the install record");
        assert!(
            record.contains("\"compose_project\": \"staged\""),
            "the record names the project the plan started: {record}"
        );

        let default = self::target(&dir);
        let plan = default
            .plan(&facts(8, 16384, 100, true), &Selection::new("split", &dir))
            .expect("a plan");
        let record = plan
            .writes()
            .into_iter()
            .find(|(path, _)| path.ends_with(crate::install::record::FILE_NAME))
            .map(|(_, contents)| contents)
            .expect("the install record");
        assert!(
            record.contains("\"compose_project\": \"marula\""),
            "the shipped project stays the default: {record}"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_one_off_container_does_not_decide_a_service_readiness() {
        let mut states = BTreeMap::new();
        // Compose names a `compose run` container `<project>-<service>-run-<id>`
        // and reports the service name in `Service`, so an exited one-off would
        // otherwise overwrite the real service's row.
        readiness_row(
            &serde_json::json!({
                "Name": "marula-core-api-run-abc123",
                "Service": "core-api",
                "State": "exited",
                "Health": "",
            }),
            &mut states,
        );
        readiness_row(
            &serde_json::json!({
                "Name": "marula-core-api-1",
                "Service": "core-api",
                "State": "running",
                "Health": "healthy",
            }),
            &mut states,
        );
        assert_eq!(states.get("core-api").map(String::as_str), Some("running"));

        let mut unhealthy = BTreeMap::new();
        readiness_row(
            &serde_json::json!({
                "Name": "marula-redis-1",
                "Service": "redis",
                "State": "running",
                "Health": "unhealthy",
            }),
            &mut unhealthy,
        );
        assert_eq!(
            unhealthy.get("redis").map(String::as_str),
            Some("unhealthy")
        );
    }

    #[test]
    fn a_project_name_compose_would_not_accept_is_not_a_project_name() {
        for name in ["", " ", "-staged", "Staged", "staged one", "../staged"] {
            assert!(!valid_project(name), "{name:?} is refused");
        }
        for name in ["marula", "staged-1", "staged_1", "marula2"] {
            assert!(valid_project(name), "{name:?} is accepted");
        }
    }

    #[test]
    fn the_shell_cannot_override_the_values_the_env_file_owns() {
        let mut command = std::process::Command::new("docker");
        scrub_environment(&mut command);

        let removed: Vec<String> = command
            .get_envs()
            .filter(|(_, value)| value.is_none())
            .map(|(name, _)| name.to_string_lossy().to_string())
            .collect();
        for name in [
            "MARULA_APP_DATABASE_URL",
            "MARULA_WORKER_APP_DATABASE_URL",
            "POSTGRES_PASSWORD",
            "COMPOSE_PROJECT_NAME",
            "CORS_ORIGIN",
            "PUBLIC_BASE_URL",
            "WEB_BASE_URL",
            // The signing and sealing keys are in the same list: an exported
            // JWT_SECRET must not outrank the value the reviewed plan wrote.
            "JWT_SECRET",
            "MARULA_SECRET_KEY",
            "MARULA_INTERNAL_TOKEN",
            "EMAIL_TRANSPORT",
        ] {
            assert!(removed.iter().any(|removed| removed == name), "{name}");
        }
        assert!(
            !removed.iter().any(|removed| removed == "DOCKER_HOST"),
            "a Docker connection setting belongs to the child process"
        );
    }

    #[test]
    fn an_install_lever_the_selected_overlay_hard_codes_is_refused() {
        let dir = std::env::temp_dir().join(format!("marula-plan-{}", uuid::Uuid::now_v7()));
        let target = target(&dir);
        let mut selection = Selection::new("all-in-one", &dir);
        selection
            .set("QUEUE_IDLE_MS=250")
            .expect("the assignment parses");
        let error = target
            .plan(&facts(8, 16384, 100, true), &selection)
            .expect_err("the all-in-one overlay writes the cadence as a literal");
        assert!(
            matches!(error, PlanError::OverlayPinned { .. }),
            "{error:?}"
        );
        assert!(!dir.exists() || !dir.join("marula.env").exists());
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// The API reads both URLs from its own environment, and a container only
    /// gets the variables its service names. A shipped file that stopped
    /// passing them would make a reconfigure report a change the container never
    /// sees.
    #[test]
    fn the_shipped_compose_passes_the_public_urls_to_the_api() {
        let compose = std::fs::read_to_string(concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/../../deploy/docker-compose.yml"
        ))
        .expect("the base compose file is part of the release");
        let api = service_block(&compose, "core-api");
        for name in ["PUBLIC_BASE_URL", "WEB_BASE_URL"] {
            assert!(
                api.contains(&format!("{name}: ${{{name}")),
                "{name} is passed to the API, not just to the web service"
            );
        }
        // An explicit empty origin disables CORS, so the fallback is for an
        // unset value only. `:-` would turn the empty value back into the
        // development origin.
        assert!(
            api.contains("CORS_ORIGIN: ${CORS_ORIGIN-http://localhost:3000}"),
            "the origin fallback is unset-only"
        );
    }

    /// The `core-api` service block, from its key to the next two-space key.
    ///
    /// The shipped file may name the same variable under another service; a
    /// test that matched anywhere in the file would pass with both mappings
    /// moved.
    fn service_block<'a>(compose: &'a str, service: &str) -> &'a str {
        let key = format!("  {service}:");
        let mut start = None;
        let mut end = compose.len();
        let mut offset = 0;
        for line in compose.split_inclusive('\n') {
            let text = line.trim_end_matches(['\n', '\r']);
            if start.is_none() {
                if text == key {
                    start = Some(offset);
                }
            } else if text.starts_with("  ") && !text.starts_with("    ") && !text.is_empty() {
                end = offset;
                break;
            }
            offset += line.len();
        }
        let start = start.unwrap_or_else(|| panic!("the shipped file has a {service} service"));
        &compose[start..end]
    }

    #[test]
    fn a_value_outside_a_closed_vocabulary_is_refused_before_anything_is_written() {
        let dir = std::env::temp_dir().join(format!("marula-plan-{}", uuid::Uuid::now_v7()));
        let target = target(&dir);
        let mut selection = Selection::new("all-in-one", &dir);
        selection
            .set("OBJECT_STORE=bogus")
            .expect("the assignment parses");
        let error = target
            .plan(&facts(8, 16384, 100, true), &selection)
            .expect_err("the store accepts only local and s3");
        assert!(
            matches!(error, PlanError::ValueNotAllowed { .. }),
            "{error:?}"
        );
        assert!(!dir.exists() || !dir.join("marula.env").exists());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_demo_install_without_its_overlay_is_refused_before_a_write() {
        let dir = temp("demo-overlay");
        let target = target(&dir);
        std::fs::remove_file(dir.join("docker-compose.demo.yml")).expect("delete the overlay");

        let refused = target
            .plan(
                &facts(8, 16384, 100, true),
                &Selection::new(crate::install::plan::DEMO_PROFILE, &dir),
            )
            .expect_err("the base file alone is not the demo shape");

        assert!(
            refused.to_string().contains("docker-compose.demo.yml"),
            "{refused}"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_typed_lever_refuses_a_value_its_process_cannot_parse_before_a_write() {
        let dir = std::env::temp_dir().join(format!("marula-plan-{}", uuid::Uuid::now_v7()));
        let target = target(&dir);
        for (name, value) in [("MARULA_HTTP_PORT", "abc"), ("MARULA_HTTP_PORT", "70000")] {
            let mut selection = Selection::new("split", &dir);
            selection
                .set(&format!("{name}={value}"))
                .expect("the assignment parses");
            let error = target
                .plan(&facts(8, 16384, 100, true), &selection)
                .expect_err("the port lever takes a whole number in the TCP range");
            assert!(
                matches!(error, PlanError::ValueNotOfKind { .. }),
                "{error:?}"
            );
            assert!(error.to_string().contains(name), "{error}");
            assert!(
                !dir.join("marula.env").exists(),
                "the plan refused before writing anything"
            );
        }
        // A valid value still plans.
        let mut selection = Selection::new("split", &dir);
        selection
            .set("MARULA_HTTP_PORT=8090")
            .expect("the assignment");
        let plan = target
            .plan(&facts(8, 16384, 100, true), &selection)
            .expect("a port in range plans");
        assert!(env_contents(&plan).contains("MARULA_HTTP_PORT=8090"));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_validated_pin_file_is_passed_without_reading_it_again() {
        let dir = temp("pin-validated");
        std::fs::create_dir_all(&dir).expect("dir");
        let mut record = record::InstallRecord {
            schema_version: record::SCHEMA_VERSION,
            dir: dir.display().to_string(),
            profile: "split".to_string(),
            target: "compose".to_string(),
            version: "0.7.3".to_string(),
            images: ImageSource::Registry,
            image_base: Some("ghcr.io/marulahq/marula".to_string()),
            image_digests: BTreeMap::new(),
            restart: crate::install::plan::RestartPolicy::UnlessStopped,
            compose_project: "marula".to_string(),
            compose_file: dir.join("docker-compose.yml").display().to_string(),
            files: BTreeMap::new(),
        };
        record.files.insert(
            "marula.images.yml".to_string(),
            record::sha256_hex(b"the validated pin file\n"),
        );
        // The file on disk is not the one the plan validated: a replacement
        // between the plan and the start must not make the command omit it.
        std::fs::write(dir.join("marula.images.yml"), "replaced bytes\n").expect("pin file");

        let planned = target(&dir)
            .up_step_for(&record, &BTreeMap::new(), &[], PinsValidated::PlanChecked)
            .expect("a start step");
        assert!(
            planned.headline().contains("marula.images.yml"),
            "the validated decision includes the file explicitly: {}",
            planned.headline()
        );

        let recorded = target(&dir)
            .up_step_for(&record, &BTreeMap::new(), &[], PinsValidated::Recorded)
            .expect("a start step");
        assert!(
            !recorded.headline().contains("marula.images.yml"),
            "a caller that did not validate omits a file that no longer matches: {}",
            recorded.headline()
        );

        // The recovery start shares the file list, so a recreation cannot drop
        // the pin file the full start would pass.
        let recreate = target(&dir)
            .recreate_services_step(
                &record,
                &BTreeMap::new(),
                &["core-api".to_string()],
                PinsValidated::PlanChecked,
            )
            .expect("a recovery step");
        let headline = recreate.headline();
        assert!(headline.contains("marula.images.yml"), "{headline}");
        assert!(
            headline.contains("up -d --force-recreate --wait core-api"),
            "{headline}"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn the_scrub_list_is_the_catalogue_without_the_embedding_section() {
        let mut command = std::process::Command::new("docker");
        for name in ["JWT_SECRET", "MARULA_ALL_IN_ONE", "DOCKER_HOST"] {
            command.env(name, "from-the-shell");
        }
        scrub_environment(&mut command);
        let removed: Vec<String> = command
            .get_envs()
            .filter(|(_, value)| value.is_none())
            .map(|(name, _)| name.to_string_lossy().into_owned())
            .collect();
        assert!(removed.contains(&"JWT_SECRET".to_string()), "{removed:?}");
        assert!(
            removed.contains(&"MARULA_ALL_IN_ONE".to_string()),
            "{removed:?}"
        );
        assert!(
            !removed.contains(&"DOCKER_HOST".to_string()),
            "Docker connection settings belong to the child: {removed:?}"
        );
        // The names come from the catalogue projection, not a copy that can go
        // stale: every descriptor parameter is scrubbed.
        for name in deploy::parameter_names() {
            assert!(
                removed.iter().any(|removed| removed == name),
                "{name} is not scrubbed"
            );
        }
    }

    #[test]
    fn the_status_probe_names_only_running_services() {
        // The producer asks for `{{.Service}} {{.State}}`; the consumer compares
        // bare names. A whole line here made every recorded install look like it
        // needed repair. Docker keeps `Running=true` for a paused container and
        // `compose ps` lists it, so only `running` is up.
        let output = "core-api running\nworker running\npostgres paused\ncache exited\n";
        assert_eq!(running_services(output), vec!["core-api", "worker"]);
        assert!(running_services("").is_empty());
    }

    #[test]
    fn a_fresh_install_writes_the_renewal_schedule_and_status_files() {
        let dir = temp("tls-schedule");
        let plan = target(&dir)
            .plan(&facts(8, 16384, 100, true), &Selection::new("split", &dir))
            .expect("a plan");
        let writes = plan.writes();
        let script = writes
            .iter()
            .find(|(path, _)| path.ends_with("marula-tls-renew.sh"))
            .expect("renewal script");
        assert!(script.1.contains("tls renew"), "{}", script.1);
        assert!(script.1.contains("--within 30"), "{}", script.1);
        assert!(script.1.contains("--apply"), "{}", script.1);
        assert!(script.1.contains("--compose-file"), "{}", script.1);
        assert!(!script.1.contains("PRIVATE KEY"));

        let timer = writes
            .iter()
            .find(|(path, _)| {
                path.file_name()
                    .and_then(|name| name.to_str())
                    .is_some_and(|name| {
                        name.starts_with("marula-tls-renew-") && name.ends_with(".timer")
                    })
            })
            .expect("systemd timer");
        assert!(timer.1.contains("OnCalendar="), "{}", timer.1);
        assert!(timer.1.contains("Persistent=true"), "{}", timer.1);
        let cron = writes
            .iter()
            .find(|(path, _)| path.ends_with("marula-tls-renew.cron"))
            .expect("cron entry");
        assert!(cron.1.contains("17 3 * * * /bin/sh"), "{}", cron.1);
        let schedule = writes
            .iter()
            .find(|(path, _)| path.ends_with("tls/schedule.json"))
            .expect("schedule metadata");
        assert!(schedule.1.contains("\"schedule\""), "{}", schedule.1);
        assert!(schedule.1.contains("\"command\""), "{}", schedule.1);
        assert!(schedule.1.contains("tls renew"), "{}", schedule.1);
        assert!(schedule.1.contains("\"runner\""), "{}", schedule.1);
        let owned = record::owned_files(&dir, &plan.steps);
        assert!(
            !owned
                .keys()
                .any(|name| name.starts_with("marula-tls-renew")),
            "the renewal runner is not an install-owned file repair refuses to rebuild: {owned:?}"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_missing_or_drifted_leaf_is_reissued_by_rotate_apply_and_named_in_the_plan() {
        let dir = temp("tls-drift");
        let tls_dir = dir.join("tls");
        core_tls::cert::init(&tls_dir, false).expect("init");
        std::fs::write(
            dir.join("marula.env"),
            format!(
                "MARULA_TLS_DIR={}\nMARULA_POSTGRES_SSL=on\nMARULA_REDIS_SSL=on\n",
                tls_dir.display()
            ),
        )
        .expect("existing env");
        std::fs::remove_file(core_tls::leaf_cert_path(&tls_dir, "redis")).expect("remove leaf");
        let plan = target(&dir)
            .plan(&facts(8, 16384, 100, true), &Selection::new("split", &dir))
            .expect("a plan");
        let rotate = plan
            .steps
            .iter()
            .find_map(|step| match &step.kind {
                StepKind::Run { args, .. }
                    if args.first().map(String::as_str) == Some("tls")
                        && args.get(1).map(String::as_str) == Some("rotate") =>
                {
                    Some(args.clone())
                }
                _ => None,
            })
            .expect("a rotate step repairs the missing leaf");
        assert!(rotate.iter().any(|arg| arg == "--apply"), "{rotate:?}");
        assert!(
            rotate.iter().any(|arg| arg == "--compose-file"),
            "{rotate:?}"
        );
        assert!(rotate.iter().any(|arg| arg == "--env-file"), "{rotate:?}");
        assert!(
            plan.notes.iter().any(|note| {
                note.contains("failure: transport TLS") && note.contains("marula tls renew")
            }),
            "the plan names the failure and the fix command: {:?}",
            plan.notes
        );
        assert!(
            plan.notes
                .iter()
                .any(|note| note.contains("the update renews the transport TLS leaves")),
            "the plan reports the reissue: {:?}",
            plan.notes
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_fresh_install_writes_the_status_snapshot_and_mounts_only_the_snapshot_directory() {
        let dir = temp("tls-snapshot");
        let plan = target(&dir)
            .plan(&facts(8, 16384, 100, true), &Selection::new("split", &dir))
            .expect("a plan");
        let status_step = plan
            .steps
            .iter()
            .find_map(|step| match &step.kind {
                StepKind::Run { program, args }
                    if program != "docker"
                        && args.first().map(String::as_str) == Some("tls")
                        && args.get(1).map(String::as_str) == Some("status") =>
                {
                    Some(args.clone())
                }
                _ => None,
            })
            .expect("the plan writes the redacted TLS status snapshot");
        assert!(
            status_step.iter().any(|arg| arg == "--write-snapshot"),
            "{status_step:?}"
        );
        assert!(
            status_step.iter().any(|arg| arg == "--allow-unhealthy"),
            "{status_step:?}"
        );
        let schedule_step = plan
            .steps
            .iter()
            .position(|step| match &step.kind {
                StepKind::WriteFile { path, .. } => path.ends_with(core_tls::SCHEDULE_FILE),
                _ => false,
            })
            .expect("the plan writes schedule.json");
        let snapshot_step = plan
            .steps
            .iter()
            .position(|step| match &step.kind {
                StepKind::Run { args, .. } => {
                    args.first().map(String::as_str) == Some("tls")
                        && args.iter().any(|arg| arg == "--write-snapshot")
                }
                _ => false,
            })
            .expect("the plan publishes the snapshot");
        assert!(
            schedule_step < snapshot_step,
            "snapshot publication follows the renewal schedule write"
        );
        let env = env_contents(&plan);
        assert!(
            env.contains("MARULA_TLS_STATUS_DIR=/etc/marula/tls-status\n"),
            "the API reads the snapshot from the read-only mount: {env}"
        );

        let compose = std::fs::read_to_string(concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/../../deploy/docker-compose.yml"
        ))
        .expect("the base compose file is part of the release");
        let block = service_block(&compose, "core-api");
        assert!(
            block.contains(
                "${MARULA_TLS_DIR:-./tls}/status:${MARULA_TLS_STATUS_DIR:-/etc/marula/tls-status}:ro"
            ),
            "core-api mounts only the redacted status snapshot directory: {block}"
        );
        assert!(
            block.contains("MARULA_TLS_STATUS_FILE: ${MARULA_TLS_STATUS_FILE:-}"),
            "core-api receives the status-file override: {block}"
        );
        assert!(
            !block.contains("${MARULA_TLS_DIR:-./tls}:/etc/marula/tls-status")
                && !block.contains("${MARULA_TLS_DIR:-./tls}:/tls"),
            "core-api must not mount the whole TLS directory with ca.key"
        );
        assert!(
            block.contains(
                "MARULA_TLS_STATUS_DIR: ${MARULA_TLS_STATUS_DIR:-/etc/marula/tls-status}"
            ),
            "compose passes the snapshot mount path to core-api: {block}"
        );
        assert!(
            block.contains("MARULA_TLS_ISSUER:"),
            "compose lets an external issuer disable action requests: {block}"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn the_copy_one_shots_mount_only_the_public_staging_directory() {
        let compose = std::fs::read_to_string(concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/../../deploy/docker-compose.yml"
        ))
        .expect("the base compose file is part of the release");
        for service in ["postgres-tls", "valkey-tls", "garage-tls", "http-tls"] {
            let block = service_block(&compose, service);
            assert!(
                block.contains("${MARULA_TLS_DIR:-./tls}/staging:/src:ro"),
                "{service} must mount only the staging directory: {block}"
            );
            assert!(
                !block.contains("${MARULA_TLS_DIR:-./tls}:/src"),
                "{service} must not mount the whole TLS directory with ca.key"
            );
            if service == "postgres-tls" {
                assert!(
                    block.contains("/tls/current"),
                    "postgres-tls swaps the current generation atomically"
                );
            } else if service == "valkey-tls" {
                assert!(
                    block.contains("/valkey/write-valkey-tls.sh"),
                    "valkey-tls runs the extracted renderer: {block}"
                );
            } else if service == "garage-tls" {
                assert!(
                    block.contains("/garage/write-garage-tls.sh"),
                    "garage-tls runs the extracted renderer: {block}"
                );
            } else {
                assert!(
                    block.contains("/http/write-http-tls.sh"),
                    "http-tls runs the extracted renderer: {block}"
                );
                assert!(
                    !block.contains("ca.crt"),
                    "http-tls copies leaves from staging, not the CA private key"
                );
            }
        }
        for (service, script) in [
            ("valkey-tls", "deploy/valkey/write-valkey-tls.sh"),
            ("garage-tls", "deploy/garage/write-garage-tls.sh"),
        ] {
            let renderer =
                std::fs::read_to_string(format!("{}/../../{}", env!("CARGO_MANIFEST_DIR"), script))
                    .expect("the renderer is part of the release");
            assert!(
                renderer.contains("current") && renderer.contains("generations"),
                "{service} swaps a generation directory through current"
            );
        }
    }

    #[test]
    fn a_ca_with_a_missing_leaf_and_no_env_file_reissues_without_apply() {
        let dir = temp("tls-no-env");
        let tls_dir = dir.join("tls");
        core_tls::cert::init(&tls_dir, false).expect("init");
        std::fs::remove_file(core_tls::leaf_cert_path(&tls_dir, "redis")).expect("remove leaf");
        let plan = target(&dir)
            .plan(&facts(8, 16384, 100, true), &Selection::new("split", &dir))
            .expect("a plan");
        let rotate = plan
            .steps
            .iter()
            .find_map(|step| match &step.kind {
                StepKind::Run { args, .. }
                    if args.first().map(String::as_str) == Some("tls")
                        && args.get(1).map(String::as_str) == Some("rotate") =>
                {
                    Some(args.clone())
                }
                _ => None,
            })
            .expect("a rotate step");
        assert!(
            !rotate.iter().any(|arg| arg == "--apply"),
            "a fresh install has no env file to apply against; up loads the new leaves: {rotate:?}"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn the_tls_schedule_uses_absolute_install_keyed_paths_and_preserves_crontab_status() {
        let paths = tls_scheduler_paths(Path::new("relative/install"));
        assert!(paths.install_dir.is_absolute());
        assert!(paths.script.is_absolute());
        assert!(paths.service.is_absolute());
        assert!(paths.timer.is_absolute());
        assert!(paths.cron.is_absolute());
        assert_ne!(paths.timer_unit, "marula-tls-renew.timer");
        let other = tls_scheduler_paths(Path::new("/srv/marula-other"));
        assert_ne!(
            paths.timer_unit, other.timer_unit,
            "two installs under one user get distinct user-systemd units"
        );
        let command = cron_install_command(&paths);
        assert!(command.contains("|| status=$?"), "{command}");
        assert!(command.contains("exit \"$status\""), "{command}");
        assert!(!command.contains("!/marula-tls-renew/"), "{command}");
        assert!(
            command.contains("index($0, script) == 0"),
            "cron cleanup removes only this install's script line: {command}"
        );
        assert!(
            command.contains(&paths.script.display().to_string()),
            "{command}"
        );
    }

    #[test]
    fn an_empty_staging_directory_is_synchronized_before_tls_is_enabled() {
        let dir = temp("tls-empty-staging");
        let tls_dir = dir.join("tls");
        core_tls::cert::init(&tls_dir, false).expect("init");
        let staging = tls_dir.join(core_tls::STAGING_DIR);
        std::fs::remove_dir_all(&staging).expect("remove staging");
        std::fs::create_dir(&staging).expect("empty staging directory exists");
        std::fs::write(
            dir.join("marula.env"),
            format!(
                "MARULA_TLS_DIR={}\nMARULA_POSTGRES_SSL=on\nMARULA_REDIS_SSL=on\n",
                tls_dir.display()
            ),
        )
        .expect("env");
        let plan = target(&dir)
            .plan(&facts(8, 16384, 100, true), &Selection::new("split", &dir))
            .expect("plan");
        assert!(
            plan.steps.iter().any(|step| matches!(
                &step.kind,
                StepKind::Run { program, args }
                    if program != "docker"
                        && args.first().map(String::as_str) == Some("tls")
                        && args.get(1).map(String::as_str) == Some("sync")
            )),
            "an empty staging directory is not proof its certificates are present: {:?}",
            plan.steps.iter().map(Step::headline).collect::<Vec<_>>()
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    fn compose_up_args() -> Vec<String> {
        [
            "compose",
            "--project-name",
            "marula",
            "--profile",
            "pooler",
            "--env-file",
            "/opt/marula/marula.env",
            "-f",
            "/opt/marula/docker-compose.yml",
            "-f",
            "/opt/marula/docker-compose.tls.yml",
            "-f",
            "/opt/marula/marula.images.yml",
            "up",
            "-d",
            "--wait",
            "core-api",
            "worker",
            "postgres-tls",
            "dev-posture",
        ]
        .map(String::from)
        .to_vec()
    }

    #[test]
    fn a_failed_pull_is_retried_with_the_starts_own_files_and_services() {
        let args = compose_up_args();
        let retry = compose_pull_args(&args).expect("a pull for the start");
        assert_eq!(
            retry,
            [
                "compose",
                "--project-name",
                "marula",
                "--profile",
                "pooler",
                "--env-file",
                "/opt/marula/marula.env",
                "-f",
                "/opt/marula/docker-compose.yml",
                "-f",
                "/opt/marula/docker-compose.tls.yml",
                "-f",
                "/opt/marula/marula.images.yml",
                "pull",
                "--ignore-buildable",
                "core-api",
                "worker",
                "postgres-tls",
                "dev-posture",
            ]
            .map(String::from)
            .to_vec(),
            "the pull keeps the project, profiles, env file and digest pins"
        );
    }

    #[test]
    fn a_force_recreate_start_retries_with_the_services_it_names() {
        let args = [
            "compose",
            "--project-name",
            "marula",
            "-f",
            "/opt/marula/docker-compose.yml",
            "up",
            "-d",
            "--force-recreate",
            "--wait",
            "core-api",
        ]
        .map(String::from)
        .to_vec();
        assert_eq!(
            compose_pull_args(&args).expect("a pull"),
            [
                "compose",
                "--project-name",
                "marula",
                "-f",
                "/opt/marula/docker-compose.yml",
                "pull",
                "--ignore-buildable",
                "core-api",
            ]
            .map(String::from)
            .to_vec()
        );
    }

    #[test]
    fn a_project_named_up_does_not_shift_the_pull_off_the_subcommand() {
        let args = [
            "compose",
            "--project-name",
            "up",
            "-f",
            "/opt/marula/docker-compose.yml",
            "up",
            "-d",
            "--wait",
            "core-api",
        ]
        .map(String::from)
        .to_vec();
        assert_eq!(
            compose_pull_args(&args).expect("a pull"),
            [
                "compose",
                "--project-name",
                "up",
                "-f",
                "/opt/marula/docker-compose.yml",
                "pull",
                "--ignore-buildable",
                "core-api",
            ]
            .map(String::from)
            .to_vec()
        );
    }

    #[test]
    fn a_failure_that_is_not_a_pull_is_not_retried() {
        let args = compose_up_args();
        for stderr in [
            "Error response from daemon: driver failed programming external connectivity on endpoint: port is already allocated",
            "no configuration file provided: not found",
            "Error response from daemon: network deadbeef not found",
            "Error response from daemon: volume marula_pgdata not found",
            "Error: service \"core-api\" depends on undefined service \"db\": invalid compose project",
            "dependency failed to start: container marula-core-api-1 is unhealthy",
            "Image dhi.io/valkey:8.1.10 Pulled\nError response from daemon: network deadbeef not found",
        ] {
            assert!(
                retry_pull_args(&args, stderr.as_bytes()).is_none(),
                "{stderr}"
            );
        }
        // The same words from a command that is not a Compose start do not
        // trigger a pull either.
        let tls = ["tls", "init", "--dir", "/opt/marula/tls"]
            .map(String::from)
            .to_vec();
        let not_found = "Error response from daemon: unknown: Not Found";
        assert!(retry_pull_args(&tls, not_found.as_bytes()).is_none());
    }

    #[test]
    fn a_registry_not_found_on_the_start_is_retried() {
        let args = compose_up_args();
        // The shape the CI daemon returned for a pinned digest (issue #358).
        let stderr = " postgres-tls Error unknown: Not Found \n dev-posture Interrupted \nError response from daemon: unknown: Not Found \n";
        assert_eq!(
            retry_pull_args(&args, stderr.as_bytes()).expect("a retry"),
            compose_pull_args(&args).expect("a pull")
        );
    }

    #[test]
    fn a_pull_failure_message_names_the_image_that_could_not_be_pulled() {
        // Compose prints a line per service in parallel. The last three lines
        // are the services that noticed the failure, not the image that caused
        // it; the image line scrolled past above them.
        let stderr = "\
 Image dhi.io/pgvector:0.8-pg18@sha256:069119d1 Pulling
 Image dhi.io/valkey:8.1.10@sha256:3caa5e36 Pulled
 Image dhi.io/pgvector:0.8-pg18@sha256:069119d1 Error failed to resolve reference \"dhi.io/pgvector:0.8-pg18@sha256:069119d1\": dhi.io/pgvector:0.8-pg18@sha256:069119d1: not found
 postgres-tls Error unknown: Not Found
 dev-posture Interrupted
Error response from daemon: failed to resolve reference \"dhi.io/pgvector:0.8-pg18@sha256:069119d1\": dhi.io/pgvector:0.8-pg18@sha256:069119d1: not found
Error response from daemon: failed to resolve reference \"dhi.io/pgvector:0.8-pg18@sha256:069119d1\": dhi.io/pgvector:0.8-pg18@sha256:069119d1: not found
";
        let tail = failure_tail(stderr);
        assert!(
            tail.contains("dhi.io/pgvector:0.8-pg18@sha256:069119d1"),
            "the image is named: {tail}"
        );
        assert!(
            tail.contains("postgres-tls Error"),
            "the service that failed is named: {tail}"
        );
        assert_eq!(
            tail.matches("failed to resolve reference").count(),
            2,
            "the repeated daemon line is kept once: {tail}"
        );
    }

    #[test]
    fn repeated_daemon_lines_do_not_push_the_image_out_of_the_tail() {
        let mut stderr = String::from(
            " Image dhi.io/pgvector:0.8-pg18@sha256:069119d1 Error failed to resolve reference: not found\n",
        );
        for _ in 0..20 {
            stderr.push_str("Error response from daemon: unknown: Not Found\n");
        }
        let tail = failure_tail(&stderr);
        assert!(
            tail.contains("dhi.io/pgvector:0.8-pg18@sha256:069119d1"),
            "the image survives the repeated daemon lines: {tail}"
        );
        assert_eq!(
            tail.matches("Error response from daemon").count(),
            1,
            "the repeated line is kept once: {tail}"
        );
    }

    #[test]
    fn a_failure_tail_keeps_the_terminal_context_beside_matched_lines() {
        let stderr = "Image dhi.io/valkey:8.1.10 Pulled\ncontainer marula-web-1 is unhealthy\n";
        let tail = failure_tail(stderr);
        assert!(
            tail.contains("container marula-web-1 is unhealthy"),
            "the line that says what failed is kept: {tail}"
        );
        assert!(
            tail.contains("Image dhi.io/valkey"),
            "the image line is kept too: {tail}"
        );
    }

    #[test]
    fn a_failure_tail_without_error_words_falls_back_to_the_last_three_lines() {
        let stderr = "one\ntwo\nthree\nfour\n";
        assert_eq!(failure_tail(stderr), "two / three / four");
        assert_eq!(failure_tail("   \n"), "");
    }
}
