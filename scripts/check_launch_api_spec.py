#!/usr/bin/env python3
"""Check docs/api/launch-api.openapi.yaml against the node source.

Routes, roles and the transfer request fields are read from the Rust source. Response
schemas of `x-kit` and `x-checked` operations are checked against answers a Rust test captured from the
real handlers (`contract-fixtures/launch-api-responses.json`).
"""

from __future__ import annotations

import argparse
import json
import re
from pathlib import Path

import yaml

from launch_api_routes import handler_role, parse_routes

CORE_ROUTES = {
    ("GET", "/health"),
    ("GET", "/readyz"),
    ("GET", "/version"),
    ("GET", "/network/info"),
    ("GET", "/chain/blocks"),
    ("GET", "/chain/block/{height}"),
    ("GET", "/addresses/{address}"),
    ("POST", "/transactions/submit"),
    ("POST", "/transactions/station/registrations"),
    ("GET", "/transactions/station/registrations/{station_id}"),
    ("POST", "/transactions/contribution/commit"),
    ("POST", "/transactions/contribution/reveal"),
    ("GET", "/transactions/commit/{commit_id}/status"),
    ("GET", "/transactions/contributions/status"),
    ("GET", "/transactions/oracle/status"),
    ("GET", "/transactions/stake/{address}"),
}
# Every operation key OpenAPI 3.0 allows on a path item. Registered routes only ever use
# get/post/put/delete/patch, so head/options/trace in the spec are reported as phantoms.
HTTP_METHODS = {"get", "put", "post", "delete", "options", "head", "patch", "trace"}


def load_spec_operations(path: str | Path) -> dict[tuple[str, str], dict]:
    document = yaml.safe_load(Path(path).read_text(encoding="utf-8"))
    if document.get("openapi") != "3.0.3" or not isinstance(document.get("paths"), dict):
        raise ValueError("expected an OpenAPI 3.0.3 document with paths")
    return {
        (method.upper(), route_path): operation or {}
        for route_path, item in document["paths"].items()
        for method, operation in item.items()
        if method.lower() in HTTP_METHODS
    }


def load_spec_routes(path: str | Path) -> set[tuple[str, str]]:
    return set(load_spec_operations(path))


def _resolve(document: dict, schema: dict) -> dict:
    while "$ref" in schema:
        node = document
        for part in schema["$ref"].removeprefix("#/").split("/"):
            node = node[part]
        schema = node
    return schema


def schema_errors(document: dict, schema: dict, value: object, path: str) -> list[str]:
    """Strict check of `value`: a field the schema does not declare is an error."""
    schema = _resolve(document, schema)
    if value is None:
        return [] if schema.get("nullable") else [f"{path}: null, but not nullable in the spec"]
    kind = schema.get("type")
    accepted = {
        "string": isinstance(value, str),
        "boolean": isinstance(value, bool),
        "integer": isinstance(value, int) and not isinstance(value, bool),
        "number": isinstance(value, (int, float)) and not isinstance(value, bool),
        "array": isinstance(value, list),
        "object": isinstance(value, dict),
    }
    if kind not in accepted:
        return [f"{path}: the spec gives no readable type"]
    if not accepted[kind]:
        return [f"{path}: the node sends {type(value).__name__}, the spec says {kind}"]
    errors: list[str] = []
    if "enum" in schema and value not in schema["enum"]:
        errors.append(f"{path}: {value!r} is not one of {schema['enum']}")
    if "pattern" in schema and not re.search(schema["pattern"], str(value)):
        errors.append(f"{path}: {value!r} does not match {schema['pattern']}")
    if isinstance(value, list):
        for index, item in enumerate(value):
            errors += schema_errors(document, schema["items"], item, f"{path}[{index}]")
    if isinstance(value, dict):
        properties = schema.get("properties", {})
        errors += [f"{path}.{k}: required by the spec, not sent" for k in schema.get("required", []) if k not in value]
        for key, item in value.items():
            if key in properties:
                errors += schema_errors(document, properties[key], item, f"{path}.{key}")
            elif isinstance(schema.get("additionalProperties"), dict):
                errors += schema_errors(document, schema["additionalProperties"], item, f"{path}.{key}")
            elif not schema.get("additionalProperties"):
                errors.append(f"{path}.{key}: sent by the node, missing from the spec")
    return errors


