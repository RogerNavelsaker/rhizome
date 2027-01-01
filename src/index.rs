use serde::{Deserialize, Serialize};
use std::{
    fs,
    path::{Path, PathBuf},
    time::UNIX_EPOCH,
};
use tempfile::NamedTempFile;
use turso::{Builder, Database};

pub use crate::doctor::Source;
use crate::{
    jsonl::StoreError,
    lock::{FileLock, LockMode},
};

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct IndexStatus {
    pub schema_version: Option<u32>,
    pub fresh: bool,
    pub timed_out: bool,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct SourceRecord {
    pub id: String,
    pub content: String,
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
        check_db_path(path.as_ref())?;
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

fn check_db_path(path: &Path) -> Result<(), StoreError> {
    let parent = path
        .parent()
        .filter(|parent| !parent.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."));
    let absolute_parent = if parent.is_absolute() {
        parent.to_path_buf()
    } else {
        std::env::current_dir()?.join(parent)
    };

    // Store paths are rooted at one of these suite markers. Canonicalize only
    // the repository-side prefix so legitimate OS aliases such as macOS /tmp
    // are accepted, then inspect the store root and every relative directory
    // without following links.
    const STORE_MARKERS: &[&str] = &[
        ".seeds",
        ".mulch",
        ".canopy",
        ".scion",
        ".espalier",
        ".truffle",
        ".mycelium",
    ];
    let components: Vec<_> = absolute_parent.components().collect();
    let marker_index = components.iter().position(|component| {
        component
            .as_os_str()
            .to_str()
            .is_some_and(|name| STORE_MARKERS.contains(&name))
    });
    let current = if let Some(index) = marker_index {
        let mut prefix: PathBuf = components[..index].iter().collect();
        let mut missing_prefix = Vec::new();
        let mut canonical_prefix = loop {
            match fs::canonicalize(&prefix) {
                Ok(canonical) => break canonical,
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                    let Some(name) = prefix.file_name().map(std::ffi::OsStr::to_os_string) else {
                        return Err(error.into());
                    };
                    missing_prefix.push(name);
                    prefix = prefix
                        .parent()
                        .ok_or_else(|| StoreError::Io(error))?
                        .to_path_buf();
                }
                Err(error) => return Err(error.into()),
            }
        };
        missing_prefix.reverse();
        let mut components_to_check = missing_prefix;
        for component in &components[index..] {
            match component {
                std::path::Component::Normal(name) => {
                    components_to_check.push(name.to_os_string());
                }
                std::path::Component::CurDir => {}
                std::path::Component::ParentDir => {
                    return Err(StoreError::Conflict(
                        "index path contains a parent component inside the store".into(),
                    ));
                }
                _ => {
                    return Err(StoreError::Conflict(
                        "index path contains an invalid component inside the store".into(),
                    ));
                }
            }
        }
        for name in components_to_check {
            canonical_prefix.push(name);
            match fs::symlink_metadata(&canonical_prefix) {
                Ok(metadata)
                    if metadata.file_type().is_symlink() || !metadata.file_type().is_dir() =>
                {
                    return Err(StoreError::Conflict(
                        "index parent is a symlink or not a directory".into(),
                    ));
                }
                Ok(_) => {}
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => break,
                Err(error) => return Err(error.into()),
            }
        }
        canonical_prefix
    } else {
        // For a caller-provided directory without a suite marker, its direct
        // parent is the store root. This also handles bare filenames.
        absolute_parent.clone()
    };
    if marker_index.is_none() {
        match fs::symlink_metadata(&current) {
            Ok(metadata) if metadata.file_type().is_symlink() || !metadata.file_type().is_dir() => {
                return Err(StoreError::Conflict(
                    "index parent is a symlink or not a directory".into(),
                ));
            }
            Ok(_) => {}
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
            Err(error) => return Err(error.into()),
        }
    }
    match fs::symlink_metadata(path) {
        Ok(metadata) if metadata.file_type().is_symlink() || !metadata.file_type().is_file() => {
            Err(StoreError::Conflict(
                "index path is a symlink or not a regular file".into(),
            ))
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
    check_db_path(path)?;
    ensure_parent_dir(path)?;
    let _lock = index_lock(
        path,
        LockMode::Exclusive,
        std::time::Duration::from_secs(30),
    )?;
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
    check_db_path(path)?;
    ensure_parent_dir(path)?;
    let _lock = index_lock(
        path,
        LockMode::Exclusive,
        std::time::Duration::from_secs(30),
    )?;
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
    check_db_path(path)?;
    ensure_parent_dir(path)?;
    let _lock = index_lock(
        path,
        LockMode::Exclusive,
        std::time::Duration::from_secs(30),
    )?;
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

fn index_lock(
    path: &Path,
    mode: LockMode,
    timeout: std::time::Duration,
) -> Result<FileLock, StoreError> {
    let mut lock_path = path.as_os_str().to_os_string();
    lock_path.push(".lock");
    let root = path
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."));
    Ok(FileLock::acquire_nofollow(
        root,
        PathBuf::from(lock_path),
        mode,
        timeout,
    )?)
}

/// Checks index freshness while holding a shared index lock for the status read.
/// A missing index returns stale without creating its parent or a lock file.
pub async fn index_status_with_timeout(
    db_path: &Path,
    sources: &[Source],
    expected_schema: u32,
    timeout: std::time::Duration,
) -> Result<IndexStatus, StoreError> {
    check_db_path(db_path)?;
    if !db_path.exists() {
        return Ok(IndexStatus {
            schema_version: None,
            fresh: false,
            timed_out: false,
        });
    }
    let _lock = match index_lock(db_path, LockMode::Shared, timeout) {
        Ok(lock) => lock,
        Err(StoreError::Lock(crate::lock::LockError::TimedOut)) => {
            return Ok(IndexStatus {
                schema_version: None,
                fresh: false,
                timed_out: true,
            });
        }
        Err(error) => return Err(error),
    };
    let db = DbHandle::open(db_path).await?;
    let conn = db.connect()?;
    let schema_version = read_schema_version(&conn).await?;
    let fresh = sources_unchanged_conn(&conn, sources, expected_schema).await?;
    drop(conn);
    drop(db);
    drop(_lock);
    Ok(IndexStatus {
        schema_version,
        fresh,
        timed_out: false,
    })
}

async fn read_schema_version(conn: &turso::Connection) -> Result<Option<u32>, StoreError> {
    let mut rows = conn
        .query("SELECT schema_version FROM source_state LIMIT 1", ())
        .await?;
    Ok(match rows.next().await? {
        Some(row) => u32::try_from(row.get::<i64>(0)?).ok(),
        None => None,
    })
}
pub(crate) async fn sources_unchanged(
    path: &Path,
    sources: &[Source],
    schema_version: u32,
) -> Result<bool, StoreError> {
    let db = DbHandle::open(path).await?;
    let conn = db.connect()?;
    sources_unchanged_conn(&conn, sources, schema_version).await
}

async fn sources_unchanged_conn(
    conn: &turso::Connection,
    sources: &[Source],
    schema_version: u32,
) -> Result<bool, StoreError> {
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

    #[cfg(unix)]
    #[test]
    fn db_path_rejects_symlinked_nested_store_directory_even_before_nested_marker() {
        let dir = tempdir().unwrap();
        let store = dir.path().join(".truffle");
        let real = dir.path().join("real");
        fs::create_dir(&store).unwrap();
        fs::create_dir(&real).unwrap();
        std::os::unix::fs::symlink(&real, store.join("nested")).unwrap();
        let db_path = store.join("nested/.truffle/deeper/index.db");
        assert!(matches!(
            check_db_path(&db_path),
            Err(StoreError::Conflict(_))
        ));
        assert!(!db_path.exists());
    }

    #[test]
    fn db_path_accepts_bare_and_missing_trailing_directories_without_writes() {
        check_db_path(Path::new("index.db")).unwrap();
        let dir = tempdir().unwrap();
        let db_path = dir.path().join(".truffle/missing/nested/index.db");
        check_db_path(&db_path).unwrap();
        assert!(!db_path.parent().unwrap().exists());
    }

    #[tokio::test]
    async fn index_status_rejects_parent_components_inside_store_path() {
        let dir = tempdir().unwrap();
        let store = dir.path().join(".truffle");
        fs::create_dir_all(store.join("nested")).unwrap();
        let db_path = store.join("nested/../index.db");
        assert!(matches!(
            index_status_with_timeout(&db_path, &[], 1, std::time::Duration::from_millis(20)).await,
            Err(StoreError::Conflict(_))
        ));
        assert!(!store.join("index.db").exists());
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
    async fn index_status_missing_is_non_mutating_and_fresh_status_releases_lock() {
        let dir = tempdir().unwrap();
        let missing = dir.path().join("not-created/index.db");
        let status =
            index_status_with_timeout(&missing, &[], 1, std::time::Duration::from_millis(50))
                .await
                .unwrap();
        assert_eq!(
            status,
            IndexStatus {
                schema_version: None,
                fresh: false,
                timed_out: false
            }
        );
        assert!(!missing.parent().unwrap().exists());

        let source = dir.path().join("source.jsonl");
        let db_path = dir.path().join("index.db");
        crate::jsonl::atomic_write_jsonl(
            &source,
            &[SourceRecord {
                id: "x".into(),
                content: "y".into(),
            }],
        )
        .unwrap();
        let sources = [Source { path: source }];
        rebuild_if_changed_with_schema_version(&db_path, &sources, 7)
            .await
            .unwrap();
        let status =
            index_status_with_timeout(&db_path, &sources, 7, std::time::Duration::from_millis(50))
                .await
                .unwrap();
        assert_eq!(
            status,
            IndexStatus {
                schema_version: Some(7),
                fresh: true,
                timed_out: false
            }
        );
        let guard = index_lock(
            &db_path,
            LockMode::Exclusive,
            std::time::Duration::from_millis(50),
        )
        .unwrap();
        drop(guard);
    }

    #[tokio::test]
    async fn index_status_maps_shared_lock_timeout_without_opening_database() {
        let dir = tempdir().unwrap();
        let db_path = dir.path().join("index.db");
        let source = dir.path().join("source.jsonl");
        crate::jsonl::atomic_write_jsonl(
            &source,
            &[SourceRecord {
                id: "x".into(),
                content: "y".into(),
            }],
        )
        .unwrap();
        let sources = [Source { path: source }];
        rebuild_if_changed_with_schema_version(&db_path, &sources, 3)
            .await
            .unwrap();
        let holder = index_lock(
            &db_path,
            LockMode::Exclusive,
            std::time::Duration::from_millis(50),
        )
        .unwrap();
        let status =
            index_status_with_timeout(&db_path, &sources, 3, std::time::Duration::from_millis(20))
                .await
                .unwrap();
        assert_eq!(
            status,
            IndexStatus {
                schema_version: None,
                fresh: false,
                timed_out: true
            }
        );
        drop(holder);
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

    #[tokio::test]
    async fn status_with_missing_store_ancestors_is_stale_without_creating_them() {
        let dir = tempdir().unwrap();
        let ancestor = dir.path().join("missing/parent");
        let db_path = ancestor.join(".truffle/nested/index.db");
        let status =
            index_status_with_timeout(&db_path, &[], 1, std::time::Duration::from_millis(20))
                .await
                .unwrap();
        assert_eq!(
            status,
            IndexStatus {
                schema_version: None,
                fresh: false,
                timed_out: false,
            }
        );
        assert!(!ancestor.exists());
    }

    #[tokio::test]
    async fn rebuild_creates_missing_store_ancestors_and_nested_directories() {
        let dir = tempdir().unwrap();
        let db_path = dir.path().join("missing/parent/.truffle/nested/index.db");
        rebuild(&db_path, &[]).await.unwrap();
        assert!(db_path.is_file());
    }
}

#[cfg(all(test, feature = "turso", target_os = "linux"))]
mod linux_turso_acceptance {
    use std::{
        collections::BTreeMap,
        os::unix::fs::PermissionsExt,
        path::{Path, PathBuf},
    };
    use tempfile::tempdir;
    use turso::{Builder, Connection, Database, Error};

    fn assert_non_root() {
        let euid = unsafe { libc::geteuid() };
        assert_ne!(
            euid, 0,
            "permission acceptance requires non-root effective UID"
        );
    }

    struct RestoreDirectory(PathBuf);

    impl Drop for RestoreDirectory {
        fn drop(&mut self) {
            let _ = std::fs::set_permissions(&self.0, std::fs::Permissions::from_mode(0o700));
        }
    }

    async fn create_wal_database(path: &Path) -> (Database, Connection) {
        let db = Builder::new_local(path.to_str().unwrap())
            .build()
            .await
            .unwrap();
        let conn = db.connect().unwrap();
        conn.execute_batch(
            "PRAGMA journal_mode=WAL; CREATE TABLE sentinel(value TEXT); INSERT INTO sentinel VALUES ('phase1 sentinel');",
        )
        .await
        .unwrap();
        assert!(
            wal_path(path).exists(),
            "fixture must have a WAL before chmod"
        );
        (db, conn)
    }

    fn wal_path(path: &Path) -> PathBuf {
        let mut wal = path.as_os_str().to_os_string();
        wal.push("-wal");
        PathBuf::from(wal)
    }

    fn set_read_only_store(directory: &Path, database: &Path) {
        std::fs::set_permissions(database, std::fs::Permissions::from_mode(0o644)).unwrap();
        for suffix in ["-wal", "-shm"] {
            let mut sidecar = database.as_os_str().to_os_string();
            sidecar.push(suffix);
            let sidecar = PathBuf::from(sidecar);
            if sidecar.exists() {
                std::fs::set_permissions(sidecar, std::fs::Permissions::from_mode(0o644)).unwrap();
            }
        }
        std::fs::set_permissions(directory, std::fs::Permissions::from_mode(0o555)).unwrap();
    }

    async fn read_sentinel(path: &Path) -> Result<Option<String>, Error> {
        let db = Builder::new_local(path.to_str().unwrap()).build().await?;
        let conn = db.connect()?;
        let mut rows = conn.query("SELECT value FROM sentinel", ()).await?;
        let value = match rows.next().await? {
            Some(row) => Some(row.get::<String>(0)?),
            None => None,
        };
        Ok(value)
    }

    fn directory_snapshot(path: &Path) -> BTreeMap<String, (Vec<u8>, u32)> {
        std::fs::read_dir(path)
            .unwrap()
            .map(|entry| {
                let entry = entry.unwrap();
                let metadata = entry.metadata().unwrap();
                let contents = if metadata.is_file() {
                    std::fs::read(entry.path()).unwrap()
                } else {
                    Vec::new()
                };
                (
                    entry.file_name().to_string_lossy().into_owned(),
                    (contents, metadata.permissions().mode() & 0o777),
                )
            })
            .collect()
    }

    #[tokio::test]
    async fn writable_control_reads_sentinel() {
        assert_non_root();
        let dir = tempdir().unwrap();
        let database = dir.path().join("control.db");
        let (_writer_db, _writer_conn) = create_wal_database(&database).await;
        assert_eq!(
            read_sentinel(&database).await.unwrap().as_deref(),
            Some("phase1 sentinel")
        );
    }

    #[tokio::test]
    async fn readonly_0555_database_and_existing_writable_wal_read_sentinel() {
        assert_non_root();
        let dir = tempdir().unwrap();
        let database = dir.path().join("readonly-wal.db");
        let (_writer_db, _writer_conn) = create_wal_database(&database).await;
        set_read_only_store(dir.path(), &database);
        let _restore = RestoreDirectory(dir.path().to_path_buf());
        assert_eq!(
            std::fs::metadata(&database).unwrap().permissions().mode() & 0o777,
            0o644
        );
        assert_eq!(
            std::fs::metadata(wal_path(&database))
                .unwrap()
                .permissions()
                .mode()
                & 0o777,
            0o644
        );
        assert_eq!(
            read_sentinel(&database).await.unwrap().as_deref(),
            Some("phase1 sentinel")
        );
    }

    #[tokio::test]
    async fn readonly_0555_0444_database_fails_with_permission_denied() {
        assert_non_root();
        let dir = tempdir().unwrap();
        let database = dir.path().join("readonly-db.db");
        let (_writer_db, _writer_conn) = create_wal_database(&database).await;
        set_read_only_store(dir.path(), &database);
        std::fs::set_permissions(&database, std::fs::Permissions::from_mode(0o444)).unwrap();
        let _restore = RestoreDirectory(dir.path().to_path_buf());
        let error = read_sentinel(&database).await.unwrap_err();
        assert!(
            matches!(
                error,
                Error::IoError(std::io::ErrorKind::PermissionDenied, "open")
            ),
            "unexpected open error: {error:?}"
        );
    }

    #[tokio::test]
    async fn doctor_denied_open_falls_back_without_changing_directory_contents() {
        assert_non_root();
        let dir = tempdir().unwrap();
        let database = dir.path().join("doctor-denied.db");
        let (_writer_db, _writer_conn) = create_wal_database(&database).await;
        set_read_only_store(dir.path(), &database);
        std::fs::set_permissions(&database, std::fs::Permissions::from_mode(0o444)).unwrap();
        let _restore = RestoreDirectory(dir.path().to_path_buf());
        let before = directory_snapshot(dir.path());
        let report = crate::doctor::doctor(
            dir.path(),
            crate::doctor::default_lock_path(dir.path()),
            &database,
            &[],
            1,
        )
        .await
        .unwrap();
        assert!(!report.lock_writable);
        assert!(!report.index_fresh);
        assert_eq!(report.schema_version, None);
        assert_eq!(directory_snapshot(dir.path()), before);
    }

    #[tokio::test]
    async fn doctor_reports_fresh_index_with_existing_wal_in_read_only_store() {
        assert_non_root();
        let dir = tempdir().unwrap();
        let source = dir.path().join("source.jsonl");
        let database = dir.path().join("doctor-wal.db");
        crate::jsonl::atomic_write_jsonl(
            &source,
            &[super::SourceRecord {
                id: "doc".into(),
                content: "doctor wal sentinel".into(),
            }],
        )
        .unwrap();
        let state = super::source_state(&source).unwrap();
        let (db, conn) = create_wal_database(&database).await;
        conn.execute(
            "CREATE TABLE source_state(path TEXT PRIMARY KEY, hash TEXT NOT NULL, mtime_ns TEXT NOT NULL, schema_version INTEGER NOT NULL)",
            (),
        )
        .await
        .unwrap();
        let mtime_ns = state.mtime_ns.to_string();
        conn.execute(
            "INSERT INTO source_state VALUES (?1, ?2, ?3, ?4)",
            (
                state.path.as_str(),
                state.hash.as_str(),
                mtime_ns.as_str(),
                2_i64,
            ),
        )
        .await
        .unwrap();
        assert!(wal_path(&database).exists());
        set_read_only_store(dir.path(), &database);
        let _restore = RestoreDirectory(dir.path().to_path_buf());
        let report = crate::doctor::doctor(
            dir.path(),
            crate::doctor::default_lock_path(dir.path()),
            &database,
            &[crate::doctor::Source { path: source }],
            2,
        )
        .await
        .unwrap();
        assert!(!report.lock_writable);
        assert!(report.index_fresh);
        assert_eq!(report.schema_version, Some(2));
        drop(conn);
        drop(db);
    }

    #[tokio::test]
    async fn readonly_0555_missing_wal_fails_with_permission_denied() {
        assert_non_root();
        let dir = tempdir().unwrap();
        let database = dir.path().join("missing-wal.db");
        let (writer_db, writer_conn) = create_wal_database(&database).await;
        drop(writer_conn);
        drop(writer_db);
        let wal = wal_path(&database);
        if wal.exists() {
            std::fs::remove_file(&wal).unwrap();
        }
        assert!(!wal.exists(), "missing-WAL fixture must not have a WAL");
        set_read_only_store(dir.path(), &database);
        let _restore = RestoreDirectory(dir.path().to_path_buf());
        let error = read_sentinel(&database).await.unwrap_err();
        assert!(
            matches!(
                error,
                Error::IoError(std::io::ErrorKind::PermissionDenied, "open")
            ),
            "unexpected open error: {error:?}"
        );
    }
}
