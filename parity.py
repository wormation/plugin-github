"""Verify the installed GitHub package against an isolated GitHub REST fixture."""

import argparse
import base64
import hashlib
import json
import sys
from pathlib import Path

ORIGIN = "https://api.github.com"
TOKEN = "fixture-github-sentinel"
ITEM = {
    "owner": "octo",
    "repository": "demo",
    "number": 42,
    "labels": "Café & Co",
    "data": {"title": "Investigate", "labels": ["bug"]},
}
DIFF = "diff --git a/README.md b/README.md\n"
BODY = [
    {"number": 42, "title": "Investigate", "body": "Details", "state": "open"},
    {"number": 43, "body": None, "state": "closed"},
]
SEARCH = {"items": BODY, "total_count": 2}
MIXED = [{"id": 1}, 2, None, [3], 2]
DIRECTORY = [{"type": "file", "name": "README.md"}, {"type": "dir", "name": "docs"}]
FILE = "Café\n"
FILE_BODY = {"encoding": "base64", "content": base64.encodebytes(FILE.encode()).decode()}
LINK = '<https://api.github.com/repos/octo/demo/issues?page=3>; rel="next"'
RESET = 1767225600
RATE = {
    "X-RateLimit-Limit": "5000",
    "X-RateLimit-Remaining": "4999",
    "X-RateLimit-Used": "1",
    "X-RateLimit-Reset": str(RESET),
    "X-RateLimit-Resource": "core",
}
REPO = {"owner": "{{ $json.owner }}", "repository": "{{ $json.repository }}"}
NUMBER = dict(REPO, number="{{ $json.number }}")
LIST = dict(
    REPO,
    resource="issues", operation="issues",
    query=[
        {"name": "state", "value": "open"},
        {"name": "labels", "value": "{{ $json.labels }}"},
        {"name": "per_page", "value": "1"},
        {"name": "page", "value": "2"},
    ],
)
P = "/repos/octo/demo"
# credential type, URL, connection test, REST root, GraphQL path
ENTERPRISE = [
    ("GitHub Enterprise Server access token", "https://github.example.com", "/api/v3/meta", "/api/v3", "/api/graphql"),
    ("GitHub Enterprise Cloud (ghe.com) access token", "https://api.octocorp.ghe.com", "/meta", "", "/graphql"),
]


def smoke(kind, recipe):
    return {
        "format": 1,
        "variables": {},
        "flows": [
            {
                "key": "210e5784-2753-4f36-9ce1-712e7ab53c28",
                "name": "GitHub · list issues",
                "credentials": [{"type": recipe, "name": "GitHub smoke account"}],
                "settings": {"tags": ["node-smoke-test"]},
                "definition": {
                    "edges": [{"from": "start", "to": "read"}],
                    "nodes": [
                        {"id": "start", "type": "trigger.start", "position": {"x": 0, "y": 0}, "config": {}},
                        {
                            "id": "read",
                            "type": kind,
                            "position": {"x": 270, "y": 0},
                            "config": {
                                "resource": "issues", "operation": "issues",
                                "useRawData": False,
                                "credential": "rustmation:credential:0",
                                "owner": "{{ $json.owner }}",
                                "repository": "{{ $json.repository }}",
                                "query": [{"name": "per_page", "value": "1"}],
                            },
                        },
                    ],
                },
            }
        ],
    }


def deny_retry(call, node, config):
    flow = call("FlowService/CreateFlow", name="Retry rejection")["flow"]
    (start,) = flow["nodes"]
    flow.update(
        nodes=[
            start,
            {"id": "step", "type": node, "configJson": json.dumps(config), "settings": {"retry": {"maxAttempts": 2}}},
        ],
        edges=[{"from": start["id"], "to": "step"}],
    )
    try:
        call("FlowService/SaveFlow", flow=flow, expectedDraftVersion=flow["draftVersion"])
    except RuntimeError as err:
        assert "retry" in str(err).lower(), err
    else:
        raise AssertionError("accepted automatic retries for a GitHub node")


def released(config):
    """The same settings as saved before 3.0.0 added a resource."""
    return {key: value for key, value in config.items() if key != "resource"}


def deny_mismatch(call, kinds, credential):
    """Submit invalid selector pairs directly, bypassing the form."""
    for kind, selectors in [
        ("repo", {"resource": "pulls", "operation": "createIssue"}),
        ("repo", {"operation": "getPullRequest"}),
        ("repo", {"resource": "pulls"}),
        ("repo", {"resource": "{{ $json.resource }}", "operation": "issues"}),
        ("api", {"operation": "request"}),
    ]:
        flow = call("FlowService/CreateFlow", name="Mismatched operation")["flow"]
        (start,) = flow["nodes"]
        config = dict(NUMBER, credential=credential, **selectors)
        flow.update(
            nodes=[start, {"id": "step", "type": kinds[kind], "configJson": json.dumps(config)}],
            edges=[{"from": start["id"], "to": "step"}],
        )
        try:
            call("FlowService/SaveFlow", flow=flow, expectedDraftVersion=flow["draftVersion"])
        except RuntimeError as err:
            assert "choose a valid operation for resource" in str(err), err
        else:
            raise AssertionError(f"accepted {selectors}")


