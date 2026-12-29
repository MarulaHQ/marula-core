//! `marula repair` (lifecycle issue #269).
//!
//! Purpose: converge a recorded install back to what `install.json` says it is.
//! Repair restores generated files the record can reconstruct, starts services
//! that are down, and runs the doctor. It never changes a value, rotates a
//! secret, changes the version or deletes data.
//!
//! The plan is the same [`Plan`] an install and an update apply: write and run
//! steps, each with the reason it exists. `--apply` executes that object, so a
//! dry run cannot describe something the apply would not do.
//!
//! Two rules decide the refusals. A file whose hash differs from the record is
//! reported, not overwritten: only `--restore-files --from <backup>` overwrites
//! an edit, and it backs the current files up first. A deleted `marula.env` is
//! not regenerated, because its secrets cannot be invented against a volume
//! that already holds one; repair names the newest backup that can restore it.

use std::collections::BTreeMap;
use std::io::IsTerminal as _;
use std::path::{Path, PathBuf};

use thiserror::Error;

use super::compose::ComposeTarget;
use super::doctor;
use super::grammar::{self, Document, Output};
use super::plan::{self, Plan, Step, StepKind};
use super::record::{self, Detection, InstallRecord};
use super::target::DeploymentTarget as _;
use super::HostFacts;

/// What the operator asked repair to do.
#[derive(Debug, Clone, Default)]
pub struct Request {
    /// Execute the plan. Without it, repair prints and writes nothing.
    pub apply: bool,
    /// Print the numbered plan without the surrounding prose.
    pub plan_only: bool,
    /// Print one stable JSON object instead of the human sections.
    pub json: bool,
    /// Restore owned files from a backup. The only way repair overwrites drift.
    pub restore_files: bool,
    /// The backup directory `--restore-files` reads.
    pub from: Option<PathBuf>,
    /// Confirm a restore without the interactive prompt.
    pub yes: bool,
    /// Refuse rather than prompt when a person is needed.
    pub no_input: bool,
    /// Report the host floors as waived instead of failing on them. The flag
    /// exists on install, doctor and reconfigure for the same reason: a test
    /// host or a deliberately undersized box still gets every other check.
    pub allow_unfit: bool,
    /// Output switches shared by the lifecycle verbs.
    pub output: Output,
}

/// A refusal, a failure, or a result that needs a person.
#[derive(Debug, Error)]
pub enum RepairError {
    /// Nothing was written. Exit 2.
    #[error("{0}")]
    Refused(String),
    /// The act ran and failed. Exit 1.
    #[error("{0}")]
    Failed(String),
    /// The act ran but a person is needed. Exit 3.
    #[error("{0}")]
    NeedsPerson(String),
    #[error(transparent)]
    Plan(#[from] plan::PlanError),
}

/// Runs the verb and returns the process exit code.
///
/// In `--json` mode exactly one object is printed, after the outcome is known:
/// a refusal and a failure produce one too, and progress text never reaches
/// stdout. A script therefore never reads a plan that turned out to be a
/// failure, a progress line inside the document, or no document at all.
pub fn run(dir: &Path, request: &Request) -> i32 {
    let outcome = execute(dir, request);
    if request.json {
        println!("{}", outcome.json());
    }
    if let Some(message) = &outcome.message {
        eprintln!("{}", request.output.failure(message));
    }
    outcome.code()
}

/// How a run ended.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
enum Verdict {
    #[default]
    Ok,
    Refused,
    Failed,
    NeedsPerson,
}

impl Verdict {
    fn code(self) -> i32 {
        match self {
            Self::Ok => 0,
            Self::Failed => 1,
            Self::Refused => 2,
            Self::NeedsPerson => 3,
        }
    }

    fn name(self) -> &'static str {
        match self {
            Self::Ok => "ok",
            Self::Refused => "refused",
            Self::Failed => "failed",
            Self::NeedsPerson => "needs-person",
        }
    }
}

/// What a run reached, so both renderers read one result.
#[derive(Default)]
pub(crate) struct Outcome {
    record: Option<InstallRecord>,
    plan: Option<Plan>,
    /// The steps that ran, in the order they ran.
    applied: Vec<String>,
    /// The doctor's checks, once an apply reached them.
    checks: Vec<doctor::Check>,
    verdict: Verdict,
    /// The sentence a person reads, on a refusal, a failure or a hand-off.
    message: Option<String>,
}

impl Outcome {
    fn code(&self) -> i32 {
        self.verdict.code()
    }

    fn json(&self) -> String {
        serde_json::to_string_pretty(&self.json_value()).unwrap_or_else(|_| "{}".to_string())
    }

    /// The same object as `json`, as data for the installer's hosts.
    pub(crate) fn json_value(&self) -> serde_json::Value {
        let steps: Vec<serde_json::Value> = self
            .plan
            .as_ref()
            .map(|plan| {
                plan.steps
                    .iter()
                    .enumerate()
                    .map(|(index, step)| {
                        serde_json::json!({
                            "number": index + 1,
                            "step": step.headline(),
                            "reason": step.reason,
                            "source": step.source,
                        })
                    })
                    .collect()
            })
            .unwrap_or_default();
        let installed = self.record.as_ref().map(|record| {
            serde_json::json!({
                "dir": record.dir.clone(),
                "profile": record.profile.clone(),
                "version": record.version.clone(),
            })
        });
        let checks: Vec<serde_json::Value> = self
            .checks
            .iter()
            .map(|check| {
                serde_json::json!({
                    "name": check.name,
                    "ok": check.ok,
                    "warning": check.warning,
                    "detail": check.detail,
                })
            })
            .collect();
        let error = match self.verdict {
            Verdict::Ok => serde_json::Value::Null,
            other => serde_json::json!({
                "kind": other.name(),
                "message": self.message.clone().unwrap_or_default(),
            }),
        };
        let (drift, missing) = self.record.as_ref().map(file_gaps).unwrap_or_default();
        let backups = self
            .record
            .as_ref()
            .map(restorable_backup_paths)
            .unwrap_or_default();
        serde_json::json!({
            "schema": "marula.repair/1",
            "installed": installed,
            "target": self.plan.as_ref().map_or("compose", |plan| plan.target),
            "plan": steps,
            "changes": steps.clone(),
            "keeps": [
                "every value in marula.env",
                "the profile and version",
                "the volumes and their data",
                "backups/",
            ],
            "manual": self
                .plan
                .as_ref()
                .map(|plan| plan.manual.clone())
                .unwrap_or_default(),
            "notes": self
                .plan
                .as_ref()
                .map(|plan| plan.notes.clone())
                .unwrap_or_default(),
            "drift": drift,
            "missing": missing,
            "backups": backups,
            "applied": self.applied,
            "doctor": checks,
            "error": error,
        })
    }
}

pub(crate) fn execute(dir: &Path, request: &Request) -> Outcome {
    let mut outcome = Outcome::default();
    // An apply holds the shared lifecycle lock across its plan and writes; a
    // plan-only run reads and holds nothing.
    let _lock = if request.apply {
        match super::lock::InstallLock::acquire(dir) {
            Ok(lock) => Some(lock),
            Err(message) => {
                outcome.verdict = Verdict::Refused;
                outcome.message = Some(message);
                return outcome;
            }
        }
    } else {
        None
    };
    match converge(dir, request, &mut outcome) {
        Ok(()) => {}
        Err(error) => {
            let (verdict, message) = match error {
                RepairError::Refused(message) => (Verdict::Refused, message),
                RepairError::Failed(message) => (Verdict::Failed, message),
                RepairError::NeedsPerson(message) => (Verdict::NeedsPerson, message),
                RepairError::Plan(error) => (Verdict::Refused, error.to_string()),
            };
            outcome.verdict = verdict;
            outcome.message = Some(message);
        }
    }
    outcome
}

