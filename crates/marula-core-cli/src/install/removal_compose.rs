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
    fn compose_args(&self) -> Vec<String> {
        let mut args = vec![
            "compose".to_string(),
            "--project-name".to_string(),
            self.project.clone(),
        ];
        if self.env_file.is_file() {
            args.extend([
                "--env-file".to_string(),
                self.env_file.display().to_string(),
            ]);
        }
        args.extend(["-f".to_string(), self.compose_file.display().to_string()]);
        args
    }

    fn down_step(&self) -> RemovalStep {
        let mut args = self.compose_args();
        // `--remove-orphans` targets containers that carry this project's label
        // and no longer appear in the file, which is still this install's work.
        // `-v` is never passed: the volumes are removed one at a time, after
        // their labels are checked.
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

    fn dump_step(&self, leaf: &Path) -> RemovalStep {
        let mut args = self.compose_args();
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
        let containers = seam
            .run(
                "docker",
                &[
                    "ps".to_string(),
                    "-a".to_string(),
                    "--format".to_string(),
                    "{{json .}}".to_string(),
                ],
            )
            .map_err(|error| {
                RemovalError::Refused(format!(
                    "docker could not list containers: {error}. Uninstall does not remove what it \
                     cannot see."
                ))
            })?;
        let volumes = seam
            .run(
                "docker",
                &[
                    "volume".to_string(),
                    "ls".to_string(),
                    "--format".to_string(),
                    "{{json .}}".to_string(),
                ],
            )
            .map_err(|error| {
                RemovalError::Refused(format!(
                    "docker could not list volumes: {error}. Uninstall does not remove what it \
                     cannot see."
                ))
            })?;
        Ok(Observed {
            containers: parse_containers(&containers),
            volumes: parse_volumes(&volumes),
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
        // and refuse when it disagrees.
        for container in &observed.containers {
            if container.project.as_deref() == Some(project) {
                if let Some(working_dir) = &container.working_dir {
                    if !super::removal::same_dir(working_dir, &self.dir) {
                        refused.push(format!(
                            "container {} carries this install's project label but the working \
                             directory {working_dir}, not {}. It is not removed; a person must \
                             decide whose it is.",
                            container.name,
                            self.dir.display()
                        ));
                    }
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
                let same_working_dir = volume
                    .working_dir
                    .as_deref()
                    .is_none_or(|working_dir| super::removal::same_dir(working_dir, &self.dir));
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
        // backup.
        let mut backup = None;
        if reach == Reach::Purge {
            if request.no_backup {
                notes.push(
                    "--no-backup: no database dump and no marula.env copy were taken before the \
                     purge."
                        .to_string(),
                );
            } else {
                let postgres_up = observed.containers.iter().any(|container| {
                    container.project.as_deref() == Some(project)
                        && container.service.as_deref() == Some("postgres")
                        && container.running
                });
                if !postgres_up {
                    return Err(RemovalError::Refused(format!(
                        "Postgres is not running, so a dump cannot be taken now. Start the stack \
                         with `marula repair --dir {} --apply` and run this again, or pass \
                         --no-backup to purge without one.",
                        self.dir.display()
                    )));
                }
                let leaf = self.backup_leaf();
                if let Some(step) = self.env_copy_step(&leaf) {
                    steps.push(step);
                }
                steps.push(self.dump_step(&leaf));
                backup = Some(leaf);
            }
        }

        steps.push(self.down_step());

        if reach == Reach::Purge {
            let mut volumes: Vec<&VolumeFact> = owned_volumes.clone();
            volumes.sort_by(|left, right| left.name.cmp(&right.name));
            for volume in &volumes {
                steps.push(RemovalStep {
                    kind: RemovalStepKind::Run {
                        program: "docker".to_string(),
                        args: vec!["volume".to_string(), "rm".to_string(), volume.name.clone()],
                        stdout_to: None,
                    },
                    resource: format!("the volume {}", volume.name),
                    reason: "its com.docker.compose.project label names this install".to_string(),
                });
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

            // Earlier backups go; the one this run took stays.
            let backups = self.dir.join("backups");
            if backups.is_dir() {
                let mut entries: Vec<PathBuf> = std::fs::read_dir(&backups)
                    .map(|entries| entries.flatten().map(|entry| entry.path()).collect())
                    .unwrap_or_default();
                entries.sort();
                for entry in entries {
                    if backup.as_ref() == Some(&entry) {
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
            if let Ok(entries) = std::fs::read_dir(&self.dir) {
                let mut unknown: Vec<String> = entries
                    .flatten()
                    .map(|entry| entry.file_name().to_string_lossy().to_string())
                    .filter(|name| !known.contains(name))
                    .collect();
                unknown.sort();
                for name in unknown {
                    left.push(format!(
                        "{} is not a file the record names and is left in place",
                        self.dir.join(&name).display()
                    ));
                }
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

        let images = self.image_steps(record, request, &mut notes);
        if reach == Reach::Purge && !request.yes && !request.apply {
            notes.push(
                "this run only prints the plan. When you apply it, the purge asks you to type \
                 the install directory or `delete`, or pass --yes."
                    .to_string(),
            );
        }
        for image in &images {
            steps.push(RemovalStep {
                kind: RemovalStepKind::Run {
                    program: "docker".to_string(),
                    args: vec!["image".to_string(), "rm".to_string(), image.clone()],
                    stdout_to: None,
                },
                resource: format!("the image {image}"),
                reason: "the record pins it by digest and --remove-images was given".to_string(),
            });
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

fn label(project: Option<&str>) -> &str {
    project.unwrap_or("missing")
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
            let labels = parse_labels(row.get("Labels"));
            let name = row
                .get("Names")
                .and_then(serde_json::Value::as_str)
                .unwrap_or_default()
                .split(',')
                .next()
                .unwrap_or_default()
                .to_string();
            if name.is_empty() {
                return None;
            }
            Some(ContainerFact {
                name,
                project: labels.get("com.docker.compose.project").cloned(),
                working_dir: labels
                    .get("com.docker.compose.project.working_dir")
                    .cloned(),
                service: labels.get("com.docker.compose.service").cloned(),
                running: row.get("State").and_then(serde_json::Value::as_str) == Some("running"),
            })
        })
        .collect()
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
            let labels = parse_labels(row.get("Labels"));
            let name = row
                .get("Name")
                .and_then(serde_json::Value::as_str)
                .unwrap_or_default()
                .to_string();
            if name.is_empty() {
                return None;
            }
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

fn parse_labels(raw: Option<&serde_json::Value>) -> std::collections::BTreeMap<String, String> {
    let Some(text) = raw.and_then(serde_json::Value::as_str) else {
        return std::collections::BTreeMap::new();
    };
    text.split(',')
        .filter_map(|pair| pair.split_once('='))
        .map(|(name, value)| (name.trim().to_string(), value.trim().to_string()))
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn container_labels_are_read_and_a_running_state_is_kept() {
        let row = r#"{"Names":"marula-core-api-1","State":"running","Labels":"com.docker.compose.project=marula,com.docker.compose.project.working_dir=/srv/marula,com.docker.compose.service=core-api"}"#;
        let containers = parse_containers(row.as_bytes());
        assert_eq!(containers.len(), 1);
        assert_eq!(containers[0].name, "marula-core-api-1");
        assert_eq!(containers[0].project.as_deref(), Some("marula"));
        assert_eq!(containers[0].working_dir.as_deref(), Some("/srv/marula"));
        assert_eq!(containers[0].service.as_deref(), Some("core-api"));
        assert!(containers[0].running);
    }

    #[test]
    fn volume_labels_are_read_and_a_missing_label_is_none() {
        let rows =
            "{\"Name\":\"marula_pgdata\",\"Labels\":\"com.docker.compose.project=marula\"}\n\
                    {\"Name\":\"other_pgdata\",\"Labels\":null}\n";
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
}
