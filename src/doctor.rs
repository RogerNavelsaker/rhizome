use crate::lock::{FileLock, LockMode};
use std::path::{Path, PathBuf};
use std::time::Duration;
use thiserror::Error;
#[cfg(feature = "turso")]
use turso::Builder;

#[derive(Debug, Error)]
#[non_exhaustive]
pub enum DoctorError {
    #[error("I/O error: {0}")]
    Io(#[from] std::io::Error),
    #[cfg(feature = "turso")]
    #[error("database error: {0}")]
    Database(#[from] turso::Error),
    #[error("lock error: {0}")]
    Lock(crate::lock::LockError),
    #[error("{0}")]
    Conflict(String),
}

impl DoctorError {
    pub fn error_code(&self) -> crate::output::ErrorCode {
        match self {
            Self::Conflict(_) => crate::output::ErrorCode::Conflict,
            Self::Lock(error) => crate::lock::lock_error_code(error),
            _ => crate::output::ErrorCode::General,
        }
    }
}

impl From<crate::lock::LockError> for DoctorError {
    fn from(error: crate::lock::LockError) -> Self {
        match error {
            crate::lock::LockError::Conflict(message) => Self::Conflict(message),
            other => Self::Lock(other),
        }
    }
}
#[derive(Clone, Debug, Eq, PartialEq, serde::Serialize)]
pub struct DoctorReport {
    pub store_root_exists: bool,
    pub lock_writable: bool,
    pub index_fresh: bool,
    pub schema_version: Option<u32>,
}

#[derive(Clone, Debug)]
pub struct Source {
    pub path: PathBuf,
}

/// Check store directory, lock creation, index timestamps, and stored schema version.
pub async fn doctor(
    store_root: impl AsRef<Path>,
    lock_path: impl AsRef<Path>,
    index_path: impl AsRef<Path>,
    sources: &[Source],
    expected_schema: u32,
) -> Result<DoctorReport, DoctorError> {
    let root = store_root.as_ref();
    let root_exists = match std::fs::symlink_metadata(root) {
        Ok(metadata) if metadata.file_type().is_symlink() || !metadata.file_type().is_dir() => {
            return Err(DoctorError::Conflict(
                "store root is a symlink or not a directory".into(),
            ));
        }
        Ok(_) => true,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => false,
        Err(error) => return Err(error.into()),
    };
    let lock_writable = if root_exists {
        match FileLock::acquire_nofollow(
            root,
            lock_path,
            LockMode::Exclusive,
            Duration::from_millis(100),
        ) {
            Ok(lock) => {
                drop(lock);
                true
            }
            Err(crate::lock::LockError::TimedOut) => false,
            Err(crate::lock::LockError::Io(error))
                if matches!(
                    error.kind(),
                    std::io::ErrorKind::NotFound
                        | std::io::ErrorKind::PermissionDenied
                        | std::io::ErrorKind::ReadOnlyFilesystem
                ) =>
            {
                false
            }
            Err(error) => return Err(error.into()),
        }
    } else {
        false
    };
    #[cfg(feature = "turso")]
    let mut index_fresh = false;
    #[cfg(feature = "turso")]
    let mut schema_version = None;
    #[cfg(not(feature = "turso"))]
    let (index_fresh, schema_version) = (false, None);
    #[cfg(feature = "turso")]
    {
        let index = index_path.as_ref();
        if let Some(parent) = index.parent() {
            if let Ok(metadata) = std::fs::symlink_metadata(parent) {
                if metadata.file_type().is_symlink() || !metadata.file_type().is_dir() {
                    return Err(DoctorError::Conflict(
                        "index parent is a symlink or not a directory".into(),
                    ));
                }
            }
        }
        if let Ok(metadata) = std::fs::symlink_metadata(index) {
            if metadata.file_type().is_symlink() || !metadata.file_type().is_file() {
                return Err(DoctorError::Conflict(
                    "index path is a symlink or not a regular file".into(),
                ));
            }
        }
        if index.exists() {
            match read_schema_version(index).await {
                Ok(version) => schema_version = version,
                Err(error)
                    if !lock_writable
                        && matches!(error, turso::Error::IoError(kind, _) if matches!(kind, std::io::ErrorKind::PermissionDenied | std::io::ErrorKind::ReadOnlyFilesystem)) =>
                    {}
                Err(error) => return Err(error.into()),
            }
            match crate::index::sources_unchanged(index, sources, expected_schema).await {
                Ok(fresh) => index_fresh = fresh,
                Err(crate::jsonl::StoreError::Database(turso::Error::IoError(kind, _)))
                    if !lock_writable
                        && matches!(
                            kind,
                            std::io::ErrorKind::PermissionDenied
                                | std::io::ErrorKind::ReadOnlyFilesystem
                        ) => {}
                Err(crate::jsonl::StoreError::Database(error)) => return Err(error.into()),
                Err(crate::jsonl::StoreError::Io(error)) => return Err(error.into()),
                Err(crate::jsonl::StoreError::Lock(error)) => return Err(error.into()),
                Err(crate::jsonl::StoreError::Json(message)) => {
                    return Err(DoctorError::Conflict(message));
                }
                Err(crate::jsonl::StoreError::Conflict(message)) => {
                    return Err(DoctorError::Conflict(message));
                }
            }
        }
    }
    #[cfg(not(feature = "turso"))]
    let _ = (index_path, sources, expected_schema);
    Ok(DoctorReport {
        store_root_exists: root_exists,
        lock_writable,
        index_fresh,
        schema_version,
    })
}

#[cfg(feature = "turso")]
async fn read_schema_version(index: &Path) -> Result<Option<u32>, turso::Error> {
    let db = Builder::new_local(index.to_string_lossy().as_ref())
        .build()
        .await?;
    let conn = db.connect()?;
    let mut rows = conn
        .query("SELECT schema_version FROM source_state LIMIT 1", ())
        .await?;
    Ok(match rows.next().await? {
        Some(row) => u32::try_from(row.get::<i64>(0)?).ok(),
        None => None,
    })
}

pub fn default_lock_path(store_root: impl AsRef<Path>) -> PathBuf {
    store_root.as_ref().join(".rhizome.lock")
}

#[cfg(all(test, feature = "turso"))]
#[allow(deprecated)]
mod tests {
    use super::*;
    use crate::index::{SourceRecord, rebuild};
    use tempfile::tempdir;
    #[tokio::test]
    async fn corrupt_index_error_is_surfaced() {
        let dir = tempdir().unwrap();
        let index = dir.path().join("index.db");
        std::fs::write(&index, b"corrupt database").unwrap();
        assert!(matches!(
            doctor(dir.path(), default_lock_path(dir.path()), index, &[], 1).await,
            Err(DoctorError::Database(_))
        ));
    }
    #[tokio::test]
    async fn doctor_rejects_symlinked_index_and_lock() {
        let dir = tempdir().unwrap();
        let target = dir.path().join("target");
        std::fs::write(&target, b"not an index").unwrap();
        let index = dir.path().join("index.db");
        std::os::unix::fs::symlink(&target, &index).unwrap();
        assert!(matches!(
            doctor(dir.path(), default_lock_path(dir.path()), &index, &[], 1).await,
            Err(DoctorError::Conflict(_))
        ));
        std::fs::remove_file(index).unwrap();
        let lock = default_lock_path(dir.path());
        std::fs::remove_file(&lock).unwrap();
        std::os::unix::fs::symlink(&target, &lock).unwrap();
        assert!(matches!(
            doctor(dir.path(), &lock, dir.path().join("index.db"), &[], 1).await,
            Err(DoctorError::Conflict(_))
        ));
    }
    #[tokio::test]
    async fn checks_store_lock_and_schema() {
        let dir = tempdir().unwrap();
        let source = dir.path().join("source.jsonl");
        let index = dir.path().join("index.db");
        crate::jsonl::atomic_write_jsonl(
            &source,
            &[SourceRecord {
                id: "x".into(),
                content: "y".into(),
            }],
        )
        .unwrap();
        rebuild(
            &index,
            &[Source {
                path: source.clone(),
            }],
        )
        .await
        .unwrap();
        let report = doctor(
            dir.path(),
            default_lock_path(dir.path()),
            &index,
            &[Source { path: source }],
            1,
        )
        .await
        .unwrap();
        assert!(report.store_root_exists && report.lock_writable && report.index_fresh);
        assert_eq!(report.schema_version, Some(1));
    }

    #[tokio::test]
    async fn locked_out_reports_lock_not_writable() {
        let dir = tempdir().unwrap();
        let lock_path = default_lock_path(dir.path());
        let _held =
            FileLock::acquire(&lock_path, LockMode::Exclusive, Duration::from_secs(1)).unwrap();
        let report = doctor(dir.path(), &lock_path, dir.path().join("index.db"), &[], 1)
            .await
            .unwrap();
        assert!(report.store_root_exists);
        assert!(!report.lock_writable);
    }

    #[tokio::test]
    async fn missing_source_reports_stale_index() {
        let dir = tempdir().unwrap();
        let source = dir.path().join("source.jsonl");
        let index = dir.path().join("index.db");
        crate::jsonl::atomic_write_jsonl(
            &source,
            &[SourceRecord {
                id: "x".into(),
                content: "y".into(),
            }],
        )
        .unwrap();
        rebuild(
            &index,
            &[Source {
                path: source.clone(),
            }],
        )
        .await
        .unwrap();
        std::fs::remove_file(&source).unwrap();
        let report = doctor(
            dir.path(),
            default_lock_path(dir.path()),
            &index,
            &[Source { path: source }],
            1,
        )
        .await
        .unwrap();
        assert!(!report.index_fresh);
    }

    #[tokio::test]
    async fn modified_source_reports_stale_index() {
        let dir = tempdir().unwrap();
        let source = dir.path().join("source.jsonl");
        let index = dir.path().join("index.db");
        crate::jsonl::atomic_write_jsonl(
            &source,
            &[SourceRecord {
                id: "x".into(),
                content: "y".into(),
            }],
        )
        .unwrap();
        rebuild(
            &index,
            &[Source {
                path: source.clone(),
            }],
        )
        .await
        .unwrap();
        crate::jsonl::atomic_write_jsonl(
            &source,
            &[SourceRecord {
                id: "x".into(),
                content: "changed".into(),
            }],
        )
        .unwrap();
        let report = doctor(
            dir.path(),
            default_lock_path(dir.path()),
            &index,
            &[Source { path: source }],
            1,
        )
        .await
        .unwrap();
        assert!(!report.index_fresh);
    }
}

#[cfg(all(test, not(feature = "turso")))]
mod no_turso_tests {
    use super::*;

    #[test]
    fn doctor_is_available_without_turso_and_reports_unknown_index() {
        let dir = tempfile::tempdir().unwrap();
        let future = doctor(
            dir.path(),
            dir.path().join("doctor.lock"),
            dir.path().join("index.db"),
            &[],
            1,
        );
        let waker = std::task::Waker::noop();
        let mut context = std::task::Context::from_waker(waker);
        let mut future = Box::pin(future);
        let report = match std::future::Future::poll(future.as_mut(), &mut context) {
            std::task::Poll::Ready(result) => result.unwrap(),
            std::task::Poll::Pending => panic!("no-turso doctor should not suspend"),
        };
        assert!(report.store_root_exists);
        assert!(report.lock_writable);
        assert!(!report.index_fresh);
        assert_eq!(report.schema_version, None);
    }
}