fn converge(dir: &Path, request: &Request, outcome: &mut Outcome) -> Result<(), RepairError> {
    let descriptor = crate::deploy::descriptor();
    let record = match record::detect(dir, descriptor.core_version) {
        Detection::Recorded(record) => record,
        Detection::Adopted { profile, .. } => {
            return Err(RepairError::Refused(adopted_message(
                dir,
                profile.as_deref(),
            )))
        }
        Detection::None => return Err(RepairError::Refused(no_install_message(dir))),
        Detection::Refused { reason } => return Err(RepairError::Refused(reason)),
    };
    ensure_same_dir(dir, &record)?;
    // A blank or malformed project would leave the target on the shipped
    // default while the volume probe read the recorded name, so the record is
    // refused rather than half-used.
    if !super::compose::valid_project(&record.compose_project) {
        return Err(RepairError::Refused(format!(
            "install.json records the Compose project {:?}, which Compose does not accept. \
             Repair will not start or inspect a project it cannot name; correct the record or \
             reinstall.",
            record.compose_project
        )));
    }
    let record_dir = PathBuf::from(&record.dir);
    let compose_file = PathBuf::from(&record.compose_file);
    if !compose_file.is_file() {
        return Err(RepairError::Refused(format!(
            "the record names the compose file {}, and it is not there. Repair will not start \
             a stack it cannot describe; unpack the release beside it and run repair again.",
            compose_file.display()
        )));
    }
    // The record names the Compose project as well as the file, so every probe,
    // start and doctor reading passes it explicitly: an inherited
    // COMPOSE_PROJECT_NAME would otherwise address a different project that may
    // already run the same services.
    let target = ComposeTarget::new(descriptor.clone(), compose_file)
        .with_env_file(record_dir.join("marula.env"))
        .with_project(record.compose_project.clone());
    outcome.record = Some(record.clone());

    // A probe passes `--env-file`, and Compose fails on a file that is not
    // there. Check the env source first, so a deleted marula.env is refused
    // with the backup that can restore it instead of a Compose read error.
    ensure_probe_env(&target, &record, request)?;

    // A restore replaces marula.env, so it probes with the bytes the restore
    // will write: the live file may be the damaged thing the restore is for.
    // A probe that cannot answer is not a refusal here, because the restore
    // plans the start anyway; the plan then has no reading to distrust.
    let states = match (request.restore_files, request.from.as_ref()) {
        (true, Some(from)) => {
            let path = from.join("marula.env");
            match std::fs::read_to_string(&path) {
                Ok(text) => target
                    .recorded_states_in(&record, &env_from_text(&text), &path)
                    .unwrap_or_default(),
                Err(_) => BTreeMap::new(),
            }
        }
        _ => target
            .recorded_states(&record)
            .map_err(|error| RepairError::Refused(error.to_string()))?,
    };
    let volume = plan::volume_present(&plan::postgres_volume_for(&record.compose_project));
    let plan = plan(&target, &record, request, &states, volume)?;
    outcome.plan = Some(plan.clone());

    if !request.json {
        if request.plan_only {
            print_plan(&plan, request.output);
        } else {
            println!(
                "{}",
                render_human(&plan, &record, &record_dir, request.output, request.apply)
            );
        }
    }

    if !request.apply {
        return Ok(());
    }

    if plan.steps.is_empty() {
        // An apply with nothing to change still has to prove the install is
        // healthy: the previous run may have ended on a failing check, and a
        // second run that exits zero without looking would report success it
        // did not observe.
        outcome.checks = diagnose(
            &target,
            &record,
            &descriptor,
            &record_dir,
            request.allow_unfit,
        )?;
        if !request.json {
            grammar::report_doctor_checks(&outcome.checks, request.output);
            println!(
                "nothing to repair.\n\n{}",
                grammar::status_next(&record_dir)
            );
        }
        return match confirm_checks(&outcome.checks) {
            Ok(()) => Ok(()),
            Err(RepairError::NeedsPerson(message)) => Err(RepairError::NeedsPerson(format!(
                "nothing to change, but {message} The output above names each one."
            ))),
            Err(other) => Err(other),
        };
    }

    if request.restore_files {
        confirm_restore(&record_dir, request)?;
        backup_current(&record_dir, &record.files)?;
        // A restore that writes the files but fails before Compose applies them
        // leaves containers running the old env while every file matches the
        // record. The marker keeps that state visible: the next run starts the
        // stack again, and the marker goes only after a run verifies the stack.
        mark_restore_pending(&record_dir)?;
    }

    let facts = HostFacts::detect(&record_dir);
    target
        .available(&facts)
        .map_err(|error| RepairError::Refused(error.to_string()))?;
    let applied = target.apply(&plan);
    if !request.json && request.output.progress() {
        for line in &applied.done {
            eprintln!("  + {line}");
        }
    }
    outcome.applied = applied.done;
    if let Some(failed) = applied.failed {
        return Err(RepairError::Failed(format!(
            "repair stopped: {failed}\nfiles already written were kept, so a rerun continues \
             from here"
        )));
    }

    let checks = diagnose(
        &target,
        &record,
        &descriptor,
        &record_dir,
        request.allow_unfit,
    )?;
    if !request.json {
        grammar::report_doctor_checks(&checks, request.output);
    }
    outcome.checks = checks;
    if let Err(error) = confirm_checks(&outcome.checks) {
        let RepairError::NeedsPerson(message) = error else {
            return Err(error);
        };
        return Err(RepairError::NeedsPerson(format!(
            "repaired the recorded files and services, but {message} The output above names each \
             one."
        )));
    }
    let count = plan.steps.len();
    clear_restore_pending(&record_dir);
    if !request.json {
        println!(
            "repaired {} ({} step{}).\n\n{}",
            record_dir.display(),
            count,
            if count == 1 { "" } else { "s" },
            grammar::status_next(&record_dir)
        );
    }
    Ok(())
}

/// The file a restore leaves behind until a run proves the stack applied it.
const RESTORE_PENDING: &str = "marula.restore-pending";

fn mark_restore_pending(dir: &Path) -> Result<(), RepairError> {
    let path = dir.join(RESTORE_PENDING);
    std::fs::write(
        &path,
        "a restore wrote this install's files and has not yet proved the stack runs them\n",
    )
    .map_err(|error| {
        RepairError::NeedsPerson(format!(
            "could not write {}: {error}. Nothing was overwritten.",
            path.display()
        ))
    })
}

/// Removes the marker once a run has verified the stack.
fn clear_restore_pending(dir: &Path) {
    let path = dir.join(RESTORE_PENDING);
    match std::fs::remove_file(&path) {
        Ok(()) => {}
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
        Err(error) => eprintln!("could not remove {}: {error}", path.display()),
    }
}

/// Reads the stack back and runs the doctor.
///
/// A status command that could not answer is a failure, not an empty stack: the
/// doctor's checks do not ask whether the services are up, so reporting success
/// here would claim a result repair never saw.
fn diagnose(
    target: &ComposeTarget,
    record: &InstallRecord,
    descriptor: &crate::deploy::DeployDescriptor,
    dir: &Path,
    allow_unfit: bool,
) -> Result<Vec<doctor::Check>, RepairError> {
    let profile = target.recorded_profile(record)?;
    let env_path = dir.join("marula.env");
    let env_text = std::fs::read_to_string(&env_path).map_err(|error| {
        RepairError::Failed(format!("reading marula.env after the repair: {error}"))
    })?;
    let env = env_from_text(&env_text);
    let facts = HostFacts::detect(dir);
    let states = target
        .recorded_states_in(record, &env, &env_path)
        .map_err(|error| {
            RepairError::Failed(format!(
                "reading the stack failed: {error}. Repair will not report a result it could \
                 not confirm; run `marula doctor` once Compose answers."
            ))
        })?;
    // The doctor's checks ask whether the host can run the shape, not whether
    // it is running: a worker that exits after the plan was built would pass
    // every one of them. Readiness is checked here, from a fresh probe.
    let expected = target.recorded_long_running_in(record, &env)?;
    let unready: Vec<&str> = expected
        .iter()
        .filter(|name| states.get(*name).is_none_or(|state| state != "running"))
        .map(String::as_str)
        .collect();
    if !unready.is_empty() {
        return Err(RepairError::NeedsPerson(format!(
            "the recorded install is not running: {}. Repair does not report convergence for a \
             stack it cannot see running; `docker compose logs` says why.",
            unready.join(", ")
        )));
    }
    let mut checks = doctor::run_default(descriptor, profile, &facts, &env, states.is_empty());
    if let Some(check) = doctor::tls_check(dir, &env) {
        checks.push(check);
    }
    if allow_unfit {
        doctor::waive_floors(&mut checks);
    }
    Ok(checks)
}

/// The doctor's verdict as the run's verdict.
fn confirm_checks(checks: &[doctor::Check]) -> Result<(), RepairError> {
    let failed = checks.iter().filter(|check| !check.ok).count();
    if failed == 0 {
        return Ok(());
    }
    Err(RepairError::NeedsPerson(format!(
        "the doctor still fails {failed} of {} checks.",
        checks.len()
    )))
}

/// The guidance for an install that has an env file but no record.
///
/// Adoption is `install --apply`, and it refuses an env with no shape marker
/// without `--profile`. Selecting a profile repair did not detect would be the
/// guess that refusal exists to prevent.
fn adopted_message(dir: &Path, detected: Option<&str>) -> String {
    match detected {
        Some(profile) => format!(
            "{} holds an install with no install.json. Repair reads the record, and adoption \
             writes it: run `marula install --dir {} --profile {profile} --apply` first.",
            dir.display(),
            dir.display()
        ),
        None => format!(
            "{} holds an install with no install.json and no shape marker in marula.env, so split \
             and demo cannot be told apart. Decide which shape the install is and run `marula \
             install --dir {} --profile <shape> --apply` to write the record.",
            dir.display(),
            dir.display()
        ),
    }
}

fn no_install_message(dir: &Path) -> String {
    format!(
        "no install at {} — run `marula status --dir {}` to check, pass --dir with the directory \
         that holds install.json, or create one here with `marula install --dir {}`.",
        dir.display(),
        dir.display(),
        dir.display()
    )
}

