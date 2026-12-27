//! Shared primitives for git-native JSONL/Markdown + libsql CLI tools:
//! - Advisory `flock` locking
//! - Atomic JSONL/Markdown writes
//! - Disposable `libsql` hot-path index rebuilds
//! - Deterministic `--json` output envelopes

pub mod index;
pub mod jsonl;
pub mod lock;
pub mod output;
