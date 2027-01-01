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
#[non_exhaustive]
pub enum LockError {
    #[error("lock I/O error: {0}")]
    Io(#[from] std::io::Error),
    #[error("timed out acquiring advisory file lock")]
    TimedOut,
    #[error("{0}")]
    Conflict(String),
}

pub fn lock_error_code(error: &LockError) -> crate::output::ErrorCode {
    match error {
        LockError::TimedOut | LockError::Conflict(_) => crate::output::ErrorCode::Conflict,
        LockError::Io(_) => crate::output::ErrorCode::General,
    }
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
        let root_meta = match std::fs::symlink_metadata(root) {
            Ok(metadata) => metadata,
            Err(error)
                if mode == LockMode::Shared && error.kind() == std::io::ErrorKind::NotFound =>
            {
                let root_abs = if root.is_absolute() {
                    root.to_path_buf()
                } else {
                    std::env::current_dir()?.join(root)
                };
                let candidate = if path.is_absolute() {
                    path.to_path_buf()
                } else {
                    let cwd_path = std::env::current_dir()?.join(path);
                    if cwd_path.starts_with(&root_abs) {
                        cwd_path
                    } else {
                        root_abs.join(path)
                    }
                };
                let parent = candidate
                    .parent()
                    .ok_or_else(|| LockError::Conflict("lock path has no parent".into()))?;
                let relative_parent = parent.strip_prefix(&root_abs).map_err(|_| {
                    LockError::Conflict("lock path is outside the store root".into())
                })?;
                if candidate.file_name().is_none() {
                    return Err(LockError::Conflict("lock path has no filename".into()));
                }
                if relative_parent
                    .components()
                    .any(|component| !matches!(component, std::path::Component::Normal(_)))
                {
                    return Err(LockError::Conflict(
                        "lock parent contains an invalid component".into(),
                    ));
                }
                return Ok(Self { file: None });
            }
            Err(error) => return Err(error.into()),
        };
        if !root_meta.file_type().is_dir() {
            return Err(LockError::Conflict(
                "store root is a symlink or not a directory".into(),
            ));
        }
        let root_path = if root.is_absolute() {
            root.to_path_buf()
        } else {
            std::env::current_dir()?.join(root)
        };
        let root = std::fs::canonicalize(root)?;
        let path = if path.is_absolute() {
            path.strip_prefix(&root_path)
                .or_else(|_| path.strip_prefix(&root))
                .map(|relative| root.join(relative))
                .unwrap_or_else(|_| path.to_path_buf())
        } else {
            let cwd_path = std::env::current_dir()?.join(path);
            cwd_path
                .strip_prefix(&root_path)
                .or_else(|_| cwd_path.strip_prefix(&root))
                .map(|relative| root.join(relative))
                .unwrap_or_else(|_| root.join(path))
        };
        let parent = path
            .parent()
            .ok_or_else(|| LockError::Conflict("lock path has no parent".into()))?;
        let relative_parent = parent
            .strip_prefix(&root)
            .map_err(|_| LockError::Conflict("lock path is outside the store root".into()))?;
        if relative_parent
            .components()
            .any(|component| !matches!(component, std::path::Component::Normal(_)))
        {
            return Err(LockError::Conflict(
                "lock parent contains an invalid component".into(),
            ));
        }
        let mut current = root.clone();
        for component in relative_parent.components() {
            current.push(component);
            match std::fs::symlink_metadata(&current) {
                Ok(metadata)
                    if metadata.file_type().is_symlink() || !metadata.file_type().is_dir() =>
                {
                    return Err(LockError::Conflict(
                        "lock parent is a symlink or not a directory".into(),
                    ));
                }
                Ok(_) => {}
                Err(error)
                    if mode == LockMode::Shared
                        && matches!(
                            error.kind(),
                            std::io::ErrorKind::NotFound
                                | std::io::ErrorKind::PermissionDenied
                                | std::io::ErrorKind::ReadOnlyFilesystem
                        ) =>
                {
                    return Ok(Self { file: None });
                }
                Err(error) => return Err(error.into()),
            }
        }
        if current != parent {
            return Err(LockError::Conflict(
                "lock path is outside the store root".into(),
            ));
        }
        let path = current.join(
            path.file_name()
                .ok_or_else(|| LockError::Conflict("lock path has no filename".into()))?,
        );
        if let Ok(metadata) = std::fs::symlink_metadata(&path) {
            if metadata.file_type().is_symlink() || !metadata.file_type().is_file() {
                return Err(LockError::Conflict(
                    "lock path is a symlink or not a regular file".into(),
                ));
            }
        }
        let file = open_lock_nofollow(&path, mode)?;
        match file {
            Some(file) => Self::lock_file(file, mode, timeout),
            None if mode == LockMode::Shared => Ok(Self { file: None }),
            None => unreachable!("exclusive lock does not use unlocked fallback"),
        }
    }