/// Builds the repair plan. `states` is what Compose reported, passed in so the
/// decision is testable without a daemon.
pub fn plan(
    target: &ComposeTarget,
    record: &InstallRecord,
    request: &Request,
    states: &BTreeMap<String, String>,
    volume_present: bool,
) -> Result<Plan, RepairError> {
    let dir = PathBuf::from(&record.dir);
    let volume = plan::postgres_volume_for(&record.compose_project);
    let profile = target.recorded_profile(record)?;
    // A profile whose overlay is absent is refused before anything is written:
    // the prefix would drop the missing `-f` and start the base configuration.
    target.ensure_required_files(profile)?;
    let from = match (request.restore_files, request.from.as_ref()) {
        (false, _) => None,
        (true, None) => {
            return Err(RepairError::Refused(
                "--restore-files needs --from <backup directory>: repair does not guess which \
                 backup holds the install's secrets."
                    .to_string(),
            ))
        }
        (true, Some(from)) => {
            if !from.join("marula.env").is_file() {
                return Err(RepairError::Refused(format!(
                    "{} has no marula.env, so it cannot be the backup this install is restored \
                     from.",
                    from.display()
                )));
            }
            Some(from.clone())
        }
    };
    let env_path = dir.join("marula.env");
    if !env_path.is_file() && from.is_none() {
        return Err(RepairError::Refused(missing_env_message(
            target, &dir, &volume, record,
        )));
    }

    // A restore reads each backup file once: the bytes that are hashed are the
    // bytes that are written, and the env they carry is the env this plan plans
    // from. Reading the file twice would let it change between the hash and the
    // write, and the plan would describe a shape the written env does not.
    let restored = match &from {
        Some(from) => Some(read_backup(from, &record.files)?),
        None => None,
    };
    let env = match &restored {
        Some(files) => env_from_text(
            files
                .get("marula.env")
                .map(String::as_str)
                .unwrap_or_default(),
        ),
        None if env_path.is_file() => target.recorded_env(record)?,
        None => BTreeMap::new(),
    };
    if (from.is_some() || env_path.is_file())
        && env
            .get("POSTGRES_PASSWORD")
            .is_none_or(|value| value.trim().is_empty())
        && volume_present
    {
        let source = from
            .as_ref()
            .map_or_else(|| env_path.clone(), |from| from.join("marula.env"));
        return Err(RepairError::Refused(format!(
            "{} has no POSTGRES_PASSWORD, and the {} volume already holds the owner password. \
             Repair cannot invent a value that volume would accept: restore marula.env from a \
             backup that holds the password the volume was initialised with, or supply the value.",
            source.display(),
            volume
        )));
    }

    let mut steps = Vec::new();
    let mut notes = Vec::new();
    // Overlays this plan writes before the start, so the start passes them even
    // though they are not on disk when the plan is built.
    let mut planned = Vec::new();
    let mut drifted = Vec::new();
    let mut missing = Vec::new();
    for (name, hash) in &record.files {
        let path = record::owned_path(&dir, name).map_err(RepairError::Refused)?;
        if !path.exists() {
            missing.push(name.clone());
            continue;
        }
        let bytes = std::fs::read(&path).map_err(|error| {
            RepairError::Refused(format!("reading {}: {error}", path.display()))
        })?;
        if record::sha256_hex(&bytes) != *hash {
            drifted.push(name.clone());
        }
    }

    if let Some(from) = &from {
        for name in record.files.keys() {
            if name == super::POOLER_MARKER {
                continue;
            }
            let contents = match restored.as_ref().and_then(|files| files.get(name)) {
                Some(contents) => contents.clone(),
                // A file the backup lacks must still be in place after the
                // restore: skipping it starts the stack without a restart policy
                // or a digest it was recorded with.
                None => regenerate_checked(target, record, name, &env, &dir, Some(from))?,
            };
            planned.push(name.clone());
            steps.push(write_step(
                dir.join(name),
                contents,
                format!("restores {} from {}", name, from.display()),
            ));
        }
    } else {
        for name in &missing {
            if name == super::POOLER_MARKER {
                continue;
            }
            let contents = regenerate_checked(target, record, name, &env, &dir, None)?;
            planned.push(name.clone());
            steps.push(write_step(
                dir.join(name),
                contents,
                format!("{name} is missing and is deterministic from the record"),
            ));
        }
        for name in &drifted {
            if name == super::POOLER_MARKER {
                // The marker is not left alone: the plan reloads the pooler and
                // writes it below, so a drift note would contradict its steps.
                continue;
            }
            notes.push(format!(
                "{name} drifted from the record and was left alone. A value you meant to change is \
                 `marula update --set NAME=value`, and putting the recorded file back is \
                 `marula repair --restore-files --from <backup>`."
            ));
        }
    }

    if record.version != target.descriptor.core_version {
        notes.push(format!(
            "the record names version {}, and this binary is {}. Repair does not change the \
             version; use `marula update` when the release is the thing that changed.",
            record.version, target.descriptor.core_version
        ));
    }

    // `marula.pooler-auth` states which credentials the running PgBouncer
    // loaded, which no env file can prove. Repair never copies it from a backup
    // or rebuilds it from values: when the effective env dials the bundled
    // pooler and the marker does not match it, the plan renders the auth file,
    // restarts the pooler, starts what is down, and writes the marker last. A
    // config that does not dial the pooler leaves the marker alone.
    let pooled = target.uses_bundled_pooler(record, &env)?;
    let fingerprint = super::compose::pooler_fingerprint(&env);
    let marker_path = dir.join(super::POOLER_MARKER);
    let marker_recorded = record.files.contains_key(super::POOLER_MARKER);
    let marker_current = marker_recorded
        && fingerprint.as_deref().is_some_and(|contents| {
            std::fs::read_to_string(&marker_path)
                .ok()
                .is_some_and(|text| text.trim() == contents.trim())
        });
    let reload_pooler = pooled && marker_recorded && !marker_current;

    let expected = target.recorded_long_running_in(record, &env)?;
    // An earlier restore may have written the files and died before Compose
    // applied them. The marker makes that pending start visible, so a run that
    // finds every file in place still starts the stack.
    let pending_restore = dir.join(RESTORE_PENDING).is_file();
    if pending_restore && from.is_none() {
        notes.push(
            "an earlier restore wrote this install's files but did not prove the stack runs them, \
             so this run starts the services again"
                .to_string(),
        );
    }
    let unhealthy: Vec<&str> = expected
        .iter()
        .filter(|name| states.get(*name).is_some_and(|state| state == "unhealthy"))
        .map(String::as_str)
        .collect();
    // A restore starts the stack from the backup's env, so the live probe does
    // not decide it; listing services as "not running" from a probe that could
    // not answer would be a guess, not a reading.
    let down: Vec<&String> = if from.is_some() {
        Vec::new()
    } else {
        expected
            .iter()
            .filter(|name| states.get(*name).is_none_or(|state| state != "running"))
            .collect()
    };

    // A deleted TLS directory is how a run leaves a root-owned bind source:
    // Compose creates a missing host path as root, and the next certificate
    // write by the non-root operator cannot use it. Repair can take the one
    // step that does not need a secret, creating the directory as the operator;
    // the CA inside it is `marula tls init`'s to restore.
    //
    // This precedes every run step, the pooler's copy included: running the
    // copy first would let Compose create the source as root and fail on the
    // missing leaf, and the apply would stop before the directory existed.
    //
    // An env with no switch reads as off here, unlike an install: repair acts
    // on the install that exists, and one that predates TLS has no directory or
    // leaf to create.
    let starts = from.is_some() || !down.is_empty() || reload_pooler || pending_restore;
    if starts {
        let mut installed = env.clone();
        installed
            .entry("MARULA_POSTGRES_SSL".to_string())
            .or_insert_with(|| "off".to_string());
        installed
            .entry(plan::REDIS_SSL_NAME.to_string())
            .or_insert_with(|| "off".to_string());
        installed
            .entry(plan::S3_SSL_NAME.to_string())
            .or_insert_with(|| "off".to_string());
        installed
            .entry(plan::HTTP_TLS_SWITCH_NAME.to_string())
            .or_insert_with(|| "off".to_string());
        let tls = plan::ComposeState::resolve(profile.name, &dir, &BTreeMap::new(), &installed);
        if (tls.postgres_tls || tls.redis_tls || tls.s3_tls || tls.http_tls)
            && !tls.tls_dir.exists()
        {
            steps.push(Step {
                kind: StepKind::CreateDir {
                    path: tls.tls_dir.clone(),
                    mode: 0o700,
                },
                reason: "creates the TLS directory as the installing user, so the start cannot leave it owned by root and unusable for a certificate"
                    .to_string(),
                source: "MARULA_TLS_DIR".to_string(),
            });
        }
    }

    if reload_pooler {
        // Copy, render and restart before the start: a healthcheck that dials
        // the pooler with the new password or TLS posture would otherwise wait
        // on a pooler that still holds the old one, and the start would fail
        // before the restart that loads them ever ran.
        steps.push(target.tls_copy_step(record, &env)?);
        steps.push(target.pooler_config_render_step(record, &env)?);
        steps.push(target.pooler_render_step(record, &env)?);
        steps.push(target.repair_pooler_restart_step(record, &env)?);
    }
    if !unhealthy.is_empty() {
        notes.push(format!(
            "{} service(s) report an unhealthy container and are restarted: {}",
            unhealthy.len(),
            unhealthy.join(", ")
        ));
        steps.push(target.repair_restart_step(record, &env, &unhealthy)?);
    }
    if starts {
        steps.push(target.repair_up_step(record, &env, &planned)?);
        if !down.is_empty() {
            notes.push(format!(
                "{} service(s) are not running: {}",
                down.len(),
                down.iter()
                    .map(|name| name.as_str())
                    .collect::<Vec<_>>()
                    .join(", ")
            ));
        }
    }
    if reload_pooler {
        match &fingerprint {
            Some(contents) => steps.push(Step {
                kind: StepKind::WriteFile {
                    path: marker_path,
                    contents: contents.clone(),
                },
                reason: "records the credentials PgBouncer loaded after the restart, so the next install does not restart it"
                    .to_string(),
                source: "the pooler's rendered auth file".to_string(),
            }),
            None => notes.push(
                "marula.pooler-auth is absent or stale and marula.env does not hold both passwords, \
                 so repair cannot say which credentials the pooler loaded. It leaves the marker \
                 alone; the next install or update restarts PgBouncer and writes it."
                    .to_string(),
            ),
        }
    }

    Ok(Plan {
        target: "compose",
        profile: record.profile.clone(),
        facts: HostFacts::detect(&dir),
        steps,
        manual: Vec::new(),
        notes,
        secret_names: Vec::new(),
        dropped: Vec::new(),
    })
}

/// Reads the files a restore will write, once, and checks each against the record.
///
/// The map is both the integrity check and the source of the plan's effective
/// env, so the bytes that were hashed are the bytes that are written. The pooler
/// marker is never taken from a backup: an update backup does not hold it, and
/// its value describes a running process, not a file.
fn read_backup(
    from: &Path,
    files: &BTreeMap<String, String>,
) -> Result<BTreeMap<String, String>, RepairError> {
    let mut restored = BTreeMap::new();
    for (name, recorded) in files {
        if name == super::POOLER_MARKER {
            continue;
        }
        let source = from.join(name);
        if !source.is_file() {
            continue;
        }
        let bytes = std::fs::read(&source).map_err(|error| {
            RepairError::Refused(format!("reading {}: {error}", source.display()))
        })?;
        let hash = record::sha256_hex(&bytes);
        // A backup from before an update holds the previous release's file.
        // Restoring it against the current record would leave the install
        // claiming a version its files are not, so the selected bytes have to be
        // the ones install.json records.
        if hash != *recorded {
            return Err(RepairError::Refused(format!(
                "{} does not hold what install.json records for {name} (recorded {recorded}, the                  backup has {hash}). Restoring it would leave the install describing a release its                  files are not. Pick a backup taken while the install matched the record, or move                  the install to that release with `marula update`.",
                source.display()
            )));
        }
        let contents = String::from_utf8(bytes).map_err(|error| {
            RepairError::Refused(format!(
                "{} is not text this build can write back: {error}",
                source.display()
            ))
        })?;
        restored.insert(name.clone(), contents);
    }
    Ok(restored)
}