def check_responses(spec_path: str | Path, fixture_path: str | Path) -> list[str]:
    """Every x-kit or x-checked operation has a captured success, and every capture fits its schema.

    `public+operator` is a public operation called with an operator token, for the
    operations that then send more fields.
    """
    document = yaml.safe_load(Path(spec_path).read_text(encoding="utf-8"))
    by_id = {
        operation["operationId"]: (method, operation)
        for (method, _), operation in load_spec_operations(spec_path).items()
        if operation.get("x-kit") or operation.get("x-checked")
    }
    errors: list[str] = []
    succeeded = set()
    for captured in json.loads(Path(fixture_path).read_text(encoding="utf-8"))["responses"]:
        name = captured["name"]
        if captured["operation_id"] not in by_id:
            errors.append(f"captured response without an x-kit or x-checked operation: {name}")
            continue
        method, operation = by_id[captured["operation_id"]]
        if captured["method"] != method or captured["role"].removesuffix("+operator") != operation.get("x-role"):
            errors.append(f"{name}: method or role differs from the spec")
        response = operation["responses"].get(str(captured["status"]), {})
        schema = response.get("content", {}).get("application/json", {}).get("schema")
        if schema is None:
            errors.append(f"{name}: no schema for status {captured['status']}")
            continue
        errors += schema_errors(document, schema, captured["body"], name)
        if captured["status"] < 300:
            succeeded.add(captured["operation_id"])
    errors += [f"checked operation without a captured success: {i}" for i in sorted(set(by_id) - succeeded)]
    return errors


def empty_keys(node: object, path: str = "$") -> list[str]:
    """Keys without a value. `{description: one, two}` is YAML for a second key named `two`."""
    if isinstance(node, dict):
        return [f"{path}.{key}: no value; quote a text that contains a comma" for key in node if node[key] is None] + [
            error for key, item in node.items() for error in empty_keys(item, f"{path}.{key}")
        ]
    if isinstance(node, list):
        return [error for index, item in enumerate(node) for error in empty_keys(item, f"{path}[{index}]")]
    return []


def check_transfer_request(spec_path: str | Path, handler_path: str | Path) -> list[str]:
    """The transfer body the spec documents has exactly the fields the handler reads."""
    source = Path(handler_path).read_text(encoding="utf-8")
    struct = re.search(r"pub struct LegacyTransactionSubmitRequest \{(.*?)\n\}", source, re.DOTALL)
    if struct is None:
        return ["LegacyTransactionSubmitRequest not found in the handler source"]
    fields = set(re.findall(r"^    pub (\w+):", struct.group(1), re.MULTILINE))
    document = yaml.safe_load(Path(spec_path).read_text(encoding="utf-8"))
    schema = document["components"]["schemas"]["LegacyTransactionSubmitRequest"]
    return [
        f"transfer request field in only one of the node and the spec: {name}"
        for name in sorted(fields ^ set(schema["properties"]))
    ]


def uncovered_lines(spec_path: str | Path, routes_path: str | Path) -> list[str]:
    """Registered routes the spec leaves out, with the role each handler enforces."""
    specified = load_spec_routes(spec_path)
    return [
        f"{item['method']} {item['path']} {handler_role(routes_path, str(item['handler'] or ''))}"
        for item in parse_routes(routes_path)
        if (item["method"], item["path"]) not in specified
    ]


