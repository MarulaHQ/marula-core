//! The Compose removal target (ADR 0038).
//!
//! `observe` asks the daemon what containers and volumes exist and reads their
//! Compose labels. `plan_removal` turns those facts and the install record into
//! steps: a database dump and env copy for a purge, `docker compose down` for
//! the project, then the volumes whose labels match, the files the record
//! names, the earlier backups and, when asked, the pinned images.
//!
//! A resource is this install's only when its `com.docker.compose.project`
//! label equals the recorded project and its working-directory label resolves
//! to the install directory. A name that looks like this install's is not
//! proof; it is a reason to refuse.

use std::collections::BTreeSet;
use std::path::{Path, PathBuf};

use super::compose;
use super::plan::ImageSource;
use super::record::{self, InstallRecord};
use super::removal::{
    CommandSeam, ContainerFact, Observed, Reach, RemovalError, RemovalPlan, RemovalStep,
    RemovalStepKind, RemovalTarget, Request, VolumeFact,
};
use super::target::Applied;

/// The Compose implementation of removal.
#[derive(Debug, Clone)]
pub struct ComposeRemoval {
    /// The install directory the record names.
    pub dir: PathBuf,
    /// The Compose project the containers and volumes belong to.
    pub project: String,
    /// The compose file the record names.
    pub compose_file: PathBuf,
    /// The env file the install wrote.
    pub env_file: PathBuf,
}

impl ComposeRemoval {
    /// The target for a recorded install in `dir`.
    #[must_use]
    pub fn new(record: &InstallRecord, dir: &Path) -> Self {
        Self {
            dir: dir.to_path_buf(),
            project: record.compose_project.clone(),
            compose_file: PathBuf::from(&record.compose_file),
            env_file: dir.join("marula.env"),
        }
    }

    /// The Compose prefix every command in this plan passes.
    ///
    /// The install's own files are passed, overlays included, so removal
    /// resolves the model the install resolved: a demo or all-in-one install
    /// carries services in its overlay that the base file does not describe.
    fn compose_args(&self, record: &InstallRecord, env: Option<&Path>) -> Vec<String> {
        let mut args = vec![
            "compose".to_string(),
            "--project-name".to_string(),
            self.project.clone(),
        ];
        if let Some(env) = env {
            args.extend(["--env-file".to_string(), env.display().to_string()]);
        }
        for file in self.compose_files(record) {
            args.extend(["-f".to_string(), file.display().to_string()]);
        }
        args
    }

    /// The env file a teardown reads.
    ///
    /// Normally the install's own `marula.env`. A purge that failed after `down`
    /// may already have removed it as one of the record's files, and the retry
    /// still has to resolve the Compose model; the copy the backup took holds
    /// the same bytes and outlives the original, so it becomes the source.
    fn teardown_env(&self, backup: Option<&Path>) -> Option<PathBuf> {
        if self.env_file.is_file() {
            return Some(self.env_file.clone());
        }
        let copy = backup?.join("marula.env");
        copy.is_file().then_some(copy)
    }

    /// The compose files the install ran with.
    ///
    /// The base file is the record's. The overlay is the profile's, when it is
    /// there: a removal must not fail on a deleted overlay, and the base model
    /// plus `down --remove-orphans` still addresses every container the
    /// project owns.
    fn compose_files(&self, record: &InstallRecord) -> Vec<PathBuf> {
        let base = self.compose_file.parent().unwrap_or_else(|| Path::new("."));
        let mut files = vec![self.compose_file.clone()];
        let overlay = match record.profile.as_str() {
            "all-in-one" => Some(base.join("docker-compose.all-in-one.yml")),
            "demo" => Some(base.join("docker-compose.demo.yml")),
            _ => None,
        };
        if let Some(overlay) = overlay.filter(|path| path.is_file()) {
            files.push(overlay);
        }
        files
    }

    /// The directories a working-directory label may name.
    ///
    /// Compose records the project directory, which defaults to the parent of
    /// the first compose file. A normal install keeps that file in `deploy/`,
    /// so the label is `<dir>/deploy` even though the install root is `<dir>`.
    /// Both are accepted; any other directory is another install's.
    fn project_dirs(&self) -> Vec<PathBuf> {
        let mut dirs = vec![self.dir.clone()];
        if let Some(parent) = self.compose_file.parent() {
            dirs.push(parent.to_path_buf());
        }
        dirs
    }

    fn owns_working_dir(&self, label: &str) -> bool {
        self.project_dirs()
            .iter()
            .any(|dir| super::removal::same_dir(label, dir))
    }

    fn down_step(&self, record: &InstallRecord, env: Option<&Path>) -> RemovalStep {
        let mut args = self.compose_args(record, env);
        // `down` only addresses the services of the profiles it is given. A
        // demo install's one-shots and the pooler pair live in profiles, so a
        // teardown without them stops the base services, leaves those
        // containers running with the project network held open, and a purge
        // then fails on the volume they still mount.
        for profile in self.down_profiles(record, env) {
            args.extend(["--profile".to_string(), profile.to_string()]);
        }
        // `--remove-orphans` targets containers that carry this project's label
        // and no longer appear in the file, which is still this install's work.
        // `-v` is never passed: the volumes are removed one at a time, after
        // their labels are re-read.
        args.extend(["down".to_string(), "--remove-orphans".to_string()]);
        RemovalStep {
            kind: RemovalStepKind::Run {
                program: "docker".to_string(),
                args,
                stdout_to: None,
            },
            resource: format!("the Compose project {}", self.project),
            reason: "removes this project's containers and network; named volumes stay".to_string(),
        }
    }