/// The values the install will run with once this plan has run.
fn env_from_text(text: &str) -> BTreeMap<String, String> {
    let mut env = doctor::parse_env_file(text);
    plan::expand(&mut env);
    env
}

/// Rebuilds a missing owned file from the record and the plan's own env.
///
/// A reconstruction that does not match the recorded hash is refused: writing it
/// would leave the install holding a file the record does not describe, and the
/// next repair would report the drift this one created.
fn regenerate_checked(
    target: &ComposeTarget,
    record: &InstallRecord,
    name: &str,
    env: &BTreeMap<String, String>,
    dir: &Path,
    from: Option<&Path>,
) -> Result<String, RepairError> {
    let contents = target.regenerate(record, name, env)?.ok_or_else(|| {
        RepairError::Refused(match from {
            Some(from) => format!(
                "{} does not hold {name}, and this build cannot rebuild it from the record. Pick a \
                 backup that holds every file the record owns.",
                from.display()
            ),
            None => format!(
                "{} is missing and this build cannot regenerate it from the record. Restore it \
                 with `marula repair --restore-files --from <backup>`.",
                dir.join(name).display()
            ),
        })
    })?;
    if record
        .files
        .get(name)
        .is_some_and(|recorded| record::sha256_hex(contents.as_bytes()) != *recorded)
    {
        return Err(RepairError::Refused(format!(
            "{} is missing, and this build's reconstruction of it does not match what install.json \
             records. The record was written by another release: run `marula update` to the release \
             it names, or restore the file from a backup taken while the install matched the record.",
            dir.join(name).display()
        )));
    }
    Ok(contents)
}

fn ensure_same_dir(dir: &Path, record: &InstallRecord) -> Result<(), RepairError> {
    let given = std::fs::canonicalize(dir).unwrap_or_else(|_| dir.to_path_buf());
    let recorded = PathBuf::from(&record.dir);
    if given != recorded {
        return Err(RepairError::Refused(format!(
            "the record at {} names {}, not {}. Repair will not act on a directory the record \
             does not describe; pass --dir {}.",
            recorded.join(record::FILE_NAME).display(),
            recorded.display(),
            given.display(),
            recorded.display()
        )));
    }
    Ok(())
}

/// Whether a read-only Compose probe has an env file it can pass.
///
/// A missing live file is a refusal with the backup that can restore it, not a
/// `--env-file` error from Compose. A restore may probe with the backup's file,
/// because that is the env the write will put in place.
fn ensure_probe_env(
    target: &ComposeTarget,
    record: &InstallRecord,
    request: &Request,
) -> Result<(), RepairError> {
    let dir = PathBuf::from(&record.dir);
    if dir.join("marula.env").is_file() {
        return Ok(());
    }
    if !request.restore_files {
        let volume = plan::postgres_volume_for(&record.compose_project);
        return Err(RepairError::Refused(missing_env_message(
            target, &dir, &volume, record,
        )));
    }
    match request.from.as_ref() {
        Some(from) if from.join("marula.env").is_file() => Ok(()),
        Some(from) => Err(RepairError::Refused(format!(
            "{} has no marula.env, so it cannot be the backup this install is restored from.",
            from.display()
        ))),
        None => Err(RepairError::Refused(
            "--restore-files needs --from <backup directory>: repair does not guess which \
             backup holds the install's secrets."
                .to_string(),
        )),
    }
}

/// The refusal for a deleted `marula.env`, naming a backup a restore will take.
///
/// A restore refuses bytes that do not match the record, so recommending the
/// newest directory that merely holds the file would send the operator to a
/// command that refuses. The message names the newest backup a restore accepts,
/// and says why when none is.
fn missing_env_message(
    target: &ComposeTarget,
    dir: &Path,
    volume: &str,
    record: &InstallRecord,
) -> String {
    let env = dir.join("marula.env");
    if let Some(backup) = restorable_backups(target, dir, record).first() {
        return format!(
            "{} is missing, and the record holds no secrets to recreate it. The newest backup \
             that can restore it is {}: run `marula repair --restore-files --from {}`.",
            env.display(),
            backup.join("marula.env").display(),
            backup.display()
        );
    }
    if let Some(backup) = newest_backup_env(dir) {
        return format!(
            "{} is missing, and the record holds no secrets to recreate it. {} holds a marula.env, \
             but not the bytes install.json records, so a restore would refuse it. Without the file \
             there is no password the existing {volume} volume would accept: find a backup taken \
             while this install matched the record, or reinstall and decide what to do with the \
             volume.",
            env.display(),
            backup.display()
        );
    }
    format!(
        "{} is missing, and no backup holds it. Without the file there is no password the \
         existing {volume} volume would accept, so repair refuses rather than writing a new one. \
         Reinstall and decide what to do with the volume.",
        env.display(),
    )
}

/// The backup directories a restore would accept, newest first.
///
/// One of the two naming schemes is an update's `<version>-<stamp>` and the
/// other is repair's `repair-<stamp>`, so the directory name does not order
/// them; the stamp does. A candidate has to hold `marula.env`, and every owned
/// file it holds has to match the record — the same check the restore planner
/// applies. The pooler marker is exempt: no backup holds it.
fn restorable_backups(target: &ComposeTarget, dir: &Path, record: &InstallRecord) -> Vec<PathBuf> {
    let backups = dir.join("backups");
    let Ok(entries) = std::fs::read_dir(&backups) else {
        return Vec::new();
    };
    let mut candidates: Vec<(String, PathBuf)> = entries
        .filter_map(Result::ok)
        .map(|entry| entry.path())
        .filter(|path| path.is_dir() && path.join("marula.env").is_file())
        .filter(|path| backup_restorable(target, record, path))
        .map(|path| (backup_stamp(&path), path))
        .collect();
    candidates.sort_by(|left, right| left.0.cmp(&right.0).then_with(|| left.1.cmp(&right.1)));
    candidates.into_iter().rev().map(|(_, path)| path).collect()
}

/// Whether a restore started from this backup would plan and complete.
///
/// The same checks the planner runs: every file the backup holds matches the
/// record, and every owned file it lacks can be rebuilt from its env and still
/// match. A recommendation that skipped this could name a backup the next
/// command refuses.
fn backup_restorable(target: &ComposeTarget, record: &InstallRecord, backup: &Path) -> bool {
    let Ok(text) = std::fs::read_to_string(backup.join("marula.env")) else {
        return false;
    };
    let env = env_from_text(&text);
    let Ok(restored) = read_backup(backup, &record.files) else {
        return false;
    };
    record.files.keys().all(|name| {
        name == super::POOLER_MARKER
            || restored.contains_key(name)
            || regenerate_checked(target, record, name, &env, backup, Some(backup)).is_ok()
    })
}

/// The newest backup directory that holds `marula.env`, whatever its bytes.
fn newest_backup_env(dir: &Path) -> Option<PathBuf> {
    let backups = dir.join("backups");
    let entries = std::fs::read_dir(&backups).ok()?;
    let mut candidates: Vec<(String, PathBuf)> = entries
        .filter_map(Result::ok)
        .map(|entry| entry.path())
        .filter(|path| path.join("marula.env").is_file())
        .map(|path| (backup_stamp(&path), path))
        .collect();
    candidates.sort_by(|left, right| left.0.cmp(&right.0).then_with(|| left.1.cmp(&right.1)));
    candidates.pop().map(|(_, path)| path)
}

/// The `YYYYMMDDTHHMMSSZ` stamp both backup schemes end with.
///
/// ISO basic format sorts lexicographically, so the stamp alone orders the two
/// schemes chronologically. A directory that ends with something else falls
/// back to its modification time, and an unreadable one sorts first.
fn backup_stamp(path: &Path) -> String {
    let name = path
        .file_name()
        .and_then(|name| name.to_str())
        .unwrap_or_default();
    let stamp = name.rsplit_once('-').map_or("", |(_, stamp)| stamp);
    if looks_like_stamp(stamp) {
        return stamp.to_string();
    }
    std::fs::metadata(path)
        .and_then(|metadata| metadata.modified())
        .map(|time| {
            chrono::DateTime::<chrono::Utc>::from(time)
                .format("%Y%m%dT%H%M%SZ")
                .to_string()
        })
        .unwrap_or_default()
}

fn looks_like_stamp(value: &str) -> bool {
    let bytes = value.as_bytes();
    bytes.len() == 16
        && bytes[8] == b'T'
        && bytes[15] == b'Z'
        && bytes[..8].iter().all(u8::is_ascii_digit)
        && bytes[9..15].iter().all(u8::is_ascii_digit)
}

fn backup_current(dir: &Path, files: &BTreeMap<String, String>) -> Result<PathBuf, RepairError> {
    let stamp = super::backup::stamp_now();
    // The leaf is created exclusively: two restores in the same second would
    // otherwise share a name, and the second copy would replace the only saved
    // copy of the bytes the first restore overwrote.
    let target = create_backup_leaf(&dir.join("backups"), &format!("repair-{stamp}"))?;
    for name in files.keys() {
        let source = record::owned_path(dir, name).map_err(RepairError::Refused)?;
        if !source.is_file() {
            continue;
        }
        let copy = target.join(name);
        if let Some(parent) = copy.parent() {
            std::fs::create_dir_all(parent).map_err(|error| {
                RepairError::NeedsPerson(format!(
                    "could not create {}: {error}. Nothing was overwritten.",
                    parent.display()
                ))
            })?;
        }
        std::fs::copy(&source, &copy).map_err(|error| {
            RepairError::NeedsPerson(format!(
                "could not back up {} to {}: {error}. Nothing was overwritten.",
                source.display(),
                copy.display()
            ))
        })?;
    }
    Ok(target)
}

/// Creates a backup leaf that no run has used, or reports why it cannot.
fn create_backup_leaf(backups: &Path, name: &str) -> Result<PathBuf, RepairError> {
    super::backup::create_leaf(backups, name)
        .map_err(|reason| RepairError::NeedsPerson(format!("{reason}. Nothing was overwritten.")))
}

