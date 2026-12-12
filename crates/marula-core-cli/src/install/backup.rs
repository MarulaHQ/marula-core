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

#[cfg(windows)]
fn private_dir_all(path: &Path) -> std::io::Result<()> {
    std::fs::create_dir_all(path)?;
    restrict_to_owner(path)
}

/// Creates one directory that only its owner can enter.
#[cfg(unix)]
fn private_dir(path: &Path) -> std::io::Result<()> {
    use std::os::unix::fs::DirBuilderExt;
    std::fs::DirBuilder::new().mode(0o700).create(path)
}

#[cfg(windows)]
fn private_dir(path: &Path) -> std::io::Result<()> {
    std::fs::create_dir(path)?;
    if let Err(error) = restrict_to_owner(path) {
        // The leaf is empty at this point; leaving it behind without the ACL
        // would be a directory an operator later fills by hand.
        let _ = std::fs::remove_dir(path);
        return Err(error);
    }
    Ok(())
}

/// Removes inherited access from a directory and grants its owner full control.
///
/// Windows inherits the parent's ACL when a directory is created, so a leaf
/// under an install directory other local users can read would expose the
/// `marula.env` copy written into it. `icacls /inheritance:r` drops every
/// inherited entry and `/grant:r` leaves the owner's full control as the only
/// grant. The account name comes from `USERNAME`, the same account the process
/// runs as. A run that cannot name its owner, or whose `icacls` call fails,
/// refuses rather than writing a credential into a directory whose access it
/// could not restrict.
#[cfg(windows)]
fn restrict_to_owner(path: &Path) -> std::io::Result<()> {
    use std::process::{Command, Stdio};

    let owner = std::env::var("USERNAME").ok();
    let grant = acl_grant(owner.as_deref())
        .map_err(|reason| std::io::Error::new(std::io::ErrorKind::PermissionDenied, reason))?;
    let status = Command::new("icacls")
        .arg(path)
        .arg("/inheritance:r")
        .arg("/grant:r")
        .arg(&grant)
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .map_err(|error| {
            std::io::Error::new(
                std::io::ErrorKind::PermissionDenied,
                format!(
                    "could not run icacls to restrict {} to its owner ({error}); refusing to \
                     write a credential backup into a directory whose access cannot be verified",
                    path.display()
                ),
            )
        })?;
    if status.success() {
        Ok(())
    } else {
        Err(std::io::Error::new(
            std::io::ErrorKind::PermissionDenied,
            format!(
                "icacls could not restrict {} to its owner (exit {status}); refusing to write a \
                 credential backup into a directory whose access cannot be verified",
                path.display()
            ),
        ))
    }
}

/// The `icacls` grant that leaves a directory to its owner alone.
///
/// `None` (or a blank name) is the refusal: without the account the process
/// runs as there is no grant to make, and an unrestricted leaf is the leak this
/// function exists to prevent. `(OI)(CI)` makes the grant inherit to files and
/// subdirectories, so the credential files written inside are covered too.
#[cfg(any(windows, test))]
fn acl_grant(owner: Option<&str>) -> Result<String, String> {
    let Some(owner) = owner.map(str::trim).filter(|owner| !owner.is_empty()) else {
        return Err(
            "the account this process runs as is not published (USERNAME is empty), so \
                    the backup directory cannot be restricted to its owner; refusing to write a \
                    credential backup whose access cannot be verified"
                .to_string(),
        );
    };
    // An account that begins with a switch character would be read by
    // `icacls` as an option rather than a grantee, and a control character is
    // not a name any account has. Refusing keeps the grant this function
    // claims to make the grant that runs.
    if owner.starts_with('/') || owner.starts_with('-') || owner.chars().any(char::is_control) {
        return Err(format!(
            "{owner:?} is not a usable account name (it could be read as an icacls switch), so \
             the backup directory cannot be restricted to its owner; refusing to write a \
             credential backup whose access cannot be verified"
        ));
    }
    Ok(format!("{owner}:(OI)(CI)F"))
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

/// The Windows ACL rule, proved on every platform.
///
/// The `icacls` call itself needs Windows, but the decision it depends on — an
/// owner exists or the directory is refused — is a pure function, so the refusal
/// path is a unit test wherever this crate is built.
#[cfg(test)]
mod acl_tests {
    use super::*;

    #[test]
    fn a_backup_leaf_is_refused_when_its_owner_cannot_be_named() {
        for owner in [None, Some(""), Some("   ")] {
            let error = acl_grant(owner).expect_err("no account means no restrictive grant");
            assert!(error.contains("access cannot be verified"), "{error}");
            assert!(error.contains("credential backup"), "{error}");
        }
        for owner in [Some("/grant:r"), Some("-grant"), Some("alice\nbob")] {
            let error = acl_grant(owner).expect_err("not an account name icacls can grant to");
            assert!(error.contains("access cannot be verified"), "{error}");
        }
    }

    #[test]
    fn the_acl_grant_keeps_only_the_owner_and_inherits_to_the_files() {
        assert_eq!(
            acl_grant(Some("alice")).expect("an owner is enough"),
            "alice:(OI)(CI)F"
        );
        assert_eq!(
            acl_grant(Some("  alice  ")).expect("the account name is trimmed"),
            "alice:(OI)(CI)F"
        );
    }
}
