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
BODY = [{"number": 42, "title": "Investigate"}]
FILE = "Café\n"
LINK = '<https://api.github.com/repos/octo/demo/issues?page=3>; rel="next"'
RESET = 1767225600
RATE = {
    "X-RateLimit-Limit": "5000",
    "X-RateLimit-Remaining": "4999",
    "X-RateLimit-Used": "1",
    "X-RateLimit-Reset": str(RESET),
    "X-RateLimit-Resource": "core",
}
FAILURES = {"revoked", "exhausted", "secondary", "denied", "missing", "invalid", "boundary", "oversize"}
REPO = {"owner": "{{ $json.owner }}", "repository": "{{ $json.repository }}"}
NUMBER = dict(REPO, number="{{ $json.number }}")
LIST = dict(
    REPO,
    operation="issues",
    query=[
        {"name": "state", "value": "open"},
        {"name": "labels", "value": "{{ $json.labels }}"},
        {"name": "per_page", "value": "1"},
        {"name": "page", "value": "2"},
    ],
)
P = "/repos/octo/demo"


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
                                "operation": "issues",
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
            dict(id="step", type=node, configJson=json.dumps(config), settings={"retry": {"maxAttempts": 2}}),
        ],
        edges=[{"from": start["id"], "to": "step"}],
    )
    try:
        call("FlowService/SaveFlow", flow=flow, expectedDraftVersion=flow["draftVersion"])
    except RuntimeError as err:
        assert "retry" in str(err).lower(), err
    else:
        raise AssertionError("accepted automatic retries for a GitHub node")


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
    ("repository", "repo", dict(REPO, operation="getRepository"), 1, ("GET", P), True, None),
    ("branches", "repo", dict(REPO, operation="listBranches"), 1, ("GET", P + "/branches"), True, None),
    ("contents", "repo", dict(REPO, operation="getContents", path="docs/read me.md"), 1,
     ("GET", P + "/contents/docs/read%20me.md"), True, None),
    ("releases", "repo", dict(REPO, operation="listReleases"), 1, ("GET", P + "/releases"), True, None),
    ("latest", "repo", dict(REPO, operation="getLatestRelease"), 1, ("GET", P + "/releases/latest"), True, None),
    ("issue", "repo", dict(NUMBER, operation="getIssue"), 1, ("GET", P + "/issues/42"), True, None),
    ("create", "repo", dict(REPO, operation="createIssue", body="{{ $json.data }}"), 1, ("POST", P + "/issues"), True, None),
    ("update", "repo", dict(NUMBER, operation="updateIssue", body='{"state":"closed"}'), 1,
     ("PATCH", P + "/issues/42"), True, None),
    ("comments", "repo", dict(NUMBER, operation="listIssueComments"), 1, ("GET", P + "/issues/42/comments"), True, None),
    ("comment", "repo", dict(NUMBER, operation="createIssueComment", body='{"body":"Thanks"}'), 1,
     ("POST", P + "/issues/42/comments"), True, None),
    ("labels", "repo", dict(NUMBER, operation="addLabels", body='{"labels":["bug"]}'), 1,
     ("POST", P + "/issues/42/labels"), True, None),
    ("pulls", "repo", dict(REPO, operation="pullRequests", query=[{"name": "base", "value": "main"}]), 1,
     ("GET", P + "/pulls?base=main"), True, None),
    ("pull", "repo", dict(NUMBER, operation="getPullRequest"), 1, ("GET", P + "/pulls/42"), True, None),
    ("open pull", "repo", dict(REPO, operation="createPullRequest", body='{"title":"x","head":"f","base":"main"}'), 1,
     ("POST", P + "/pulls"), True, None),
    ("files", "repo", dict(NUMBER, operation="listPullRequestFiles"), 1, ("GET", P + "/pulls/42/files"), True, None),
    ("reviews", "repo", dict(NUMBER, operation="listPullRequestReviews"), 1, ("GET", P + "/pulls/42/reviews"), True, None),
    ("runs", "repo", dict(REPO, operation="listWorkflowRuns"), 1, ("GET", P + "/actions/runs"), True, None),
    ("dispatch", "repo", dict(REPO, operation="dispatchWorkflow", workflow="ci.yml", body='{"ref":"main"}'), 1,
     ("POST", P + "/actions/workflows/ci.yml/dispatches"), True, None),
    ("user", "api", {}, 1, ("GET", "/user"), True, None),
    ("rate", "api", {"operation": "getRateLimit"}, 1, ("GET", "/rate_limit"), True, None),
    ("search", "api", {"operation": "searchIssues", "search": "repo:{{ $json.owner }}/{{ $json.repository }} is:open"}, 1,
     ("GET", "/search/issues?q=repo%3Aocto%2Fdemo+is%3Aopen"), True, None),
    ("search repos", "api", {"operation": "searchRepositories", "search": "topic:wormation-plugin"}, 1,
     ("GET", "/search/repositories?q=topic%3Awormation-plugin"), True, None),
    ("custom", "api", {"operation": "request", "method": "PUT",
                       "path": "/user/starred/{{ $json.owner }}/{{ $json.repository }}", "body": ""}, 1,
     ("PUT", "/user/starred/octo/demo"), True, None),
    ("custom get", "api", {"operation": "request", "path": "/orgs/acme/repos",
                           "query": [{"name": "type", "value": "public"}]}, 1,
     ("GET", "/orgs/acme/repos?type=public"), True, None),
    ("absolute", "api", {"operation": "request", "path": "https://evil.example/x"}, 1, None, False, "relative"),
    ("traversal", "api", {"operation": "request", "path": "/repos/../user"}, 1, None, False, "dot segments"),
    ("missing owner", "repo", dict(LIST, owner=""), 1, None, False, "owner"),
    ("dot", "repo", dict(LIST, repository=".."), 1, None, False, "dot segments"),
    ("bad number", "repo", dict(NUMBER, operation="getIssue", number="abc"), 1, None, False, "number"),
    ("malformed", "repo", dict(REPO, operation="createIssue", body="{"), 1, None, False, "JSON"),
    ("wrong base", "repo", dict(LIST, baseUrl="https://other.invalid"), 1, None, False, "api.github.com"),
    ("revoked", "repo", LIST, 1, ("GET", None), False, "rejected the credential"),
    ("exhausted", "repo", LIST, 1, ("GET", None), False, "resets at 2026-01-01T00:00:00Z"),
    ("secondary", "api", {}, 1, ("GET", None), False, "retry after 60 seconds"),
    ("denied", "repo", dict(REPO, operation="createIssue"), 1, ("POST", None), False, "issues=write"),
    ("missing", "repo", LIST, 1, ("GET", None), False, "private or hidden"),
    ("invalid", "repo", LIST, 1, ("GET", None), False, None),
    ("boundary", "repo", LIST, 1, ("GET", None), True, None),
    ("oversize", "repo", LIST, 1, ("GET", None), False, None),
    ("batch", "repo", LIST, 16, ("GET", None), True, None),
]


