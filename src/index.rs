use serde::{Deserialize, Serialize};
use std::{
    fs,
    path::{Path, PathBuf},
    sync::atomic::{AtomicU64, Ordering},
    time::UNIX_EPOCH,
};
use turso::{Builder, Database};

use crate::lock::{FileLock, LockMode};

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
pub fn source_state(path: impl AsRef<Path>) -> std::io::Result<SourceState> {
    let p = path.as_ref();
    let bytes = fs::read(p)?;
    let meta = fs::metadata(p)?;
    let mtime_ns = meta
        .modified()?
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_nanos();
    let hash = format!("{:x}", fnv1a(&bytes));
    Ok(SourceState {
        path: p.to_string_lossy().into_owned(),
        hash,
        mtime_ns,
    })
}
fn fnv1a(b: &[u8]) -> u64 {
    b.iter().fold(0xcbf29ce484222325u64, |h, x| {
        (h ^ u64::from(*x)).wrapping_mul(0x100000001b3)
    })
}
pub async fn rebuild(db_path: impl AsRef<Path>, sources: &[Source]) -> turso::Result<Database> {
    rebuild_with_schema_version(db_path, sources, 1).await
}

pub async fn rebuild_with_schema_version(
    db_path: impl AsRef<Path>,
    sources: &[Source],
    schema_version: u32,
) -> turso::Result<Database> {
    let path = db_path.as_ref();
    let _lock = index_lock(path)?;
    rebuild_locked(path, sources, schema_version).await
}

async fn rebuild_locked(
    path: &Path,
    sources: &[Source],
    schema_version: u32,
) -> turso::Result<Database> {
    let temp_path = temporary_path(path);
    let db = Builder::new_local(temp_path.to_string_lossy().as_ref())
        .build()
        .await?;
    let mut conn = db.connect()?;
    conn.pragma_update("journal_mode", "'delete'").await?;
    let tx = conn.transaction().await?;
    execute_in_transaction(
        &tx,
        "CREATE TABLE records (id TEXT PRIMARY KEY, content TEXT NOT NULL, source TEXT NOT NULL)",
    )
    .await?;
    execute_in_transaction(&tx, "CREATE TABLE source_state (path TEXT PRIMARY KEY, hash TEXT NOT NULL, mtime_ns TEXT NOT NULL, schema_version INTEGER NOT NULL)").await?;
    for src in sources {
        let state = source_state(&src.path).map_err(|e| turso::Error::Error(e.to_string()))?;
        let mut reader =
            crate::jsonl::open_jsonl(&src.path).map_err(|e| turso::Error::Error(e.to_string()))?;
        loop {
            let record: Option<SourceRecord> = reader
                .read_next()
                .map_err(|e| turso::Error::Error(e.to_string()))?;
            let Some(record) = record else { break };
            let sql = format!(
                "INSERT OR REPLACE INTO records (id,content,source) VALUES ({},{},{});",
                quote(&record.id),
                quote(&record.content),
                quote(&state.path)
            );
            execute_in_transaction(&tx, &sql).await?;
        }
        let sql = format!(
            "INSERT OR REPLACE INTO source_state (path,hash,mtime_ns,schema_version) VALUES ({},{},{},{});",
            quote(&state.path),
            quote(&state.hash),
            quote(&state.mtime_ns.to_string()),
            schema_version
        );
        execute_in_transaction(&tx, &sql).await?;
    }
    tx.commit().await?;
    let mut checkpoint = conn.query("PRAGMA wal_checkpoint(TRUNCATE)", ()).await?;
    while checkpoint.next().await?.is_some() {}
    drop(conn);
    drop(db);
    fs::rename(&temp_path, path).map_err(|e| turso::Error::Error(e.to_string()))?;
    Builder::new_local(path.to_string_lossy().as_ref())
        .build()
        .await
}

async fn execute_in_transaction(
    tx: &turso::transaction::Transaction<'_>,
    sql: &str,
) -> turso::Result<()> {
    tx.prepare(sql).await?.execute(()).await?;
    Ok(())
}

/// Rebuild the index only when one of its tracked sources has changed.
pub async fn rebuild_if_changed(
    db_path: impl AsRef<Path>,
    sources: &[Source],
) -> turso::Result<(Database, bool)> {
    rebuild_if_changed_with_schema_version(db_path, sources, 1).await
}

pub async fn rebuild_if_changed_with_schema_version(
    db_path: impl AsRef<Path>,
    sources: &[Source],
    schema_version: u32,
) -> turso::Result<(Database, bool)> {
    let path = db_path.as_ref();
    let _lock = index_lock(path)?;
    if path.exists()
        && sources_unchanged(path, sources, schema_version)
            .await
            .unwrap_or(false)
    {
        return Ok((
            Builder::new_local(path.to_string_lossy().as_ref())
                .build()
                .await?,
            false,
        ));
    }
    Ok((rebuild_locked(path, sources, schema_version).await?, true))
}

fn index_lock(path: &Path) -> turso::Result<FileLock> {
    let lock_path = path.with_extension("lock");
    FileLock::acquire(
        lock_path,
        LockMode::Exclusive,
        std::time::Duration::from_secs(30),
    )
    .map_err(|error| turso::Error::Error(format!("failed to acquire index lock: {error}")))
}

