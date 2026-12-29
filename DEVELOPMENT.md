# Development

Requirements: Rust ≥ 1.88 (checked with 1.88; tested 1.100), a C/C++ toolchain and cmake (for codec providers, Phase 4),
Node ≥ 20 (dashboard, Phase 5).

```sh
cargo build --workspace
cargo test --workspace
cargo run -p olud -- --config configs/example.toml
cargo run -p olud -- import-hblink /path/hblink.cfg [/path/rules.py]   # prints TOML
```

Upstream references are cloned **outside** the repo, read-only, in `../olu-upstream/` (see
`docs/research/UPSTREAM_MATRIX.md` for pinned commits). Never build or run them from the repo tree.

Everything CI and the container image download is pinned: actions by commit, images by digest, Rust by
version, HBLink3's Python packages by hash. To update one, look at what changed, then replace the
commit or digest and the tag in its comment (both `ci.yml` files, `audit.yml` and
`packaging/docker/Dockerfile`). The Python list is made from HBLink3's own requirements:

```sh
uv pip compile --generate-hashes --python-version 3.13 --no-header /path/to/hblink3/requirements.txt -o interop/hblink3/requirements.lock
```

`cargo audit --deny warnings` runs on every push, and weekly from `audit.yml`.

Tests never touch live networks. Integration tests bind 127.0.0.1 with ephemeral ports.
