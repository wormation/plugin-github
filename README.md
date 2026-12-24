# GitHub for Wormation

Two nodes call the GitHub API with your own GitHub token:

- **GitHub** (`github.repository`) works with one repository: issues, pull
  requests and reviews, files, branches, commits and tags, labels and
  milestones, releases, Actions, deployments, security alerts and webhooks.
- **GitHub API** (`github.api`) covers your account and notifications, search,
  organizations and teams, organization projects, users, gists and GraphQL. It
  also sends a custom REST request to any API path.

Both use github.com by default. For GitHub Enterprise, choose the matching
credential type.

Choose a **Resource**, such as **Pull requests**, then one of its operations
under **Operation**. Both lists are searchable, for example with "PR".

**3.1.0 adds 163 operations**, for 187 in total. It also adds form fields for
common writes, automatic paging, GraphQL and more detailed validation errors.
Existing operations and output stay the same. The **API base URL** setting is
gone from the node: the credential now determines the address.

**3.0.0 added the Resource setting.** Use Wormation 0.53.0 or later for the
packer, server, workers and Admin UI, with plugin protocol 0.3 active.

## Upgrading from 2.x

Installed 2.x nodes stay on their version. Keep that version enabled for
pinned flows and queued runs.

1. Install, approve and enable 3.1.0 separately. Create a new **GitHub access
   token** credential. Credentials from 2.x can't be reused, because 3.1.0 also
   accepts GitHub Enterprise addresses.
2. In a draft, use **Review plugin upgrades** and select the credential.
   Choose the **Resource** for each node. Keep the operation and other settings.

   | Operation (`operation`) | Resource | Stored `resource` |
   |---|---|---|
   | `issues`, `getIssue`, `createIssue`, `updateIssue`, `listIssueComments`, `createIssueComment`, `addLabels` | Issues | `issues` (default) |
   | `pullRequests`, `getPullRequest`, `createPullRequest`, `listPullRequestFiles`, `listPullRequestReviews` | Pull requests | `pulls` |
   | `getRepository`, `listBranches`, `getContents` | Repository | `repository` |
   | `listReleases`, `getLatestRelease` | Releases | `releases` |
   | `listWorkflowRuns`, `dispatchWorkflow` | Actions | `actions` |
   | `getAuthenticatedUser`, `getRateLimit` | Account | `account` (default) |
   | `searchIssues`, `searchRepositories` | Search | `search` |
   | `request` | Custom request | `custom` |

   Without a resource the default **Issues** applies. For an operation outside
   Issues or Account, the review then shows **Blocked** with "Validate the
   complete draft and check required capabilities before applying". Select the
   matching resource and review again. If the review says "Remove or map
   baseUrl", delete `baseUrl` from the node's settings. Saving such a draft directly fails with
   "choose a valid operation for resource".
3. For a custom `DELETE` request, also enable **Confirm DELETE request**
   (`"confirm":true`). It applies to every input item. Without it the node
   fails before sending anything. Changing the method clears it.
4. Save, reopen and test the draft with reads before publishing. To roll back,
   restore the previous flow version and publish it again. Check GitHub before
   replaying any write whose outcome is uncertain.

## Upgrading from 1.x

Follow the steps above. The default output also changed in 2.0.0. To keep the
1.x output and item counts, enable **Raw data (full response)**
(`useRawData: true`) on each upgraded node.

For direct data, leave the checkbox off. For **Get issue**, change
`{{ $json.body.number }}` to `{{ $json.number }}` and `{{ $json.body.body }}`
to `{{ $json.body }}`. For **List issues**, the next step now receives each
issue separately. Remove any extra list splitting. Two issues can trigger two
downstream writes; an empty list skips downstream actions.

## Upgrading from 0.1.x

Since 1.0.0 the plugin ships its own **GitHub access token**
credential and no longer accepts the core *GitHub API* (`githubApi`) or
generic HTTP credentials. Create or select the new credential during upgrade.
The `issues`, `createIssue` and `pullRequests` operations keep their names.
Follow the resource and output steps above as well.

Automatic retries are disabled for both nodes. Use an explicit error branch
where a read should be retried.

## Connect and run

1. Verify the package SHA-256 against its release. Approve `api.github.com`
   and the credential types you need for the installed version.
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

### GitHub Enterprise

Create one of these credentials instead. They add the address of your enterprise,
so nodes never ask for a URL.

| Credential type | URL to enter | API used |
|---|---|---|
| **GitHub access token** | none | `https://api.github.com` |
| **GitHub Enterprise Server access token** | `https://github.example.com` | `https://github.example.com/api/v3` |
| **GitHub Enterprise Cloud (ghe.com) access token** | `https://api.octocorp.ghe.com` | the same address |

