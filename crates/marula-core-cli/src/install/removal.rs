//! `marula uninstall` (lifecycle issue #271, ADR 0038).
//!
//! Purpose: remove an install in tiers without guessing what belongs to it.
//! The default removes the Compose project's containers and network and keeps
//! the data and the configuration. `--purge` also removes the volumes whose
//! labels match, the files the record names and the earlier backups.
//!
//! Ownership is proved from Compose labels, never from a name. A resource that
//! carries this project's label but another working directory, or a name that
//! looks like this install's while its label names another project, is named
//! and refused. There is no broad prune and no `down --volumes` shortcut.
//!
//! The plan is data: copy, run and remove steps, each naming its resource.
//! `--dry-run` prints it and runs none of it; `--apply` executes the same
//! object. Applied steps go through [`CommandSeam`], so a test asserts the
//! exact command sequence without a Docker daemon.

use std::io::IsTerminal as _;
use std::io::Write as _;
use std::path::{Path, PathBuf};
use std::process::Command;

use thiserror::Error;

use super::compose;
use super::grammar::{self, Document, Output};
use super::record::{self, Detection, InstallRecord};

/// How far a removal goes.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum Reach {
    /// Remove the services and network, and keep the volumes, the env file, the
    /// overlays, `VERSION`, the record and `backups/`.
    #[default]
    KeepData,
    /// Also remove this install's volumes, owned files and earlier backups.
    Purge,
}

impl Reach {
    #[must_use]
    pub fn name(self) -> &'static str {
        match self {
            Self::KeepData => "keep-data",
            Self::Purge => "purge",
        }
    }
}

/// What the operator asked uninstall to do.
#[derive(Debug, Clone, Default)]
pub struct Request {
    /// Execute the plan. Without it, uninstall prints and removes nothing.
    pub apply: bool,
    /// Print the numbered plan without the surrounding prose.
    pub plan_only: bool,
    /// Print one stable JSON object instead of the human sections.
    pub json: bool,
    /// Take the destructive reach: volumes, owned files and earlier backups.
    pub purge: bool,
    /// Also remove the images the record pins, by digest.
    pub remove_images: bool,
    /// Confirm a purge without the interactive prompt.
    pub yes: bool,
    /// The install directory's basename, typed, as the scriptable form of the
    /// destructive confirmation. `--yes` still works and is the older form.
    pub confirm: Option<String>,
    /// Refuse rather than prompt when a person is needed.
    pub no_input: bool,
    /// Purge without a database dump and an env copy.
    pub no_backup: bool,
    /// Write the receipt here instead of stdout.
    pub receipt: Option<PathBuf>,
    /// Output switches shared by the lifecycle verbs.
    pub output: Output,
}

/// A refusal, a failure, or a result that needs a person.
#[derive(Debug, Error)]
pub enum RemovalError {
    /// Nothing was removed. Exit 2.
    #[error("{0}")]
    Refused(String),
    /// The act ran and a step failed. Exit 1.
    #[error("{0}")]
    Failed(String),
    /// The act needs a person. Exit 3.
    #[error("{0}")]
    NeedsPerson(String),
}

/// A container as the daemon reports it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ContainerFact {
    pub name: String,
    pub project: Option<String>,
    pub working_dir: Option<String>,
    pub service: Option<String>,
    pub running: bool,
}

/// A volume as the daemon reports it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct VolumeFact {
    pub name: String,
    pub project: Option<String>,
    pub working_dir: Option<String>,
}

/// What is on the host, read once before a plan is built.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Observed {
    pub containers: Vec<ContainerFact>,
    pub volumes: Vec<VolumeFact>,
}

/// What one step does.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RemovalStepKind {
    /// Copy a file that must outlive the run.
    CopyFile { from: PathBuf, to: PathBuf },
    /// Write a file, owner-only.
    WriteFile { path: PathBuf, contents: String },
    /// Reserve a directory that must not already exist.
    CreateDir { path: PathBuf },
    /// Run a command. `stdout_to` streams its output to a file, for a dump.
    Run {
        program: String,
        args: Vec<String>,
        stdout_to: Option<PathBuf>,
    },
    /// Remove a volume after re-reading its labels.
    RemoveVolume {
        name: String,
        project: String,
        /// The directories the volume's working-directory label may name.
        dirs: Vec<PathBuf>,
    },
    /// Remove an image. An absent image counts as removed.
    RemoveImage { reference: String },
    /// Remove one file.
    RemoveFile { path: PathBuf },
    /// Remove a directory and everything under it.
    RemoveDirTree { path: PathBuf },
    /// Remove a directory only when it is empty.
    RemoveDirIfEmpty { path: PathBuf },
}

/// One step of a removal plan.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RemovalStep {
    pub kind: RemovalStepKind,
    /// The resource this step acts on, as the receipt names it.
    pub resource: String,
    /// Why the step exists.
    pub reason: String,
}

impl RemovalStep {
    /// The step in one line.
    #[must_use]
    pub fn headline(&self) -> String {
        match &self.kind {
            RemovalStepKind::CopyFile { from, to } => {
                format!("copy {} to {}", from.display(), to.display())
            }
            RemovalStepKind::WriteFile { path, .. } => format!("write {}", path.display()),
            RemovalStepKind::CreateDir { path } => {
                format!("create the directory {}", path.display())
            }
            RemovalStepKind::Run {
                program,
                args,
                stdout_to: Some(to),
            } => format!("run {program} {} > {}", args.join(" "), to.display()),
            RemovalStepKind::Run { program, args, .. } => {
                format!("run {program} {}", args.join(" "))
            }
            RemovalStepKind::RemoveVolume { name, .. } => format!("remove the volume {name}"),
            RemovalStepKind::RemoveImage { reference } => format!("remove the image {reference}"),
            RemovalStepKind::RemoveFile { path } => format!("remove {}", path.display()),
            RemovalStepKind::RemoveDirTree { path } => {
                format!("remove the directory {}", path.display())
            }
            RemovalStepKind::RemoveDirIfEmpty { path } => {
                format!("remove {} when it is empty", path.display())
            }
        }
    }
}

/// A complete removal plan.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RemovalPlan {
    pub target: &'static str,
    pub reach: Reach,
    pub dir: PathBuf,
    pub steps: Vec<RemovalStep>,
    /// Resources this plan keeps, each with where it is and why.
    pub kept: Vec<String>,
    /// Resources that look like this install's but whose labels disagree and
    /// which the plan would remove. Any entry stops the run before it starts.
    pub refused: Vec<String>,
    /// Resources named and left alone that do not block the run.
    pub left: Vec<String>,
    pub manual: Vec<String>,
    pub notes: Vec<String>,
    /// The backup directory a purge takes before it removes anything.
    pub backup: Option<PathBuf>,
    /// The image references this plan removes, when `--remove-images` was given.
    pub images: Vec<String>,
}

impl RemovalPlan {
    /// Every command this plan runs, in order, as a test asserts it.
    #[must_use]
    pub fn commands(&self) -> Vec<(String, Vec<String>)> {
        self.steps
            .iter()
            .flat_map(|step| match &step.kind {
                RemovalStepKind::Run { program, args, .. } => {
                    vec![(program.clone(), args.clone())]
                }
                RemovalStepKind::RemoveVolume { name, .. } => vec![
                    (
                        "docker".to_string(),
                        vec![
                            "volume".to_string(),
                            "inspect".to_string(),
                            name.clone(),
                            "--format".to_string(),
                            "{{json .Labels}}".to_string(),
                        ],
                    ),
                    (
                        "docker".to_string(),
                        vec!["volume".to_string(), "rm".to_string(), name.clone()],
                    ),
                ],
                RemovalStepKind::RemoveImage { reference } => vec![(
                    "docker".to_string(),
                    vec!["image".to_string(), "rm".to_string(), reference.clone()],
                )],
                _ => Vec::new(),
            })
            .collect()
    }
}

/// What applying a removal plan reached.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct RemovalApplied {
    /// One line per completed removal step, in order.
    pub done: Vec<String>,
    /// Resources the run could not remove or verify; not part of `done`.
    pub residual: Vec<String>,
    /// The step that stopped the run, when one did.
    pub failed: Option<String>,
    /// What the operator must still do.
    pub manual: Vec<String>,
}

/// A place an install can be removed from.
///
/// A target that cannot remove returns a refusal that names the owner of the
/// act. It never pretends, and it never removes part of a release it does not
/// own.
pub trait RemovalTarget {
    /// The target's name, as the plan and the receipt print it.
    fn name(&self) -> &'static str;

    /// Reads the containers and volumes on the host and their labels.
    fn observe(&self, seam: &mut dyn CommandSeam) -> Result<Observed, RemovalError>;

    /// The plan for this record, request and observed host. A pure function:
    /// it reads no daemon and writes nothing.
    fn plan_removal(
        &self,
        record: &InstallRecord,
        request: &Request,
        observed: &Observed,
    ) -> Result<RemovalPlan, RemovalError>;

    /// Executes a plan, stopping at the first failure and naming the step.
    fn apply_removal(&self, plan: &RemovalPlan, seam: &mut dyn CommandSeam) -> RemovalApplied {
        apply_plan(plan, seam)
    }
}

/// Runs a command and returns its stdout, or the failure a person reads.
///
/// Stdout is bytes, not text: a `pg_dump -Fc` is a binary archive, and a seam
/// that decoded it would corrupt the one artifact a purge takes.
pub trait CommandSeam {
    fn run(&mut self, program: &str, args: &[String]) -> Result<Vec<u8>, String>;

    /// Runs a command and streams stdout into `sink`.
    ///
    /// The default buffers through [`Self::run`], which a test seam wants. The
    /// real seam overrides it: a database dump can be larger than the process's
    /// memory, so it is copied to the file as the command writes it.
    fn run_to(
        &mut self,
        program: &str,
        args: &[String],
        sink: &mut dyn std::io::Write,
    ) -> Result<(), String> {
        let bytes = self.run(program, args)?;
        sink.write_all(&bytes)
            .map_err(|error| format!("could not write the output: {error}"))
    }
}

/// The seam that runs a real process.
#[derive(Debug, Default, Clone, Copy)]
pub struct ProcessSeam;

impl CommandSeam for ProcessSeam {
    fn run(&mut self, program: &str, args: &[String]) -> Result<Vec<u8>, String> {
        let mut command = Command::new(program);
        compose::scrub_environment(&mut command);
        let output = command
            .args(args)
            .output()
            .map_err(|error| format!("could not run {program}: {error}"))?;
        if !output.status.success() {
            return Err(command_failed(program, args, &output.stderr, output.status));
        }
        Ok(output.stdout)
    }

    fn run_to(
        &mut self,
        program: &str,
        args: &[String],
        sink: &mut dyn std::io::Write,
    ) -> Result<(), String> {
        use std::process::Stdio;
        let mut command = Command::new(program);
        compose::scrub_environment(&mut command);
        let mut child = command
            .args(args)
            .stdout(Stdio::piped())
            // The command's message goes to the terminal as it writes it. Piping
            // both streams and copying one at a time can deadlock on a full
            // pipe, and this is the command whose output is the artifact.
            .stderr(Stdio::inherit())
            .spawn()
            .map_err(|error| format!("could not run {program}: {error}"))?;
        let mut stdout = child
            .stdout
            .take()
            .ok_or_else(|| format!("{program} produced no stdout to stream"))?;
        std::io::copy(&mut stdout, sink)
            .map_err(|error| format!("could not stream the output of {program}: {error}"))?;
        let status = child
            .wait()
            .map_err(|error| format!("could not wait for {program}: {error}"))?;
        if !status.success() {
            return Err(format!("{program} {} exited {status}", args.join(" ")));
        }
        Ok(())
    }
}

fn command_failed(
    program: &str,
    args: &[String],
    stderr: &[u8],
    status: std::process::ExitStatus,
) -> String {
    let tail = super::compose::failure_tail(&String::from_utf8_lossy(stderr));
    format!("{program} {} exited {status}: {tail}", args.join(" "))
}

/// Executes a plan's steps in order.
pub(crate) fn apply_plan(plan: &RemovalPlan, seam: &mut dyn CommandSeam) -> RemovalApplied {
    let mut done = Vec::new();
    let mut residual = Vec::new();
    for step in &plan.steps {
        let result = match &step.kind {
            RemovalStepKind::CopyFile { from, to } => copy_file(from, to),
            RemovalStepKind::WriteFile { path, contents } => {
                write_owner_only(path, contents.as_bytes())
                    .map(|()| format!("wrote {}", path.display()))
            }
            RemovalStepKind::CreateDir { path } => create_dir(path),
            RemovalStepKind::Run {
                program,
                args,
                stdout_to,
            } => run_step(seam, program, args, stdout_to.as_deref()),
            RemovalStepKind::RemoveVolume {
                name,
                project,
                dirs,
            } => remove_volume(seam, name, project, dirs),
            RemovalStepKind::RemoveImage { reference } => remove_image(seam, reference),
            RemovalStepKind::RemoveFile { path } => remove_file(path),
            RemovalStepKind::RemoveDirTree { path } => remove_tree(path),
            RemovalStepKind::RemoveDirIfEmpty { path } => remove_if_empty(path),
        };
        match result {
            Ok(line) => {
                done.push(line);
                // `compose down` reports a project network it cannot remove as
                // a warning and still exits zero. The network is held by a
                // container of another project, which this purge must not
                // touch, so the receipt names it as residual rather than
                // claiming the teardown removed it.
                if let Some(note) = network_kept(seam, step) {
                    residual.push(note);
                }
            }
            Err(message) => {
                return RemovalApplied {
                    done,
                    residual,
                    failed: Some(format!("{}: {message}", step.resource)),
                    manual: plan.manual.clone(),
                }
            }
        }
    }
    RemovalApplied {
        done,
        residual,
        failed: None,
        manual: plan.manual.clone(),
    }
}

fn copy_file(from: &Path, to: &Path) -> Result<String, String> {
    let bytes = std::fs::read(from)
        .map_err(|error| format!("could not read {}: {error}", from.display()))?;
    if let Some(parent) = to.parent() {
        std::fs::create_dir_all(parent)
            .map_err(|error| format!("could not create {}: {error}", parent.display()))?;
    }
    write_owner_only(to, &bytes)?;
    Ok(format!("copied {} to {}", from.display(), to.display()))
}