fn confirm_restore(dir: &Path, request: &Request) -> Result<(), RepairError> {
    if request.yes {
        return Ok(());
    }
    if request.no_input || !std::io::stdin().is_terminal() {
        return Err(RepairError::Refused(
            "restoring files overwrites the current ones. Pass --yes to confirm in a script, \
             or run it on a terminal to type the directory name."
                .to_string(),
        ));
    }
    let expected = dir
        .file_name()
        .and_then(|name| name.to_str())
        .unwrap_or_default()
        .to_string();
    eprintln!(
        "restoring overwrites the files the record owns. Type the install directory's name \
         ({expected}) to continue:"
    );
    let mut answer = String::new();
    std::io::stdin().read_line(&mut answer).map_err(|error| {
        RepairError::Refused(format!("could not read the confirmation: {error}"))
    })?;
    if answer.trim() != expected {
        return Err(RepairError::Refused(
            "the name did not match, so nothing was restored.".to_string(),
        ));
    }
    Ok(())
}

fn write_step(path: PathBuf, contents: String, reason: String) -> Step {
    Step {
        kind: StepKind::WriteFile { path, contents },
        reason,
        source: "install.json".to_string(),
    }
}

fn print_plan(plan: &Plan, output: Output) {
    for (index, step) in plan.steps.iter().enumerate() {
        println!(
            "{}",
            grammar::step_line(output, index, &step.headline(), "", &step.source)
        );
    }
    if plan.steps.is_empty() {
        println!("  nothing: the recorded files are present and the services are running.");
    }
}

fn render_human(
    plan: &Plan,
    record: &InstallRecord,
    dir: &Path,
    output: Output,
    apply: bool,
) -> String {
    let health = grammar::health_sentence(dir);
    let mut doc = Document::new(output, &record.version, dir, &record.profile, &health);
    let body = if plan.steps.is_empty() {
        "  nothing: the recorded files are present and the services are running.".to_string()
    } else {
        plan.steps
            .iter()
            .enumerate()
            .map(|(index, step)| {
                grammar::step_line(output, index, &step.headline(), &step.reason, &step.source)
            })
            .collect::<Vec<_>>()
            .join("\n")
    };
    doc.section(grammar::REPAIR_WILL_DO, &body);
    let mut not_do =
        "  change a value, rotate a secret, change the version, or delete data.".to_string();
    for note in &plan.notes {
        not_do.push_str(&format!("\n  {note}"));
    }
    doc.section(grammar::REPAIR_WILL_NOT_DO, &not_do);
    if !plan.manual.is_empty() {
        doc.section(
            grammar::AFTER_THIS,
            &plan
                .manual
                .iter()
                .map(|item| format!("  {item}"))
                .collect::<Vec<_>>()
                .join("\n"),
        );
    }
    let next = if apply || plan.steps.is_empty() {
        grammar::status_next(dir)
    } else {
        format!(
            "Run `marula repair --dir {} --apply` to apply these steps.",
            grammar::shell_arg(&dir.display().to_string())
        )
    };
    doc.finish(Some(&next))
}

/// The owned files missing or changed since the record was written.
///
/// The plan treats these differently: a missing file is rebuilt, a drifted one
/// is named and left alone. The UI draws that distinction as two cards, so it
/// reads them from the record directly rather than parsing the notes.
fn file_gaps(record: &InstallRecord) -> (Vec<String>, Vec<String>) {
    let dir = PathBuf::from(&record.dir);
    let mut drift = Vec::new();
    let mut missing = Vec::new();
    for (name, hash) in &record.files {
        if name == super::POOLER_MARKER {
            continue;
        }
        let Ok(path) = record::owned_path(&dir, name) else {
            continue;
        };
        if !path.exists() {
            missing.push(name.clone());
            continue;
        }
        if let Ok(bytes) = std::fs::read(&path) {
            if record::sha256_hex(&bytes) != *hash {
                drift.push(name.clone());
            }
        }
    }
    (drift, missing)
}