    #[cfg(unix)]
    pub fn acquire_at_fd(
        dir: std::os::fd::BorrowedFd<'_>,
        name: &str,
        mode: LockMode,
        timeout: Duration,
    ) -> Result<Self, LockError> {
        use std::{
            ffi::CString,
            os::fd::{AsRawFd, FromRawFd},
        };
        let name = CString::new(name).map_err(|error| {
            LockError::Io(std::io::Error::new(std::io::ErrorKind::InvalidInput, error))
        })?;
        if name.as_bytes().contains(&b'/') || name.as_bytes() == b"." || name.as_bytes() == b".." {
            return Err(LockError::Conflict(
                "lock name must be a single path component".into(),
            ));
        }
        let flags = match mode {
            LockMode::Shared => libc::O_RDWR | libc::O_CREAT | libc::O_CLOEXEC | libc::O_NOFOLLOW,
            LockMode::Exclusive => {
                libc::O_RDWR | libc::O_CREAT | libc::O_CLOEXEC | libc::O_NOFOLLOW
            }
        };
        let fd = unsafe { libc::openat(dir.as_raw_fd(), name.as_ptr(), flags, 0o666) };
        let fd = if fd < 0 {
            let error = std::io::Error::last_os_error();
            if error.raw_os_error() == Some(libc::ELOOP) {
                return Err(LockError::Conflict("lock path is a symlink".into()));
            }
            if mode == LockMode::Shared {
                if matches!(
                    error.kind(),
                    std::io::ErrorKind::PermissionDenied
                        | std::io::ErrorKind::ReadOnlyFilesystem
                        | std::io::ErrorKind::NotFound
                ) {
                    let readonly = unsafe {
                        libc::openat(
                            dir.as_raw_fd(),
                            name.as_ptr(),
                            libc::O_RDONLY | libc::O_CLOEXEC | libc::O_NOFOLLOW,
                        )
                    };
                    if readonly >= 0 {
                        readonly
                    } else {
                        let fallback_error = std::io::Error::last_os_error();
                        if fallback_error.raw_os_error() == Some(libc::ELOOP) {
                            return Err(LockError::Conflict("lock path is a symlink".into()));
                        }
                        if matches!(
                            fallback_error.kind(),
                            std::io::ErrorKind::PermissionDenied
                                | std::io::ErrorKind::ReadOnlyFilesystem
                                | std::io::ErrorKind::NotFound
                        ) {
                            return Ok(Self { file: None });
                        }
                        return Err(fallback_error.into());
                    }
                } else {
                    return Err(error.into());
                }
            } else {
                return Err(error.into());
            }
        } else {
            fd
        };
        Self::lock_file(unsafe { File::from_raw_fd(fd) }, mode, timeout)
    }

