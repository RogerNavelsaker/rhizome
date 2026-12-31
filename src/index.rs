use serde::{Deserialize, Serialize};
use std::{
    fs,
    path::{Path, PathBuf},
    time::UNIX_EPOCH,
};
use tempfile::NamedTempFile;
use turso::{Builder, Database};

use crate::{
    jsonl::StoreError,
    lock::{FileLock, LockMode},
};

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct SourceRecord {
    pub id: String,
    pub content: String,
}
#[derive(Clone, Debug)]
pub struct Source {
    pub path: PathBuf,
}
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct SourceState {
    pub path: String,
    pub hash: String,
    pub mtime_ns: u128,
}

#[derive(Debug)]
pub struct DbHandle {
    database: Database,
}
impl DbHandle {
    pub async fn open(path: impl AsRef<Path>) -> Result<Self, StoreError> {
        ensure_regular_index(path.as_ref())?;
        Ok(Self {
            database: Builder::new_local(path.as_ref().to_string_lossy().as_ref())
                .build()
                .await?,
        })
    }
    pub fn connect(&self) -> Result<turso::Connection, StoreError> {
        Ok(self.database.connect()?)
    }
    pub fn database(&self) -> &Database {
        &self.database
    }
}

fn ensure_regular_index(path: &Path) -> Result<(), StoreError> {
    match fs::symlink_metadata(path) {
        Ok(metadata) if metadata.file_type().is_symlink() || !metadata.file_type().is_file() => {
            Err(StoreError::Conflict)
        }
        Ok(_) => Ok(()),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(error) => Err(error.into()),
    }
}

pub fn source_state(path: impl AsRef<Path>) -> Result<SourceState, StoreError> {
    let p = path.as_ref();
    let bytes = match fs::read(p) {
        Ok(bytes) => bytes,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            return Ok(SourceState {
                path: p.to_string_lossy().into_owned(),
                hash: "absent".into(),
                mtime_ns: 0,
            });
        }
        Err(error) => return Err(error.into()),
    };
    source_state_from_bytes(p, &bytes)
}

fn source_state_from_bytes(path: &Path, bytes: &[u8]) -> Result<SourceState, StoreError> {
    let meta = fs::metadata(path)?;
    let mtime_ns = meta
        .modified()?
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_nanos();
    Ok(SourceState {
        path: path.to_string_lossy().into_owned(),
        hash: blake3::hash(bytes).to_hex().to_string(),
        mtime_ns,
    })
}

pub async fn rebuild(
    db_path: impl AsRef<Path>,
    sources: &[Source],
) -> Result<Database, StoreError> {
    rebuild_with_schema_version(db_path, sources, 1).await
}
pub async fn rebuild_with_schema_version(
    db_path: impl AsRef<Path>,
    sources: &[Source],
    schema_version: u32,
) -> Result<Database, StoreError> {
    let path = db_path.as_ref();
    ensure_regular_index(path)?;
    ensure_parent_dir(path)?;
    let _lock = index_lock(path)?;
    rebuild_locked(path, sources, schema_version, true, |_| {
        Box::pin(async { Ok(()) })
    })
    .await
}

type BuildFuture<'a> =
    std::pin::Pin<Box<dyn std::future::Future<Output = Result<(), StoreError>> + 'a>>;