/// Backup directories a restore would accept, newest first, as display paths.
pub(crate) fn restorable_backup_paths(record: &InstallRecord) -> Vec<String> {
    let dir = PathBuf::from(&record.dir);
    let target = ComposeTarget::new(
        crate::deploy::descriptor(),
        PathBuf::from(&record.compose_file),
    )
    .with_env_file(dir.join("marula.env"))
    .with_project(record.compose_project.clone());
    restorable_backups(&target, &dir, record)
        .into_iter()
        .map(|path| path.display().to_string())
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::install::plan::{ImageSource, RestartPolicy};

    const ENV: &str = "POSTGRES_PASSWORD=ownerpassword\n\
                       MARULA_APP_PASSWORD=apppassword\n\
                       MARULA_APP_DATABASE_URL=postgres://marula_app:apppassword@postgres:5432/marula\n";

    fn scratch(name: &str) -> PathBuf {
        let dir =
            std::env::temp_dir().join(format!("marula-repair-{name}-{}", uuid::Uuid::now_v7()));
        std::fs::create_dir_all(dir.join("deploy")).expect("a scratch dir");
        std::fs::write(dir.join("deploy/docker-compose.yml"), "services: {}\n")
            .expect("a compose file");
        std::fs::write(dir.join("marula.env"), ENV).expect("env");
        std::fs::write(
            dir.join("marula.restart.yml"),
            "services:\n  core-api:\n    restart: unless-stopped\n",
        )
        .expect("restart");
        std::fs::write(dir.join("VERSION"), "0.9.0\n").expect("version");
        dir
    }

    fn record(dir: &Path) -> InstallRecord {
        let target = target(dir);
        // The installer writes the restart override itself, so the fixture
        // writes the same bytes: a stand-in would hash differently and every
        // reconstruction would be refused as another release's file.
        let mut record = InstallRecord::new(
            dir,
            "split",
            "compose",
            "0.9.0",
            ImageSource::Build,
            RestartPolicy::UnlessStopped,
            &dir.join("deploy/docker-compose.yml"),
            BTreeMap::new(),
        );
        let env = target.recorded_env(&record).expect("env");
        let restart = target
            .regenerate(&record, "marula.restart.yml", &env)
            .expect("no error")
            .expect("the restart override");
        std::fs::write(dir.join("marula.restart.yml"), restart).expect("the restart override");

        for name in ["marula.env", "marula.restart.yml", "VERSION"] {
            let bytes = std::fs::read(dir.join(name)).expect("an owned file");
            record
                .files
                .insert(name.to_string(), record::sha256_hex(&bytes));
        }
        record
    }

    fn target(dir: &Path) -> ComposeTarget {
        ComposeTarget::new(
            crate::deploy::descriptor(),
            dir.join("deploy/docker-compose.yml"),
        )
    }

    fn running(target: &ComposeTarget, record: &InstallRecord) -> BTreeMap<String, String> {
        let env = target.recorded_env(record).expect("env");
        target
            .recorded_long_running_in(record, &env)
            .expect("services")
            .into_iter()
            .map(|name| (name, "running".to_string()))
            .collect()
    }

    fn request() -> Request {
        Request::default()
    }

    #[test]
    fn a_missing_generated_overlay_is_rewritten() {
        let dir = scratch("overlay");
        let record = record(&dir);
        let target = target(&dir);
        std::fs::remove_file(dir.join("marula.restart.yml")).expect("delete the overlay");

        let plan = plan(
            &target,
            &record,
            &request(),
            &running(&target, &record),
            false,
        )
        .expect("a plan");

        let written = plan
            .steps
            .iter()
            .find_map(|step| match &step.kind {
                StepKind::WriteFile { path, contents } if path.ends_with("marula.restart.yml") => {
                    Some(contents)
                }
                _ => None,
            })
            .expect("the overlay is rewritten");
        assert!(written.contains("core-api"), "{written}");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn an_edited_env_is_reported_and_left_alone() {
        let dir = scratch("drift");
        let record = record(&dir);
        let target = target(&dir);
        std::fs::write(
            dir.join("marula.env"),
            format!("{ENV}CORS_ORIGIN=https://app.example\n"),
        )
        .expect("edit");

        let plan = plan(
            &target,
            &record,
            &request(),
            &running(&target, &record),
            false,
        )
        .expect("a plan");

        assert!(
            !plan.steps.iter().any(|step| matches!(
                &step.kind,
                StepKind::WriteFile { path, .. } if path.ends_with("marula.env")
            )),
            "an edit is not overwritten: {:?}",
            plan.steps
        );
        assert!(
            plan.notes.iter().any(|note| note.contains("drifted")),
            "the drift is named: {:?}",
            plan.notes
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_deleted_env_names_the_newest_backup_and_refuses() {
        let dir = scratch("missing-env");
        let record = record(&dir);
        let target = target(&dir);
        let backup = dir.join("backups/0.9.0-20261212T000000Z");
        std::fs::create_dir_all(&backup).expect("backup dir");
        std::fs::write(backup.join("marula.env"), ENV).expect("backup env");
        std::fs::remove_file(dir.join("marula.env")).expect("delete the env");

        let error = plan(
            &target,
            &record,
            &request(),
            &running(&target, &record),
            true,
        )
        .expect_err("a deleted env is refused");

        let message = error.to_string();
        assert!(message.contains("backups"), "{message}");
        assert!(message.contains("--restore-files"), "{message}");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_missing_compose_file_stops_before_any_write() {
        let dir = scratch("missing-compose");
        let record = record(&dir);
        let target = target(&dir);
        std::fs::remove_file(dir.join("deploy/docker-compose.yml")).expect("delete the compose");

        let error = plan(&target, &record, &request(), &BTreeMap::new(), false)
            .expect_err("a missing compose file is refused");

        assert!(error.to_string().contains("compose file"), "{error}");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_healthy_install_has_nothing_to_do() {
        let dir = scratch("healthy");
        let record = record(&dir);
        let target = target(&dir);

        let plan = plan(
            &target,
            &record,
            &request(),
            &running(&target, &record),
            false,
        )
        .expect("a plan");

        assert!(plan.steps.is_empty(), "{:?}", plan.steps);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_stopped_service_adds_the_start_step() {
        let dir = scratch("stopped");
        let record = record(&dir);
        let target = target(&dir);
        let mut states = running(&target, &record);
        states.insert("core-api".to_string(), "exited".to_string());

        let plan = plan(&target, &record, &request(), &states, false).expect("a plan");

        assert!(
            plan.steps.iter().any(|step| matches!(
                &step.kind,
                StepKind::Run { args, .. } if args.iter().any(|arg| arg == "up")
            )),
            "a stopped service is started: {:?}",
            plan.steps
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_deleted_tls_directory_is_created_before_the_start() {
        let dir = scratch("tls-dir-gone");
        std::fs::write(
            dir.join("marula.env"),
            format!("{ENV}MARULA_POSTGRES_SSL=on\n"),
        )
        .expect("env");
        let record = record(&dir);
        let target = target(&dir);
        let mut states = running(&target, &record);
        states.insert("core-api".to_string(), "exited".to_string());

        let plan = plan(&target, &record, &request(), &states, false).expect("a plan");

        let tls_dir = crate::install::record::absolute_dir(&dir).join("tls");
        let created = plan.steps.iter().position(
            |step| matches!(&step.kind, StepKind::CreateDir { path, .. } if path == &tls_dir),
        );
        let started = plan.steps.iter().position(|step| {
            matches!(&step.kind, StepKind::Run { args, .. } if args.iter().any(|arg| arg == "up"))
        });
        let created = created.expect("the directory is created as the operator");
        let started = started.expect("the stack is started");
        assert!(
            created < started,
            "the directory is created before the start that reads it: {:?}",
            plan.steps
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_deleted_tls_directory_is_created_before_the_pooler_copy() {
        let dir = scratch("tls-dir-gone-pooled");
        std::fs::write(
            dir.join("marula.env"),
            format!(
                "{ENV}MARULA_POSTGRES_SSL=on\n\
                 MARULA_APP_DATABASE_URL=postgres://marula_app:apppassword@pgbouncer:6432/marula\n"
            ),
        )
        .expect("env");
        let mut record = record(&dir);
        record
            .files
            .insert(super::super::POOLER_MARKER.to_string(), "0".repeat(64));
        std::fs::write(dir.join(super::super::POOLER_MARKER), "stale\n").expect("the marker");
        let target = target(&dir);
        let mut states = running(&target, &record);
        states.insert("core-api".to_string(), "exited".to_string());

        let plan = plan(&target, &record, &request(), &states, false).expect("a plan");

        let tls_dir = crate::install::record::absolute_dir(&dir).join("tls");
        let created = plan
            .steps
            .iter()
            .position(
                |step| matches!(&step.kind, StepKind::CreateDir { path, .. } if path == &tls_dir),
            )
            .expect("the directory is created as the operator");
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
            .expect("the leaves are copied for the pooler");
        assert!(
            created < copied,
            "the directory exists before a run can create it as root: {:?}",
            plan.steps
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_missing_file_the_record_cannot_rebuild_is_refused() {
        let dir = scratch("unknown");
        let mut record = record(&dir);
        record
            .files
            .insert("notes.txt".to_string(), record::sha256_hex(b"gone\n"));
        let target = target(&dir);

        let error = plan(
            &target,
            &record,
            &request(),
            &running(&target, &record),
            false,
        )
        .expect_err("an unknown owned file is refused");

        assert!(error.to_string().contains("--restore-files"), "{error}");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn restore_writes_the_files_the_backup_holds() {
        let dir = scratch("restore");
        let record = record(&dir);
        let target = target(&dir);
        std::fs::write(
            dir.join("marula.env"),
            format!("{ENV}CORS_ORIGIN=https://app.example\n"),
        )
        .expect("edit");
        let backup = dir.join("backups/0.9.0-20261212T000000Z");
        std::fs::create_dir_all(&backup).expect("backup dir");
        std::fs::write(backup.join("marula.env"), ENV).expect("backup env");
        std::fs::write(backup.join("VERSION"), "0.9.0\n").expect("backup version");

        let request = Request {
            restore_files: true,
            from: Some(backup),
            ..Request::default()
        };
        let plan = plan(
            &target,
            &record,
            &request,
            &running(&target, &record),
            false,
        )
        .expect("a plan");

        let env = plan
            .steps
            .iter()
            .find_map(|step| match &step.kind {
                StepKind::WriteFile { path, contents } if path.ends_with("marula.env") => {
                    Some(contents)
                }
                _ => None,
            })
            .expect("the env is restored");
        assert_eq!(env, ENV);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn the_json_object_carries_the_contract_fields() {
        let dir = scratch("json");
        let record = record(&dir);
        let target = target(&dir);
        let plan = plan(
            &target,
            &record,
            &request(),
            &running(&target, &record),
            false,
        )
        .expect("a plan");
        let outcome = Outcome {
            record: Some(record.clone()),
            plan: Some(plan),
            ..Outcome::default()
        };

        let value: serde_json::Value = serde_json::from_str(&outcome.json()).expect("valid JSON");

        assert_eq!(value["schema"], "marula.repair/1");
        assert_eq!(value["installed"]["profile"], "split");
        assert!(value["plan"].is_array());
        assert!(value["changes"].is_array());
        assert!(value["keeps"].is_array());
        assert!(value["manual"].is_array());
        assert!(value["applied"].is_array());
        assert!(value["doctor"].is_array());
        assert!(value["notes"].is_array());
        assert!(value["drift"].is_array());
        assert!(value["missing"].is_array());
        assert!(value["backups"].is_array());
        assert!(value["error"].is_null());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_refusal_is_one_json_object_with_its_exit_code() {
        let dir = std::env::temp_dir().join(format!("marula-repair-json-{}", uuid::Uuid::now_v7()));
        std::fs::create_dir_all(&dir).expect("a scratch dir");
        let outcome = execute(
            &dir,
            &Request {
                json: true,
                ..Request::default()
            },
        );

        let value: serde_json::Value =
            serde_json::from_str(&outcome.json()).expect("a refusal is still one document");
        assert_eq!(outcome.code(), 2);
        assert_eq!(value["error"]["kind"], "refused");
        assert!(value["installed"].is_null());
        assert!(
            value["error"]["message"]
                .as_str()
                .is_some_and(|message| message.contains("install.json")),
            "{value}"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn no_install_exits_two_without_writing() {
        let dir = std::env::temp_dir().join(format!("marula-repair-none-{}", uuid::Uuid::now_v7()));
        std::fs::create_dir_all(&dir).expect("a scratch dir");
        let code = run(&dir, &Request::default());
        assert_eq!(code, 2, "a missing install is a refusal");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn restore_without_a_backup_is_refused() {
        let dir = scratch("restore-no-from");
        let record = record(&dir);
        let target = target(&dir);
        let request = Request {
            restore_files: true,
            ..Request::default()
        };

        let error = plan(
            &target,
            &record,
            &request,
            &running(&target, &record),
            false,
        )
        .expect_err("a restore needs a backup");

        assert!(error.to_string().contains("--from"), "{error}");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_version_mismatch_points_at_update() {
        let dir = scratch("version");
        let mut record = record(&dir);
        // Never use the workspace version here: this test needs an older
        // installed version even when the package version matches the fixture.
        record.version = "0.0.0".to_string();
        let target = target(&dir);

        let plan = plan(
            &target,
            &record,
            &request(),
            &running(&target, &record),
            false,
        )
        .expect("a plan");

        assert!(
            plan.notes.iter().any(|note| note.contains("marula update")),
            "the mismatch names update: {:?}",
            plan.notes
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    const POOLED_ENV: &str = "POSTGRES_PASSWORD=ownerpassword\n\
                              MARULA_APP_PASSWORD=apppassword\n\
                              MARULA_APP_DATABASE_URL=postgres://marula_app:apppassword@pgbouncer:6432/marula\n\
                              MARULA_WORKER_APP_DATABASE_URL=postgres://marula_app:apppassword@pgbouncer:6432/marula\n";

    const DIRECT_ENV: &str = "POSTGRES_PASSWORD=ownerpassword\n\
                              MARULA_APP_PASSWORD=apppassword\n\
                              MARULA_APP_DATABASE_URL=postgres://marula_app:apppassword@postgres:5432/marula\n\
                              MARULA_WORKER_APP_DATABASE_URL=postgres://marula_app:apppassword@postgres:5432/marula\n";

    fn restore(from: &Path) -> Request {
        Request {
            restore_files: true,
            from: Some(from.to_path_buf()),
            ..Request::default()
        }
    }

    /// A backup that holds the three files `scratch` writes, as an update would.
    fn backup_of(dir: &Path, name: &str) -> PathBuf {
        let backup = dir.join("backups").join(name);
        std::fs::create_dir_all(&backup).expect("a backup directory");
        for file in ["marula.env", "marula.restart.yml", "VERSION"] {
            std::fs::copy(dir.join(file), backup.join(file)).expect("a copied file");
        }
        backup
    }

    fn run_args(plan: &Plan) -> Vec<Vec<String>> {
        plan.steps
            .iter()
            .filter_map(|step| match &step.kind {
                StepKind::Run { args, .. } => Some(args.clone()),
                StepKind::WriteFile { .. } | StepKind::CreateDir { .. } => None,
            })
            .collect()
    }

    fn writes(plan: &Plan, name: &str) -> Option<String> {
        plan.steps.iter().find_map(|step| match &step.kind {
            StepKind::WriteFile { path, contents } if path.ends_with(name) => {
                Some(contents.clone())
            }
            _ => None,
        })
    }

    fn step_number(plan: &Plan, matches: impl Fn(&Step) -> bool) -> Option<usize> {
        plan.steps.iter().position(matches)
    }

    #[test]
    fn the_start_names_the_project_the_record_holds() {
        let dir = scratch("project");
        let record = record(&dir);
        let target = target(&dir).with_project("staged");
        let env = target.recorded_env(&record).expect("env");

        let step = target
            .repair_up_step(&record, &env, &[])
            .expect("the start step");
        let StepKind::Run { args, .. } = step.kind else {
            unreachable!("the start is a run")
        };
        assert!(
            args.windows(2)
                .any(|pair| pair == ["--project-name", "staged"]),
            "the start addresses the recorded project: {args:?}"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_restored_env_decides_the_services_the_start_names() {
        let dir = scratch("restore-pooled");
        std::fs::write(dir.join("marula.env"), POOLED_ENV).expect("the pooled env");
        let record = record(&dir);
        let backup = backup_of(&dir, "0.9.0-20261212T000000Z");
        // The live file drifted to a direct URL after the backup was taken, so
        // planning the start from it would drop the pooler the restore puts
        // back into marula.env.
        std::fs::write(dir.join("marula.env"), DIRECT_ENV).expect("a drifted live env");
        let target = target(&dir);

        let plan = plan(
            &target,
            &record,
            &restore(&backup),
            &running(&target, &record),
            false,
        )
        .expect("a plan");

        let start = run_args(&plan)
            .into_iter()
            .find(|args| args.contains(&"up".to_string()))
            .expect("an up step");
        assert!(
            start.windows(2).any(|pair| pair == ["--profile", "pooler"]),
            "the restored shape dials the pooler: {start:?}"
        );
        assert!(
            start.iter().any(|arg| arg == "pgbouncer"),
            "the restored shape starts the pooler: {start:?}"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_missing_env_is_refused_before_the_probe_can_fail() {
        let dir = scratch("probe-missing");
        let record = record(&dir);
        backup_of(&dir, "0.9.0-20261212T000000Z");
        std::fs::remove_file(dir.join("marula.env")).expect("delete the env");
        let target = target(&dir);

        let error = ensure_probe_env(&target, &record, &Request::default())
            .expect_err("a deleted env is a refusal, not a Compose read");

        assert!(error.to_string().contains("--restore-files"), "{error}");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_restore_source_satisfies_the_probe_gate() {
        let dir = scratch("probe-restore");
        let record = record(&dir);
        let backup = backup_of(&dir, "0.9.0-20261212T000000Z");
        std::fs::remove_file(dir.join("marula.env")).expect("delete the env");
        let target = target(&dir);

        ensure_probe_env(&target, &record, &restore(&backup))
            .expect("the backup's env is the one the restore writes");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn the_restore_password_check_reads_the_backup() {
        let dir = scratch("restore-password");
        let record = record(&dir);
        let backup = backup_of(&dir, "0.9.0-20261212T000000Z");
        // The live env lost its password; the backup still holds the one the
        // volume was initialised with, so the restore is the repair.
        std::fs::write(dir.join("marula.env"), "MARULA_APP_PASSWORD=apppassword\n")
            .expect("a blank live password");
        let target = target(&dir);

        let plan = plan(
            &target,
            &record,
            &restore(&backup),
            &running(&target, &record),
            true,
        );
        assert!(
            plan.is_ok(),
            "the backup's password is the one that counts: {plan:?}"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_restore_into_a_volume_is_refused_when_the_backup_has_no_password() {
        let dir = scratch("restore-blank");
        // The backup holds the file the record hashes, and that file has no
        // owner password: the guard has to be what refuses it, not the
        // integrity check.
        std::fs::write(dir.join("marula.env"), "MARULA_APP_PASSWORD=apppassword\n")
            .expect("a blank live password");
        let record = record(&dir);
        let backup = backup_of(&dir, "0.9.0-20261212T000000Z");
        let target = target(&dir);

        let error = plan(
            &target,
            &record,
            &restore(&backup),
            &running(&target, &record),
            true,
        )
        .expect_err("a blank password cannot be repaired against a volume");

        assert!(error.to_string().contains("POSTGRES_PASSWORD"), "{error}");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_backup_that_differs_from_the_record_is_refused() {
        let dir = scratch("restore-stale");
        let record = record(&dir);
        let backup = backup_of(&dir, "0.9.0-20261212T000000Z");
        std::fs::write(backup.join("VERSION"), "0.8.0\n").expect("an older version");
        let target = target(&dir);

        let error = plan(
            &target,
            &record,
            &restore(&backup),
            &running(&target, &record),
            false,
        )
        .expect_err("a backup from another release is refused");

        let message = error.to_string();
        assert!(message.contains("install.json records"), "{message}");
        assert!(message.contains("VERSION"), "{message}");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_restore_rebuilds_a_file_the_backup_lacks() {
        let dir = scratch("restore-missing");
        let record = record(&dir);
        let backup = backup_of(&dir, "0.9.0-20261212T000000Z");
        std::fs::remove_file(backup.join("VERSION")).expect("the backup has no VERSION");
        let target = target(&dir);

        let plan = plan(
            &target,
            &record,
            &restore(&backup),
            &running(&target, &record),
            false,
        )
        .expect("a plan");

        assert_eq!(
            writes(&plan, "VERSION").as_deref(),
            Some("0.9.0\n"),
            "a file the record can rebuild is not skipped: {:?}",
            plan.steps
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_current_pooler_marker_needs_no_restart() {
        let dir = scratch("marker-current");
        std::fs::write(dir.join("marula.env"), POOLED_ENV).expect("the pooled env");
        let mut record = record(&dir);
        let fingerprint =
            super::super::compose::pooler_fingerprint(&record_marker_env()).expect("fingerprint");
        std::fs::write(dir.join(super::super::POOLER_MARKER), &fingerprint).expect("the marker");
        record.files.insert(
            super::super::POOLER_MARKER.to_string(),
            record::sha256_hex(fingerprint.as_bytes()),
        );
        let target = target(&dir);

        let plan = plan(
            &target,
            &record,
            &request(),
            &running(&target, &record),
            false,
        )
        .expect("a plan");

        assert!(
            !run_args(&plan)
                .iter()
                .any(|args| args.iter().any(|arg| arg == "restart")),
            "a marker that matches the env needs no restart: {:?}",
            plan.steps
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_missing_pooler_marker_is_written_only_behind_the_restart() {
        let dir = scratch("marker-missing");
        std::fs::write(dir.join("marula.env"), POOLED_ENV).expect("the pooled env");
        let mut record = record(&dir);
        let fingerprint =
            super::super::compose::pooler_fingerprint(&record_marker_env()).expect("fingerprint");
        // The install wrote the marker and it was deleted. Its content is not
        // derivable from the env alone, which is why a plan that writes it has
        // to restart the pooler first.
        record.files.insert(
            super::super::POOLER_MARKER.to_string(),
            record::sha256_hex(fingerprint.as_bytes()),
        );
        let target = target(&dir);
        assert!(
            target
                .regenerate(&record, super::super::POOLER_MARKER, &record_marker_env())
                .expect("no error")
                .is_none(),
            "the marker is never rebuilt from values alone"
        );

        let plan = plan(
            &target,
            &record,
            &request(),
            &running(&target, &record),
            false,
        )
        .expect("a plan");

        let rendered = step_number(&plan, |step| {
            matches!(&step.kind, StepKind::Run { args, .. }
                if args.iter().any(|arg| arg == "run")
                    && args.iter().any(|arg| arg == "pooler-auth"))
        })
        .expect("the auth file is rendered first");
        let restarted = step_number(&plan, |step| {
            matches!(&step.kind, StepKind::Run { args, .. }
                if args.last() == Some(&"pgbouncer".to_string())
                    && args.iter().any(|arg| arg == "restart"))
        })
        .expect("the pooler is restarted");
        let started = step_number(&plan, |step| {
            matches!(&step.kind, StepKind::Run { args, .. } if args.contains(&"up".to_string()))
        })
        .expect("the stack is started");
        let written = step_number(&plan, |step| {
            matches!(&step.kind, StepKind::WriteFile { path, .. }
                if path.ends_with(super::super::POOLER_MARKER))
        })
        .expect("the marker is written");
        assert!(
            rendered < restarted && restarted < started && started < written,
            "render, restart, start, then the marker: {:?}",
            plan.steps
        );
        assert_eq!(
            writes(&plan, super::super::POOLER_MARKER).as_deref(),
            Some(fingerprint.as_str())
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    fn record_marker_env() -> BTreeMap<String, String> {
        doctor::parse_env_file(POOLED_ENV)
    }

    #[test]
    fn a_marker_with_no_pooler_in_the_effective_env_is_left_alone() {
        let dir = scratch("marker-direct");
        std::fs::write(dir.join("marula.env"), DIRECT_ENV).expect("a direct env");
        let mut record = record(&dir);
        record
            .files
            .insert(super::super::POOLER_MARKER.to_string(), "0".repeat(64));
        let target = target(&dir);

        let plan = plan(
            &target,
            &record,
            &request(),
            &running(&target, &record),
            false,
        )
        .expect("a plan");

        assert!(
            !run_args(&plan).iter().any(|args| args
                .iter()
                .any(|arg| arg == "pooler-auth" || arg == "pgbouncer")),
            "a config that does not dial the pooler never reloads it: {:?}",
            plan.steps
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_reconstruction_that_differs_from_the_record_is_refused() {
        let dir = scratch("regen-mismatch");
        let mut record = record(&dir);
        record.files.insert(
            "marula.restart.yml".to_string(),
            record::sha256_hex(b"another release's override\n"),
        );
        std::fs::remove_file(dir.join("marula.restart.yml")).expect("delete the overlay");
        let target = target(&dir);

        let error = plan(
            &target,
            &record,
            &request(),
            &running(&target, &record),
            false,
        )
        .expect_err("a file this build cannot reproduce is not written");

        assert!(
            error.to_string().contains("install.json records"),
            "{error}"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn the_deleted_env_names_a_backup_the_restore_accepts() {
        let dir = scratch("restore-hint");
        let record = record(&dir);
        let matching = backup_of(&dir, "repair-20260303T000000Z");
        let stale = backup_of(&dir, "0.9.0-20251212T000000Z");
        std::fs::write(stale.join("marula.env"), "POSTGRES_PASSWORD=other\n")
            .expect("a backup from another password");
        std::fs::remove_file(dir.join("marula.env")).expect("delete the env");
        let target = target(&dir);

        let error = plan(
            &target,
            &record,
            &request(),
            &running(&target, &record),
            true,
        )
        .expect_err("a deleted env is refused");

        let message = error.to_string();
        assert!(
            message.contains(&matching.display().to_string()),
            "the matching backup is named: {message}"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn the_deleted_env_says_when_no_backup_matches() {
        let dir = scratch("restore-hint-none");
        let record = record(&dir);
        let stale = backup_of(&dir, "0.9.0-20251212T000000Z");
        std::fs::write(stale.join("marula.env"), "POSTGRES_PASSWORD=other\n")
            .expect("a backup from another password");
        std::fs::remove_file(dir.join("marula.env")).expect("delete the env");
        let target = target(&dir);

        let error = plan(
            &target,
            &record,
            &request(),
            &running(&target, &record),
            true,
        )
        .expect_err("a deleted env is refused");

        let message = error.to_string();
        assert!(
            message.contains("not the bytes install.json records"),
            "a backup the restore would refuse is not recommended: {message}"
        );
        assert!(
            !message.contains("--restore-files --from"),
            "no command is offered for a backup that would be refused: {message}"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_build_install_ignores_an_images_overlay_left_by_a_registry_one() {
        let dir = scratch("images-stale");
        let record = record(&dir);
        // The file exists but the record says this is a build install, so the
        // overlay would pin digests and drop the build the record names.
        std::fs::write(dir.join("marula.images.yml"), "services: {}\n").expect("a stale overlay");
        let target = target(&dir);
        let mut states = running(&target, &record);
        states.insert("core-api".to_string(), "exited".to_string());

        let plan = plan(&target, &record, &request(), &states, false).expect("a plan");

        let start = run_args(&plan)
            .into_iter()
            .find(|args| args.contains(&"up".to_string()))
            .expect("an up step");
        assert!(
            !start.iter().any(|arg| arg.ends_with("marula.images.yml")),
            "a build install does not pass a registry override: {start:?}"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn an_interrupted_restore_leaves_the_start_pending() {
        let dir = scratch("restore-pending");
        let record = record(&dir);
        let target = target(&dir);
        mark_restore_pending(&dir).expect("the pending marker");

        let plan = plan(
            &target,
            &record,
            &request(),
            &running(&target, &record),
            false,
        )
        .expect("a plan");

        assert!(
            run_args(&plan)
                .iter()
                .any(|args| args.contains(&"up".to_string())),
            "the pending start is not forgotten: {:?}",
            plan.steps
        );
        assert!(
            plan.notes
                .iter()
                .any(|note| note.contains("earlier restore")),
            "the note says why: {:?}",
            plan.notes
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_drifted_image_override_is_not_started_from() {
        let dir = scratch("images-drift");
        let mut record = record(&dir);
        record.images = ImageSource::Registry;
        record.image_base = Some("ghcr.io/marulahq/marula".to_string());
        for service in ["core-api", "worker", "migrate", "web"] {
            record.image_digests.insert(
                service.to_string(),
                "sha256:1111111111111111111111111111111111111111111111111111111111111111"
                    .to_string(),
            );
        }
        let target = target(&dir);
        let images = target
            .regenerate(&record, "marula.images.yml", &record_marker_env())
            .expect("no error")
            .expect("the images override");
        record.files.insert(
            "marula.images.yml".to_string(),
            record::sha256_hex(images.as_bytes()),
        );
        // The file on disk names another digest than the record does.
        std::fs::write(dir.join("marula.images.yml"), "services: {}\n").expect("a drifted overlay");
        let mut states = running(&target, &record);
        states.insert("core-api".to_string(), "exited".to_string());

        let plan = plan(&target, &record, &request(), &states, false).expect("a plan");

        let start = run_args(&plan)
            .into_iter()
            .find(|args| args.contains(&"up".to_string()))
            .expect("an up step");
        assert!(
            !start.iter().any(|arg| arg.ends_with("marula.images.yml")),
            "a digest install.json does not name is not started: {start:?}"
        );
        assert!(
            plan.notes.iter().any(|note| note.contains("drifted")),
            "the drift is reported: {:?}",
            plan.notes
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_running_service_with_a_failing_healthcheck_is_not_settled() {
        let dir = scratch("unhealthy");
        let record = record(&dir);
        let target = target(&dir);
        let mut states = running(&target, &record);
        states.insert("core-api".to_string(), "unhealthy".to_string());

        let plan = plan(&target, &record, &request(), &states, false).expect("a plan");

        assert!(
            run_args(&plan)
                .iter()
                .any(|args| args.contains(&"up".to_string())),
            "an unhealthy service still needs the start: {:?}",
            plan.steps
        );
        assert!(
            run_args(&plan).iter().any(|args| {
                args.iter().any(|arg| arg == "restart") && args.iter().any(|arg| arg == "core-api")
            }),
            "a start leaves a running container alone, so it is restarted: {:?}",
            plan.steps
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_deleted_env_defers_the_probe_instead_of_failing_it() {
        let dir = scratch("probe");
        let record = record(&dir);
        let target = target(&dir);
        std::fs::remove_file(dir.join("marula.env")).expect("delete the env");

        let states = target
            .recorded_states(&record)
            .expect("no docker call is made without an env file");

        assert!(states.is_empty(), "{states:?}");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_missing_profile_overlay_is_refused_before_a_write() {
        let dir = scratch("demo-overlay");
        let mut record = record(&dir);
        record.profile = crate::install::plan::DEMO_PROFILE.to_string();
        std::fs::remove_file(dir.join("deploy/docker-compose.yml")).expect("delete the base file");
        std::fs::write(dir.join("deploy/docker-compose.yml"), "services: {}\n")
            .expect("put the base file back");
        let target = target(&dir);

        // The demo overlay is what makes the shape a demo; without it the start
        // would run the base configuration.
        let error = plan(
            &target,
            &record,
            &request(),
            &running(&target, &record),
            false,
        )
        .expect_err("a demo install needs its overlay");

        assert!(
            error.to_string().contains("docker-compose.demo.yml"),
            "{error}"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_regenerated_images_overlay_reaches_the_start() {
        let dir = scratch("images-overlay");
        let mut record = record(&dir);
        record.images = ImageSource::Registry;
        record.image_base = Some("ghcr.io/marulahq/marula".to_string());
        for service in ["core-api", "worker", "migrate", "web"] {
            record.image_digests.insert(
                service.to_string(),
                "sha256:1111111111111111111111111111111111111111111111111111111111111111"
                    .to_string(),
            );
        }
        // The record owns the overlay and the file is gone, so the plan both
        // writes it and starts from it. The recorded hash is the one the
        // installer wrote, which is what this build reconstructs.
        let target = target(&dir);
        let images = target
            .regenerate(&record, "marula.images.yml", &record_marker_env())
            .expect("no error")
            .expect("the images override");
        record.files.insert(
            "marula.images.yml".to_string(),
            record::sha256_hex(images.as_bytes()),
        );
        let mut states = running(&target, &record);
        states.insert("core-api".to_string(), "exited".to_string());

        let plan = plan(&target, &record, &request(), &states, false).expect("a plan");

        assert!(
            writes(&plan, "marula.images.yml").is_some(),
            "the overlay is regenerated: {:?}",
            plan.steps
        );
        let start = run_args(&plan)
            .into_iter()
            .find(|args| args.contains(&"up".to_string()))
            .expect("an up step");
        assert!(
            start.iter().any(|arg| arg.ends_with("marula.images.yml")),
            "the start uses the overlay the plan writes: {start:?}"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn the_newest_backup_wins_across_both_naming_schemes() {
        let dir = scratch("backup-rank");
        for name in [
            "repair-20260101T000000Z",
            "0.9.0-20260202T000000Z",
            "repair-20260303T000000Z",
        ] {
            let backup = dir.join("backups").join(name);
            std::fs::create_dir_all(&backup).expect("a backup directory");
            std::fs::write(backup.join("marula.env"), ENV).expect("a backup env");
        }

        let newest = newest_backup_env(&dir).expect("a backup holds the env");

        assert!(
            newest.ends_with("repair-20260303T000000Z"),
            "the stamp decides, not the folder name: {}",
            newest.display()
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn two_backups_in_the_same_second_get_two_directories() {
        let dir = scratch("backup-leaf");
        let backups = dir.join("backups");

        let first = create_backup_leaf(&backups, "repair-stamp").expect("the first leaf");
        let second = create_backup_leaf(&backups, "repair-stamp").expect("the second leaf");

        assert_ne!(first, second, "a second restore never reuses the leaf");
        assert!(first.is_dir() && second.is_dir());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn adoption_guidance_asks_for_the_profile_it_cannot_know() {
        let named = adopted_message(Path::new("/srv/marula"), Some("demo"));
        assert!(named.contains("--profile demo"), "{named}");

        let unknown = adopted_message(Path::new("/srv/marula"), None);
        assert!(unknown.contains("--profile <shape>"), "{unknown}");
        assert!(!unknown.contains("--profile demo"), "{unknown}");
        assert!(!unknown.contains("--profile split"), "{unknown}");
    }

    #[test]
    fn the_no_install_message_points_at_a_command_this_cli_has() {
        let message = no_install_message(Path::new("/srv/marula"));
        assert!(message.contains("install.json"), "{message}");
        assert!(
            message.contains("marula status --dir /srv/marula"),
            "the refusal suggests the read-only check: {message}"
        );
        assert!(
            message.contains("marula install --dir /srv/marula"),
            "the refusal suggests how to create one: {message}"
        );
    }

    #[test]
    fn a_warning_check_keeps_ok_and_serializes_its_warning_flag() {
        let outcome = Outcome {
            checks: vec![crate::install::doctor::Check {
                name: "transport TLS".to_string(),
                ok: true,
                warning: true,
                detail: "certificate expires soon".to_string(),
            }],
            ..Outcome::default()
        };
        let value: serde_json::Value = serde_json::from_str(&outcome.json()).expect("valid JSON");
        assert_eq!(value["doctor"][0]["ok"], true);
        assert_eq!(value["doctor"][0]["warning"], true);
    }
}