    #[deprecated(note = "use acquire_nofollow or acquire_at_fd for symlink-safe locking")]
    pub fn acquire(
        path: impl AsRef<Path>,
        mode: LockMode,
        timeout: Duration,
    ) -> Result<Self, LockError> {
        let path = path.as_ref();
        let mut options = OpenOptions::new();
        options.read(true).write(true).create(true).truncate(false);
        match options.open(path) {
            Ok(file) => Self::lock_file(file, mode, timeout),
            Err(error)
                if mode == LockMode::Shared
                    && matches!(
                        error.kind(),
                        std::io::ErrorKind::PermissionDenied
                            | std::io::ErrorKind::ReadOnlyFilesystem
                            | std::io::ErrorKind::NotFound
                    ) =>
            {
                match OpenOptions::new().read(true).open(path) {
                    Ok(file) => Self::lock_file(file, mode, timeout),
                    Err(fallback)
                        if matches!(
                            fallback.kind(),
                            std::io::ErrorKind::PermissionDenied
                                | std::io::ErrorKind::ReadOnlyFilesystem
                                | std::io::ErrorKind::NotFound
                        ) =>
                    {
                        Ok(Self { file: None })
                    }
                    Err(fallback) => Err(fallback.into()),
                }
            }
            Err(error) => Err(error.into()),
        }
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
            options.read(true).write(true).create(true).truncate(false);
            match options.open(path) {
                Ok(file) => Ok(Some(file)),
                Err(error)
                    if matches!(
                        error.kind(),
                        std::io::ErrorKind::PermissionDenied
                            | std::io::ErrorKind::ReadOnlyFilesystem
                    ) =>
                {
                    let mut readonly = OpenOptions::new();
                    readonly.read(true).custom_flags(libc::O_NOFOLLOW);
                    match readonly.open(path) {
                        Ok(file) => Ok(Some(file)),
                        Err(fallback)
                            if matches!(
                                fallback.kind(),
                                std::io::ErrorKind::NotFound
                                    | std::io::ErrorKind::PermissionDenied
                                    | std::io::ErrorKind::ReadOnlyFilesystem
                            ) =>
                        {
                            Ok(None)
                        }
                        Err(fallback) if fallback.raw_os_error() == Some(libc::ELOOP) => {
                            Err(LockError::Conflict("lock path is a symlink".into()))
                        }
                        Err(fallback) => Err(fallback.into()),
                    }
                }
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(None),
                Err(error) if error.raw_os_error() == Some(libc::ELOOP) => {
                    Err(LockError::Conflict("lock path is a symlink".into()))
                }
                Err(error) => Err(error.into()),
            }
        }
        LockMode::Exclusive => {
            options.read(true).write(true).create(true).truncate(false);
            match options.open(path) {
                Ok(file) => Ok(Some(file)),
                Err(error) if error.raw_os_error() == Some(libc::ELOOP) => {
                    Err(LockError::Conflict("lock path is a symlink".into()))
                }
                Err(error) => Err(error.into()),
            }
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
            Err(LockError::Conflict(_))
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
            Err(LockError::Conflict(_))
        ));
    }

    #[cfg(unix)]
    #[test]
    fn acquire_at_fd_locks_normally_times_out_and_rejects_symlinks() {
        use std::os::fd::AsFd;
        let dir = tempfile::tempdir().unwrap();
        let dir_fd = File::open(dir.path()).unwrap();
        let held = FileLock::acquire_at_fd(
            dir_fd.as_fd(),
            "held.lock",
            LockMode::Exclusive,
            Duration::from_millis(50),
        )
        .unwrap();
        assert!(matches!(
            FileLock::acquire_at_fd(
                dir_fd.as_fd(),
                "held.lock",
                LockMode::Shared,
                Duration::from_millis(20)
            ),
            Err(LockError::TimedOut)
        ));
        drop(held);
        assert!(
            FileLock::acquire_at_fd(
                dir_fd.as_fd(),
                "held.lock",
                LockMode::Shared,
                Duration::from_millis(50)
            )
            .is_ok()
        );

        let target = dir.path().join("target.lock");
        File::create(&target).unwrap();
        std::os::unix::fs::symlink(&target, dir.path().join("linked.lock")).unwrap();
        assert!(matches!(
            FileLock::acquire_at_fd(
                dir_fd.as_fd(),
                "linked.lock",
                LockMode::Shared,
                Duration::from_millis(50)
            ),
            Err(LockError::Conflict(_))
        ));
    }

    #[cfg(unix)]
    #[test]
    fn acquire_at_fd_shared_unlinked_directory_uses_noop_fallback() {
        use std::os::fd::AsFd;
        let dir = tempfile::tempdir().unwrap();
        let fd = File::open(dir.path()).unwrap();
        std::fs::remove_dir(dir.path()).unwrap();
        let shared = FileLock::acquire_at_fd(
            fd.as_fd(),
            "lock",
            LockMode::Shared,
            Duration::from_millis(20),
        )
        .unwrap();
        assert!(shared.file.is_none());
    }

    #[test]
    fn shared_lock_creates_lock_in_writable_directory() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("missing.lock");
        let lock = FileLock::acquire_nofollow(
            dir.path(),
            &path,
            LockMode::Shared,
            Duration::from_millis(50),
        )
        .unwrap();
        assert!(lock.file.is_some());
        assert!(path.exists());
        assert!(matches!(
            FileLock::acquire_nofollow(
                dir.path(),
                &path,
                LockMode::Exclusive,
                Duration::from_millis(20)
            ),
            Err(LockError::TimedOut)
        ));
        drop(lock);
        assert!(
            FileLock::acquire_nofollow(
                dir.path(),
                &path,
                LockMode::Exclusive,
                Duration::from_millis(50)
            )
            .is_ok()
        );
    }

    #[cfg(unix)]
    #[test]
    fn nofollow_lock_accepts_alias_above_store_and_rejects_parent_components() {
        let dir = tempfile::tempdir().unwrap();
        let actual = dir.path().join("actual");
        let alias = dir.path().join("alias");
        let store = actual.join(".truffle");
        std::fs::create_dir_all(&store).unwrap();
        std::os::unix::fs::symlink(&actual, &alias).unwrap();

        let lock_path = alias.join(".truffle/index.lock");
        let lock = FileLock::acquire_nofollow(
            alias.join(".truffle"),
            &lock_path,
            LockMode::Exclusive,
            Duration::from_millis(50),
        )
        .unwrap();
        assert!(store.join("index.lock").is_file());
        drop(lock);

        let noncanonical = store.join("nested/../other.lock");
        assert!(matches!(
            FileLock::acquire_nofollow(
                &store,
                noncanonical,
                LockMode::Shared,
                Duration::from_millis(20)
            ),
            Err(LockError::Conflict(_))
        ));
        assert!(!store.join("other.lock").exists());
    }

    #[test]
    fn shared_lock_in_missing_nested_directory_is_noop_without_mkdir() {
        let dir = tempfile::tempdir().unwrap();
        let nested = dir.path().join("locks").join(".lock");
        let shared = FileLock::acquire_nofollow(
            dir.path(),
            &nested,
            LockMode::Shared,
            Duration::from_millis(50),
        )
        .unwrap();
        assert!(shared.file.is_none());
        assert!(!nested.parent().unwrap().exists());
        assert!(matches!(
            FileLock::acquire_nofollow(
                dir.path(),
                &nested,
                LockMode::Exclusive,
                Duration::from_millis(50)
            ),
            Err(LockError::Io(error)) if error.kind() == std::io::ErrorKind::NotFound
        ));
    }

    #[test]
    fn shared_lock_in_missing_store_root_is_noop_but_exclusive_errors() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join("not-created");
        let path = root.join("nested/store.lock");
        let shared =
            FileLock::acquire_nofollow(&root, &path, LockMode::Shared, Duration::from_millis(20))
                .unwrap();
        assert!(shared.file.is_none());
        assert!(!root.exists());
        assert!(matches!(
            FileLock::acquire_nofollow(
                &root,
                &path,
                LockMode::Exclusive,
                Duration::from_millis(20)
            ),
            Err(LockError::Io(error)) if error.kind() == std::io::ErrorKind::NotFound
        ));
        let outside = dir.path().join("outside.lock");
        assert!(matches!(
            FileLock::acquire_nofollow(
                &root,
                &outside,
                LockMode::Shared,
                Duration::from_millis(20)
            ),
            Err(LockError::Conflict(_))
        ));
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
        let existing_path = dir.path().join("existing.lock");
        File::create(&existing_path).unwrap();
        std::fs::set_permissions(&existing_path, std::fs::Permissions::from_mode(0o444)).unwrap();
        std::fs::set_permissions(dir.path(), std::fs::Permissions::from_mode(0o555)).unwrap();
        let existing = FileLock::acquire_nofollow(
            dir.path(),
            &existing_path,
            LockMode::Shared,
            Duration::from_millis(50),
        )
        .unwrap();
        assert!(
            existing.file.is_some(),
            "read-only lock should still hold a shared advisory lock"
        );
        drop(existing);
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
        std::fs::set_permissions(dir.path(), std::fs::Permissions::from_mode(0o700)).unwrap();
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
