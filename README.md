# GitHub for Wormation

Two nodes call the GitHub REST API at `https://api.github.com` with your own
GitHub token:

- **GitHub** (`github.repository`) reads and changes one repository: metadata,
  branches, files, releases, issues, comments, labels, pull requests, workflow
  runs and workflow dispatch.
- **GitHub API** (`github.api`) reads the signed-in account and its rate limit,
  searches issues, pull requests and repositories, or sends a custom REST
  request to any path below `https://api.github.com`.

**2.0.0 changes the default output of both nodes.** It keeps all 24
operations and uses SDK 0.3.0 with the existing `guest-v3` protocol. The
server and all workers need plugin protocol 0.3 and package-defined credentials.

## Upgrading from 1.x

1. Install, approve and enable 2.0.0 separately. Keep the earlier package,
   grants and credentials enabled for pinned flows and queued runs.
2. In a draft, use **Review plugin upgrades** and select a GitHub access
   token approved for 2.0.0. To keep the 1.x output and item counts, enable
   **Raw data (full response)** (`useRawData: true`) on each upgraded node.
3. For direct data, leave the checkbox off. For **Get issue**, change
   `{{ $json.body.number }}` to `{{ $json.number }}` and
   `{{ $json.body.body }}` to `{{ $json.body }}`. For **List issues**, the
   next step now receives each issue separately. Remove any extra list
   splitting. Two issues can trigger two downstream writes; an empty list
   skips downstream actions.
4. Save, reopen and test the draft with reads. Check mappings, counts and
   write targets before publishing. To roll back, restore the previous flow
   version and publish it again. Check GitHub before replaying any write
   whose outcome is uncertain.

## Upgrading from 0.1.x

Since 1.0.0 the plugin ships its own **GitHub access token**
credential and no longer accepts the core *GitHub API* (`githubApi`) or
generic HTTP credentials. Create or select the new credential during upgrade.
The `issues`, `createIssue` and `pullRequests` operations keep their names.
Follow the output migration above when upgrading to 2.0.0.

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

Each input item sends one request. By default (`useRawData` omitted or
`false`), a JSON object becomes one item. GitHub fields such as `body`,
`state`, `headers` and `status` remain intact. Search returns one object
with `items` and `total_count`. A top-level list (including a directory)
returns one item per entry in order, preserving duplicates and input links.
`[]` returns zero items. A null response or empty 204 returns one `{}`.
Scalars and non-object list entries use `value`; for example,
`[2,null,[3]]` becomes `[{"value":2},{"value":null},{"value":[3]}]`.

Enable **Raw data (full response)** for one item per successful input, even
when the body is `[]`. Both nodes require a literal boolean for this setting.
It leaves the outgoing JSON payload unchanged. Example:

```json
{"status": 200, "headers": {"link": "…"}, "body": [{"number":42,"body":"Details","state":"open"}],
 "rateLimit": {"limit": 5000, "remaining": 4998, "used": 2, "reset": 1767225600, "resource": "core"}}
```

`rateLimit` comes from the `X-RateLimit-*` response headers and is omitted
when GitHub sends none. Pages are not fetched automatically. Add ordered
query pairs such as `state=open`, `per_page=25` and `page=2`, then read the
`link` header for the next page in full mode. **Get file or directory**
exposes GitHub's base64 `content` directly by default. Enable full mode to
read decoded UTF-8 in `{{ $json.text }}`; the original file object remains
in `{{ $json.body }}`. Binary content that cannot decode as UTF-8 has no `text`.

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
uncertain write. Bodies over 10 MiB and batches over 1,024 inputs are
rejected. The deadline and output limits span all batch windows. Exceeding
100,000 items or 16 MiB of serialized output fails the execution. Lower
worker limits still apply.

## Verify locally

With the Rust `wasm32-unknown-unknown` target and `wasm-tools` installed:

```sh
cargo fmt --check
cargo clippy --locked --all-targets -- -D warnings
cargo test --locked
sh build.sh
rm -f target/github.wormation-plugin
wormation-server plugin pack --manifest manifest.toml --component plugin.wasm --output target/github.wormation-plugin
wasm-tools component wit plugin.wasm
python3 -B parity.py
```

Build the matching debug server and run
`python3 crates/plugin-host/fixtures/mock_worker.py` in core first. The
fixture uses Docker, the core UI's Buf CLI and a loopback-only worker. It
checks every operation, the credential test, failure classification, approval
withdrawal, tenant isolation, saved output settings, linked downstream items
and the imported smoke flow. Check for `export wormation:node/node@0.3.0`.
Use `--export-smoke smoke.json` to refresh the pins after a build or
`--marketplace` to install and check the published release. Optional checks:

```sh
python3 -B parity.py --baseline path/to/github-1.1.0.wormation-plugin --previous path/to/github-0.1.0.wormation-plugin
```

`--baseline` compares the 1.1.0 envelope with full mode and tests an upgrade
and rollback in a draft. `--previous` checks the 0.1.0 pin, credential change
and Issues trigger registration.

Releases use the [Wormation release action](https://github.com/wormation/plugin-release-action) on version tags matching the package manifest.
