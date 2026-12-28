use fs2::FileExt;
use std::{
    fs::{File, OpenOptions},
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
    Timeout,
}

#[derive(Debug)]
pub struct FileLock {
    file: File,
}

impl FileLock {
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
                LockMode::Shared => FileExt::try_lock_shared(&file),
                LockMode::Exclusive => FileExt::try_lock_exclusive(&file),
            };
            match result {
                Ok(()) => return Ok(Self { file }),
                Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => {
                    if Instant::now() >= deadline {
                        return Err(LockError::Timeout);
                    }
                    thread::sleep(
                        Duration::from_millis(10)
                            .min(deadline.saturating_duration_since(Instant::now())),
                    );
                }
                Err(error) => return Err(LockError::Io(error)),
            }
        }
    }
}

impl Drop for FileLock {
    fn drop(&mut self) {
        let _ = FileExt::unlock(&self.file);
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
            Err(LockError::Timeout)
        ));
        drop(held);
        assert!(
            FileLock::acquire(path.path(), LockMode::Exclusive, Duration::from_secs(1)).is_ok()
        );
    }
}
