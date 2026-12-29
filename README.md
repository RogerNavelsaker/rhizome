# rhizome

Shared Rust core crate for `seeds`, `mulch`, `canopy`, `scion`, `espalier`, `truffle`, and `mycelium`.

Provides:
- Advisory `flock` locking
- Atomic JSONL / Markdown writes (cold path / durable)
- Disposable `turso` index rebuilds (hot path / buffer)
- Deterministic `--json` output envelopes

The `turso` feature is enabled by default and provides the index and database-backed
doctor check. Disable default features to use the remaining primitives without
Turso, Tokio, or BLAKE3: `rhizome = { version = "0.1", default-features = false }`.