    /// The Compose profiles a teardown has to activate.
    ///
    /// The demo overlay puts its one-shots behind a profile, and a pooled
    /// install dials `pgbouncer:6432`, so both are part of the stack rather
    /// than a preference. The shape comes from the record; the pooler comes
    /// from the env the teardown already passes, which is also the copy a
    /// half-finished purge reads when the original is gone.
    fn down_profiles(&self, record: &InstallRecord, env: Option<&Path>) -> Vec<&'static str> {
        let mut profiles = Vec::new();
        if record.profile == "demo" {
            profiles.push("demo");
        }
        let pooled = env
            .and_then(Path::parent)
            .is_some_and(super::compose::env_file_dials_bundled_pooler);
        if pooled {
            profiles.push("pooler");
        }
        profiles
    }

    fn dump_step(&self, record: &InstallRecord, leaf: &Path, env: Option<&Path>) -> RemovalStep {
        let mut args = self.compose_args(record, env);
        args.extend([
            "exec".to_string(),
            "-T".to_string(),
            "postgres".to_string(),
            "pg_dump".to_string(),
            "-U".to_string(),
            "marula".to_string(),
            "-d".to_string(),
            "marula".to_string(),
            "-Fc".to_string(),
        ]);
        RemovalStep {
            kind: RemovalStepKind::Run {
                program: "docker".to_string(),
                args,
                stdout_to: Some(leaf.join("marula.dump")),
            },
            resource: "the database dump".to_string(),
            reason: "the documented dump, taken before the volume it reads is removed".to_string(),
        }
    }

    fn env_copy_step(&self, leaf: &Path) -> Option<RemovalStep> {
        if !self.env_file.is_file() {
            return None;
        }
        Some(RemovalStep {
            kind: RemovalStepKind::CopyFile {
                from: self.env_file.clone(),
                to: leaf.join("marula.env"),
            },
            resource: "the env copy".to_string(),
            reason: "the eight values are not reproducible from the record".to_string(),
        })
    }

    /// A backup leaf no earlier run has used.
    ///
    /// Two purges in the same second would otherwise share a name, and the
    /// second would overwrite the only copy of the dump the first took.
    fn backup_leaf(&self) -> PathBuf {
        let stamp = chrono::Utc::now().format("%Y%m%dT%H%M%SZ").to_string();
        self.backup_leaf_for(&stamp)
    }

    fn backup_leaf_for(&self, stamp: &str) -> PathBuf {
        let backups = self.dir.join("backups");
        let mut leaf = backups.join(format!("uninstall-{stamp}"));
        let mut suffix = 2;
        while leaf.exists() {
            leaf = backups.join(format!("uninstall-{stamp}-{suffix}"));
            suffix += 1;
        }
        leaf
    }

    /// The backup a failed purge already took, when its checkpoint names one.
    ///
    /// A purge that failed after `down` leaves no running Postgres, so a fresh
    /// dump is impossible. The checkpoint lets the same command resume instead
    /// of demanding `--no-backup` and losing the protection the first run had.
    ///
    /// The checkpoint records the path the earlier run wrote it with, and that
    /// path carries that run's spelling of `--dir`: `./backups/...` for
    /// `--dir .`, an absolute path, or one through a symlinked parent. A retry
    /// may spell the same directory differently, so the checkpoint contributes
    /// only the leaf's own name and the path is rebuilt under this run's
    /// `backups/`. A name this product does not write, or one that is not a
    /// direct child of the backup root, is not a checkpoint to resume from.
    fn resume_leaf(&self) -> Option<PathBuf> {
        let text = std::fs::read_to_string(self.dir.join(super::removal::PENDING)).ok()?;
        let recorded = Path::new(text.trim());
        let name = recorded.file_name()?.to_string_lossy().to_string();
        if !name.starts_with("uninstall-") || !looks_like_backup(&name) {
            return None;
        }
        let leaf = self.dir.join("backups").join(name);
        if !leaf.join("marula.dump").is_file() {
            return None;
        }
        Some(leaf)
    }

    /// Refuses a backups root a purge cannot safely read or write.
    fn ensure_backups_root(&self) -> Result<(), RemovalError> {
        let backups = self.dir.join("backups");
        match std::fs::symlink_metadata(&backups) {
            Ok(metadata) if metadata.file_type().is_symlink() => {
                Err(RemovalError::Refused(format!(
                    "{} is a symlink. A purge reads and removes what is under it, so it will not \
                     follow the link. Replace it with a real directory and run this again.",
                    backups.display()
                )))
            }
            Ok(metadata) if !metadata.is_dir() => Err(RemovalError::Refused(format!(
                "{} is not a directory. A purge keeps its backup there and cannot proceed.",
                backups.display()
            ))),
            Ok(_) => Ok(()),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(()),
            Err(error) => Err(RemovalError::Refused(format!(
                "{} cannot be inspected: {error}. Nothing was removed.",
                backups.display()
            ))),
        }
    }

    /// The entries under `backups/`, or why they cannot be listed.
    fn backup_entries(&self, backups: &Path) -> Result<Vec<PathBuf>, RemovalError> {
        let entries = match std::fs::read_dir(backups) {
            Ok(entries) => entries,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
            Err(error) => {
                return Err(RemovalError::Refused(format!(
                    "{} cannot be listed: {error}. A purge will not remove the record while it \
                     cannot see the backups beside it.",
                    backups.display()
                )))
            }
        };
        let mut paths = Vec::new();
        for entry in entries {
            let entry = entry.map_err(|error| {
                RemovalError::Refused(format!(
                    "{} cannot be read: {error}. Nothing was removed.",
                    backups.display()
                ))
            })?;
            paths.push(entry.path());
        }
        paths.sort();
        Ok(paths)
    }

    fn image_steps(
        &self,
        record: &InstallRecord,
        request: &Request,
        notes: &mut Vec<String>,
    ) -> Vec<String> {
        if !request.remove_images {
            return Vec::new();
        }
        if record.images == ImageSource::Build {
            notes.push(
                "this install builds its images, so it pins none; --remove-images removes nothing"
                    .to_string(),
            );
            return Vec::new();
        }
        let Some(base) = record
            .image_base
            .as_deref()
            .filter(|base| !base.trim().is_empty())
        else {
            notes.push(
                "the record names no registry, so no pinned image can be named for removal"
                    .to_string(),
            );
            return Vec::new();
        };
        let mut images: Vec<String> = record
            .image_digests
            .iter()
            .map(|(service, digest)| format!("{}-{service}@{digest}", base.trim_end_matches('/')))
            .collect();
        images.sort();
        images
    }

    fn owned_files(&self, record: &InstallRecord) -> Result<Vec<PathBuf>, RemovalError> {
        let mut files = Vec::new();
        for name in record.files.keys() {
            let path = record::owned_path(&self.dir, name).map_err(RemovalError::Refused)?;
            files.push(path);
        }
        files.sort();
        Ok(files)
    }
}

