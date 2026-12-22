//! `marula reconfigure` (lifecycle issue #270).
//!
//! Purpose: change values in a live install through a reviewed diff. It reads
//! `marula.env`, works out the values the same plan an install would write, and
//! prints added, changed and removed rows. Every changed row carries the
//! descriptor's own `consequence` and the `effect` class that says when it takes
//! effect. `--apply` backs the file up, writes it, starts the stack through the
//! same target, retires the containers the old shape started and the new one
//! does not, runs the doctor and updates the record.
//!
//! Three rules decide the refusals, and each one exists because the alternative
//! is a lie:
//!
//! - A value only an initialised volume accepts (`POSTGRES_PASSWORD`) is refused
//!   on an install whose volume already exists. Writing it would report a change
//!   the database never applies.
//! - A file that changed between the plan and the apply is refused, because the
//!   plan the operator reviewed is no longer the file the apply would write.
//! - A missing secret is refused rather than generated. Reconfigure changes
//!   values; it never invents one and signs everybody out doing it.
//!
//! Non-purpose: it does not migrate data between shapes, change the version
//! (that is [`super::update`]) or touch a file the record does not own.

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};

use thiserror::Error;

use super::compose::{ComposeTarget, PinsValidated};
use super::doctor;
use super::grammar::{self, Document, Output};
use super::plan::{self, ImageSource, Plan, Selection, Step, StepKind};
use super::record::{self, Detection, InstallRecord};
use super::target::{Applied, DeploymentTarget as _};
use super::HostFacts;
use crate::deploy::{DeployDescriptor, Effect, Profile};

/// What the operator asked reconfigure to do.
#[derive(Debug, Clone, Default)]
pub struct Request {
    /// Execute the plan. Without it, reconfigure prints and writes nothing.
    pub apply: bool,
    /// Print the numbered steps without the surrounding prose.
    pub plan_only: bool,
    /// Print one stable JSON object instead of the human sections.
    pub json: bool,
    /// `NAME=value` changes, in the order the operator gave them.
    pub sets: Vec<String>,
    /// The shape to move to. `None` keeps the recorded one.
    pub profile: Option<String>,
    /// Plan a shape this host's floors forbid. A developer install only.
    pub allow_unfit: bool,
    /// Output switches shared by the lifecycle verbs.
    pub output: Output,
}

/// A refusal, a failure, or a result that needs a person.
#[derive(Debug, Error)]
pub enum ReconfigureError {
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

/// One changed value, ready for either renderer.
///
/// The values are held as display strings, already masked when the name is a
/// credential: no rendering has to know the masking rule, and no raw secret ever
/// reaches one.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Row {
    pub name: String,
    pub effect: Effect,
    pub consequence: String,
    pub before: Option<String>,
    pub after: Option<String>,
    pub secret: bool,
}

/// Added, changed and removed values, in name order within each list.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Diff {
    pub added: Vec<Row>,
    pub changed: Vec<Row>,
    pub removed: Vec<Row>,
}

impl Diff {
    /// Whether this diff asks for anything at all.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.added.is_empty() && self.changed.is_empty() && self.removed.is_empty()
    }

    fn rows(&self) -> impl Iterator<Item = &Row> {
        self.added.iter().chain(&self.changed).chain(&self.removed)
    }

    /// Every change, in the order an operator reads them: changed first, then
    /// added, then removed.
    #[must_use]
    pub fn ordered(&self) -> Vec<&Row> {
        self.changed
            .iter()
            .chain(&self.added)
            .chain(&self.removed)
            .collect()
    }
}

/// What the stack does with the change.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Services {
    /// Running before and after: they come back with the new value.
    pub restart: Vec<String>,
    /// Running before and after, and recreated because the container's shape
    /// changed (a published port, the profile's service list).
    pub recreate: Vec<String>,
    /// New to the shape.
    pub added: Vec<String>,
    /// Part of the old shape and not the new one.
    pub removed: Vec<String>,
}

/// The install's files, read once.
///
/// A plan is built from these bytes and an apply checks them again under its
/// lock, so the diff an operator read and the file a write replaces are the same
/// snapshot. `raw` keeps the `${…}` templates the planner resolves; `before` is
/// what a service actually reads, which is what a diff compares.
pub struct Snapshot {
    pub raw: BTreeMap<String, String>,
    pub before: BTreeMap<String, String>,
    pub env_hash: String,
    pub record_hash: String,
}

/// A complete reconfigure plan: the diff, the shape it moves to, and the steps
/// that would write it.
#[derive(Debug, Clone)]
pub struct ReconfigurePlan {
    pub dir: PathBuf,
    pub from_profile: String,
    pub to_profile: String,
    pub diff: Diff,
    pub services: Services,
    pub steps: Vec<Step>,
    /// What the operator has to hear before saying yes.
    pub notes: Vec<String>,
    /// What still needs a person after the apply.
    pub manual: Vec<String>,
    /// The files the apply overwrites, by name. The bytes are read once, at
    /// apply time, after the file is proved unchanged: a copy taken while the
    /// plan was being built could describe a file the apply no longer has.
    pub saved: Vec<String>,
    /// The record as it will be, written as the plan's last step.
    pub record: InstallRecord,
    /// The `marula.env` bytes the plan was built from, so an apply can refuse a
    /// file that changed underneath it.
    pub env_hash: String,
    /// The `install.json` bytes the plan was built from, checked for the same
    /// reason: an edit made after the plan is not this plan's to overwrite.
    pub record_hash: String,
    /// The Compose file's digest, read once when the plan checked its port
    /// wiring. An apply refuses when the file changed after that check, because
    /// the mapping the plan validated may not be the one Compose reads.
    pub compose_hash: Option<String>,
    /// The bytes (or confirmed absence) of every overlay the plan overwrites or
    /// relies on, captured when the plan was built. A shape change rewrites a
    /// generated override, and an edit made after the plan is refused for the
    /// same reason `marula.env` is. A file the plan does not rewrite (a
    /// registry install's pin file) is held here too, so a later apply does not
    /// start from bytes it never read.
    pub overlays: BTreeMap<String, Option<String>>,
    /// Credentials a database accepted during the run, so a failed apply cannot
    /// put the old file back and call that an undo.
    pub committed: Vec<String>,
    /// Whether the operator waived the host floors for this shape.
    ///
    /// Verification honours it for the doctor's floor check and no other: a
    /// waived floor is a small machine, not a stack that is allowed to be down.
    pub allow_unfit: bool,
    /// Credential values that must not appear in a failure message either.
    ///
    /// A Compose failure's stderr is not the plan's text, but it can quote a
    /// value the run wrote. Masking it here keeps the promise the diff makes.
    pub redactions: Vec<String>,
    /// Whether a credential is too short to redact from a failure message.
    ///
    /// A one- or two-character password cannot be replaced in arbitrary text
    /// without mangling it, so a failure's own output is withheld and the
    /// operator reads it from `docker compose logs` instead.
    pub withhold_failure_detail: bool,
}

impl ReconfigurePlan {
    /// Whether this plan asks for anything at all.
    ///
    /// A value diff is not the whole answer: a shape that moves with an
    /// unchanged env still stops a service, recreates a container and rewrites
    /// the record.
    #[must_use]
    pub fn has_work(&self) -> bool {
        !self.diff.is_empty() || self.from_profile != self.to_profile
    }

    /// The values that do not change, for the "what stays" section.
    #[must_use]
    pub fn unchanged(&self, before: &BTreeMap<String, String>) -> usize {
        let changed: BTreeSet<&str> = self.diff.rows().map(|row| row.name.as_str()).collect();
        before
            .keys()
            .filter(|name| !changed.contains(name.as_str()))
            .count()
    }
}

/// Runs the verb and returns the process exit code.
///
/// In `--json` mode exactly one object is printed, after the outcome is known: a
/// refusal and a failure produce one too, and progress text never reaches
/// stdout.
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

/// Reports a request the verb cannot run (conflicting flags) in the same shape
/// as every other refusal, so a `--json` caller still reads one object.
pub fn refusal(json: bool, output: Output, message: &str) -> i32 {
    let outcome = refusal_outcome(message);
    if json {
        println!("{}", outcome.json());
    }
    eprintln!("{}", output.failure(message));
    outcome.code()
}