/// Reserves a directory no other run has taken.
fn create_dir(path: &Path) -> Result<String, String> {
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)
            .map_err(|error| format!("could not create {}: {error}", parent.display()))?;
    }
    match std::fs::create_dir(path) {
        Ok(()) => Ok(format!("created {}", path.display())),
        Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => Err(format!(
            "{} already exists. Another run chose the same backup directory; nothing in it was \
             touched, and nothing was removed.",
            path.display()
        )),
        Err(error) => Err(format!("could not create {}: {error}", path.display())),
    }
}

fn run_step(
    seam: &mut dyn CommandSeam,
    program: &str,
    args: &[String],
    stdout_to: Option<&Path>,
) -> Result<String, String> {
    let Some(path) = stdout_to else {
        seam.run(program, args)?;
        return Ok(format!("{program} {}", args.join(" ")));
    };
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)
            .map_err(|error| format!("could not create {}: {error}", parent.display()))?;
    }
    // Stream into a private temporary file and publish only after the command
    // exits zero. A dump interrupted halfway must not leave a file that looks
    // like a backup, and a process with less memory than the database must
    // still be able to take one.
    let partial = path.with_file_name(format!(
        ".{}.partial",
        path.file_name()
            .map(|name| name.to_string_lossy().to_string())
            .unwrap_or_else(|| "dump".to_string())
    ));
    let result = (|| {
        let mut file = create_owner_only(&partial)?;
        seam.run_to(program, args, &mut file)?;
        file.flush()
            .map_err(|error| format!("could not write {}: {error}", partial.display()))?;
        // A rename publishes a name; it does not put the bytes on disk. The
        // dump is the only copy a purge keeps, so it is synced before the name
        // moves and the directory is synced after it: a crash between the two
        // cannot leave a published dump whose contents were never written, and
        // the checkpoint step that follows cannot survive one.
        file.sync_all()
            .map_err(|error| format!("could not flush {} to disk: {error}", partial.display()))?;
        drop(file);
        std::fs::rename(&partial, path)
            .map_err(|error| format!("could not publish {}: {error}", path.display()))?;
        sync_dir(path.parent())
    })();
    if result.is_err() {
        let _ = std::fs::remove_file(&partial);
    }
    result.map(|()| format!("wrote {}", path.display()))
}

/// The project network a `compose down` left behind, as a receipt line.
///
/// Compose removes a project's containers, then its network. When a container
/// of another project is attached to that network, Compose warns, exits zero
/// and keeps it. The check runs after the step and names what is left; the
/// independent container is never touched.
fn network_kept(seam: &mut dyn CommandSeam, step: &RemovalStep) -> Option<String> {
    let RemovalStepKind::Run { program, args, .. } = &step.kind else {
        return None;
    };
    if program != "docker" || !args.iter().any(|arg| arg == "down") {
        return None;
    }
    let project = args
        .windows(2)
        .find(|pair| pair[0] == "--project-name")
        .map(|pair| pair[1].as_str())?;
    let listed = seam.run(
        "docker",
        &[
            "network".to_string(),
            "ls".to_string(),
            "--filter".to_string(),
            format!("label=com.docker.compose.project={project}"),
            "--format".to_string(),
            "{{.Name}}".to_string(),
        ],
    );
    let names = match listed {
        Ok(bytes) => String::from_utf8_lossy(&bytes)
            .lines()
            .map(str::trim)
            .filter(|line| !line.is_empty())
            .map(str::to_string)
            .collect::<Vec<_>>(),
        Err(error) => {
            // The teardown itself succeeded. Saying the network was not checked
            // is honest; failing the run here would not put anything back.
            return Some(format!(
                "the project network could not be checked for leftovers: {error}. List it with \
                 `docker network ls`."
            ));
        }
    };
    if names.is_empty() {
        return None;
    }
    Some(format!(
        "the network {} is still in use, so Compose kept it. An independent container is \
         attached to it; disconnect or remove that container, then remove the network yourself.",
        names.join(", ")
    ))
}

/// Flushes a directory's entries so a rename into it survives a crash.
///
/// Not every platform can open a directory as a file. Where it cannot, the
/// rename is the best guarantee available; a filesystem that answers
/// `EINVAL`/`EOPNOTSUPP` is saying so, and the file itself was still synced.
fn sync_dir(dir: Option<&Path>) -> Result<(), String> {
    #[cfg(unix)]
    if let Some(dir) = dir {
        match std::fs::File::open(dir).and_then(|handle| handle.sync_all()) {
            Ok(()) => {}
            Err(error)
                if matches!(
                    error.kind(),
                    std::io::ErrorKind::InvalidInput | std::io::ErrorKind::Unsupported
                ) => {}
            Err(error) => {
                return Err(format!(
                    "could not flush the directory {} to disk: {error}",
                    dir.display()
                ))
            }
        }
    }
    #[cfg(not(unix))]
    let _ = dir;
    Ok(())
}

fn remove_volume(
    seam: &mut dyn CommandSeam,
    name: &str,
    project: &str,
    dirs: &[PathBuf],
) -> Result<String, String> {
    // Re-read the labels at the moment of removal. The plan was built before a
    // confirmation and a dump, and a volume with this name can be replaced in
    // between; deleting the replacement would delete another install's data.
    let labels = match seam.run(
        "docker",
        &[
            "volume".to_string(),
            "inspect".to_string(),
            name.to_string(),
            "--format".to_string(),
            "{{json .Labels}}".to_string(),
        ],
    ) {
        Ok(bytes) => json_labels(&bytes),
        Err(error) if is_missing_volume(&error) => {
            return Ok(format!("the volume {name} was already absent"))
        }
        Err(error) => {
            return Err(format!(
                "could not read the labels of the volume {name}: {error}. It was not removed and \
                 the record is still in place."
            ))
        }
    };
    let found = labels.get("com.docker.compose.project").map(String::as_str);
    if found != Some(project) {
        return Err(format!(
            "the volume {name} now carries the Compose project label {}, not {project}. It was \
             not removed.",
            found.unwrap_or("missing")
        ));
    }
    if let Some(working_dir) = labels.get("com.docker.compose.project.working_dir") {
        if !dirs.iter().any(|dir| same_dir(working_dir, dir)) {
            return Err(format!(
                "the volume {name} now carries the working directory {working_dir}, which is not \
                 this install's. It was not removed."
            ));
        }
    }
    seam.run(
        "docker",
        &["volume".to_string(), "rm".to_string(), name.to_string()],
    )?;
    Ok(format!("removed the volume {name}"))
}

/// Whether a failed `docker volume inspect` means the volume is not there.
fn is_missing_volume(error: &str) -> bool {
    error.to_ascii_lowercase().contains("no such volume")
}

fn remove_image(seam: &mut dyn CommandSeam, reference: &str) -> Result<String, String> {
    let args = vec!["image".to_string(), "rm".to_string(), reference.to_string()];
    match seam.run("docker", &args) {
        Ok(_) => Ok(format!("removed the image {reference}")),
        Err(error) => {
            // A rerun reaches an image the first run already removed. Docker
            // reports that as a failure, and `inspect` is what tells the two
            // apart. Only a confirmed not-found is proof of absence: when the
            // daemon is unreachable, `inspect` fails too, and calling that
            // "already absent" would finish the purge and drop the record the
            // retry needs.
            match seam.run(
                "docker",
                &[
                    "image".to_string(),
                    "inspect".to_string(),
                    reference.to_string(),
                ],
            ) {
                Ok(_) => Err(format!("could not remove the image {reference}: {error}")),
                Err(inspect) if is_missing_image(&inspect) => {
                    Ok(format!("the image {reference} was already absent"))
                }
                Err(inspect) => Err(format!(
                    "could not remove the image {reference}: {error}. Docker could not be asked \
                     whether the image is still there: {inspect}"
                )),
            }
        }
    }
}

/// Whether a failed `docker image inspect` means the image is not there.
fn is_missing_image(error: &str) -> bool {
    error.to_ascii_lowercase().contains("no such image")
}

fn json_labels(bytes: &[u8]) -> std::collections::BTreeMap<String, String> {
    let text = String::from_utf8_lossy(bytes);
    let Ok(value) = serde_json::from_str::<serde_json::Value>(text.trim()) else {
        return std::collections::BTreeMap::new();
    };
    value
        .as_object()
        .map(|labels| {
            labels
                .iter()
                .filter_map(|(name, value)| {
                    value
                        .as_str()
                        .map(|value| (name.clone(), value.to_string()))
                })
                .collect()
        })
        .unwrap_or_default()
}

fn remove_file(path: &Path) -> Result<String, String> {
    match std::fs::symlink_metadata(path) {
        Ok(metadata) if metadata.file_type().is_dir() => Err(format!(
            "{} is a directory, not the file the record names",
            path.display()
        )),
        Ok(_) => std::fs::remove_file(path)
            .map(|()| format!("removed {}", path.display()))
            .map_err(|error| format!("could not remove {}: {error}", path.display())),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            Ok(format!("{} was already absent", path.display()))
        }
        Err(error) => Err(format!("could not inspect {}: {error}", path.display())),
    }
}

fn remove_tree(path: &Path) -> Result<String, String> {
    match std::fs::symlink_metadata(path) {
        // A symlink is removed as a link. Following it would delete whatever it
        // points at, which may be outside the install directory.
        Ok(metadata) if metadata.file_type().is_symlink() || !metadata.is_dir() => {
            remove_file(path)
        }
        Ok(_) => std::fs::remove_dir_all(path)
            .map(|()| format!("removed the directory {}", path.display()))
            .map_err(|error| format!("could not remove {}: {error}", path.display())),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            Ok(format!("{} was already absent", path.display()))
        }
        Err(error) => Err(format!("could not inspect {}: {error}", path.display())),
    }
}

fn remove_if_empty(path: &Path) -> Result<String, String> {
    match std::fs::read_dir(path) {
        Ok(entries) => {
            let mut entries = entries;
            if entries.next().is_none() {
                std::fs::remove_dir(path)
                    .map(|()| format!("removed the empty directory {}", path.display()))
                    .map_err(|error| format!("could not remove {}: {error}", path.display()))
            } else {
                Ok(format!("kept {}: it still holds files", path.display()))
            }
        }
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            Ok(format!("{} was already absent", path.display()))
        }
        Err(error) => Err(format!("could not read {}: {error}", path.display())),
    }
}

/// Writes a file owner-only, and flushes it to disk.
///
/// The dump and the env copy carry the install's data and secrets. A stock
/// umask would leave them at 0644, which is how a backup becomes a leak.
///
/// The bytes are synced before the call returns for a second reason: the
/// checkpoint that names a backup is written after the backup's files, and a
/// checkpoint on disk is only worth anything if the files it names are on disk
/// too. The directory entry is synced for the same reason.
fn write_owner_only(path: &Path, bytes: &[u8]) -> Result<(), String> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt as _;
        let mut file = std::fs::OpenOptions::new()
            .write(true)
            .create(true)
            .truncate(true)
            .mode(0o600)
            .open(path)
            .map_err(|error| format!("could not create {}: {error}", path.display()))?;
        file.write_all(bytes)
            .map_err(|error| format!("could not write {}: {error}", path.display()))?;
        file.sync_all()
            .map_err(|error| format!("could not flush {} to disk: {error}", path.display()))?;
        drop(file);
        sync_dir(path.parent())
    }
    #[cfg(not(unix))]
    {
        std::fs::write(path, bytes)
            .map_err(|error| format!("could not write {}: {error}", path.display()))
    }
}

/// Writes a file that must not exist yet, owner-only.
fn write_new_owner_only(path: &Path, bytes: &[u8]) -> Result<(), String> {
    let mut file = create_owner_only(path)?;
    file.write_all(bytes)
        .map_err(|error| format!("could not write {}: {error}", path.display()))
}

/// Creates a new file, owner-only, and fails when it already exists.
fn create_owner_only(path: &Path) -> Result<std::fs::File, String> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt as _;
        std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(path)
            .map_err(|error| format!("could not create {}: {error}", path.display()))
    }
    #[cfg(not(unix))]
    {
        std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(path)
            .map_err(|error| format!("could not create {}: {error}", path.display()))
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
    plan: Option<RemovalPlan>,
    /// The steps that ran, in the order they ran.
    applied: Vec<String>,
    /// Resources the run could not remove or verify.
    residual: Vec<String>,
    /// The step that stopped the run, when one did.
    failed: Option<String>,
    /// The backup directory that exists with a database dump after the run.
    backup: Option<PathBuf>,
    verdict: Verdict,
    /// The sentence a person reads, on a refusal, a failure or a hand-off.
    message: Option<String>,
}

impl Outcome {
    fn code(&self) -> i32 {
        self.verdict.code()
    }

    fn json(&self) -> String {
        self.json_value().to_string()
    }

    /// The same object as `json`, as data for the installer's hosts.
    pub(crate) fn json_value(&self) -> serde_json::Value {
        let plan = self.plan.as_ref();
        let steps: Vec<serde_json::Value> = plan
            .map(|plan| {
                plan.steps
                    .iter()
                    .enumerate()
                    .map(|(index, step)| {
                        serde_json::json!({
                            "step": index + 1,
                            "action": step.headline(),
                            "resource": step.resource,
                            "reason": step.reason,
                        })
                    })
                    .collect()
            })
            .unwrap_or_default();
        let error = self
            .message
            .as_ref()
            .map(|message| serde_json::json!({ "kind": self.verdict.name(), "message": message }));
        let kept = plan.map(|plan| plan.kept.clone()).unwrap_or_default();
        serde_json::json!({
            "schema": 1,
            "installed": self.record.is_some(),
            "target": plan.map(|plan| plan.target).unwrap_or("compose"),
            "reach": plan.map(|plan| plan.reach.name()).unwrap_or("keep-data"),
            "dir": self.record.as_ref().map(|record| record.dir.clone()),
            "plan": steps,
            "changes": steps,
            "kept": kept,
            "keeps": kept,
            "left": plan.map(|plan| plan.left.clone()).unwrap_or_default(),
            "notes": plan.map(|plan| plan.notes.clone()).unwrap_or_default(),
            "refused": plan.map(|plan| plan.refused.clone()).unwrap_or_default(),
            "manual": plan.map(|plan| plan.manual.clone()).unwrap_or_default(),
            "removed": self.applied,
            "residual": self.residual,
            "failed": self.failed,
            "backup": self.backup.as_ref().map(|path| path.display().to_string()),
            "backup_planned": plan.and_then(|plan| plan.backup.as_ref()).map(|path| path.display().to_string()),
            "error": error,
        })
    }
}

