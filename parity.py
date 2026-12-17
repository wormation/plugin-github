"""Replay the native HTTP adapter and installed guest against isolated transport."""

import argparse
import hashlib
import json
import sys
from pathlib import Path

ORIGIN = "https://api.github.com"
TOKEN = "fixture-github-sentinel"
NATIVE = "integration.github"
ITEM = {
    "owner": "octo",
    "repository": "demo",
    "labels": "Café & Co",
    "data": {"title": "Investigate", "labels": ["bug"]},
}
LIST = {
    "owner": "{{ $json.owner }}",
    "repository": "{{ $json.repository }}",
    "query": [
        {"name": "state", "value": "open"},
        {"name": "labels", "value": "{{ $json.labels }}"},
        {"name": "per_page", "value": "1"},
        {"name": "page", "value": "2"},
    ],
}
CREATE = {"operation": "createIssue", "owner": "octo", "repository": "demo", "body": "{{ $json.data }}"}
PULLS = dict(LIST, operation="pullRequests", query=[{"name": "base", "value": "main"}])
BODY = [{"number": 42, "title": "Investigate"}]
LINK = '<https://api.github.com/repos/octo/demo/issues?page=3>; rel="next"'


def trigger(call, kind, credential, migrate, calls):
    flow = call("FlowService/CreateFlow", name="GitHub issue delivery")["flow"]
    config = {"path": "github/issues", "repositories": "octo/demo", "actions": "opened"}
    action = dict(
        PULLS,
        owner="octo",
        repository="demo",
        credential=credential,
        query=[{"name": "head", "value": "octo:fix-{{ $json.issue.number }}"}],
    )
    flow.update(
        nodes=[
            {"id": "issues", "type": "trigger.githubIssues", "configJson": json.dumps(config)},
            {"id": "read", "type": NATIVE if migrate else kind, "configJson": json.dumps(action)},
        ],
        edges=[{"from": "issues", "to": "read"}],
    )
    saved = call("FlowService/SaveFlow", flow=flow, expectedDraftVersion=flow["draftVersion"])["flow"]
    fid = flow["id"]
    version = saved["draftVersion"]
    call(
        "VersionService/PublishFlow",
        flowId=fid,
        expectedDraftVersion=version,
        expectedPublishedVersion=saved.get("publishedVersion", "0"),
    )
    call("VersionService/SetFlowActive", flowId=fid, enabled=True, expectedPublishedVersion=version)

    def generation():
        return call.sql(
            f"SELECT generation FROM trigger_registrations WHERE flow_id='{fid}' AND node_id='issues' AND kind='github_issues'"
        )

    before = generation()
    assert before
    if migrate:
        params = {"flowId": fid, "nodeId": "read", "draftVersion": version, "credentialId": credential}
        preview = call("FlowService/ReviewPluginReplacement", **params)
        assert preview["target"] == kind
        call("FlowService/ReviewPluginReplacement", **params, review=preview["review"])
        updated = call("FlowService/GetFlow", id=fid)["flow"]
        assert updated["enabled"] and generation() == before and updated["edges"] == saved["edges"]
        assert updated["nodes"][0] == saved["nodes"][0] and updated["nodes"][1]["type"] == kind
        call(
            "VersionService/PublishFlow",
            flowId=fid,
            expectedDraftVersion=updated["draftVersion"],
            expectedPublishedVersion=version,
        )
    active = call("FlowService/GetFlow", id=fid)["flow"]
    assert active["enabled"] and generation() == before and not calls
    event = {
        "action": "opened",
        "repository": {"id": 1, "full_name": "octo/demo"},
        "issue": {"number": 42},
        "sender": {},
        "deliveryId": "518cb833-849c-4ace-b7cc-f61d8ddb456b",
    }
    run = call("RunService/StartRun", flowId=fid, triggerNodeId="issues", inputJson=json.dumps(event))[
        "runId"
    ]
    call("RunService/WatchRun", runId=run)
    result = call("RunService/GetNodeData", runId=run, nodeId="read", side="DATA_SIDE_OUTPUT")
    assert json.loads(result["itemsJson"])[0]["body"] == BODY and len(calls) == 1
    assert calls[0][1] == "/repos/octo/demo/pulls?head=octo%3Afix-42"
    print("Active GitHub Issues trigger to action passed")