fn refusal_outcome(message: &str) -> Outcome {
    Outcome {
        verdict: Verdict::Refused,
        message: Some(message.to_string()),
        ..Outcome::default()
    }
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
    plan: Option<ReconfigurePlan>,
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
        let rows = |rows: &[Row]| -> Vec<serde_json::Value> {
            rows.iter()
                .map(|row| {
                    serde_json::json!({
                        "name": row.name,
                        "effect": row.effect,
                        "consequence": row.consequence,
                        "before": row.before,
                        "after": row.after,
                        "secret": row.secret,
                    })
                })
                .collect()
        };
        let changes = match &self.plan {
            Some(plan) => serde_json::json!({
                "added": rows(&plan.diff.added),
                "changed": rows(&plan.diff.changed),
                "removed": rows(&plan.diff.removed),
            }),
            None => serde_json::json!({"added": [], "changed": [], "removed": []}),
        };
        let services = self.plan.as_ref().map_or_else(
            || serde_json::json!({"restart": [], "recreate": [], "added": [], "removed": []}),
            |plan| {
                serde_json::json!({
                    "restart": plan.services.restart,
                    "recreate": plan.services.recreate,
                    "added": plan.services.added,
                    "removed": plan.services.removed,
                })
            },
        );
        let profile = self.plan.as_ref().map(|plan| {
            serde_json::json!({
                "from": plan.from_profile,
                "to": plan.to_profile,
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
        serde_json::json!({
            "schema": "marula.reconfigure/1",
            "installed": installed,
            "target": "compose",
            "profile": profile,
            "changes": changes,
            "services": services,
            "plan": steps,
            "keeps": [
                "the values this plan does not name",
                "the version",
                "the volumes and their data",
                "the image source and restart policy",
            ],
            "manual": self
                .plan
                .as_ref()
                .map(|plan| plan.manual.clone())
                .unwrap_or_default(),
            // The safety sentences a human preview prints. A consumer that only
            // reads JSON must not lose the warning that a freed port is still
            // named by another URL, or that a first-boot password change cannot
            // exclude a separate Compose start.
            "notes": self
                .plan
                .as_ref()
                .map(|plan| plan.notes.clone())
                .unwrap_or_default(),
            "applied": self.applied,
            "doctor": checks,
            "error": error,
        })
    }
}

pub(crate) fn execute(dir: &Path, request: &Request) -> Outcome {
    let mut outcome = Outcome::default();
    match converge(dir, request, &mut outcome) {
        Ok(()) => {}
        Err(error) => {
            let (verdict, message) = match error {
                ReconfigureError::Refused(message) => (Verdict::Refused, message),
                ReconfigureError::Failed(message) => (Verdict::Failed, message),
                ReconfigureError::NeedsPerson(message) => (Verdict::NeedsPerson, message),
                ReconfigureError::Plan(error) => (Verdict::Refused, error.to_string()),
            };
            outcome.verdict = verdict;
            outcome.message = Some(message);
        }
    }
    outcome
}

fn converge(dir: &Path, request: &Request, outcome: &mut Outcome) -> Result<(), ReconfigureError> {
    let descriptor = crate::deploy::descriptor();
    // One read: the record this plan acts on is parsed from the same bytes it
    // hashes, so another apply replacing it cannot bind this plan to a file it
    // never read.
    let (detection, record_hash) = record::detect_with_hash(dir, descriptor.core_version);
    let record = match detection {
        Detection::Recorded(record) => record,
        Detection::Adopted { profile, .. } => {
            return Err(ReconfigureError::Refused(adopted_message(
                dir,
                profile.as_deref(),
            )))
        }
        Detection::None => return Err(ReconfigureError::Refused(no_install_message(dir))),
        Detection::Refused { reason } => return Err(ReconfigureError::Refused(reason)),
    };
    let Some(record_hash) = record_hash else {
        return Err(ReconfigureError::Refused(format!(
            "{} could not be read and hashed in one pass, so reconfigure cannot tell whether the \
             record it parsed is the file this run would replace. Nothing was written.",
            Path::new(&record.dir).join(record::FILE_NAME).display()
        )));
    };
    ensure_same_dir(dir, &record)?;
    if !super::compose::valid_project(&record.compose_project) {
        return Err(ReconfigureError::Refused(format!(
            "install.json records the Compose project {:?}, which Compose does not accept. \
             Reconfigure will not start a project it cannot name; correct the record or reinstall.",
            record.compose_project
        )));
    }
    let record_dir = PathBuf::from(&record.dir);
    let compose_file = PathBuf::from(&record.compose_file);
    if !compose_file.is_file() {
        return Err(ReconfigureError::Refused(format!(
            "the record names the compose file {}, and it is not there. Reconfigure will not \
             start a stack it cannot describe; unpack the release beside it and run again.",
            compose_file.display()
        )));
    }
    let target = ComposeTarget::new(descriptor.clone(), compose_file)
        .with_env_file(record_dir.join("marula.env"))
        .with_project(record.compose_project.clone());
    outcome.record = Some(record.clone());

    // The values the install runs with, read once. Both forms are needed: the
    // raw file carries `${…}` templates the planner resolves, and the expanded
    // form is what a service actually reads and what a diff has to compare. The
    // bytes are hashed so an apply can refuse a file that changed underneath it.
    let env_path = record_dir.join("marula.env");
    let bytes = std::fs::read(&env_path).map_err(|error| {
        ReconfigureError::Refused(format!(
            "{} could not be read ({error}), and reconfigure changes values in a file that \
             exists. A missing marula.env is restored, not recreated: `marula repair` names the \
             newest backup that holds the secrets this install was initialised with.",
            env_path.display()
        ))
    })?;
    let text = String::from_utf8(bytes).map_err(|error| {
        ReconfigureError::Refused(format!(
            "{} is not text this build can parse: {error}",
            env_path.display()
        ))
    })?;
    let raw = doctor::parse_env_file(&text);
    let before = expanded(&raw);
    let env_hash = record::sha256_hex(text.as_bytes());

    let volume = plan::postgres_volume_for(&record.compose_project);
    let volume = plan::volume_state(&volume);
    let snapshot = Snapshot {
        raw,
        before: before.clone(),
        env_hash,
        record_hash,
    };
    let planned = plan(&target, &record, request, &snapshot, volume)?;
    // The rerun suggestion echoes the operator's own `--set` values, so it needs
    // the same credential set that masks the diff: a URL can carry a password
    // that is not in a row named secret.
    let credentials = credentials_of(&descriptor, &before, &after_of(&planned));

    if !request.json {
        if request.plan_only {
            print_plan(&planned, request.output);
        } else {
            let suggestion =
                (!request.apply).then(|| rerun(&descriptor, request, &planned, &credentials));
            println!(
                "{}",
                render_human(
                    &planned,
                    &record,
                    &before,
                    suggestion.as_deref(),
                    request.output,
                    request.apply,
                )
            );
        }
    }
    outcome.plan = Some(planned.clone());

    if !request.apply {
        if !request.json && marker_present(&record_dir)? {
            eprintln!(
                "\na previous reconfigure wrote its values but did not finish verifying the \
                 stack; run `marula reconfigure --dir {} --apply` to resume that check.",
                grammar::shell_arg(&record_dir.display().to_string())
            );
        }
        return Ok(());
    }

    if !planned.has_work() {
        // The marker is read under the apply lock, and the bytes the plan read
        // are confirmed again before this run says there is nothing to do:
        // planning does not hold the lock, so a concurrent apply can move a
        // value and clear its marker while this run is still building its diff.
        // Exiting zero on that stale snapshot would report a result this run
        // never observed, and it would answer a request the other run replaced.
        let resume = {
            let _lock = Lock::take(&planned.dir)?;
            if marker_present(&planned.dir)? {
                true
            } else {
                confirm_unchanged(&planned)?;
                false
            }
        };
        if resume {
            // A previous run wrote the values but never confirmed the stack. An
            // apply with nothing new to write still has to finish that check:
            // exiting zero here would report a result this run never observed.
            let result = resume_verification(&target, &planned, &descriptor, outcome);
            if !request.json {
                if request.output.progress() {
                    eprintln!("\nverifying the previous reconfigure:");
                }
                grammar::report_doctor_checks(&outcome.checks, request.output);
                if result.is_ok() {
                    println!(
                        "verified {} (no values changed).\n\n{}",
                        planned.dir.display(),
                        grammar::status_next(&planned.dir)
                    );
                }
            }
            return result;
        }
        // An apply with nothing to change writes nothing: no backup, no restart,
        // no doctor run that would report on an install this verb did not touch.
        // A profile that moves with an unchanged env is not this case: the shape
        // is part of what reconfigure changes.
        if !request.json {
            println!(
                "nothing to change.\n\n{}",
                grammar::status_next(&planned.dir)
            );
        }
        return Ok(());
    }

    apply(
        &target,
        &planned,
        |install_plan| target.apply(install_plan),
        outcome,
    )?;
    if !request.json {
        if request.output.progress() {
            for line in &outcome.applied {
                eprintln!("  + {line}");
            }
        }
        grammar::report_doctor_checks(&outcome.checks, request.output);
        println!(
            "reconfigured {} ({} step{}).\n\n{}",
            planned.dir.display(),
            outcome.applied.len(),
            if outcome.applied.len() == 1 { "" } else { "s" },
            grammar::status_next(&planned.dir)
        );
    }
    Ok(())
}

/// Confirms the files a no-work plan read are still the bytes it read.
///
/// Called with the apply lock held, so a concurrent apply cannot write between
/// the check and the caller's "nothing to change". A change here means this run
/// would answer a request the other run already replaced.
fn confirm_unchanged(plan: &ReconfigurePlan) -> Result<(), ReconfigureError> {
    let env_path = plan.dir.join("marula.env");
    let env = std::fs::read(&env_path).map_err(|error| {
        ReconfigureError::Refused(format!(
            "{} could not be read to confirm the no-change result ({error}). Nothing was written.",
            env_path.display()
        ))
    })?;
    if record::sha256_hex(&env) != plan.env_hash {
        return Err(ReconfigureError::Refused(format!(
            "{} changed while this run was planning, so its request no longer describes the file \
             it would leave. Run `marula reconfigure` again; nothing was written.",
            env_path.display()
        )));
    }
    let record_path = plan.dir.join(record::FILE_NAME);
    let record = std::fs::read(&record_path).map_err(|error| {
        ReconfigureError::Refused(format!(
            "{} could not be read to confirm the no-change result ({error}). Nothing was written.",
            record_path.display()
        ))
    })?;
    if record::sha256_hex(&record) != plan.record_hash {
        return Err(ReconfigureError::Refused(format!(
            "{} changed while this run was planning, so its request no longer describes the \
             install it would leave. Run `marula reconfigure` again; nothing was written.",
            record_path.display()
        )));
    }
    if file_digest(Path::new(&plan.record.compose_file)) != plan.compose_hash {
        return Err(ReconfigureError::Refused(format!(
            "{} changed while this run was planning, so the port wiring it validated is not the \
             wiring Compose would read. Run `marula reconfigure` again; nothing was written.",
            plan.record.compose_file
        )));
    }
    Ok(())
}

/// Writes the plan, restores the old file when a step fails, and runs the doctor
/// once the stack is up.
///
/// The runner is injected so the failure path is a unit test: the restore is the
/// part that has to be true when Docker is not there to fail for us. Progress
/// lands in `outcome` as it happens, so a failure still reports the steps that
/// ran and the doctor's checks it reached.
pub(crate) fn apply<R>(
    target: &ComposeTarget,
    plan: &ReconfigurePlan,
    run: R,
    outcome: &mut Outcome,
) -> Result<(), ReconfigureError>
where
    R: FnOnce(&Plan) -> Applied,
{
    apply_with(
        plan,
        run,
        |plan| plan::volume_state(&plan::postgres_volume_for(&plan.record.compose_project)),
        |waive_floors| {
            diagnose(
                target,
                &plan.record,
                &target.descriptor,
                &plan.dir,
                waive_floors,
            )
        },
        outcome,
    )
}

/// [`apply`] with both probes injected.
///
/// The volume probe and the verification run inside the lock, and taking them
/// as parameters is what makes the ordering a test without a Docker daemon: the
/// probe is asked only after both file hashes match, and a failed verification
/// keeps the pending marker for the next apply.
fn apply_with<R, V, D>(
    plan: &ReconfigurePlan,
    run: R,
    probe: V,
    verify: D,
    outcome: &mut Outcome,
) -> Result<(), ReconfigureError>
where
    R: FnOnce(&Plan) -> Applied,
    V: FnOnce(&ReconfigurePlan) -> plan::VolumeState,
    D: FnOnce(bool) -> Result<Diagnosis, ReconfigureError>,
{
    let record = &plan.record;
    // One apply at a time per install. The hash check below closes the window
    // between the plan and this run; the lock closes the window between two
    // runs, where both could read the same bytes and the later one would write a
    // plan the first already replaced.
    let _lock = Lock::take(&plan.dir)?;
    // A marker from an earlier run is read under the lock: that run finished
    // before this one started, and its container state is not this attempt's to
    // declare settled. A marker this build cannot read is a refusal, not an
    // absence.
    marker_present(&plan.dir)?;
    let pending_before = pending_state(&plan.dir)?;
    let env_path = plan.dir.join("marula.env");
    let current = std::fs::read(&env_path).map_err(|error| {
        ReconfigureError::Refused(format!(
            "{} could not be read before the write ({error}), so reconfigure cannot tell whether \
             the file still holds the values this plan was built from.",
            env_path.display()
        ))
    })?;
    if record::sha256_hex(&current) != plan.env_hash {
        return Err(ReconfigureError::Refused(format!(
            "{} changed between the plan and the apply, so the file the diff describes is not the \
             file this run would write. Run `marula reconfigure` again to see the current diff; \
             nothing was written.",
            env_path.display()
        )));
    }
    let record_path = plan.dir.join(record::FILE_NAME);
    let current_record = std::fs::read(&record_path)
        .map(|bytes| record::sha256_hex(&bytes))
        .map_err(|error| {
            ReconfigureError::Refused(format!(
                "{} could not be read before the write ({error}), so reconfigure cannot tell \
                 whether the record still describes this plan.",
                record_path.display()
            ))
        })?;
    if current_record != plan.record_hash {
        return Err(ReconfigureError::Refused(format!(
            "{} changed between the plan and the apply, so this run would replace a record it did \
             not read. Run `marula reconfigure` again; nothing was written.",
            record_path.display()
        )));
    }
    for (name, expected) in &plan.overlays {
        let path = plan.dir.join(name);
        if file_digest(&path) != *expected {
            return Err(ReconfigureError::Refused(format!(
                "{} changed between the plan and the apply, so this run would act on bytes it did \
                 not read. Run `marula reconfigure` again to see the current diff; nothing was \
                 written.",
                path.display()
            )));
        }
    }
    // The port guard read this file at plan time. If it changed since, the
    // mapping the plan validated may no longer be the one Compose reads, so the
    // write would move a value nothing maps. Refuse before the backup.
    if file_digest(Path::new(&plan.record.compose_file)) != plan.compose_hash {
        return Err(ReconfigureError::Refused(format!(
            "{} changed between the plan and the apply, so the port wiring this plan checked is \
             not the wiring Compose would read. Run `marula reconfigure` again; nothing was \
             written.",
            plan.record.compose_file
        )));
    }
    // The owner password is the one value a volume takes once. The plan saw no
    // volume; a stack that started since then would have initialised one with
    // the value the file holds now. The probe is taken here, under the lock and
    // after both file checks, so nothing this verb controls can move between the
    // answer and the write. It still cannot exclude a direct `docker compose
    // up`, which takes no lock: that residual window is named in the plan's
    // note, and only a confirmed absence allows the write.
    if plan
        .committed
        .iter()
        .any(|name| name == "POSTGRES_PASSWORD")
    {
        let name = plan::postgres_volume_for(&record.compose_project);
        match probe(plan) {
            plan::VolumeState::Absent => {}
            plan::VolumeState::Present | plan::VolumeState::Unknown => {
                return Err(ReconfigureError::Refused(format!(
                    "the {name} volume did not exist when this plan was built, and it may now. \
                     Postgres applies POSTGRES_PASSWORD once, when it initialises that volume, so \
                     writing a new owner password now may be a password it will never accept. \
                     Nothing was written; run `marula reconfigure` again to plan against what exists."
                )))
            }
        }
    }
    let (backup, files) = save(&plan.dir, &plan.saved)?;
    let install_plan = install_plan_of(plan);
    let scheduler_undo = super::compose::tls_scheduler_undo_for(&plan.dir, &install_plan.steps);
    // The record this run would leave is written beside the marker, not over
    // `install.json`: repair and every other reader keep seeing the install that
    // exists until the doctor proves the new one. The marker starts at the
    // conservative state, because a crash during the run is indistinguishable
    // from a container step that ran and left a mix.
    let record_text = record_write(plan)
        .map(|(_, contents)| contents.to_string())
        .ok_or_else(|| {
            ReconfigureError::Refused(
                "the plan has no record write, so reconfigure cannot say what this install would \
                 become. Nothing was written."
                    .to_string(),
            )
        })?;
    super::compose::write_bytes(&candidate_record(&plan.dir), record_text.as_bytes()).map_err(
        |error| {
            ReconfigureError::Refused(format!(
                "the candidate record at {} could not be written ({error}). Nothing was written.",
                candidate_record(&plan.dir).display()
            ))
        },
    )?;
    if let Err(error) = mark_pending(
        &plan.dir,
        true,
        plan.allow_unfit,
        &plan_start_services(plan),
    ) {
        let _ = std::fs::remove_file(candidate_record(&plan.dir));
        return Err(error);
    }
    let applied: Applied = run(&install_plan);
    outcome.applied = applied.done.clone();
    // The services the failed step touched, when that step is the start. The
    // marker records them so a no-work retry can recreate exactly those
    // containers from the values on disk instead of asking for a command that
    // would do nothing.
    let failed_services = failed_step_services(&install_plan, &applied);
    // Every step reached Compose, so the live stack now reads the files this
    // plan wrote: what remains is verification, not a half-applied container.
    // Saying so keeps a later verification-only retry read-only; a crash before
    // this point keeps the conservative state the marker started in.
    if applied.failed.is_none() {
        write_pending(&plan.dir, false, plan.allow_unfit, &[]).map_err(|error| {
            ReconfigureError::NeedsPerson(format!(
                "the stack started, but {} could not be updated ({error}). A later apply will \
                 treat this run as a failed container step and ask you to converge; the values \
                 are on disk.",
                pending_marker(&plan.dir).display()
            ))
        })?;
    }

    // A step at the boundary either completed or is the one that failed, so a
    // failed `up` counts: Compose may have recreated a container before its
    // healthcheck said no.
    let ran_a_service_step = install_plan.steps.iter().enumerate().any(|(index, step)| {
        matches!(step.kind, StepKind::Run { .. }) && index <= applied.done.len()
    });
    // A credential reaches the database only when the start runs: initdb on
    // first boot, the app-role one-shot on every start. A stop that failed
    // before the start has not touched either, whatever else was written.
    let credential_step_reached = install_plan
        .steps
        .iter()
        .position(is_up_step)
        .is_some_and(|index| index <= applied.done.len());
    if let Some(failed) = applied.failed {
        // The failure text is not the plan's, but it can quote a value this run
        // wrote. Redact the same credentials the diff redacts; when one is too
        // short to replace safely, withhold the detail instead of leaking it.
        let failed = if plan.withhold_failure_detail {
            "a container step (its output is withheld: the install holds a credential too short to \
             redact safely; read it with `docker compose logs`)"
                .to_string()
        } else {
            plan::mask_secrets(&failed, &plan.redactions)
        };
        // A credential the database already accepted cannot be rolled back by
        // restoring the file, so in that case the file stays and a person is
        // told which value is now the database's.
        if credential_step_reached && !plan.committed.is_empty() {
            return Err(ReconfigureError::NeedsPerson(format!(
                "reconfigure stopped at {0}. {1} may already be committed to the database by the \
                 start that ran, and no file can undo that, so marula.env was left as this run \
                 wrote it. Check that the database takes the value it holds; the copy from before \
                 the write is in {2}. The record still describes the previous values, so converge \
                 it before verifying: `marula install --dir {3} --compose-file {4} --profile {5} \
                 --apply` writes the record for the values on disk and starts the recorded shape, \
                 keeping the new credential in marula.env.",
                failed,
                plan.committed.join(" and "),
                backup.display(),
                shell_quote(&plan.dir.display().to_string()),
                shell_quote(&record.compose_file),
                record.profile
            )));
        }
        let restored = restore(&files, &backup);
        if let Err(error) = restored {
            return Err(ReconfigureError::NeedsPerson(format!(
                "reconfigure stopped at {failed}, and restoring the previous file failed too: \
                 {error}. The copy taken before the write is in {}. A later `marula reconfigure \
                 --apply` resumes the verification this run did not finish.",
                backup.display()
            )));
        }
        if let Err(error) = super::compose::run_scheduler_undo(&scheduler_undo) {
            return Err(ReconfigureError::NeedsPerson(format!(
                "reconfigure stopped at {failed}. The previous files are back in place, but \
                 undoing the scheduler registration this run may have created failed: {error}. \
                 Remove this install's TLS renewal timer or cron entry before applying again. \
                 The copy taken before the write is in {}.",
                backup.display()
            )));
        }
        if ran_a_service_step {
            // A stop or a start reached Compose, and a failed `up` may already
            // have recreated containers. The values are back on disk but the
            // running stack is not necessarily the old one, so this is not a
            // clean failure. The marker records the failed start's services, so
            // the next no-work apply recreates them from the restored file and
            // verifies; when the step was a stop or a retirement, the marker
            // names none and the guidance is the install convergence. The
            // candidate record hashes values that are no longer on disk, so it
            // cannot be published either.
            let _ = mark_pending(&plan.dir, true, plan.allow_unfit, &failed_services);
            let _ = std::fs::remove_file(candidate_record(&plan.dir));
            return Err(ReconfigureError::NeedsPerson(format!(
                "reconfigure stopped at {failed}. The previous marula.env is back in place, but a \
                 container step ran, so the stack may be running a mix of the old and new values. \
                 `marula install --dir {0} --compose-file {1} --profile {2} --apply` rewrites \
                 the recorded values and starts the recorded shape, including a compose file the \
                 install did not take from the default path. The copy taken before the write is in \
                 {3}. A later `marula reconfigure --apply` recreates the services this start named \
                 from the values on disk before it clears that state, or asks for the install \
                 convergence when the step named none.",
                shell_quote(&plan.dir.display().to_string()),
                shell_quote(&record.compose_file),
                plan.from_profile,
                backup.display()
            )));
        }
        // A marker an earlier run left is not this file failure's to settle.
        // Restore it as it was, waiver included, so its own resume still knows
        // what that operation was allowed to skip. Only a marker this attempt
        // wrote is cleared. The candidate this run wrote describes values that
        // have just been rolled back, so it goes with them; an earlier run's
        // candidate was overwritten and the next resume falls back to the
        // on-disk record, which is what it verifies anyway.
        let _ = std::fs::remove_file(candidate_record(&plan.dir));
        if pending_before.exists {
            let _ = mark_pending(
                &plan.dir,
                pending_before.stopped_at_service,
                pending_before.waived_floors,
                &pending_before.services,
            );
        } else {
            let _ = clear_pending(&plan.dir);
        }
        return Err(ReconfigureError::Failed(format!(
            "reconfigure stopped at {failed}. The previous marula.env is back in place and no \
             service was touched; the copy is also in {}.",
            backup.display()
        )));
    }

    // The record is published only after the stack verifies. Until the rename,
    // `install.json` still describes the install that existed before this run.
    settle_verification(&plan.dir, outcome, verify(plan.allow_unfit), true)
}

/// Whether a step is the Compose start.
fn is_up_step(step: &Step) -> bool {
    matches!(&step.kind, StepKind::Run { args, .. } if args.iter().any(|arg| arg == "up"))
}

/// The services a Compose start step names, in its own string form.
///
/// The start's bare arguments after `up` are the service list: the flags before
/// them (`-d`, `--wait`, `--force-recreate`) all begin with a dash. Anything
/// else is not a reconciliation target, so it returns an empty list: a `stop`
/// or `rm` step names containers the move is retiring, and starting them again
/// from the current env would undo the move.
fn up_step_services(step: &Step) -> Vec<String> {
    let StepKind::Run { args, .. } = &step.kind else {
        return Vec::new();
    };
    let Some(position) = args.iter().position(|arg| arg == "up") else {
        return Vec::new();
    };
    let mut services: Vec<String> = Vec::new();
    for arg in &args[position + 1..] {
        if arg.starts_with('-') {
            continue;
        }
        if !services.contains(arg) {
            services.push(arg.clone());
        }
    }
    services
}

/// The services the failed step touched, when that step is a start.
fn failed_step_services(plan: &Plan, applied: &Applied) -> Vec<String> {
    plan.steps
        .get(applied.done.len())
        .map(up_step_services)
        .unwrap_or_default()
}

/// The services the plan's start step names.
///
/// The marker written before the run carries them, so a crash during the start
/// leaves a recovery that does not depend on a failed-step record this process
/// never wrote. A crash during a stop or a retirement is not recoverable this
/// way, and that marker is rewritten with the step's own (empty) list.
fn plan_start_services(plan: &ReconfigurePlan) -> Vec<String> {
    plan.steps
        .iter()
        .find_map(|step| {
            let services = up_step_services(step);
            (!services.is_empty()).then_some(services)
        })
        .unwrap_or_default()
}

/// The lifecycle lock shared with repair, update, removal and the installer
/// session, held for the length of an apply.
#[derive(Debug)]
struct Lock {
    _inner: super::lock::InstallLock,
}

impl Lock {
    fn take(dir: &Path) -> Result<Self, ReconfigureError> {
        super::lock::InstallLock::acquire(dir)
            .map(|inner| Self { _inner: inner })
            .map_err(ReconfigureError::Refused)
    }
}

/// The marker that says a run wrote its files but never verified the stack.
///
/// `install.json` is written before the doctor reads the stack back, so a
/// failure between them leaves a record that describes the new files while
/// nothing confirmed the new stack. The marker is what makes the next apply
/// resume the check instead of reporting "nothing to change".
const PENDING_NAME: &str = "reconfigure.pending";

/// What an earlier run left to finish.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
struct Pending {
    /// The marker is on disk.
    exists: bool,
    /// The run stopped at a container step, so the files on disk may not
    /// describe the stack that is running. The next run reconciles the named
    /// services before it clears anything.
    stopped_at_service: bool,
    /// The run was planned with `--allow-unfit`, so the waiver survives into the
    /// no-op retry that finishes its verification.
    waived_floors: bool,
    /// The services the failed container step touched.
    ///
    /// Written when the step fails, so a no-work retry can recreate exactly
    /// those containers from the values on disk. Empty on a marker this build
    /// did not write, or one from a step whose services cannot be reconciled
    /// (`stop`, `rm`); that case keeps the refusal.
    services: Vec<String>,
}

fn pending_marker(dir: &Path) -> PathBuf {
    dir.join(PENDING_NAME)
}

/// The record a run will publish once the stack verifies.
///
/// Kept beside the marker rather than written to `install.json` before the
/// doctor: repair and every other record reader see the install that exists
/// until this run has proved the new one, and a failed readback leaves the
/// candidate here for the next apply to verify against or discard.
const CANDIDATE_NAME: &str = "reconfigure.pending.json";

fn candidate_record(dir: &Path) -> PathBuf {
    dir.join(CANDIDATE_NAME)
}

/// The record write in a plan, which is executed only after verification.
fn record_write(plan: &ReconfigurePlan) -> Option<(&Path, &str)> {
    plan.steps.iter().find_map(|step| match &step.kind {
        StepKind::WriteFile { path, contents } if path.ends_with(record::FILE_NAME) => {
            Some((path.as_path(), contents.as_str()))
        }
        _ => None,
    })
}

/// Whether a step is the record write.
fn is_record_step(step: &Step) -> bool {
    matches!(&step.kind, StepKind::WriteFile { path, .. } if path.ends_with(record::FILE_NAME))
}

/// Moves the verified candidate record into `install.json`.
///
/// The rename is atomic and over the old record, so no reader sees a half
/// written one. The bytes are the plan's own, already re-checked against the
/// file hashes at apply time.
fn publish_candidate(dir: &Path) -> Result<(), String> {
    let candidate = candidate_record(dir);
    let target = dir.join(record::FILE_NAME);
    std::fs::rename(&candidate, &target).map_err(|error| {
        format!(
            "the verified record at {} could not be published as {}: {error}",
            candidate.display(),
            target.display()
        )
    })
}

/// Reads the candidate record an earlier run left for verification.
///
/// `None` means no candidate: an older marker, or a verification-only run
/// written before this build kept one. A file this build cannot parse is a
/// refusal, not an absence, because verifying against the wrong shape would
/// blame the wrong record.
fn read_candidate(dir: &Path) -> Result<Option<InstallRecord>, ReconfigureError> {
    let path = candidate_record(dir);
    let bytes = match std::fs::read(&path) {
        Ok(bytes) => bytes,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(error) => {
            return Err(ReconfigureError::NeedsPerson(format!(
                "{} could not be read ({error}), so reconfigure cannot tell which record the \
                 pending verification was written for. The values are on disk; fix its \
                 permissions and run the apply again.",
                path.display()
            )))
        }
    };
    serde_json::from_slice(&bytes).map(Some).map_err(|error| {
        ReconfigureError::NeedsPerson(format!(
            "{} is not an install record this build can read ({error}), so the pending \
             verification has no candidate to prove. The values are on disk; run `marula install \
             --dir <this directory> --apply` to converge the record.",
            path.display()
        ))
    })
}

/// Whether the marker exists, and a refusal for a marker this build cannot read.
///
/// Only `NotFound` is absence. A directory or an unreadable file at the marker's
/// path is not "nothing to verify": treating it as absent would let a no-op
/// apply exit zero over a stack a previous run never settled.
fn marker_present(dir: &Path) -> Result<bool, ReconfigureError> {
    let path = pending_marker(dir);
    match std::fs::symlink_metadata(&path) {
        Ok(metadata) if metadata.is_file() => Ok(true),
        Ok(_) => Err(ReconfigureError::NeedsPerson(format!(
            "{} exists but is not a regular file, so reconfigure cannot tell whether a stack is \
             waiting to be verified. Remove or replace it, then run again.",
            path.display()
        ))),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(false),
        Err(error) => Err(ReconfigureError::NeedsPerson(format!(
            "{} could not be read ({error}), so reconfigure cannot tell whether a stack is \
             waiting to be verified. Fix its permissions, then run again.",
            path.display()
        ))),
    }
}

/// Reads the marker. A file this build did not write reads as a run that
/// stopped at a container step: the safe reading, because it checks the live
/// stack rather than trusting a state it cannot parse. Only `NotFound` is
/// absence; an unreadable marker is a refusal, not a default.
fn pending_state(dir: &Path) -> Result<Pending, ReconfigureError> {
    let path = pending_marker(dir);
    let text = match std::fs::read_to_string(&path) {
        Ok(text) => text,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(Pending::default()),
        Err(error) => {
            return Err(ReconfigureError::NeedsPerson(format!(
                "{} could not be read ({error}), so reconfigure cannot tell whether the stack is \
                 waiting to be verified. Fix its permissions or remove it, then run again.",
                path.display()
            )))
        }
    };
    let services = text
        .lines()
        .find_map(|line| line.strip_prefix("services="))
        .map(|list| {
            list.split(',')
                .map(str::trim)
                .filter(|service| !service.is_empty())
                .map(str::to_string)
                .collect::<Vec<_>>()
        })
        .unwrap_or_default();
    // The marker is a file in the install directory, so its service list is
    // data, not a command. Each name is passed to Compose as an argument, and a
    // name that starts with a dash would be read as a flag. Refuse the marker
    // instead of guessing which of its names was meant.
    if let Some(service) = services.iter().find(|service| !valid_service_name(service)) {
        return Err(ReconfigureError::NeedsPerson(format!(
            "{} names {service:?} in its services line, which is not a service name this build \
             will pass to Compose. Remove the marker and run `marula install --dir <this \
             directory> --apply` to start the recorded shape from the values on disk.",
            path.display()
        )));
    }
    Ok(Pending {
        exists: true,
        stopped_at_service: !text.contains("state=verifying"),
        waived_floors: text.contains("allow_unfit=1"),
        // `services=` was added after the first markers shipped. A marker
        // without it is not an error: it reads as "the services are unknown"
        // and the retry keeps the refusal, which is the honest answer.
        services,
    })
}

/// Whether a marker's service entry can be passed to Compose as an argument.
///
/// A Compose service key is a bare name. A leading dash would be parsed as a
/// flag, and whitespace or a control character cannot be part of the name this
/// build wrote. Anything else is left to Compose to resolve, which fails safely
/// when the name is not in the file set.
fn valid_service_name(service: &str) -> bool {
    !service.is_empty()
        && !service.starts_with('-')
        && !service
            .chars()
            .any(|character| character.is_whitespace() || character.is_control())
}

fn mark_pending(
    dir: &Path,
    stopped_at_service: bool,
    allow_unfit: bool,
    services: &[String],
) -> Result<(), ReconfigureError> {
    write_pending(dir, stopped_at_service, allow_unfit, services).map_err(|error| {
        ReconfigureError::Refused(format!(
            "{} could not be written ({error}), so a later run could not tell that this apply needs \
             verification. Nothing was written.",
            pending_marker(dir).display()
        ))
    })
}

/// Writes the marker, with the caller choosing how a failure is reported.
fn write_pending(
    dir: &Path,
    stopped_at_service: bool,
    allow_unfit: bool,
    services: &[String],
) -> std::io::Result<()> {
    let path = pending_marker(dir);
    let mut text = format!(
        "state={}\nallow_unfit={}\n",
        if stopped_at_service {
            "incomplete"
        } else {
            "verifying"
        },
        u8::from(allow_unfit)
    );
    // Only an incomplete run names services: they are what the next no-work
    // apply recreates before it can call the stack verified. A marker without
    // this line is read as "unknown", never as "nothing to reconcile".
    if stopped_at_service && !services.is_empty() {
        text.push_str(&format!("services={}\n", services.join(",")));
    }
    text.push_str(
        "A reconfigure run wrote its values but did not finish verifying the stack. Run \
         `marula reconfigure --dir <this directory> --apply` to check it; that apply resumes here.\n",
    );
    super::compose::write_bytes(&path, text.as_bytes())
}

/// Removes the marker. A marker another process removed is already settled;
/// anything else is reported, because a survivor makes the next apply recheck a
/// stack this run verified.
fn clear_pending(dir: &Path) -> Result<(), std::io::Error> {
    match std::fs::remove_file(pending_marker(dir)) {
        Ok(()) => Ok(()),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(error) => Err(error),
    }
}

/// Settles a reconfigure marker after another verb started the recorded shape.
///
/// `install --apply` starts the stack from the files on disk and writes the
/// record those files hash, so the state a failed reconfigure left is gone: its
/// start recreated every container whose configuration changed, from the values
/// now on disk. Call this only after that apply ran every step, and only the
/// record that matches `marula.env` counts as convergence; a mismatch leaves the
/// marker for reconfigure's own recovery, which can say what is wrong.
pub fn settle_after_install(dir: &Path) {
    // The marker is reconfigure's state, so this does not remove it while a
    // live apply holds the lock. A marker that survives is read by the next
    // reconfigure, which can say why it is still there.
    let Ok(_lock) = Lock::take(dir) else {
        return;
    };
    let record = std::fs::read(dir.join(record::FILE_NAME))
        .ok()
        .and_then(|bytes| serde_json::from_slice::<InstallRecord>(&bytes).ok());
    let env = std::fs::read(dir.join("marula.env")).ok();
    let (Some(record), Some(env)) = (record, env) else {
        return;
    };
    let env_hash = record::sha256_hex(&env);
    if record.files.get("marula.env") != Some(&env_hash) {
        return;
    }
    let _ = std::fs::remove_file(pending_marker(dir));
    let _ = std::fs::remove_file(candidate_record(dir));
}

/// Finishes a verification an earlier apply could not: under the same lock, so
/// a live apply is never reported on by a second run.
///
/// The record and the env are read again under the lock. The plan that chose
/// this branch was built before it, and another run may have settled or changed
/// the install while this one waited; verifying with the old record would blame
/// the wrong shape for a service that is down.
fn resume_verification(
    target: &ComposeTarget,
    plan: &ReconfigurePlan,
    descriptor: &DeployDescriptor,
    outcome: &mut Outcome,
) -> Result<(), ReconfigureError> {
    resume_verification_with(
        target,
        plan,
        descriptor,
        |recreate| target.apply(recreate),
        |record, waive_floors| diagnose(target, record, descriptor, &plan.dir, waive_floors),
        outcome,
    )
}

/// [`resume_verification`] with the start and the doctor injected.
///
/// Taking both as parameters is what makes the recovery a unit test without a
/// Docker daemon: a no-work retry recreates the services the failed step named,
/// then verifies, then clears the marker.
fn resume_verification_with<R, D>(
    target: &ComposeTarget,
    plan: &ReconfigurePlan,
    descriptor: &DeployDescriptor,
    run: R,
    verify: D,
    outcome: &mut Outcome,
) -> Result<(), ReconfigureError>
where
    R: FnOnce(&Plan) -> Applied,
    D: FnOnce(&InstallRecord, bool) -> Result<Diagnosis, ReconfigureError>,
{
    let _lock = Lock::take(&plan.dir)?;
    let env_path = plan.dir.join("marula.env");
    let env = std::fs::read(&env_path).map_err(|error| {
        ReconfigureError::NeedsPerson(format!(
            "{} could not be read to verify the previous reconfigure ({error}). The values are \
             written; `marula doctor` can read them once the file is readable.",
            env_path.display()
        ))
    })?;
    let env_hash = record::sha256_hex(&env);
    if env_hash != plan.env_hash {
        return Err(ReconfigureError::Refused(format!(
            "{} changed while this run waited for the lock, so the install this check would \
             verify is not the one the plan read. Run `marula reconfigure` again; nothing was \
             written.",
            env_path.display()
        )));
    }
    let (detection, record_hash) = record::detect_with_hash(&plan.dir, descriptor.core_version);
    let record = match detection {
        Detection::Recorded(record) => record,
        Detection::Refused { reason } => return Err(ReconfigureError::Refused(reason)),
        _ => {
            return Err(ReconfigureError::Refused(format!(
                "{} no longer holds an install record, so the pending verification cannot read \
                 the shape it was written for. Run `marula reconfigure` again.",
                plan.dir.display()
            )))
        }
    };
    if record_hash.as_deref() != Some(plan.record_hash.as_str()) {
        return Err(ReconfigureError::Refused(format!(
            "{} changed while this run waited for the lock, so this check would verify a record \
             the plan did not read. Run `marula reconfigure` again; nothing was written.",
            plan.dir.join(record::FILE_NAME).display()
        )));
    }
    if !marker_present(&plan.dir)? {
        // Another run finished the earlier operation while this one waited.
        return Ok(());
    }
    let pending = pending_state(&plan.dir)?;
    // A run that stopped at a container step restored the file but not the
    // container. Readiness and ports cannot prove what environment the running
    // container holds, so the retry reconciles the services that step touched
    // from the values on disk before it verifies. The names come from the
    // marker; a marker this build did not write names none, and that case keeps
    // the honest refusal because no service can be proved.
    if pending.stopped_at_service {
        if pending.services.is_empty() {
            return Err(ReconfigureError::NeedsPerson(format!(
                "an earlier reconfigure stopped at a container step, but its marker does not name \
                 the services it touched, so this run cannot prove that the containers match \
                 marula.env. Run `marula install --dir {0} --compose-file {1} --profile {2} \
                 --apply` to start the recorded shape from the current values and clear this \
                 state, or run `marula reconfigure --dir {0} --apply` with a value change so the \
                 plan applies and starts the stack. Nothing was changed by this run.",
                shell_quote(&plan.dir.display().to_string()),
                shell_quote(&record.compose_file),
                record.profile
            )));
        }
        // A registry install starts only signed images. The pin file was
        // validated by the failed run, and a replacement since then must not
        // turn this recovery into a build.
        let pins_path = plan.dir.join("marula.images.yml");
        if record.images == ImageSource::Registry {
            let matches = record
                .files
                .get("marula.images.yml")
                .is_some_and(|expected| {
                    file_digest(&pins_path).as_deref() == Some(expected.as_str())
                });
            if !matches {
                return Err(ReconfigureError::NeedsPerson(format!(
                    "an earlier reconfigure stopped at a container step, and the recovery would \
                     start {} from values it cannot pin: {} is missing or no longer matches \
                     install.json. Restore it with `marula repair --restore-files --from <backup>`, \
                     then run this apply again. Nothing was changed by this run.",
                    pending.services.join(", "),
                    pins_path.display()
                )));
            }
        }
        let env_text = std::str::from_utf8(&env).map_err(|error| {
            ReconfigureError::NeedsPerson(format!(
                "{} is not text this build can parse ({error}), so the failed container step \
                 cannot be reconciled. The marker is kept.",
                env_path.display()
            ))
        })?;
        let env_values = expanded(&doctor::parse_env_file(env_text));
        let mut recreate_steps = Vec::new();
        // A pooled stack's auth file may hold the credentials the failed run
        // rendered. Rendering from the values on disk first makes the pooler
        // (recreated with the rest) load the ones the file now names.
        if target.uses_bundled_pooler(&record, &env_values)? {
            recreate_steps.push(target.pooler_render_step(&record, &env_values)?);
        }
        recreate_steps.push(target.recreate_services_step(
            &record,
            &env_values,
            &pending.services,
            PinsValidated::PlanChecked,
        )?);
        let recreate = Plan {
            target: "compose",
            profile: plan.to_profile.clone(),
            facts: HostFacts::detect(&plan.dir),
            steps: recreate_steps,
            manual: Vec::new(),
            notes: Vec::new(),
            secret_names: Vec::new(),
            dropped: Vec::new(),
        };
        let applied = run(&recreate);
        outcome.applied = applied.done.clone();
        if let Some(failed) = applied.failed {
            let failed = if plan.withhold_failure_detail {
                "a container step (its output is withheld: the install holds a credential too \
                 short to redact safely; read it with `docker compose logs`)"
                    .to_string()
            } else {
                plan::mask_secrets(&failed, &plan.redactions)
            };
            return Err(ReconfigureError::NeedsPerson(format!(
                "an earlier reconfigure stopped at a container step. Recreating {services} from \
                 the current values failed at {failed}, so the marker is kept and the stack is \
                 not verified. `marula install --dir {dir} --compose-file {compose_file} \
                 --profile {profile} --apply` starts the recorded shape and clears this state \
                 once that apply succeeds.",
                services = pending.services.join(", "),
                dir = shell_quote(&plan.dir.display().to_string()),
                compose_file = shell_quote(&record.compose_file),
                profile = record.profile
            )));
        }
    }
    // The candidate is the record for the values on disk. The published record
    // still describes the install before this operation, so verifying the shape
    // from it would blame the wrong service list. A candidate that does not
    // name this env is stale (another run converged the install since), and the
    // published record is then the one to verify.
    let candidate = read_candidate(&plan.dir)?;
    let candidate_names_env = candidate
        .as_ref()
        .is_some_and(|candidate| candidate.files.get("marula.env") == Some(&env_hash));
    let verification_record = match &candidate {
        Some(candidate) if candidate_names_env => candidate,
        _ => &record,
    };
    // If the published record already names this env, the previous apply stopped
    // between publishing the record and clearing the marker. If the candidate
    // names it, the previous run stopped between the start and the readback.
    // Either way a doctor run can prove the stack. A record that names neither
    // is an install whose file and record disagree, and no doctor run can fix
    // that.
    let record_names_env = candidate_names_env || record.files.get("marula.env") == Some(&env_hash);
    if !record_names_env {
        return Err(ReconfigureError::NeedsPerson(format!(
            "an earlier reconfigure wrote marula.env but did not finish: neither install.json nor \
             its pending candidate records {3} for that file. Run `marula install --dir {0} \
             --compose-file {1} --profile {2} --apply` to converge the install, then reconfigure \
             again.",
            shell_quote(&plan.dir.display().to_string()),
            shell_quote(&record.compose_file),
            record.profile,
            record
                .files
                .get("marula.env")
                .cloned()
                .unwrap_or_else(|| "no hash".to_string())
        )));
    }
    let diagnosis = verify(
        verification_record,
        plan.allow_unfit || pending.waived_floors,
    );
    settle_verification(&plan.dir, outcome, diagnosis, candidate_names_env)
}

/// Hands a diagnosis to the outcome, publishes the verified record and clears
/// the pending marker only when the stack checked out.
///
/// The order is the promise: verify, publish, clear. A failure in the first
/// step leaves the previous record in place for repair; a failure in the second
/// leaves the marker so the next apply retries the publish instead of reporting
/// an install whose record this run never wrote. A marker that cannot be
/// removed is not a passing result either: the next apply would re-run this
/// check against the same stack, and reporting "verified" while the marker
/// survives hides that. `NotFound` is success, because another run removed it.
fn settle_verification(
    dir: &Path,
    outcome: &mut Outcome,
    diagnosis: Result<Diagnosis, ReconfigureError>,
    publish: bool,
) -> Result<(), ReconfigureError> {
    let diagnosis = diagnosis?;
    outcome.checks = diagnosis.checks;
    if let Some(message) = diagnosis.verdict {
        return Err(ReconfigureError::NeedsPerson(message));
    }
    if publish {
        if let Err(error) = publish_candidate(dir) {
            return Err(ReconfigureError::NeedsPerson(format!(
                "the stack verified, but {error}. The pending marker is kept, so the next \
                 `marula reconfigure --apply` republishes the record instead of reporting this \
                 run as finished."
            )));
        }
    } else {
        // A candidate that does not describe the verified env is stale; the
        // published record is already the right one.
        let _ = std::fs::remove_file(candidate_record(dir));
    }
    if let Err(error) = clear_pending(dir) {
        return Err(ReconfigureError::NeedsPerson(format!(
            "the stack verified, but {} could not be removed ({error}), so a later apply would \
             check it again. Remove the file by hand to record the result.",
            pending_marker(dir).display()
        )));
    }
    Ok(())
}

/// Reads the stack back and runs the doctor.
///
/// A status command that could not answer is a failure, not an empty stack, and
/// a recorded service that is not running is a person's problem: the doctor's
/// checks ask whether the host can run the shape, never whether it is running.
///
/// The live published ports are checked against the values the run will leave
/// in `marula.env`. The doctor cannot supply this: for a running install it
/// treats the ports as held by the install on purpose. Without it, a failed
/// `up` that recreated the API on the new port while the old file was restored
/// would read as verified, because every service is up and the file says the
/// old port.
fn diagnose(
    target: &ComposeTarget,
    record: &InstallRecord,
    descriptor: &DeployDescriptor,
    dir: &Path,
    waive_floors: bool,
) -> Result<Diagnosis, ReconfigureError> {
    let profile = target.recorded_profile(record)?;
    let env_path = dir.join("marula.env");
    let env_text = std::fs::read_to_string(&env_path).map_err(|error| {
        ReconfigureError::NeedsPerson(format!(
            "the values are written, but marula.env could not be read back ({error}), so this run \
             cannot verify them."
        ))
    })?;
    let env = expanded(&doctor::parse_env_file(&env_text));
    let facts = HostFacts::detect(dir);
    let (states, ports) = target
        .recorded_snapshot_in(record, &env, &env_path)
        .map_err(|error| {
            ReconfigureError::NeedsPerson(format!(
                "the values are written and the stack was started, but reading it back failed: \
                 {error}. This run will not report a result it could not confirm; run \
                 `marula doctor` once Compose answers."
            ))
        })?;
    let expected = target.recorded_long_running_in(record, &env)?;
    let unready: Vec<&str> = expected
        .iter()
        .filter(|name| states.get(*name).is_none_or(|state| state != "running"))
        .map(String::as_str)
        .collect();
    if !unready.is_empty() {
        return Ok(Diagnosis {
            checks: Vec::new(),
            verdict: Some(format!(
                "the new shape is not running: {}. `docker compose logs` says why, and \
                 `marula repair --apply` starts what is down.",
                unready.join(", ")
            )),
        });
    }
    let shortfalls = port_shortfalls(&expected_published(profile.name, &env), &ports);
    if !shortfalls.is_empty() {
        return Ok(Diagnosis {
            checks: Vec::new(),
            verdict: Some(format!(
                "the stack is running but not on the recorded values: {0}. A container step ran \
                 and the stack did not converge; `marula install --dir {1} --compose-file {2} \
                 --profile {3} --apply` starts the recorded shape, then `marula reconfigure \
                 --apply` finishes this check.",
                shortfalls.join("; "),
                shell_quote(&record.dir),
                shell_quote(&record.compose_file),
                record.profile
            )),
        });
    }
    let mut checks = doctor::run_default(descriptor, profile, &facts, &env, states.is_empty());
    if let Some(check) = doctor::tls_check(dir, &env) {
        checks.push(check);
    }
    if waive_floors {
        doctor::waive_floors(&mut checks);
    }
    let failed: Vec<&doctor::Check> = checks.iter().filter(|check| !check.ok).collect();
    let verdict = (!failed.is_empty()).then(|| {
        format!(
            "the values are written and the stack is running, but the doctor fails {} of {} \
             checks: {}.",
            failed.len(),
            checks.len(),
            failed
                .iter()
                .map(|check| check.name.as_str())
                .collect::<Vec<_>>()
                .join(", ")
        )
    });
    Ok(Diagnosis { checks, verdict })
}

/// The ports a shape publishes on the host, and the value each should read.
///
/// The demo overlay replaces the general port levers with its own, so its
/// expected map is built from `DEMO_API_PORT`/`DEMO_WEB_PORT`. Every other
/// shape reads `MARULA_HTTP_PORT`/`MARULA_WEB_PORT`, and the all-in-one API and
/// the demo worker also publish the embedded worker's fixed 8082.
fn expected_published(
    profile: &str,
    env: &BTreeMap<String, String>,
) -> Vec<(&'static str, u16, u16)> {
    let port = |name: &str, default: u16| {
        env.get(name)
            .and_then(|value| value.trim().parse().ok())
            .unwrap_or(default)
    };
    let (api, web) = if profile == plan::DEMO_PROFILE {
        (port("DEMO_API_PORT", 8080), port("DEMO_WEB_PORT", 3000))
    } else {
        (
            port("MARULA_HTTP_PORT", 8080),
            port("MARULA_WEB_PORT", 3000),
        )
    };
    let mut expected = vec![("core-api", 8080, api), ("web", 3000, web)];
    match profile {
        "all-in-one" => expected.push(("core-api", 8082, 8082)),
        plan::DEMO_PROFILE => expected.push(("worker", 8082, 8082)),
        _ => {}
    }
    expected
}

/// The services whose live published port does not match the recorded value.
///
/// A container that publishes nothing on the expected port is not a shortfall:
/// the documented edge overlay reclaims the base file's publishes on purpose,
/// and the value then moves nothing. The check exists for the opposite case, a
/// container still publishing the old or new host port while the file names
/// another one.
fn port_shortfalls(
    expected: &[(&str, u16, u16)],
    live: &BTreeMap<String, Vec<(u16, u16)>>,
) -> Vec<String> {
    let mut shortfalls = Vec::new();
    for (service, container, host) in expected {
        let Some(publishers) = live.get(*service) else {
            continue;
        };
        let published: Vec<u16> = publishers
            .iter()
            .filter(|(target, _)| target == container)
            .map(|(_, published)| *published)
            .collect();
        if published.iter().any(|port| port != host) {
            shortfalls.push(format!(
                "{service} publishes {container} on {} but the recorded values publish {host}",
                published
                    .iter()
                    .map(u16::to_string)
                    .collect::<Vec<_>>()
                    .join("/")
            ));
        }
    }
    shortfalls
}

/// The doctor's reading, and the sentence that says a person is needed.
///
/// The checks travel even when the verdict is a hand-off: a caller reading the
/// JSON needs to see which check failed, not just that one did.
struct Diagnosis {
    checks: Vec<doctor::Check>,
    verdict: Option<String>,
}

/// Builds the diff and the steps, without writing anything.
pub fn plan(
    target: &ComposeTarget,
    record: &InstallRecord,
    request: &Request,
    snapshot: &Snapshot,
    volume: plan::VolumeState,
) -> Result<ReconfigurePlan, ReconfigureError> {
    let Snapshot {
        raw,
        before,
        env_hash,
        record_hash,
    } = snapshot;
    let descriptor = &target.descriptor;
    // The Compose file is read once: the port guard compares this text, and the
    // apply later refuses if the file no longer hashes to the same bytes.
    let compose_text = std::fs::read_to_string(&record.compose_file).ok();
    let compose_hash = compose_text
        .as_ref()
        .map(|text| record::sha256_hex(text.as_bytes()));
    let violations = crate::deploy_check::check(descriptor);
    if !violations.is_empty() {
        return Err(ReconfigureError::Refused(format!(
            "the deploy descriptor is unusable: {}",
            violations
                .iter()
                .map(|violation| violation.sentence())
                .collect::<Vec<_>>()
                .join("; ")
        )));
    }

    let from_profile = target.recorded_profile(record)?;
    let to_name = request
        .profile
        .clone()
        .unwrap_or_else(|| record.profile.clone());
    let to_profile = descriptor
        .profiles
        .iter()
        .find(|profile| profile.name == to_name)
        .ok_or_else(|| plan::PlanError::UnknownProfile {
            asked: to_name.clone(),
            known: descriptor
                .profiles
                .iter()
                .map(|profile| profile.name.to_string())
                .collect(),
        })?;
    let shape_changes = to_profile.name != from_profile.name;
    // A shape whose overlay is absent is refused before a single write: dropping
    // the missing `-f` would start the base configuration and report a shape the
    // plan did not reach.
    target.ensure_required_files(to_profile)?;

    // The demo shape builds `demo-seed` from a source checkout. A registry
    // install carries no sources, so moving a registry install to demo would
    // pass the digest checks and then fail in the build; the install planner
    // refuses it at plan time, and reconfigure refuses it before writing.
    if record.images == ImageSource::Registry && to_profile.name == plan::DEMO_PROFILE {
        return Err(plan::PlanError::DemoNeedsSources.into());
    }

    // A shape the host cannot carry is refused unless the operator says the
    // floors are wrong for this box. A developer install may plan past them; the
    // sentence it prints names what is short rather than pretending they were
    // met, and verification waives that one check for this run.
    let mut waived = Vec::new();
    if shape_changes {
        let facts = HostFacts::detect(&PathBuf::from(&record.dir));
        let missing = plan::missing_for(to_profile, &facts);
        if !missing.is_empty() {
            if !request.allow_unfit {
                return Err(ReconfigureError::Refused(format!(
                    "profile {} needs more machine than this host has: {}. Pass --allow-unfit to \
                     plan it anyway, and the plan will name what is short.",
                    to_profile.name,
                    missing.join("; ")
                )));
            }
            waived = missing;
        }
    }

    let mut selection = Selection::new(to_profile.name, Path::new(&record.dir));
    for assignment in &request.sets {
        selection.set(assignment)?;
    }
    for (name, value) in &selection.overrides {
        if SHAPE_SELECTORS.contains(&name.as_str()) {
            return Err(ReconfigureError::Refused(format!(
                "{name} is the shape selector, and a value cannot change the shape on its own: \
                 the compose files, the services and the volumes move with it. Change the shape \
                 with --profile <name>."
            )));
        }
        if !plan::is_published(descriptor, name) {
            return Err(ReconfigureError::Refused(
                plan::PlanError::UnknownLever {
                    name: name.clone(),
                    suggestion: plan::suggest_lever(descriptor, name),
                }
                .to_string(),
            ));
        }
        // A published name is not yet a value the process accepts. The levers
        // with a closed vocabulary are checked against it here, before the plan
        // is built; a value outside the set is one the process ignores or falls
        // back from, so writing it would report a change that never happens.
        plan::check_closed_value(descriptor, name, value)?;
        // The kind is what the process parses. A non-number for an integer
        // lever, or a port outside 1..=65535, is refused here instead of
        // costing a container step that fails on the value.
        plan::check_value_kind(descriptor, name, value)?;
        // The selected shape's overlay writes some levers as literals into the
        // service environment, which outranks `marula.env`. Writing one of
        // those would report a change the running service never reads.
        if plan::overlay_pinned(to_profile.name).contains(&name.as_str()) {
            return Err(ReconfigureError::Refused(format!(
                "{name} is hard-coded by the {} shape's Compose overlay, so writing it would \
                 report a change the running service never reads. Edit the overlay deliberately if \
                 the shape should change, or leave the value alone.",
                to_profile.name
            )));
        }
        // A URL the overlay replaces rather than reads is the same defect in a
        // different field: `MARULA_APP_DATABASE_URL` on all-in-one/demo and
        // `MARULA_WORKER_APP_DATABASE_URL` on demo are never dialled, so the
        // value would change the file and not the running stack.
        plan::check_overlay_reads_url(to_profile.name, name)?;
    }
    // The demo overlay replaces the published ports with its own levers, so
    // writing the general one there would be a value nothing reads.
    if to_profile.name == plan::DEMO_PROFILE {
        for name in ["MARULA_HTTP_PORT", "MARULA_WEB_PORT"] {
            if selection.overrides.contains_key(name) {
                return Err(ReconfigureError::Refused(format!(
                    "{name} is not read by the demo shape: its overlay pins the API and web ports \
                     to DEMO_API_PORT and DEMO_WEB_PORT. Edit those in the compose environment, or \
                     move to the split shape with --profile split."
                )));
            }
        }
    }

    selection.installed_profile = Some(record.profile.clone());
    let carried = plan::carry_existing(
        descriptor,
        to_profile,
        Some(&record.profile),
        &selection.overrides,
        raw,
    );
    selection.carried = carried.values.clone();
    let resolved = plan::resolve_required(descriptor, &selection, raw);

    // A missing secret is a damaged install, not a value to rotate. Reconfigure
    // refuses rather than generating one: a new signing key signs everybody out,
    // and a new database password is a password the volume does not hold.
    // The check is on the resolved value, not on the key: `--set NAME=` supplies
    // an empty override, and an empty signing key or database password is not a
    // value this verb may write.
    for (name, value) in &resolved {
        let known = selection.overrides.contains_key(name)
            || raw.get(name).is_some_and(|value| !value.trim().is_empty());
        if !known || value.trim().is_empty() {
            return Err(ReconfigureError::Refused(missing_secret_message(name)));
        }
    }

    let mut effective = plan::effective_env(descriptor, to_profile, &selection);
    for (name, value) in &resolved {
        effective.insert(name.clone(), value.clone());
    }
    plan::expand(&mut effective);
    let pooled = target.recorded_pooled(to_profile, &effective);

    // The two compose-state values resolve against the same carried set the
    // env file will write, and the TLS steps below read the same answer, so the
    // certificate and the line that names it cannot disagree. An install that
    // predates the TLS levers carries neither value; the install's own default
    // applies here too, exactly as a re-apply would.
    let compose_state = plan::ComposeState::resolve(
        to_profile.name,
        Path::new(&record.dir),
        &selection.overrides,
        &selection.carried,
    );
    for (name, value) in &compose_state.values {
        if !plan::env_value_is_literal(value) {
            return Err(ReconfigureError::Refused(
                plan::PlanError::UnrepresentableEnvValue {
                    name: (*name).to_string(),
                    value: value.clone(),
                }
                .to_string(),
            ));
        }
    }
    let text = plan::render_env_for(
        descriptor,
        to_profile,
        &selection,
        &resolved,
        &compose_state,
        "reconfigure --apply",
    );
    let after = expanded(&doctor::parse_env_file(&text));

    let secrets = secret_names(descriptor);
    // A credential can sit inside a value that is not itself named secret:
    // `PUBLIC_BASE_URL` may hold a password that was expanded into it. The
    // renderings mask by value as well as by name, from the same helper the
    // install plan uses, so a pasted diff cannot carry one.
    let credentials = credentials_of(descriptor, before, &after);
    let mut diff = Diff::default();
    for name in before.keys().chain(after.keys()).collect::<BTreeSet<_>>() {
        let secret = secrets.contains(name.as_str());
        let old = before.get(name);
        let new = after.get(name);
        if old == new {
            continue;
        }
        let effect = descriptor.effect_of(name).unwrap_or(Effect::Restart);
        let consequence = consequence(descriptor, name);
        let row = |before: Option<&String>, after: Option<&String>| Row {
            name: name.clone(),
            effect,
            consequence: consequence.clone(),
            before: before.map(|value| display(value, secret, &credentials)),
            after: after.map(|value| display(value, secret, &credentials)),
            secret,
        };
        match (old, new) {
            (Some(old), Some(new)) => diff.changed.push(row(Some(old), Some(new))),
            (None, Some(new)) => diff.added.push(row(None, Some(new))),
            (Some(old), None) => diff.removed.push(Row {
                consequence: format!(
                    "{consequence} The new shape does not set it, so this build's default applies."
                ),
                ..row(Some(old), None)
            }),
            (None, None) => {}
        }
    }

    // The one value an existing volume never applies. Refusing says so instead
    // of writing a password the database will reject on the next start.
    let postgres_changes = diff
        .changed
        .iter()
        .chain(&diff.added)
        .any(|row| row.name == "POSTGRES_PASSWORD");
    // A probe that could not answer is not an absence: the whole point of this
    // refusal is that the database never applies a second owner password, and a
    // docker daemon that is briefly down is exactly how that claim would be made
    // wrongly.
    if postgres_changes {
        let name = plan::postgres_volume_for(&record.compose_project);
        match volume {
            plan::VolumeState::Present => {
                return Err(ReconfigureError::Refused(format!(
                    "POSTGRES_PASSWORD is applied by initdb on the first boot of the {name} volume, \
                     and that volume already exists. Writing a new value changes nothing the \
                     database accepts, so reconfigure refuses rather than reporting a rotation that \
                     did not happen. The owner password changes only with a new volume, or by the \
                     rotation procedure in deploy/README.md."
                )))
            }
            plan::VolumeState::Unknown => {
                return Err(ReconfigureError::Refused(format!(
                    "POSTGRES_PASSWORD is applied once, when the {name} volume is initialised, and \
                     Docker did not answer whether that volume exists. Reconfigure will not write an \
                     owner password it cannot prove takes effect; start the Docker daemon and run \
                     this again."
                )))
            }
            plan::VolumeState::Absent => {}
        }
    }

    let old_pooled = target.recorded_pooled(from_profile, before);
    let old_services = target.long_running_in(
        from_profile,
        old_pooled,
        super::compose::http_tls_enabled(before),
    );
    let new_services =
        target.long_running_in(to_profile, pooled, super::compose::http_tls_enabled(&after));
    let services = services(
        &diff,
        from_profile,
        to_profile,
        &old_services,
        &new_services,
    );

    let mut notes = Vec::new();
    if !waived.is_empty() {
        notes.push(waived_note(to_profile.name, &waived));
    }
    if postgres_changes && volume == plan::VolumeState::Absent {
        notes.push(format!(
            "POSTGRES_PASSWORD is applied when the {} volume is first initialised. The apply \
             probes that volume again under its lock, immediately before the write, but a direct \
             `docker compose up` or `marula install --apply` is outside that lock: do not start \
             the stack from another shell while this apply runs.",
            plan::postgres_volume_for(&record.compose_project)
        ));
    }
    if !carried.dropped.is_empty() {
        notes.push(format!(
            "the shape changes from {} to {}; these shape-tuned values are rebuilt from the new \
             profile: {}",
            from_profile.name,
            to_profile.name,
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
    // A port lever is only real if the compose file the record names reads it. An
    // install from an earlier release carries a literal `8080:8080`, so the value
    // would be written and nothing would move.
    for (lever, service, container) in [
        ("MARULA_HTTP_PORT", "core-api", "8080"),
        ("MARULA_WEB_PORT", "web", "3000"),
    ] {
        if diff.rows().any(|row| row.name == lever) {
            // The intended service's mapping, not a mention of the name: a
            // comment or a label that quotes the variable would otherwise pass
            // for a mapping that publishes it.
            let reads = compose_text
                .as_deref()
                .is_some_and(|text| compose_maps_port(text, service, lever, container));
            if !reads {
                return Err(ReconfigureError::Refused(format!(
                    "the compose file this install runs ({}) does not read {lever}, so writing it \
                     would move nothing. An install from an earlier release pins the port as a \
                     literal; update to a release whose compose file reads the lever, or edit that \
                     mapping deliberately.",
                    record.compose_file
                )));
            }
        }
    }
    // `PUBLIC_BASE_URL` and `WEB_BASE_URL` are read by the API's own config. A
    // recorded compose file from a release that did not pass them would make
    // the write a value the container never sees, so the edit is refused rather
    // than reported as effective.
    for name in ["PUBLIC_BASE_URL", "WEB_BASE_URL"] {
        // A removed value is not a change the container has to apply: with the
        // variable gone it reads its own default. Only an added or changed one
        // is refused.
        let written = diff
            .changed
            .iter()
            .chain(&diff.added)
            .any(|row| row.name == name);
        if written
            && !compose_text
                .as_deref()
                .is_some_and(|text| service_reads_env(text, "core-api", name))
        {
            return Err(ReconfigureError::Refused(format!(
                "the compose file this install runs ({}) does not pass {name} to the API, so \
                 writing it would change the file and not the running service. Update to a release \
                 whose compose file passes {name}, or edit that environment mapping deliberately.",
                record.compose_file
            )));
        }
    }
    notes.extend(port_notes(&diff, &after));

    // The record is written last, after the stack came up. It names the new
    // shape and hashes the bytes this plan writes, so the next repair reads the
    // install that exists rather than the one it replaced.
    //
    // `marula.env` is always one of this verb's files, and a record that does
    // not name it is not a record this verb can extend: rewriting it would
    // touch a file the record cannot prove the install wrote.
    if !record.files.contains_key("marula.env") {
        return Err(ReconfigureError::Refused(format!(
            "install.json does not record marula.env, so reconfigure cannot tell whether the file \
             it would rewrite is the one this install wrote. Run `marula repair --dir {}`, or \
             reinstall this shape from its release; nothing was written.",
            shell_quote(&record.dir)
        )));
    }
    let mut next = record.clone();
    next.profile = to_profile.name.to_string();
    let mut saved = vec!["marula.env".to_string()];
    // The same steps an install plan runs in front of the env write, so a
    // reconfigure that turns TLS on mints the CA and leaf instead of leaving
    // Postgres pointed at a directory with no certificate in it.
    let mut steps = super::compose::tls_steps(
        &compose_state,
        Path::new(&record.dir),
        &super::compose::TlsApply {
            env_file: Path::new(&record.dir).join("marula.env"),
            compose_file: PathBuf::from(&record.compose_file),
            project: record.compose_project.clone(),
            apply_now: Path::new(&record.dir).join("marula.env").is_file()
                && super::compose::tls_switches_on(before),
        },
    );
    for step in &steps {
        if let StepKind::WriteFile { path, .. } = &step.kind {
            let key = path.display().to_string();
            if !saved.contains(&key) {
                saved.push(key);
            }
        }
    }
    next.files.insert(
        "marula.env".to_string(),
        record::sha256_hex(text.as_bytes()),
    );
    steps.push(Step {
        kind: StepKind::WriteFile {
            path: Path::new(&record.dir).join("marula.env"),
            contents: text.clone(),
        },
        reason: "writes the values this diff names and keeps every other one".to_string(),
        source: "marula.env, the descriptor and the operator's --set".to_string(),
    });

    // A shape change moves the long-running services, and the generated overrides
    // name them. Each is rewritten only when the record owns it and its bytes
    // change, so a value-only reconfigure touches one file and a file the record
    // does not own is never edited.
    //
    // Each overlay is read once, and the hash stored for the apply check comes
    // from those same bytes: reading it again for the hash would let an edit
    // between the two reads be recorded as the expected value and overwritten.
    let mut overlays: BTreeMap<String, Option<String>> = BTreeMap::new();
    // A transport switch can add or retire a long-running service without a
    // shape change (`MARULA_HTTP_TLS=on` adds `http-proxy`, pooled URLs add or
    // drop `pgbouncer`), so the restart override follows the service set, not
    // only the profile name.
    let service_membership_changed = old_services != new_services;
    if shape_changes || service_membership_changed {
        let restart = if record.files.contains_key("marula.restart.yml") {
            target.regenerate(&next, "marula.restart.yml", &after)?
        } else {
            None
        };
        if let Some(restart) = restart {
            let path = Path::new(&record.dir).join("marula.restart.yml");
            let current = std::fs::read(&path).ok();
            let current_text = current
                .as_deref()
                .and_then(|bytes| std::str::from_utf8(bytes).ok());
            if current_text != Some(restart.as_str()) {
                saved.push("marula.restart.yml".to_string());
                overlays.insert(
                    "marula.restart.yml".to_string(),
                    current.as_deref().map(record::sha256_hex),
                );
                next.files.insert(
                    "marula.restart.yml".to_string(),
                    record::sha256_hex(restart.as_bytes()),
                );
                steps.push(Step {
                    kind: StepKind::WriteFile {
                        path,
                        contents: restart,
                    },
                    reason: "names the services the stack keeps up, so the restart policy follows \
                             the service set"
                        .to_string(),
                    source: if shape_changes {
                        format!("profiles.{}.services", to_profile.name)
                    } else {
                        "the transport switches".to_string()
                    },
                });
            }
        }
    }
    if shape_changes {
        // A registry install pins one digest per service it starts, and the pin
        // file names the shape's services. A shape that adds one needs its digest,
        // which an install of the other shape never recorded: refusing here is
        // better than starting a worker Compose would build from source on a host
        // that was meant to run signed images.
        if record.images == ImageSource::Registry {
            // The pin file is rewritten only when the record owns it. A registry
            // record that does not name it is inconsistent, and writing over a
            // hand-managed file would replace bytes the record never read.
            if !record.files.contains_key("marula.images.yml") {
                return Err(ReconfigureError::Refused(
                    "install.json records a registry install but does not own marula.images.yml, \
                     so reconfigure cannot tell whether the pin file it would write is the one \
                     this install was created with. Reinstall this shape from its release, or \
                     repair the record, before changing the shape."
                        .to_string(),
                ));
            }
            match target.regenerate(&next, "marula.images.yml", &effective) {
                Ok(Some(images)) => {
                    let path = Path::new(&record.dir).join("marula.images.yml");
                    let current = std::fs::read(&path).ok();
                    let current_text = current
                        .as_deref()
                        .and_then(|bytes| std::str::from_utf8(bytes).ok());
                    if current_text != Some(images.as_str()) {
                        saved.push("marula.images.yml".to_string());
                        overlays.insert(
                            "marula.images.yml".to_string(),
                            current.as_deref().map(record::sha256_hex),
                        );
                        next.files.insert(
                            "marula.images.yml".to_string(),
                            record::sha256_hex(images.as_bytes()),
                        );
                        steps.push(Step {
                            kind: StepKind::WriteFile {
                                path,
                                contents: images,
                            },
                            reason: "pins the images of the services the new shape starts to the \
                                     digests the release signed"
                                .to_string(),
                            source: "install.json".to_string(),
                        });
                    }
                }
                Ok(None) => {}
                Err(plan::PlanError::ImageDigestMissing { service }) => {
                    return Err(ReconfigureError::Refused(format!(
                        "the {} shape starts {service}, and this registry install has no digest for \
                         it: install.json records one digest per service the install starts, and the \
                         other shape never started {service}. Reconfigure will not start a worker \
                         from an unpinned image. Update to a release that publishes the digest for \
                         both shapes, or reinstall this shape from its release.",
                        to_profile.name
                    )))
                }
                Err(error) => return Err(error.into()),
            }
        }
        // The shape the record names is the one running now, so its stop step
        // addresses the containers that hold the port the new shape needs.
        if to_profile.name == "all-in-one" && record.profile != "all-in-one" {
            steps.push(target.stop_step(
                record,
                before,
                "worker",
                "stops the split worker the all-in-one shape replaces, so it cannot keep port 8082",
            )?);
        }
        if record.profile == "all-in-one" && to_profile.name != "all-in-one" {
            steps.push(target.stop_step(
                record,
                before,
                "core-api",
                "stops the all-in-one API, which still publishes port 8082, before the split \
                 worker starts",
            )?);
        }
    }

    // Only the services this transition actually retires are removed, by name.
    // The list is the difference between the old and new long-running service
    // sets, so it is computed independently of the profile name: a split install
    // whose application URLs move back to direct Postgres drops PgBouncer
    // without changing shape, and the new start would otherwise leave the pooler
    // running against the same project. `--remove-orphans` cannot be used: the
    // project may also run an operator's edge overlay, whose proxy is an orphan
    // to this file set, and removing it would take the public HTTPS endpoint
    // down.
    if !services.removed.is_empty() {
        steps.push(target.retire_step(
            record,
            before,
            &services.removed,
            "removes the containers the old service set started and the new one does not, by \
             name, so nothing else running in this project is touched",
        )?);
    }

    // A registry install starts only signed images: `up` passes
    // `marula.images.yml` when its bytes still match the record and omits it
    // otherwise, which would let Compose build the base definitions. A plan that
    // does not rewrite the pin file therefore requires the recorded one to be
    // present and unchanged; a drifted or missing file is refused before the
    // env write rather than failing later on a release-only host.
    if record.images == ImageSource::Registry {
        let rewritten = saved.iter().any(|name| name == "marula.images.yml");
        if !rewritten {
            let path = Path::new(&record.dir).join("marula.images.yml");
            let expected = record.files.get("marula.images.yml");
            let matches = expected
                .is_some_and(|expected| file_digest(&path).as_deref() == Some(expected.as_str()));
            if !matches {
                return Err(ReconfigureError::Refused(format!(
                    "install.json records a registry install, but {} is missing or no longer \
                     matches the digest the record holds, so the start would build the base images \
                     instead of running the signed ones. Restore the file with `marula repair \
                     --restore-files --from <backup>`, or reinstall this shape from its release; \
                     nothing was written.",
                    path.display()
                )));
            }
            // The plan does not rewrite this file, so the apply checks the
            // same bytes again: an edit between the two is refused rather than
            // started from, because `up` would then omit the file and build.
            overlays.insert("marula.images.yml".to_string(), expected.cloned());
        }
    }

    // A pooled install's PgBouncer authenticates from a rendered file that only
    // a restart reloads. Rotating either password renders that file and reloads
    // the pooler before the start, because every pooled client's healthcheck
    // dials it; an unchanged password and a direct install keep the path they
    // had. A shape change into or out of pooled is not this case (`old_pooled`
    // is false one way or the other): the start creates the pooler with the
    // rendered file as a dependency, and retirement stops the pooler it leaves
    // behind.
    let pooler_credentials_changed = diff
        .rows()
        .any(|row| row.name == "MARULA_APP_PASSWORD" || row.name == "POSTGRES_PASSWORD");
    if pooled && old_pooled && pooler_credentials_changed {
        steps.push(target.pooler_render_step(record, &effective)?);
        steps.push(target.repair_pooler_restart_step(record, &effective)?);
        // The marker states what the running pooler loaded. It is written after
        // the restart and deliberately not added to `saved`: a rollback restores
        // the env but cannot unload credentials the pooler already holds, so the
        // new fingerprint must survive and make the next install or repair
        // reload. Its record hash is published only with the candidate.
        if record.files.contains_key(super::POOLER_MARKER) {
            if let Some(fingerprint) = super::compose::pooler_fingerprint(&effective) {
                next.files.insert(
                    super::POOLER_MARKER.to_string(),
                    record::sha256_hex(fingerprint.as_bytes()),
                );
                steps.push(Step {
                    kind: StepKind::WriteFile {
                        path: Path::new(&record.dir).join(super::POOLER_MARKER),
                        contents: fingerprint,
                    },
                    reason: "records the credentials the restarted PgBouncer loaded".to_string(),
                    source: "the pooler's rendered auth file".to_string(),
                });
            }
        }
    }

    let mut planned = Vec::new();
    for name in ["marula.restart.yml", "marula.images.yml"] {
        if saved.iter().any(|saved| saved == name) {
            planned.push(name.to_string());
        }
    }
    steps.push(target.up_step_for(&next, &after, &planned, PinsValidated::PlanChecked)?);

    let record_text = next.to_json().map_err(|error| {
        ReconfigureError::Refused(format!("the record could not be written: {error}"))
    })?;
    steps.push(Step {
        kind: StepKind::WriteFile {
            path: Path::new(&record.dir).join(record::FILE_NAME),
            contents: record_text,
        },
        reason: "records the shape and the hashes this run left, so the next repair reads the \
                 install that exists"
            .to_string(),
        source: "the plan that ran".to_string(),
    });

    // The two values a database accepts and cannot un-accept: initdb takes the
    // owner password once, and the app-role one-shot applies its password on the
    // next start. Putting the file back after either ran would leave the install
    // holding a credential the database no longer takes.
    let committed: Vec<String> = ["POSTGRES_PASSWORD", "MARULA_APP_PASSWORD"]
        .into_iter()
        .filter(|name| diff.rows().any(|row| row.name == *name))
        .map(str::to_string)
        .collect();

    Ok(ReconfigurePlan {
        dir: Path::new(&record.dir).to_path_buf(),
        from_profile: from_profile.name.to_string(),
        to_profile: to_profile.name.to_string(),
        diff,
        services,
        steps,
        notes,
        manual: Vec::new(),
        saved,
        record: next,
        env_hash: env_hash.to_string(),
        record_hash: record_hash.to_string(),
        compose_hash,
        overlays,
        committed,
        allow_unfit: request.allow_unfit,
        redactions: credentials.values.clone(),
        withhold_failure_detail: !credentials.short.is_empty() || !credentials.short_url.is_empty(),
    })
}

/// The command an operator reruns with `--apply`.
///
/// It carries the flags the preview used, because a suggestion that drops
/// `--set` names a command that would apply none of the changes just shown. A
/// secret's value is never echoed: the operator already has it, and a scrollback
/// is not the place for it. Every path is shell-escaped, so a directory with a
/// space stays one argument.
fn rerun(
    descriptor: &DeployDescriptor,
    request: &Request,
    plan: &ReconfigurePlan,
    credentials: &Credentials,
) -> String {
    let secrets = secret_names(descriptor);
    let mut command = format!(
        "marula reconfigure --dir {}",
        shell_quote(&plan.dir.display().to_string())
    );
    if let Some(profile) = &request.profile {
        command.push_str(&format!(" --profile {}", shell_quote(profile)));
    }
    if request.allow_unfit {
        command.push_str(" --allow-unfit");
    }
    for assignment in &request.sets {
        // The same parse the plan used, so a name written `PASSWORD =x` is the
        // secret `PASSWORD` here too. A field that cannot sit inside the single
        // quotes safely is replaced rather than echoed, and an assignment the
        // plan would refuse is not echoed either.
        let Some((name, value)) = plan::split_assignment(assignment) else {
            command.push_str(" --set '<unparsed>'");
            continue;
        };
        if name.is_empty() || !shell_safe(name) {
            command.push_str(" --set '<unparsed>'");
            continue;
        }
        if secrets.contains(name)
            || carries_credential(value, credentials)
            || url_userinfo_password(value).is_some()
        {
            command.push_str(" --set ");
            command.push_str(&shell_quote(&format!("{name}={RERUN_MASK}")));
        } else if shell_safe(value) {
            command.push_str(" --set ");
            command.push_str(&shell_quote(&format!("{name}={value}")));
        } else {
            command.push_str(" --set ");
            command.push_str(&shell_quote(&format!("{name}={RERUN_MASK}")));
        }
    }
    command.push_str(" --apply");
    command
}

/// The marker a rerun suggestion prints where a value must not be echoed.
const RERUN_MASK: &str = "…";

/// Wraps a value in single quotes, escaping any quote inside it.
fn shell_single_quote(value: &str) -> String {
    format!("'{}'", value.replace('\'', "'\\''"))
}

/// A path or flag, escaped for a shell that will paste it.
///
/// Always quoted: an empty or space-bearing directory would otherwise split
/// into two arguments, and a plain one resolves to the same directory either
/// way.
fn shell_quote(value: &str) -> String {
    shell_single_quote(value)
}

/// Whether a field survives the single quotes this suggestion wraps it in.
fn shell_safe(value: &str) -> bool {
    !value.chars().any(|c| c == '\'' || c.is_control())
}

/// The password in a URL's userinfo, when it carries one.
///
/// `https://alice:secret@example.com` is an accepted value for a URL lever, and
/// the password is not a known credential the installer collected. The last
/// `@` separates the userinfo, because a password may contain one.
fn url_userinfo_password(value: &str) -> Option<&str> {
    let scheme_end = value.find("://")? + 3;
    let rest = &value[scheme_end..];
    let authority_end = rest.find(['/', '?', '#']).unwrap_or(rest.len());
    let authority = &rest[..authority_end];
    let at = authority.rfind('@')?;
    let userinfo = &authority[..at];
    let password = userinfo.split_once(':')?.1;
    (!password.is_empty()).then_some(password)
}

/// Rewrites the password in a URL's userinfo to the mask.
///
/// The rest of the URL survives, so the row still reads as the address an
/// operator is reviewing while the credential in it does not. A password too
/// short to mask into something readable hides the whole value, the same rule
/// the row renderer applies to a short secret.
fn mask_url_userinfo(value: &str) -> String {
    let Some(password) = url_userinfo_password(value) else {
        return value.to_string();
    };
    if password.len() < 8 {
        return plan::MASK.to_string();
    }
    let scheme_end = value.find("://").map_or(0, |index| index + 3);
    let rest = &value[scheme_end..];
    let authority_end = rest.find(['/', '?', '#']).unwrap_or(rest.len());
    let authority = &rest[..authority_end];
    let at = authority.rfind('@').unwrap_or(authority.len());
    let userinfo = &authority[..at];
    let colon = userinfo.find(':').unwrap_or(userinfo.len());
    let masked = format!(
        "{}{}:{}{}",
        &value[..scheme_end],
        &userinfo[..colon],
        plan::MASK,
        &rest[at..]
    );
    // The same password may appear again later in the value, where the scheme
    // rewrite does not reach.
    masked.replace(password, plan::MASK)
}

/// The sentence that records a waived host-floor shortfall.
///
/// The plan prints it so the review says what this machine is short of, and the
/// verification waives that one doctor check rather than the stack's readiness.
fn waived_note(profile: &str, missing: &[String]) -> String {
    format!(
        "profile {profile} needs more machine than this host has: {}. --allow-unfit plans it \
         anyway: the doctor's host-floors check is waived for this apply and for a later run that \
         resumes its verification, and every other check still gates the result.",
        missing.join("; ")
    )
}

/// The message for a value the file never had.
///
/// It names both ways forward, because a missing owner password is a different
/// problem from a missing signing key and the operator should not have to guess
/// which one they have.
fn missing_secret_message(name: &str) -> String {
    format!(
        "marula.env has no {name}, and reconfigure does not invent a secret: a generated one would \
         replace the value this install already uses, signing sessions out or leaving the database \
         on a password the volume does not hold. Put the value back with `--set {name}=<value>`, or \
         restore the file from a backup taken while this install matched its record with `marula \
         repair`."
    )
}

/// The plan shape the target applies, built from the reconfigure steps.
///
/// The record write is deliberately left out: `apply_with` runs every other
/// step, verifies the stack, and publishes the record only when the doctor
/// passes. A failure between the start and the readback therefore leaves the
/// previous `install.json` in place for repair and every other record reader.
fn install_plan_of(plan: &ReconfigurePlan) -> Plan {
    Plan {
        target: "compose",
        profile: plan.to_profile.clone(),
        facts: HostFacts::detect(&plan.dir),
        steps: plan
            .steps
            .iter()
            .filter(|step| !is_record_step(step))
            .cloned()
            .collect(),
        manual: plan.manual.clone(),
        notes: plan.notes.clone(),
        secret_names: Vec::new(),
        dropped: Vec::new(),
    }
}

/// A file the apply overwrites, and whether it was there before.
///
/// The distinction is the whole restore rule: a file that existed is put back
/// from the backup, and a file the plan created is removed. Collapsing "absent"
/// and "unreadable" would delete a live file whose backup could not be read.
struct FileState {
    path: PathBuf,
    backup_name: PathBuf,
    existed: bool,
}

/// The hash of a file, or `None` when it is absent or unreadable.
///
/// A file that exists and cannot be read is left to [`save`], which refuses
/// rather than calling it absent; at plan time the two cases collapse to "not
/// the bytes the plan read", which is what an apply has to check.
fn file_digest(path: &Path) -> Option<String> {
    std::fs::read(path)
        .ok()
        .map(|bytes| record::sha256_hex(&bytes))
}

/// Copies each file this plan overwrites into a fresh backup leaf.
///
/// The copy is the restore source, so it is written with the owner-only atomic
/// writer rather than a plain copy: a backup of `marula.env` holds the install's
/// secrets for as long as the directory exists. A file that exists but cannot be
/// read is a refusal, not an absence: applying without a copy of it would leave
/// nothing to restore.
fn save(dir: &Path, saved: &[String]) -> Result<(PathBuf, Vec<FileState>), ReconfigureError> {
    let stamp = super::backup::stamp_now();
    let leaf = super::backup::create_leaf(&dir.join("backups"), &format!("reconfigure-{stamp}"))
        .map_err(|reason| {
            ReconfigureError::NeedsPerson(format!("{reason}. Nothing was written."))
        })?;
    let mut files = Vec::new();
    for (index, name) in saved.iter().enumerate() {
        let raw = Path::new(name);
        let source = if raw.is_absolute() {
            raw.to_path_buf()
        } else {
            dir.join(raw)
        };
        let backup_name = match source.strip_prefix(dir) {
            Ok(relative) if !relative.as_os_str().is_empty() => relative.to_path_buf(),
            _ => PathBuf::from("external").join(format!(
                "{index}-{}",
                source
                    .file_name()
                    .and_then(|name| name.to_str())
                    .unwrap_or("file")
            )),
        };
        if !source.exists() {
            files.push(FileState {
                path: source,
                backup_name,
                existed: false,
            });
            continue;
        }
        let bytes = std::fs::read(&source).map_err(|error| {
            ReconfigureError::NeedsPerson(format!(
                "could not read {} before backing it up: {error}. Nothing was written.",
                source.display()
            ))
        })?;
        let copy = leaf.join(&backup_name);
        if let Some(parent) = copy.parent() {
            std::fs::create_dir_all(parent).map_err(|error| {
                ReconfigureError::NeedsPerson(format!(
                    "could not back up {} to {}: {error}. Nothing was written.",
                    source.display(),
                    copy.display()
                ))
            })?;
        }
        super::compose::write_bytes(&copy, &bytes).map_err(|error| {
            ReconfigureError::NeedsPerson(format!(
                "could not back up {} to {}: {error}. Nothing was written.",
                source.display(),
                copy.display()
            ))
        })?;
        files.push(FileState {
            path: source,
            backup_name,
            existed: true,
        });
    }
    Ok((leaf, files))
}

/// Puts the backed-up files back, and removes one the plan created.
///
/// The bytes come from the backup directory rather than from memory: a restore
/// that reads the copy it just wrote also proves the copy is readable. A backup
/// that cannot be read is a restore failure, never a reason to delete the live
/// file.
fn restore(files: &[FileState], leaf: &Path) -> Result<(), String> {
    for file in files {
        let path = &file.path;
        if !file.existed {
            match std::fs::remove_file(path) {
                Ok(()) => {}
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
                Err(error) => return Err(format!("{}: {error}", path.display())),
            }
            continue;
        }
        let copy = leaf.join(&file.backup_name);
        let bytes = std::fs::read(&copy).map_err(|error| {
            format!(
                "the copy at {} could not be read back ({error}); {} was left as it is",
                copy.display(),
                path.display()
            )
        })?;
        super::compose::write_bytes(path, &bytes)
            .map_err(|error| format!("{}: {error}", path.display()))?;
    }
    Ok(())
}

/// The services a diff moves, in the words the plan prints them.
///
/// Restarted and recreated name the shape's own application services, because
/// those are the processes the descriptor says it runs; `up` recreates whichever
/// containers' configuration changed. Added and removed are exact: a shape's
/// service list is a fact the two profiles settle between them.
fn services(diff: &Diff, from: &Profile, to: &Profile, old: &[String], new: &[String]) -> Services {
    let old_app: Vec<&str> = from.services.iter().map(|service| service.name).collect();
    let new_app: Vec<&str> = to.services.iter().map(|service| service.name).collect();
    let kept: Vec<String> = new_app
        .iter()
        .filter(|name| old_app.contains(name))
        .map(|name| (*name).to_string())
        .collect();
    let added: Vec<String> = new
        .iter()
        .filter(|name| !old.contains(name))
        .cloned()
        .collect();
    let removed: Vec<String> = old
        .iter()
        .filter(|name| !new.contains(name))
        .cloned()
        .collect();
    let shape_changed = from.name != to.name;
    let recreate = if shape_changed {
        kept.clone()
    } else {
        // A value that recreates a container names the service it belongs to.
        // Listing every kept service would report a worker recreation for an
        // API port change, and the web console is not in the profile's service
        // list, so it has to be named explicitly.
        let mut affected: Vec<&str> = Vec::new();
        let mut conservative = false;
        for row in diff.rows().filter(|row| row.effect == Effect::Recreate) {
            match row.name.as_str() {
                "MARULA_HTTP_PORT" | "MARULA_ALL_IN_ONE" => affected.push("core-api"),
                "MARULA_WEB_PORT" => affected.push("web"),
                // A recreating lever this table does not know: be conservative
                // rather than claim a smaller change than Compose makes.
                _ => {
                    conservative = true;
                    break;
                }
            }
        }
        if conservative {
            kept.clone()
        } else {
            kept.iter()
                .map(String::as_str)
                .chain(std::iter::once("web"))
                .filter(|name| affected.contains(name))
                .map(str::to_string)
                .collect()
        }
    };
    // The two sets are computed independently. A mixed change can recreate the
    // web container for a new port while the API restarts on a new origin, and
    // dropping every restart because one service recreates would hide half of
    // what Compose does. The restart candidate is every kept application
    // service when the diff has an effect a restart applies (`Restart`, or
    // `SignsOut`, which is a restart whose consequence is that sessions end);
    // the descriptor does not say which process reads a lever, so the
    // conservative answer names them all. A shape change recreates the kept
    // services instead. Either way, a service already listed under recreate is
    // not also listed as restarted.
    let mut restart: Vec<String> = if !shape_changed
        && diff
            .rows()
            .any(|row| matches!(row.effect, Effect::Restart | Effect::SignsOut))
    {
        kept.clone()
    } else {
        Vec::new()
    };
    restart.retain(|service| !recreate.contains(service));
    Services {
        restart,
        recreate,
        added,
        removed,
    }
}

/// Whether a Compose line is code rather than a comment.
///
/// A header that quotes a mapping is not a mapping, and an inline comment after
/// one is not part of it.
fn compose_code(line: &str) -> Option<&str> {
    let code = line.split(" #").next().unwrap_or(line).trim_end();
    let trimmed = code.trim_start();
    (!trimmed.is_empty() && !trimmed.starts_with('#')).then_some(code)
}

/// Whether a Compose service publishes this lever on this container's port.
///
/// The search is scoped to the service's own `ports:` mapping: a label, a
/// comment or another service that mentions the interpolation is not a publish.
/// Every interpolation form Compose accepts for the same mapping is read:
/// `${LEVER}`, `${LEVER:-8080}`, `${LEVER:8080}` and `${LEVER-8080}`.
fn compose_maps_port(text: &str, service: &str, lever: &str, container: &str) -> bool {
    let forms = [
        format!("${{{lever}:-{container}}}:{container}"),
        format!("${{{lever}:{container}}}:{container}"),
        format!("${{{lever}-{container}}}:{container}"),
        format!("${{{lever}}}:{container}"),
    ];
    let mut in_services = false;
    let mut services_indent = 0;
    let mut in_service = false;
    let mut service_indent = 0;
    let mut in_ports = false;
    let mut ports_indent = 0;
    for line in text.lines() {
        let Some(code) = compose_code(line) else {
            continue;
        };
        let indent = code.len() - code.trim_start().len();
        let code = code.trim_start();
        if in_services && indent <= services_indent {
            in_services = false;
            in_service = false;
            in_ports = false;
        }
        if !in_services {
            if code == "services:" {
                in_services = true;
                services_indent = indent;
            }
            continue;
        }
        if in_service && indent <= service_indent {
            in_service = false;
            in_ports = false;
        }
        if !in_service {
            if code.trim_end_matches(':') == service {
                in_service = true;
                service_indent = indent;
            }
            continue;
        }
        if in_ports && indent <= ports_indent {
            in_ports = false;
        }
        if !in_ports {
            let Some((key, value)) = code.split_once(':') else {
                continue;
            };
            if key.trim() != "ports" {
                continue;
            }
            let value = value.trim();
            if value.starts_with('[') {
                return forms.iter().any(|form| value.contains(form));
            }
            if value.is_empty() || value.starts_with('!') {
                in_ports = true;
                ports_indent = indent;
                continue;
            }
            return forms.iter().any(|form| value.contains(form));
        }
        if code.starts_with('-') && forms.iter().any(|form| code.contains(form)) {
            return true;
        }
    }
    false
}

/// Whether a Compose service passes this variable into its environment.
///
/// The check is scoped to the service, not the whole file: the API reads both
/// public URLs from its own environment, and a mapping under `web` would not
/// reach it. The mapping and the list pass-through form are both read, and a
/// value literal (anything that is not an interpolation) is not a pass-through.
///
/// This is a guard against a recorded file from an older release, not a Compose
/// parser: `env_file:` and YAML anchors are not followed. The shipped file uses
/// neither for these two names.
///
/// The value must be the supplied one: `${NAME}`, `${NAME:-default}`,
/// `${NAME:?error}` or `${NAME-default}` pass it, and a bare `- NAME` passes it.
/// `${NAME:+alternative}` does not, because it substitutes the alternative
/// whenever the value is set.
fn service_reads_env(text: &str, service: &str, name: &str) -> bool {
    let braced = format!("${{{name}}}");
    let defaulted = format!("${{{name}:-");
    let required = format!("${{{name}:?");
    let hyphened = format!("${{{name}-");
    let plain = format!("${name}");
    let passes = |value: &str| {
        // `$$` is a literal dollar in Compose, so `$${NAME}` is not a
        // substitution and must not pass for one.
        if value.contains("$$") {
            return false;
        }
        value.contains(&braced)
            || value.contains(&defaulted)
            || value.contains(&required)
            || value.contains(&hyphened)
            || value == plain
    };
    let mut in_service = false;
    let mut service_indent = 0;
    let mut in_environment = false;
    let mut environment_indent = 0;
    for line in text.lines() {
        let Some(code) = compose_code(line) else {
            continue;
        };
        let indent = code.len() - code.trim_start().len();
        let code = code.trim_start();
        if in_service && indent <= service_indent {
            in_service = false;
            in_environment = false;
        }
        if !in_service {
            if code.trim_end_matches(':') == service {
                in_service = true;
                service_indent = indent;
            }
            continue;
        }
        if code == "environment:" {
            in_environment = true;
            environment_indent = indent;
            continue;
        }
        if !in_environment {
            continue;
        }
        if indent <= environment_indent {
            in_environment = false;
            continue;
        }
        if code == format!("- {name}") {
            return true;
        }
        // A list entry may assign the interpolation too: `- NAME=${NAME}` passes
        // the value, while `- NAME=https://fixed.example` does not.
        if let Some(rest) = code.strip_prefix(&format!("- {name}=")) {
            return passes(rest.trim());
        }
        let Some((key, value)) = code.split_once(':') else {
            continue;
        };
        if key.trim() != name {
            continue;
        }
        return passes(value.trim());
    }
    false
}

/// The links a port change leaves behind.
fn port_notes(diff: &Diff, after: &BTreeMap<String, String>) -> Vec<String> {
    // A lever the file does not carry yet reads as the compose default it is
    // moving away from, which is the value the other settings still name.
    let old = |name: &str, default: &str| -> Option<String> {
        diff.rows()
            .find(|row| row.name == name)
            .map(|row| row.before.clone().unwrap_or_else(|| default.to_string()))
    };
    let mut notes = Vec::new();
    for (port, url, default) in [
        ("MARULA_HTTP_PORT", "PUBLIC_BASE_URL", "8080"),
        ("MARULA_WEB_PORT", "WEB_BASE_URL", "3000"),
    ] {
        let Some(old) = old(port, default) else {
            continue;
        };
        if let Some(value) = after.get(url) {
            if value.contains(&format!(":{old}")) {
                notes.push(format!(
                    "{url} still names port {old}, which this plan frees. Move it to the new port \
                     as well, or every link Marula builds points at a closed port."
                ));
            }
        }
    }

    // The browser is two more clients whose address is fixed somewhere the value
    // does not reach: the API's origin allowlist, and the API URL a Next.js build
    // bakes into its bundle.
    if let Some(old) = old("MARULA_WEB_PORT", "3000") {
        let origin = after.get("CORS_ORIGIN").map(String::as_str).unwrap_or("");
        if origin.is_empty() || origin.contains(&format!(":{old}")) {
            notes.push(format!(
                "CORS_ORIGIN still allows the web origin on port {old}. The browser client on the \
                 new port is a different origin, so set CORS_ORIGIN to the new one or the API \
                 refuses its requests."
            ));
        }
    }
    if let Some(old) = old("MARULA_HTTP_PORT", "8080") {
        let baked = after
            .get("NEXT_PUBLIC_API_URL")
            .map(String::as_str)
            .unwrap_or("");
        if baked.is_empty() || baked.contains(&format!(":{old}")) {
            notes.push(format!(
                "the web client's API address is compiled into its bundle at build time, and this \
                 install does not set NEXT_PUBLIC_API_URL, so it was built for port {old}. The API \
                 serves on the new port; rebuild the web image with NEXT_PUBLIC_API_URL pointing \
                 at it, or put a proxy on the old address."
            ));
        }
    }
    notes
}

/// The value a row prints.
///
/// A credential prints the mask on both sides, at every width. A value that is
/// not itself a credential still has any known credential inside it replaced, so
/// the whole row survives being pasted into a ticket. When the credential is too
/// short to mask into something readable, the row's value is hidden instead of
/// printed.
fn display(value: &str, secret: bool, credentials: &Credentials) -> String {
    if secret
        || credentials
            .short
            .iter()
            .any(|short| value.contains(short.as_str()))
    {
        plan::MASK.to_string()
    } else {
        // A long credential is replaced inside the value, so the URL a person
        // is reviewing still reads as one. A URL's own userinfo is masked even
        // when its password never appeared in a row named secret.
        plan::mask_secrets(&mask_url_userinfo(value), &credentials.values)
    }
}

/// The credential values a diff and its rerun suggestion must not print.
///
/// `values` is the set `plan::secret_values` found, longest first; `short` holds
/// the non-empty credentials under eight characters that it deliberately drops,
/// so a one-character password cannot rewrite a whole document.
struct Credentials {
    values: Vec<String>,
    short: Vec<String>,
    /// URL userinfo passwords under eight bytes.
    ///
    /// They are hidden in the row (the whole URL is masked), but they are not
    /// added to `short`: a one-character password would hide every unrelated
    /// row that happened to contain the same character. They still suppress a
    /// failed step's output, because that text is not a row this code can mask
    /// field by field.
    short_url: Vec<String>,
}

/// Collects the credentials embedded in an install's before and after values.
fn credentials_of(
    descriptor: &DeployDescriptor,
    before: &BTreeMap<String, String>,
    after: &BTreeMap<String, String>,
) -> Credentials {
    let secrets = secret_names(descriptor);
    let mut material = String::new();
    for (name, value) in before.iter().chain(after.iter()) {
        if secrets.contains(name.as_str()) && !value.trim().is_empty() {
            material.push_str(name);
            material.push('=');
            material.push_str(value);
            material.push('\n');
        }
    }
    let names: Vec<String> = secrets.iter().cloned().collect();
    let mut values = plan::secret_values(&names, &material);
    // A URL can carry credentials of its own that never appear in a row named
    // secret. They are masked in the rendering and must be redacted from a
    // failure message too. A password too short to replace safely in arbitrary
    // text is not added to `values`; it suppresses the failure's detail instead,
    // the same rule a short secret follows.
    let mut short_url = Vec::new();
    for value in before.values().chain(after.values()) {
        if let Some(password) = url_userinfo_password(value) {
            if password.len() >= 8 {
                if !values.iter().any(|known| known == password) {
                    values.push(password.to_string());
                }
            } else if !short_url.iter().any(|known| known == password) {
                short_url.push(password.to_string());
            }
        }
    }
    values.sort_by_key(|value| std::cmp::Reverse(value.len()));
    let mut short: Vec<String> = material
        .lines()
        .filter_map(|line| line.split_once('='))
        .filter(|(name, value)| {
            !value.trim().is_empty() && secrets.contains(name.trim()) && value.trim().len() < 8
        })
        .map(|(_, value)| value.trim().to_string())
        .collect();
    short.sort_by_key(|value| std::cmp::Reverse(value.len()));
    short.dedup();
    short_url.sort_by_key(|value| std::cmp::Reverse(value.len()));
    Credentials {
        values,
        short,
        short_url,
    }
}

/// Whether a value contains one of the install's credentials.
fn carries_credential(value: &str, credentials: &Credentials) -> bool {
    credentials
        .values
        .iter()
        .chain(&credentials.short)
        .chain(&credentials.short_url)
        .any(|secret| value.contains(secret.as_str()))
}

/// The descriptor's sentence for a name, and a defensible one for a name it does
/// not publish.
fn consequence(descriptor: &DeployDescriptor, name: &str) -> String {
    if let Some(param) = descriptor.params.iter().find(|param| param.name == name) {
        return param.consequence.to_string();
    }
    if let Some(lever) = descriptor
        .infrastructure
        .iter()
        .find(|lever| lever.name == name)
    {
        return lever.reason.to_string();
    }
    "This build's catalogue does not describe this lever, so what it does is unknown: it is read \
     when the service starts."
        .to_string()
}

/// The names that must never be printed, including the URLs that carry a
/// password in their userinfo.
fn secret_names(descriptor: &DeployDescriptor) -> BTreeSet<String> {
    let mut names: BTreeSet<String> = super::compose::secret_names(descriptor)
        .into_iter()
        .collect();
    for url in [
        "MARULA_APP_DATABASE_URL",
        "MARULA_WORKER_APP_DATABASE_URL",
        "MARULA_LISTEN_DATABASE_URL",
        "DATABASE_URL",
    ] {
        names.insert(url.to_string());
    }
    names
}

/// The values a plan will run with once its file is written.
fn expanded(raw: &BTreeMap<String, String>) -> BTreeMap<String, String> {
    let mut env = raw.clone();
    plan::expand(&mut env);
    env
}

/// The values the plan's env write will produce, expanded.
fn after_of(plan: &ReconfigurePlan) -> BTreeMap<String, String> {
    plan.steps
        .iter()
        .find_map(|step| match &step.kind {
            StepKind::WriteFile { path, contents } if path.ends_with("marula.env") => {
                Some(expanded(&doctor::parse_env_file(contents)))
            }
            _ => None,
        })
        .unwrap_or_default()
}

/// `--set` names that change the shape, which only `--profile` may do.
const SHAPE_SELECTORS: &[&str] = &["MARULA_ALL_IN_ONE", "MARULA_DEMO_MODE"];

fn adopted_message(dir: &Path, detected: Option<&str>) -> String {
    let quoted = shell_quote(&dir.display().to_string());
    match detected {
        Some(profile) => format!(
            "{} holds an install with no install.json. Reconfigure reads the record, and adoption \
             writes it: run `marula install --dir {quoted} --profile {profile} --apply` first.",
            dir.display()
        ),
        None => format!(
            "{} holds an install with no install.json and no shape marker in marula.env, so split \
             and demo cannot be told apart. Decide which shape the install is and run `marula \
             install --dir {quoted} --profile <shape> --apply` to write the record.",
            dir.display()
        ),
    }
}

fn no_install_message(dir: &Path) -> String {
    format!(
        "no install at {} — run `marula status --dir {}` to check, pass --dir with the directory \
         that holds install.json, or create one here with `marula install --dir {} --apply`.",
        dir.display(),
        shell_quote(&dir.display().to_string()),
        shell_quote(&dir.display().to_string())
    )
}

fn ensure_same_dir(dir: &Path, record: &InstallRecord) -> Result<(), ReconfigureError> {
    let given = std::fs::canonicalize(dir).unwrap_or_else(|_| dir.to_path_buf());
    let recorded = PathBuf::from(&record.dir);
    if given != recorded {
        return Err(ReconfigureError::Refused(format!(
            "the record at {} names {}, not {}. Reconfigure will not act on a directory the record \
             does not describe; pass --dir {}.",
            recorded.join(record::FILE_NAME).display(),
            recorded.display(),
            given.display(),
            shell_quote(&recorded.display().to_string())
        )));
    }
    Ok(())
}

fn print_plan(plan: &ReconfigurePlan, output: Output) {
    if !plan.has_work() {
        println!("nothing to change.");
        return;
    }
    for (index, step) in plan.steps.iter().enumerate() {
        println!(
            "{}",
            grammar::step_line(output, index, &step.headline(), "", &step.source)
        );
    }
    // A numbered plan is still read by a person: leaving out the note that the
    // new port is still named elsewhere would make the steps look complete.
    for note in &plan.notes {
        println!("note: {note}");
    }
}

/// The preview's service lines, independent of the value rows.
///
/// A profile-only move can have an empty diff and still recreate the API, add
/// the new shape's services and retire the old worker, so these lines are
/// rendered whether or not a value changed.
fn service_lines(services: &Services) -> Vec<String> {
    let mut lines = Vec::new();
    for (label, names) in [
        ("restarted", &services.restart),
        ("recreated", &services.recreate),
        ("added", &services.added),
        ("removed", &services.removed),
    ] {
        if !names.is_empty() {
            lines.push(format!("  services {label}: {}", names.join(", ")));
        }
    }
    lines
}

fn render_human(
    plan: &ReconfigurePlan,
    record: &InstallRecord,
    before: &BTreeMap<String, String>,
    suggestion: Option<&str>,
    output: Output,
    apply: bool,
) -> String {
    let health = grammar::health_sentence(&plan.dir);
    let mut doc = Document::new(
        output,
        &record.version,
        &plan.dir,
        &plan.from_profile,
        &health,
    );

    let mut changes = String::new();
    if plan.diff.is_empty() {
        if plan.from_profile == plan.to_profile {
            changes.push_str("  nothing: every value in marula.env already matches this plan.");
        } else {
            changes.push_str(&format!(
                "  the profile, {0} -> {1}, and no value.",
                plan.from_profile, plan.to_profile
            ));
        }
    } else {
        let mut rows = Vec::new();
        for row in plan.diff.ordered() {
            let marker = match (&row.before, &row.after) {
                (Some(_), Some(_)) => "~",
                (None, Some(_)) => "+",
                (Some(_), None) => "-",
                (None, None) => " ",
            };
            // A credential prints the word, never either value; its effect class
            // is still the fact the operator has to read before saying yes.
            let shown = if row.secret {
                let state = match (&row.before, &row.after) {
                    (Some(_), Some(_)) => "changed",
                    (None, Some(_)) => "added",
                    (Some(_), None) => "removed",
                    (None, None) => "unchanged",
                };
                format!("{state} (value hidden)")
            } else {
                format!(
                    "{} -> {}",
                    row.before.as_deref().unwrap_or("(unset)"),
                    row.after.as_deref().unwrap_or("(unset)")
                )
            };
            rows.push(format!(
                "  {marker} {:<32} {shown}  [{}]\n      {}",
                row.name,
                row.effect.label(),
                row.consequence
            ));
        }
        changes.push_str(&rows.join("\n"));
    }
    // The service lines do not depend on a value row: a profile-only move can
    // stop the worker and recreate the API with an empty diff, and a preview
    // that showed no services would hide the largest part of that change.
    for line in service_lines(&plan.services) {
        changes.push_str(&format!("\n{line}"));
    }
    for note in &plan.notes {
        changes.push_str(&format!("\n  note: {note}"));
    }
    if output.verbose {
        let steps = plan
            .steps
            .iter()
            .enumerate()
            .map(|(index, step)| {
                grammar::step_line(output, index, &step.headline(), &step.reason, &step.source)
            })
            .collect::<Vec<_>>()
            .join("\n");
        if !steps.is_empty() {
            changes.push_str(&format!("\n  plan:\n{steps}"));
        }
    }
    doc.section(grammar::WHAT_CHANGES, &changes);

    let stays = if plan.from_profile == plan.to_profile {
        format!(
            "  the profile ({}), the version {}, the volumes and their data, and {} values in \
             marula.env that do not change.",
            plan.from_profile,
            record.version,
            plan.unchanged(before)
        )
    } else {
        format!(
            "  the version {}, the volumes and their data, and {} values in marula.env that do not \
             change.",
            record.version,
            plan.unchanged(before)
        )
    };
    doc.section(grammar::WHAT_STAYS, &stays);

    let mut after = String::new();
    if !plan.has_work() {
        after.push_str("  nothing: there is no file to write.");
    } else if let Some(command) = suggestion {
        after.push_str("  this writes the values, starts the stack and runs the doctor:\n    ");
        after.push_str(command);
        if command.contains('…') {
            after.push_str(
                "\n  replace … with the value; reconfigure never prints a credential, and this is \
                 the only place it is left out.",
            );
        }
        after.push_str(
            "\n  marula.env is copied to backups/reconfigure-<stamp>/ before it is written.",
        );
        for item in &plan.manual {
            after.push_str(&format!("\n  {item}"));
        }
    } else {
        after.push_str("  this run writes the values, starts the stack and runs the doctor.");
        if plan.has_work() {
            after.push_str(
                "\n  marula.env is copied to backups/reconfigure-<stamp>/ before it is written.",
            );
        }
        for item in &plan.manual {
            after.push_str(&format!("\n  {item}"));
        }
    }
    doc.section(grammar::AFTER_THIS, &after);

    let next = if apply {
        grammar::status_next(&plan.dir)
    } else if plan.has_work() {
        suggestion.map_or_else(
            || grammar::status_next(&plan.dir),
            |command| format!("Run `{command}` to apply these changes."),
        )
    } else {
        grammar::status_next(&plan.dir)
    };
    doc.finish(Some(&next))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::install::plan::{ImageSource, RestartPolicy};

    const ENV: &str = "MARULA_ALL_IN_ONE=false\n\
                       MARULA_APP_PASSWORD=apppassword\n\
                       MARULA_SECRET_KEY=0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef\n\
                       MARULA_INTERNAL_TOKEN=internaltokeninternaltokeninternaltokeninternaltoken1\n\
                       EMAIL_INTERNAL_TOKEN=emailtokenemailtokenemailtokenemailtokenemailtoken1\n\
                       JWT_SECRET=jwtsecretjwtsecretjwtsecretjwtsecretjwtsecretjwtsecretjwtse1\n\
                       POSTGRES_PASSWORD=ownerpassword\n\
                       GARAGE_RPC_SECRET=garagersecretgaragersecretgaragersecretgaragersecret1\n\
                       GLITCHTIP_SECRET_KEY=glitchtipglitchtipglitchtipglitchtipglitchtipglitch1\n\
                       MARULA_HTTP_PORT=8080\n\
                       PUBLIC_BASE_URL=http://localhost:8080\n\
                       WEB_BASE_URL=http://localhost:3000\n\
                       OBJECT_STORE=local\n\
                       DATABASE_URL=postgres://marula_app:apppassword@postgres:5432/marula\n";

    fn scratch(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "marula-reconfigure-{}-{name}-{}",
            std::process::id(),
            chrono::Utc::now().timestamp_nanos_opt().unwrap_or_default()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).expect("scratch");
        dir
    }

    fn record(dir: &Path) -> InstallRecord {
        let text = std::fs::read_to_string(dir.join("marula.env")).unwrap_or_default();
        let restart = std::fs::read(dir.join("marula.restart.yml")).unwrap_or_default();
        let mut files = BTreeMap::from([
            (
                "marula.env".to_string(),
                record::sha256_hex(text.as_bytes()),
            ),
            (
                "marula.restart.yml".to_string(),
                record::sha256_hex(&restart),
            ),
        ]);
        // A pooled install's record owns the pooler fingerprint, so a fixture
        // that writes one is a record this build wrote.
        if let Ok(marker) = std::fs::read(dir.join(super::super::POOLER_MARKER)) {
            files.insert(
                super::super::POOLER_MARKER.to_string(),
                record::sha256_hex(&marker),
            );
        }
        InstallRecord {
            schema_version: record::SCHEMA_VERSION,
            dir: dir.display().to_string(),
            profile: "split".to_string(),
            target: "compose".to_string(),
            version: "0.7.3".to_string(),
            images: ImageSource::Build,
            image_base: None,
            image_digests: BTreeMap::new(),
            restart: RestartPolicy::UnlessStopped,
            compose_project: "marula".to_string(),
            compose_file: dir.join("docker-compose.yml").display().to_string(),
            files,
        }
    }

    fn compose_target(dir: &Path) -> ComposeTarget {
        ComposeTarget::new(crate::deploy::descriptor(), dir.join("docker-compose.yml"))
            .with_project("marula")
    }

    fn target(dir: &Path) -> ComposeTarget {
        // The base file reads the two published-port levers and passes both
        // public URLs, which is what the real one does and what a plan checks
        // before writing them.
        let base = "services:\n  core-api:\n    ports: ['${MARULA_HTTP_PORT:-8080}:8080']\n    environment:\n      PUBLIC_BASE_URL: ${PUBLIC_BASE_URL:-http://localhost:8080}\n      WEB_BASE_URL: ${WEB_BASE_URL:-http://localhost:3000}\n  web:\n    ports: ['${MARULA_WEB_PORT:-3000}:3000']\n";
        for (name, text) in [
            ("docker-compose.yml", base),
            ("docker-compose.all-in-one.yml", "services: {}\n"),
            ("docker-compose.demo.yml", "services: {}\n"),
        ] {
            let path = dir.join(name);
            if !path.exists() {
                std::fs::write(&path, text).expect("compose file");
            }
        }
        compose_target(dir)
    }

    fn write_env(dir: &Path, text: &str) {
        std::fs::write(dir.join("marula.env"), text).expect("env");
        let record = record(dir);
        std::fs::write(dir.join("install.json"), record.to_json().unwrap()).expect("record");
    }

    /// The env a plan would write, taken from its steps.
    fn env_of(plan: &ReconfigurePlan) -> String {
        plan.steps
            .iter()
            .find_map(|step| match &step.kind {
                StepKind::WriteFile { path, contents } if path.ends_with("marula.env") => {
                    Some(contents.clone())
                }
                _ => None,
            })
            .expect("the env write")
    }

    /// A file an install wrote.
    ///
    /// The fixture is a hand-written subset, so a plan over it would report the
    /// profile's own presets as additions. Running it through the renderer once
    /// is what an installed file looks like, and a plan over that is a real
    /// diff.
    fn installed(dir: &Path) -> String {
        write_env(dir, ENV);
        let first =
            built(dir, &Request::default(), plan::VolumeState::Absent).expect("the install plan");
        let text = env_of(&first);
        write_env(dir, &text);
        text
    }

    fn request(sets: &[&str], profile: Option<&str>) -> Request {
        Request {
            sets: sets.iter().map(|value| (*value).to_string()).collect(),
            profile: profile.map(str::to_string),
            ..Request::default()
        }
    }

    #[test]
    fn a_reconfigure_turns_tls_on_with_the_anchor_before_the_start() {
        let dir = scratch("tls-plan");
        write_env(&dir, ENV);
        let plan = built(
            &dir,
            &request(&["MARULA_HTTP_PORT=8090"], None),
            plan::VolumeState::Absent,
        )
        .expect("plan");
        let mint = plan
            .steps
            .iter()
            .position(|step| {
                matches!(
                    &step.kind,
                    StepKind::Run { args, .. }
                        if args.first().map(String::as_str) == Some("tls")
                )
            })
            .expect("an install that predates the TLS levers mints the anchor");
        let write = plan
            .steps
            .iter()
            .position(|step| {
                matches!(
                    &step.kind,
                    StepKind::WriteFile { path, .. } if path.ends_with("marula.env")
                )
            })
            .expect("the env write");
        assert!(
            mint < write,
            "the certificate is minted before the file names it"
        );
        let text = env_of(&plan);
        assert!(text.contains("MARULA_POSTGRES_SSL=on"), "{text}");
        // The record holds the absolute directory; on macOS the temp path
        // reaches it through the `/var` symlink, so compare the resolved one.
        let tls_dir = dir
            .canonicalize()
            .unwrap_or_else(|_| dir.clone())
            .join("tls");
        assert!(
            text.contains(&format!(
                "MARULA_TLS_DIR={}",
                tls_dir.display().to_string().replace('\\', "/")
            )),
            "{text}"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    fn built(
        dir: &Path,
        request: &Request,
        volume: plan::VolumeState,
    ) -> Result<ReconfigurePlan, ReconfigureError> {
        planned_with(&target(dir), dir, request, volume)
    }

    /// A fake runner that completes every step before the start and then
    /// fails the start, so the failure classifier sees the progress a real run
    /// has: the TLS steps (when the plan mints one) are done too, not skipped.
    fn fail_at_start(install_plan: &Plan, failure: &str) -> Applied {
        let mut done = Vec::new();
        for step in &install_plan.steps {
            if matches!(
                &step.kind,
                StepKind::Run { args, .. } if args.iter().any(|arg| arg == "up")
            ) {
                return Applied {
                    done,
                    failed: Some(failure.to_string()),
                    manual: Vec::new(),
                };
            }
            if let StepKind::WriteFile { path, contents } = &step.kind {
                if path.ends_with("marula.env") {
                    std::fs::write(path, contents).expect("write");
                }
            }
            done.push(step.headline());
        }
        Applied {
            done,
            failed: Some(failure.to_string()),
            manual: Vec::new(),
        }
    }

    fn planned_with(
        compose: &ComposeTarget,
        dir: &Path,
        request: &Request,
        volume: plan::VolumeState,
    ) -> Result<ReconfigurePlan, ReconfigureError> {
        let record = record(dir);
        let text = std::fs::read_to_string(dir.join("marula.env")).expect("env");
        let raw = doctor::parse_env_file(&text);
        let before = expanded(&raw);
        let record_hash = std::fs::read(dir.join(record::FILE_NAME))
            .map(|bytes| record::sha256_hex(&bytes))
            .unwrap_or_default();
        let snapshot = Snapshot {
            raw,
            before,
            env_hash: record::sha256_hex(text.as_bytes()),
            record_hash,
        };
        plan(compose, &record, request, &snapshot, volume)
    }

    #[test]
    fn a_port_change_names_only_that_row() {
        let dir = scratch("port");
        installed(&dir);
        let plan = built(
            &dir,
            &request(&["MARULA_HTTP_PORT=8090"], None),
            plan::VolumeState::Absent,
        )
        .expect("plan");
        assert_eq!(plan.diff.changed.len(), 1, "{:?}", plan.diff);
        let row = &plan.diff.changed[0];
        assert_eq!(row.name, "MARULA_HTTP_PORT");
        assert_eq!(row.before.as_deref(), Some("8080"));
        assert_eq!(row.after.as_deref(), Some("8090"));
        assert_eq!(row.effect, Effect::Recreate, "a published port recreates");
        assert!(!row.secret);
        assert!(
            plan.diff.added.is_empty() && plan.diff.removed.is_empty(),
            "the diff names that row only: {:?}",
            plan.diff
        );
        assert_eq!(
            plan.services.recreate,
            vec!["core-api".to_string()],
            "only the service whose mapping changes is recreated: {:?}",
            plan.services
        );
        assert!(
            plan.notes
                .iter()
                .any(|note| note.contains("PUBLIC_BASE_URL")),
            "a freed port the public URL still names is called out: {:?}",
            plan.notes
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_nonsecret_row_hides_a_password_it_carries() {
        let dir = scratch("carrier");
        installed(&dir);
        // The URL is not a credential, and it carries the old password as a
        // literal. A rotation and this edit in one plan must not print it.
        let plan = built(
            &dir,
            &request(
                &[
                    "MARULA_APP_PASSWORD=newapppassword",
                    "PUBLIC_BASE_URL=http://localhost:8080/?p=apppassword",
                ],
                None,
            ),
            plan::VolumeState::Absent,
        )
        .expect("plan");
        let row = plan
            .diff
            .changed
            .iter()
            .find(|row| row.name == "PUBLIC_BASE_URL")
            .expect("the URL row");
        assert!(!row.secret, "the row is not a credential itself");
        assert!(
            !row.after
                .as_deref()
                .unwrap_or_default()
                .contains("apppassword"),
            "the password inside it is masked: {:?}",
            row.after
        );
        let rendered = format!("{:?}", plan.diff);
        assert!(!rendered.contains("apppassword"), "{rendered}");
        assert!(!plan_json(&plan).contains("apppassword"));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_web_port_change_calls_out_the_origin_allowlist() {
        let dir = scratch("web-port");
        installed(&dir);
        let plan = built(
            &dir,
            &request(&["MARULA_WEB_PORT=3001"], None),
            plan::VolumeState::Absent,
        )
        .expect("plan");
        assert!(
            plan.notes.iter().any(|note| note.contains("CORS_ORIGIN")),
            "a new browser origin needs the allowlist moved with it: {:?}",
            plan.notes
        );
        assert_eq!(
            plan.services.recreate,
            vec!["web".to_string()],
            "a web port change recreates the web container, not the API: {:?}",
            plan.services
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_value_that_carries_a_credential_is_masked_too() {
        let credentials = Credentials {
            values: vec!["apppassword".to_string()],
            short: Vec::new(),
            short_url: Vec::new(),
        };
        assert_eq!(
            display("http://user:apppassword@host", false, &credentials),
            "http://user:****@host",
            "a non-secret row still hides a credential inside it"
        );
        assert_eq!(
            display("apppassword", true, &credentials),
            plan::MASK,
            "a secret row never prints either value"
        );
    }

    #[test]
    fn a_shape_change_with_an_unchanged_env_still_moves_the_record() {
        let dir = scratch("shape-only");
        installed(&dir);
        let shape = Request {
            profile: Some("all-in-one".to_string()),
            allow_unfit: true,
            ..Request::default()
        };
        let first = built(&dir, &shape, plan::VolumeState::Absent).expect("plan");
        // The operator has already put the destination shape's values in the
        // file; the record still says split.
        write_env(&dir, &env_of(&first));
        let second = built(&dir, &shape, plan::VolumeState::Absent).expect("plan");
        assert!(second.diff.is_empty(), "{:?}", second.diff);
        assert_ne!(second.from_profile, second.to_profile);
        assert!(
            second
                .steps
                .iter()
                .any(|step| step.headline().contains("stop worker")),
            "the shape still moves"
        );
        assert_eq!(second.record.profile, "all-in-one");
        let lines = service_lines(&second.services);
        assert!(
            lines.iter().any(|line| line.contains("recreated")),
            "a profile-only move still lists the services it recreates: {lines:?}"
        );
        assert!(
            lines.iter().any(|line| line.contains("removed")),
            "and the ones it retires: {lines:?}"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_registry_shape_that_adds_an_unpinned_service_is_refused() {
        let dir = scratch("registry");
        installed(&dir);
        let mut signed = record(&dir);
        signed.profile = "all-in-one".to_string();
        signed.images = ImageSource::Registry;
        signed.image_base = Some("ghcr.io/marulahq/marula".to_string());
        signed.image_digests = BTreeMap::from([
            ("core-api".to_string(), "sha256:aa".to_string()),
            ("web".to_string(), "sha256:bb".to_string()),
        ]);
        // A registry record owns its pin file; the refusal under test is the
        // missing digest, not an unowned override.
        signed.files.insert(
            "marula.images.yml".to_string(),
            record::sha256_hex(b"pinned\n"),
        );
        let text = std::fs::read_to_string(dir.join("marula.env")).expect("env");
        let raw = doctor::parse_env_file(&text);
        let before = expanded(&raw);
        let shape = Request {
            profile: Some("split".to_string()),
            allow_unfit: true,
            ..Request::default()
        };
        let record_hash = std::fs::read(dir.join(record::FILE_NAME))
            .map(|bytes| record::sha256_hex(&bytes))
            .unwrap_or_default();
        let snapshot = Snapshot {
            raw,
            before,
            env_hash: record::sha256_hex(text.as_bytes()),
            record_hash,
        };
        let error = plan(
            &target(&dir),
            &signed,
            &shape,
            &snapshot,
            plan::VolumeState::Absent,
        )
        .expect_err("the worker has no digest");
        assert!(error.to_string().contains("worker"), "{error}");
        assert!(error.to_string().contains("digest"), "{error}");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_secret_row_never_carries_either_value() {
        let dir = scratch("secret");
        installed(&dir);
        let secret = "f".repeat(64);
        let plan = built(
            &dir,
            &request(&[&format!("MARULA_SECRET_KEY={secret}")], None),
            plan::VolumeState::Absent,
        )
        .expect("plan");
        let row = plan
            .diff
            .changed
            .iter()
            .find(|row| row.name == "MARULA_SECRET_KEY")
            .expect("the secret row");
        assert!(row.secret);
        assert_eq!(row.before.as_deref(), Some(plan::MASK));
        assert_eq!(row.after.as_deref(), Some(plan::MASK));
        assert_eq!(row.effect, Effect::SignsOut);
        assert!(
            plan.services.restart.contains(&"core-api".to_string()),
            "a signing-key rotation restarts the API that signs: {:?}",
            plan.services
        );
        let rendered = format!("{:?}", plan.diff);
        assert!(
            !rendered.contains(&secret) && !rendered.contains("0123456789abcdef"),
            "neither the new nor the old secret may appear anywhere: {rendered}"
        );
        let json = plan_json(&plan);
        assert!(!json.contains(&secret));
        assert!(!json.contains("0123456789abcdef"), "{json}");
        assert!(json.contains("\"secret\": true"), "{json}");
        let _ = std::fs::remove_dir_all(&dir);
    }

    fn plan_json(plan: &ReconfigurePlan) -> String {
        let outcome = Outcome {
            plan: Some(plan.clone()),
            ..Outcome::default()
        };
        outcome.json()
    }

    #[test]
    fn the_four_effect_classes_are_published_by_the_descriptor() {
        let descriptor = crate::deploy::descriptor();
        assert_eq!(
            descriptor.effect_of("MARULA_HTTP_PORT"),
            Some(Effect::Recreate)
        );
        assert_eq!(
            descriptor.effect_of("MARULA_SECRET_KEY"),
            Some(Effect::SignsOut)
        );
        assert_eq!(
            descriptor.effect_of("POSTGRES_PASSWORD"),
            Some(Effect::FirstBoot)
        );
        assert_eq!(
            descriptor.effect_of("MARULA_APP_PASSWORD"),
            Some(Effect::Restart)
        );
        assert_eq!(descriptor.effect_of("NOT_A_LEVER"), None);
        assert_eq!(
            crate::deploy_check::check(&descriptor),
            Vec::new(),
            "the shipped descriptor classifies every lever it pins"
        );
    }

    #[test]
    fn a_postgres_password_change_on_an_existing_volume_is_refused() {
        let dir = scratch("pg");
        write_env(&dir, ENV);
        let error = built(
            &dir,
            &request(&["POSTGRES_PASSWORD=anotherpassword"], None),
            plan::VolumeState::Present,
        )
        .expect_err("a no-op rotation is refused");
        let message = error.to_string();
        assert!(message.contains("POSTGRES_PASSWORD"), "{message}");
        assert!(message.contains("first boot"), "{message}");
        assert!(
            !message.contains("anotherpassword"),
            "no value in the message"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn the_same_password_change_on_a_new_volume_is_first_boot() {
        let dir = scratch("pg-new");
        write_env(&dir, ENV);
        let plan = built(
            &dir,
            &request(&["POSTGRES_PASSWORD=anotherpassword"], None),
            plan::VolumeState::Absent,
        )
        .expect("a new volume accepts it");
        let row = plan
            .diff
            .changed
            .iter()
            .find(|row| row.name == "POSTGRES_PASSWORD")
            .expect("the row");
        assert_eq!(row.effect, Effect::FirstBoot);
        assert_eq!(row.after.as_deref(), Some(plan::MASK), "never printed");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn the_app_password_is_a_restart_and_the_secret_key_signs_out() {
        let dir = scratch("effects");
        installed(&dir);
        let plan = built(
            &dir,
            &request(
                &[
                    "MARULA_APP_PASSWORD=newapppassword",
                    "MARULA_SECRET_KEY=aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa",
                ],
                None,
            ),
            plan::VolumeState::Absent,
        )
        .expect("plan");
        let app = plan
            .diff
            .changed
            .iter()
            .find(|row| row.name == "MARULA_APP_PASSWORD")
            .expect("the app password");
        assert_eq!(app.effect, Effect::Restart);
        let key = plan
            .diff
            .changed
            .iter()
            .find(|row| row.name == "MARULA_SECRET_KEY")
            .expect("the secret key");
        assert_eq!(key.effect, Effect::SignsOut);
        assert_eq!(
            key.effect.label(),
            "signs out",
            "the row warns that everybody is signed out"
        );
        assert!(
            key.consequence.contains("Rotating it"),
            "the descriptor's consequence is the second half of the warning: {}",
            key.consequence
        );
        assert_eq!(
            plan.services.restart,
            vec!["core-api".to_string(), "worker".to_string()]
        );
        assert!(plan.services.recreate.is_empty());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn enabling_http_tls_rewrites_the_restart_override_for_the_proxy() {
        let dir = scratch("http-service-set");
        write_env(&dir, ENV);
        std::fs::write(dir.join("marula.restart.yml"), "services: {}\n").expect("restart override");
        write_env(&dir, ENV);
        let plan = built(&dir, &Request::default(), plan::VolumeState::Absent).expect("plan");
        let restart = plan
            .steps
            .iter()
            .find_map(|step| match &step.kind {
                StepKind::WriteFile { path, contents } if path.ends_with("marula.restart.yml") => {
                    Some(contents.clone())
                }
                _ => None,
            })
            .expect("the same-profile HTTP switch change rewrites the restart override");
        assert!(
            restart.contains("http-proxy:"),
            "the added proxy gets the recorded restart policy: {restart}"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_shape_change_stops_the_worker_and_removes_it() {
        let dir = scratch("shape");
        installed(&dir);
        let shape = Request {
            profile: Some("all-in-one".to_string()),
            allow_unfit: true,
            ..Request::default()
        };
        let plan = built(&dir, &shape, plan::VolumeState::Absent).expect("plan");
        assert_eq!(plan.from_profile, "split");
        assert_eq!(plan.to_profile, "all-in-one");
        assert!(
            plan.services.removed.contains(&"worker".to_string()),
            "{:?}",
            plan.services
        );
        let stop = plan
            .steps
            .iter()
            .find(|step| step.headline().contains("stop worker"))
            .expect("the worker stop");
        assert!(stop.reason.contains("8082"));
        let up = plan
            .steps
            .iter()
            .find(|step| step.headline().contains(" up "))
            .expect("the start");
        assert!(
            !up.headline().contains("--remove-orphans"),
            "an orphan sweep would delete an operator's edge proxy: {}",
            up.headline()
        );
        assert!(!up.headline().contains("worker"), "{}", up.headline());
        let retire = plan
            .steps
            .iter()
            .find(|step| step.headline().contains("rm --stop --force worker"))
            .expect("the retired worker is removed by name");
        assert!(retire.reason.contains("by name"), "{}", retire.reason);
        assert_eq!(plan.record.profile, "all-in-one");
        assert!(
            plan.steps
                .iter()
                .any(|step| step.headline().contains("marula.restart.yml")),
            "the restart override follows the shape"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn the_record_is_written_last_and_hashes_the_new_file() {
        let dir = scratch("record");
        write_env(&dir, ENV);
        let plan = built(
            &dir,
            &request(&["MARULA_HTTP_PORT=8090"], None),
            plan::VolumeState::Absent,
        )
        .expect("plan");
        assert!(
            plan.steps
                .last()
                .is_some_and(|step| step.headline().contains("install.json")),
            "the record is the last write"
        );
        let updated = plan.record.files.get("marula.env").expect("the env hash");
        let env = plan
            .steps
            .iter()
            .find_map(|step| match &step.kind {
                StepKind::WriteFile { path, contents } if path.ends_with("marula.env") => {
                    Some(contents.clone())
                }
                _ => None,
            })
            .expect("the env write");
        assert_eq!(*updated, record::sha256_hex(env.as_bytes()));
        assert!(env.contains("MARULA_HTTP_PORT=8090"));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_concurrent_edit_is_refused_before_any_write() {
        let dir = scratch("concurrent");
        write_env(&dir, ENV);
        let plan = built(
            &dir,
            &request(&["MARULA_HTTP_PORT=8090"], None),
            plan::VolumeState::Absent,
        )
        .expect("plan");
        // The operator edits the file after reading the plan.
        let edited = format!("{ENV}OBJECT_STORE=s3\n");
        std::fs::write(dir.join("marula.env"), &edited).expect("edit");
        let mut outcome = Outcome::default();
        let error = apply(
            &target(&dir),
            &plan,
            |_| Applied {
                done: Vec::new(),
                failed: None,
                manual: Vec::new(),
            },
            &mut outcome,
        )
        .expect_err("a changed file is refused");
        assert!(matches!(error, ReconfigureError::Refused(_)), "{error:?}");
        assert!(error.to_string().contains("changed"), "{error}");
        assert_eq!(
            std::fs::read_to_string(dir.join("marula.env")).expect("env"),
            edited,
            "the operator's edit is the file, and nothing was written"
        );
        assert!(!dir.join("backups").exists(), "no backup before a refusal");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_failed_file_step_restores_the_old_env_and_names_it() {
        let dir = scratch("failed-file");
        write_env(&dir, ENV);
        let plan = built(
            &dir,
            &request(&["MARULA_HTTP_PORT=8090"], None),
            plan::VolumeState::Absent,
        )
        .expect("plan");
        let mut outcome = Outcome::default();
        let error = apply(
            &target(&dir),
            &plan,
            |_| Applied {
                done: Vec::new(),
                failed: Some("write marula.env: permission denied".to_string()),
                manual: Vec::new(),
            },
            &mut outcome,
        )
        .expect_err("the write failed");
        assert!(matches!(error, ReconfigureError::Failed(_)), "{error:?}");
        assert!(error.to_string().contains("permission denied"), "{error}");
        assert_eq!(
            std::fs::read_to_string(dir.join("marula.env")).expect("env"),
            ENV,
            "the old values are back"
        );
        let backups = std::fs::read_dir(dir.join("backups"))
            .expect("a backup")
            .count();
        assert_eq!(backups, 1);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_failed_start_needs_a_person_and_restores_the_file() {
        let dir = scratch("failed-up");
        write_env(&dir, ENV);
        let plan = built(
            &dir,
            &request(&["MARULA_HTTP_PORT=8090"], None),
            plan::VolumeState::Absent,
        )
        .expect("plan");
        let mut outcome = Outcome::default();
        let error = apply(
            &target(&dir),
            &plan,
            |install_plan| fail_at_start(install_plan, "docker compose up exited 1: unhealthy"),
            &mut outcome,
        )
        .expect_err("the start failed");
        assert!(
            matches!(error, ReconfigureError::NeedsPerson(_)),
            "a failed up may already have recreated a container: {error:?}"
        );
        assert!(error.to_string().contains("marula install"), "{error}");
        assert_eq!(
            std::fs::read_to_string(dir.join("marula.env")).expect("env"),
            ENV,
            "the old values are back"
        );
        assert!(
            !outcome.applied.is_empty(),
            "the steps that ran are reported"
        );
        let pending = pending_state(&dir).expect("the marker");
        assert!(
            pending.exists && pending.stopped_at_service,
            "a failed start leaves a marker the next run checks against the live stack: {pending:?}"
        );
        assert!(
            pending.services.contains(&"core-api".to_string())
                && pending.services.contains(&"web".to_string()),
            "the failed start names the services it touched, so a no-work retry can recreate \
             them: {:?}",
            pending.services
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_failed_file_step_leaves_no_marker_when_it_wrote_one() {
        let dir = scratch("failed-file-marker");
        write_env(&dir, ENV);
        let plan = built(
            &dir,
            &request(&["MARULA_HTTP_PORT=8090"], None),
            plan::VolumeState::Absent,
        )
        .expect("plan");
        let mut outcome = Outcome::default();
        apply(
            &target(&dir),
            &plan,
            |_| Applied {
                done: Vec::new(),
                failed: Some("write marula.env: permission denied".to_string()),
                manual: Vec::new(),
            },
            &mut outcome,
        )
        .expect_err("the write failed");
        assert!(
            !pending_marker(&dir).exists(),
            "no service step ran, so nothing is left to verify"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_credential_the_database_took_is_not_rolled_back() {
        let dir = scratch("committed");
        write_env(&dir, ENV);
        let plan = built(
            &dir,
            &request(&["MARULA_APP_PASSWORD=newapppassword"], None),
            plan::VolumeState::Absent,
        )
        .expect("plan");
        let mut outcome = Outcome::default();
        let error = apply(
            &target(&dir),
            &plan,
            |install_plan| {
                fail_at_start(
                    install_plan,
                    "docker compose up exited 1: core-api unhealthy",
                )
            },
            &mut outcome,
        )
        .expect_err("the start failed");
        assert!(
            matches!(error, ReconfigureError::NeedsPerson(_)),
            "{error:?}"
        );
        assert!(error.to_string().contains("MARULA_APP_PASSWORD"), "{error}");
        let kept = std::fs::read_to_string(dir.join("marula.env")).expect("env");
        assert!(
            kept.contains("MARULA_APP_PASSWORD=newapppassword"),
            "the value the role one-shot applied stays: the old file is not an undo"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn nothing_to_change_is_an_empty_diff() {
        let dir = scratch("empty");
        write_env(&dir, ENV);
        // The file this install uses was written by an install, so a reconfigure
        // with no flags over the values it holds finds nothing. The fixture is a
        // hand-written subset, so the profile's presets are added once and the
        // second plan over the result is empty.
        let first = built(&dir, &request(&[], None), plan::VolumeState::Absent).expect("plan");
        let env = first
            .steps
            .iter()
            .find_map(|step| match &step.kind {
                StepKind::WriteFile { path, contents } if path.ends_with("marula.env") => {
                    Some(contents.clone())
                }
                _ => None,
            })
            .expect("the env write");
        std::fs::write(dir.join("marula.env"), env).expect("write");
        let second = built(&dir, &request(&[], None), plan::VolumeState::Absent).expect("plan");
        assert!(second.diff.is_empty(), "{:?}", second.diff);
        assert_ne!(first.env_hash, second.env_hash);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_shape_selector_cannot_be_set_by_hand() {
        let dir = scratch("selector");
        write_env(&dir, ENV);
        let error = built(
            &dir,
            &request(&["MARULA_ALL_IN_ONE=1"], None),
            plan::VolumeState::Absent,
        )
        .expect_err("the shape moves with --profile");
        assert!(error.to_string().contains("--profile"), "{error}");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_missing_secret_is_refused_rather_than_generated() {
        let dir = scratch("missing");
        let short = "POSTGRES_PASSWORD=ownerpassword\nMARULA_APP_PASSWORD=apppassword\n";
        write_env(&dir, short);
        let error = built(&dir, &request(&[], None), plan::VolumeState::Absent)
            .expect_err("no invented secrets");
        assert!(
            error.to_string().contains("does not invent a secret"),
            "{error}"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_demo_install_refuses_the_general_port_lever() {
        let dir = scratch("demo-port");
        installed(&dir);
        let shape = Request {
            profile: Some("demo".to_string()),
            allow_unfit: true,
            ..Request::default()
        };
        // Moving to the demo shape on its own plans: the overlay supplies the
        // ports, so there is nothing for the general lever to do.
        built(&dir, &shape, plan::VolumeState::Absent).expect("the demo shape plans");
        let moving = Request {
            profile: Some("demo".to_string()),
            allow_unfit: true,
            sets: vec!["MARULA_HTTP_PORT=8090".to_string()],
            ..Request::default()
        };
        let error = built(&dir, &moving, plan::VolumeState::Absent)
            .expect_err("the demo overlay ignores it");
        assert!(error.to_string().contains("DEMO_API_PORT"), "{error}");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn the_json_object_carries_the_contract_fields() {
        let dir = scratch("json");
        installed(&dir);
        let plan = built(
            &dir,
            &request(&["MARULA_HTTP_PORT=8090"], None),
            plan::VolumeState::Absent,
        )
        .expect("plan");
        let json = plan_json(&plan);
        let v: serde_json::Value = serde_json::from_str(&json).expect("one json object");
        assert_eq!(v["schema"], "marula.reconfigure/1");
        assert_eq!(v["target"], "compose");
        assert_eq!(v["profile"]["from"], "split");
        assert_eq!(v["profile"]["to"], "split");
        assert_eq!(v["changes"]["changed"][0]["name"], "MARULA_HTTP_PORT");
        assert_eq!(v["changes"]["changed"][0]["effect"], "recreate");
        assert_eq!(v["services"]["recreate"][0], "core-api");
        assert!(v["plan"].as_array().is_some_and(|steps| !steps.is_empty()));
        assert_eq!(v["keeps"].as_array().map(Vec::len), Some(4));
        assert!(
            v["notes"]
                .as_array()
                .is_some_and(|notes| notes.iter().any(|note| note
                    .as_str()
                    .is_some_and(|note| note.contains("PUBLIC_BASE_URL")))),
            "the JSON carries the safety note a human preview prints: {}",
            v["notes"]
        );
        assert!(v["error"].is_null());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_missing_shape_overlay_is_refused_before_a_write() {
        let dir = scratch("overlay");
        installed(&dir);
        std::fs::remove_file(dir.join("docker-compose.all-in-one.yml")).expect("remove");
        let shape = Request {
            profile: Some("all-in-one".to_string()),
            allow_unfit: true,
            ..Request::default()
        };
        let error = planned_with(
            &compose_target(&dir),
            &dir,
            &shape,
            plan::VolumeState::Absent,
        )
        .expect_err("no overlay, no plan");
        assert!(
            error.to_string().contains("docker-compose.all-in-one.yml"),
            "{error}"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn an_empty_value_is_not_a_secret() {
        let dir = scratch("empty-secret");
        installed(&dir);
        let error = built(
            &dir,
            &request(&["MARULA_APP_PASSWORD="], None),
            plan::VolumeState::Absent,
        )
        .expect_err("an empty password is refused");
        assert!(
            error.to_string().contains("does not invent a secret"),
            "{error}"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_rotated_app_password_reaches_the_urls_that_carry_it() {
        let dir = scratch("rotate-url");
        installed(&dir);
        let plan = built(
            &dir,
            &request(&["MARULA_APP_PASSWORD=newapppassword"], None),
            plan::VolumeState::Absent,
        )
        .expect("plan");
        let rendered = format!("{:?}", plan.diff);
        assert!(
            !rendered.contains("apppassword"),
            "no row may still carry the old password: {rendered}"
        );
        for name in ["DATABASE_URL", "MARULA_LISTEN_DATABASE_URL"] {
            let row = plan
                .diff
                .changed
                .iter()
                .find(|row| row.name == name)
                .unwrap_or_else(|| panic!("{name} follows the password: {:?}", plan.diff));
            assert_eq!(row.after.as_deref(), Some(plan::MASK), "masked as a URL");
        }
        // The file the plan writes carries the new password in every URL.
        let env = env_of(&plan);
        assert!(env.contains("postgres://marula_app:newapppassword@"));
        assert!(!env.contains(":apppassword@"));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_port_change_is_refused_when_the_compose_file_does_not_read_it() {
        let dir = scratch("literal-port");
        installed(&dir);
        // An install from before the lever existed: a literal mapping.
        std::fs::write(
            dir.join("docker-compose.yml"),
            "services:\n  core-api:\n    ports: ['8080:8080']\n",
        )
        .expect("literal compose");
        let error = built(
            &dir,
            &request(&["MARULA_HTTP_PORT=8090"], None),
            plan::VolumeState::Absent,
        )
        .expect_err("a lever the file does not read moves nothing");
        assert!(error.to_string().contains("does not read"), "{error}");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn an_unanswered_volume_probe_refuses_the_owner_password() {
        let dir = scratch("unknown-volume");
        installed(&dir);
        let error = built(
            &dir,
            &request(&["POSTGRES_PASSWORD=anotherpassword"], None),
            plan::VolumeState::Unknown,
        )
        .expect_err("silence is not an absence");
        assert!(error.to_string().contains("did not answer"), "{error}");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_failed_start_after_a_stop_needs_a_person() {
        let dir = scratch("partial");
        let before = installed(&dir);
        let shape = Request {
            profile: Some("all-in-one".to_string()),
            allow_unfit: true,
            ..Request::default()
        };
        let plan = built(&dir, &shape, plan::VolumeState::Absent).expect("plan");
        let mut outcome = Outcome::default();
        let error = apply(
            &target(&dir),
            &plan,
            |install_plan| {
                // The stop reaches Compose and then the start fails.
                let done = install_plan
                    .steps
                    .iter()
                    .take_while(|step| !step.headline().contains(" up "))
                    .map(|step| step.headline())
                    .collect();
                Applied {
                    done,
                    failed: Some("docker compose up exited 1: unhealthy".to_string()),
                    manual: Vec::new(),
                }
            },
            &mut outcome,
        )
        .expect_err("the start failed after a stop");
        assert!(
            matches!(error, ReconfigureError::NeedsPerson(_)),
            "a container step ran, so the stack is not provably the old one: {error:?}"
        );
        assert!(error.to_string().contains("marula install"), "{error}");
        assert!(
            error.to_string().contains("--compose-file"),
            "the recovery command keeps the recorded compose file: {error}"
        );
        assert_eq!(
            std::fs::read_to_string(dir.join("marula.env")).expect("env"),
            before,
            "the old file is back"
        );
        assert!(
            !outcome.applied.is_empty(),
            "the steps that ran are reported"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_second_apply_is_refused_while_one_holds_the_lock() {
        let dir = scratch("lock");
        installed(&dir);
        let first = Lock::take(&dir).expect("the first lock");
        let second_dir = dir.clone();
        let error = std::thread::spawn(move || Lock::take(&second_dir).err())
            .join()
            .expect("thread")
            .expect("a live owner refuses the second");
        assert!(
            error.to_string().contains("another lifecycle operation"),
            "{error}"
        );
        drop(first);
        Lock::take(&dir).expect("the lock goes with the run");
        assert!(
            super::super::lock::lock_path(&dir).exists(),
            "the stable path stays; only the kernel lock is released"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_marker_left_by_a_dead_process_does_not_block_the_next_apply() {
        let dir = scratch("stale-lock");
        installed(&dir);
        std::fs::write(super::super::lock::lock_path(&dir), "99999\n")
            .expect("a marker no process holds");
        let lock = Lock::take(&dir).expect("a file without a live lock is not a lock");
        drop(lock);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn the_owner_password_probe_runs_after_the_file_checks() {
        let dir = scratch("probe-order");
        write_env(&dir, ENV);
        let plan = built(
            &dir,
            &request(&["POSTGRES_PASSWORD=anotherpassword"], None),
            plan::VolumeState::Absent,
        )
        .expect("plan");
        // The operator edits the file after reading the plan.
        std::fs::write(dir.join("marula.env"), format!("{ENV}# edited\n")).expect("edit");
        let probed = std::cell::Cell::new(false);
        let mut outcome = Outcome::default();
        let error = apply_with(
            &plan,
            |_| Applied {
                done: Vec::new(),
                failed: None,
                manual: Vec::new(),
            },
            |_| {
                probed.set(true);
                plan::VolumeState::Present
            },
            |_| panic!("a refused run never verifies"),
            &mut outcome,
        )
        .expect_err("the file changed");
        assert!(matches!(error, ReconfigureError::Refused(_)), "{error:?}");
        assert!(
            !probed.get(),
            "the probe is not asked before both hashes match"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_volume_that_appeared_before_the_apply_refuses_the_owner_password() {
        let dir = scratch("probe-now");
        write_env(&dir, ENV);
        let plan = built(
            &dir,
            &request(&["POSTGRES_PASSWORD=anotherpassword"], None),
            plan::VolumeState::Absent,
        )
        .expect("plan");
        let mut outcome = Outcome::default();
        let error = apply_with(
            &plan,
            |_| Applied {
                done: Vec::new(),
                failed: None,
                manual: Vec::new(),
            },
            |_| plan::VolumeState::Present,
            |_| panic!("a refused run never verifies"),
            &mut outcome,
        )
        .expect_err("the volume exists at apply time");
        assert!(matches!(error, ReconfigureError::Refused(_)), "{error:?}");
        assert!(error.to_string().contains("may now"), "{error}");
        assert_eq!(
            std::fs::read_to_string(dir.join("marula.env")).expect("env"),
            ENV,
            "nothing was written"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_failed_stop_restores_the_file_and_does_not_claim_a_commit() {
        let dir = scratch("stop-fail");
        let before = installed(&dir);
        let shape = Request {
            profile: Some("all-in-one".to_string()),
            allow_unfit: true,
            sets: vec!["MARULA_APP_PASSWORD=newapppassword".to_string()],
            ..Request::default()
        };
        let plan = built(&dir, &shape, plan::VolumeState::Absent).expect("plan");
        let mut outcome = Outcome::default();
        let error = apply(
            &target(&dir),
            &plan,
            |install_plan| {
                let mut done = Vec::new();
                for step in &install_plan.steps {
                    if step.headline().contains("stop worker") {
                        return Applied {
                            done,
                            failed: Some(
                                "docker compose stop worker exited 1: no such container"
                                    .to_string(),
                            ),
                            manual: Vec::new(),
                        };
                    }
                    if let StepKind::WriteFile { path, contents } = &step.kind {
                        if let Some(parent) = path.parent() {
                            std::fs::create_dir_all(parent).expect("parent");
                        }
                        std::fs::write(path, contents).expect("write");
                        done.push(format!("wrote {}", path.display()));
                    }
                }
                panic!("the shape change stops the worker");
            },
            &mut outcome,
        )
        .expect_err("the stop failed");
        assert!(
            matches!(error, ReconfigureError::NeedsPerson(_)),
            "a container step was attempted: {error:?}"
        );
        let message = error.to_string();
        assert!(
            !message.contains("committed"),
            "the start never ran, so no credential reached the database: {message}"
        );
        assert!(message.contains("mix"), "{message}");
        assert_eq!(
            std::fs::read_to_string(dir.join("marula.env")).expect("env"),
            before,
            "the rotated value is rolled back because no credential step ran"
        );
        assert!(
            dir.join(PENDING_NAME).exists(),
            "the next apply checks the possibly mixed stack"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn an_explicit_value_outside_the_closed_vocabulary_is_refused_and_a_carried_one_is_kept() {
        let dir = scratch("closed-choice");
        installed(&dir);
        let error = built(
            &dir,
            &request(&["OBJECT_STORE=bogus"], None),
            plan::VolumeState::Absent,
        )
        .expect_err("the store takes local or s3");
        assert!(
            matches!(
                error,
                ReconfigureError::Plan(plan::PlanError::ValueNotAllowed { .. })
            ),
            "{error:?}"
        );
        let message = error.to_string();
        assert!(message.contains("OBJECT_STORE"), "{message}");
        assert!(
            message.contains("local") && message.contains("s3"),
            "{message}"
        );

        // A value the install already holds is carried rather than re-validated:
        // an upgrade must not reject an install it did not write.
        let carried = scratch("closed-carried");
        write_env(
            &carried,
            &ENV.replace("OBJECT_STORE=local", "OBJECT_STORE=bogus"),
        );
        built(&carried, &request(&[], None), plan::VolumeState::Absent)
            .expect("a carried value is kept");
        let _ = std::fs::remove_dir_all(&dir);
        let _ = std::fs::remove_dir_all(&carried);
    }

    #[test]
    fn a_typed_lever_refuses_a_value_its_process_cannot_parse_before_a_write() {
        let dir = std::fs::canonicalize(scratch("typed-value")).expect("canonical scratch");
        let before = installed(&dir);
        // Preview refuses at plan time, with the lever and its kind named.
        let error = built(
            &dir,
            &request(&["MARULA_HTTP_PORT=notaport"], None),
            plan::VolumeState::Absent,
        )
        .expect_err("a port takes a whole number");
        assert!(
            matches!(
                error,
                ReconfigureError::Plan(plan::PlanError::ValueNotOfKind { .. })
            ),
            "{error:?}"
        );
        assert!(error.to_string().contains("MARULA_HTTP_PORT"), "{error}");

        // Apply is a refusal too, and it leaves no file, backup or marker
        // behind: the value never reaches a container step.
        let code = run(
            &dir,
            &Request {
                apply: true,
                sets: vec!["MARULA_HTTP_PORT=70000".to_string()],
                ..Request::default()
            },
        );
        assert_eq!(code, 2, "a refused value never applies");
        assert_eq!(
            std::fs::read_to_string(dir.join("marula.env")).expect("env"),
            before,
            "marula.env is untouched"
        );
        assert!(
            !pending_marker(&dir).exists(),
            "no apply started, so no verification is pending"
        );
        assert!(
            !dir.join("backups").exists(),
            "the refusal comes before the backup"
        );

        // A valid value still previews, and the diff names it.
        let plan = built(
            &dir,
            &request(&["MARULA_HTTP_PORT=8090"], None),
            plan::VolumeState::Absent,
        )
        .expect("a port in range plans");
        assert!(plan
            .diff
            .changed
            .iter()
            .any(|row| row.name == "MARULA_HTTP_PORT"));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_public_url_the_compose_file_does_not_pass_is_refused() {
        let dir = scratch("url-wiring");
        installed(&dir);
        // The base file from an older release: the ports are read, the URLs are
        // named only in a comment, which is not a mapping into the container.
        std::fs::write(
            dir.join("docker-compose.yml"),
            "services:\n  core-api:\n    ports: ['${MARULA_HTTP_PORT:-8080}:8080']\n    environment:\n      # PUBLIC_BASE_URL: ${PUBLIC_BASE_URL}\n  web:\n    ports: ['${MARULA_WEB_PORT:-3000}:3000']\n",
        )
        .expect("old compose");
        let error = built(
            &dir,
            &request(&["PUBLIC_BASE_URL=https://marula.example"], None),
            plan::VolumeState::Absent,
        )
        .expect_err("the container would never see it");
        let message = error.to_string();
        assert!(
            message.contains("does not pass PUBLIC_BASE_URL"),
            "{message}"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_short_credential_inside_a_changed_url_is_hidden() {
        let dir = scratch("short-secret");
        installed(&dir);
        // The all-in-one shape writes no database URL, so the three-character
        // app password has no URL of its own for the masker to read it from.
        let shape = Request {
            profile: Some("all-in-one".to_string()),
            allow_unfit: true,
            sets: vec![
                "MARULA_APP_PASSWORD=abc".to_string(),
                "PUBLIC_BASE_URL=http://localhost:8080/?p=abc".to_string(),
            ],
            ..Request::default()
        };
        let plan = built(&dir, &shape, plan::VolumeState::Absent).expect("plan");
        let row = plan
            .diff
            .changed
            .iter()
            .find(|row| row.name == "PUBLIC_BASE_URL")
            .expect("the URL row");
        assert_eq!(
            row.after.as_deref(),
            Some(plan::MASK),
            "a row carrying a short credential is hidden, not printed"
        );
        let rendered = format!("{:?}", plan.diff);
        assert!(!rendered.contains("p=abc"), "{rendered}");
        assert!(!plan_json(&plan).contains("p=abc"));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn the_rerun_suggestion_masks_a_secret_name_written_with_a_space() {
        let dir = scratch("rerun-space");
        installed(&dir);
        let request = Request {
            sets: vec!["MARULA_APP_PASSWORD =rotatedpassword".to_string()],
            ..Request::default()
        };
        let plan = built(&dir, &request, plan::VolumeState::Absent).expect("plan");
        let credentials = Credentials {
            values: Vec::new(),
            short: Vec::new(),
            short_url: Vec::new(),
        };
        let command = rerun(&crate::deploy::descriptor(), &request, &plan, &credentials);
        assert!(
            command.contains("--set 'MARULA_APP_PASSWORD=…'"),
            "{command}"
        );
        assert!(!command.contains("rotatedpassword"), "{command}");

        // An assignment the plan would refuse is not echoed either.
        let invalid = Request {
            sets: vec!["junk".to_string()],
            ..Request::default()
        };
        let command = rerun(&crate::deploy::descriptor(), &invalid, &plan, &credentials);
        assert!(command.contains("--set '<unparsed>'"), "{command}");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn the_rerun_suggestion_hides_a_credential_embedded_in_a_url() {
        let dir = scratch("rerun-embedded");
        installed(&dir);
        let request = Request {
            sets: vec!["PUBLIC_BASE_URL=http://localhost:8080/?p=apppassword".to_string()],
            ..Request::default()
        };
        let plan = built(&dir, &request, plan::VolumeState::Absent).expect("plan");
        let text = std::fs::read_to_string(dir.join("marula.env")).expect("env");
        let credentials = credentials_of(
            &crate::deploy::descriptor(),
            &expanded(&doctor::parse_env_file(&text)),
            &after_of(&plan),
        );
        let command = rerun(&crate::deploy::descriptor(), &request, &plan, &credentials);
        assert!(command.contains("--set 'PUBLIC_BASE_URL=…'"), "{command}");
        assert!(!command.contains("apppassword"), "{command}");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn an_overlay_edited_after_the_plan_is_refused() {
        let dir = scratch("overlay-edit");
        installed(&dir);
        let shape = Request {
            profile: Some("all-in-one".to_string()),
            allow_unfit: true,
            ..Request::default()
        };
        let plan = built(&dir, &shape, plan::VolumeState::Absent).expect("plan");
        assert!(
            plan.overlays.contains_key("marula.restart.yml"),
            "the shape change overwrites the restart override: {:?}",
            plan.overlays
        );
        std::fs::write(dir.join("marula.restart.yml"), "services: {}\n").expect("edit");
        let mut outcome = Outcome::default();
        let error = apply(
            &target(&dir),
            &plan,
            |_| Applied {
                done: Vec::new(),
                failed: None,
                manual: Vec::new(),
            },
            &mut outcome,
        )
        .expect_err("the overlay changed");
        assert!(matches!(error, ReconfigureError::Refused(_)), "{error:?}");
        assert!(error.to_string().contains("marula.restart.yml"), "{error}");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_file_failure_keeps_a_marker_an_earlier_run_left() {
        let dir = scratch("pending-prior");
        write_env(&dir, ENV);
        let plan = built(
            &dir,
            &request(&["MARULA_HTTP_PORT=8090"], None),
            plan::VolumeState::Absent,
        )
        .expect("plan");
        std::fs::write(pending_marker(&dir), "pending\n").expect("marker");
        let mut outcome = Outcome::default();
        let error = apply(
            &target(&dir),
            &plan,
            |_| Applied {
                done: Vec::new(),
                failed: Some("write marula.env: permission denied".to_string()),
                manual: Vec::new(),
            },
            &mut outcome,
        )
        .expect_err("the write failed");
        assert!(matches!(error, ReconfigureError::Failed(_)), "{error:?}");
        assert!(
            pending_marker(&dir).exists(),
            "a clean rollback does not settle an earlier run's stack"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_resume_whose_inputs_moved_while_it_waited_is_refused() {
        let dir = scratch("resume-moved");
        write_env(&dir, ENV);
        let plan = built(
            &dir,
            &request(&["MARULA_HTTP_PORT=8090"], None),
            plan::VolumeState::Absent,
        )
        .expect("plan");
        std::fs::write(pending_marker(&dir), "pending\n").expect("marker");
        std::fs::write(dir.join("marula.env"), format!("{ENV}# edited\n")).expect("edit");
        let mut outcome = Outcome::default();
        let error = resume_verification(
            &target(&dir),
            &plan,
            &crate::deploy::descriptor(),
            &mut outcome,
        )
        .expect_err("the env is not the one the plan read");
        assert!(matches!(error, ReconfigureError::Refused(_)), "{error:?}");
        assert!(error.to_string().contains("changed"), "{error}");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_resume_after_a_write_without_a_record_asks_a_person_to_converge() {
        let dir = scratch("resume-half");
        write_env(&dir, ENV);
        let first = built(
            &dir,
            &request(&["MARULA_HTTP_PORT=8090"], None),
            plan::VolumeState::Absent,
        )
        .expect("plan");
        // The env was written, then the process stopped before the record.
        for step in &first.steps {
            if let StepKind::WriteFile { path, contents } = &step.kind {
                if path.ends_with("marula.env") {
                    std::fs::write(path, contents).expect("env write");
                }
            }
        }
        // A rerun plans against the new env but the old record.
        let second = built(&dir, &request(&[], None), plan::VolumeState::Absent).expect("plan");
        std::fs::write(pending_marker(&dir), "pending\n").expect("marker");
        let mut outcome = Outcome::default();
        let error = resume_verification(
            &target(&dir),
            &second,
            &crate::deploy::descriptor(),
            &mut outcome,
        )
        .expect_err("the record does not describe the env");
        assert!(
            matches!(error, ReconfigureError::NeedsPerson(_)),
            "{error:?}"
        );
        assert!(error.to_string().contains("marula install"), "{error}");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_port_comment_is_not_a_mapping_and_a_hyphen_default_is() {
        let commented = "# ports: ['${MARULA_HTTP_PORT:-8080}:8080']\nservices:\n  core-api:\n    ports: ['8080:8080']\n";
        assert!(
            !compose_maps_port(commented, "core-api", "MARULA_HTTP_PORT", "8080"),
            "a quoted comment is not a mapping"
        );
        let hyphen = "services:\n  core-api:\n    ports: ['${MARULA_HTTP_PORT-8080}:8080']\n";
        assert!(compose_maps_port(
            hyphen,
            "core-api",
            "MARULA_HTTP_PORT",
            "8080"
        ));
    }

    #[test]
    fn a_public_url_is_read_from_the_api_service_not_anywhere_in_the_file() {
        let dir = scratch("api-env");
        installed(&dir);
        let only_web = "services:\n  core-api:\n    ports: ['${MARULA_HTTP_PORT:-8080}:8080']\n  web:\n    ports: ['${MARULA_WEB_PORT:-3000}:3000']\n    environment:\n      PUBLIC_BASE_URL: ${PUBLIC_BASE_URL}\n      WEB_BASE_URL: ${WEB_BASE_URL}\n";
        std::fs::write(dir.join("docker-compose.yml"), only_web).expect("compose");
        let error = built(
            &dir,
            &request(&["PUBLIC_BASE_URL=https://marula.example"], None),
            plan::VolumeState::Absent,
        )
        .expect_err("the API would not receive it");
        assert!(
            error.to_string().contains("does not pass PUBLIC_BASE_URL"),
            "{error}"
        );

        let api_env = "services:\n  core-api:\n    ports: ['${MARULA_HTTP_PORT:-8080}:8080']\n    environment:\n      - PUBLIC_BASE_URL=${PUBLIC_BASE_URL}\n      - WEB_BASE_URL=${WEB_BASE_URL}\n  web:\n    ports: ['${MARULA_WEB_PORT:-3000}:3000']\n";
        std::fs::write(dir.join("docker-compose.yml"), api_env).expect("compose");
        built(
            &dir,
            &request(&["PUBLIC_BASE_URL=https://marula.example"], None),
            plan::VolumeState::Absent,
        )
        .expect("the interpolated list assignment is a mapping");

        let literal = "services:\n  core-api:\n    ports: ['${MARULA_HTTP_PORT:-8080}:8080']\n    environment:\n      - PUBLIC_BASE_URL=https://fixed.example\n  web:\n    ports: ['${MARULA_WEB_PORT:-3000}:3000']\n";
        std::fs::write(dir.join("docker-compose.yml"), literal).expect("compose");
        let error = built(
            &dir,
            &request(&["PUBLIC_BASE_URL=https://marula.example"], None),
            plan::VolumeState::Absent,
        )
        .expect_err("a fixed literal does not read the value");
        assert!(
            error.to_string().contains("does not pass PUBLIC_BASE_URL"),
            "{error}"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_registry_install_that_does_not_own_its_pin_file_is_refused() {
        let dir = scratch("images-unowned");
        installed(&dir);
        let mut signed = record(&dir);
        signed.profile = "all-in-one".to_string();
        signed.images = ImageSource::Registry;
        signed.image_base = Some("ghcr.io/marulahq/marula".to_string());
        signed.image_digests = BTreeMap::from([
            ("core-api".to_string(), "sha256:aa".to_string()),
            ("web".to_string(), "sha256:bb".to_string()),
        ]);
        let text = std::fs::read_to_string(dir.join("marula.env")).expect("env");
        let raw = doctor::parse_env_file(&text);
        let before = expanded(&raw);
        let snapshot = Snapshot {
            raw,
            before,
            env_hash: record::sha256_hex(text.as_bytes()),
            record_hash: std::fs::read(dir.join(record::FILE_NAME))
                .map(|bytes| record::sha256_hex(&bytes))
                .unwrap_or_default(),
        };
        let shape = Request {
            profile: Some("split".to_string()),
            allow_unfit: true,
            ..Request::default()
        };
        let error = plan(
            &target(&dir),
            &signed,
            &shape,
            &snapshot,
            plan::VolumeState::Absent,
        )
        .expect_err("the record does not own the pin file");
        assert!(error.to_string().contains("marula.images.yml"), "{error}");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_failed_verification_keeps_the_marker_until_a_later_run_checks_the_stack() {
        let dir = scratch("pending-keep");
        std::fs::write(pending_marker(&dir), "pending\n").expect("marker");
        let mut outcome = Outcome::default();
        let result = settle_verification(
            &dir,
            &mut outcome,
            Ok(Diagnosis {
                checks: Vec::new(),
                verdict: Some("the new shape is not running".to_string()),
            }),
            false,
        );
        assert!(matches!(result, Err(ReconfigureError::NeedsPerson(_))));
        assert!(
            pending_marker(&dir).exists(),
            "verification did not succeed, so the run stays incomplete"
        );

        let result = settle_verification(
            &dir,
            &mut outcome,
            Ok(Diagnosis {
                checks: Vec::new(),
                verdict: None,
            }),
            false,
        );
        result.expect("a clean stack settles the run");
        assert!(
            !pending_marker(&dir).exists(),
            "a verified stack clears the marker"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_marker_that_names_a_switch_is_not_passed_to_compose() {
        let dir = scratch("marker-switch");
        std::fs::write(
            pending_marker(&dir),
            "state=incomplete\nservices=--profile\n",
        )
        .expect("marker");
        let error = pending_state(&dir).expect_err("a switch is not a service name");
        assert!(
            matches!(error, ReconfigureError::NeedsPerson(_)),
            "{error:?}"
        );
        assert!(error.to_string().contains("--profile"), "{error}");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_verification_that_could_not_run_is_resumed_by_the_next_apply() {
        let dir = scratch("pending-apply");
        write_env(&dir, ENV);
        let plan = built(
            &dir,
            &request(&["MARULA_HTTP_PORT=8090"], None),
            plan::VolumeState::Absent,
        )
        .expect("plan");
        let mut outcome = Outcome::default();
        let error = apply_with(
            &plan,
            |install_plan| {
                for step in &install_plan.steps {
                    if let StepKind::WriteFile { path, contents } = &step.kind {
                        if let Some(parent) = path.parent() {
                            std::fs::create_dir_all(parent).expect("parent");
                        }
                        std::fs::write(path, contents).expect("write");
                    }
                }
                Applied {
                    done: Vec::new(),
                    failed: None,
                    manual: Vec::new(),
                }
            },
            |_| plan::VolumeState::Absent,
            |_| {
                Err(ReconfigureError::NeedsPerson(
                    "reading the stack back failed".to_string(),
                ))
            },
            &mut outcome,
        )
        .expect_err("a probe that cannot answer is not a pass");
        assert!(
            matches!(error, ReconfigureError::NeedsPerson(_)),
            "{error:?}"
        );
        // The record is not published before verification: repair and every
        // other reader still see the install that exists.
        let published = std::fs::read_to_string(dir.join(record::FILE_NAME)).expect("record");
        assert!(
            published.contains(&plan.env_hash),
            "install.json still describes the env from before this run"
        );
        assert!(
            !published.contains(
                plan.record
                    .files
                    .get("marula.env")
                    .expect("the new env hash")
            ),
            "the new record is not visible before the doctor passes"
        );
        assert!(
            candidate_record(&dir).exists(),
            "the candidate waits beside the marker for verification"
        );
        assert!(
            pending_marker(&dir).exists(),
            "the next apply must resume verification"
        );
        let state = pending_state(&dir).expect("the marker");
        assert!(
            state.exists && !state.stopped_at_service,
            "a run that only failed to verify is not a failed container step: {state:?}"
        );

        // The next apply has nothing to write, so it must check the stack rather
        // than exit zero: that is the marker's whole purpose.
        let settled = built(&dir, &request(&[], None), plan::VolumeState::Absent).expect("plan");
        assert!(
            !settled.has_work(),
            "the values are already written: {:?}",
            settled.diff
        );
        let mut outcome = Outcome::default();
        settle_verification(
            &dir,
            &mut outcome,
            Ok(Diagnosis {
                checks: Vec::new(),
                verdict: None,
            }),
            true,
        )
        .expect("the resumed check passes");
        assert!(!pending_marker(&dir).exists());
        assert!(
            !candidate_record(&dir).exists(),
            "the candidate is published"
        );
        let published = std::fs::read_to_string(dir.join(record::FILE_NAME)).expect("record");
        assert!(
            published.contains(
                plan.record
                    .files
                    .get("marula.env")
                    .expect("the new env hash")
            ),
            "the record is published only after the stack verifies"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_verification_only_failure_publishes_the_record_after_the_doctor_passes() {
        let dir = scratch("publish-after-doctor");
        write_env(&dir, ENV);
        let plan = built(
            &dir,
            &request(&["MARULA_HTTP_PORT=8090"], None),
            plan::VolumeState::Absent,
        )
        .expect("plan");
        let executed = install_plan_of(&plan);
        assert!(
            plan.steps.last().is_some_and(is_record_step),
            "the preview names the record write last"
        );
        assert!(
            executed.steps.iter().all(|step| !is_record_step(step)),
            "the executed steps stop before the record"
        );
        assert!(
            record_write(&plan).is_some(),
            "the apply publishes the record from the plan's own bytes"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn an_old_marker_without_services_refuses_with_the_real_recovery() {
        let dir = scratch("incomplete-retry");
        write_env(&dir, ENV);
        let plan = built(
            &dir,
            &request(&["MARULA_HTTP_PORT=8090"], None),
            plan::VolumeState::Absent,
        )
        .expect("plan");
        // A marker written before this build recorded the failed step's
        // services names none.
        std::fs::write(pending_marker(&dir), "state=incomplete\nallow_unfit=0\n").expect("marker");
        let pending = pending_state(&dir).expect("marker");
        assert!(pending.services.is_empty(), "{pending:?}");
        let compose = target(&dir);
        let mut outcome = Outcome::default();
        let error = resume_verification(&compose, &plan, &compose.descriptor, &mut outcome)
            .expect_err("no service can be proved, so the marker is not settled");
        assert!(
            matches!(error, ReconfigureError::NeedsPerson(_)),
            "{error:?}"
        );
        let message = error.to_string();
        assert!(message.contains("does not name the services"), "{message}");
        assert!(
            message.contains("marula install --dir") && message.contains("--apply"),
            "the recovery is the install convergence, not a no-op reconfigure: {message}"
        );
        assert!(
            pending_marker(&dir).exists(),
            "the marker survives the refusal"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_no_work_resume_recreates_the_named_services_and_clears_the_marker() {
        let dir = scratch("incomplete-recover");
        write_env(&dir, ENV);
        // The failed run restored this file before it exited; the next apply has
        // nothing to write and must reconcile the containers the start touched.
        let plan = built(
            &dir,
            &request(&["MARULA_HTTP_PORT=8090"], None),
            plan::VolumeState::Absent,
        )
        .expect("plan");
        std::fs::write(
            pending_marker(&dir),
            "state=incomplete\nallow_unfit=0\nservices=core-api,worker\n",
        )
        .expect("marker");
        let compose = target(&dir);
        let ran = std::cell::RefCell::new(Vec::new());
        let mut outcome = Outcome::default();
        resume_verification_with(
            &compose,
            &plan,
            &compose.descriptor,
            |recreate| {
                ran.borrow_mut()
                    .extend(recreate.steps.iter().map(Step::headline));
                Applied {
                    done: Vec::new(),
                    failed: None,
                    manual: Vec::new(),
                }
            },
            |_, _| {
                Ok(Diagnosis {
                    checks: Vec::new(),
                    verdict: None,
                })
            },
            &mut outcome,
        )
        .expect("the reconciliation and the doctor pass");
        let ran = ran.into_inner();
        assert_eq!(ran.len(), 1, "{ran:?}");
        assert!(
            ran[0].contains("up -d --force-recreate --wait core-api worker"),
            "the failed step's services are recreated from the current values: {}",
            ran[0]
        );
        assert!(
            !pending_marker(&dir).exists(),
            "a reconciled and verified stack clears the marker"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_pooled_rotation_restarts_the_pooler_before_the_start() {
        let dir = scratch("pooled-rotation");
        let text = installed(&dir);
        write_env(
            &dir,
            &format!(
                "{text}MARULA_APP_DATABASE_URL=postgres://marula_app:apppassword@pgbouncer:6432/marula\n\
                 MARULA_WORKER_APP_DATABASE_URL=postgres://marula:ownerpassword@pgbouncer:6432/marula\n"
            ),
        );
        // The marker is a record-owned file on a pooled install, and it states
        // what the running pooler loaded.
        let old_fingerprint = super::super::compose::pooler_fingerprint(&expanded(
            &doctor::parse_env_file(&std::fs::read_to_string(dir.join("marula.env")).expect("env")),
        ))
        .expect("both passwords");
        std::fs::write(dir.join(super::super::POOLER_MARKER), &old_fingerprint).expect("marker");
        std::fs::write(
            dir.join(record::FILE_NAME),
            record(&dir).to_json().expect("record"),
        )
        .expect("record");

        let plan = built(
            &dir,
            &request(&["MARULA_APP_PASSWORD=newapppassword"], None),
            plan::VolumeState::Absent,
        )
        .expect("plan");
        let position = |needle: &str| {
            plan.steps
                .iter()
                .position(|step| step.headline().contains(needle))
        };
        let render = position("pooler-auth").expect("the auth file is rendered");
        let restart = position("restart pgbouncer").expect("the pooler is restarted");
        let up = position(" up -d --wait").expect("the start");
        assert!(
            render < restart && restart < up,
            "render, restart, then wait on pooled clients: {render}, {restart}, {up}"
        );
        assert!(
            position("marula.pooler-auth").is_some_and(|marker| marker > restart),
            "the marker is written after the restart that loads the credentials"
        );
        assert!(
            !plan
                .saved
                .iter()
                .any(|name| name == super::super::POOLER_MARKER),
            "the marker is not put back on a rollback: the pooler keeps what it loaded"
        );
        let new_fingerprint =
            super::super::compose::pooler_fingerprint(&after_of(&plan)).expect("both passwords");
        assert_eq!(
            plan.record.files.get(super::super::POOLER_MARKER),
            Some(&record::sha256_hex(new_fingerprint.as_bytes())),
            "the candidate record hashes the marker this plan writes"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_direct_or_unchanged_install_does_not_touch_the_pooler() {
        // Direct split: a rotation has no pooler to reload.
        let direct = scratch("direct-rotation");
        installed(&direct);
        let plan = built(
            &direct,
            &request(&["MARULA_APP_PASSWORD=newapppassword"], None),
            plan::VolumeState::Absent,
        )
        .expect("plan");
        assert!(
            !plan
                .steps
                .iter()
                .any(|step| step.source == super::super::compose::POOLER_ROTATION_SOURCE),
            "a direct install has no pooler to reload: {:?}",
            plan.steps.iter().map(Step::headline).collect::<Vec<_>>()
        );

        // Pooled with no credential change: the normal path.
        let pooled = scratch("pooled-unchanged");
        let text = installed(&pooled);
        write_env(
            &pooled,
            &format!(
                "{text}MARULA_APP_DATABASE_URL=postgres://marula_app:apppassword@pgbouncer:6432/marula\n\
                 MARULA_WORKER_APP_DATABASE_URL=postgres://marula:ownerpassword@pgbouncer:6432/marula\n"
            ),
        );
        let plan = built(
            &pooled,
            &request(&["MARULA_HTTP_PORT=8090"], None),
            plan::VolumeState::Absent,
        )
        .expect("plan");
        assert!(
            !plan
                .steps
                .iter()
                .any(|step| step.source == super::super::compose::POOLER_ROTATION_SOURCE),
            "an unrelated change does not reload the pooler: {:?}",
            plan.steps.iter().map(Step::headline).collect::<Vec<_>>()
        );
        let _ = std::fs::remove_dir_all(&direct);
        let _ = std::fs::remove_dir_all(&pooled);
    }

    #[test]
    fn a_pooled_recovery_renders_the_auth_file_before_recreating_the_pooler() {
        let dir = scratch("pooled-recover");
        let text = installed(&dir);
        write_env(
            &dir,
            &format!(
                "{text}MARULA_APP_DATABASE_URL=postgres://marula_app:apppassword@pgbouncer:6432/marula\n\
                 MARULA_WORKER_APP_DATABASE_URL=postgres://marula:ownerpassword@pgbouncer:6432/marula\n"
            ),
        );
        let plan = built(
            &dir,
            &request(&["MARULA_HTTP_PORT=8090"], None),
            plan::VolumeState::Absent,
        )
        .expect("plan");
        std::fs::write(
            pending_marker(&dir),
            "state=incomplete\nallow_unfit=0\nservices=core-api,pgbouncer\n",
        )
        .expect("marker");
        let compose = target(&dir);
        let ran = std::cell::RefCell::new(Vec::new());
        let mut outcome = Outcome::default();
        resume_verification_with(
            &compose,
            &plan,
            &compose.descriptor,
            |recreate| {
                ran.borrow_mut()
                    .extend(recreate.steps.iter().map(Step::headline));
                Applied {
                    done: Vec::new(),
                    failed: None,
                    manual: Vec::new(),
                }
            },
            |_, _| {
                Ok(Diagnosis {
                    checks: Vec::new(),
                    verdict: None,
                })
            },
            &mut outcome,
        )
        .expect("the reconciliation and the doctor pass");
        let ran = ran.into_inner();
        assert_eq!(ran.len(), 2, "{ran:?}");
        assert!(
            ran[0].contains("pooler-auth"),
            "the auth file is rendered from the values on disk first: {}",
            ran[0]
        );
        assert!(
            ran[1].contains("--force-recreate") && ran[1].contains("pgbouncer"),
            "the pooler is recreated after the render: {}",
            ran[1]
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_failed_reconciliation_keeps_the_marker() {
        let dir = scratch("incomplete-recover-fail");
        write_env(&dir, ENV);
        let plan = built(
            &dir,
            &request(&["MARULA_HTTP_PORT=8090"], None),
            plan::VolumeState::Absent,
        )
        .expect("plan");
        std::fs::write(
            pending_marker(&dir),
            "state=incomplete\nallow_unfit=0\nservices=core-api\n",
        )
        .expect("marker");
        let compose = target(&dir);
        let mut outcome = Outcome::default();
        let error = resume_verification_with(
            &compose,
            &plan,
            &compose.descriptor,
            |_| Applied {
                done: Vec::new(),
                failed: Some("docker compose up exited 1: unhealthy".to_string()),
                manual: Vec::new(),
            },
            |_, _| panic!("a failed reconciliation never reaches the doctor"),
            &mut outcome,
        )
        .expect_err("the recovery start failed");
        assert!(
            matches!(error, ReconfigureError::NeedsPerson(_)),
            "{error:?}"
        );
        assert!(error.to_string().contains("core-api"), "{error}");
        assert!(
            pending_marker(&dir).exists(),
            "a failed reconciliation keeps the state for a person"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn an_install_apply_clears_the_marker_only_when_the_record_matches_the_file() {
        let dir = scratch("install-settles");
        write_env(&dir, ENV);
        std::fs::write(pending_marker(&dir), "state=incomplete\n").expect("marker");
        std::fs::write(candidate_record(&dir), "{}").expect("candidate");
        settle_after_install(&dir);
        assert!(
            !pending_marker(&dir).exists(),
            "the install wrote the record those files hash, so the marker is settled"
        );
        assert!(
            !candidate_record(&dir).exists(),
            "a candidate the install's record replaced is stale"
        );

        // A file the record does not name is not convergence, so the marker
        // stays for reconfigure to report.
        let edited = format!("{ENV}# edited\n");
        std::fs::write(dir.join("marula.env"), edited).expect("edit");
        std::fs::write(pending_marker(&dir), "state=incomplete\n").expect("marker");
        settle_after_install(&dir);
        assert!(
            pending_marker(&dir).exists(),
            "a record that does not match the file is not convergence"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_marker_that_cannot_be_removed_is_not_reported_as_verified() {
        let dir = scratch("marker-stuck");
        // A directory at the marker's path cannot be removed by `remove_file`,
        // which is how a read-only or replaced directory behaves.
        std::fs::create_dir(pending_marker(&dir)).expect("a marker path that will not unlink");
        let mut outcome = Outcome::default();
        let error = settle_verification(
            &dir,
            &mut outcome,
            Ok(Diagnosis {
                checks: Vec::new(),
                verdict: None,
            }),
            false,
        )
        .expect_err("a verified stack with a marker left behind is not a pass");
        assert!(
            matches!(error, ReconfigureError::NeedsPerson(_)),
            "{error:?}"
        );
        assert!(
            error.to_string().contains("could not be removed"),
            "{error}"
        );
        assert!(
            pending_marker(&dir).exists(),
            "the marker the message names is the one that survived"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_marker_another_run_removed_is_already_settled() {
        let dir = scratch("marker-gone");
        let mut outcome = Outcome::default();
        settle_verification(
            &dir,
            &mut outcome,
            Ok(Diagnosis {
                checks: Vec::new(),
                verdict: None,
            }),
            false,
        )
        .expect("a missing marker is success");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_no_change_apply_with_a_marker_verifies_instead_of_exiting_zero() {
        let dir = std::fs::canonicalize(scratch("no-change-pending")).expect("canonical scratch");
        let text = installed(&dir);
        // The record still names the file before this edit, so the resumed
        // check refuses before it reaches Docker. That refusal is the proof the
        // run took the verification branch rather than "nothing to change".
        std::fs::write(dir.join("marula.env"), format!("{text}# edited\n")).expect("edit");
        std::fs::write(pending_marker(&dir), "state=verifying\nallow_unfit=0\n").expect("marker");
        let code = run(
            &dir,
            &Request {
                apply: true,
                ..Request::default()
            },
        );
        assert_eq!(code, 3, "a pending check is not 'nothing to change'");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_waived_shortfall_is_named_in_the_plan_note() {
        let missing = vec!["40 GB free disk (has 35)".to_string()];
        let note = waived_note("split", &missing);
        assert!(note.contains("needs more machine"), "{note}");
        assert!(note.contains("40 GB free disk (has 35)"), "{note}");
        assert!(note.contains("waived"), "{note}");
    }

    #[test]
    fn an_overlay_that_replaces_a_url_refuses_its_override() {
        let dir = scratch("overlay-url");
        installed(&dir);
        let all_in_one = Request {
            profile: Some("all-in-one".to_string()),
            allow_unfit: true,
            sets: vec![
                "MARULA_APP_DATABASE_URL=postgres://marula_app:apppassword@elsewhere:5432/marula"
                    .to_string(),
            ],
            ..Request::default()
        };
        let error = built(&dir, &all_in_one, plan::VolumeState::Absent)
            .expect_err("the all-in-one overlay writes the API URL itself");
        assert!(
            error.to_string().contains("MARULA_APP_DATABASE_URL"),
            "{error}"
        );
        assert!(error.to_string().contains("never reads"), "{error}");

        let demo = Request {
            profile: Some(plan::DEMO_PROFILE.to_string()),
            allow_unfit: true,
            sets: vec![
                "MARULA_WORKER_APP_DATABASE_URL=postgres://marula:ownerpassword@elsewhere:5432/marula"
                    .to_string(),
            ],
            ..Request::default()
        };
        let error = built(&dir, &demo, plan::VolumeState::Absent)
            .expect_err("the demo overlay writes the worker URL itself");
        assert!(
            error.to_string().contains("MARULA_WORKER_APP_DATABASE_URL"),
            "{error}"
        );

        // The split shape reads both levers, so a plan there keeps working.
        built(
            &dir,
            &request(
                &["MARULA_APP_DATABASE_URL=postgres://marula_app:apppassword@postgres:5432/marula"],
                None,
            ),
            plan::VolumeState::Absent,
        )
        .expect("split reads the app URL");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_pooled_split_change_back_to_direct_postgres_retires_the_pooler() {
        let dir = scratch("retire-pooler");
        let text = installed(&dir);
        write_env(
            &dir,
            &format!(
                "{text}MARULA_APP_DATABASE_URL=postgres://marula_app:apppassword@pgbouncer:6432/marula\n\
                 MARULA_WORKER_APP_DATABASE_URL=postgres://marula:ownerpassword@pgbouncer:6432/marula\n"
            ),
        );
        let plan = built(
            &dir,
            &request(
                &[
                    "MARULA_APP_DATABASE_URL=postgres://marula_app:apppassword@postgres:5432/marula",
                    "MARULA_WORKER_APP_DATABASE_URL=postgres://marula:ownerpassword@postgres:5432/marula",
                ],
                None,
            ),
            plan::VolumeState::Absent,
        )
        .expect("plan");
        assert_eq!(plan.from_profile, "split", "the shape does not change");
        assert!(
            plan.services.removed.contains(&"pgbouncer".to_string()),
            "the pooler is no longer in the new service set: {:?}",
            plan.services
        );
        assert!(
            plan.steps.iter().any(|step| {
                step.headline().contains("rm --stop --force")
                    && step.headline().contains("pgbouncer")
            }),
            "retirement is scheduled from the service lists, not the profile name: {:?}",
            plan.steps.iter().map(Step::headline).collect::<Vec<_>>()
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_mixed_port_and_origin_change_reports_both_effects() {
        let dir = scratch("mixed-effects");
        installed(&dir);
        let plan = built(
            &dir,
            &request(
                &["MARULA_WEB_PORT=3001", "CORS_ORIGIN=http://localhost:3001"],
                None,
            ),
            plan::VolumeState::Absent,
        )
        .expect("plan");
        assert_eq!(
            plan.services.recreate,
            vec!["web".to_string()],
            "the port change recreates the web container: {:?}",
            plan.services
        );
        assert!(
            plan.services.restart.contains(&"core-api".to_string()),
            "the origin change restarts the API: {:?}",
            plan.services
        );
        assert!(
            !plan.services.restart.contains(&"web".to_string()),
            "a service already listed under recreate is not also restarted: {:?}",
            plan.services
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_lever_the_selected_overlay_hard_codes_is_refused() {
        let dir = scratch("overlay-pinned");
        installed(&dir);
        let all_in_one = Request {
            profile: Some("all-in-one".to_string()),
            allow_unfit: true,
            sets: vec!["QUEUE_IDLE_MS=250".to_string()],
            ..Request::default()
        };
        let error = built(&dir, &all_in_one, plan::VolumeState::Absent)
            .expect_err("the all-in-one overlay pins the cadence");
        assert!(error.to_string().contains("QUEUE_IDLE_MS"), "{error}");
        assert!(error.to_string().contains("hard-coded"), "{error}");

        let demo = Request {
            profile: Some("demo".to_string()),
            allow_unfit: true,
            sets: vec!["CORS_ORIGIN=http://localhost:3001".to_string()],
            ..Request::default()
        };
        let error = built(&dir, &demo, plan::VolumeState::Absent)
            .expect_err("the demo overlay pins the origin");
        assert!(error.to_string().contains("CORS_ORIGIN"), "{error}");
        let _ = std::fs::remove_dir_all(&dir);
    }

    fn registry_record(dir: &Path, profile: &str) -> InstallRecord {
        let mut signed = record(dir);
        signed.profile = profile.to_string();
        signed.images = ImageSource::Registry;
        signed.image_base = Some("ghcr.io/marulahq/marula".to_string());
        signed.image_digests = BTreeMap::from([
            ("core-api".to_string(), "sha256:aa".to_string()),
            ("worker".to_string(), "sha256:bb".to_string()),
            ("web".to_string(), "sha256:cc".to_string()),
            ("migrate".to_string(), "sha256:dd".to_string()),
        ]);
        signed
    }

    fn plan_with_record(
        dir: &Path,
        signed: &InstallRecord,
        request: &Request,
    ) -> Result<ReconfigurePlan, ReconfigureError> {
        let text = std::fs::read_to_string(dir.join("marula.env")).expect("env");
        let raw = doctor::parse_env_file(&text);
        let before = expanded(&raw);
        let snapshot = Snapshot {
            raw,
            before,
            env_hash: record::sha256_hex(text.as_bytes()),
            record_hash: std::fs::read(dir.join(record::FILE_NAME))
                .map(|bytes| record::sha256_hex(&bytes))
                .unwrap_or_default(),
        };
        plan(
            &target(dir),
            signed,
            request,
            &snapshot,
            plan::VolumeState::Absent,
        )
    }

    #[test]
    fn a_registry_install_cannot_move_to_the_demo_shape() {
        let dir = scratch("registry-demo");
        installed(&dir);
        let mut signed = registry_record(&dir, "split");
        signed.files.insert(
            "marula.images.yml".to_string(),
            record::sha256_hex(b"pinned\n"),
        );
        std::fs::write(dir.join("marula.images.yml"), "pinned\n").expect("pin file");
        let demo = Request {
            profile: Some("demo".to_string()),
            allow_unfit: true,
            ..Request::default()
        };
        let error = plan_with_record(&dir, &signed, &demo)
            .expect_err("a release archive cannot build demo-seed");
        assert!(error.to_string().contains("demo"), "{error}");
        assert!(error.to_string().contains("source"), "{error}");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_registry_value_change_requires_the_pin_file_it_does_not_rewrite() {
        let dir = scratch("registry-pin");
        installed(&dir);
        let mut signed = registry_record(&dir, "split");
        signed.files.insert(
            "marula.images.yml".to_string(),
            record::sha256_hex(b"pinned\n"),
        );
        let value_only = request(&["MARULA_HTTP_PORT=8090"], None);
        let error = plan_with_record(&dir, &signed, &value_only)
            .expect_err("a missing pin file would start a build");
        assert!(error.to_string().contains("marula.images.yml"), "{error}");
        assert!(error.to_string().contains("signed"), "{error}");

        std::fs::write(dir.join("marula.images.yml"), "pinned\n").expect("pin file");
        let plan =
            plan_with_record(&dir, &signed, &value_only).expect("the recorded pin file plans");
        let up = plan
            .steps
            .iter()
            .find(|step| step.headline().contains(" up "))
            .expect("the start");
        assert!(
            up.headline().contains("marula.images.yml"),
            "a matching pin file is passed to the start: {}",
            up.headline()
        );

        std::fs::write(dir.join("marula.images.yml"), "drifted\n").expect("drifted pin file");
        let error = plan_with_record(&dir, &signed, &value_only)
            .expect_err("a drifted pin file would start a build");
        assert!(error.to_string().contains("marula.images.yml"), "{error}");

        // A plan that relies on the pin file holds it in the apply's check too:
        // an edit after the plan is refused rather than started from.
        std::fs::write(dir.join("marula.images.yml"), "pinned\n").expect("pin file");
        let plan = plan_with_record(&dir, &signed, &value_only).expect("plan");
        assert!(
            plan.overlays.contains_key("marula.images.yml"),
            "the relied-on pin file is checked at apply time: {:?}",
            plan.overlays
        );
        std::fs::write(dir.join("marula.images.yml"), "edited\n").expect("edit");
        let mut outcome = Outcome::default();
        let error = apply(
            &target(&dir),
            &plan,
            |_| Applied {
                done: Vec::new(),
                failed: None,
                manual: Vec::new(),
            },
            &mut outcome,
        )
        .expect_err("an edited pin file is refused");
        assert!(matches!(error, ReconfigureError::Refused(_)), "{error:?}");
        assert!(error.to_string().contains("marula.images.yml"), "{error}");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn an_overlay_hash_is_taken_from_the_bytes_the_plan_compared() {
        let dir = scratch("overlay-hash");
        installed(&dir);
        std::fs::write(dir.join("marula.restart.yml"), "services: {}\n").expect("restart override");
        let before = record::sha256_hex(
            &std::fs::read(dir.join("marula.restart.yml")).expect("the restart override"),
        );
        let shape = Request {
            profile: Some("all-in-one".to_string()),
            allow_unfit: true,
            ..Request::default()
        };
        let plan = built(&dir, &shape, plan::VolumeState::Absent).expect("plan");
        assert_eq!(
            plan.overlays.get("marula.restart.yml"),
            Some(&Some(before)),
            "the expected hash is the compared bytes, not a second read"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn the_rerun_command_quotes_a_directory_with_a_space() {
        let root = scratch("rerun-space");
        let dir = root.join("Marula Production");
        std::fs::create_dir_all(&dir).expect("space dir");
        installed(&dir);
        let plan = built(
            &dir,
            &request(&["MARULA_HTTP_PORT=8090"], None),
            plan::VolumeState::Absent,
        )
        .expect("plan");
        let command = rerun(
            &crate::deploy::descriptor(),
            &request(&["MARULA_HTTP_PORT=8090"], None),
            &plan,
            &Credentials {
                values: Vec::new(),
                short: Vec::new(),
                short_url: Vec::new(),
            },
        );
        assert!(
            command.contains(&format!("--dir '{}'", dir.display())),
            "the directory is one argument: {command}"
        );
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn a_recovery_command_quotes_a_directory_with_a_space() {
        let root = scratch("recovery-space");
        let dir = root.join("Marula Production");
        std::fs::create_dir_all(&dir).expect("space dir");
        write_env(&dir, ENV);
        let plan = built(
            &dir,
            &request(&["MARULA_HTTP_PORT=8090"], None),
            plan::VolumeState::Absent,
        )
        .expect("plan");
        let mut outcome = Outcome::default();
        let error = apply(
            &target(&dir),
            &plan,
            |install_plan| fail_at_start(install_plan, "docker compose up exited 1: unhealthy"),
            &mut outcome,
        )
        .expect_err("the start failed");
        assert!(
            error
                .to_string()
                .contains(&format!("--dir '{}'", dir.display())),
            "{error}"
        );
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn a_port_lever_in_a_label_is_not_a_published_mapping() {
        let label_only = "services:\n  core-api:\n    labels:\n      note: ${MARULA_HTTP_PORT:-8080}:8080\n    ports: ['8080:8080']\n";
        assert!(
            !compose_maps_port(label_only, "core-api", "MARULA_HTTP_PORT", "8080"),
            "a label that quotes the interpolation is not a publish"
        );
        let mapping =
            "services:\n  core-api:\n    ports:\n      - ${MARULA_HTTP_PORT:-8080}:8080\n";
        assert!(compose_maps_port(
            mapping,
            "core-api",
            "MARULA_HTTP_PORT",
            "8080"
        ));
        let other_service = "services:\n  web:\n    ports:\n      - ${MARULA_HTTP_PORT:-8080}:8080\n  core-api:\n    ports:\n      - '8080:8080'\n";
        assert!(
            !compose_maps_port(other_service, "core-api", "MARULA_HTTP_PORT", "8080"),
            "another service's mapping is not the intended service's"
        );
    }

    #[test]
    fn a_url_mapping_that_substitutes_a_fixed_alternative_is_refused() {
        let dir = scratch("url-alternative");
        installed(&dir);
        let alternative = "services:\n  core-api:\n    ports: ['${MARULA_HTTP_PORT:-8080}:8080']\n    environment:\n      PUBLIC_BASE_URL: ${PUBLIC_BASE_URL:+https://fixed.example}\n      WEB_BASE_URL: ${WEB_BASE_URL}\n  web:\n    ports: ['${MARULA_WEB_PORT:-3000}:3000']\n";
        std::fs::write(dir.join("docker-compose.yml"), alternative).expect("compose");
        let error = built(
            &dir,
            &request(&["PUBLIC_BASE_URL=https://marula.example"], None),
            plan::VolumeState::Absent,
        )
        .expect_err("the container would receive the fixed alternative");
        assert!(
            error.to_string().contains("does not pass PUBLIC_BASE_URL"),
            "{error}"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_failure_message_cannot_echo_a_written_credential() {
        let dir = scratch("failure-redaction");
        write_env(&dir, ENV);
        let plan = built(
            &dir,
            &request(&["MARULA_APP_PASSWORD=newapppassword"], None),
            plan::VolumeState::Absent,
        )
        .expect("plan");
        let mut outcome = Outcome::default();
        let error = apply(
            &target(&dir),
            &plan,
            |install_plan| {
                let mut done = Vec::new();
                if let Some(Step {
                    kind: StepKind::WriteFile { path, contents },
                    ..
                }) = install_plan.steps.first()
                {
                    std::fs::write(path, contents).expect("write");
                    done.push(format!("wrote {}", path.display()));
                }
                Applied {
                    done,
                    failed: Some(
                        "docker compose up exited 1: dial postgres://marula_app:newapppassword@postgres failed"
                            .to_string(),
                    ),
                    manual: Vec::new(),
                }
            },
            &mut outcome,
        )
        .expect_err("the start failed");
        assert!(
            !error.to_string().contains("newapppassword"),
            "a failure's stderr is redacted like the diff: {error}"
        );

        // A URL's independent userinfo password is not a named secret, so it is
        // collected for the same redaction.
        let userinfo = built(
            &dir,
            &request(
                &["PUBLIC_BASE_URL=https://alice:independentpassword@marula.example"],
                None,
            ),
            plan::VolumeState::Absent,
        )
        .expect("plan");
        let mut outcome = Outcome::default();
        let error = apply(
            &target(&dir),
            &userinfo,
            |_| Applied {
                done: Vec::new(),
                failed: Some(
                    "docker compose up exited 1: https://alice:independentpassword@marula.example"
                        .to_string(),
                ),
                manual: Vec::new(),
            },
            &mut outcome,
        )
        .expect_err("the start failed");
        assert!(
            !error.to_string().contains("independentpassword"),
            "URL userinfo is redacted too: {error}"
        );

        // A credential too short to replace safely withholds the detail rather
        // than printing it.
        let short = built(
            &dir,
            &request(&["MARULA_APP_PASSWORD=abc"], None),
            plan::VolumeState::Absent,
        )
        .expect("plan");
        let mut outcome = Outcome::default();
        let error = apply(
            &target(&dir),
            &short,
            |_| Applied {
                done: Vec::new(),
                failed: Some("docker compose up exited 1: dial :abc@postgres failed".to_string()),
                manual: Vec::new(),
            },
            &mut outcome,
        )
        .expect_err("the start failed");
        assert!(error.to_string().contains("withheld"), "{error}");
        assert!(!error.to_string().contains("dial :abc"), "{error}");

        // A short password inside a URL's userinfo is not a named secret either.
        // It hides the row, and it must also withhold a failed step's output
        // rather than print it.
        let short_userinfo = built(
            &dir,
            &request(&["PUBLIC_BASE_URL=https://alice:abc@marula.example"], None),
            plan::VolumeState::Absent,
        )
        .expect("plan");
        assert!(
            short_userinfo.withhold_failure_detail,
            "a short userinfo password suppresses the failure detail"
        );
        let mut outcome = Outcome::default();
        let error = apply(
            &target(&dir),
            &short_userinfo,
            |_| Applied {
                done: Vec::new(),
                failed: Some(
                    "docker compose up exited 1: https://alice:abc@marula.example".to_string(),
                ),
                manual: Vec::new(),
            },
            &mut outcome,
        )
        .expect_err("the start failed");
        assert!(error.to_string().contains("withheld"), "{error}");
        assert!(!error.to_string().contains("alice:abc"), "{error}");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_url_with_independent_userinfo_credentials_is_masked() {
        let dir = scratch("userinfo");
        installed(&dir);
        let userinfo_value = "fixture-userinfo-value";
        let plan = built(
            &dir,
            &request(
                &[&format!(
                    "PUBLIC_BASE_URL=https://alice:{userinfo_value}@marula.example"
                )],
                None,
            ),
            plan::VolumeState::Absent,
        )
        .expect("plan");
        let row = plan
            .diff
            .changed
            .iter()
            .find(|row| row.name == "PUBLIC_BASE_URL")
            .expect("the URL row");
        let after = row.after.as_deref().unwrap_or_default();
        assert!(after.contains(plan::MASK), "{after}");
        assert!(!after.contains(userinfo_value), "{after}");
        let json = plan_json(&plan);
        assert!(!json.contains(userinfo_value), "{json}");
        let credentials = Credentials {
            values: Vec::new(),
            short: Vec::new(),
            short_url: Vec::new(),
        };
        let command = rerun(
            &crate::deploy::descriptor(),
            &request(
                &[&format!(
                    "PUBLIC_BASE_URL=https://alice:{userinfo_value}@marula.example"
                )],
                None,
            ),
            &plan,
            &credentials,
        );
        assert!(!command.contains(userinfo_value), "{command}");
        assert!(command.contains("--set 'PUBLIC_BASE_URL=…'"), "{command}");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn the_runtime_transport_spelling_is_accepted() {
        let dir = scratch("ses-spelling");
        installed(&dir);
        built(
            &dir,
            &request(&["EMAIL_TRANSPORT=SES"], None),
            plan::VolumeState::Absent,
        )
        .expect("the worker lowercases the transport before it matches");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_live_port_that_differs_from_the_recorded_value_is_a_shortfall() {
        let expected = vec![("core-api", 8080u16, 8080u16), ("web", 3000, 3000)];
        // A failed up recreated the API on the new port while the file names
        // the old one.
        let moved = BTreeMap::from([
            ("core-api".to_string(), vec![(8080, 8090)]),
            ("web".to_string(), vec![(3000, 3000)]),
        ]);
        let shortfalls = port_shortfalls(&expected, &moved);
        assert_eq!(shortfalls.len(), 1, "{shortfalls:?}");
        assert!(shortfalls[0].contains("core-api"), "{shortfalls:?}");
        assert!(shortfalls[0].contains("8090"), "{shortfalls:?}");

        // An unreclaimed publish matches.
        let matches = BTreeMap::from([
            ("core-api".to_string(), vec![(8080, 8080)]),
            ("web".to_string(), vec![(3000, 3000)]),
        ]);
        assert!(port_shortfalls(&expected, &matches).is_empty());

        // The edge overlay reclaims the base publishes, so nothing is published
        // and a normal verification has nothing to disagree with.
        assert!(port_shortfalls(&expected, &BTreeMap::new()).is_empty());
    }

    #[test]
    fn a_record_that_does_not_own_marula_env_is_refused() {
        let dir = scratch("env-unowned");
        installed(&dir);
        let mut unowned = record(&dir);
        unowned.files.remove("marula.env");
        let error = plan_with_record(&dir, &unowned, &request(&["MARULA_HTTP_PORT=8090"], None))
            .expect_err("the plan would overwrite a file the record does not own");
        assert!(
            error.to_string().contains("does not record marula.env"),
            "{error}"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_flag_conflict_renders_one_refusal_object() {
        let outcome = refusal_outcome("--apply executes the diff; --dry-run prints it. Pick one.");
        let object: serde_json::Value =
            serde_json::from_str(&outcome.json()).expect("one json object");
        assert_eq!(object["schema"], "marula.reconfigure/1");
        assert_eq!(object["error"]["kind"], "refused");
        assert!(object["error"]["message"]
            .as_str()
            .is_some_and(|message| message.contains("--dry-run")));
        assert_eq!(outcome.code(), 2);
    }

    #[test]
    fn no_install_exits_two_without_writing() {
        let dir = scratch("none");
        let code = run(&dir, &Request::default());
        assert_eq!(code, 2);
        assert!(!dir.join("install.json").exists());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_reconfigure_plan_saves_every_tls_file_it_rewrites() {
        let dir = scratch("tls-saved");
        installed(&dir);
        let plan = built(
            &dir,
            &request(&["MARULA_HTTP_PORT=8090"], None),
            plan::VolumeState::Absent,
        )
        .expect("plan");
        assert!(
            plan.saved
                .iter()
                .any(|name| name.ends_with("marula-tls-renew.sh")),
            "{:?}",
            plan.saved
        );
        assert!(
            plan.saved
                .iter()
                .any(|name| name.ends_with("schedule.json")),
            "{:?}",
            plan.saved
        );
        assert!(
            plan.saved.iter().any(|name| {
                let file = Path::new(name)
                    .file_name()
                    .and_then(|name| name.to_str())
                    .unwrap_or("");
                file.starts_with("marula-tls-renew-") && file.ends_with(".timer")
            }),
            "{:?}",
            plan.saved
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn save_and_restore_handle_a_renewal_file_outside_the_install_directory() {
        let dir = scratch("tls-external-restore");
        std::fs::write(dir.join("marula.env"), "MARULA_SECRET_KEY=old\n").expect("env");
        let external = std::env::temp_dir().join(format!(
            "marula-external-schedule-{}.json",
            uuid::Uuid::now_v7()
        ));
        std::fs::write(&external, "old schedule").expect("external schedule");
        let saved = vec!["marula.env".to_string(), external.display().to_string()];
        let (leaf, files) = save(&dir, &saved).expect("save");
        std::fs::write(dir.join("marula.env"), "MARULA_SECRET_KEY=new\n").expect("new env");
        std::fs::write(&external, "new schedule").expect("new external schedule");
        restore(&files, &leaf).expect("restore");
        assert_eq!(
            std::fs::read_to_string(dir.join("marula.env")).expect("env"),
            "MARULA_SECRET_KEY=old\n"
        );
        assert_eq!(
            std::fs::read_to_string(&external).expect("external schedule"),
            "old schedule"
        );
        let _ = std::fs::remove_file(&external);
        let _ = std::fs::remove_dir_all(&dir);
    }
}