/// The file a purge leaves until its run completes, naming the backup it took.
pub(crate) const PENDING: &str = "uninstall-pending";

/// Runs the verb and returns the process exit code.
pub fn run(dir: &Path, request: &Request) -> i32 {
    if let Err(message) = check_receipt(request) {
        if request.json {
            println!(
                "{}",
                serde_json::json!({
                    "schema": 1,
                    "installed": false,
                    "target": "compose",
                    "plan": [],
                    "changes": [],
                    "kept": [],
                    "keeps": [],
                    "manual": [],
                    "error": { "kind": "refused", "message": message },
                })
            );
        } else {
            eprintln!("{}", request.output.failure(&message));
        }
        return 2;
    }
    let mut seam = ProcessSeam;
    let outcome = execute(dir, request, &mut seam);
    let receipt_ok = emit(&outcome, request);
    if !receipt_ok {
        return 1;
    }
    outcome.code()
}

/// A receipt is a new file. Writing over an existing path could replace one of
/// the install's own files, and a preview writes the receipt too.
fn check_receipt(request: &Request) -> Result<(), String> {
    let Some(path) = &request.receipt else {
        return Ok(());
    };
    if path.exists() {
        return Err(format!(
            "the receipt path {} already exists. Uninstall writes a receipt to a new file so it \
             cannot replace one of the install's files; choose a path that does not exist.",
            path.display()
        ));
    }
    Ok(())
}

/// What this run prints and writes as its receipt.
fn receipt_text(outcome: &Outcome, request: &Request) -> String {
    if request.json {
        return outcome.json();
    }
    // A numbered plan is a preview. Once the run applied the plan, the receipt
    // is what says what ran, what was kept and what is manual, so `--plan
    // --apply` keeps the receipt rather than replacing it with the plan.
    if request.plan_only && !request.apply {
        return outcome
            .record
            .as_ref()
            .and_then(|record| {
                let health = grammar::health_sentence(Path::new(&record.dir));
                let mut doc = Document::new(
                    request.output,
                    &record.version,
                    Path::new(&record.dir),
                    &record.profile,
                    &health,
                );
                let plan = outcome.plan.as_ref()?;
                doc.section(
                    grammar::REMOVE_WILL_REMOVE,
                    &plan_steps(plan, request.output),
                );
                let mut keep = if plan.kept.is_empty() {
                    "  nothing".to_string()
                } else {
                    plan.kept
                        .iter()
                        .map(|item| format!("  - {item}"))
                        .collect::<Vec<_>>()
                        .join("\n")
                };
                if !plan.left.is_empty() {
                    keep.push_str("\n  left alone (ownership not proved):");
                    for item in &plan.left {
                        keep.push_str(&format!("\n    - {item}"));
                    }
                }
                doc.section(grammar::REMOVE_WILL_KEEP, &keep);
                if !plan.manual.is_empty() {
                    doc.section(
                        grammar::AFTER_THIS,
                        &plan
                            .manual
                            .iter()
                            .map(|item| format!("  - {item}"))
                            .collect::<Vec<_>>()
                            .join("\n"),
                    );
                }
                Some(doc.finish(Some(&uninstall_next(Path::new(&record.dir), request))))
            })
            .unwrap_or_default();
    }
    render_human(outcome, request)
}

/// The plan as a numbered list, with the notes and the manual items.
///
/// It is what `--plan` prints and what a purge writes to stderr before it asks
/// for confirmation. The numbered steps alone hid the notes and the manual
/// items, and the object-store warning is a manual item: without them an
/// operator could confirm a purge without seeing that a volume's contents are
/// not in the dump.
fn plan_steps(plan: &RemovalPlan, output: Output) -> String {
    if plan.steps.is_empty() {
        return "  nothing: no resource of this install is left.".to_string();
    }
    let mut body = plan
        .steps
        .iter()
        .enumerate()
        .map(|(index, step)| {
            grammar::step_line(
                output,
                index,
                &step.headline(),
                &step.reason,
                &step.resource,
            )
        })
        .collect::<Vec<_>>()
        .join("\n");
    if !plan.refused.is_empty() {
        body.push_str("\n  refused, because ownership is not proved:");
        for item in &plan.refused {
            body.push_str(&format!("\n    - {item}"));
        }
    }
    if !plan.notes.is_empty() {
        body.push_str("\n  notes:");
        for note in &plan.notes {
            body.push_str(&format!("\n    - {note}"));
        }
    }
    body
}

fn uninstall_next(dir: &Path, request: &Request) -> String {
    if request.apply {
        grammar::status_next(dir)
    } else {
        let mut command = format!(
            "marula uninstall --dir {}",
            grammar::shell_arg(&dir.display().to_string())
        );
        if request.purge {
            command.push_str(" --purge");
        }
        if request.remove_images {
            command.push_str(" --remove-images");
        }
        if request.no_backup {
            command.push_str(" --no-backup");
        }
        command.push_str(" --apply");
        format!("Run `{command}` to remove it.")
    }
}

fn plan_preview(plan: &RemovalPlan, output: Output) -> String {
    let mut text = format!("{}\n", grammar::REMOVE_WILL_REMOVE);
    text.push_str(&plan_steps(plan, output));
    if !plan.manual.is_empty() {
        text.push_str(&format!("\n\n{}\n", grammar::AFTER_THIS));
        for item in &plan.manual {
            text.push_str(&format!("  - {item}\n"));
        }
    }
    text.trim_end().to_string()
}

fn emit(outcome: &Outcome, request: &Request) -> bool {
    let text = receipt_text(outcome, request);
    let mut receipt_ok = true;
    if let Some(path) = &request.receipt {
        if let Err(error) = write_new_owner_only(path, format!("{text}\n").as_bytes()) {
            eprintln!("could not write the receipt to {}: {error}", path.display());
            receipt_ok = false;
        }
    }
    if !text.is_empty() {
        println!("{text}");
    }
    if let Some(message) = &outcome.message {
        eprintln!("{}", request.output.failure(message));
    }
    receipt_ok
}

pub(crate) fn execute(dir: &Path, request: &Request, seam: &mut dyn CommandSeam) -> Outcome {
    let mut outcome = Outcome::default();
    let descriptor = crate::deploy::descriptor();
    let record = match record::detect(dir, descriptor.core_version) {
        Detection::Recorded(record) => record,
        Detection::Adopted { profile, .. } => {
            outcome.verdict = Verdict::Refused;
            outcome.message = Some(no_record_message(dir, profile.as_deref()));
            return outcome;
        }
        Detection::None => {
            outcome.verdict = Verdict::Refused;
            outcome.message = Some(no_record_message(dir, None));
            return outcome;
        }
        Detection::Refused { reason } => {
            outcome.verdict = Verdict::Refused;
            outcome.message = Some(reason);
            return outcome;
        }
    };
    outcome.record = Some(record.clone());
    if record.target != "compose" {
        // The record names the shape. A Helm or cloud install is removed by
        // whoever owns that release, and a Compose teardown of a same-named
        // project would be a different install's resources.
        outcome.verdict = Verdict::Refused;
        outcome.message = Some(format!(
            "install.json records the {} target. `marula uninstall` removes a Compose install \
             only; a {} release belongs to {}, not to this command.",
            record.target,
            record.target,
            owner_of(&record.target)
        ));
        return outcome;
    }
    let target = super::removal_compose::ComposeRemoval::new(&record, dir);
    match converge(&record, &target, request, seam, &mut outcome) {
        Ok(()) => {}
        Err(RemovalError::Refused(message)) => {
            outcome.verdict = Verdict::Refused;
            outcome.message = Some(message);
        }
        Err(RemovalError::Failed(message)) => {
            outcome.verdict = Verdict::Failed;
            outcome.message = Some(message);
        }
        Err(RemovalError::NeedsPerson(message)) => {
            outcome.verdict = Verdict::NeedsPerson;
            outcome.message = Some(message);
        }
    }
    outcome
}

/// The shared lifecycle lock, held across planning-at-apply-time and execution.
///
/// Two purges of the same install would otherwise each reserve a backup leaf
/// and schedule the other's for deletion; the shared lock also excludes an
/// update or reconfigure committed inside the same recovery window.
struct InstallLock {
    _inner: super::lock::InstallLock,
}

impl InstallLock {
    fn acquire(dir: &Path) -> Result<Self, RemovalError> {
        super::lock::InstallLock::acquire(dir)
            .map(|inner| Self { _inner: inner })
            .map_err(RemovalError::Refused)
    }
}

fn converge(
    record: &InstallRecord,
    target: &dyn RemovalTarget,
    request: &Request,
    seam: &mut dyn CommandSeam,
    outcome: &mut Outcome,
) -> Result<(), RemovalError> {
    let observed = target.observe(seam)?;
    let plan = target.plan_removal(record, request, &observed)?;
    let needs_confirmation = plan.reach == Reach::Purge && request.apply && !request.yes;
    outcome.plan = Some(plan.clone());
    if !plan.refused.is_empty() {
        return Err(RemovalError::Refused(plan.refused.join("\n")));
    }
    if needs_confirmation {
        // The prompt names only the install directory. The plan itself — the
        // steps, the notes and the manual items, the object-store warning
        // among them — goes to stderr first, so the operator confirms what
        // will run. Stdout stays clear for the one final receipt.
        eprintln!("{}", plan_preview(&plan, request.output));
        eprintln!();
        confirm(record, request)?;
    }
    if !request.apply {
        return Ok(());
    }
    let _lock = InstallLock::acquire(&plan.dir)?;
    // The plan waited while the operator confirmed and (for a purge) while the
    // dump ran. Read the daemon again and refuse if a resource that looks like
    // this install's can no longer be proved; `down` selects by project label
    // at execution time, so a conflict that appeared after planning must stop
    // the run rather than be discovered by it.
    let fresh = target.observe(seam)?;
    let check = target.plan_removal(record, request, &fresh)?;
    if !check.refused.is_empty() {
        return Err(RemovalError::Refused(format!(
            "the daemon changed while this plan waited: {}. Nothing was removed.",
            check.refused.join(" ")
        )));
    }
    // Postgres can start between the two observations, and the planner then
    // takes a new dump instead of reusing the checkpointed one. The plan that
    // runs is the one the operator confirmed, so a revalidated plan that
    // decides the backup differently, or removes different resources, stops
    // the run and is shown for a fresh confirmation instead.
    if !same_removal(&plan, &check) {
        outcome.plan = Some(check.clone());
        return Err(RemovalError::NeedsPerson(format!(
            "the daemon changed while this plan waited, so the plan you confirmed is not the one \
             that would run now: {}. Nothing was removed. The plan above is the current one; run \
             the command again to confirm it.",
            describe_change(&plan, &check)
        )));
    }
    let applied = target.apply_removal(&plan, seam);
    outcome.applied = applied.done;
    outcome.residual = applied.residual;
    outcome.failed = applied.failed.clone();
    outcome.backup = verified_backup(&plan);
    if let Some(failed) = applied.failed {
        return Err(RemovalError::Failed(format!(
            "the removal stopped: {failed}. Nothing after that step ran; run the same command \
             again to finish what is left."
        )));
    }
    // A keep-data run does not own the checkpoint an interrupted purge left, and
    // clearing it would strand that purge: the stack is down, and the dump it
    // took is the only one available.
    if plan.reach == Reach::Purge {
        clear_pending(record);
    }
    Ok(())
}

/// The backup a run actually produced: `run_step` publishes `marula.dump` only
/// after `pg_dump` exits zero, so a planned path without it is not a backup.
fn verified_backup(plan: &RemovalPlan) -> Option<PathBuf> {
    plan.backup
        .as_ref()
        .filter(|leaf| leaf.join("marula.dump").is_file())
        .cloned()
}

/// Clears the purge checkpoint once a run has completed.
///
/// A stale checkpoint is harmless (the next purge resumes from a backup that is
/// still there), so a failure to remove it is reported and does not fail a run
/// that already removed everything.
fn clear_pending(record: &InstallRecord) {
    let path = Path::new(&record.dir).join(PENDING);
    match std::fs::remove_file(&path) {
        Ok(()) => {}
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
        Err(error) => eprintln!("could not remove {}: {error}", path.display()),
    }
}

/// How a plan treats the database before it removes anything.
#[derive(Debug, Clone, PartialEq, Eq)]
enum BackupDecision {
    /// No dump and no env copy.
    None,
    /// A dump is taken now.
    Fresh,
    /// The dump a checkpoint names is reused.
    Resume(PathBuf),
}

fn backup_decision(plan: &RemovalPlan) -> BackupDecision {
    let dumps = plan.steps.iter().any(|step| {
        matches!(&step.kind, RemovalStepKind::Run { args, stdout_to: Some(_), .. }
            if args.iter().any(|arg| arg == "pg_dump"))
    });
    match (dumps, plan.backup.as_deref()) {
        (true, _) => BackupDecision::Fresh,
        (false, Some(leaf)) => BackupDecision::Resume(leaf.to_path_buf()),
        (false, None) => BackupDecision::None,
    }
}

/// Whether a step writes the purge's own backup.
///
/// Those steps name a leaf a fresh plan reserves with a new timestamp, so two
/// plans taken a second apart carry different paths by design. The backup they
/// write is compared through [`BackupDecision`] instead.
fn is_backup_step(step: &RemovalStep, backup: Option<&Path>) -> bool {
    match &step.kind {
        RemovalStepKind::CreateDir { path } => backup == Some(path.as_path()),
        RemovalStepKind::CopyFile { to, .. } => backup.is_some_and(|leaf| to.starts_with(leaf)),
        RemovalStepKind::Run {
            stdout_to: Some(to),
            ..
        } => backup.is_some_and(|leaf| to.starts_with(leaf)),
        RemovalStepKind::WriteFile { path, .. } => path
            .file_name()
            .is_some_and(|name| name == std::ffi::OsStr::new(PENDING)),
        _ => false,
    }
}