impl RemovalTarget for ComposeRemoval {
    fn name(&self) -> &'static str {
        "compose"
    }

    fn observe(&self, seam: &mut dyn CommandSeam) -> Result<Observed, RemovalError> {
        let ids = seam
            .run(
                "docker",
                &[
                    "ps".to_string(),
                    "-a".to_string(),
                    "--format".to_string(),
                    "{{.ID}}".to_string(),
                ],
            )
            .map_err(|error| {
                RemovalError::Refused(format!(
                    "docker could not list containers: {error}. Uninstall does not remove what it \
                     cannot see."
                ))
            })?;
        let ids = lines_of(&ids);
        let containers = if ids.is_empty() {
            Vec::new()
        } else {
            let mut args = vec![
                "inspect".to_string(),
                "--format".to_string(),
                CONTAINER_FORMAT.to_string(),
            ];
            args.extend(ids.iter().cloned());
            let bytes = seam.run("docker", &args).map_err(|error| {
                RemovalError::Refused(format!(
                    "docker could not read the labels of its containers: {error}. Uninstall does \
                     not remove what it cannot read."
                ))
            })?;
            let containers = parse_containers(&bytes);
            // One object came back per id. A row this code could not read would
            // otherwise drop a container from the plan, and `down` selects by
            // label rather than from this list.
            if containers.len() != ids.len() {
                return Err(RemovalError::Refused(format!(
                    "docker named {} containers and described {}. Uninstall does not remove what \
                     it cannot read; run this again once the daemon answers for every one.",
                    ids.len(),
                    containers.len()
                )));
            }
            containers
        };
        let names = seam
            .run(
                "docker",
                &[
                    "volume".to_string(),
                    "ls".to_string(),
                    "--format".to_string(),
                    "{{.Name}}".to_string(),
                ],
            )
            .map_err(|error| {
                RemovalError::Refused(format!(
                    "docker could not list volumes: {error}. Uninstall does not remove what it \
                     cannot see."
                ))
            })?;
        let names = lines_of(&names);
        let volumes = if names.is_empty() {
            Vec::new()
        } else {
            let mut args = vec![
                "volume".to_string(),
                "inspect".to_string(),
                "--format".to_string(),
                VOLUME_FORMAT.to_string(),
            ];
            args.extend(names.iter().cloned());
            let bytes = seam.run("docker", &args).map_err(|error| {
                RemovalError::Refused(format!(
                    "docker could not read the labels of its volumes: {error}. Uninstall does not \
                     remove what it cannot read."
                ))
            })?;
            let volumes = parse_volumes(&bytes);
            if volumes.len() != names.len() {
                return Err(RemovalError::Refused(format!(
                    "docker named {} volumes and described {}. Uninstall does not remove what it \
                     cannot read; run this again once the daemon answers for every one.",
                    names.len(),
                    volumes.len()
                )));
            }
            volumes
        };
        Ok(Observed {
            containers,
            volumes,
        })
    }

    fn plan_removal(
        &self,
        record: &InstallRecord,
        request: &Request,
        observed: &Observed,
    ) -> Result<RemovalPlan, RemovalError> {
        let reach = if request.purge {
            Reach::Purge
        } else {
            Reach::KeepData
        };
        let project = record.compose_project.as_str();
        if !compose::valid_project(project) {
            return Err(RemovalError::Refused(format!(
                "install.json records the Compose project {project:?}, which Compose does not \
                 accept. Uninstall will not remove a project it cannot name; correct the record \
                 or reinstall."
            )));
        }
        if !super::removal::same_path(Path::new(&record.dir), &self.dir) {
            return Err(RemovalError::Refused(format!(
                "install.json records {}, not {}. Moving an install breaks its Compose project, \
                 so uninstall will not remove either directory.",
                record.dir,
                self.dir.display()
            )));
        }
        if !self.compose_file.is_file() {
            return Err(RemovalError::Refused(format!(
                "the record names the compose file {}, and it is not there. Uninstall will not \
                 take down a project it cannot describe; unpack the release beside it and run \
                 this again.",
                self.compose_file.display()
            )));
        }

        let mut steps = Vec::new();
        let mut kept = Vec::new();
        let mut refused = Vec::new();
        let mut left = Vec::new();
        let mut manual = Vec::new();
        let mut notes = Vec::new();

        // Ownership, from labels only. A container or volume whose name looks
        // like this install's is not proof; it is a reason to look at the label
        // and refuse when it disagrees. A container without the working-directory
        // label is refused too: `down` selects by project label at execution
        // time, so absent evidence is not evidence of ownership.
        for container in &observed.containers {
            if container.project.as_deref() == Some(project) {
                match container.working_dir.as_deref() {
                    Some(working_dir) if self.owns_working_dir(working_dir) => {}
                    Some(working_dir) => refused.push(format!(
                        "container {} carries this install's project label but the working \
                         directory {working_dir}, not {}. It is not removed; a person must \
                         decide whose it is.",
                        container.name,
                        self.project_dirs()
                            .iter()
                            .map(|dir| dir.display().to_string())
                            .collect::<Vec<_>>()
                            .join(" or ")
                    )),
                    None => refused.push(format!(
                        "container {} carries this install's project label but no \
                         working-directory label, so uninstall cannot prove which install created \
                         it. It is not removed; a person must decide whose it is.",
                        container.name
                    )),
                }
            } else if looks_like_install(project, &container.name) {
                left.push(format!(
                    "container {} is named like this install's but its Compose project label is \
                     {}. It is left alone.",
                    container.name,
                    label(container.project.as_deref())
                ));
            }
        }

        let mut owned_volumes: Vec<&VolumeFact> = Vec::new();
        for volume in &observed.volumes {
            if volume.project.as_deref() == Some(project) {
                // Compose does not label volumes with the project directory, so
                // an absent label is normal here; a present one must match.
                let same_working_dir = volume
                    .working_dir
                    .as_deref()
                    .is_none_or(|working_dir| self.owns_working_dir(working_dir));
                if same_working_dir {
                    owned_volumes.push(volume);
                } else if reach == Reach::Purge {
                    refused.push(format!(
                        "volume {} carries this install's project label but the working \
                         directory {}, not {}. It is not removed.",
                        volume.name,
                        volume.working_dir.as_deref().unwrap_or_default(),
                        self.dir.display()
                    ));
                } else {
                    // The default reach removes no volume, so a mismatched one
                    // is named and left; it does not block taking the services
                    // down.
                    left.push(format!(
                        "volume {} carries this install's project label but another working \
                         directory. It is left alone.",
                        volume.name
                    ));
                }
            } else if volume.name.starts_with(&format!("{project}_")) {
                if reach == Reach::Purge {
                    refused.push(format!(
                        "volume {} is named like this install's but its Compose project label is \
                         {}. A purge does not delete it.",
                        volume.name,
                        label(volume.project.as_deref())
                    ));
                } else {
                    left.push(format!(
                        "volume {} is named like this install's but its Compose project label is \
                         {}. It is left alone.",
                        volume.name,
                        label(volume.project.as_deref())
                    ));
                }
            }
        }

        // A purge takes its backup before it removes anything. The dump lives
        // in a leaf of its own under backups/, and that leaf is the one entry
        // the purge does not remove: a backup the same run deletes is not a
        // backup. The leaf is reserved at apply time so two concurrent runs
        // cannot write into each other's directory.
        let backup_plan = if reach == Reach::Purge {
            self.ensure_backups_root()?;
            let postgres_up = observed.containers.iter().any(|container| {
                container.project.as_deref() == Some(project)
                    && container.service.as_deref() == Some("postgres")
                    && container.running
            });
            if request.no_backup {
                notes.push(
                    "--no-backup: no database dump and no marula.env copy were taken before the \
                     purge."
                        .to_string(),
                );
                BackupPlan::None
            } else if postgres_up {
                // A run that can reach Postgres takes a fresh dump. The old
                // checkpoint is not reused, because writes may have landed
                // since the dump it names.
                notes.push(
                    "the dump is a PostgreSQL snapshot. A write committed after it starts and \
                     before the services stop is not in it; stop the application first if you \
                     need every row."
                        .to_string(),
                );
                BackupPlan::Fresh(self.backup_leaf())
            } else if let Some(leaf) = self.resume_leaf() {
                // Postgres is down, so a new dump is impossible. The checkpoint
                // names the dump an earlier run took from this same volume.
                notes.push(format!(
                    "resuming the purge whose backup is at {}; no second dump is taken",
                    leaf.display()
                ));
                if !self.env_file.is_file() && leaf.join("marula.env").is_file() {
                    notes.push(format!(
                        "the install's marula.env is gone, so the teardown reads the copy the \
                         backup took at {}",
                        leaf.join("marula.env").display()
                    ));
                }
                BackupPlan::Resume(leaf)
            } else {
                return Err(RemovalError::Refused(format!(
                    "Postgres is not running, so a dump cannot be taken now. Start the stack with \
                     `marula repair --dir {} --apply` and run this again, or pass --no-backup to \
                     purge without one.",
                    self.dir.display()
                )));
            }
        } else {
            BackupPlan::None
        };
        let backup = backup_plan.leaf().map(Path::to_path_buf);
        // A retry whose earlier run removed marula.env still has to resolve the
        // Compose model, so the backup's copy stands in for the original.
        let env = self.teardown_env(backup.as_deref());
        if let BackupPlan::Fresh(leaf) = &backup_plan {
            steps.push(RemovalStep {
                kind: RemovalStepKind::CreateDir { path: leaf.clone() },
                resource: format!("the backup directory {}", leaf.display()),
                reason: "reserved before anything is written, so two runs cannot share it"
                    .to_string(),
            });
            if let Some(step) = self.env_copy_step(leaf) {
                steps.push(step);
            }
            steps.push(self.dump_step(record, leaf, env.as_deref()));
            steps.push(RemovalStep {
                kind: RemovalStepKind::WriteFile {
                    path: self.dir.join(super::removal::PENDING),
                    contents: format!("{}\n", leaf.display()),
                },
                resource: "the purge checkpoint".to_string(),
                reason: "lets a purge that fails after down resume without a second dump"
                    .to_string(),
            });
        }

        steps.push(self.down_step(record, env.as_deref()));

        // Images come before the record and the files: a failed image removal
        // must leave enough state for the next run to retry it.
        let images = self.image_steps(record, request, &mut notes);
        for image in &images {
            steps.push(RemovalStep {
                kind: RemovalStepKind::RemoveImage {
                    reference: image.clone(),
                },
                resource: format!("the image {image}"),
                reason: "the record pins it by digest and --remove-images was given".to_string(),
            });
        }

        if reach == Reach::Purge {
            let mut volumes: Vec<&VolumeFact> = owned_volumes.clone();
            volumes.sort_by(|left, right| left.name.cmp(&right.name));
            let project_dirs = self.project_dirs();
            for volume in &volumes {
                steps.push(RemovalStep {
                    kind: RemovalStepKind::RemoveVolume {
                        name: volume.name.clone(),
                        project: project.to_string(),
                        dirs: project_dirs.clone(),
                    },
                    resource: format!("the volume {}", volume.name),
                    reason: "its com.docker.compose.project label names this install".to_string(),
                });
                if holds_stored_objects(&volume.name) {
                    manual.push(format!(
                        "the volume {} holds stored objects, and marula.dump does not contain \
                         them. Copy it separately before the purge (docs/install.md, Backup and \
                         restore).",
                        volume.name
                    ));
                }
            }
            if volumes.is_empty() {
                notes.push(
                    "no volume of this install is visible on this Docker daemon, so the purge \
                     removes none"
                        .to_string(),
                );
            }

            for path in self.owned_files(record)? {
                steps.push(RemovalStep {
                    kind: RemovalStepKind::RemoveFile { path: path.clone() },
                    resource: format!("the file {}", path.display()),
                    reason: "the record names it as this install's".to_string(),
                });
            }

            // Earlier backups go; the one this run took (or resumed) stays.
            let backups = self.dir.join("backups");
            if backups.is_dir() {
                for entry in self.backup_entries(&backups)? {
                    if backup.as_ref() == Some(&entry) {
                        continue;
                    }
                    if entry.parent() != Some(backups.as_path()) {
                        // A path with a parent component that escapes the root
                        // is not one this plan will follow.
                        left.push(format!(
                            "{} is not directly under {} and is left in place",
                            entry.display(),
                            backups.display()
                        ));
                        continue;
                    }
                    let name = entry
                        .file_name()
                        .map(|name| name.to_string_lossy().to_string())
                        .unwrap_or_default();
                    if !looks_like_backup(&name) {
                        // The directory is where this product writes backups,
                        // but not every file in it is one. A file the record
                        // does not name stays.
                        left.push(format!(
                            "{} is not a Marula backup and is left in place",
                            entry.display()
                        ));
                        continue;
                    }
                    let symlink = std::fs::symlink_metadata(&entry)
                        .map(|metadata| metadata.file_type().is_symlink())
                        .unwrap_or(false);
                    let kind = if entry.is_dir() && !symlink {
                        RemovalStepKind::RemoveDirTree {
                            path: entry.clone(),
                        }
                    } else {
                        RemovalStepKind::RemoveFile {
                            path: entry.clone(),
                        }
                    };
                    steps.push(RemovalStep {
                        kind,
                        resource: format!("the backup {}", entry.display()),
                        reason: "an earlier backup of this install".to_string(),
                    });
                }
                steps.push(RemovalStep {
                    kind: RemovalStepKind::RemoveDirIfEmpty {
                        path: backups.clone(),
                    },
                    resource: format!("the directory {}", backups.display()),
                    reason: "only when the purge backup was not the only entry".to_string(),
                });
            }

            steps.push(RemovalStep {
                kind: RemovalStepKind::RemoveFile {
                    path: self.dir.join(record::FILE_NAME),
                },
                resource: "the install record".to_string(),
                reason: "no install remains to read it".to_string(),
            });

            // Named and left alone: a file the record does not name is not this
            // install's to delete.
            let mut known: BTreeSet<String> = record.files.keys().cloned().collect();
            known.insert(record::FILE_NAME.to_string());
            known.insert("backups".to_string());
            known.insert(super::removal::PENDING.to_string());
            let entries = std::fs::read_dir(&self.dir).map_err(|error| {
                RemovalError::Refused(format!(
                    "{} cannot be listed: {error}. A purge will not remove the record while it \
                     cannot see what else is in the directory.",
                    self.dir.display()
                ))
            })?;
            let mut unknown: Vec<String> = Vec::new();
            for entry in entries {
                let entry = entry.map_err(|error| {
                    RemovalError::Refused(format!(
                        "{} cannot be read: {error}. Nothing was removed.",
                        self.dir.display()
                    ))
                })?;
                let name = entry.file_name().to_string_lossy().to_string();
                if !known.contains(&name) {
                    unknown.push(name);
                }
            }
            unknown.sort();
            for name in unknown {
                left.push(format!(
                    "{} is not a file the record names and is left in place",
                    self.dir.join(&name).display()
                ));
            }

            steps.push(RemovalStep {
                kind: RemovalStepKind::RemoveDirIfEmpty {
                    path: self.dir.clone(),
                },
                resource: format!("the directory {}", self.dir.display()),
                reason: "only when nothing unknown is left in it".to_string(),
            });

            if let Some(leaf) = &backup {
                kept.push(format!(
                    "the purge backup at {} (delete it when you no longer need it)",
                    leaf.display()
                ));
            }
            manual.push(
                "what ran outside this install, such as the desktop client or an external \
                 backup, is yours to remove"
                    .to_string(),
            );
        } else {
            if owned_volumes.is_empty() {
                kept.push("the named volumes: none are visible on this Docker daemon".to_string());
            } else {
                let mut volumes = owned_volumes.clone();
                volumes.sort_by(|left, right| left.name.cmp(&right.name));
                for volume in volumes {
                    kept.push(format!("the volume {} (its data)", volume.name));
                }
            }
            for name in record.files.keys() {
                kept.push(format!(
                    "{name} (where it is: {})",
                    self.dir.join(name).display()
                ));
            }
            kept.push(format!(
                "install.json, the record (where it is: {})",
                self.dir.join(record::FILE_NAME).display()
            ));
            kept.push(format!(
                "backups/ (where it is: {})",
                self.dir.join("backups").display()
            ));
            manual.push(format!(
                "start it again: marula install --dir {} --apply",
                self.dir.display()
            ));
        }

        if reach == Reach::Purge && !request.yes && !request.apply {
            notes.push(
                "this run only prints the plan. When you apply it, the purge asks you to type \
                 the install directory or `delete`, or pass --yes."
                    .to_string(),
            );
        }

        Ok(RemovalPlan {
            target: "compose",
            reach,
            dir: self.dir.clone(),
            steps,
            kept,
            refused,
            left,
            manual,
            notes,
            backup,
            images,
        })
    }

    fn apply_removal(&self, plan: &RemovalPlan, seam: &mut dyn CommandSeam) -> Applied {
        super::removal::apply_plan(plan, seam)
    }
}

