#!/usr/bin/env python3
"""Write the TypeScript kit's response types from docs/api/launch-api.openapi.yaml.

`--check` fails when the committed file is not what the spec produces.
"""

from __future__ import annotations

import argparse
from pathlib import Path

import yaml

ROOT = Path(__file__).resolve().parents[1]
SPEC = ROOT / "docs/api/launch-api.openapi.yaml"
OUTPUT = ROOT / "sdks/typescript/src/api-types.ts"


def ts_type(schema: dict) -> str:
    if "$ref" in schema:
        return schema["$ref"].rsplit("/", 1)[1]
    if "enum" in schema:
        text = " | ".join(f"'{value}'" for value in schema["enum"])
    elif schema["type"] == "array":
        text = f"ReadonlyArray<{ts_type(schema['items'])}>"
    elif schema["type"] == "object":
        text = "Readonly<Record<string, unknown>>"
    else:
        text = {"integer": "number", "number": "number", "string": "string", "boolean": "boolean"}[schema["type"]]
    return f"{text} | null" if schema.get("nullable") else text


def references(node: object) -> set[str]:
    if isinstance(node, dict):
        own = {node["$ref"].rsplit("/", 1)[1]} if "/schemas/" in str(node.get("$ref", "")) else set()
        return own.union(*(references(value) for value in node.values()))
    if isinstance(node, list):
        return set().union(*(references(value) for value in node))
    return set()


def render(document: dict) -> str:
    schemas = document["components"]["schemas"]
    pending = set()
    for item in document["paths"].values():
        for operation in item.values():
            if operation.get("x-kit"):
                pending |= references(operation["responses"])
    wanted: set[str] = set()
    while pending:
        name = pending.pop()
        if name not in wanted:
            wanted.add(name)
            pending |= references(schemas[name])
    out = [
        "// Generated from docs/api/launch-api.openapi.yaml by scripts/generate_sdk_types.py. Do not edit.",
        "",
    ]
    for name in sorted(wanted):
        schema = schemas[name]
        if name.endswith("Envelope") or name == "Meta":
            continue  # the client unwraps these
        out.append(f"export interface {name} {{")
        for field, spec in schema["properties"].items():
            if spec.get("description"):
                out.append(f"  /** {spec['description']} */")
            optional = "" if field in schema.get("required", []) else "?"
            out.append(f"  readonly {field}{optional}: {ts_type(spec)};")
        out += ["}", ""]
    return "\n".join(out)


def main() -> int:
    parser = argparse.ArgumentParser()
    parser.add_argument("--check", action="store_true")
    args = parser.parse_args()
    text = render(yaml.safe_load(SPEC.read_text(encoding="utf-8")))
    if args.check:
        if not OUTPUT.is_file() or OUTPUT.read_text(encoding="utf-8") != text:
            print(f"ERROR: {OUTPUT.relative_to(ROOT)} is stale; run scripts/generate_sdk_types.py")
            return 1
        print("SDK types match the spec")
        return 0
    OUTPUT.write_text(text, encoding="utf-8")
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
