# A Rust function for Avenger

Install rustup and the pinned toolchain. Run these commands in this directory.

```sh
rustup toolchain install 1.97.0 --target wasm32-unknown-unknown
avenger wasm build square
avenger check example.av.sql
avenger query --allow-wasm -f example.av.sql
```

The query squares a batch of three values and returns 9, NULL and 4.
Edit `guest/src/lib.rs`, keep the SQL declaration in sync and rebuild.
The build runs Cargo scripts with your permissions. Review dependencies before
building. Use `--offline` when Cargo already has the registry dependencies.
If you set `AVENGER_CACHE_DIR`, choose a directory outside the project.

This project includes the Avenger guest SDK sources from the CLI in
`guest/vendor`. Keep the snapshot and its license with the project.
When you add dependencies in `guest/Cargo.toml`, run `cargo generate-lockfile`
inside `guest` and review the changes. Avenger requires a locked build.
Commit the sources, lockfile and validated `function.wasm`. Readers do not
need Rust. Execute only trusted code.
