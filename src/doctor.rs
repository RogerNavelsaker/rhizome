#[cfg(feature = "turso")]
use crate::{
    index::Source,
    lock::{FileLock, LockMode},
};
use std::path::{Path, PathBuf};
#[cfg(feature = "turso")]
use std::{fs, time::Duration};
use thiserror::Error;
#[cfg(feature = "turso")]
use turso::Builder;

#[derive(Debug, Error)]
pub enum DoctorError {
    #[error("I/O error: {0}")]
    Io(#[from] std::io::Error),
    #[cfg(feature = "turso")]
    #[error("database error: {0}")]
    Database(#[from] turso::Error),
    #[error("lock error: {0}")]
    Lock(#[from] crate::lock::LockError),
}
#[derive(Clone, Debug, Eq, PartialEq, serde::Serialize)]
pub struct DoctorReport {
    pub store_root_exists: bool,
    pub lock_writable: bool,
    pub index_fresh: bool,
    pub schema_version: Option<u32>,
}

/// Check store directory, lock creation, index timestamps, and stored schema version.
#[cfg(feature = "turso")]
pub async fn doctor(
    store_root: impl AsRef<Path>,
    lock_path: impl AsRef<Path>,
    index_path: impl AsRef<Path>,
    sources: &[Source],
    expected_schema: u32,
) -> Result<DoctorReport, DoctorError> {
    let root = store_root.as_ref();
    let root_exists = root.is_dir();
    let lock_writable = if root_exists {
        let lock = FileLock::acquire(lock_path, LockMode::Exclusive, Duration::from_millis(100))?;
        drop(lock);
        true
    } else {
        false
    };
    let index = index_path.as_ref();
    let mut index_fresh = index.exists();
    let mut schema_version = None;
    if index_fresh {
        let index_time = fs::metadata(index)?.modified()?;
        for source in sources {
            if fs::metadata(&source.path)?.modified()? > index_time {
                index_fresh = false;
            }
        }
        schema_version = read_schema_version(index).await.unwrap_or(None);
        index_fresh &= schema_version == Some(expected_schema);
    }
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
mod tests {
    use super::*;
    use crate::index::{SourceRecord, rebuild};
    use tempfile::tempdir;
    #[tokio::test]
    async fn corrupt_index_is_stale() {
        let dir = tempdir().unwrap();
        let index = dir.path().join("index.db");
        std::fs::write(&index, b"corrupt database").unwrap();
        let report = doctor(dir.path(), default_lock_path(dir.path()), index, &[], 1)
            .await
            .unwrap();
        assert!(!report.index_fresh);
        assert!(serde_json::to_string(&report).is_ok());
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
}
