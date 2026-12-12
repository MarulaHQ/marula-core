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
pub fn run(dir: &Path, request: &Request) -> i32 {
    match execute(dir, request) {
        Ok(code) => code,
        Err(RepairError::Refused(message)) => {
            eprintln!("{message}");
            2
        }
        Err(RepairError::Failed(message)) => {
            eprintln!("{message}");
            1
        }
        Err(RepairError::NeedsPerson(message)) => {
            eprintln!("{message}");
            3
        }
        Err(RepairError::Plan(error)) => {
            eprintln!("{error}");
            2
        }
    }
}

fn execute(dir: &Path, request: &Request) -> Result<i32, RepairError> {
    let descriptor = crate::deploy::descriptor();
    let record = match record::detect(dir, descriptor.core_version) {
        Detection::Recorded(record) => record,
        Detection::Adopted { .. } => {
            return Err(RepairError::Refused(format!(
                "{} holds an install with no install.json. Repair reads the record, and \
                 adoption writes it: run `marula install --dir {} --apply` first.",
                dir.display(),
                dir.display()
            )))
        }
        Detection::None => {
            return Err(RepairError::Refused(format!(
                "no install at {} — repair needs a recorded install. Run `marula status --dir {}`.",
                dir.display(),
                dir.display()
            )))
        }
        Detection::Refused { reason } => return Err(RepairError::Refused(reason)),
    };
    ensure_same_dir(dir, &record)?;
    let record_dir = PathBuf::from(&record.dir);
    let compose_file = PathBuf::from(&record.compose_file);
    if !compose_file.is_file() {
        return Err(RepairError::Refused(format!(
            "the record names the compose file {}, and it is not there. Repair will not start \
             a stack it cannot describe; unpack the release beside it and run repair again.",
            compose_file.display()
        )));
    }
    let target = ComposeTarget::new(descriptor.clone(), compose_file)
        .with_env_file(record_dir.join("marula.env"));

    let states = target
        .recorded_states(&record)
        .map_err(|error| RepairError::Refused(error.to_string()))?;
    let volume = plan::volume_present(&plan::postgres_volume());
    let plan = plan(&target, &record, request, &states, volume)?;

    if request.json {
        println!("{}", json(&plan, &record, &record_dir));
    } else if request.plan_only {
        print_plan(&plan);
    } else {
        print_human(&plan, &record, &record_dir);
    }

    if !request.apply {
        if plan.steps.is_empty() {
            if !request.json {
                println!("\nnothing to repair.");
            }
            return Ok(0);
        }
        if !request.json && !request.plan_only {
            println!("\nRun `marula repair --apply` to apply these steps.");
        }
        return Ok(0);
    }

    if plan.steps.is_empty() {
        if !request.json {
            println!("\nnothing to repair.");
        }
        return Ok(0);
    }

    if request.restore_files {
        confirm_restore(&record_dir, request)?;
        backup_current(&record_dir, &record.files)?;
    }

    let facts = HostFacts::detect(&record_dir);
    target
        .available(&facts)
        .map_err(|error| RepairError::Refused(error.to_string()))?;
    let applied = target.apply(&plan);
    for line in &applied.done {
        println!("  + {line}");
    }
    if let Some(failed) = &applied.failed {
        return Err(RepairError::Failed(format!(
            "repair stopped: {failed}\nfiles already written were kept, so a rerun continues \
             from here"
        )));
    }

    let profile = target.recorded_profile(&record)?;
    let env_text = std::fs::read_to_string(record_dir.join("marula.env")).map_err(|error| {
        RepairError::Failed(format!("reading marula.env after the repair: {error}"))
    })?;
    let env = doctor::parse_env_file(&env_text);
    let status = target.status();
    let checks = doctor::run_default(
        &descriptor,
        profile,
        &facts,
        &env,
        status.services.is_empty(),
    );
    println!("\ndoctor:");
    for check in &checks {
        println!("{}", check.render());
    }
    if !doctor::all_ok(&checks) {
        let failed = checks.iter().filter(|check| !check.ok).count();
        return Err(RepairError::NeedsPerson(format!(
            "repaired the recorded files and services, but {failed} of {} checks still fail. \
             The output above names each one.",
            checks.len()
        )));
    }
    println!(
        "\nrepaired {} ({} step{}).",
        record_dir.display(),
        plan.steps.len(),
        if plan.steps.len() == 1 { "" } else { "s" }
    );
    Ok(0)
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
    if request.restore_files && request.from.is_none() {
        return Err(RepairError::Refused(
            "--restore-files needs --from <backup directory>: repair does not guess which \
             backup holds the install's secrets."
                .to_string(),
        ));
    }
    if !Path::new(&record.compose_file).is_file() {
        return Err(RepairError::Refused(format!(
            "the record names the compose file {}, and it is not there. Repair will not start \
             a stack it cannot describe; unpack the release beside it and run repair again.",
            record.compose_file
        )));
    }
    let env_path = dir.join("marula.env");
    if !env_path.is_file() && !request.restore_files {
        return Err(RepairError::Refused(missing_env_message(&dir)));
    }
    if !env_path.is_file() {
        let from = request.from.as_ref().ok_or_else(|| {
            RepairError::Refused(
                "--restore-files needs --from <backup directory>: repair does not guess which \
                 backup holds the install's secrets."
                    .to_string(),
            )
        })?;
        if !from.join("marula.env").is_file() {
            return Err(RepairError::Refused(format!(
                "{} has no marula.env, so it cannot be the backup this install is restored \
                 from.",
                from.display()
            )));
        }
    }

    let env = if env_path.is_file() {
        target.recorded_env(record)?
    } else {
        BTreeMap::new()
    };
    if env_path.is_file()
        && env
            .get("POSTGRES_PASSWORD")
            .is_none_or(|value| value.trim().is_empty())
        && volume_present
    {
        return Err(RepairError::Refused(format!(
            "{} has no POSTGRES_PASSWORD, and the {} volume already holds the owner password. \
             Repair cannot invent a value that volume would accept: restore marula.env from a \
             backup, or supply the value the volume was initialised with.",
            env_path.display(),
            plan::postgres_volume()
        )));
    }

    let mut steps = Vec::new();
    let mut notes = Vec::new();
    let mut drifted = Vec::new();
    let mut missing = Vec::new();
    for (name, hash) in &record.files {
        let path = dir.join(name);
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

    if request.restore_files {
        let from = request.from.as_ref().ok_or_else(|| {
            RepairError::Refused(
                "--restore-files needs --from <backup directory>: repair does not guess which \
                 backup holds the install's secrets."
                    .to_string(),
            )
        })?;
        for name in record.files.keys() {
            let source = from.join(name);
            if !source.is_file() {
                continue;
            }
            let contents = std::fs::read_to_string(&source).map_err(|error| {
                RepairError::Refused(format!("reading {}: {error}", source.display()))
            })?;
            steps.push(write_step(
                dir.join(name),
                contents,
                format!("restores {} from {}", name, from.display()),
            ));
        }
        if !steps.iter().any(|step| {
            matches!(
                &step.kind,
                StepKind::WriteFile { path, .. } if path == &env_path
            )
        }) {
            return Err(RepairError::Refused(format!(
                "{} has no marula.env for the install to be restored from.",
                from.display()
            )));
        }
    } else {
        for name in &missing {
            let contents = target.regenerate(record, name)?.ok_or_else(|| {
                RepairError::Refused(format!(
                    "{} is missing and this build cannot regenerate it from the record. \
                     Restore it with `marula repair --restore-files --from <backup>`.",
                    dir.join(name).display()
                ))
            })?;
            steps.push(write_step(
                dir.join(name),
                contents,
                format!("{name} is missing and is deterministic from the record"),
            ));
        }
        for name in &drifted {
            notes.push(format!(
                "{name} drifted from the record and was left alone. Use reconfigure for a value \
                 you meant to change, or `marula repair --restore-files --from <backup>` to put \
                 the recorded file back."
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

    let expected = target.recorded_long_running(record)?;
    let down: Vec<&String> = expected
        .iter()
        .filter(|name| states.get(*name).is_none_or(|state| state != "running"))
        .collect();
    if request.restore_files || !down.is_empty() {
        steps.push(target.repair_up_step(record)?);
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

fn missing_env_message(dir: &Path) -> String {
    let newest = newest_backup_env(dir);
    match newest {
        Some(backup) => format!(
            "{} is missing, and the record holds no secrets to recreate it. The newest backup \
             that can restore it is {}: run `marula repair --restore-files --from {}`.",
            dir.join("marula.env").display(),
            backup.join("marula.env").display(),
            backup.display()
        ),
        None => format!(
            "{} is missing, and no backup holds it. Without the file there is no password the \
             existing {} volume would accept, so repair refuses rather than writing a new one. \
             Reinstall and decide what to do with the volume.",
            dir.join("marula.env").display(),
            plan::postgres_volume()
        ),
    }
}

fn newest_backup_env(dir: &Path) -> Option<PathBuf> {
    let backups = dir.join("backups");
    let entries = std::fs::read_dir(&backups).ok()?;
    let mut candidates: Vec<PathBuf> = entries
        .filter_map(Result::ok)
        .map(|entry| entry.path())
        .filter(|path| path.join("marula.env").is_file())
        .collect();
    candidates.sort();
    candidates.pop()
}

fn backup_current(dir: &Path, files: &BTreeMap<String, String>) -> Result<PathBuf, RepairError> {
    let stamp = chrono::Utc::now().format("%Y%m%dT%H%M%SZ");
    let target = dir.join("backups").join(format!("repair-{stamp}"));
    std::fs::create_dir_all(&target).map_err(|error| {
        RepairError::NeedsPerson(format!(
            "could not create the repair backup at {}: {error}. Nothing was overwritten.",
            target.display()
        ))
    })?;
    for name in files.keys() {
        let source = dir.join(name);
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

fn print_plan(plan: &Plan) {
    for (index, step) in plan.steps.iter().enumerate() {
        println!("{:02}  {}", index + 1, step.headline());
    }
}

fn print_human(plan: &Plan, record: &InstallRecord, dir: &Path) {
    println!(
        "Marula {} at {} ({})",
        record.version,
        dir.display(),
        record.profile
    );
    println!();
    if plan.steps.is_empty() {
        println!("What repair will do");
        println!("  nothing: the recorded files are present and the services are running.");
    } else {
        println!("What repair will do");
        for (index, step) in plan.steps.iter().enumerate() {
            println!(
                "  {:02}  {:<58} {}",
                index + 1,
                step.headline(),
                step.reason
            );
        }
    }
    println!();
    println!("What it will not do");
    println!("  change a value, rotate a secret, change the version, or delete data.");
    for note in &plan.notes {
        println!("  {note}");
    }
    if !plan.manual.is_empty() {
        println!();
        println!("After this");
        for item in &plan.manual {
            println!("  {item}");
        }
    }
}

fn json(plan: &Plan, record: &InstallRecord, dir: &Path) -> String {
    let steps: Vec<serde_json::Value> = plan
        .steps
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
        .collect();
    let object = serde_json::json!({
        "schema": "marula.repair/1",
        "installed": {
            "dir": dir.display().to_string(),
            "profile": record.profile.clone(),
            "version": record.version.clone(),
        },
        "target": plan.target,
        "plan": steps,
        "changes": steps.clone(),
        "keeps": [
            "every value in marula.env",
            "the profile and version",
            "the volumes and their data",
            "backups/",
        ],
        "manual": plan.manual.clone(),
        "error": serde_json::Value::Null,
    });
    serde_json::to_string_pretty(&object).unwrap_or_else(|_| "{}".to_string())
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
        let mut files = BTreeMap::new();
        for name in ["marula.env", "marula.restart.yml", "VERSION"] {
            let bytes = std::fs::read(dir.join(name)).expect("an owned file");
            files.insert(name.to_string(), record::sha256_hex(&bytes));
        }
        InstallRecord::new(
            dir,
            "split",
            "compose",
            "0.9.0",
            ImageSource::Build,
            RestartPolicy::UnlessStopped,
            &dir.join("deploy/docker-compose.yml"),
            files,
        )
    }

    fn target(dir: &Path) -> ComposeTarget {
        ComposeTarget::new(
            crate::deploy::descriptor(),
            dir.join("deploy/docker-compose.yml"),
        )
    }

    fn running(target: &ComposeTarget, record: &InstallRecord) -> BTreeMap<String, String> {
        target
            .recorded_long_running(record)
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

        let value: serde_json::Value =
            serde_json::from_str(&json(&plan, &record, &dir)).expect("valid JSON");

        assert_eq!(value["schema"], "marula.repair/1");
        assert_eq!(value["installed"]["profile"], "split");
        assert!(value["plan"].is_array());
        assert!(value["changes"].is_array());
        assert!(value["keeps"].is_array());
        assert!(value["manual"].is_array());
        assert!(value["error"].is_null());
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

        assert!(
            plan.notes.iter().any(|note| note.contains("marula update")),
            "the mismatch names update: {:?}",
            plan.notes
        );
        let _ = std::fs::remove_dir_all(&dir);
    }
}