fn looks_like_install(project: &str, name: &str) -> bool {
    name.starts_with(&format!("{project}-")) || name.starts_with(&format!("{project}_"))
}

/// Whether a volume holds stored objects rather than database rows.
///
/// A purge removes it, and the database dump does not contain it. The plan says
/// so rather than letting the receipt imply the dump is a full backup.
fn holds_stored_objects(name: &str) -> bool {
    ["_objectdata", "_garagedata", "_garagemeta"]
        .iter()
        .any(|suffix| name.ends_with(suffix))
}

/// What a purge decided about the database backup it takes before it removes
/// anything.
enum BackupPlan {
    /// No dump: `--no-backup`, or the default reach.
    None,
    /// A dump this run takes into the leaf.
    Fresh(PathBuf),
    /// The dump an earlier run took, named by the checkpoint.
    Resume(PathBuf),
}

impl BackupPlan {
    /// The backup leaf this plan keeps, when it has one.
    fn leaf(&self) -> Option<&Path> {
        match self {
            Self::None => None,
            Self::Fresh(leaf) | Self::Resume(leaf) => Some(leaf),
        }
    }
}

/// Whether a name under `backups/` is one this product writes.
///
/// Three writers exist: an update's `<major>.<minor>.<patch>-<stamp>`, and
/// `repair-<stamp>` or `uninstall-<stamp>` from a restore or a purge. The last
/// two add `-<n>` when a second run in the same second takes the next free
/// name. Anything else in that directory belongs to the operator, and a purge
/// leaves it alone.
fn looks_like_backup(name: &str) -> bool {
    let candidates = [Some(name), without_counter(name)];
    candidates.into_iter().flatten().any(|candidate| {
        let Some((prefix, stamp)) = candidate.rsplit_once('-') else {
            return false;
        };
        if !looks_like_stamp(stamp) {
            return false;
        }
        matches!(prefix, "repair" | "uninstall") || looks_like_version(prefix)
    })
}