def check(api, args):
    calls = []
    seen = []
    state = {"mode": "ok", "legacy": False}

    def respond(method, path, headers, raw):
        calls.append((method, path, headers.get("Content-Type"), raw))
        assert headers["x-fixture-origin"] == ORIGIN
        assert headers["Authorization"] == "Bearer " + TOKEN, headers.get("Authorization")
        if state["legacy"]:
            return 200, BODY, {"Link": LINK}
        if "X-GitHub-Api-Version" not in headers:
            # Host-side pre-save credential test against the fixed test path.
            assert method == "GET" and path == "/rate_limit", (method, path)
            seen.append(headers.get("User-Agent"))
            if state["mode"] == "revoked":
                return 401, {"message": "Bad credentials " + TOKEN}
            return 200, {"resources": {}}, RATE
        assert headers["Accept"] == "application/vnd.github+json"
        assert headers["X-GitHub-Api-Version"] == "2022-11-28"
        assert headers["User-Agent"].startswith("wormation-plugin-github/1.")
        mode = state["mode"]
        if mode == "revoked":
            return 401, {"message": "Bad credentials " + TOKEN}
        if mode == "exhausted":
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
        if path.endswith("/dispatches"):
            return 204, b""
        if "/contents/" in path:
            return 200, {"encoding": "base64", "content": base64.encodebytes(FILE.encode()).decode()}, RATE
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

        plugin = api.install(call, args.bundle, "wormation/plugin-github" if args.marketplace else None)
        assert plugin["version"].startswith("1.")
        kinds = {
            "repo": next(k for k in plugin["kinds"] if ".github.repository@" in k),
            "api": next(k for k in plugin["kinds"] if ".github.api@" in k),
        }
        (request,) = plugin["credentialRequests"]
        recipe = request["id"]
        activation = {
            "package": "github",
            "version": plugin["version"],
            "installation": plugin["installation"],
            "enabled": True,
            "hosts": ["api.github.com"],
            "approvedTypes": [recipe],
            "acknowledgeUnsigned": True,
        }
        call("PluginService/SetPluginActivation", **activation)
        draft = smoke(kinds["repo"], recipe)
        if args.marketplace:
            assert json.loads(Path("smoke.json").read_text()) == draft
        call("VersionService/ImportBundle", bundleJson=json.dumps(draft))
        saved = call("CredentialService/CreateCredential", name="GitHub token", type=recipe, fields={"token": TOKEN})
        assert TOKEN not in json.dumps(saved)
        account = saved["credential"]["id"]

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

        for kind in kinds.values():
            deny_retry(call, kind, dict(REPO, credential=account))

        for name, kind, config, count, expected, ok, fragment in CASES:
            state["mode"] = name if name in FAILURES else "ok"
            calls.clear()
            result = api.run(call, kinds[kind], dict(config, credential=account), [ITEM] * count)
            text = json.dumps(result, ensure_ascii=False)
            assert TOKEN not in text, name
            assert result["status"] == ("succeeded" if ok else "failed"), (name, result.get("error"))
            assert len(calls) == (count if expected else 0), (name, len(calls))
            if expected and expected[1]:
                assert all((c[0], c[1]) == expected for c in calls), (name, calls)
            if fragment:
                assert fragment in text, (name, result.get("error"))
            if expected and expected[0] != "GET" and name != "custom":
                assert calls[0][2] == "application/json", (name, calls[0])
            if name == "custom":
                assert not calls[0][3] and calls[0][2] is None, calls[0]
            rows = json.loads(result.get("itemsJson") or "[]")
            if name == "create":
                assert json.loads(calls[0][3]) == ITEM["data"]
            if name == "list":
                assert rows[0]["body"] == BODY and rows[0]["headers"]["link"] == LINK
                assert rows[0]["rateLimit"] == {
                    "limit": 5000, "remaining": 4999, "used": 1, "reset": RESET, "resource": "core"}
            if name == "contents":
                assert rows[0]["text"] == FILE
            if name == "dispatch":
                assert rows[0]["status"] == 204 and rows[0]["body"] is None
            print(name, len(calls), "requests", flush=True)
        state["mode"] = "ok"
        calls.clear()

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
            target = dict(json.loads(step["configJson"]), credential=account)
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
            assert json.loads(data["itemsJson"])[0]["rateLimit"]["remaining"] == 4999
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
    parser.add_argument("--export-smoke", type=Path)
    parser.add_argument("--marketplace", action="store_true")
    args = parser.parse_args()
    sys.path.insert(0, str(args.wormation.resolve() / "crates/plugin-host/fixtures"))
    import integration

    check(integration, args)