def check(api, args):
    calls = []
    mode = "list"

    def respond(method, path, headers, raw):
        calls.append((method, path, headers.get("Content-Type"), raw))
        assert headers["x-fixture-origin"] == ORIGIN
        if mode == "header":
            assert headers["X-Api-Key"] == TOKEN
        else:
            assert headers["Authorization"] == "Bearer " + TOKEN
        if mode in ["denied", "rate", "notfound"]:
            return {"denied": 403, "rate": 429, "notfound": 404}[mode], {"message": TOKEN}
        if method == "POST":
            return 201, BODY[0]
        if mode == "invalid":
            return 200, b"not-json"
        if mode in ["boundary", "oversize"]:
            return 200, json.dumps(BODY).encode().ljust(10 * 1024 * 1024 + int(mode == "oversize"))
        if mode == "empty":
            return 204, b""
        if mode == "echo":
            return 200, {"token": TOKEN}, {"X-Echo": TOKEN}
        return 200, BODY, {"Link": LINK}

    def account(call, origin=ORIGIN):
        return call(
            "CredentialService/CreateCredential",
            name="Bearer " + origin,
            type="httpBearer",
            fields={"origin": origin, "token": TOKEN},
        )["credential"]["id"]

    if args.migration:
        with api.tenant(respond) as call:
            rows = api.native_resume(call, NATIVE, dict(LIST, credential=account(call)), [ITEM])
            assert rows[0]["body"] == BODY
    with api.tenant(respond) as call:
        plugin = api.install(call, args.bundle, "wormation/plugin-github" if args.marketplace else None)
        (kind,) = plugin["kinds"]
        activation = {
            "package": "github",
            "version": plugin["version"],
            "installation": plugin["installation"],
            "enabled": True,
            "hosts": ["api.github.com"],
            "allowCredential": True,
            "acknowledgeUnsigned": True,
            "operations": [{"kind": kind, "operation": "github-api", "approved": True}],
        }
        call("PluginService/SetPluginActivation", **activation)
        smoke = {
            "format": 1,
            "variables": {},
            "flows": [
                {
                    "key": "210e5784-2753-4f36-9ce1-712e7ab53c28",
                    "name": "GitHub · list issues",
                    "credentials": [{"type": "githubApi", "name": "GitHub smoke account"}],
                    "settings": {"tags": ["node-smoke-test"]},
                    "definition": {
                        "edges": [{"from": "start", "to": "read"}],
                        "nodes": [
                            {
                                "id": "start",
                                "type": "trigger.start",
                                "position": {"x": 0, "y": 0},
                                "config": {},
                            },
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
        if args.marketplace:
            assert json.loads(Path("smoke.json").read_text()) == smoke
        (flow_id,) = call("VersionService/ImportBundle", bundleJson=json.dumps(smoke))["flowIds"]

        def forge(base):
            return call(
                "CredentialService/CreateCredential",
                name="GitHub " + base,
                type="githubApi",
                fields={"baseUrl": base, "token": TOKEN},
            )["credential"]["id"]

        credential = forge(ORIGIN)
        bearer = account(call)
        wrong = forge("https://other.invalid")
        header = call(
            "CredentialService/CreateCredential",
            name="Header",
            type="httpHeader",
            fields={"origin": ORIGIN, "header": "X-Api-Key", "value": TOKEN},
        )["credential"]["id"]
        print(kind, hashlib.sha256(args.bundle.read_bytes()).hexdigest(), flush=True)
        for mode, config, count, ok in [
            ("list", LIST, 1, True),
            ("header", LIST, 1, True),
            ("bearer", LIST, 1, True),
            ("pulls", PULLS, 1, True),
            ("segments", dict(LIST, owner="a/b", repository="a%2Fb ?#"), 1, True),
            ("create", CREATE, 1, True),
            ("default", dict(CREATE, body="{}"), 1, True),
            ("embedded", dict(CREATE, body='{"title":"{{ $json.repository }}"}'), 1, True),
            ("missing", dict(LIST, owner=""), 0, False),
            ("dot", dict(LIST, repository=".."), 0, False),
            ("malformed", dict(CREATE, body="{"), 0, False),
            ("invalid", LIST, 1, False),
            ("denied", CREATE, 1, False),
            ("notfound", LIST, 1, False),
            ("rate", LIST, 1, False),
            ("empty", LIST, 1, True),
            ("wrong", LIST, 0, False),
            ("echo", LIST, 1, True),
            ("boundary", LIST, 1, True),
            ("oversize", LIST, 1, False),
            ("batch", LIST, 16, True),
        ]:
            pair = []
            selected = {"header": header, "wrong": wrong, "bearer": bearer}.get(mode, credential)
            for node in [NATIVE, kind]:
                calls.clear()
                result = api.run(
                    call,
                    node,
                    dict(config, credential=selected),
                    [ITEM] * (16 if mode == "batch" else 1),
                )
                assert TOKEN not in json.dumps(result)
                assert len(calls) == count and result["status"] == ("succeeded" if ok else "failed"), (
                    mode,
                    node,
                    len(calls),
                    result.get("error"),
                )
                rows = json.loads(result.get("itemsJson") or "[]")
                for row in rows:
                    row["headers"].pop("date", None)
                pair.append((calls.copy(), rows))
            assert pair[0] == pair[1], mode
            if mode == "create":
                assert json.loads(calls[0][3]) == ITEM["data"]
            if mode == "list":
                assert (
                    calls[0][1]
                    == "/repos/octo/demo/issues?state=open&labels=Caf%C3%A9+%26+Co&per_page=1&page=2"
                )
                assert rows[0]["headers"]["link"] == LINK and rows[0]["body"] == BODY
            print(mode, count, "requests per implementation", flush=True)
        calls.clear()
        mode = "list"
        trigger(call, kind, credential, args.migration, calls)
        calls.clear()
        for change in [{"operations": []}, {"allowCredential": False}]:

            def withdraw(change=change):
                call("PluginService/SetPluginActivation", **dict(activation, **change))

            result = api.resume_snapshot(
                call, kind, dict(CREATE, credential=credential), [ITEM], before_resume=withdraw
            )
            assert result["status"] == "failed" and not calls and TOKEN not in json.dumps(result)
            call("PluginService/SetPluginActivation", **activation)
        if args.migration:
            for selected, base, replacement in [
                (credential, ORIGIN, header),
                (wrong, ORIGIN, wrong),
                (credential, "https://other.invalid", credential),
            ]:
                flow = call("FlowService/CreateFlow", name="GitHub blocker")["flow"]
                (start,) = flow["nodes"]
                flow.update(
                    nodes=[
                        start,
                        {
                            "id": "step",
                            "type": NATIVE,
                            "configJson": json.dumps(dict(LIST, credential=selected, baseUrl=base)),
                        },
                    ],
                    edges=[{"from": start["id"], "to": "step"}],
                )
                saved = call(
                    "FlowService/SaveFlow", flow=flow, expectedDraftVersion=flow["draftVersion"]
                )["flow"]
                preview = call(
                    "FlowService/ReviewPluginReplacement",
                    flowId=saved["id"],
                    nodeId="step",
                    draftVersion=saved["draftVersion"],
                    credentialId=replacement,
                )
                assert preview["blockers"] and not preview.get("review")
            for config, selected in [(LIST, credential), (CREATE, header), (PULLS, bearer)]:
                api.migration(call, [(NATIVE, selected), (kind, selected)], config, activation)
            assert not calls
        api.check_second_version(call, args.bundle, activation, flow_id)
        other = call("TeamService/CreateTenant", name="Second", slug="second")["tenantId"]
        call("TeamService/SwitchTenant", tenantId=other)
        assert not call("PluginService/ListPlugins").get("plugins")
        try:
            api.run(call, kind, dict(CREATE, credential=credential), [ITEM])
        except RuntimeError as err:
            assert TOKEN not in str(err)
        else:
            raise AssertionError("foreign GitHub node unexpectedly admitted")
        assert not calls
        if args.export_smoke:
            args.export_smoke.write_text(json.dumps(smoke, ensure_ascii=False, indent=2) + "\n")


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--wormation", type=Path, default=Path("../../wormation"))
    parser.add_argument("--bundle", type=Path, default=Path("target/github.wormation-plugin"))
    parser.add_argument("--export-smoke", type=Path)
    parser.add_argument("--migration", action="store_true")
    parser.add_argument("--marketplace", action="store_true")
    args = parser.parse_args()
    sys.path.insert(0, str(args.wormation.resolve() / "crates/plugin-host/fixtures"))
    import integration

    check(integration, args)
