use serde::{Deserialize, Serialize};
use std::{
    fs,
    path::{Path, PathBuf},
    time::UNIX_EPOCH,
};
use turso::{Builder, Database};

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
    let path = db_path.as_ref();
    let _ = fs::remove_file(path);
    let db = Builder::new_local(path.to_string_lossy().as_ref())
        .build()
        .await?;
    let conn = db.connect()?;
    conn.execute_batch("CREATE TABLE records (id TEXT PRIMARY KEY, content TEXT NOT NULL, source TEXT NOT NULL); CREATE TABLE source_state (path TEXT PRIMARY KEY, hash TEXT NOT NULL, mtime_ns TEXT NOT NULL);").await?;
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
            conn.execute_batch(&sql).await?;
        }
        let sql = format!(
            "INSERT OR REPLACE INTO source_state (path,hash,mtime_ns) VALUES ({},{},{});",
            quote(&state.path),
            quote(&state.hash),
            quote(&state.mtime_ns.to_string())
        );
        conn.execute_batch(&sql).await?;
    }
    Ok(db)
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
}