/// The steps that change the host, in a form two plans can be compared by.
fn removal_steps(plan: &RemovalPlan) -> Vec<String> {
    plan.steps
        .iter()
        .filter(|step| !is_backup_step(step, plan.backup.as_deref()))
        .map(RemovalStep::headline)
        .collect()
}

/// Whether two plans would do the same thing to the host.
fn same_removal(confirmed: &RemovalPlan, fresh: &RemovalPlan) -> bool {
    backup_decision(confirmed) == backup_decision(fresh)
        && removal_steps(confirmed) == removal_steps(fresh)
}

/// What changed between the confirmed plan and the one a revalidation made.
fn describe_change(confirmed: &RemovalPlan, fresh: &RemovalPlan) -> String {
    match (backup_decision(confirmed), backup_decision(fresh)) {
        (BackupDecision::Resume(_), BackupDecision::Fresh) => {
            return "Postgres is running now, so a new dump would be taken instead of resuming \
                    the earlier one"
                .to_string()
        }
        (BackupDecision::Fresh, BackupDecision::Resume(_)) => {
            return "Postgres is no longer running, so the earlier dump would be resumed instead \
                    of taking a new one"
                .to_string()
        }
        (confirmed, fresh) if confirmed != fresh => {
            return "the backup decision changed".to_string()
        }
        _ => {}
    }
    "the resources to remove changed".to_string()
}

/// The typed confirmation a purge requires.
fn confirm(record: &InstallRecord, request: &Request) -> Result<(), RemovalError> {
    let expected = install_name(record);
    // The scriptable form. It is checked here rather than trusted from the
    // argument parser so a wrong name is the same refusal a mistyped prompt is.
    if let Some(answer) = &request.confirm {
        return confirm_name(record, answer);
    }
    if request.no_input {
        return Err(RemovalError::Refused(
            "--purge with --no-input is refused: a purge needs a typed confirmation. Pass \
             --confirm <name> (or the older --yes) to confirm it in a script."
                .to_string(),
        ));
    }
    let stdin = std::io::stdin();
    if !stdin.is_terminal() {
        return Err(RemovalError::Refused(format!(
            "a purge needs a typed confirmation, and this run is not interactive. Pass \
             --confirm {expected} (or the older --yes) to confirm it in a script, or run it from \
             a terminal."
        )));
    }
    eprintln!(
        "This removes {}'s volumes, owned files and backups.\n\
         Type the install directory's name ({expected}) or `delete` to confirm:",
        record.dir
    );
    let mut line = String::new();
    std::io::BufRead::read_line(&mut stdin.lock(), &mut line).map_err(|error| {
        RemovalError::Failed(format!("could not read the confirmation: {error}"))
    })?;
    let answer = line.trim();
    confirm_name(record, answer)
}

/// The name a person types to confirm a purge.
fn install_name(record: &InstallRecord) -> String {
    Path::new(&record.dir)
        .file_name()
        .and_then(|name| name.to_str())
        .unwrap_or(record.dir.as_str())
        .to_string()
}

/// Whether an answer names this install.
///
/// The full path, its basename, and `delete` are accepted. The basename is what
/// the prompt asks for and what `--confirm` documents, because a path is the
/// thing a person gets wrong under pressure.
fn confirm_name(record: &InstallRecord, answer: &str) -> Result<(), RemovalError> {
    let expected = Path::new(&record.dir);
    let typed_path = Path::new(answer);
    if answer == "delete"
        || answer == install_name(record)
        || same_dir(answer, expected)
        || typed_path == expected
    {
        return Ok(());
    }
    Err(RemovalError::NeedsPerson(
        "the confirmation did not match, so nothing was removed.".to_string(),
    ))
}

/// Whether two paths name the same directory.
pub(crate) fn same_dir(left: &str, right: &Path) -> bool {
    if left.trim().is_empty() {
        return false;
    }
    let left = Path::new(left);
    same_path(left, right)
}

pub(crate) fn same_path(left: &Path, right: &Path) -> bool {
    match (std::fs::canonicalize(left), std::fs::canonicalize(right)) {
        (Ok(left), Ok(right)) => left == right,
        _ => left == right,
    }
}

/// Who owns a release this command does not remove.
fn owner_of(target: &str) -> &'static str {
    match target {
        "helm" | "kubernetes" | "k8s" => {
            "the cluster's release owner, the person or pipeline that ran `helm install`"
        }
        "cloud" => "the provider that operates that release",
        _ => "whoever created it",
    }
}

fn no_record_message(dir: &Path, adopted: Option<&str>) -> String {
    let mut message = format!(
        "No install record in {}, so uninstall cannot prove which containers and volumes are \
         this install's. Nothing was removed. Run `marula status --dir {}` to check; a directory \
         from before `install.json` can be adopted first with `marula install --dir {} --apply`, \
         then run this again.",
        dir.display(),
        grammar::shell_arg(&dir.display().to_string()),
        grammar::shell_arg(&dir.display().to_string())
    );
    if let Some(profile) = adopted {
        message.push_str(&format!(
            " The env file looks like the {profile} shape; the install command records it."
        ));
    }
    message.push_str(
        " To remove it by hand, list the containers with `docker ps -a` and the volumes with \
         `docker volume ls`. Remove only the containers whose `com.docker.compose.project` label \
         names this install's project and whose `com.docker.compose.project.working_dir` label \
         names its directory. Leave every volume you cannot attribute to this install, and copy \
         any object-store volume separately: a database dump does not contain it.",
    );
    message
}