If the server has a private network address, an installation administrator must
also allow it under **Admin settings → Network access**.

Enterprise Cloud on github.com uses the ordinary **GitHub access token**. Older
Enterprise Server versions lack some operations.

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
when GitHub sends none. Add ordered query pairs such as `state=open` or
`sort=updated` to filter a list. **Get file or directory**
exposes GitHub's base64 `content` directly by default. Enable full mode to
read decoded UTF-8 in `{{ $json.text }}`; the original file object remains
in `{{ $json.body }}`. Binary content that cannot decode as UTF-8 has no `text`.
**Get file as text** adds `text` in both modes and fails for directories, binary
files and files over 1 MB. **Get diff as text** returns `{"diff":"…"}`.

### More than one page

Set **Maximum pages** to 2–100 on a list, a search or a custom `GET` to combine
its pages. The node then asks for 100 results per page unless you set `per_page`,
and stops at the last page. If a later page fails, the whole input fails. One execution
sends at most 1,024 requests, so 100 pages work for up to 10 input items. Combined pages
can hold up to 10 MiB per input. In full mode, `pagesFetched` and `hasMore` show whether
the limit cut the list short. GitHub returns at most 1,000 results per search.

Searches and lists such as **List workflow runs** return one object with a list
inside. Enable **One item per result** to get one item per entry instead.

### Writes

Operations that take a number read `{{ $json.number }}` by default. Write
operations send the JSON payload as written, for example
`{"title":"Investigate","labels":["bug"]}` for **Create issue** or
`{"ref":"main","inputs":{}}` for **Run workflow**. Common settings also have
form fields, such as **Title**, **Labels** or **Merge method**. A filled field
overrides the same key in the payload, and an empty one is left out. To clear a
value, set it in the payload, for example `{"body":""}`.

- Operations named **Delete …** remove data permanently and need **Confirm
  permanent deletion**, which applies to every input item.
- **Create or update file** encodes the file text for you. To replace or delete a
  file, pass its current `sha` from **Get file or directory**.
- To commit several files at once, use **Create tree**, **Create commit from
  tree** and **Move branch to commit**.
- **Run workflow** returns the new run when **Return the new run** is set to Yes.

**Send GraphQL request** reaches features without a REST API, such as
Discussions. It returns the content of `data`. Any entry in `errors` fails the
input, even if GitHub also returned partial data. Pass values through the
variables instead of building them into the query.

A custom request accepts a
path beginning with `/`, such as `/user/repos` or
`/repos/octo/demo/issues/1/reactions`. Absolute URLs, dot segments, `?`, `#`
and backslashes are rejected. Put query parameters in the query pairs.

Failures name their cause. A 401 means the token is invalid or revoked. A 403
or 429 is reported as a rate limit only when GitHub says so, with the reset
time or `Retry-After` delay. Any other 403 reports the token permissions
GitHub requires, if it sends them. A 422 names the rejected fields. A 404 can also mean that the repository is
private or hidden from the token. Check the repository before retrying an
uncertain write. Bodies over 10 MiB and batches over 1,024 inputs are
rejected. The deadline and output limits span all batch windows. Exceeding
100,000 items or 16 MiB of serialized output fails the execution. Lower
worker limits still apply.

## Not supported

The host does not follow GitHub's redirects to other servers, so workflow logs, artifact
downloads and repository archives are unavailable. Release assets cannot be
uploaded because GitHub accepts them on a different host. Actions secrets must
be encrypted before sending, which this plugin does not do.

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
Add `--part 1/4` to `4/4` to run the cases in four parallel processes.
Use `--export-smoke smoke.json` to refresh the pins after a build or
`--marketplace` to install and check the published release. Optional checks:

```sh
python3 -B parity.py --baseline path/to/github-2.0.0.wormation-plugin --previous path/to/github-0.1.0.wormation-plugin
```

`--baseline` compares full output with 2.0.0 and tests upgrades and rollback
in drafts, including a missing resource. `--previous` checks the 0.1.0 pin, credential change
and Issues trigger registration.

To compare the operations and form fields with GitHub's documentation, download its
[OpenAPI description](https://github.com/github/rest-api-description) and run
`python3 -B check_api.py api.github.com.json`. Add `--missing issues` to list the
documented operations in a category that have no entry yet.

Releases use the [Wormation release action](https://github.com/wormation/plugin-release-action) on version tags matching the package manifest.
