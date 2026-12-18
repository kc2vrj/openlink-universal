# Development

Requirements: Rust ≥ 1.85 (checked with 1.85; tested 1.93), a C/C++ toolchain and cmake (for codec providers, Phase 4),
Node ≥ 20 (dashboard, Phase 5).

```sh
cargo build --workspace
cargo test --workspace
cargo run -p olud -- --config configs/example.toml
cargo run -p olud -- import-hblink /path/hblink.cfg [/path/rules.py]   # prints TOML
```

Upstream references are cloned **outside** the repo, read-only, in `../olu-upstream/` (see
`docs/research/UPSTREAM_MATRIX.md` for pinned commits). Never build or run them from the repo tree.

Tests never touch live networks. Integration tests bind 127.0.0.1 with ephemeral ports.
