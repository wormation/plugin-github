# GitHub plugin

- Add or change operations in `src/catalog.rs`. It drives the Resource and Operation choices, field visibility and routes for both nodes. Update the Rust route tests and `parity.py`’s `CASES` to match, then rebuild.
- Keep stored resource and operation values and the read defaults stable. `tests/forms-2.0.0/` holds the last forms without a resource; a test compares every other field with them.
- `execute` validates once per batch. Render expressions per item through `host::render` using `batch.offset + index`; preserve that source on successes and failures.
- The worker injects the bearer token via `manifest.toml`; leave `Authorization` out of guest requests. Keep automatic retries disabled in both `descriptor` and the manifest because both nodes can write.

## Verification

- Run `cargo fmt --check`, `cargo clippy --locked --all-targets -- -D warnings`, then `cargo test --locked`. Focus one test with `cargo test --locked tests::repository_routes -- --exact`.
- `sh build.sh` wraps the raw `guest.wasm` as `plugin.wasm` using `wasm-tools`. Before `python3 -B parity.py`, remove the old `target/github.wormation-plugin` and repack it per README → **Verify locally**. Parity reads that bundle and imports fixtures from `../../wormation` by default.
- Refresh `smoke.json` with `python3 -B parity.py --export-smoke smoke.json` when the versioned node kind or credential ID changes. `--marketplace` checks the committed flow against the installed release before export.