/// A `YYYYMMDDTHHMMSSZ` stamp, the part every backup name ends with.
fn looks_like_stamp(stamp: &str) -> bool {
    let bytes = stamp.as_bytes();
    bytes.len() == 16
        && bytes[8] == b'T'
        && bytes[15] == b'Z'
        && bytes[..8].iter().all(u8::is_ascii_digit)
        && bytes[9..15].iter().all(u8::is_ascii_digit)
}

/// The name without the `-<n>` a second run in the same second adds.
fn without_counter(name: &str) -> Option<&str> {
    let (head, counter) = name.rsplit_once('-')?;
    (!counter.is_empty() && counter.bytes().all(|byte| byte.is_ascii_digit())).then_some(head)
}

/// Whether a backup prefix is the release version an update names one by.
///
/// Three numeric parts, with an optional pre-release suffix such as `-rc.1`,
/// which is what the version manifests carry.
fn looks_like_version(prefix: &str) -> bool {
    let (core, pre_release) = match prefix.split_once('-') {
        Some((core, rest)) => (core, Some(rest)),
        None => (prefix, None),
    };
    let parts: Vec<&str> = core.split('.').collect();
    if parts.len() != 3
        || parts
            .iter()
            .any(|part| part.is_empty() || !part.bytes().all(|byte| byte.is_ascii_digit()))
    {
        return false;
    }
    pre_release.is_none_or(|rest| {
        !rest.is_empty()
            && rest
                .bytes()
                .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'.' | b'-' | b'+'))
    })
}