def review_upgrades(call, kind, account, baseline):
    """Review 2.0.0 drafts with and without the new resource."""
    old_kind, old_account = baseline
    for name, config, resource in [
        ("issue", dict(NUMBER, operation="getIssue"), None),
        ("issue with former base URL", dict(NUMBER, operation="getIssue", baseUrl=ORIGIN), None),
        ("pull request without resource", dict(NUMBER, operation="getPullRequest"), None),
        ("pull request", dict(NUMBER, operation="getPullRequest"), "pulls"),
    ]:
        flow = call("FlowService/CreateFlow", name="GitHub upgrade")["flow"]
        (start,) = flow["nodes"]
        flow.update(
            nodes=[start, {"id": "read", "type": old_kind, "configJson": json.dumps(dict(config, credential=old_account))}],
            edges=[{"from": start["id"], "to": "read"}],
        )
        flow = save_and_reopen(call, flow)
        target = dict(config, credential=account, **({"resource": resource} if resource else {}))
        review = call("FlowService/ReviewPluginUpgrade", flow=flow, selection=[{
            "nodeId": "read", "source": old_kind, "target": kind, "configJson": json.dumps(target),
        }])
        (diagnostic,) = review["diagnostics"]
        print("review", name, "->", diagnostic["status"], diagnostic.get("reasons", []), flush=True)
        assert (diagnostic["status"] == "Ready") == (
            name not in ("pull request without resource", "issue with former base URL")), diagnostic
        if "baseUrl" in config:
            assert diagnostic["reasons"] == ["Remove or map baseUrl"], diagnostic
        if resource:
            original = flow["nodes"]
            published = call("VersionService/PublishFlow", flowId=flow["id"], expectedDraftVersion=flow["draftVersion"],
                             expectedPublishedVersion=flow.get("publishedVersion", "0"))["flow"]
            (patch,) = review["patch"]
            published["nodes"][1].update(type=kind, configJson=patch["configJson"])
            upgraded = save_and_reopen(call, published)
            assert run_draft(call, upgraded, [ITEM], "read")
            restored = call("VersionService/RestoreVersion", flowId=flow["id"], version=flow["draftVersion"],
                            expectedDraftVersion=upgraded["draftVersion"])["flow"]
            assert restored["nodes"] == original


def active_trigger_flow(call, kind, credential):
    """Publish and activate an Issues trigger feeding a pinned action."""
    flow = call("FlowService/CreateFlow", name="GitHub issue delivery")["flow"]
    trigger = {"path": "github/issues", "repositories": "octo/demo", "actions": "opened"}
    action = {
        "operation": "pullRequests",
        "owner": "octo",
        "repository": "demo",
        "credential": credential,
        "query": [{"name": "head", "value": "octo:fix-{{ $json.issue.number }}"}],
    }
    flow.update(
        nodes=[
            {"id": "issues", "type": "trigger.githubIssues", "configJson": json.dumps(trigger)},
            {"id": "step", "type": kind, "configJson": json.dumps(action)},
        ],
        edges=[{"from": "issues", "to": "step"}],
    )
    saved = call("FlowService/SaveFlow", flow=flow, expectedDraftVersion=flow["draftVersion"])["flow"]
    version = saved["draftVersion"]
    call("VersionService/PublishFlow", flowId=flow["id"], expectedDraftVersion=version,
         expectedPublishedVersion=saved.get("publishedVersion", "0"))
    call("VersionService/SetFlowActive", flowId=flow["id"], enabled=True, expectedPublishedVersion=version)

    def generation():
        return call.sql(
            f"SELECT generation FROM trigger_registrations WHERE flow_id='{flow['id']}' "
            "AND node_id='issues' AND kind='github_issues'"
        )

    generation.before = generation()
    assert generation.before
    return flow["id"], version, generation


