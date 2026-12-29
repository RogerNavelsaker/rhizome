# rhizome

Shared Rust core crate for `seeds`, `mulch`, `canopy`, `scion`, `espalier`, `truffle`, and `mycelium`.

Provides:
- Advisory `flock` locking
- Atomic JSONL / Markdown writes (cold path / durable)
- Disposable `turso` index rebuilds (hot path / buffer)
- Deterministic `--json` output envelopes
