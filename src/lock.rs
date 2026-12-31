use std::{
    fs::{File, OpenOptions, TryLockError},
    path::Path,
    thread,
    time::{Duration, Instant},
};
use thiserror::Error;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum LockMode {
    Shared,
    Exclusive,
}

#[derive(Debug, Error)]
pub enum LockError {
    #[error("lock I/O error: {0}")]
    Io(#[from] std::io::Error),
    #[error("timed out acquiring advisory file lock")]
    TimedOut,
    #[error("lock path contains a symlink or is not inside the store root")]
    Conflict,
}

pub const DEFAULT_LOCK_TIMEOUT: Duration = Duration::from_secs(5);

#[derive(Debug)]
pub struct FileLock {
    file: Option<File>,
}

impl FileLock {
    pub fn for_store(
        root: &Path,
        name: &str,
        mode: LockMode,
        timeout: Duration,
    ) -> Result<Self, LockError> {
        Self::acquire_nofollow(root, root.join(format!("{name}.lock")), mode, timeout)
    }

    /// Acquires a lock without following symlinks in the store root or lock path.
    pub fn acquire_nofollow(
        root: impl AsRef<Path>,
        path: impl AsRef<Path>,
        mode: LockMode,
        timeout: Duration,
    ) -> Result<Self, LockError> {
        let root = root.as_ref();
        let path = path.as_ref();
        let root_meta = std::fs::symlink_metadata(root)?;
        if !root_meta.file_type().is_dir() {
            return Err(LockError::Conflict);
        }
        let root = std::fs::canonicalize(root)?;
        let path = if path.is_absolute() {
            path.to_path_buf()
        } else {
            root.join(path)
        };
        let parent = path.parent().ok_or(LockError::Conflict)?;
        let parent = std::fs::canonicalize(parent)?;
        if parent != root {
            return Err(LockError::Conflict);
        }
        let path = parent.join(path.file_name().ok_or(LockError::Conflict)?);
        if let Ok(metadata) = std::fs::symlink_metadata(&path) {
            if metadata.file_type().is_symlink() || !metadata.file_type().is_file() {
                return Err(LockError::Conflict);
            }
        }
        let file = open_lock_nofollow(&path, mode)?;
        match file {
            Some(file) => Self::lock_file(file, mode, timeout),
            None if mode == LockMode::Shared => Ok(Self { file: None }),
            None => unreachable!("exclusive lock does not use unlocked fallback"),
        }
    }

    #[deprecated(note = "use acquire_nofollow for symlink-safe locking")]
    pub fn acquire(
        path: impl AsRef<Path>,
        mode: LockMode,
        timeout: Duration,
    ) -> Result<Self, LockError> {
        let file = OpenOptions::new()
            .read(true)
            .write(true)
            .create(true)
            .truncate(false)
            .open(path)?;
        Self::lock_file(file, mode, timeout)
    }

    fn lock_file(file: File, mode: LockMode, timeout: Duration) -> Result<Self, LockError> {
        let deadline = Instant::now() + timeout;
        loop {
            let result = match mode {
                LockMode::Shared => file.try_lock_shared(),
                LockMode::Exclusive => file.try_lock(),
            };
            match result {
                Ok(()) => return Ok(Self { file: Some(file) }),
                Err(TryLockError::WouldBlock) => {
                    if Instant::now() >= deadline {
                        return Err(LockError::TimedOut);
                    }
                    thread::sleep(
                        Duration::from_millis(10)
                            .min(deadline.saturating_duration_since(Instant::now())),
                    );
                }
                Err(TryLockError::Error(error)) => return Err(LockError::Io(error)),
            }
        }
    }
}

#[cfg(unix)]
fn open_lock_nofollow(path: &Path, mode: LockMode) -> Result<Option<File>, LockError> {
    use std::os::unix::fs::OpenOptionsExt;
    let mut options = OpenOptions::new();
    options.custom_flags(libc::O_NOFOLLOW);
    match mode {
        LockMode::Shared => {
            options.read(true);
            match options.open(path) {
                Ok(file) => Ok(Some(file)),
                Err(error)
                    if matches!(
                        error.kind(),
                        std::io::ErrorKind::NotFound
                            | std::io::ErrorKind::PermissionDenied
                            | std::io::ErrorKind::ReadOnlyFilesystem
                    ) =>
                {
                    Ok(None)
                }
                Err(error) => Err(error.into()),
            }
        }
        LockMode::Exclusive => {
            options.write(true).create(true).truncate(false);
            options.open(path).map(Some).map_err(Into::into)
        }
    }
}

#[cfg(not(unix))]
fn open_lock_nofollow(path: &Path, mode: LockMode) -> Result<Option<File>, LockError> {
    let mut options = OpenOptions::new();
    match mode {
        LockMode::Shared => {
            options.read(true);
            match options.open(path) {
                Ok(file) => Ok(Some(file)),
                Err(error)
                    if matches!(
                        error.kind(),
                        std::io::ErrorKind::NotFound
                            | std::io::ErrorKind::PermissionDenied
                            | std::io::ErrorKind::ReadOnlyFilesystem
                    ) =>
                {
                    Ok(None)
                }
                Err(error) => Err(error.into()),
            }
        }
        LockMode::Exclusive => {
            options.write(true).create(true).truncate(false);
            options.open(path).map(Some).map_err(Into::into)
        }
    }
}

impl Drop for FileLock {
    fn drop(&mut self) {
        if let Some(file) = &self.file {
            let _ = file.unlock();
        }
    }
}

#[cfg(test)]
#[allow(deprecated)]
mod tests {
    use super::*;
    use tempfile::NamedTempFile;

