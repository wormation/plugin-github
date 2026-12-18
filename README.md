# GitHub for Wormation

Two nodes call the GitHub REST API at `https://api.github.com` with your own
GitHub token:

- **GitHub** (`github.repository`) reads and changes one repository: metadata,
  branches, files, releases, issues, comments, labels, pull requests, workflow
  runs and workflow dispatch.
- **GitHub API** (`github.api`) reads the signed-in account and its rate limit,
  searches issues, pull requests and repositories, or sends a custom REST
  request to any path below `https://api.github.com`.

Version 1.1.0 keeps all 24 operations from 1.0.0 and adds contributor
instructions in `AGENTS.md`. It requires a Wormation server and worker fleet
with plugin protocol 0.3 and package-defined credentials. Version 1.0.0 was tested against Wormation
`ef011eb` (after v0.35.0) with SDK 0.2.0.

## Upgrading from 0.1.x

1.0.0 is a breaking release. It ships its own **GitHub access token**
credential and no longer accepts the core *GitHub API* (`githubApi`) or
generic HTTP credentials. Nodes saved with 0.1.x stay pinned to that version
and keep working. To upgrade a node, enable 1.1.0, open **Review plugin
upgrades** in the editor and select a GitHub access token credential. Other
settings carry over. The `issues`, `createIssue` and `pullRequests`
operations keep their names and output shape.

Automatic retries are disabled for both nodes. Use an explicit error branch
where a read should be retried.

## Connect and run

1. Verify the package SHA-256 against its release. Approve `api.github.com`
   and the **GitHub access token** credential type for the installed version.
   Review these grants again on upgrade.
2. Create a **GitHub access token** credential. Use a
   [fine-grained personal access token](https://docs.github.com/en/authentication/keeping-your-account-and-data-secure/managing-your-personal-access-tokens)
   limited to the selected repositories, with only the permissions your
   operations need. Examples: Issues read or write, Pull requests read or
   write, Contents read, Actions read or write, and Metadata read. Classic
   tokens and short-lived GitHub App installation tokens also work. **Test
   connection** calls `GET /rate_limit`, which does not use your quota. The
   worker injects the token. The plugin never sees it.
3. Import `smoke.json`, bind the credential and supply an item such as
   `{"owner":"octocat","repository":"Hello-World"}`. It makes one read with
   `per_page=1`. The GitHub Issues webhook remains a separate host trigger.

Authenticated requests get GitHub's
[authenticated rate limits](https://docs.github.com/en/rest/using-the-rest-api/rate-limits-for-the-rest-api):
5,000 REST requests per hour for a user token, compared with 60 per hour
without authentication. Search allows 30 requests per minute.

## Operations and output

Each input item sends one request and returns one item:

```json
{"status": 200, "headers": {"link": "…"}, "body": […],
 "rateLimit": {"limit": 5000, "remaining": 4998, "used": 2, "reset": 1767225600, "resource": "core"}}
```

`rateLimit` comes from the `X-RateLimit-*` response headers and is omitted
when GitHub sends none. Pages are not fetched automatically. Add ordered
query pairs such as `state=open`, `per_page=25` and `page=2`, then read the
`link` header for the next page. **Get file or directory** also returns the
decoded UTF-8 file in `text` when GitHub returns base64 content.

Operations that take a number read `{{ $json.number }}` by default. Write
operations send the JSON payload as written, for example
`{"title":"Investigate","labels":["bug"]}` for **Create issue** or
`{"ref":"main","inputs":{}}` for **Run workflow**. A custom request accepts a
path beginning with `/`, such as `/user/repos` or
`/repos/octo/demo/issues/1/reactions`. Absolute URLs, dot segments, `?`, `#`
and backslashes are rejected. Put query parameters in the query pairs.

Failures name their cause. A 401 means the token is invalid or revoked. A 403
or 429 is reported as a rate limit only when GitHub says so, with the reset
time or `Retry-After` delay. Any other 403 reports the token permissions
GitHub requires, if it sends them. A 404 can also mean that the repository is
private or hidden from the token. Check the repository before retrying an
uncertain write. Bodies over 10 MiB and batches over 1,024 items are
rejected, and the deadline and total output budget span the batch.

## Verify locally

With the Rust `wasm32-unknown-unknown` target and `wasm-tools` installed:

```sh
cargo fmt --check
cargo clippy --locked --all-targets -- -D warnings
cargo test --locked
sh build.sh
rm -f target/github.wormation-plugin
wormation-server plugin pack --manifest manifest.toml --component plugin.wasm --output target/github.wormation-plugin
python3 -B parity.py --wormation ../../wormation --previous path/to/github-0.1.0.wormation-plugin
```

Build the matching debug server and run
`python3 crates/plugin-host/fixtures/mock_worker.py` in core first. The
fixture uses Docker, the core UI's Buf CLI and a loopback-only worker. It
checks every operation, the credential test, failure classification, approval
withdrawal and tenant isolation. With `--previous`, it also checks that a
0.1.0 node stays pinned and that the upgrade review asks for a new credential.
Use `--export-smoke smoke.json` to refresh the smoke flow and `--marketplace`
to install and check the published release.

Releases use the [Wormation release action](https://github.com/wormation/plugin-release-action) on version tags matching the package manifest.
