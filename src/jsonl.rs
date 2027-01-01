use serde::{Serialize, de::DeserializeOwned};
use std::{
    fs::File,
    io::{self, BufRead, BufReader, Write},
    path::Path,
};
use tempfile::NamedTempFile;
use thiserror::Error;

#[derive(Debug, Error)]
#[non_exhaustive]
pub enum StoreError {
    #[error("I/O error: {0}")]
    Io(#[from] io::Error),
    #[error("JSON error: {0}")]
    Json(String),
    #[cfg(feature = "turso")]
    #[error("database error: {0}")]
    Database(#[from] turso::Error),
    #[error("lock error: {0}")]
    Lock(crate::lock::LockError),
    #[error("{0}")]
    Conflict(String),
}

impl StoreError {
    pub fn error_code(&self) -> crate::output::ErrorCode {
        match self {
            Self::Io(_) => crate::output::ErrorCode::General,
            Self::Conflict(_) => crate::output::ErrorCode::Conflict,
            Self::Lock(error) => crate::lock::lock_error_code(error),
            _ => crate::output::ErrorCode::General,
        }
    }
}

impl From<crate::lock::LockError> for StoreError {
    fn from(error: crate::lock::LockError) -> Self {
        match error {
            crate::lock::LockError::Conflict(message) => Self::Conflict(message),
            other => Self::Lock(other),
        }
    }
}

impl From<serde_json::Error> for StoreError {
    fn from(error: serde_json::Error) -> Self {
        Self::Json(error.to_string())
    }
}

pub fn atomic_write(path: impl AsRef<Path>, contents: &[u8]) -> Result<(), StoreError> {
    let path = path.as_ref();
    let parent = path
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."));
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
            return serde_json::from_str(&self.line)
                .map(Some)
                .map_err(|error| StoreError::Json(format!("line {}: {error}", self.line_number)));
        }
    }
}
pub fn open_jsonl(path: impl AsRef<Path>) -> Result<JsonlReader<BufReader<File>>, StoreError> {
    Ok(JsonlReader::new(BufReader::new(File::open(path)?)))
}

/// A malformed JSONL line and its one-based line number.
pub type JsonlLineError = (usize, serde_json::Error);
/// Records and malformed lines found while reading JSONL.
pub type LenientJsonl<T> = (Vec<T>, Vec<JsonlLineError>);

/// Read valid records and report malformed nonempty lines by line number.
pub fn read_jsonl_lenient<T: DeserializeOwned>(
    path: impl AsRef<Path>,
) -> Result<LenientJsonl<T>, StoreError> {
    let reader = BufReader::new(File::open(path)?);
    let mut records = Vec::new();
    let mut errors = Vec::new();
    for (index, line) in reader.lines().enumerate() {
        let line = line?;
        if line.trim().is_empty() {
            continue;
        }
        match serde_json::from_str(&line) {
            Ok(record) => records.push(record),
            Err(error) => errors.push((index + 1, error)),
        }
    }
    Ok((records, errors))
}

/// Serialize a read-modify-write operation under an exclusive advisory lock.
pub fn locked_update_jsonl<T, F>(path: impl AsRef<Path>, update: F) -> Result<(), StoreError>
where
    T: Serialize + DeserializeOwned,
    F: FnOnce(&mut Vec<T>) -> Result<(), StoreError>,
{
    let path = path.as_ref();
    let mut lock_name = path.as_os_str().to_os_string();
    lock_name.push(".lock");
    let root = path
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."));
    let _lock = crate::lock::FileLock::acquire_nofollow(
        root,
        Path::new(&lock_name),
        crate::lock::LockMode::Exclusive,
        std::time::Duration::from_secs(30),
    )?;
    let mut records = Vec::new();
    if path.exists() {
        let mut reader = open_jsonl(path)?;
        while let Some(record) = reader.read_next()? {
            records.push(record);
        }
    }
    update(&mut records)?;
    atomic_write_jsonl(path, &records)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn bare_filename_and_lenient_update() {
        let name = format!("rhizome-test-{}.jsonl", std::process::id());
        atomic_write(&name, b"1\ninvalid\n2\n").unwrap();
        let (values, errors) = read_jsonl_lenient::<u32>(&name).unwrap();
        assert_eq!(values, vec![1, 2]);
        assert_eq!(errors[0].0, 2);
        atomic_write_jsonl(&name, &values).unwrap();
        locked_update_jsonl(&name, |values: &mut Vec<u32>| {
            values.push(3);
            Ok(())
        })
        .unwrap();
        assert_eq!(read_jsonl_lenient::<u32>(&name).unwrap().0, vec![1, 2, 3]);
        std::fs::remove_file(&name).unwrap();
        std::fs::remove_file(format!("{name}.lock")).unwrap();
    }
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

    #[test]
    fn unexpected_not_found_io_is_general() {
        let error = StoreError::Io(io::Error::from(io::ErrorKind::NotFound));
        assert_eq!(error.error_code(), crate::output::ErrorCode::General);
    }
}
