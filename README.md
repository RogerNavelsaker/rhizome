# rhizome

Shared Rust core crate for `seeds`, `mulch`, `canopy`, `scion`, and `espalier`.

Provides:
- Advisory `flock` locking
- Atomic JSONL / Markdown writes (cold path / durable)
- Disposable `libsql` index rebuilds (hot path / buffer)
- Deterministic `--json` output envelopes