fn label(project: Option<&str>) -> &str {
    project.unwrap_or("missing")
}

/// The template a container's labels are read with.
///
/// `docker ps` joins a container's labels into one comma-separated string, which
/// cannot be split back when a value contains a comma: the working directory
/// `/srv/marula,blue/deploy` would read as `/srv/marula`. `docker inspect`
/// reports the labels as a JSON object, so one encoded line per container
/// carries them without an escaping question.
const CONTAINER_FORMAT: &str =
    "{\"name\":{{json .Name}},\"running\":{{json .State.Running}},\"labels\":{{json .Config.Labels}}}";

/// The template a volume's labels are read with, for the same reason.
const VOLUME_FORMAT: &str = "{\"name\":{{json .Name}},\"labels\":{{json .Labels}}}";

/// The non-empty lines of a command's output, trimmed.
fn lines_of(bytes: &[u8]) -> Vec<String> {
    String::from_utf8_lossy(bytes)
        .lines()
        .map(str::trim)
        .filter(|line| !line.is_empty())
        .map(str::to_string)
        .collect()
}

fn parse_containers(bytes: &[u8]) -> Vec<ContainerFact> {
    String::from_utf8_lossy(bytes)
        .lines()
        .filter_map(|line| {
            let line = line.trim();
            if line.is_empty() {
                return None;
            }
            let row: serde_json::Value = serde_json::from_str(line).ok()?;
            let name = container_name(row.get("name")?);
            if name.is_empty() {
                return None;
            }
            let labels = parse_labels(row.get("labels"));
            Some(ContainerFact {
                name,
                project: labels.get("com.docker.compose.project").cloned(),
                working_dir: labels
                    .get("com.docker.compose.project.working_dir")
                    .cloned(),
                service: labels.get("com.docker.compose.service").cloned(),
                running: row
                    .get("running")
                    .and_then(serde_json::Value::as_bool)
                    .unwrap_or(false),
            })
        })
        .collect()
}

