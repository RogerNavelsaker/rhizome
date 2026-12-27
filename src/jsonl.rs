use serde::{Serialize, de::DeserializeOwned};
use std::{
    fs::{self, File, OpenOptions},
    io::{self, BufRead, BufReader, Write},
    path::{Path, PathBuf},
    sync::atomic::{AtomicU64, Ordering},
};
static NEXT: AtomicU64 = AtomicU64::new(0);

pub fn atomic_write(path: impl AsRef<Path>, contents: &[u8]) -> io::Result<()> {
    let path = path.as_ref();
    let parent = path.parent().unwrap_or_else(|| Path::new("."));
    fs::create_dir_all(parent)?;
    let name = path
        .file_name()
        .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, "target has no filename"))?
        .to_string_lossy();
    let temp: PathBuf = parent.join(format!(
        ".{name}.{}.{}.tmp",
        std::process::id(),
        NEXT.fetch_add(1, Ordering::Relaxed)
    ));
    let result = (|| {
        let mut f = OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&temp)?;
        f.write_all(contents)?;
        f.sync_all()?;
        drop(f);
        fs::rename(&temp, path)?;
        File::open(parent)?.sync_all()?;
        Ok(())
    })();
    if result.is_err() {
        let _ = fs::remove_file(temp);
    }
    result
}
pub fn atomic_write_jsonl<T: Serialize>(path: impl AsRef<Path>, records: &[T]) -> io::Result<()> {
    let mut bytes = Vec::new();
    for item in records {
        serde_json::to_writer(&mut bytes, item).map_err(io::Error::other)?;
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
    pub fn read_next<T: DeserializeOwned>(&mut self) -> io::Result<Option<T>> {
        loop {
            self.line.clear();
            if self.reader.read_line(&mut self.line)? == 0 {
                return Ok(None);
            }
            self.line_number += 1;
            if self.line.trim().is_empty() {
                continue;
            }
            return serde_json::from_str(&self.line).map(Some).map_err(|e| {
                io::Error::new(
                    io::ErrorKind::InvalidData,
                    format!("line {}: {e}", self.line_number),
                )
            });
        }
    }
}
pub fn open_jsonl(path: impl AsRef<Path>) -> io::Result<JsonlReader<BufReader<File>>> {
    Ok(JsonlReader::new(BufReader::new(File::open(path)?)))
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn atomic_round_trip() {
        let p = std::env::temp_dir().join(format!("rhizome-jsonl-{}.jsonl", std::process::id()));
        atomic_write_jsonl(
            &p,
            &[serde_json::json!({"x":1}), serde_json::json!({"x":2})],
        )
        .unwrap();
        let mut r = open_jsonl(p).unwrap();
        assert_eq!(r.read_next::<serde_json::Value>().unwrap().unwrap()["x"], 1);
        assert_eq!(r.read_next::<serde_json::Value>().unwrap().unwrap()["x"], 2);
        assert!(r.read_next::<serde_json::Value>().unwrap().is_none());
    }
}