# name, kind ("repo" or "api"), config, items, expected (method, path) or None, succeeds, error fragment
CASES = [
    ("list", "repo", LIST, 1, ("GET", P + "/issues?state=open&labels=Caf%C3%A9+%26+Co&per_page=1&page=2"), True, None),
    ("repository", "repo", dict(REPO, resource="repository", operation="getRepository"), 1, ("GET", P), True, None),
    ("branches", "repo", dict(REPO, resource="repository", operation="listBranches"), 1, ("GET", P + "/branches"), True, None),
    ("contents", "repo", dict(REPO, resource="repository", operation="getContents", path="docs/read me.md"), 1,
     ("GET", P + "/contents/docs/read%20me.md"), True, None),
    ("releases", "repo", dict(REPO, resource="releases", operation="listReleases"), 1, ("GET", P + "/releases"), True, None),
    ("latest", "repo", dict(REPO, resource="releases", operation="getLatestRelease"), 1, ("GET", P + "/releases/latest"), True, None),
    ("issue", "repo", dict(NUMBER, resource="issues", operation="getIssue"), 1, ("GET", P + "/issues/42"), True, None),
    ("create", "repo", dict(REPO, resource="issues", operation="createIssue", body="{{ $json.data }}"), 1, ("POST", P + "/issues"), True, None),
    ("update", "repo", dict(NUMBER, resource="issues", operation="updateIssue", body='{"state":"closed"}'), 1,
     ("PATCH", P + "/issues/42"), True, None),
    ("comments", "repo", dict(NUMBER, resource="issues", operation="listIssueComments"), 1, ("GET", P + "/issues/42/comments"), True, None),
    ("comment", "repo", dict(NUMBER, resource="issues", operation="createIssueComment", body='{"body":"Thanks"}'), 1,
     ("POST", P + "/issues/42/comments"), True, None),
    ("labels", "repo", dict(NUMBER, resource="issues", operation="addLabels", body='{"labels":["bug"]}'), 1,
     ("POST", P + "/issues/42/labels"), True, None),
    ("pulls", "repo", dict(REPO, resource="pulls", operation="pullRequests", query=[{"name": "base", "value": "main"}]), 1,
     ("GET", P + "/pulls?base=main"), True, None),
    ("pull", "repo", dict(NUMBER, resource="pulls", operation="getPullRequest"), 1, ("GET", P + "/pulls/42"), True, None),
    ("open pull", "repo", dict(REPO, resource="pulls", operation="createPullRequest", body='{"title":"x","head":"f","base":"main"}'), 1,
     ("POST", P + "/pulls"), True, None),
    ("files", "repo", dict(NUMBER, resource="pulls", operation="listPullRequestFiles"), 1, ("GET", P + "/pulls/42/files"), True, None),
    ("reviews", "repo", dict(NUMBER, resource="pulls", operation="listPullRequestReviews"), 1, ("GET", P + "/pulls/42/reviews"), True, None),
    ("runs", "repo", dict(REPO, resource="actions", operation="listWorkflowRuns"), 1, ("GET", P + "/actions/runs"), True, None),
    ("dispatch", "repo", dict(REPO, resource="actions", operation="dispatchWorkflow", workflow="ci.yml", body='{"ref":"main"}'), 1,
     ("POST", P + "/actions/workflows/ci.yml/dispatches"), True, None),
    ("user", "api", {}, 1, ("GET", "/user"), True, None),
    ("rate", "api", {"resource": "account", "operation": "getRateLimit"}, 1, ("GET", "/rate_limit"), True, None),
    ("search", "api", {"resource": "search", "operation": "searchIssues", "search": "repo:{{ $json.owner }}/{{ $json.repository }} is:open"}, 1,
     ("GET", "/search/issues?q=repo%3Aocto%2Fdemo+is%3Aopen"), True, None),
    ("search repos", "api", {"resource": "search", "operation": "searchRepositories", "search": "topic:wormation-plugin"}, 1,
     ("GET", "/search/repositories?q=topic%3Awormation-plugin"), True, None),
    ("custom", "api", {"resource": "custom", "operation": "request", "method": "PUT",
                       "path": "/user/starred/{{ $json.owner }}/{{ $json.repository }}", "body": ""}, 1,
     ("PUT", "/user/starred/octo/demo"), True, None),
    ("custom get", "api", {"resource": "custom", "operation": "request", "path": "/orgs/acme/repos",
                           "query": [{"name": "type", "value": "public"}]}, 1,
     ("GET", "/orgs/acme/repos?type=public"), True, None),
    ("delete", "api", {"resource": "custom", "operation": "request", "method": "DELETE", "confirm": True,
                       "path": "/user/starred/octo/demo"}, 2, ("DELETE", "/user/starred/octo/demo"), True, None),
    ("form fields", "repo", dict(REPO, resource="issues", operation="createIssue", title="{{ $json.data.title }}",
                                 content="Details", labels="{{ $json.data.labels }}", assignees="octocat, hubot"), 1,
     ("POST", P + "/issues"), True, None),
    ("merge", "repo", dict(NUMBER, resource="pulls", operation="mergePullRequest", mergeMethod="squash"), 1,
     ("PUT", P + "/pulls/42/merge"), True, None),
    ("diff", "repo", dict(NUMBER, resource="pulls", operation="getPullRequestDiff"), 1, ("GET", P + "/pulls/42"), True, None),
    ("file text", "repo", dict(REPO, resource="repository", operation="getFileText", path="docs/read me.md"), 1,
     ("GET", P + "/contents/docs/read%20me.md"), True, None),
    ("write file", "repo", dict(REPO, resource="repository", operation="writeFile", path="notes/#1.md", fileText=FILE,
                                commitMessage="Add {{ $json.number }}", targetBranch="main"), 1,
     ("PUT", P + "/contents/notes/%231.md"), True, None),
    ("delete branch", "repo", dict(REPO, resource="commits", operation="deleteBranch", branch="fix/{{ $json.number }}",
                                   confirm=True), 2, ("DELETE", P + "/git/refs/heads/fix/42"), True, None),
    ("unconfirmed branch", "repo", dict(REPO, resource="commits", operation="deleteBranch", branch="fix"), 1, None, False,
     "confirm"),
    ("split search", "api", {"resource": "search", "operation": "searchIssues", "search": "is:open", "splitItems": True}, 1,
     ("GET", "/search/issues?q=is%3Aopen"), True, None),
    ("graphql", "api", {"resource": "graphql", "operation": "graphql", "document": "query { viewer { login } }",
                        "variables": '{"number":"{{ $json.number }}"}'}, 1, ("POST", "/graphql"), True, None),
    ("graphql error", "api", {"resource": "graphql", "operation": "graphql", "document": "query { x }"}, 1,
     ("POST", "/graphql"), False, "Could not resolve"),
    ("rejected", "repo", dict(REPO, resource="issues", operation="createIssue"), 1, ("POST", None), False,
     "title: missing_field"),
    ("pages", "repo", dict(REPO, resource="issues", operation="issues", pages="5"), 1, ("GET", None), True, None),
    ("all pages", "repo", dict(REPO, resource="issues", operation="issues", pages="100"), 1, ("GET", None), True, None),
    ("too many pages", "repo", dict(REPO, resource="issues", operation="issues", pages="100"), 11, None, False, "1024 requests"),
    ("unconfirmed", "api", {"resource": "custom", "operation": "request", "method": "DELETE",
                            "path": "/user/starred/octo/demo"}, 1, None, False, "confirm"),
    ("absolute", "api", {"resource": "custom", "operation": "request", "path": "https://evil.example/x"}, 1, None, False, "relative"),
    ("traversal", "api", {"resource": "custom", "operation": "request", "path": "/repos/../user"}, 1, None, False, "dot segments"),
    ("missing owner", "repo", dict(LIST, owner=""), 1, None, False, "owner"),
    ("dot", "repo", dict(LIST, repository=".."), 1, None, False, "dot segments"),
    ("bad number", "repo", dict(NUMBER, resource="issues", operation="getIssue", number="abc"), 1, None, False, "number"),
    ("malformed", "repo", dict(REPO, resource="issues", operation="createIssue", body="{"), 1, None, False, "JSON"),
    ("wrong base", "repo", dict(LIST, baseUrl="https://other.invalid"), 1, None, False, "Enterprise credential"),
    ("revoked", "repo", LIST, 1, ("GET", None), False, "rejected the credential"),
    ("exhausted", "repo", LIST, 1, ("GET", None), False, "resets at 2026-01-01T00:00:00Z"),
    ("secondary", "api", {}, 1, ("GET", None), False, "retry after 60 seconds"),
    ("denied", "repo", dict(REPO, resource="issues", operation="createIssue"), 1, ("POST", None), False, "issues=write"),
    ("missing", "repo", LIST, 1, ("GET", None), False, "private or hidden"),
    ("invalid", "repo", LIST, 1, ("GET", None), False, None),
    ("boundary", "repo", LIST, 1, ("GET", None), True, None),
    ("oversize", "repo", LIST, 1, ("GET", None), False, None),
    ("batch", "repo", LIST, 16, ("GET", None), True, None),
    ("full list", "repo", dict(LIST, useRawData=True), 1, ("GET", None), True, None),
    ("full file", "repo", dict(REPO, resource="repository", operation="getContents", path="docs/read me.md", useRawData=True), 1,
     ("GET", P + "/contents/docs/read%20me.md"), True, None),
    ("directory", "repo", dict(REPO, resource="repository", operation="getContents", path=""), 1, ("GET", P + "/contents"), True, None),
    ("empty", "repo", dict(LIST, useRawData=False), 1, ("GET", None), True, None),
    ("full empty", "repo", dict(LIST, useRawData=True), 1, ("GET", None), True, None),
    ("full dispatch", "repo", dict(REPO, resource="actions", operation="dispatchWorkflow", workflow="ci.yml",
                                    body='{"ref":"main"}', useRawData=True), 1,
     ("POST", P + "/actions/workflows/ci.yml/dispatches"), True, None),
    ("mixed", "api", {"resource": "custom", "operation": "request", "path": "/mixed"}, 1, ("GET", "/mixed"), True, None),
    ("full mixed", "api", {"resource": "custom", "operation": "request", "path": "/mixed", "useRawData": True}, 1,
     ("GET", "/mixed"), True, None),
    ("bad flag", "repo", dict(LIST, useRawData="false"), 1, None, False, "useRawData"),
    ("null flag", "api", {"useRawData": None}, 1, None, False, "useRawData"),
    ("full failure", "api", {"useRawData": True}, 1, ("GET", "/user"), False, "rate limit exhausted"),
    ("lost write", "repo", dict(REPO, resource="issues", operation="createIssue", body='{"title":"once"}'), 2,
     ("POST", P + "/issues"), False, None),
    ("too many", "api", {"resource": "custom", "operation": "request", "path": "/large"}, 16, ("GET", "/large"), False, "100,000"),
    ("reflect", "api", {}, 1, ("GET", "/user"), True, None),
    ("full reflect", "api", {"useRawData": True}, 1, ("GET", "/user"), True, None),
]


