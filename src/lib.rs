//! Shared primitives for git-native JSONL/Markdown and Turso-backed CLI tools.
pub mod completions;
pub mod doctor;
pub mod index;
pub mod jsonl;
pub mod lock;
pub mod output;
pub mod ui;

use std::path::{Path, PathBuf};

/// A tool-specific store located at a directory containing its marker.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct StoreRef {
    pub name: String,
    pub root: PathBuf,
    pub marker: String,
}

impl StoreRef {
    /// Finds the nearest ancestor containing `marker` and associates it with `name`.
    pub fn discover(
        start: impl AsRef<Path>,
        name: impl Into<String>,
        marker: impl Into<String>,
    ) -> Option<Self> {
        let name = name.into();
        let marker = marker.into();
        find_store_root(start.as_ref(), &marker).map(|root| Self { name, root, marker })
    }

    /// Finds every known suite store rooted at or above `start`.
    pub fn discover_all(start: impl AsRef<Path>) -> Vec<Self> {
        const STORES: &[(&str, &str)] = &[
            ("seeds", ".seeds"),
            ("mulch", ".mulch"),
            ("canopy", ".canopy"),
            ("scion", ".scion"),
            ("espalier", ".espalier"),
            ("truffle", ".truffle"),
            ("mycelium", ".mycelium"),
        ];
        STORES
            .iter()
            .filter_map(|(name, marker)| Self::discover(start.as_ref(), *name, *marker))
            .collect()
    }
}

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

    #[test]
    fn discovers_all_suite_stores() {
        let base = std::env::temp_dir().join(format!("rhizome-stores-{}", std::process::id()));
        let nested = base.join("child");
        std::fs::create_dir_all(&nested).unwrap();
        for marker in [
            ".seeds",
            ".mulch",
            ".canopy",
            ".scion",
            ".espalier",
            ".truffle",
            ".mycelium",
        ] {
            std::fs::create_dir_all(base.join(marker)).unwrap();
        }
        let stores = StoreRef::discover_all(&nested);
        assert_eq!(stores.len(), 7);
        assert!(stores.iter().all(|store| store.root == base));
        let _ = std::fs::remove_dir_all(base);
    }
}