fn render_human(outcome: &Outcome, request: &Request) -> String {
    let Some(record) = &outcome.record else {
        return String::new();
    };
    let output = request.output;
    let dir = PathBuf::from(&record.dir);
    let health = grammar::health_sentence(&dir);
    let mut doc = Document::new(output, &record.version, &dir, &record.profile, &health);
    if let Some(plan) = &outcome.plan {
        let refused = !plan.refused.is_empty();
        let mut removed = plan_steps(plan, output);
        if refused {
            removed = format!(
                "  (every resource below is proved this install's before it is touched)\n{removed}"
            );
        }
        doc.section(grammar::REMOVE_WILL_REMOVE, &removed);

        let mut keep = if plan.kept.is_empty() {
            "  nothing".to_string()
        } else {
            plan.kept
                .iter()
                .map(|item| format!("  - {item}"))
                .collect::<Vec<_>>()
                .join("\n")
        };
        if !plan.left.is_empty() {
            keep.push_str("\n  left alone (ownership not proved):");
            for item in &plan.left {
                keep.push_str(&format!("\n    - {item}"));
            }
        }
        doc.section(grammar::REMOVE_WILL_KEEP, &keep);

        let done = !outcome.applied.is_empty();
        if !done {
            let mut after = if plan.manual.is_empty() {
                "  nothing".to_string()
            } else {
                plan.manual
                    .iter()
                    .map(|item| format!("  - {item}"))
                    .collect::<Vec<_>>()
                    .join("\n")
            };
            if !plan.notes.is_empty() {
                after.push_str("\n  notes:");
                for note in &plan.notes {
                    after.push_str(&format!("\n    - {note}"));
                }
            }
            doc.section(grammar::AFTER_THIS, &after);
        }
    }
    if !outcome.applied.is_empty() {
        let mut receipt = String::new();
        receipt.push_str("  what ran:");
        for line in &outcome.applied {
            receipt.push_str(&format!("\n    - {line}"));
        }
        if let Some(failed) = &outcome.failed {
            receipt.push_str(&format!("\n  stopped at: {failed}"));
        }
        if !outcome.residual.is_empty() {
            receipt.push_str("\n  residual (not removed):");
            for item in &outcome.residual {
                receipt.push_str(&format!("\n    - {item}"));
            }
        }
        if let Some(backup) = &outcome.backup {
            receipt.push_str(&format!("\n  backup (verified): {}", backup.display()));
        }
        if let Some(plan) = &outcome.plan {
            receipt.push_str("\n  kept:");
            for item in &plan.kept {
                receipt.push_str(&format!("\n    - {item}"));
            }
            receipt.push_str("\n  manual:");
            for item in &plan.manual {
                receipt.push_str(&format!("\n    - {item}"));
            }
        }
        doc.section(grammar::RECEIPT, &receipt);
    }
    if let Some(message) = &outcome.message {
        doc.blank();
        doc.line(message);
    }
    let next = if request.apply || outcome.plan.is_none() {
        grammar::status_next(&dir)
    } else {
        uninstall_next(&dir, request)
    };
    doc.finish(Some(&next))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::install::plan::{ImageSource, RestartPolicy};
    use std::sync::Mutex;

    const ENV: &str = "POSTGRES_PASSWORD=ownerpassword\n\
                       MARULA_APP_PASSWORD=apppassword\n\
                       MARULA_APP_DATABASE_URL=postgres://marula_app:apppassword@postgres:5432/marula\n";

    fn scratch(name: &str) -> PathBuf {
        let dir =
            std::env::temp_dir().join(format!("marula-uninstall-{name}-{}", uuid::Uuid::now_v7()));
        std::fs::create_dir_all(dir.join("deploy")).expect("a scratch dir");
        std::fs::write(dir.join("deploy/docker-compose.yml"), "services: {}\n")
            .expect("a compose file");
        std::fs::write(dir.join("marula.env"), ENV).expect("env");
        std::fs::write(dir.join("VERSION"), "0.9.0\n").expect("version");
        dir
    }

    fn record(dir: &Path) -> InstallRecord {
        let mut record = InstallRecord::new(
            dir,
            "split",
            "compose",
            "0.9.0",
            ImageSource::Build,
            RestartPolicy::UnlessStopped,
            &dir.join("deploy/docker-compose.yml"),
            std::collections::BTreeMap::new(),
        );
        for name in ["marula.env", "VERSION"] {
            let bytes = std::fs::read(dir.join(name)).expect("an owned file");
            record
                .files
                .insert(name.to_string(), record::sha256_hex(&bytes));
        }
        record
    }

    fn registry_record(dir: &Path) -> InstallRecord {
        let mut record = record(dir);
        record.images = ImageSource::Registry;
        record.image_base = Some("ghcr.io/marulahq/marula".to_string());
        record.image_digests.insert(
            "core-api".to_string(),
            "sha256:1111111111111111111111111111111111111111111111111111111111111111".to_string(),
        );
        record.image_digests.insert(
            "web".to_string(),
            "sha256:2222222222222222222222222222222222222222222222222222222222222222".to_string(),
        );
        record
    }

    fn target(dir: &Path) -> super::super::removal_compose::ComposeRemoval {
        super::super::removal_compose::ComposeRemoval::new(&record(dir), dir)
    }

    fn container(
        name: &str,
        project: &str,
        dir: &Path,
        service: &str,
        running: bool,
    ) -> ContainerFact {
        ContainerFact {
            name: name.to_string(),
            project: Some(project.to_string()),
            working_dir: Some(dir.display().to_string()),
            service: Some(service.to_string()),
            running,
        }
    }

    fn volume(name: &str, project: &str, dir: &Path) -> VolumeFact {
        VolumeFact {
            name: name.to_string(),
            project: Some(project.to_string()),
            working_dir: Some(dir.display().to_string()),
        }
    }

    /// A seam that records every command and fails the one a test names.
    #[derive(Default)]
    struct Recording {
        commands: Mutex<Vec<(String, Vec<String>)>>,
        fail_on: Option<&'static str>,
        /// The message a failing command answers with.
        failure: String,
        /// The project a `docker volume inspect` answers with.
        volume_project: Option<String>,
        /// The networks `docker network ls` names.
        networks: Vec<String>,
        /// The container IDs `docker ps -a` names.
        ids: Vec<String>,
        /// The container objects `docker inspect` describes, one per line.
        described: String,
    }

    impl Recording {
        fn failing_on(needle: &'static str) -> Self {
            Self {
                fail_on: Some(needle),
                ..Self::default()
            }
        }

        /// A seam whose failed command answers with `message`, as Docker does
        /// for an absent image or an unreachable daemon.
        fn failing_with(needle: &'static str, message: &str) -> Self {
            Self {
                fail_on: Some(needle),
                failure: message.to_string(),
                ..Self::default()
            }
        }

        fn with_volume_project(project: &str) -> Self {
            Self {
                volume_project: Some(project.to_string()),
                ..Self::default()
            }
        }

        /// A seam whose project network is still held by another container.
        fn with_networks(networks: &[&str]) -> Self {
            Self {
                networks: networks.iter().map(|name| name.to_string()).collect(),
                ..Self::default()
            }
        }

        fn taken(&self) -> Vec<(String, Vec<String>)> {
            self.commands.lock().expect("the recording").clone()
        }
    }

    impl CommandSeam for Recording {
        fn run(&mut self, program: &str, args: &[String]) -> Result<Vec<u8>, String> {
            self.commands
                .lock()
                .expect("the recording")
                .push((program.to_string(), args.to_vec()));
            let (program, args) = (program.to_string(), args.to_vec());
            if let Some(needle) = self.fail_on {
                if args.iter().any(|arg| arg == needle) {
                    let failure = if self.failure.is_empty() {
                        "refused"
                    } else {
                        self.failure.as_str()
                    };
                    return Err(format!("{program} {failure}"));
                }
            }
            if args.first().map(String::as_str) == Some("network")
                && args.get(1).map(String::as_str) == Some("ls")
            {
                let mut bytes = self.networks.join("\n").into_bytes();
                if !self.networks.is_empty() {
                    bytes.push(b'\n');
                }
                return Ok(bytes);
            }
            if args.first().map(String::as_str) == Some("ps") {
                let mut bytes = self.ids.join("\n").into_bytes();
                if !self.ids.is_empty() {
                    bytes.push(b'\n');
                }
                return Ok(bytes);
            }
            if args.first().map(String::as_str) == Some("inspect") {
                return Ok(self.described.clone().into_bytes());
            }
            if args.first().map(String::as_str) == Some("volume")
                && args.get(1).map(String::as_str) == Some("inspect")
            {
                let project = self.volume_project.as_deref().unwrap_or("marula");
                return Ok(format!("{{\"com.docker.compose.project\":\"{project}\"}}").into_bytes());
            }
            Ok(Vec::new())
        }
    }

    /// A target that answers observation from a fixture instead of a daemon.
    struct FixedTarget {
        inner: super::super::removal_compose::ComposeRemoval,
        observed: Observed,
    }

    impl RemovalTarget for FixedTarget {
        fn name(&self) -> &'static str {
            self.inner.name()
        }

        fn observe(&self, _seam: &mut dyn CommandSeam) -> Result<Observed, RemovalError> {
            Ok(self.observed.clone())
        }

        fn plan_removal(
            &self,
            record: &InstallRecord,
            request: &Request,
            observed: &Observed,
        ) -> Result<RemovalPlan, RemovalError> {
            self.inner.plan_removal(record, request, observed)
        }
    }

    #[test]
    fn the_default_plan_removes_services_and_keeps_the_data() {
        let dir = scratch("default");
        let record = record(&dir);
        let target = target(&dir);
        let observed = Observed {
            containers: vec![
                container("marula-core-api-1", "marula", &dir, "core-api", true),
                container("marula-postgres-1", "marula", &dir, "postgres", true),
            ],
            volumes: vec![volume("marula_pgdata", "marula", &dir)],
        };

        let plan = target
            .plan_removal(&record, &Request::default(), &observed)
            .expect("a plan");

        assert_eq!(plan.reach, Reach::KeepData);
        assert_eq!(plan.commands().len(), 1, "{:#?}", plan.commands());
        let (program, args) = &plan.commands()[0];
        assert_eq!(program, "docker");
        assert!(args.iter().any(|arg| arg == "down"), "{args:?}");
        assert!(!args.iter().any(|arg| arg == "--volumes"), "{args:?}");
        assert!(
            !plan.steps.iter().any(|step| matches!(
                &step.kind,
                RemovalStepKind::RemoveFile { path } if path.ends_with("marula.env")
            )),
            "the env file is kept: {:#?}",
            plan.steps
        );
        assert!(
            plan.kept.iter().any(|item| item.contains("marula_pgdata")),
            "the volume is named as kept: {:#?}",
            plan.kept
        );
        assert!(
            plan.manual
                .iter()
                .any(|item| item.contains("marula install --dir")),
            "the restart line is printed: {:#?}",
            plan.manual
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn purge_removes_only_the_volumes_whose_labels_match() {
        let dir = scratch("purge");
        let record = record(&dir);
        let target = target(&dir);
        let observed = Observed {
            containers: vec![container(
                "marula-postgres-1",
                "marula",
                &dir,
                "postgres",
                true,
            )],
            volumes: vec![
                volume("marula_pgdata", "marula", &dir),
                // Another project's volume: not named, not touched.
                volume("other_pgdata", "other", &dir),
            ],
        };

        let plan = target
            .plan_removal(
                &record,
                &Request {
                    purge: true,
                    no_backup: true,
                    ..Request::default()
                },
                &observed,
            )
            .expect("a plan");

        let removals: Vec<&String> = plan
            .steps
            .iter()
            .filter_map(|step| match &step.kind {
                RemovalStepKind::RemoveVolume { name, .. } => Some(name),
                _ => None,
            })
            .collect();
        assert_eq!(removals, vec!["marula_pgdata"], "{:#?}", plan.steps);
        assert!(
            !plan.steps.iter().any(|step| {
                matches!(&step.kind, RemovalStepKind::Run { args, .. }
                    if args.iter().any(|arg| arg == "other_pgdata"))
                    || matches!(&step.kind, RemovalStepKind::RemoveVolume { name, .. }
                        if name == "other_pgdata")
            }),
            "another project's volume is untouched: {:#?}",
            plan.steps
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_volume_named_like_ours_and_labelled_for_another_project_is_refused() {
        let dir = scratch("foreign-volume");
        let record = record(&dir);
        let target = target(&dir);
        let observed = Observed {
            containers: vec![container(
                "marula-postgres-1",
                "marula",
                &dir,
                "postgres",
                true,
            )],
            volumes: vec![VolumeFact {
                name: "marula_pgdata".to_string(),
                project: Some("someone-else".to_string()),
                working_dir: Some("/srv/other".to_string()),
            }],
        };

        let plan = target
            .plan_removal(
                &record,
                &Request {
                    purge: true,
                    no_backup: true,
                    ..Request::default()
                },
                &observed,
            )
            .expect("a plan");

        assert_eq!(plan.refused.len(), 1, "{:#?}", plan.refused);
        assert!(plan.refused[0].contains("marula_pgdata"));
        assert!(
            !plan
                .commands()
                .iter()
                .any(|(_, args)| args.iter().any(|arg| arg == "marula_pgdata")),
            "the foreign volume is never a command argument: {:#?}",
            plan.commands()
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_foreign_volume_does_not_block_the_default_reach() {
        let dir = scratch("foreign-keep");
        let record = record(&dir);
        let target = target(&dir);
        let observed = Observed {
            containers: vec![container(
                "marula-core-api-1",
                "marula",
                &dir,
                "core-api",
                true,
            )],
            volumes: vec![VolumeFact {
                name: "marula_pgdata".to_string(),
                project: Some("someone-else".to_string()),
                working_dir: Some("/srv/other".to_string()),
            }],
        };

        let plan = target
            .plan_removal(&record, &Request::default(), &observed)
            .expect("a plan");

        assert!(plan.refused.is_empty(), "{:#?}", plan.refused);
        assert!(
            plan.left.iter().any(|item| item.contains("marula_pgdata")),
            "the foreign volume is named: {:#?}",
            plan.left
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_container_with_this_project_and_another_working_dir_is_refused() {
        let dir = scratch("foreign-container");
        let record = record(&dir);
        let target = target(&dir);
        let observed = Observed {
            containers: vec![ContainerFact {
                name: "marula-core-api-1".to_string(),
                project: Some("marula".to_string()),
                working_dir: Some("/srv/other".to_string()),
                service: Some("core-api".to_string()),
                running: true,
            }],
            volumes: Vec::new(),
        };

        let plan = target
            .plan_removal(&record, &Request::default(), &observed)
            .expect("a plan");

        assert_eq!(plan.refused.len(), 1, "{:#?}", plan.refused);
        assert!(plan.refused[0].contains("/srv/other"));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn remove_images_removes_only_the_pinned_images() {
        let dir = scratch("images");
        let record = registry_record(&dir);
        let target = super::super::removal_compose::ComposeRemoval::new(&record, &dir);
        let observed = Observed::default();

        let plan = target
            .plan_removal(
                &record,
                &Request {
                    remove_images: true,
                    ..Request::default()
                },
                &observed,
            )
            .expect("a plan");

        let images: Vec<String> = plan.images.clone();
        assert_eq!(images.len(), 2, "{images:?}");
        assert!(images.iter().all(|image| image.contains("@sha256:")));
        assert!(
            plan.steps
                .iter()
                .any(|step| matches!(step.kind, RemovalStepKind::RemoveImage { .. })),
            "the image removal is a step: {:#?}",
            plan.steps
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn images_stay_when_the_flag_is_absent() {
        let dir = scratch("no-images");
        let record = registry_record(&dir);
        let target = super::super::removal_compose::ComposeRemoval::new(&record, &dir);

        let plan = target
            .plan_removal(&record, &Request::default(), &Observed::default())
            .expect("a plan");

        assert!(plan.images.is_empty(), "{:#?}", plan.images);
        assert!(
            !plan
                .steps
                .iter()
                .any(|step| matches!(step.kind, RemovalStepKind::RemoveImage { .. })),
            "no image is removed by default: {:#?}",
            plan.steps
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_failed_compose_down_stops_the_run_and_a_rerun_completes_it() {
        let dir = scratch("down-fails");
        let record = record(&dir);
        let target = target(&dir);
        let observed = Observed {
            containers: vec![container(
                "marula-postgres-1",
                "marula",
                &dir,
                "postgres",
                true,
            )],
            volumes: vec![volume("marula_pgdata", "marula", &dir)],
        };
        let request = Request {
            purge: true,
            no_backup: true,
            apply: true,
            yes: true,
            ..Request::default()
        };
        let plan = target
            .plan_removal(&record, &request, &observed)
            .expect("a plan");

        let mut failing = Recording::failing_on("down");
        let applied = target.apply_removal(&plan, &mut failing);
        assert!(
            applied
                .failed
                .as_ref()
                .is_some_and(|f| f.contains("Compose project")),
            "{applied:#?}"
        );
        assert!(
            !failing
                .taken()
                .iter()
                .any(|(_, args)| args.first().is_some_and(|arg| arg == "volume")),
            "no volume was removed after the failure: {:#?}",
            failing.taken()
        );

        let mut second = Recording::default();
        let applied = target.apply_removal(&plan, &mut second);
        assert!(applied.failed.is_none(), "{applied:#?}");
        assert_eq!(
            second
                .taken()
                .iter()
                .filter(|(_, args)| args.first().is_some_and(|a| a == "volume")
                    && args.get(1).is_some_and(|a| a == "rm"))
                .count(),
            1,
            "the rerun removed the volume: {:#?}",
            second.taken()
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_purge_with_the_typed_name_confirms_without_a_prompt() {
        let dir = scratch("confirm-name");
        let record = record(&dir);
        let name = dir
            .file_name()
            .and_then(|name| name.to_str())
            .expect("a basename")
            .to_string();
        let observed = Observed {
            containers: vec![container(
                "marula-postgres-1",
                "marula",
                &dir,
                "postgres",
                true,
            )],
            volumes: vec![volume("marula_pgdata", "marula", &dir)],
        };
        let target = FixedTarget {
            inner: target(&dir),
            observed,
        };
        let request = Request {
            purge: true,
            no_backup: true,
            apply: true,
            confirm: Some(name),
            ..Request::default()
        };
        let mut seam = Recording::default();
        let mut outcome = Outcome::default();

        converge(&record, &target, &request, &mut seam, &mut outcome)
            .expect("the typed name confirms the purge");

        assert!(!seam.taken().is_empty(), "the teardown ran");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_wrong_confirmation_name_removes_nothing() {
        let dir = scratch("confirm-wrong");
        let record = record(&dir);
        let observed = Observed {
            containers: vec![container(
                "marula-postgres-1",
                "marula",
                &dir,
                "postgres",
                true,
            )],
            volumes: vec![volume("marula_pgdata", "marula", &dir)],
        };
        let target = FixedTarget {
            inner: target(&dir),
            observed,
        };
        let request = Request {
            purge: true,
            no_backup: true,
            apply: true,
            confirm: Some("another-install".to_string()),
            ..Request::default()
        };
        let mut seam = Recording::default();
        let mut outcome = Outcome::default();

        let error = converge(&record, &target, &request, &mut seam, &mut outcome)
            .expect_err("a wrong name is not a confirmation");

        assert!(matches!(error, RemovalError::NeedsPerson(_)), "{error:?}");
        assert!(seam.taken().is_empty(), "nothing ran: {:#?}", seam.taken());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_purge_without_confirmation_removes_nothing() {
        let dir = scratch("confirm");
        let record = record(&dir);
        let observed = Observed {
            containers: vec![container(
                "marula-postgres-1",
                "marula",
                &dir,
                "postgres",
                true,
            )],
            volumes: vec![volume("marula_pgdata", "marula", &dir)],
        };
        let target = FixedTarget {
            inner: target(&dir),
            observed,
        };
        let request = Request {
            purge: true,
            no_backup: true,
            apply: true,
            no_input: true,
            ..Request::default()
        };
        let mut seam = Recording::default();
        let mut outcome = Outcome::default();

        let error = converge(&record, &target, &request, &mut seam, &mut outcome)
            .expect_err("a purge needs a confirmation");

        assert!(matches!(error, RemovalError::Refused(_)), "{error:?}");
        assert!(seam.taken().is_empty(), "nothing ran: {:#?}", seam.taken());
        assert!(outcome.plan.is_some(), "the plan is still printed");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_plan_only_purge_does_not_ask_for_confirmation() {
        let dir = scratch("plan-purge");
        let record = record(&dir);
        let observed = Observed {
            containers: vec![container(
                "marula-postgres-1",
                "marula",
                &dir,
                "postgres",
                true,
            )],
            volumes: vec![volume("marula_pgdata", "marula", &dir)],
        };
        let target = FixedTarget {
            inner: target(&dir),
            observed,
        };
        let request = Request {
            purge: true,
            no_backup: true,
            no_input: true,
            ..Request::default()
        };
        let mut seam = Recording::default();
        let mut outcome = Outcome::default();

        converge(&record, &target, &request, &mut seam, &mut outcome)
            .expect("a plan-only purge is not an act");

        assert_eq!(outcome.verdict, Verdict::Ok);
        assert!(seam.taken().is_empty(), "nothing ran: {:#?}", seam.taken());
        assert!(outcome.plan.is_some());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_mismatched_volume_working_dir_does_not_block_the_default_reach() {
        let dir = scratch("volume-wd");
        let record = record(&dir);
        let target = target(&dir);
        let observed = Observed {
            containers: vec![container(
                "marula-core-api-1",
                "marula",
                &dir,
                "core-api",
                true,
            )],
            volumes: vec![VolumeFact {
                name: "marula_pgdata".to_string(),
                project: Some("marula".to_string()),
                working_dir: Some("/srv/other".to_string()),
            }],
        };

        let plan = target
            .plan_removal(&record, &Request::default(), &observed)
            .expect("a plan");

        assert!(plan.refused.is_empty(), "{:#?}", plan.refused);
        assert!(
            plan.left.iter().any(|item| item.contains("marula_pgdata")),
            "the volume is named: {:#?}",
            plan.left
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_dump_failure_stops_the_purge_before_a_removal() {
        let dir = scratch("dump-fails");
        let record = record(&dir);
        let target = target(&dir);
        let observed = Observed {
            containers: vec![container(
                "marula-postgres-1",
                "marula",
                &dir,
                "postgres",
                true,
            )],
            volumes: vec![volume("marula_pgdata", "marula", &dir)],
        };
        let request = Request {
            purge: true,
            apply: true,
            yes: true,
            ..Request::default()
        };
        let plan = target
            .plan_removal(&record, &request, &observed)
            .expect("a plan");
        assert!(plan.backup.is_some(), "the plan takes a backup");

        let mut failing = Recording::failing_on("pg_dump");
        let applied = target.apply_removal(&plan, &mut failing);
        assert!(applied.failed.as_ref().is_some_and(|f| f.contains("dump")));
        assert!(
            !failing
                .taken()
                .iter()
                .any(|(_, args)| args.iter().any(|arg| arg == "down")),
            "the compose project is not taken down after a failed dump: {:#?}",
            failing.taken()
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_purge_with_the_stack_down_needs_no_backup() {
        let dir = scratch("down-stack");
        let record = record(&dir);
        let target = target(&dir);
        let observed = Observed {
            containers: vec![ContainerFact {
                name: "marula-postgres-1".to_string(),
                project: Some("marula".to_string()),
                working_dir: Some(dir.display().to_string()),
                service: Some("postgres".to_string()),
                running: false,
            }],
            volumes: vec![volume("marula_pgdata", "marula", &dir)],
        };

        let error = target
            .plan_removal(
                &record,
                &Request {
                    purge: true,
                    ..Request::default()
                },
                &observed,
            )
            .expect_err("a dump cannot be taken");
        assert!(matches!(error, RemovalError::Refused(_)), "{error:?}");
        assert!(error.to_string().contains("--no-backup"));

        let plan = target
            .plan_removal(
                &record,
                &Request {
                    purge: true,
                    no_backup: true,
                    ..Request::default()
                },
                &observed,
            )
            .expect("--no-backup lets it proceed");
        assert!(plan.backup.is_none());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn no_record_refuses_and_names_the_manual_path() {
        let dir = scratch("no-record");
        let mut seam = Recording::default();
        let outcome = execute(&dir, &Request::default(), &mut seam);

        assert_eq!(outcome.code(), 2);
        let message = outcome.message.expect("a message");
        assert!(message.contains("docker ps -a"), "{message}");
        assert!(message.contains("docker volume ls"), "{message}");
        assert!(seam.taken().is_empty(), "nothing ran: {:#?}", seam.taken());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_pooled_install_takes_the_pooler_down_with_its_project() {
        let dir = scratch("pooled-down");
        std::fs::write(
            dir.join("marula.env"),
            "POSTGRES_PASSWORD=ownerpassword\n\
             MARULA_APP_PASSWORD=apppassword\n\
             MARULA_APP_DATABASE_URL=postgres://marula_app:apppassword@pgbouncer:6432/marula\n",
        )
        .expect("env");
        let record = record(&dir);
        let target = target(&dir);
        let plan = target
            .plan_removal(&record, &Request::default(), &Observed::default())
            .expect("a plan");

        let (_, args) = plan
            .commands()
            .into_iter()
            .find(|(_, args)| args.iter().any(|arg| arg == "down"))
            .expect("the teardown");
        assert!(
            args.windows(2)
                .any(|pair| pair[0] == "--profile" && pair[1] == "pooler"),
            "a pooled install's down must activate the pooler profile: {args:?}"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_demo_install_takes_its_profile_down_too() {
        let dir = scratch("demo-down");
        let mut record = record(&dir);
        record.profile = "demo".to_string();
        let target = target(&dir);
        let plan = target
            .plan_removal(&record, &Request::default(), &Observed::default())
            .expect("a plan");

        let (_, args) = plan
            .commands()
            .into_iter()
            .find(|(_, args)| args.iter().any(|arg| arg == "down"))
            .expect("the teardown");
        assert!(
            args.windows(2)
                .any(|pair| pair[0] == "--profile" && pair[1] == "demo"),
            "a demo install's one-shots live in a profile: {args:?}"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn the_command_sequence_is_exact() {
        let dir = scratch("sequence");
        let record = record(&dir);
        let target = target(&dir);
        let observed = Observed {
            containers: vec![container(
                "marula-postgres-1",
                "marula",
                &dir,
                "postgres",
                true,
            )],
            volumes: vec![volume("marula_pgdata", "marula", &dir)],
        };
        let plan = target
            .plan_removal(
                &record,
                &Request {
                    purge: true,
                    no_backup: true,
                    ..Request::default()
                },
                &observed,
            )
            .expect("a plan");

        let commands = plan.commands();
        assert_eq!(commands.len(), 3, "{commands:#?}");
        assert_eq!(commands[0].0, "docker");
        // The record stores the compose file canonical, so the command names the
        // canonical path even when the install directory came in through a
        // symlinked parent (`/tmp` on macOS).
        let compose_file =
            std::fs::canonicalize(dir.join("deploy/docker-compose.yml")).expect("the compose file");
        let expected_down: Vec<String> = vec![
            "compose".to_string(),
            "--project-name".to_string(),
            "marula".to_string(),
            "--env-file".to_string(),
            dir.join("marula.env").display().to_string(),
            "-f".to_string(),
            compose_file.display().to_string(),
            "down".to_string(),
            "--remove-orphans".to_string(),
        ];
        assert_eq!(commands[0].1, expected_down);
        assert_eq!(
            commands[1].1,
            vec![
                "volume".to_string(),
                "inspect".to_string(),
                "marula_pgdata".to_string(),
                "--format".to_string(),
                "{{json .Labels}}".to_string()
            ],
            "the volume's labels are re-read at removal time"
        );
        assert_eq!(
            commands[2].1,
            vec![
                "volume".to_string(),
                "rm".to_string(),
                "marula_pgdata".to_string()
            ]
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn the_backup_dump_uses_the_documented_command() {
        let dir = scratch("dump-command");
        let record = record(&dir);
        let target = target(&dir);
        let observed = Observed {
            containers: vec![container(
                "marula-postgres-1",
                "marula",
                &dir,
                "postgres",
                true,
            )],
            volumes: vec![volume("marula_pgdata", "marula", &dir)],
        };
        let plan = target
            .plan_removal(
                &record,
                &Request {
                    purge: true,
                    ..Request::default()
                },
                &observed,
            )
            .expect("a plan");

        let dump = plan
            .steps
            .iter()
            .find_map(|step| match &step.kind {
                RemovalStepKind::Run {
                    args,
                    stdout_to: Some(path),
                    ..
                } if args.iter().any(|arg| arg == "pg_dump") => Some((args.clone(), path.clone())),
                _ => None,
            })
            .expect("a dump step");
        let compose_file =
            std::fs::canonicalize(dir.join("deploy/docker-compose.yml")).expect("the compose file");
        assert_eq!(
            dump.0,
            vec![
                "compose".to_string(),
                "--project-name".to_string(),
                "marula".to_string(),
                "--env-file".to_string(),
                dir.join("marula.env").display().to_string(),
                "-f".to_string(),
                compose_file.display().to_string(),
                "exec".to_string(),
                "-T".to_string(),
                "postgres".to_string(),
                "pg_dump".to_string(),
                "-U".to_string(),
                "marula".to_string(),
                "-d".to_string(),
                "marula".to_string(),
                "-Fc".to_string(),
            ]
        );
        assert!(dump.1.ends_with("marula.dump"), "{}", dump.1.display());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_secret_never_reaches_the_rendered_plan() {
        let dir = scratch("secret");
        let record = record(&dir);
        let target = target(&dir);
        let observed = Observed {
            containers: vec![
                container("marula-core-api-1", "marula", &dir, "core-api", true),
                container("marula-postgres-1", "marula", &dir, "postgres", true),
            ],
            volumes: vec![volume("marula_pgdata", "marula", &dir)],
        };
        let plan = target
            .plan_removal(
                &record,
                &Request {
                    purge: true,
                    ..Request::default()
                },
                &observed,
            )
            .expect("a plan");
        let outcome = Outcome {
            record: Some(record.clone()),
            plan: Some(plan),
            ..Outcome::default()
        };
        let text = render_human(&outcome, &Request::default());
        let json = outcome.json();

        for secret in ["ownerpassword", "apppassword"] {
            assert!(!text.contains(secret), "{text}");
            assert!(!json.contains(secret), "{json}");
        }
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn unknown_files_are_named_and_left() {
        let dir = scratch("unknown");
        let record = record(&dir);
        std::fs::write(dir.join("operator-notes.txt"), "mine\n").expect("an unknown file");
        let target = target(&dir);
        let observed = Observed {
            containers: vec![container(
                "marula-core-api-1",
                "marula",
                &dir,
                "core-api",
                true,
            )],
            volumes: vec![volume("marula_pgdata", "marula", &dir)],
        };

        let plan = target
            .plan_removal(
                &record,
                &Request {
                    purge: true,
                    no_backup: true,
                    ..Request::default()
                },
                &observed,
            )
            .expect("a plan");

        assert!(
            plan.left
                .iter()
                .any(|item| item.contains("operator-notes.txt")),
            "the unknown file is named: {:#?}",
            plan.left
        );
        assert!(
            !plan.steps.iter().any(|step| matches!(
                &step.kind,
                RemovalStepKind::RemoveFile { path } if path.ends_with("operator-notes.txt")
            )),
            "the unknown file is not removed: {:#?}",
            plan.steps
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_purge_writes_the_backup_before_it_removes_anything() {
        let dir = scratch("purge-backup");
        let record = record(&dir);
        let target = target(&dir);
        let observed = Observed {
            containers: vec![container(
                "marula-postgres-1",
                "marula",
                &dir,
                "postgres",
                true,
            )],
            volumes: vec![volume("marula_pgdata", "marula", &dir)],
        };
        let request = Request {
            purge: true,
            apply: true,
            yes: true,
            ..Request::default()
        };
        let plan = target
            .plan_removal(&record, &request, &observed)
            .expect("a plan");
        let leaf = plan.backup.clone().expect("a backup leaf");

        let mut seam = Recording::default();
        let applied = target.apply_removal(&plan, &mut seam);
        assert!(applied.failed.is_none(), "{applied:#?}");
        assert!(
            leaf.join("marula.env").is_file(),
            "the env copy is taken: {}",
            leaf.display()
        );
        assert!(
            leaf.join("marula.dump").is_file(),
            "the dump is written: {}",
            leaf.display()
        );
        assert_eq!(
            std::fs::read_to_string(leaf.join("marula.env")).expect("the copy"),
            ENV,
            "the env copy is the file's bytes"
        );
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt as _;
            let mode = std::fs::metadata(leaf.join("marula.dump"))
                .expect("metadata")
                .permissions()
                .mode()
                & 0o777;
            assert_eq!(mode, 0o600, "the dump is owner-only");
        }
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn the_receipt_is_written_owner_only() {
        let dir = scratch("receipt-mode");
        let path = dir.join("receipt.txt");
        write_owner_only(&path, b"removed marula_pgdata\n").expect("a write");
        assert_eq!(
            std::fs::read_to_string(&path).expect("the receipt"),
            "removed marula_pgdata\n"
        );
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt as _;
            let mode = std::fs::metadata(&path)
                .expect("metadata")
                .permissions()
                .mode()
                & 0o777;
            assert_eq!(mode, 0o600);
        }
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_build_install_pins_no_image_to_remove() {
        let dir = scratch("build-images");
        let record = record(&dir);
        let target = target(&dir);

        let plan = target
            .plan_removal(
                &record,
                &Request {
                    remove_images: true,
                    ..Request::default()
                },
                &Observed::default(),
            )
            .expect("a plan");

        assert!(plan.images.is_empty());
        assert!(
            plan.notes
                .iter()
                .any(|note| note.contains("builds its images")),
            "{:#?}",
            plan.notes
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_normal_install_is_labelled_with_the_compose_parent() {
        let dir = scratch("compose-parent");
        let record = record(&dir);
        let target = target(&dir);
        // Compose's project directory is the first compose file's parent, so a
        // normal install in `<dir>` with its file in `<dir>/deploy` records
        // `<dir>/deploy`.
        let observed = Observed {
            containers: vec![container(
                "marula-core-api-1",
                "marula",
                &dir.join("deploy"),
                "core-api",
                true,
            )],
            volumes: vec![volume("marula_pgdata", "marula", &dir)],
        };

        let plan = target
            .plan_removal(&record, &Request::default(), &observed)
            .expect("a plan");

        assert!(plan.refused.is_empty(), "{:#?}", plan.refused);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_container_without_a_working_dir_label_is_refused() {
        let dir = scratch("no-working-dir");
        let record = record(&dir);
        let target = target(&dir);
        let observed = Observed {
            containers: vec![ContainerFact {
                name: "marula-core-api-1".to_string(),
                project: Some("marula".to_string()),
                working_dir: None,
                service: Some("core-api".to_string()),
                running: true,
            }],
            volumes: Vec::new(),
        };

        let plan = target
            .plan_removal(&record, &Request::default(), &observed)
            .expect("a plan");

        assert_eq!(plan.refused.len(), 1, "{:#?}", plan.refused);
        assert!(plan.refused[0].contains("no working-directory label"));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_volume_relabelled_before_removal_is_not_deleted() {
        let dir = scratch("relabelled");
        let record = record(&dir);
        let target = target(&dir);
        let observed = Observed {
            containers: vec![container(
                "marula-postgres-1",
                "marula",
                &dir,
                "postgres",
                true,
            )],
            volumes: vec![volume("marula_pgdata", "marula", &dir)],
        };
        let plan = target
            .plan_removal(
                &record,
                &Request {
                    purge: true,
                    no_backup: true,
                    ..Request::default()
                },
                &observed,
            )
            .expect("a plan");

        let mut seam = Recording::with_volume_project("another-project");
        let applied = target.apply_removal(&plan, &mut seam);

        assert!(
            applied
                .failed
                .as_ref()
                .is_some_and(|f| f.contains("another-project")),
            "{applied:#?}"
        );
        assert!(
            !seam
                .taken()
                .iter()
                .any(|(_, args)| args.first().is_some_and(|a| a == "volume")
                    && args.get(1).is_some_and(|a| a == "rm")),
            "the relabelled volume is not removed: {:#?}",
            seam.taken()
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[cfg(unix)]
    #[test]
    fn a_symlinked_backups_root_is_refused() {
        let dir = scratch("symlink-backups");
        let record = record(&dir);
        let target = target(&dir);
        let elsewhere = dir.join("elsewhere");
        std::fs::create_dir_all(&elsewhere).expect("the target directory");
        std::os::unix::fs::symlink(&elsewhere, dir.join("backups")).expect("the symlink");

        let error = target
            .plan_removal(
                &record,
                &Request {
                    purge: true,
                    ..Request::default()
                },
                &Observed {
                    containers: vec![container(
                        "marula-postgres-1",
                        "marula",
                        &dir,
                        "postgres",
                        true,
                    )],
                    volumes: vec![volume("marula_pgdata", "marula", &dir)],
                },
            )
            .expect_err("a purge does not follow a symlinked backups root");

        assert!(matches!(error, RemovalError::Refused(_)), "{error:?}");
        assert!(error.to_string().contains("symlink"));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_purge_resumes_from_its_checkpoint() {
        let dir = scratch("resume");
        let record = record(&dir);
        let target = target(&dir);
        let leaf = dir.join("backups/uninstall-20261212T101500Z");
        std::fs::create_dir_all(&leaf).expect("the backup leaf");
        std::fs::write(leaf.join("marula.dump"), "a dump\n").expect("the dump");
        std::fs::write(dir.join(PENDING), format!("{}\n", leaf.display())).expect("the checkpoint");

        // Postgres is down: a fresh purge would refuse, and this one resumes.
        let observed = Observed {
            containers: vec![ContainerFact {
                name: "marula-postgres-1".to_string(),
                project: Some("marula".to_string()),
                working_dir: Some(dir.display().to_string()),
                service: Some("postgres".to_string()),
                running: false,
            }],
            volumes: vec![volume("marula_pgdata", "marula", &dir)],
        };
        let plan = target
            .plan_removal(
                &record,
                &Request {
                    purge: true,
                    ..Request::default()
                },
                &observed,
            )
            .expect("a plan");

        assert_eq!(plan.backup.as_deref(), Some(leaf.as_path()));
        assert!(
            !plan
                .commands()
                .iter()
                .any(|(_, args)| args.iter().any(|arg| arg == "pg_dump")),
            "no second dump is taken: {:#?}",
            plan.commands()
        );
        assert!(
            plan.notes.iter().any(|note| note.contains("resuming")),
            "{:#?}",
            plan.notes
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_failed_volume_removal_keeps_the_record_for_a_rerun() {
        let dir = scratch("volume-fails");
        let record = record(&dir);
        std::fs::write(dir.join(record::FILE_NAME), "{}\n").expect("the record");
        let target = target(&dir);
        let observed = Observed {
            containers: vec![container(
                "marula-postgres-1",
                "marula",
                &dir,
                "postgres",
                true,
            )],
            volumes: vec![volume("marula_pgdata", "marula", &dir)],
        };
        let plan = target
            .plan_removal(
                &record,
                &Request {
                    purge: true,
                    no_backup: true,
                    ..Request::default()
                },
                &observed,
            )
            .expect("a plan");

        let mut seam = Recording::failing_on("rm");
        let applied = target.apply_removal(&plan, &mut seam);

        assert!(applied.failed.is_some(), "{applied:#?}");
        assert!(
            dir.join(record::FILE_NAME).is_file(),
            "the record survives a failed volume removal"
        );
        assert!(dir.join("marula.env").is_file(), "the env survives too");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn an_absent_image_counts_as_removed() {
        let dir = scratch("absent-image");
        let record = registry_record(&dir);
        let target = super::super::removal_compose::ComposeRemoval::new(&record, &dir);
        let plan = target
            .plan_removal(
                &record,
                &Request {
                    remove_images: true,
                    ..Request::default()
                },
                &Observed::default(),
            )
            .expect("a plan");

        // `image rm` and `image inspect` both answer "no such image", which is
        // what an image the previous run removed looks like.
        let mut seam = Recording::failing_with("image", "Error: No such image");
        let applied = target.apply_removal(&plan, &mut seam);

        assert!(applied.failed.is_none(), "{applied:#?}");
        assert!(
            applied
                .done
                .iter()
                .any(|line| line.contains("already absent")),
            "{:#?}",
            applied.done
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn an_image_check_that_cannot_reach_docker_is_not_absence() {
        let dir = scratch("image-daemon-down");
        let record = registry_record(&dir);
        let target = super::super::removal_compose::ComposeRemoval::new(&record, &dir);
        let plan = target
            .plan_removal(
                &record,
                &Request {
                    remove_images: true,
                    ..Request::default()
                },
                &Observed::default(),
            )
            .expect("a plan");

        // The daemon went away between `down` and the image step. `inspect`
        // fails without saying the image is gone, so the image may still be
        // installed and the run must not claim it was removed.
        let mut seam = Recording::failing_with("image", "Cannot connect to the Docker daemon");
        let applied = target.apply_removal(&plan, &mut seam);

        assert!(
            applied
                .failed
                .as_ref()
                .is_some_and(|failure| failure.contains("could not be asked")),
            "{applied:#?}"
        );
        assert!(
            !applied
                .done
                .iter()
                .any(|line| line.contains("already absent")),
            "{:#?}",
            applied.done
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_backup_leaf_collision_stops_before_writing() {
        let dir = scratch("leaf-collision");
        let record = record(&dir);
        let target = target(&dir);
        let observed = Observed {
            containers: vec![container(
                "marula-postgres-1",
                "marula",
                &dir,
                "postgres",
                true,
            )],
            volumes: vec![volume("marula_pgdata", "marula", &dir)],
        };
        let plan = target
            .plan_removal(
                &record,
                &Request {
                    purge: true,
                    ..Request::default()
                },
                &observed,
            )
            .expect("a plan");
        let leaf = plan.backup.clone().expect("a backup leaf");
        std::fs::create_dir_all(&leaf).expect("another run's leaf");
        std::fs::write(leaf.join("marula.env"), "another run's copy\n").expect("its file");

        let mut seam = Recording::default();
        let applied = target.apply_removal(&plan, &mut seam);

        assert!(
            applied
                .failed
                .as_ref()
                .is_some_and(|f| f.contains("already exists")),
            "{applied:#?}"
        );
        assert_eq!(
            std::fs::read_to_string(leaf.join("marula.env")).expect("the other run's copy"),
            "another run's copy\n",
            "the other run's backup is not truncated"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_receipt_path_that_exists_is_refused() {
        let dir = scratch("receipt-exists");
        let taken = dir.join("marula.env");
        let request = Request {
            receipt: Some(taken.clone()),
            ..Request::default()
        };

        let error = check_receipt(&request).expect_err("an existing path is refused");
        assert!(error.contains("already exists"), "{error}");

        let fresh = Request {
            receipt: Some(dir.join("receipt.txt")),
            ..Request::default()
        };
        check_receipt(&fresh).expect("a new path is accepted");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_non_compose_record_is_refused_before_docker() {
        let dir = scratch("helm");
        let mut record = record(&dir);
        record.target = "helm".to_string();
        std::fs::write(
            dir.join(record::FILE_NAME),
            record.to_json().expect("a record"),
        )
        .expect("the record");
        let mut seam = Recording::default();

        let outcome = execute(&dir, &Request::default(), &mut seam);

        assert_eq!(outcome.code(), 2);
        let message = outcome.message.expect("a message");
        assert!(message.contains("helm"), "{message}");
        assert!(message.contains("release owner"), "{message}");
        assert!(
            seam.taken().is_empty(),
            "no docker ran: {:#?}",
            seam.taken()
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_second_uninstall_of_the_same_install_is_locked_out() {
        let dir = scratch("lock");
        let first = InstallLock::acquire(&dir).expect("the first lock");
        let second_dir = dir.clone();
        let refused = std::thread::spawn(move || InstallLock::acquire(&second_dir).is_err())
            .join()
            .expect("thread");
        assert!(
            refused,
            "a second run is refused while the first holds the lock"
        );
        drop(first);
        InstallLock::acquire(&dir).expect("the lock is released");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_file_that_is_not_a_backup_is_left() {
        let dir = scratch("backup-filter");
        let record = record(&dir);
        let target = target(&dir);
        let backups = dir.join("backups");
        std::fs::create_dir_all(backups.join("repair-20261212T000000Z")).expect("a backup");
        std::fs::write(backups.join("operator-notes.txt"), "mine\n").expect("an operator file");

        let plan = target
            .plan_removal(
                &record,
                &Request {
                    purge: true,
                    no_backup: true,
                    ..Request::default()
                },
                &Observed {
                    containers: vec![container(
                        "marula-postgres-1",
                        "marula",
                        &dir,
                        "postgres",
                        true,
                    )],
                    volumes: vec![volume("marula_pgdata", "marula", &dir)],
                },
            )
            .expect("a plan");

        assert!(
            plan.left
                .iter()
                .any(|item| item.contains("operator-notes.txt")),
            "{:#?}",
            plan.left
        );
        assert!(
            plan.steps.iter().any(|step| matches!(
                &step.kind,
                RemovalStepKind::RemoveDirTree { path }
                    if path.ends_with("repair-20261212T000000Z")
            )),
            "the real backup is removed: {:#?}",
            plan.steps
        );
        assert!(
            !plan.steps.iter().any(|step| matches!(
                &step.kind,
                RemovalStepKind::RemoveFile { path } if path.ends_with("operator-notes.txt")
            )),
            "the operator's file is not removed: {:#?}",
            plan.steps
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn an_object_store_volume_is_named_as_outside_the_dump() {
        let dir = scratch("object-store");
        let record = record(&dir);
        let target = target(&dir);
        let plan = target
            .plan_removal(
                &record,
                &Request {
                    purge: true,
                    no_backup: true,
                    ..Request::default()
                },
                &Observed {
                    containers: vec![container(
                        "marula-postgres-1",
                        "marula",
                        &dir,
                        "postgres",
                        true,
                    )],
                    volumes: vec![
                        volume("marula_pgdata", "marula", &dir),
                        volume("marula_objectdata", "marula", &dir),
                    ],
                },
            )
            .expect("a plan");

        assert!(
            plan.manual
                .iter()
                .any(|item| item.contains("marula_objectdata")
                    && item.contains("marula.dump does not contain them")),
            "{:#?}",
            plan.manual
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// A target that answers each observation from its own fixture, in order.
    ///
    /// A revalidation reads the daemon twice; this plays the host changing
    /// between the two reads.
    struct ChangingTarget {
        inner: super::super::removal_compose::ComposeRemoval,
        observations: Mutex<Vec<Observed>>,
    }

    impl RemovalTarget for ChangingTarget {
        fn name(&self) -> &'static str {
            self.inner.name()
        }

        fn observe(&self, _seam: &mut dyn CommandSeam) -> Result<Observed, RemovalError> {
            let mut observations = self.observations.lock().expect("the observations");
            if observations.is_empty() {
                return Ok(Observed::default());
            }
            Ok(observations.remove(0))
        }

        fn plan_removal(
            &self,
            record: &InstallRecord,
            request: &Request,
            observed: &Observed,
        ) -> Result<RemovalPlan, RemovalError> {
            self.inner.plan_removal(record, request, observed)
        }
    }

    /// A postgres container in the given state, which is what decides whether a
    /// purge takes a dump or resumes the checkpoint's.
    fn postgres(dir: &Path, running: bool) -> ContainerFact {
        ContainerFact {
            name: "marula-postgres-1".to_string(),
            project: Some("marula".to_string()),
            working_dir: Some(dir.display().to_string()),
            service: Some("postgres".to_string()),
            running,
        }
    }

    /// A checkpointed backup the purge that failed after `down` left behind.
    fn checkpointed_backup(dir: &Path) -> PathBuf {
        let leaf = dir.join("backups/uninstall-20261212T101500Z");
        std::fs::create_dir_all(&leaf).expect("the backup leaf");
        std::fs::write(leaf.join("marula.dump"), "a dump\n").expect("the dump");
        std::fs::write(leaf.join("marula.env"), ENV).expect("the env copy");
        std::fs::write(dir.join(PENDING), format!("{}\n", leaf.display())).expect("the checkpoint");
        leaf
    }

    #[test]
    fn a_retry_after_the_env_file_is_gone_still_runs_the_teardown() {
        let dir = scratch("resume-env");
        let record = record(&dir);
        let target = target(&dir);
        let leaf = checkpointed_backup(&dir);
        // The failed run removed marula.env as one of the record's files before
        // it stopped on a later step.
        std::fs::remove_file(dir.join("marula.env")).expect("the env file is gone");

        let plan = target
            .plan_removal(
                &record,
                &Request {
                    purge: true,
                    ..Request::default()
                },
                &Observed {
                    containers: vec![postgres(&dir, false)],
                    volumes: vec![volume("marula_pgdata", "marula", &dir)],
                },
            )
            .expect("the retry plans");

        assert_eq!(plan.backup.as_deref(), Some(leaf.as_path()));
        let (_, args) = plan
            .commands()
            .into_iter()
            .find(|(_, args)| args.iter().any(|arg| arg == "down"))
            .expect("a down step");
        let expected = leaf.join("marula.env").display().to_string();
        let env_at = args
            .windows(2)
            .find(|pair| pair[0] == "--env-file")
            .map(|pair| pair[1].clone());
        assert_eq!(
            env_at.as_deref(),
            Some(expected.as_str()),
            "the teardown reads the backup's copy when the install's is gone: {args:?}"
        );
        assert!(
            plan.notes
                .iter()
                .any(|note| note.contains("marula.env is gone")),
            "{:#?}",
            plan.notes
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn an_operator_backup_with_a_timestamp_in_its_name_is_left() {
        let dir = scratch("foreign-backup");
        let record = record(&dir);
        let target = target(&dir);
        let operator = dir.join("backups/operator-export-20261212T000000Z-notes");
        std::fs::create_dir_all(&operator).expect("the operator's directory");
        std::fs::create_dir_all(dir.join("backups/uninstall-20261212T000000Z"))
            .expect("a real backup");

        let plan = target
            .plan_removal(
                &record,
                &Request {
                    purge: true,
                    no_backup: true,
                    ..Request::default()
                },
                &Observed {
                    containers: vec![postgres(&dir, true)],
                    volumes: vec![volume("marula_pgdata", "marula", &dir)],
                },
            )
            .expect("a plan");

        assert!(
            plan.left
                .iter()
                .any(|item| item.contains("operator-export-20261212T000000Z-notes")),
            "the operator's directory is named: {:#?}",
            plan.left
        );
        assert!(
            !plan.steps.iter().any(|step| matches!(
                &step.kind,
                RemovalStepKind::RemoveDirTree { path }
                    if path.ends_with("operator-export-20261212T000000Z-notes")
            )),
            "the operator's directory is not removed: {:#?}",
            plan.steps
        );
        assert!(
            plan.steps.iter().any(|step| matches!(
                &step.kind,
                RemovalStepKind::RemoveDirTree { path }
                    if path.ends_with("uninstall-20261212T000000Z")
            )),
            "a real backup is removed: {:#?}",
            plan.steps
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_checkpoint_is_written_only_after_the_dump_is_published() {
        let dir = scratch("dump-before-checkpoint");
        let record = record(&dir);
        let target = target(&dir);
        let plan = target
            .plan_removal(
                &record,
                &Request {
                    purge: true,
                    ..Request::default()
                },
                &Observed {
                    containers: vec![postgres(&dir, true)],
                    volumes: vec![volume("marula_pgdata", "marula", &dir)],
                },
            )
            .expect("a plan");

        let dump = plan
            .steps
            .iter()
            .position(|step| {
                matches!(&step.kind, RemovalStepKind::Run { args, .. }
                    if args.iter().any(|arg| arg == "pg_dump"))
            })
            .expect("a dump step");
        let checkpoint = plan
            .steps
            .iter()
            .position(|step| {
                matches!(&step.kind, RemovalStepKind::WriteFile { path, .. }
                    if path.ends_with(PENDING))
            })
            .expect("a checkpoint step");
        assert!(
            dump < checkpoint,
            "the checkpoint follows the dump: {:#?}",
            plan.steps
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_dump_that_did_not_finish_leaves_no_checkpoint() {
        let dir = scratch("dump-durable");
        let record = record(&dir);
        let target = target(&dir);
        let plan = target
            .plan_removal(
                &record,
                &Request {
                    purge: true,
                    apply: true,
                    yes: true,
                    ..Request::default()
                },
                &Observed {
                    containers: vec![postgres(&dir, true)],
                    volumes: vec![volume("marula_pgdata", "marula", &dir)],
                },
            )
            .expect("a plan");
        let leaf = plan.backup.clone().expect("a backup leaf");

        let mut seam = Recording::failing_on("pg_dump");
        let applied = target.apply_removal(&plan, &mut seam);

        assert!(applied.failed.is_some(), "{applied:#?}");
        assert!(
            !dir.join(PENDING).exists(),
            "a dump that is not on disk is not checkpointed"
        );
        assert!(
            !leaf.join("marula.dump").exists(),
            "no dump file is published"
        );
        assert!(
            !leaf.join(".marula.dump.partial").exists(),
            "the partial file is removed"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_network_the_teardown_left_in_use_is_named_in_the_receipt() {
        let dir = scratch("network-kept");
        let record = record(&dir);
        let target = target(&dir);
        let plan = target
            .plan_removal(
                &record,
                &Request {
                    purge: true,
                    no_backup: true,
                    apply: true,
                    yes: true,
                    ..Request::default()
                },
                &Observed {
                    containers: vec![postgres(&dir, true)],
                    volumes: vec![volume("marula_pgdata", "marula", &dir)],
                },
            )
            .expect("a plan");

        let mut seam = Recording::with_networks(&["marula_default"]);
        let applied = target.apply_removal(&plan, &mut seam);

        assert!(applied.failed.is_none(), "{applied:#?}");
        assert!(
            applied
                .residual
                .iter()
                .any(|line| line.contains("marula_default") && line.contains("still in use")),
            "the receipt names the network as residual: {:#?}",
            applied.residual
        );
        assert!(
            !seam.taken().iter().any(|(_, args)| {
                args.first().is_some_and(|arg| arg == "network")
                    && args.get(1).is_some_and(|arg| arg == "rm")
            }),
            "the network is never removed here: {:#?}",
            seam.taken()
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_removed_network_is_not_reported() {
        let dir = scratch("network-gone");
        let record = record(&dir);
        let target = target(&dir);
        let plan = target
            .plan_removal(
                &record,
                &Request {
                    purge: true,
                    no_backup: true,
                    apply: true,
                    yes: true,
                    ..Request::default()
                },
                &Observed {
                    containers: vec![postgres(&dir, true)],
                    volumes: vec![volume("marula_pgdata", "marula", &dir)],
                },
            )
            .expect("a plan");

        let mut seam = Recording::default();
        let applied = target.apply_removal(&plan, &mut seam);

        assert!(applied.failed.is_none(), "{applied:#?}");
        assert!(
            !applied
                .residual
                .iter()
                .any(|line| line.contains("still in use") || line.contains("could not be checked")),
            "a teardown that removed its network says nothing about one: {:#?}",
            applied.residual
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn plan_and_apply_keeps_the_execution_receipt() {
        let dir = scratch("receipt-plan-apply");
        let record = record(&dir);
        let target = target(&dir);
        let request = Request {
            apply: true,
            plan_only: true,
            ..Request::default()
        };
        let plan = target
            .plan_removal(
                &record,
                &Request::default(),
                &Observed {
                    containers: vec![container(
                        "marula-core-api-1",
                        "marula",
                        &dir,
                        "core-api",
                        true,
                    )],
                    volumes: vec![volume("marula_pgdata", "marula", &dir)],
                },
            )
            .expect("a plan");
        let outcome = Outcome {
            record: Some(record),
            plan: Some(plan),
            applied: vec!["docker compose down --remove-orphans".to_string()],
            ..Outcome::default()
        };

        let text = receipt_text(&outcome, &request);
        assert!(text.contains("Receipt"), "{text}");
        assert!(text.contains("what ran"), "{text}");

        let preview = receipt_text(
            &outcome,
            &Request {
                plan_only: true,
                ..Request::default()
            },
        );
        assert!(!preview.contains("Receipt"), "{preview}");
        assert!(preview.contains("What will be removed"), "{preview}");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn the_plan_a_purge_shows_before_the_prompt_names_the_object_store_warning() {
        let dir = scratch("prompt-plan");
        let record = record(&dir);
        let target = target(&dir);
        let plan = target
            .plan_removal(
                &record,
                &Request {
                    purge: true,
                    no_backup: true,
                    apply: true,
                    ..Request::default()
                },
                &Observed {
                    containers: vec![postgres(&dir, true)],
                    volumes: vec![
                        volume("marula_pgdata", "marula", &dir),
                        volume("marula_objectdata", "marula", &dir),
                    ],
                },
            )
            .expect("a plan");

        let text = plan_preview(&plan, Output::default());

        assert!(text.contains("What will be removed"), "{text}");
        assert!(text.contains("01  "), "the steps are numbered: {text}");
        assert!(
            text.contains("holds stored objects"),
            "the object-store warning is shown before the prompt: {text}"
        );
        assert!(
            text.contains("--no-backup"),
            "the notes are shown before the prompt: {text}"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_fresh_plan_with_a_later_backup_leaf_is_the_same_removal() {
        let dir = scratch("same-removal");
        let record = record(&dir);
        let target = target(&dir);
        let observed = Observed {
            containers: vec![postgres(&dir, true)],
            volumes: vec![volume("marula_pgdata", "marula", &dir)],
        };
        let plan = target
            .plan_removal(
                &record,
                &Request {
                    purge: true,
                    apply: true,
                    yes: true,
                    ..Request::default()
                },
                &observed,
            )
            .expect("a plan");
        let leaf = plan.backup.clone().expect("a backup leaf");

        // The revalidation runs a second later, so it reserves a different
        // leaf. The backup it writes is compared as a decision, not a path.
        let later = dir.join("backups/uninstall-20991231T235959Z");
        let mut revalidated = plan.clone();
        revalidated.backup = Some(later.clone());
        for step in &mut revalidated.steps {
            match &mut step.kind {
                RemovalStepKind::CreateDir { path } if path == &leaf => *path = later.clone(),
                RemovalStepKind::CopyFile { to, .. } if to.starts_with(&leaf) => {
                    *to = later.join("marula.env");
                }
                RemovalStepKind::Run {
                    stdout_to: Some(to),
                    ..
                } if to.starts_with(&leaf) => *to = later.join("marula.dump"),
                _ => {}
            }
        }

        assert_eq!(backup_decision(&plan), BackupDecision::Fresh);
        assert!(same_removal(&plan, &revalidated), "{:#?}", plan.steps);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_revalidation_that_decides_the_backup_differently_stops_the_run() {
        let dir = scratch("revalidate");
        let record = record(&dir);
        let leaf = checkpointed_backup(&dir);
        let target = ChangingTarget {
            inner: target(&dir),
            // Postgres is down at the first read, so the plan resumes; it is
            // running by the second, so the fresh plan would take a new dump.
            observations: Mutex::new(vec![
                Observed {
                    containers: vec![postgres(&dir, false)],
                    volumes: vec![volume("marula_pgdata", "marula", &dir)],
                },
                Observed {
                    containers: vec![postgres(&dir, true)],
                    volumes: vec![volume("marula_pgdata", "marula", &dir)],
                },
            ]),
        };
        let request = Request {
            purge: true,
            apply: true,
            yes: true,
            ..Request::default()
        };
        let mut seam = Recording::default();
        let mut outcome = Outcome::default();

        let error = converge(&record, &target, &request, &mut seam, &mut outcome)
            .expect_err("the plan changed while it waited");

        assert!(matches!(error, RemovalError::NeedsPerson(_)), "{error:?}");
        assert!(
            error.to_string().contains("Postgres is running now"),
            "{error}"
        );
        assert!(seam.taken().is_empty(), "nothing ran: {:#?}", seam.taken());
        let shown = outcome.plan.expect("the new plan is shown");
        assert_eq!(backup_decision(&shown), BackupDecision::Fresh);
        assert_ne!(
            shown.backup.as_deref(),
            Some(leaf.as_path()),
            "the plan shown for a fresh confirmation does not reuse the checkpoint's backup"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_revalidation_that_matches_applies_the_confirmed_plan() {
        let dir = scratch("revalidate-same");
        let record = record(&dir);
        let observed = Observed {
            containers: vec![postgres(&dir, true)],
            volumes: vec![volume("marula_pgdata", "marula", &dir)],
        };
        let target = FixedTarget {
            inner: target(&dir),
            observed,
        };
        let request = Request {
            purge: true,
            apply: true,
            yes: true,
            no_backup: true,
            ..Request::default()
        };
        let mut seam = Recording::default();
        let mut outcome = Outcome::default();

        converge(&record, &target, &request, &mut seam, &mut outcome)
            .expect("the same plan applies");

        assert_eq!(outcome.verdict, Verdict::Ok);
        assert!(
            seam.taken()
                .iter()
                .any(|(_, args)| args.iter().any(|arg| arg == "down")),
            "the confirmed plan ran: {:#?}",
            seam.taken()
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn observation_reads_a_name_and_its_labels_from_inspect() {
        let dir = scratch("observe");
        let target = target(&dir);
        let described = format!(
            "{{\"name\":\"/marula-postgres-1\",\"running\":true,\"labels\":{{\
             \"com.docker.compose.project\":\"marula\",\
             \"com.docker.compose.project.working_dir\":\"{}\",\
             \"com.docker.compose.service\":\"postgres\"}}}}",
            dir.display()
        );
        let mut seam = Recording {
            ids: vec!["4f2a1c9b0d3e".to_string()],
            described,
            ..Recording::default()
        };

        let observed = target.observe(&mut seam).expect("an observation");

        assert_eq!(observed.containers.len(), 1);
        assert_eq!(observed.containers[0].name, "marula-postgres-1");
        assert_eq!(
            observed.containers[0].project.as_deref(),
            Some("marula"),
            "the project label came from the inspected map"
        );
        assert!(observed.containers[0].running);
        assert!(observed.volumes.is_empty());
        assert!(
            seam.taken()
                .iter()
                .any(|(program, args)| program == "docker"
                    && args.first().is_some_and(|arg| arg == "inspect")),
            "the labels came from inspect: {:#?}",
            seam.taken()
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_container_the_daemon_cannot_describe_refuses_the_run() {
        let dir = scratch("observe-partial");
        let target = target(&dir);
        let mut seam = Recording {
            ids: vec!["4f2a1c9b0d3e".to_string()],
            // No object came back for the id that was named.
            described: String::new(),
            ..Recording::default()
        };

        let error = target
            .observe(&mut seam)
            .expect_err("a container was named and not described");

        assert!(matches!(error, RemovalError::Refused(_)), "{error:?}");
        assert!(error.to_string().contains("described 0"), "{error}");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_planned_backup_is_only_verified_after_its_dump_exists() {
        let dir = scratch("backup-verified");
        let leaf = dir.join("backups/uninstall-20261221T120000Z");
        let plan = RemovalPlan {
            target: "compose",
            reach: Reach::Purge,
            dir: dir.clone(),
            steps: Vec::new(),
            kept: Vec::new(),
            refused: Vec::new(),
            left: Vec::new(),
            manual: Vec::new(),
            notes: Vec::new(),
            backup: Some(leaf.clone()),
            images: Vec::new(),
        };
        let outcome = Outcome {
            plan: Some(plan.clone()),
            ..Outcome::default()
        };
        let before = outcome.json_value();
        assert!(before["backup"].is_null());
        assert_eq!(
            before["backup_planned"],
            leaf.display().to_string().as_str()
        );
        assert_eq!(verified_backup(&plan), None);

        std::fs::create_dir_all(&leaf).expect("leaf");
        std::fs::write(leaf.join("marula.dump"), "a dump\n").expect("dump");
        assert_eq!(verified_backup(&plan), Some(leaf));
        let _ = std::fs::remove_dir_all(&dir);
    }
}
