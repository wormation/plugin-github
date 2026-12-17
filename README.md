# GitHub for Wormation

`github.repository` lists issues, creates issues and lists pull requests on
`https://api.github.com`. It requires a server, worker fleet and packaging
CLI **newer than v0.32.0** with the `github-api` capability and protocol
0.3 enabled. Tested against Wormation `8f82701` with SDK 0.2.0.

## Connect and run

1. Verify the package SHA-256 against its release. Approve `api.github.com`,
   HTTP credential access and the `github-api` operation for the installed
   `github.repository` version. Review these grants again on upgrade.
2. Create a GitHub API credential (`githubApi`) with base URL
   `https://api.github.com`. Limit the token to the selected repositories.
   Grant Issues read for listing, Issues write for creation and Pull requests
   read for listing PRs. Compatible origin-bound HTTP credentials such as
   HTTP Bearer also work. The worker injects authentication.
3. Import `smoke.json`, bind the GitHub credential and supply an item such as
   `{"owner":"octocat","repository":"Hello-World"}`. This makes one read
   with `per_page=1`. The GitHub Issues webhook remains a separate host trigger.

The default `issues` operation may also return pull requests. Use
`pullRequests` to list only PRs. Add ordered query pairs such as `state=open`,
`per_page=25` and `page=2`. Each input returns one `{status, headers, body}`
item. Read `{{ $json.body[0].number }}` and inspect `{{ $json.headers.link }}`
for the next page. Pages are not fetched automatically.

For `createIssue`, set the JSON payload to e.g.
`{"title":"Investigate","labels":["bug"]}`. Each input sends one POST.
Check the repository before retrying an uncertain write. Check repository
visibility on 404 and the token permissions or rate limit on 403/429.
Keep custom API roots, batches over 1,024 items and bodies over 10 MiB native.
The deadline and total output budget span the batch.

## Verify locally

With the Rust `wasm32-unknown-unknown` target and `wasm-tools` installed:

```sh
cargo fmt --check
cargo clippy --locked --all-targets -- -D warnings
cargo test --locked
sh build.sh
wormation-server plugin pack --manifest manifest.toml --component plugin.wasm --output target/github.wormation-plugin
python3 -B parity.py --wormation ../../wormation
```

Build the matching debug server and run
`python3 crates/plugin-host/fixtures/mock_worker.py` in core first. The
fixture uses Docker, the core UI's Buf CLI and a loopback-only worker.
Use `--bundle PATH --export-smoke smoke.json` for a CI candidate.
Add `--migration` once the core replacement catalog pins that build to
exercise editor and MCP replacement, publication, rebinding, rollback and
the active trigger registration. `--marketplace` checks a published asset.

Releases use the [Wormation release action](https://github.com/wormation/plugin-release-action) on version tags matching the package manifest.