    #[test]
    fn locks_release_and_timeout() {
        let path = NamedTempFile::new().unwrap();
        let held =
            FileLock::acquire(path.path(), LockMode::Exclusive, Duration::from_secs(1)).unwrap();
        assert!(matches!(
            FileLock::acquire(path.path(), LockMode::Exclusive, Duration::from_millis(30)),
            Err(LockError::TimedOut)
        ));
        drop(held);
        assert!(
            FileLock::acquire(path.path(), LockMode::Exclusive, Duration::from_secs(1)).is_ok()
        );
    }

    #[test]
    fn nofollow_rejects_symlinked_lock_and_root() {
        let dir = tempfile::tempdir().unwrap();
        let target = dir.path().join("target.lock");
        File::create(&target).unwrap();
        let lock = dir.path().join("write.lock");
        std::os::unix::fs::symlink(&target, &lock).unwrap();
        assert!(matches!(
            FileLock::acquire_nofollow(
                dir.path(),
                &lock,
                LockMode::Exclusive,
                Duration::from_millis(50)
            ),
            Err(LockError::Conflict)
        ));
        let root_link = dir.path().with_file_name(format!(
            "{}-link",
            dir.path().file_name().unwrap().to_string_lossy()
        ));
        std::os::unix::fs::symlink(dir.path(), &root_link).unwrap();
        assert!(matches!(
            FileLock::acquire_nofollow(
                &root_link,
                root_link.join("another.lock"),
                LockMode::Exclusive,
                Duration::from_millis(50)
            ),
            Err(LockError::Conflict)
        ));
    }

    #[test]
    fn missing_shared_lock_is_non_mutating_fallback() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("missing.lock");
        let lock = FileLock::acquire_nofollow(
            dir.path(),
            &path,
            LockMode::Shared,
            Duration::from_millis(50),
        )
        .unwrap();
        assert!(!path.exists());
        assert!(lock.file.is_none());
        assert!(
            FileLock::acquire_nofollow(
                dir.path(),
                &path,
                LockMode::Exclusive,
                Duration::from_millis(50)
            )
            .is_ok()
        );
        assert!(path.exists());
    }

    #[cfg(unix)]
    #[test]
    fn read_only_directory_shared_lock_falls_back_without_creation() {
        use std::os::unix::fs::PermissionsExt;
        let uid = std::process::Command::new("id").arg("-u").output().unwrap();
        let uid = String::from_utf8(uid.stdout).unwrap();
        assert_ne!(
            uid.trim(),
            "0",
            "permission acceptance requires a non-root effective UID"
        );
        let dir = tempfile::tempdir().unwrap();
        std::fs::set_permissions(dir.path(), std::fs::Permissions::from_mode(0o555)).unwrap();
        let path = dir.path().join("read.lock");
        let shared = FileLock::acquire_nofollow(
            dir.path(),
            &path,
            LockMode::Shared,
            Duration::from_millis(50),
        )
        .unwrap();
        assert!(shared.file.is_none());
        assert!(!path.exists());
        assert!(matches!(
            FileLock::acquire_nofollow(
                dir.path(),
                &path,
                LockMode::Exclusive,
                Duration::from_millis(50)
            ),
            Err(LockError::Io(_))
        ));
    }

    #[test]
    fn child_lock_helper() {
        let Ok(path) = std::env::var("RHIZOME_LOCK_CHILD_PATH") else {
            return;
        };
        let mode = std::env::var("RHIZOME_LOCK_CHILD_MODE").unwrap();
        let result = FileLock::acquire(path, LockMode::Exclusive, Duration::from_millis(180));
        match mode.as_str() {
            "timeout" => assert!(matches!(result, Err(LockError::TimedOut))),
            "acquire" => assert!(result.is_ok()),
            _ => panic!("unknown helper mode"),
        }
    }

    #[test]
    fn spawned_process_observes_contention_timeout_and_drop_release() {
        let path = NamedTempFile::new().unwrap();
        let held =
            FileLock::acquire(path.path(), LockMode::Exclusive, Duration::from_secs(1)).unwrap();
        let run_child = |mode: &str| {
            std::process::Command::new(std::env::current_exe().unwrap())
                .args(["--exact", "lock::tests::child_lock_helper", "--nocapture"])
                .env("RHIZOME_LOCK_CHILD_PATH", path.path())
                .env("RHIZOME_LOCK_CHILD_MODE", mode)
                .status()
                .unwrap()
        };
        assert!(run_child("timeout").success());
        drop(held);
        assert!(run_child("acquire").success());
    }
}
