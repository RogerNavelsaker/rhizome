//! Shared primitives for git-native JSONL/Markdown and Turso-backed CLI tools.
pub mod completions;
pub mod doctor;
pub mod index;
pub mod jsonl;
pub mod lock;
pub mod output;
pub mod ui;

use std::path::{Path, PathBuf};

/// Finds the nearest ancestor containing the requested store marker directory.
pub fn find_store_root(start: &Path, marker: &str) -> Option<PathBuf> {
    start
        .ancestors()
        .find(|path| path.join(marker).is_dir())
        .map(Path::to_path_buf)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn finds_store_root_in_parent() {
        let base = std::env::temp_dir().join(format!("rhizome-root-{}", std::process::id()));
        let nested = base.join("a/b");
        std::fs::create_dir_all(nested.join("..")).unwrap();
        std::fs::create_dir_all(base.join(".seeds")).unwrap();
        assert_eq!(find_store_root(&nested, ".seeds"), Some(base.clone()));
        let _ = std::fs::remove_dir_all(base);
    }
}