def save_and_reopen(call, flow):
    saved = call("FlowService/SaveFlow", flow=flow, expectedDraftVersion=flow["draftVersion"])["flow"]
    reopened = call("FlowService/GetFlow", id=flow["id"])["flow"]
    assert saved["nodes"] == reopened["nodes"]
    return reopened


def run_draft(call, flow, inputs, node="mapped"):
    run = call("RunService/StartRun", flowId=flow["id"], draft=flow, inputJson=json.dumps(inputs))["runId"]
    call("RunService/WatchRun", runId=run)
    status = call("RunService/GetRun", runId=run)["state"]["run"]
    assert status["status"] == "succeeded", status.get("error")
    data = call("RunService/GetNodeData", runId=run, nodeId=node, side="DATA_SIDE_OUTPUT")
    return json.loads(data.get("itemsJson") or "[]")


def mapping(start, raw):
    root = "$json.body" if raw else "$json"
    return json.dumps({"keepOnlySet": True, "assignments": [
        {"name": "number", "value": "{{ " + root + ".number }}"},
        {"name": "note", "value": "{{ " + root + ".body }}"},
        {"name": "source", "value": "{{ $('" + start + "').linked().repository }}"},
    ]})


def downstream(call, kind, account, calls, state, baseline):
    """Run both output modes through saved drafts and a linked Edit Fields node."""
    flow = call("FlowService/CreateFlow", name="GitHub response items")["flow"]
    start = flow["nodes"][0]["id"]
    config = dict(NUMBER, resource="issues", operation="getIssue", credential=account)
    flow["nodes"].extend([
        {"id": "read", "type": kind, "configJson": json.dumps(config)},
        {"id": "mapped", "type": "core.set", "configJson": mapping(start, True)},
    ])
    flow["edges"] = [{"from": start, "to": "read"}, {"from": "read", "to": "mapped"}]
    expected = [{"number": 42, "note": "Details", "source": "demo"}]
    calls.clear()
    if baseline:
        old_kind, old_account = baseline
        old_config = released(dict(config, credential=old_account, useRawData=True))
        config["useRawData"] = True
        flow["nodes"][1].update(type=old_kind, configJson=json.dumps(old_config))
        original = save_and_reopen(call, flow)
        assert run_draft(call, original, [ITEM]) == expected and len(calls) == 1
        calls.clear()
        flow = call("VersionService/PublishFlow", flowId=flow["id"], expectedDraftVersion=original["draftVersion"],
                    expectedPublishedVersion=original.get("publishedVersion", "0"))["flow"]
        review = call("FlowService/ReviewPluginUpgrade", flow=flow, selection=[{
            "nodeId": "read", "source": old_kind, "target": kind, "configJson": json.dumps(config),
        }])
        (patch,) = review["patch"]
        assert patch["target"] == kind and json.loads(patch["configJson"]) == config
        flow["nodes"][1].update(type=kind, configJson=patch["configJson"])
        assert not calls
    for raw in [True, False]:
        config["useRawData"] = raw
        flow["nodes"][1]["configJson"] = json.dumps(config)
        flow["nodes"][2]["configJson"] = mapping(start, raw)
        flow = save_and_reopen(call, flow)
        assert json.loads(flow["nodes"][1]["configJson"]) == config
        assert run_draft(call, flow, [ITEM]) == expected and len(calls) == 1
        calls.clear()

    state["mode"] = "linked"
    inputs = [dict(ITEM, repository=f"repo{i}") for i in range(16)]
    flow["nodes"][1]["configJson"] = json.dumps(dict(REPO, resource="issues", operation="issues", credential=account, useRawData=False))
    flow = save_and_reopen(call, flow)
    expected = [{"number": issue["number"], "note": issue["body"], "source": item["repository"]}
                for i, item in enumerate(inputs) for issue in BODY[:min(i, 2)]]
    assert run_draft(call, flow, inputs) == expected
    assert [c[1] for c in calls] == [f"/repos/octo/repo{i}/issues" for i in range(16)]
    calls.clear()
    assert run_draft(call, flow, inputs[:1]) == [] and len(calls) == 1
    calls.clear()
    state["mode"] = "ok"
    print("reopened both modes; verified 29 linked issues from 16 inputs and empty output", flush=True)
    if baseline:
        assert flow["publishedVersion"] == original["draftVersion"]
        restored = call("VersionService/RestoreVersion", flowId=flow["id"], version=original["draftVersion"],
                        expectedDraftVersion=flow["draftVersion"])["flow"]
        assert restored["nodes"] == original["nodes"] and not calls
        print("2.0.0 upgrade review, mapping migration and rollback without replay passed", flush=True)


