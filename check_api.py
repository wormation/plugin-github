"""Compare the operation catalog with GitHub's OpenAPI description.

curl -LO https://raw.githubusercontent.com/github/rest-api-description/main/descriptions/api.github.com/api.github.com.json
python3 -B check_api.py api.github.com.json [--missing issues]
"""

import argparse
import json
import re
from pathlib import Path

METHODS = {"LIST": "GET", "WRAP": "GET", "UNSET": "DELETE", "RUN": "POST", "SET": "PUT", "MARK": "PATCH"}
PAYLOADS = {"POST", "PATCH", "PUT", "UNSET"}
OPERATION = re.compile(r'^\s+([A-Z]+) (\w+) "[^"]+" "([^"]+)";$', re.M)
PARAMETER = re.compile(r'^    (\w+)\s+"[^"]*"\s+"(\w+)"\s+(\w+).*?\[([^\]]*)\];', re.M | re.S)


def shape(path):
    """Git references span segments, so `heads/*branch` is one `{ref}`."""
    path = re.sub(r"git/refs/(heads|tags)/\*\w+", "git/refs/:ref", path)
    return "/" + re.sub(r"[:*]\w+|\{\w+\}", "{}", path.strip("/"))


def result(operation):
    for status, response in operation["responses"].items():
        schema = response.get("content", {}).get("application/json", {}).get("schema", {})
        if status.startswith("2") and schema:
            if schema.get("type") == "array":
                return "LIST"
            lists = [k for k, v in schema.get("properties", {}).items() if v.get("type") == "array"]
            if "total_count" in schema.get("properties", {}) and ("items" in lists or len(lists) == 1):
                return "WRAP"
    return None


def body(operation):
    schema = operation.get("requestBody", {}).get("content", {}).get("application/json", {}).get("schema", {})
    options = [schema, *schema.get("oneOf", []), *schema.get("anyOf", [])]
    return {key: value for option in options for key, value in option.get("properties", {}).items()}


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    parser.add_argument("description", type=Path)
    parser.add_argument("--missing", metavar="CATEGORY", help="also list documented operations without a catalog entry")
    args = parser.parse_args()
    api = json.loads(args.description.read_text())
    documented = {
        (method.upper(), shape(path)): (path, operation)
        for path, methods in api["paths"].items()
        for method, operation in methods.items()
        if method in ("get", "post", "put", "patch", "delete")
    }
    source = Path(__file__).parent / "src"
    found, problems = {}, []
    for verb, name, path in OPERATION.findall((source / "catalog.rs").read_text()):
        if name in ("request", "graphql"):
            continue
        key = METHODS.get(verb, verb), shape(path)
        if key not in documented:
            problems.append(f"{name}: {key[0]} {path} is not documented")
            continue
        operation = documented[key][1]
        found[name] = key, operation
        kind = result(operation)
        parameters = [p.get("$ref", "").rpartition("/")[2] for p in operation.get("parameters", [])]
        paged = any(api["components"]["parameters"].get(p, {}).get("name") == "per_page" for p in parameters)
        if (verb in ("LIST", "WRAP") or kind and paged) and verb != kind:
            problems.append(f"{name}: declared {verb}, documented {kind}")
        # GitHub lists a body without a schema for reading file contents.
        payload = any("schema" in media for media in operation.get("requestBody", {}).get("content", {}).values())
        if (verb in PAYLOADS) != payload:
            problems.append(f"{name}: declared {verb}, documented payload {payload}")
        if operation.get("deprecated"):
            problems.append(f"{name}: deprecated")
    uses = 0
    for field, key, kind, names in PARAMETER.findall((source / "parameters.rs").read_text()):
        for name in names.split():
            uses += 1
            if key not in body(found[name][1]):
                problems.append(f"{field}: {name} has no documented `{key}`")
    if args.missing:
        known = {key for key, _ in found.values()}
        for key, (path, operation) in sorted(documented.items(), key=lambda entry: entry[1][0]):
            if operation["x-github"]["category"] == args.missing and key not in known:
                print("missing", key[0], path, "-", operation["summary"])
    print(f"{len(found)} operations and {uses} form field uses checked")
    raise SystemExit("\n".join(problems) or None)