/// The name `docker inspect` reports, without its leading slash.
fn container_name(raw: &serde_json::Value) -> String {
    raw.as_str()
        .unwrap_or_default()
        .trim_start_matches('/')
        .to_string()
}

fn parse_volumes(bytes: &[u8]) -> Vec<VolumeFact> {
    String::from_utf8_lossy(bytes)
        .lines()
        .filter_map(|line| {
            let line = line.trim();
            if line.is_empty() {
                return None;
            }
            let row: serde_json::Value = serde_json::from_str(line).ok()?;
            let name = row
                .get("name")
                .and_then(serde_json::Value::as_str)
                .unwrap_or_default()
                .to_string();
            if name.is_empty() {
                return None;
            }
            let labels = parse_labels(row.get("labels"));
            Some(VolumeFact {
                name,
                project: labels.get("com.docker.compose.project").cloned(),
                working_dir: labels
                    .get("com.docker.compose.project.working_dir")
                    .cloned(),
            })
        })
        .collect()
}

/// The labels a structured answer carried, as a map.
///
/// `null` is a container or volume with no labels at all, which is not an error.
fn parse_labels(raw: Option<&serde_json::Value>) -> std::collections::BTreeMap<String, String> {
    let Some(labels) = raw.and_then(serde_json::Value::as_object) else {
        return std::collections::BTreeMap::new();
    };
    labels
        .iter()
        .filter_map(|(name, value)| {
            value
                .as_str()
                .map(|value| (name.clone(), value.to_string()))
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn container_labels_are_read_and_a_running_state_is_kept() {
        let row = r#"{"name":"/marula-core-api-1","running":true,"labels":{"com.docker.compose.project":"marula","com.docker.compose.project.working_dir":"/srv/marula","com.docker.compose.service":"core-api"}}"#;
        let containers = parse_containers(row.as_bytes());
        assert_eq!(containers.len(), 1);
        assert_eq!(containers[0].name, "marula-core-api-1");
        assert_eq!(containers[0].project.as_deref(), Some("marula"));
        assert_eq!(containers[0].working_dir.as_deref(), Some("/srv/marula"));
        assert_eq!(containers[0].service.as_deref(), Some("core-api"));
        assert!(containers[0].running);
    }

    #[test]
    fn a_label_value_keeps_a_comma_it_contains() {
        // `docker ps` joins labels with commas, so a working directory with one
        // read back as `/srv/marula` and the install's own container was
        // refused. The inspect template reports the labels as a map instead.
        let row = r#"{"name":"/marula-core-api-1","running":false,"labels":{"com.docker.compose.project":"marula","com.docker.compose.project.working_dir":"/srv/marula,blue/deploy"}}"#;
        let containers = parse_containers(row.as_bytes());

        assert_eq!(containers.len(), 1);
        assert_eq!(
            containers[0].working_dir.as_deref(),
            Some("/srv/marula,blue/deploy")
        );
    }

    #[test]
    fn volume_labels_are_read_and_a_missing_label_is_none() {
        let rows =
            "{\"name\":\"marula_pgdata\",\"labels\":{\"com.docker.compose.project\":\"marula\"}}\n\
                    {\"name\":\"other_pgdata\",\"labels\":null}\n";
        let volumes = parse_volumes(rows.as_bytes());
        assert_eq!(volumes.len(), 2);
        assert_eq!(volumes[0].project.as_deref(), Some("marula"));
        assert!(volumes[1].project.is_none());
    }

    #[test]
    fn a_name_that_looks_like_the_install_is_recognised() {
        assert!(looks_like_install("marula", "marula-core-api-1"));
        assert!(looks_like_install("marula", "marula_pgdata"));
        assert!(!looks_like_install("marula", "other_pgdata"));
    }

    #[test]
    fn backup_names_are_recognised_and_operator_names_are_not() {
        assert!(looks_like_backup("repair-20261212T000000Z"));
        assert!(looks_like_backup("0.9.0-20261212T000000Z"));
        assert!(looks_like_backup("0.9.0-rc.1-20261212T000000Z"));
        assert!(looks_like_backup("uninstall-20261212T000000Z"));
        assert!(looks_like_backup("uninstall-20261212T000000Z-2"));
        assert!(looks_like_backup("repair-20261212T000000Z-3"));
        assert!(!looks_like_backup("operator-notes.txt"));
        assert!(!looks_like_backup("2026-notes"));
        // A timestamp somewhere in the name is not proof the product wrote it:
        // a purge must not delete a directory it cannot attribute to a writer.
        assert!(!looks_like_backup("operator-export-20261212T000000Z-notes"));
        assert!(!looks_like_backup("operator-20261212T000000Z"));
        assert!(!looks_like_backup("1969-07-20-20261212T000000Z"));
        assert!(!looks_like_backup("uninstall-20261212T000000Z-notes"));
    }

    #[test]
    fn an_object_store_volume_is_recognised() {
        assert!(holds_stored_objects("marula_objectdata"));
        assert!(holds_stored_objects("marula_garagedata"));
        assert!(holds_stored_objects("marula_garagemeta"));
        assert!(!holds_stored_objects("marula_pgdata"));
    }

    #[test]
    fn two_backup_leaves_in_the_same_second_do_not_share_a_name() {
        let dir =
            std::env::temp_dir().join(format!("marula-uninstall-leaf-{}", uuid::Uuid::now_v7()));
        std::fs::create_dir_all(dir.join("backups")).expect("a scratch dir");
        let target = ComposeRemoval {
            dir: dir.clone(),
            project: "marula".to_string(),
            compose_file: dir.join("docker-compose.yml"),
            env_file: dir.join("marula.env"),
        };

        let first = target.backup_leaf_for("20261212T101500Z");
        assert_eq!(
            first.file_name().expect("a name").to_string_lossy(),
            "uninstall-20261212T101500Z"
        );
        std::fs::create_dir_all(&first).expect("the first backup");
        let second = target.backup_leaf_for("20261212T101500Z");

        assert_eq!(
            second.file_name().expect("a name").to_string_lossy(),
            "uninstall-20261212T101500Z-2"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// A target over a scratch install with a checkpointed backup in place.
    fn resuming_target(name: &str, checkpoint: &str) -> (PathBuf, ComposeRemoval) {
        let dir =
            std::env::temp_dir().join(format!("marula-uninstall-{name}-{}", uuid::Uuid::now_v7()));
        let leaf = dir.join("backups/uninstall-20261212T101500Z");
        std::fs::create_dir_all(&leaf).expect("the backup leaf");
        std::fs::write(leaf.join("marula.dump"), "a dump\n").expect("the dump");
        std::fs::write(
            dir.join(super::super::removal::PENDING),
            format!("{checkpoint}\n"),
        )
        .expect("the checkpoint");
        let target = ComposeRemoval {
            dir: dir.clone(),
            project: "marula".to_string(),
            compose_file: dir.join("deploy/docker-compose.yml"),
            env_file: dir.join("marula.env"),
        };
        (dir, target)
    }

    #[test]
    fn a_checkpoint_finds_the_same_leaf_whatever_spelling_wrote_it() {
        // The earlier run's `--dir .` writes `./backups/...`; a retry with the
        // absolute path must find the same dump instead of reporting none.
        let (dir, target) =
            resuming_target("resume-relative", "./backups/uninstall-20261212T101500Z");
        let expected = dir.join("backups/uninstall-20261212T101500Z");
        assert_eq!(target.resume_leaf().as_deref(), Some(expected.as_path()));
        let _ = std::fs::remove_dir_all(&dir);

        let (dir, target) = resuming_target("resume-absolute", &expected.display().to_string());
        let expected = dir.join("backups/uninstall-20261212T101500Z");
        assert_eq!(target.resume_leaf().as_deref(), Some(expected.as_path()));
        let _ = std::fs::remove_dir_all(&dir);

        // A path that carries a parent component resolves to the same leaf.
        let (dir, target) = resuming_target(
            "resume-parent",
            "./backups/../backups/uninstall-20261212T101500Z",
        );
        let expected = dir.join("backups/uninstall-20261212T101500Z");
        assert_eq!(target.resume_leaf().as_deref(), Some(expected.as_path()));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_checkpoint_that_names_something_else_does_not_resume() {
        // A name no backup of this install carries is not this install's dump,
        // even when it looks like one.
        let (dir, target) = resuming_target(
            "resume-outside",
            "/tmp/somewhere-else/uninstall-20200101T000000Z",
        );
        assert!(target.resume_leaf().is_none());
        let _ = std::fs::remove_dir_all(&dir);

        // A leaf name the writers do not produce is not a checkpoint either.
        let (dir, target) = resuming_target(
            "resume-foreign",
            "./backups/operator-export-20261212T101500Z",
        );
        std::fs::create_dir_all(dir.join("backups/operator-export-20261212T101500Z"))
            .expect("the operator's directory");
        std::fs::write(
            dir.join("backups/operator-export-20261212T101500Z/marula.dump"),
            "not ours\n",
        )
        .expect("its dump");
        assert!(target.resume_leaf().is_none());

        let _ = std::fs::remove_dir_all(&dir);
    }
}