def check(api, args):
    calls = []
    seen = []
    state = {"mode": "ok", "legacy": False}

    def respond(method, path, headers, raw):
        calls.append((method, path, headers.get("Content-Type"), raw))
        assert headers["x-fixture-origin"] == state.get("origin", ORIGIN), headers["x-fixture-origin"]
        assert headers["Authorization"] == "Bearer " + TOKEN, headers.get("Authorization")
        if state["legacy"]:
            return 200, BODY, {"Link": LINK}
        if "X-GitHub-Api-Version" not in headers:
            # Host-side pre-save credential test against the fixed test path.
            assert method == "GET" and path == state.get("test", "/rate_limit"), (method, path)
            seen.append(headers.get("User-Agent"))
            if state["mode"] == "revoked":
                return 401, {"message": "Bad credentials " + TOKEN}
            return 200, {"resources": {}}, RATE
        diff = state["mode"] == "diff"
        assert headers["Accept"] == ("application/vnd.github.diff" if diff else "application/vnd.github+json")
        assert headers["X-GitHub-Api-Version"] == "2022-11-28"
        assert headers["User-Agent"] in ("wormation-plugin-github/2.0.0", "wormation-plugin-github/3.1.0")
        mode = state["mode"]
        if mode == "diff":
            return 200, DIFF.encode()
        if mode in ("pages", "all pages"):
            # GitHub links to the numeric repository path.
            last = 100 if mode == "all pages" else 2
            page = len(calls)
            link = f'<{ORIGIN}/repositories/1/issues?per_page=100&page={page + 1}>; rel="next"'
            return 200, [{"page": page}] * 100, dict(RATE, **({"Link": link} if page < last else {}))
        if mode == "graphql":
            return 200, {"data": {"viewer": {"login": "octo"}}}
        if mode == "graphql error":
            return 200, {"data": None, "errors": [{"type": "NOT_FOUND", "message": "Could not resolve"}]}
        if mode == "rejected":
            return 422, {"message": "Validation Failed",
                         "errors": [{"resource": "Issue", "field": "title", "code": "missing_field"}]}
        if mode == "linked":
            index = int(path.split("/")[3].removeprefix("repo"))
            return 200, BODY[:min(index, 2)], RATE
        if mode == "collect" and len(calls) == 16:
            return 403, {"message": TOKEN}, {"X-RateLimit-Remaining": "0"}
        if mode in ("empty", "full empty"):
            return 200, [], RATE
        if mode in ("reflect", "full reflect"):
            return 200, {"login": TOKEN}, {"X-Echo": TOKEN}
        if mode == "lost write":
            return None, None
        if mode == "too many":
            # Only the cumulative count exceeds the limit, in the second window.
            return 200, [0] * 100000 if len(calls) == 16 else [0]
        if path == "/mixed":
            return 200, MIXED
        if mode == "revoked":
            return 401, {"message": "Bad credentials " + TOKEN}
        if mode in ("exhausted", "full failure"):
            return 403, {"message": TOKEN}, dict(RATE, **{"X-RateLimit-Remaining": "0", "X-RateLimit-Used": "5000"})
        if mode == "secondary":
            return 429, {"message": "secondary rate limit"}, {"Retry-After": "60"}
        if mode == "denied":
            return 403, {"message": "Resource not accessible"}, {"X-Accepted-GitHub-Permissions": "issues=write"}
        if mode == "missing":
            return 404, {"message": "Not Found"}
        if mode == "invalid":
            return 200, b"not-json"
        if mode in ["boundary", "oversize"]:
            return 200, json.dumps(BODY).encode().ljust(10 * 1024 * 1024 + int(mode == "oversize"))
        if method == "DELETE" or path.endswith("/dispatches"):
            return 204, b""
        if path.endswith("/contents"):
            return 200, DIRECTORY, RATE
        if method == "GET" and "/contents/" in path:
            return 200, FILE_BODY, RATE
        if path.startswith("/search/"):
            return 200, SEARCH, RATE
        if path.endswith("/issues/42"):
            return 200, BODY[0], RATE
        if path == P + "/issues?per_page=1":
            return 200, BODY[:1], RATE
        if method != "GET":
            return 201, BODY[0], RATE
        return 200, BODY, dict(RATE, Link=LINK)

    with api.tenant(respond) as call:
        if args.previous:
            old = api.install(call, args.previous)
            (old_kind,) = old["kinds"]
            call(
                "PluginService/SetPluginActivation",
                package="github",
                version=old["version"],
                installation=old["installation"],
                enabled=True,
                hosts=["api.github.com"],
                allowCredential=True,
                acknowledgeUnsigned=True,
                operations=[{"kind": old_kind, "operation": "github-api", "approved": True}],
            )
            forge = call(
                "CredentialService/CreateCredential",
                name="Core GitHub",
                type="githubApi",
                fields={"baseUrl": ORIGIN, "token": TOKEN},
            )["credential"]["id"]
            legacy_config = dict(LIST, credential=forge)
            pinned, published, generation = active_trigger_flow(call, old_kind, forge)
            state["legacy"] = True
            result = api.run(call, old_kind, legacy_config, [ITEM])
            assert result["status"] == "succeeded" and len(calls) == 1, result.get("error")
            state["legacy"] = False
            calls.clear()

        baseline = None
        if args.baseline:
            prior = api.install(call, args.baseline)
            assert prior["version"] == "2.0.0"
            previous_kind = next(k for k in prior["kinds"] if ".github.repository@" in k)
            previous_recipe = prior["credentialRequests"][0]["id"]
            call("PluginService/SetPluginActivation", package="github", version=prior["version"],
                 installation=prior["installation"], enabled=True, hosts=["api.github.com"],
                 approvedTypes=[previous_recipe], acknowledgeUnsigned=True)
            previous_account = call("CredentialService/CreateCredential", name="Prior token", type=previous_recipe,
                                    fields={"token": TOKEN})["credential"]["id"]
            baseline = previous_kind, previous_account
            result = api.run(call, previous_kind, released(dict(LIST, credential=previous_account, useRawData=True)), [ITEM])
            (legacy,) = json.loads(result["itemsJson"])
            assert legacy["body"] == BODY and legacy["headers"]["link"] == LINK and len(calls) == 1
            calls.clear()

        plugin = api.install(call, args.bundle, "wormation/plugin-github" if args.marketplace else None)
        assert plugin["version"] == "3.1.0"
        component = base64.b64decode(json.loads(args.bundle.read_bytes())["component"])
        if not args.marketplace:
            assert component == Path("plugin.wasm").read_bytes()
        digest = hashlib.sha256(component).hexdigest()
        assert all(k.endswith("@3.1.0:" + digest) for k in plugin["kinds"])
        kinds = {
            "repo": next(k for k in plugin["kinds"] if ".github.repository@" in k),
            "api": next(k for k in plugin["kinds"] if ".github.api@" in k),
        }
        recipes = {request["label"]: request["id"] for request in plugin["credentialRequests"]}
        assert len(recipes) == 3, recipes
        recipe = recipes["GitHub access token"]
        activation = {
            "package": "github",
            "version": plugin["version"],
            "installation": plugin["installation"],
            "enabled": True,
            "hosts": ["api.github.com"],
            "approvedTypes": list(recipes.values()),
            "acknowledgeUnsigned": True,
        }
        call("PluginService/SetPluginActivation", **activation)
        draft = smoke(kinds["repo"], recipe)
        if args.marketplace or not args.export_smoke:
            assert json.loads(Path("smoke.json").read_text()) == draft
        saved = call("CredentialService/CreateCredential", name="GitHub smoke account", type=recipe, fields={"token": TOKEN})
        assert TOKEN not in json.dumps(saved)
        account = saved["credential"]["id"]
        (smoke_id,) = call("VersionService/ImportBundle", bundleJson=json.dumps(draft))["flowIds"]
        imported = call("FlowService/GetFlow", id=smoke_id)["flow"]
        assert json.loads(imported["nodes"][1]["configJson"])["credential"] == account
        assert run_draft(call, imported, [ITEM], "read") == BODY[:1]
        assert [(c[0], c[1]) for c in calls] == [("GET", P + "/issues?per_page=1")]
        calls.clear()
        print("imported smoke draft executed with one authenticated read", flush=True)

        for mode, status in [("ok", "succeeded|"), ("revoked", "failed|")]:
            state["mode"] = mode
            calls.clear()
            job = call("CredentialService/TestCredential", id=account)["jobId"]

            def done(job=job):
                return call.sql(f"SELECT status FROM credential_jobs WHERE id='{job}'") in ("succeeded", "failed")

            api.cutover.ready(done)
            outcome = call.sql(f"SELECT status, error FROM credential_jobs WHERE id='{job}'")
            assert outcome.startswith(status) and TOKEN not in outcome, outcome
            assert [c[1] for c in calls] == ["/rate_limit"], calls
            print("credential test", mode, "->", outcome.split("|")[0], "user-agent:", seen[-1], flush=True)
        state["mode"] = "ok"

        for label, origin, test, root, graphql in ENTERPRISE:
            state.update(origin=origin, test=test)
            calls.clear()
            enterprise = call("CredentialService/CreateCredential", name=label, type=recipes[label],
                              fields={"origin": origin, "token": TOKEN})["credential"]["id"]
            job = call("CredentialService/TestCredential", id=enterprise)["jobId"]

            def tested(job=job):
                return call.sql(f"SELECT status FROM credential_jobs WHERE id='{job}'") in ("succeeded", "failed")

            api.cutover.ready(tested)
            assert call.sql(f"SELECT status FROM credential_jobs WHERE id='{job}'") == "succeeded"
            assert [c[1] for c in calls] == [test], calls
            calls.clear()
            state["mode"] = "pages"
            result = api.run(call, kinds["repo"], dict(REPO, credential=enterprise, pages="5"), [ITEM])
            assert result["status"] == "succeeded", result.get("error")
            state["mode"] = "graphql"
            result = api.run(call, kinds["api"], {"resource": "graphql", "operation": "graphql",
                             "document": "{ viewer { login } }", "credential": enterprise}, [ITEM])
            assert result["status"] == "succeeded", result.get("error")
            state["mode"] = "ok"
            assert [c[1] for c in calls] == [f"{root}{P}/issues?per_page=100", f"{root}{P}/issues?per_page=100&page=2", graphql], calls
            print(label, "->", origin + root, flush=True)
        del state["origin"], state["test"]

        calls.clear()
        for kind in kinds.values():
            deny_retry(call, kind, dict(REPO, credential=account))
        deny_mismatch(call, kinds, account)
        assert not calls
        if baseline:
            review_upgrades(call, kinds["repo"], account, baseline)
            assert [c[1] for c in calls] == [P + "/pulls/42"]
            calls.clear()
            listed = call("PluginService/ListPluginCredentials", package="github", version=plugin["version"])
            (candidate,) = [c for c in listed["candidates"] if c["id"] == previous_account]
            # Accepting URLs from Enterprise credentials changes the package's
            # destination policy, which the host compares for every type.
            assert "destination policy" in candidate["reason"], candidate
            assert not calls
            print("2.0.0 credential needs to be created again", flush=True)

        part, parts = args.part
        for name, kind, config, count, expected, ok, fragment in CASES[part - 1::parts]:
            state["mode"] = name
            calls.clear()
            result = api.run(call, kinds[kind], dict(config, credential=account), [ITEM] * count)
            text = json.dumps(result, ensure_ascii=False)
            assert TOKEN not in text, name
            assert result["status"] == ("succeeded" if ok else "failed"), (name, result.get("error"))
            pages = {"pages": 2, "all pages": 100}
            expected_calls = pages.get(name, 1 if name == "lost write" else count if expected else 0)
            assert len(calls) == expected_calls, (name, len(calls))
            if expected and expected[1]:
                assert all((c[0], c[1]) == expected for c in calls), (name, calls)
            if fragment:
                assert fragment in text, (name, result.get("error"))
            if expected and expected[0] != "GET" and name not in ("custom", "delete", "delete branch"):
                assert calls[0][2] == "application/json", (name, calls[0])
            if name in ("custom", "delete", "delete branch"):
                assert not calls[0][3] and calls[0][2] is None, calls[0]
            rows = json.loads(result.get("itemsJson") or "[]")
            if name == "create":
                assert json.loads(calls[0][3]) == ITEM["data"]
            sent = {
                "form fields": {"title": "Investigate", "body": "Details", "labels": ["bug"], "assignees": ["octocat", "hubot"]},
                "merge": {"merge_method": "squash"},
                "write file": {"content": base64.b64encode(FILE.encode()).decode(), "message": "Add 42", "branch": "main"},
                "graphql": {"query": "query { viewer { login } }", "variables": {"number": "42"}},
            }
            if name in sent:
                assert json.loads(calls[0][3]) == sent[name], (name, calls[0])
            if name in pages:
                suffix = lambda page: f"&page={page}" if page > 1 else ""
                assert [c[1] for c in calls] == [
                    f"{P}/issues?per_page=100{suffix(page)}" for page in range(1, pages[name] + 1)]
                # The API previews 50 rows, so check the stored output.
                stored = call.sql("SELECT item_count, items->0->>'page', items->-1->>'page' FROM node_run_outputs o "
                                  "JOIN runs r ON r.id=o.run_id WHERE o.node_id='step' ORDER BY r.created_at DESC LIMIT 1")
                assert stored == f"{pages[name] * 100}|1|{pages[name]}", (name, stored)
            if name == "full list":
                assert len(rows) == 1 and rows[0]["status"] == 200
                assert rows[0]["body"] == BODY and rows[0]["headers"]["link"] == LINK
                assert rows[0]["rateLimit"] == {
                    "limit": 5000, "remaining": 4999, "used": 1, "reset": RESET, "resource": "core"}
                if baseline:
                    for response in [legacy, rows[0]]:
                        response["headers"].pop("date", None)
                    assert rows[0] == legacy
            elif name == "full file":
                assert len(rows) == 1 and rows[0]["text"] == FILE and rows[0]["body"] == FILE_BODY
            elif name == "full dispatch":
                assert len(rows) == 1 and rows[0]["status"] == 204 and rows[0]["body"] is None
            elif name in ("full empty", "full mixed"):
                assert len(rows) == 1 and rows[0]["body"] == ([] if name == "full empty" else MIXED)
            elif name in ("reflect", "full reflect"):
                assert len(rows) == 1 and "login" in (rows[0]["body"] if name == "full reflect" else rows[0])
            elif ok:
                expected_rows = {
                    "issue": [BODY[0]], "contents": [FILE_BODY], "directory": DIRECTORY,
                    "dispatch": [{}], "delete": [{}] * count, "delete branch": [{}] * count,
                    "diff": [{"diff": DIFF}], "file text": [dict(FILE_BODY, text=FILE)], "split search": BODY,
                    "graphql": [{"viewer": {"login": "octo"}}],
                    "pages": [{"page": 1}] * 50, "all pages": [{"page": 1}] * 50, "search": [SEARCH], "search repos": [SEARCH], "empty": [],
                    "mixed": [{"id": 1}, {"value": 2}, {"value": None}, {"value": [3]}, {"value": 2}],
                }.get(name, BODY * count if expected[0] == "GET" else [BODY[0]])
                assert rows == expected_rows, (name, rows)
            print(name, len(calls), "requests", flush=True)
        state["mode"] = "collect"
        calls.clear()
        result = api.run(call, kinds["repo"], dict(LIST, credential=account), [ITEM] * 17, collect=True)
        assert TOKEN not in json.dumps(result) and len(calls) == 17
        assert json.loads(result["itemsJson"]) == BODY * 16
        (failure,) = result["failures"]
        assert "item 15:" in failure["error"] and "rate limit exhausted" in failure["error"]
        state["mode"] = "ok"
        calls.clear()
        downstream(call, kinds["repo"], account, calls, state, baseline)

        def withdraw():
            call("PluginService/SetPluginActivation", **dict(activation, approvedTypes=[]))

        result = api.resume_snapshot(
            call, kinds["repo"], dict(LIST, credential=account), [ITEM], before_resume=withdraw)
        assert result["status"] == "failed" and not calls and TOKEN not in json.dumps(result)
        call("PluginService/SetPluginActivation", **activation)
        print("withdrawn credential approval blocks a resumed run", flush=True)

        if args.previous:
            state["legacy"] = True
            result = api.run(call, old_kind, legacy_config, [ITEM])
            assert result["status"] == "succeeded" and len(calls) == 1, result.get("error")
            state["legacy"] = False
            calls.clear()
            flow = call("FlowService/GetFlow", id=pinned)["flow"]
            step = next(n for n in flow["nodes"] if n["id"] == "step")
            assert step["type"] == old_kind
            selection = {"nodeId": "step", "source": old_kind, "target": kinds["repo"]}
            review = call("FlowService/ReviewPluginUpgrade", flow=flow, selection=[selection])
            (diagnostic,) = review["diagnostics"]
            assert diagnostic["status"] != "Ready", diagnostic
            assert "Credential selectors changed" in diagnostic.get("changes", []), diagnostic
            assert any("credential" in r.lower() for r in diagnostic.get("reasons", [])), diagnostic
            target = dict(json.loads(step["configJson"]), resource="pulls", credential=account)
            review = call(
                "FlowService/ReviewPluginUpgrade",
                flow=flow,
                selection=[dict(selection, configJson=json.dumps(target))],
            )
            (diagnostic,) = review["diagnostics"]
            assert diagnostic["status"] == "Ready", diagnostic
            (patch,) = review["patch"]
            assert patch["target"] == kinds["repo"]
            step.update(type=patch["target"], configJson=patch.get("configJson") or json.dumps(target))
            saved = call("FlowService/SaveFlow", flow=flow, expectedDraftVersion=flow["draftVersion"])["flow"]
            call("VersionService/PublishFlow", flowId=pinned, expectedDraftVersion=saved["draftVersion"],
                 expectedPublishedVersion=published)
            active = call("FlowService/GetFlow", id=pinned)["flow"]
            assert active["enabled"] and generation() == generation.before and not calls
            event = {
                "action": "opened",
                "repository": {"id": 1, "full_name": "octo/demo"},
                "issue": {"number": 42},
                "sender": {},
                "deliveryId": "518cb833-849c-4ace-b7cc-f61d8ddb456b",
            }
            run = call("RunService/StartRun", flowId=pinned, triggerNodeId="issues",
                       inputJson=json.dumps(event))["runId"]
            call("RunService/WatchRun", runId=run)
            data = call("RunService/GetNodeData", runId=run, nodeId="step", side="DATA_SIDE_OUTPUT")
            assert json.loads(data["itemsJson"]) == BODY
            assert [(c[0], c[1]) for c in calls] == [("GET", P + "/pulls?head=octo%3Afix-42")], calls
            calls.clear()
            print("active Issues trigger kept its registration across the upgrade", flush=True)
            print("0.1.0 node stays pinned and upgrades after selecting a GitHub token", flush=True)

        other = call("TeamService/CreateTenant", name="Second", slug="second")["tenantId"]
        call("TeamService/SwitchTenant", tenantId=other)
        assert not call("PluginService/ListPlugins").get("plugins")
        try:
            api.run(call, kinds["repo"], dict(LIST, credential=account), [ITEM])
        except RuntimeError as err:
            assert TOKEN not in str(err)
        else:
            raise AssertionError("foreign GitHub node unexpectedly admitted")
        assert not calls
        if args.export_smoke:
            args.export_smoke.write_text(json.dumps(draft, ensure_ascii=False, indent=2) + "\n")
        print(kinds["repo"], kinds["api"], recipe, "sha256:",
              hashlib.sha256(args.bundle.read_bytes()).hexdigest(), flush=True)


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--wormation", type=Path, default=Path("../../wormation"))
    parser.add_argument("--bundle", type=Path, default=Path("target/github.wormation-plugin"))
    parser.add_argument("--previous", type=Path, help="v0.1.x bundle: check pinning and the upgrade review")
    parser.add_argument("--baseline", type=Path, help="v2.0.0 bundle: compare full output, upgrade drafts and roll back")
    parser.add_argument("--export-smoke", type=Path)
    parser.add_argument("--part", type=lambda value: tuple(map(int, value.split("/"))), default=(1, 1), metavar="N/M",
                        help="run every Mth case starting at the Nth; the other checks always run")
    parser.add_argument("--marketplace", action="store_true")
    args = parser.parse_args()
    if len(args.part) != 2 or not 1 <= args.part[0] <= args.part[1]:
        parser.error("--part expects N/M with 1 <= N <= M")
    sys.path.insert(0, str(args.wormation.resolve() / "crates/plugin-host/fixtures"))
    import integration

    check(integration, args)
