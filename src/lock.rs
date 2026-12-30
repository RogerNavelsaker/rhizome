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
}

pub const DEFAULT_LOCK_TIMEOUT: Duration = Duration::from_secs(5);

#[derive(Debug)]
pub struct FileLock {
    file: File,
}

impl FileLock {
    pub fn for_store(
        root: &Path,
        name: &str,
        mode: LockMode,
        timeout: Duration,
    ) -> Result<Self, LockError> {
        Self::acquire(root.join(format!("{name}.lock")), mode, timeout)
    }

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
        let deadline = Instant::now() + timeout;
        loop {
            let result = match mode {
                LockMode::Shared => file.try_lock_shared(),
                LockMode::Exclusive => file.try_lock(),
            };
            match result {
                Ok(()) => return Ok(Self { file }),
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

impl Drop for FileLock {
    fn drop(&mut self) {
        let _ = self.file.unlock();
    }
}

#[cfg(test)]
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