async fn sources_unchanged(
    path: &Path,
    sources: &[Source],
    schema_version: u32,
) -> turso::Result<bool> {
    let db = Builder::new_local(path.to_string_lossy().as_ref())
        .build()
        .await?;
    let conn = db.connect()?;
    let mut rows = conn
        .query(
            "SELECT path, hash, mtime_ns, schema_version FROM source_state",
            (),
        )
        .await?;
    let mut stored = std::collections::HashMap::new();
    while let Some(row) = rows.next().await? {
        stored.insert(
            row.get::<String>(0)?,
            (
                row.get::<String>(1)?,
                row.get::<String>(2)?,
                row.get::<i64>(3)?,
            ),
        );
    }
    if stored.len() != sources.len() {
        return Ok(false);
    }
    for source in sources {
        let state = source_state(&source.path).map_err(|e| turso::Error::Error(e.to_string()))?;
        if stored.get(&state.path)
            != Some(&(
                state.hash,
                state.mtime_ns.to_string(),
                i64::from(schema_version),
            ))
        {
            return Ok(false);
        }
    }
    Ok(true)
}

fn temporary_path(path: &Path) -> PathBuf {
    static NEXT_ID: AtomicU64 = AtomicU64::new(0);
    let id = NEXT_ID.fetch_add(1, Ordering::Relaxed);
    let name = path.file_name().unwrap_or_default().to_string_lossy();
    path.with_file_name(format!(".{name}.{}.{}.tmp", std::process::id(), id))
}
fn quote(s: &str) -> String {
    format!("'{}'", s.replace("'", "''"))
}
#[cfg(test)]
mod tests {
    use super::*;
    #[tokio::test]
    async fn rebuilds_jsonl() {
        let base = std::env::temp_dir().join(format!("rhizome-index-{}", std::process::id()));
        let source = base.with_extension("jsonl");
        let db = base.with_extension("db");
        crate::jsonl::atomic_write_jsonl(
            &source,
            &[SourceRecord {
                id: "a".into(),
                content: "hello".into(),
            }],
        )
        .unwrap();
        let database = rebuild(
            &db,
            &[Source {
                path: source.clone(),
            }],
        )
        .await
        .unwrap();
        let conn = database.connect().unwrap();
        let mut rows = conn
            .query("SELECT content FROM records WHERE id='a'", ())
            .await
            .unwrap();
        let row = rows.next().await.unwrap().unwrap();
        assert_eq!(row.get::<String>(0).unwrap(), "hello");
        let _ = fs::remove_file(source);
        let _ = fs::remove_file(db);
    }

    #[tokio::test]
    async fn skips_unchanged_sources_and_rebuilds_changed_sources() {
        let base = std::env::temp_dir().join(format!("rhizome-index-state-{}", std::process::id()));
        let source = base.with_extension("jsonl");
        let db = base.with_extension("db");
        let sources = [Source {
            path: source.clone(),
        }];
        let write = |content: &str| {
            crate::jsonl::atomic_write_jsonl(
                &source,
                &[SourceRecord {
                    id: "a".into(),
                    content: content.into(),
                }],
            )
            .unwrap();
        };

        write("first");
        let (_, rebuilt) = rebuild_if_changed(&db, &sources).await.unwrap();
        assert!(rebuilt);

        let (_, rebuilt) = rebuild_if_changed(&db, &sources).await.unwrap();
        assert!(!rebuilt);

        write("second");
        let (database, rebuilt) = rebuild_if_changed(&db, &sources).await.unwrap();
        assert!(rebuilt);
        let conn = database.connect().unwrap();
        let mut rows = conn
            .query("SELECT content FROM records WHERE id='a'", ())
            .await
            .unwrap();
        assert_eq!(
            rows.next()
                .await
                .unwrap()
                .unwrap()
                .get::<String>(0)
                .unwrap(),
            "second"
        );

        let _ = fs::remove_file(source);
        let _ = fs::remove_file(db);
    }

    #[tokio::test]
    async fn schema_version_mismatch_rebuilds() {
        let base =
            std::env::temp_dir().join(format!("rhizome-index-version-{}", std::process::id()));
        let source = base.with_extension("jsonl");
        let db = base.with_extension("db");
        crate::jsonl::atomic_write_jsonl(
            &source,
            &[SourceRecord {
                id: "a".into(),
                content: "v1".into(),
            }],
        )
        .unwrap();
        let sources = [Source {
            path: source.clone(),
        }];
        let (_, rebuilt) = rebuild_if_changed_with_schema_version(&db, &sources, 1)
            .await
            .unwrap();
        assert!(rebuilt);
        let (_, rebuilt) = rebuild_if_changed_with_schema_version(&db, &sources, 2)
            .await
            .unwrap();
        assert!(rebuilt);
        let _ = fs::remove_file(source);
        let _ = fs::remove_file(db);
    }

    #[tokio::test]
    async fn corrupt_index_is_rebuilt() {
        let base =
            std::env::temp_dir().join(format!("rhizome-index-corrupt-{}", std::process::id()));
        let source = base.with_extension("jsonl");
        let db = base.with_extension("db");
        crate::jsonl::atomic_write_jsonl(
            &source,
            &[SourceRecord {
                id: "a".into(),
                content: "ok".into(),
            }],
        )
        .unwrap();
        fs::write(&db, b"not a database").unwrap();
        let (database, rebuilt) = rebuild_if_changed_with_schema_version(
            &db,
            &[Source {
                path: source.clone(),
            }],
            1,
        )
        .await
        .unwrap();
        assert!(rebuilt);
        let conn = database.connect().unwrap();
        let mut rows = conn
            .query("SELECT content FROM records WHERE id='a'", ())
            .await
            .unwrap();
        assert_eq!(
            rows.next()
                .await
                .unwrap()
                .unwrap()
                .get::<String>(0)
                .unwrap(),
            "ok"
        );
        let _ = fs::remove_file(source);
        let _ = fs::remove_file(db);
    }
}
