//! Backup directories the lifecycle verbs write.
//!
//! Purpose: one rule for naming and creating a backup leaf, shared by every
//! verb that writes one. The directory is created exclusively, so two runs in
//! the same second get two directories rather than one shared leaf: the second
//! write would otherwise replace the only saved copy of the bytes the first run
//! overwrote.
//!
//! Non-purpose: it does not decide what goes in a backup. Repair saves the files
//! the record owns, update saves the install, and reconfigure saves the values
//! it is about to change. Each verb knows its own file set; this module only
//! makes the directory unique.

use std::path::{Path, PathBuf};

/// The stamp every backup directory ends with: `YYYYMMDDTHHMMSSZ`.
///
/// ISO basic format so the name sorts chronologically, which is what the verbs
/// that read old backups rely on.
pub(crate) fn stamp_now() -> String {
    chrono::Utc::now().format("%Y%m%dT%H%M%SZ").to_string()
}

/// Creates a backup leaf that no run has used, or says why it cannot.
///
/// `name` is the whole leaf name (`repair-<stamp>`, `reconfigure-<stamp>`); the
/// caller owns the prefix because the verb is the thing an operator looks for
/// when they open `backups/`. A taken name gets `-2`, `-3`, … rather than
/// sharing a directory.
pub(crate) fn create_leaf(backups: &Path, name: &str) -> Result<PathBuf, String> {
    // A backup leaf holds `marula.env`, so neither it nor its parent is for
    // anyone but the owner. The files inside are written owner-only; the
    // directory modes are the other half of that.
    private_dir_all(backups)
        .map_err(|error| format!("could not create {}: {error}", backups.display()))?;
    for attempt in 1..=1000_u16 {
        let candidate = if attempt == 1 {
            backups.join(name)
        } else {
            backups.join(format!("{name}-{attempt}"))
        };
        match private_dir(&candidate) {
            Ok(()) => return Ok(candidate),
            Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => continue,
            Err(error) => {
                return Err(format!(
                    "could not create the backup at {}: {error}",
                    candidate.display()
                ))
            }
        }
    }
    Err(format!(
        "no free name for a backup under {}: 1000 names are taken",
        backups.display()
    ))
}

/// Creates a directory (and its parents) that only its owner can enter.
#[cfg(unix)]
fn private_dir_all(path: &Path) -> std::io::Result<()> {
    use std::os::unix::fs::DirBuilderExt;
    std::fs::DirBuilder::new()
        .recursive(true)
        .mode(0o700)
        .create(path)
}

#[cfg(not(unix))]
fn private_dir_all(path: &Path) -> std::io::Result<()> {
    std::fs::create_dir_all(path)
}

/// Creates one directory that only its owner can enter.
#[cfg(unix)]
fn private_dir(path: &Path) -> std::io::Result<()> {
    use std::os::unix::fs::DirBuilderExt;
    std::fs::DirBuilder::new().mode(0o700).create(path)
}

#[cfg(not(unix))]
fn private_dir(path: &Path) -> std::io::Result<()> {
    std::fs::create_dir(path)
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;
    use std::os::unix::fs::PermissionsExt;

    fn scratch(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "marula-backup-{}-{name}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|elapsed| elapsed.as_nanos())
                .unwrap_or_default()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        dir
    }

    #[test]
    fn a_backup_leaf_is_owner_only() {
        let root = scratch("modes");
        let backups = root.join("backups");
        let leaf = create_leaf(&backups, "reconfigure-test").expect("leaf");
        for path in [&backups, &leaf] {
            let mode = std::fs::metadata(path)
                .expect("metadata")
                .permissions()
                .mode()
                & 0o777;
            assert_eq!(mode, 0o700, "{} is owner-only", path.display());
        }
        let _ = std::fs::remove_dir_all(&root);
    }
}