async fn rebuild_locked<F>(
    path: &Path,
    sources: &[Source],
    schema_version: u32,
    load_records: bool,
    build: F,
) -> Result<Database, StoreError>
where
    F: for<'a> FnOnce(&'a turso::Connection) -> BuildFuture<'a>,
{
    let parent = ensure_parent_dir(path)?;
    let temp_file = NamedTempFile::new_in(parent)?;
    let temp_path = temp_file.into_temp_path();
    let _sidecars = TempSidecars(temp_path.to_path_buf());
    let db = Builder::new_local(temp_path.to_string_lossy().as_ref())
        .build()
        .await?;
    let mut conn = db.connect()?;
    conn.pragma_update("journal_mode", "'delete'").await?;
    let tx = conn.transaction().await?;
    tx.prepare(
        "CREATE TABLE records (id TEXT PRIMARY KEY, content TEXT NOT NULL, source TEXT NOT NULL)",
    )
    .await?
    .execute(())
    .await?;
    tx.prepare("CREATE TABLE source_state (path TEXT PRIMARY KEY, hash TEXT NOT NULL, mtime_ns TEXT NOT NULL, schema_version INTEGER NOT NULL)").await?.execute(()).await?;
    let mut insert_record = tx
        .prepare("INSERT OR REPLACE INTO records (id,content,source) VALUES (?1,?2,?3)")
        .await?;
    let mut insert_state = tx.prepare("INSERT OR REPLACE INTO source_state (path,hash,mtime_ns,schema_version) VALUES (?1,?2,?3,?4)").await?;
    for src in sources {
        let bytes = match fs::read(&src.path) {
            Ok(bytes) => Some(bytes),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => None,
            Err(error) => return Err(error.into()),
        };
        let state = match &bytes {
            Some(bytes) => source_state_from_bytes(&src.path, bytes)?,
            None => SourceState {
                path: src.path.to_string_lossy().into_owned(),
                hash: "absent".into(),
                mtime_ns: 0,
            },
        };
        if load_records && let Some(bytes) = bytes {
            let mut reader = crate::jsonl::JsonlReader::new(std::io::BufReader::new(
                std::io::Cursor::new(&bytes),
            ));
            while let Some(record) = reader.read_next::<SourceRecord>()? {
                insert_record
                    .execute((
                        record.id.as_str(),
                        record.content.as_str(),
                        state.path.as_str(),
                    ))
                    .await?;
            }
        }
        insert_state
            .execute((
                state.path.as_str(),
                state.hash.as_str(),
                state.mtime_ns.to_string().as_str(),
                i64::from(schema_version),
            ))
            .await?;
    }
    tx.commit().await?;
    build(&conn).await?;
    let mut checkpoint = conn.query("PRAGMA wal_checkpoint(TRUNCATE)", ()).await?;
    while checkpoint.next().await?.is_some() {}
    drop(insert_record);
    drop(insert_state);
    drop(conn);
    drop(db);
    remove_sidecars(path);
    temp_path
        .persist(path)
        .map_err(|error| StoreError::Io(error.error))?;
    Ok(DbHandle::open(path).await?.database)
}

fn remove_sidecars(path: &Path) {
    for suffix in ["-wal", "-shm"] {
        let mut sidecar = path.as_os_str().to_os_string();
        sidecar.push(suffix);
        let _ = fs::remove_file(sidecar);
    }
}

struct TempSidecars(PathBuf);
impl Drop for TempSidecars {
    fn drop(&mut self) {
        remove_sidecars(&self.0);
    }
}

/// Rebuild atomically when sources or schema change, with additional custom tables.
/// The callback runs against the temporary database before it replaces the old index.
pub async fn rebuild_if_changed_with<F>(
    db_path: impl AsRef<Path>,
    sources: &[Source],
    schema_version: u32,
    build: F,
) -> Result<(Database, bool), StoreError>
where
    F: for<'a> FnOnce(&'a turso::Connection) -> BuildFuture<'a>,
{
    let path = db_path.as_ref();
    ensure_regular_index(path)?;
    ensure_parent_dir(path)?;
    let _lock = index_lock(path)?;
    if path.exists()
        && sources_unchanged(path, sources, schema_version)
            .await
            .unwrap_or(false)
    {
        return Ok((DbHandle::open(path).await?.database, false));
    }
    Ok((
        rebuild_locked(path, sources, schema_version, false, build).await?,
        true,
    ))
}

pub async fn rebuild_if_changed(
    db_path: impl AsRef<Path>,
    sources: &[Source],
) -> Result<(Database, bool), StoreError> {
    rebuild_if_changed_with_schema_version(db_path, sources, 1).await
}
pub async fn rebuild_if_changed_with_schema_version(
    db_path: impl AsRef<Path>,
    sources: &[Source],
    schema_version: u32,
) -> Result<(Database, bool), StoreError> {
    let path = db_path.as_ref();
    ensure_regular_index(path)?;
    ensure_parent_dir(path)?;
    let _lock = index_lock(path)?;
    if path.exists()
        && sources_unchanged(path, sources, schema_version)
            .await
            .unwrap_or(false)
    {
        return Ok((DbHandle::open(path).await?.database, false));
    }
    Ok((
        rebuild_locked(path, sources, schema_version, true, |_| {
            Box::pin(async { Ok(()) })
        })
        .await?,
        true,
    ))
}
fn ensure_parent_dir(path: &Path) -> Result<&Path, StoreError> {
    let parent = path
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."));
    fs::create_dir_all(parent)?;
    Ok(parent)
}