def check_uncovered(spec_path: str | Path, routes_path: str | Path, ledger_path: str | Path) -> list[str]:
    listed = {
        line
        for line in Path(ledger_path).read_text(encoding="utf-8").splitlines()
        if line and not line.startswith("#")
    }
    actual = set(uncovered_lines(spec_path, routes_path))
    return [
        f"route neither in the spec nor in {Path(ledger_path).name}: {line}" for line in sorted(actual - listed)
    ] + [f"stale line in {Path(ledger_path).name}: {line}" for line in sorted(listed - actual)]


def check(spec_path: str | Path, routes_path: str | Path) -> list[str]:
    parsed = parse_routes(routes_path)
    registered = {(str(item["method"]), str(item["path"])) for item in parsed}
    features = {
        (str(item["method"]), str(item["path"])): item["feature"] for item in parsed
    }
    operations = load_spec_operations(spec_path)
    specified = set(operations)
    errors = [
        f"phantom spec operation: {method} {path}"
        for method, path in sorted(specified - registered)
    ]
    # A route compiled only under a cargo feature must say so in the spec, so the spec does not
    # present it as served by every build (the testnet build has privacy off).
    for key, operation in sorted(operations.items()):
        feature = features.get(key)
        if feature and operation.get("x-feature") != feature:
            errors.append(
                f"feature-gated operation not marked x-feature: {feature}: {key[0]} {key[1]}"
            )
    handlers = {(str(i["method"]), str(i["path"])): str(i["handler"] or "") for i in parsed}
    for key, operation in sorted(operations.items()):
        if key not in handlers:
            continue
        role = handler_role(routes_path, handlers[key])
        if operation.get("x-role") != role:
            errors.append(f"x-role is {operation.get('x-role')}, the handler enforces {role}: {key[0]} {key[1]}")
        if not (operation.get("x-kit") or operation.get("x-checked")):
            errors.append(f"operation without x-kit or x-checked: {key[0]} {key[1]}")
        if bool(operation.get("security")) != (role != "public"):
            errors.append(f"security disagrees with role {role}: {key[0]} {key[1]}")
    errors.extend(
        f"missing core operation: {method} {path}"
        for method, path in sorted(CORE_ROUTES - specified)
    )
    if not errors:
        uncovered = registered - specified
        print(
            f"launch_api OpenAPI check OK: {len(specified)} checked operations; "
            f"{len(uncovered)} registered operations are listed as uncovered (INFO)"
        )
    return errors


def main() -> int:
    parser = argparse.ArgumentParser()
    parser.add_argument("--spec", default="docs/api/launch-api.openapi.yaml")
    parser.add_argument(
        "--routes", default="native-chain/src/bin/launch_api/routes/mod.rs"
    )
    parser.add_argument("--uncovered", default="docs/api/launch-api.uncovered.txt")
    parser.add_argument("--responses", default="contract-fixtures/launch-api-responses.json")
    parser.add_argument(
        "--transfer-handler",
        default="native-chain/src/bin/launch_api/routes/transactions.rs",
    )
    parser.add_argument("--write-uncovered", action="store_true", help="rewrite the ledger; review the diff")
    args = parser.parse_args()
    if args.write_uncovered:
        header = (
            "# Registered node routes that docs/api/launch-api.openapi.yaml does not describe.\n"
            "# METHOD PATH ROLE, where ROLE is read from the handler. A new route must be added to\n"
            "# the spec or here: scripts/check_launch_api_spec.py --write-uncovered\n"
        )
        lines = uncovered_lines(args.spec, args.routes)
        Path(args.uncovered).write_text(header + "\n".join(lines) + "\n", encoding="utf-8")
    errors = (
        check(args.spec, args.routes)
        + empty_keys(yaml.safe_load(Path(args.spec).read_text(encoding="utf-8")))
        + check_uncovered(args.spec, args.routes, args.uncovered)
        + check_transfer_request(args.spec, args.transfer_handler)
        + check_responses(args.spec, args.responses)
    )
    for error in errors:
        print(f"ERROR: {error}")
    return 1 if errors else 0


if __name__ == "__main__":
    raise SystemExit(main())
