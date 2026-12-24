# GitHub plugin

- Add or change operations in `src/catalog.rs`. It drives the Resource and Operation choices, field visibility and routes for both nodes. Update the Rust route tests and `parity.py`’s `CASES` to match, then rebuild.
- Form fields that fill the payload live in `src/parameters.rs`. After changing either table run `UPDATE_FORMS=1 cargo test --locked shipped_forms` and commit `src/forms/`. The guest ships those files because building the form exceeds the host's descriptor fuel limit. Each form must stay below 32 KiB; the repository form is close to it.
- Check routes and payload keys against GitHub's OpenAPI description with `check_api.py`.
- Keep stored resource and operation values and the read defaults stable. `tests/forms-2.0.0/` holds the last forms without a resource; a test checks that those fields keep their order and settings. `baseUrl` was removed on purpose: the credential type sets the API address (`base` in `src/lib.rs`).
- `execute` validates once per batch. Render expressions per item through `host::render` using `batch.offset + index`; preserve that source on successes and failures.
- The worker injects the bearer token via `manifest.toml`. Changing a credential type's fields, `expose`, `test_path` or `hosts_from_credentials` stops users from reusing saved credentials on upgrade; leave `Authorization` out of guest requests. Keep automatic retries disabled in both `descriptor` and the manifest because both nodes can write.

## Verification

- Run `cargo fmt --check`, `cargo clippy --locked --all-targets -- -D warnings`, then `cargo test --locked`. Focus one test with `cargo test --locked tests::repository_routes -- --exact`.
- `sh build.sh` wraps the raw `guest.wasm` as `plugin.wasm` using `wasm-tools`. Before `python3 -B parity.py`, remove the old `target/github.wormation-plugin` and repack it per README → **Verify locally**. Parity reads that bundle and imports fixtures from `../../wormation` by default.
- Refresh `smoke.json` with `python3 -B parity.py --export-smoke smoke.json` when the versioned node kind or credential ID changes. `--marketplace` checks the committed flow against the installed release before export.
