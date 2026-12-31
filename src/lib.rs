//! Shared primitives for git-native JSONL/Markdown and Turso-backed CLI tools.
pub mod capabilities;
pub mod completions;
pub mod doctor;
pub mod hash;
#[cfg(feature = "turso")]
pub mod index;
pub mod jsonl;
pub mod lock;
pub mod merge;
pub mod output;
pub mod plan_token;
pub mod provenance;
pub mod ui;
pub mod verify;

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
        let start = start.as_ref();
        let boundary = git_toplevel_boundary(start);
        STORES
            .iter()
            .filter_map(|(name, marker)| {
                find_store_root_with_boundary(start, marker, boundary.as_ref()).map(|root| Self {
                    name: (*name).into(),
                    root,
                    marker: (*marker).into(),
                })
            })
            .collect()
    }
}

fn git_toplevel_boundary(start: &Path) -> Option<(PathBuf, PathBuf)> {
    let existing = start.ancestors().find(|path| path.is_dir())?;
    let output = std::process::Command::new("git")
        .arg("-C")
        .arg(existing)
        .args(["rev-parse", "--show-toplevel"])
        .output()
        .ok()?;
    if !output.status.success() {
        return None;
    }
    let root = String::from_utf8(output.stdout).ok()?;
    let boundary = std::fs::canonicalize(root.trim()).ok()?;
    let canonical_start = std::fs::canonicalize(existing).ok()?;
    Some((canonical_start, boundary))
}

fn find_store_root_with_boundary(
    start: &Path,
    marker: &str,
    boundary: Option<&(PathBuf, PathBuf)>,
) -> Option<PathBuf> {
    if let Some((canonical_start, boundary)) = boundary {
        return canonical_start
            .ancestors()
            .take_while(|path| path.starts_with(boundary))
            .find(|path| path.join(marker).is_dir())
            .map(Path::to_path_buf);
    }
    start
        .ancestors()
        .find(|path| path.join(marker).is_dir())
        .map(Path::to_path_buf)
}

/// Finds the nearest ancestor containing the requested store marker directory.
pub fn find_store_root(start: &Path, marker: &str) -> Option<PathBuf> {
    let boundary = git_toplevel_boundary(start);
    find_store_root_with_boundary(start, marker, boundary.as_ref())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn discovers_store_from_linked_worktree() {
        let dir = tempfile::tempdir().unwrap();
        let repo = dir.path().join("repo");
        let tree = dir.path().join("tree");
        std::fs::create_dir(&repo).unwrap();
        let git = |args: &[&str]| {
            std::process::Command::new("git")
                .arg("-C")
                .arg(&repo)
                .args(args)
                .output()
                .unwrap()
        };
        assert!(git(&["init", "-q"]).status.success());
        assert!(
            git(&[
                "-c",
                "user.name=Test",
                "-c",
                "user.email=test@example.com",
                "commit",
                "--allow-empty",
                "-qm",
                "initial"
            ])
            .status
            .success()
        );
        assert!(
            git(&[
                "worktree",
                "add",
                "-q",
                "-b",
                "test",
                tree.to_str().unwrap()
            ])
            .status
            .success()
        );
        std::fs::create_dir(repo.join(".seeds")).unwrap();
        std::fs::create_dir(dir.path().join(".seeds")).unwrap();
        assert_eq!(find_store_root(&tree, ".seeds"), None);
        std::fs::create_dir(tree.join(".seeds")).unwrap();
        let nested = tree.join("nested");
        std::fs::create_dir(&nested).unwrap();
        let store = StoreRef::discover(&nested, "seeds", ".seeds").unwrap();
        assert_eq!(store.root, tree);
        std::fs::write(store.root.join(".seeds/data"), "worktree").unwrap();
        assert!(!repo.join(".seeds/data").exists());
    }
    #[test]
    fn finds_store_root_in_parent() {
        let dir = tempfile::tempdir_in(".").unwrap();
        let base = std::fs::canonicalize(dir.path()).unwrap();
        let nested = base.join("a/b");
        std::fs::create_dir_all(&nested).unwrap();
        std::fs::create_dir_all(base.join(".seeds")).unwrap();
        assert_eq!(find_store_root(&nested, ".seeds"), Some(base));
    }

    #[test]
    fn discovers_all_suite_stores() {
        let dir = tempfile::tempdir_in(".").unwrap();
        let base = std::fs::canonicalize(dir.path()).unwrap();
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
    }
}
