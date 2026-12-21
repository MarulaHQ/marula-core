//! One install-scoped lock shared by every lifecycle writer.
//!
//! Purpose: an update's backup covers a window until its verification or
//! rollback; a second writer (from this process, another installer window, or
//! the CLI) must not commit inside that window. The lock is an OS file lock on
//! a stable path derived from the install directory, so the kernel releases it
//! if a process dies. Nested cooperative calls on the same thread (the Session
//! checking a reviewed plan before the engine applies it) re-enter the lock
//! instead of deadlocking against themselves.
//!
//! Non-purpose: it does not serialize read-only plans; it protects applies and
//! the recovery window around them.

use std::cell::RefCell;
use std::collections::{HashMap, HashSet};
use std::fs::{File, OpenOptions};
use std::hash::{Hash as _, Hasher as _};
use std::path::{Path, PathBuf};
use std::sync::{Mutex, OnceLock};

thread_local! {
    static THREAD_HELD: RefCell<HashMap<PathBuf, usize>> = RefCell::new(HashMap::new());
}

fn process_held() -> &'static Mutex<HashSet<PathBuf>> {
    static HELD: OnceLock<Mutex<HashSet<PathBuf>>> = OnceLock::new();
    HELD.get_or_init(|| Mutex::new(HashSet::new()))
}

/// The stable lock file for an install directory.
pub(crate) fn lock_path(dir: &Path) -> PathBuf {
    let canonical = std::fs::canonicalize(dir).unwrap_or_else(|_| dir.to_path_buf());
    let mut hasher = std::collections::hash_map::DefaultHasher::new();
    canonical.hash(&mut hasher);
    std::env::temp_dir().join(format!("marula-lifecycle-{:016x}.lock", hasher.finish()))
}

/// An exclusive install-scoped lifecycle lock.
#[derive(Debug)]
pub struct InstallLock {
    path: PathBuf,
    file: Option<File>,
}

impl InstallLock {
    /// Takes the install-scoped lock or names the operation holding it.
    pub fn acquire(dir: &Path) -> Result<Self, String> {
        let path = lock_path(dir);
        let nested = THREAD_HELD.with(|held| {
            let mut held = held.borrow_mut();
            if let Some(count) = held.get_mut(&path) {
                *count += 1;
                true
            } else {
                false
            }
        });
        if nested {
            return Ok(Self { path, file: None });
        }

        let mut held = process_held()
            .lock()
            .map_err(|_| "the lifecycle lock registry is poisoned".to_string())?;
        if held.contains(&path) {
            return Err(overlap_message(dir, &path));
        }
        let file = OpenOptions::new()
            .read(true)
            .write(true)
            .create(true)
            .truncate(false)
            .open(&path)
            .map_err(|error| {
                format!(
                    "could not open the lifecycle lock at {}: {error}. Nothing was written.",
                    path.display()
                )
            })?;
        match file.try_lock() {
            Ok(()) => {
                held.insert(path.clone());
            }
            Err(std::fs::TryLockError::WouldBlock) => {
                return Err(overlap_message(dir, &path));
            }
            Err(std::fs::TryLockError::Error(error)) => {
                return Err(format!(
                    "could not take the lifecycle lock at {}: {error}. Nothing was written.",
                    path.display()
                ));
            }
        }
        THREAD_HELD.with(|held| {
            held.borrow_mut().insert(path.clone(), 1);
        });
        Ok(Self {
            path,
            file: Some(file),
        })
    }
}

fn overlap_message(dir: &Path, path: &Path) -> String {
    format!(
        "another lifecycle operation is running for {} (lock {}). Wait for it to finish and \
         review the plan again; nothing was written.",
        dir.display(),
        path.display()
    )
}

impl Drop for InstallLock {
    fn drop(&mut self) {
        let last_on_thread = THREAD_HELD.with(|held| {
            let mut held = held.borrow_mut();
            let Some(count) = held.get_mut(&self.path) else {
                return false;
            };
            *count = count.saturating_sub(1);
            if *count == 0 {
                held.remove(&self.path);
                true
            } else {
                false
            }
        });
        if last_on_thread && self.file.is_some() {
            if let Ok(mut held) = process_held().lock() {
                held.remove(&self.path);
            }
            if let Some(file) = &self.file {
                let _ = file.unlock();
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_second_thread_is_refused_and_the_first_drop_releases_it() {
        let dir = std::env::temp_dir().join(format!("marula-lock-{}", uuid::Uuid::now_v7()));
        std::fs::create_dir_all(&dir).expect("dir");
        let first = InstallLock::acquire(&dir).expect("first lock");
        let second_dir = dir.clone();
        let refused = std::thread::spawn(move || InstallLock::acquire(&second_dir).is_err())
            .join()
            .expect("thread");
        assert!(refused, "another thread must not share the install lock");
        drop(first);
        InstallLock::acquire(&dir).expect("released");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_nested_call_on_the_same_thread_reenters() {
        let dir = std::env::temp_dir().join(format!("marula-lock-{}", uuid::Uuid::now_v7()));
        std::fs::create_dir_all(&dir).expect("dir");
        let outer = InstallLock::acquire(&dir).expect("outer");
        let inner = InstallLock::acquire(&dir).expect("inner");
        drop(inner);
        drop(outer);
        InstallLock::acquire(&dir).expect("released after both");
        let _ = std::fs::remove_dir_all(&dir);
    }
}