fn index_lock(path: &Path) -> Result<FileLock, StoreError> {
    let mut lock_path = path.as_os_str().to_os_string();
    lock_path.push(".lock");
    let root = path
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."));
    Ok(FileLock::acquire_nofollow(
        root,
        PathBuf::from(lock_path),
        LockMode::Exclusive,
        std::time::Duration::from_secs(30),
    )?)
}
pub(crate) async fn sources_unchanged(
    path: &Path,
    sources: &[Source],
    schema_version: u32,
) -> Result<bool, StoreError> {
    let db = DbHandle::open(path).await?;
    let conn = db.connect()?;
    let mut rows = conn
        .query("SELECT path, hash, schema_version FROM source_state", ())
        .await?;
    let mut stored = std::collections::HashMap::new();
    while let Some(row) = rows.next().await? {
        stored.insert(
            row.get::<String>(0)?,
            (row.get::<String>(1)?, row.get::<i64>(2)?),
        );
    }
    if stored.len() != sources.len() {
        return Ok(false);
    }
    for source in sources {
        let state = source_state(&source.path)?;
        if stored.get(&state.path) != Some(&(state.hash, i64::from(schema_version))) {
            return Ok(false);
        }
    }
    Ok(true)
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::tempdir;
    #[test]
    fn source_state_uses_blake3() {
        let dir = tempdir().unwrap();
        let path = dir.path().join("source");
        fs::write(&path, b"abc").unwrap();
        assert_eq!(
            source_state(path).unwrap().hash,
            blake3::hash(b"abc").to_hex().to_string()
        );
    }
    #[test]
    fn missing_source_has_absent_state() {
        let dir = tempdir().unwrap();
        let path = dir.path().join("optional.jsonl");
        let state = source_state(&path).unwrap();
        assert_eq!(state.hash, "absent");
        assert_eq!(state.mtime_ns, 0);
        assert_eq!(state.path, path.to_string_lossy());
    }
    #[tokio::test]
    async fn custom_tables_and_sidecars() {
        let dir = tempdir().unwrap();
        let db = dir.path().join("index.db");
        let (database, rebuilt) = rebuild_if_changed_with(&db, &[], 1, |conn| {
            Box::pin(async move {
                conn.execute("CREATE TABLE custom (name TEXT)", ()).await?;
                Ok(())
            })
        })
        .await
        .unwrap();
        assert!(rebuilt);
        database
            .connect()
            .unwrap()
            .query("SELECT * FROM custom", ())
            .await
            .unwrap();
        assert!(!std::fs::read_dir(dir.path()).unwrap().any(|entry| {
            let name = entry.unwrap().file_name().to_string_lossy().into_owned();
            name.starts_with(".tmp") && (name.ends_with("-wal") || name.ends_with("-shm"))
        }));
    }
    #[tokio::test]
    async fn rebuilds_and_detects_changes() {
        let dir = tempdir().unwrap();
        let source = dir.path().join("source.jsonl");
        let db = dir.path().join("index.db");
        let sources = [Source {
            path: source.clone(),
        }];
        crate::jsonl::atomic_write_jsonl(
            &source,
            &[SourceRecord {
                id: "a".into(),
                content: "hello".into(),
            }],
        )
        .unwrap();
        let (_, rebuilt) = rebuild_if_changed(&db, &sources).await.unwrap();
        assert!(rebuilt);
        let (_, rebuilt) = rebuild_if_changed(&db, &sources).await.unwrap();
        assert!(!rebuilt);
        crate::jsonl::atomic_write_jsonl(
            &source,
            &[SourceRecord {
                id: "a".into(),
                content: "changed".into(),
            }],
        )
        .unwrap();
        let (database, rebuilt) = rebuild_if_changed(&db, &sources).await.unwrap();
        assert!(rebuilt);
        let conn = database.connect().unwrap();
        let mut rows = conn
            .query("SELECT content FROM records WHERE id=?1", ("a",))
            .await
            .unwrap();
        assert_eq!(
            rows.next()
                .await
                .unwrap()
                .unwrap()
                .get::<String>(0)
                .unwrap(),
            "changed"
        );
    }
    #[tokio::test]
    async fn schema_version_mismatch_rebuilds() {
        let dir = tempdir().unwrap();
        let source = dir.path().join("source.jsonl");
        let db = dir.path().join("index.db");
        crate::jsonl::atomic_write_jsonl(
            &source,
            &[SourceRecord {
                id: "a".into(),
                content: "v1".into(),
            }],
        )
        .unwrap();
        let sources = [Source { path: source }];
        assert!(
            rebuild_if_changed_with_schema_version(&db, &sources, 1)
                .await
                .unwrap()
                .1
        );
        assert!(
            rebuild_if_changed_with_schema_version(&db, &sources, 2)
                .await
                .unwrap()
                .1
        );
    }

    #[tokio::test]
    async fn missing_source_transitions_rebuild() {
        let dir = tempdir().unwrap();
        let source = dir.path().join("optional.jsonl");
        let db = dir.path().join("index.db");
        let sources = [Source {
            path: source.clone(),
        }];
        assert!(rebuild_if_changed(&db, &sources).await.unwrap().1);
        assert!(!rebuild_if_changed(&db, &sources).await.unwrap().1);
        crate::jsonl::atomic_write_jsonl(
            &source,
            &[SourceRecord {
                id: "x".into(),
                content: "present".into(),
            }],
        )
        .unwrap();
        assert!(rebuild_if_changed(&db, &sources).await.unwrap().1);
        std::fs::remove_file(&source).unwrap();
        assert!(rebuild_if_changed(&db, &sources).await.unwrap().1);
    }

    #[tokio::test]
    async fn corrupt_database_bytes_are_rebuilt_and_records_restored() {
        let dir = tempdir().unwrap();
        let source = dir.path().join("source.jsonl");
        let db = dir.path().join("index.db");
        crate::jsonl::atomic_write_jsonl(
            &source,
            &[SourceRecord {
                id: "stable".into(),
                content: "rebuilt".into(),
            }],
        )
        .unwrap();
        let sources = [Source { path: source }];
        rebuild_if_changed_with_schema_version(&db, &sources, 4)
            .await
            .unwrap();
        fs::write(&db, b"corrupt database bytes").unwrap();
        let (database, rebuilt) = rebuild_if_changed_with_schema_version(&db, &sources, 4)
            .await
            .unwrap();
        assert!(rebuilt);
        let conn = database.connect().unwrap();
        let mut rows = conn
            .query("SELECT content FROM records WHERE id=?1", ("stable",))
            .await
            .unwrap();
        assert_eq!(
            rows.next()
                .await
                .unwrap()
                .unwrap()
                .get::<String>(0)
                .unwrap(),
            "rebuilt"
        );
        assert!(
            rebuild_if_changed_with_schema_version(&db, &sources, 5)
                .await
                .unwrap()
                .1
        );
    }

    #[tokio::test]
    async fn stale_wal_sidecar_does_not_corrupt_rebuilt_db() {
        let dir = tempdir().unwrap();
        let src = dir.path().join("source.jsonl");
        let db = dir.path().join("index.db");
        crate::jsonl::atomic_write_jsonl(
            &src,
            &[SourceRecord {
                id: "1".into(),
                content: "fresh".into(),
            }],
        )
        .unwrap();
        // Create stale WAL/SHM sidecar files with garbage bytes before rebuild.
        let mut wal_path = db.as_os_str().to_os_string();
        wal_path.push("-wal");
        let mut shm_path = db.as_os_str().to_os_string();
        shm_path.push("-shm");
        fs::write(&wal_path, b"corrupt wal sidecar bytes").unwrap();
        fs::write(&shm_path, b"corrupt shm sidecar bytes").unwrap();

        let (database, rebuilt) =
            rebuild_if_changed_with_schema_version(&db, &[Source { path: src }], 1)
                .await
                .unwrap();
        assert!(rebuilt);
        assert!(!Path::new(&wal_path).exists());
        assert!(!Path::new(&shm_path).exists());

        let conn = database.connect().unwrap();
        let mut rows = conn
            .query("SELECT content FROM records WHERE id=?1", ("1",))
            .await
            .unwrap();
        assert_eq!(
            rows.next()
                .await
                .unwrap()
                .unwrap()
                .get::<String>(0)
                .unwrap(),
            "fresh"
        );
    }

    #[tokio::test]
    async fn rebuild_creates_missing_parent_dirs_and_normalizes_bare_filename() {
        assert_eq!(
            ensure_parent_dir(Path::new("index.db")).unwrap(),
            Path::new(".")
        );

        let dir = tempdir().unwrap();
        let src = dir.path().join("source.jsonl");
        crate::jsonl::atomic_write_jsonl(
            &src,
            &[SourceRecord {
                id: "1".into(),
                content: "nested".into(),
            }],
        )
        .unwrap();

        let nested_db = dir.path().join("nested/dir/index.db");
        let database = rebuild(&nested_db, &[Source { path: src }]).await.unwrap();
        assert!(nested_db.exists());
        let conn = database.connect().unwrap();
        let mut rows = conn
            .query("SELECT content FROM records WHERE id=?1", ("1",))
            .await
            .unwrap();
        assert_eq!(
            rows.next()
                .await
                .unwrap()
                .unwrap()
                .get::<String>(0)
                .unwrap(),
            "nested"
        );
    }
}
