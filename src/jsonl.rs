use serde::{Serialize, de::DeserializeOwned};
use std::{
    fs::File,
    io::{self, BufRead, BufReader, Write},
    path::Path,
};
use tempfile::NamedTempFile;
use thiserror::Error;

#[derive(Debug, Error)]
pub enum StoreError {
    #[error("I/O error: {0}")]
    Io(#[from] io::Error),
    #[error("JSON error: {0}")]
    Json(#[from] serde_json::Error),
    #[error("database error: {0}")]
    Database(#[from] turso::Error),
    #[error("lock error: {0}")]
    Lock(#[from] crate::lock::LockError),
}

pub fn atomic_write(path: impl AsRef<Path>, contents: &[u8]) -> Result<(), StoreError> {
    let path = path.as_ref();
    let parent = path.parent().unwrap_or_else(|| Path::new("."));
    std::fs::create_dir_all(parent)?;
    let mut temp = NamedTempFile::new_in(parent)?;
    temp.write_all(contents)?;
    temp.as_file().sync_all()?;
    temp.persist(path)
        .map_err(|error| StoreError::Io(error.error))?;
    File::open(parent)?.sync_all()?;
    Ok(())
}

pub fn atomic_write_jsonl<T: Serialize>(
    path: impl AsRef<Path>,
    records: &[T],
) -> Result<(), StoreError> {
    let mut bytes = Vec::new();
    for item in records {
        serde_json::to_writer(&mut bytes, item)?;
        bytes.push(b'\n');
    }
    atomic_write(path, &bytes)
}

pub struct JsonlReader<R: BufRead> {
    reader: R,
    line: String,
    line_number: usize,
}
impl<R: BufRead> JsonlReader<R> {
    pub fn new(reader: R) -> Self {
        Self {
            reader,
            line: String::new(),
            line_number: 0,
        }
    }
    pub fn read_next<T: DeserializeOwned>(&mut self) -> Result<Option<T>, StoreError> {
        loop {
            self.line.clear();
            if self.reader.read_line(&mut self.line)? == 0 {
                return Ok(None);
            }
            self.line_number += 1;
            if self.line.trim().is_empty() {
                continue;
            }
            return serde_json::from_str(&self.line).map(Some).map_err(|error| {
                StoreError::Io(io::Error::new(
                    io::ErrorKind::InvalidData,
                    format!("line {}: {error}", self.line_number),
                ))
            });
        }
    }
}
pub fn open_jsonl(path: impl AsRef<Path>) -> Result<JsonlReader<BufReader<File>>, StoreError> {
    Ok(JsonlReader::new(BufReader::new(File::open(path)?)))
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn atomic_round_trip() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("records.jsonl");
        atomic_write_jsonl(
            &path,
            &[serde_json::json!({"x":1}), serde_json::json!({"x":2})],
        )
        .unwrap();
        let mut reader = open_jsonl(&path).unwrap();
        assert_eq!(
            reader.read_next::<serde_json::Value>().unwrap().unwrap()["x"],
            1
        );
        assert_eq!(
            reader.read_next::<serde_json::Value>().unwrap().unwrap()["x"],
            2
        );
        assert!(reader.read_next::<serde_json::Value>().unwrap().is_none());
    }
}
