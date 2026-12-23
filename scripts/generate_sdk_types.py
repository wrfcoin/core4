#!/usr/bin/env python3
"""Write the kits' response types from docs/api/launch-api.openapi.yaml.

`--check` fails when a committed file is not what the spec produces.
"""

from __future__ import annotations

import argparse
import keyword
from pathlib import Path

import yaml

ROOT = Path(__file__).resolve().parents[1]
SPEC = ROOT / "docs/api/launch-api.openapi.yaml"
HEADER = "Generated from docs/api/launch-api.openapi.yaml by scripts/generate_sdk_types.py. Do not edit."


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


def kit_schemas(document: dict) -> dict[str, dict]:
    """The schemas the kits' operations answer with, without the envelopes the kits unwrap."""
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
    return {n: schemas[n] for n in sorted(wanted) if not n.endswith("Envelope") and n != "Meta"}


def render_typescript(schemas: dict[str, dict]) -> str:
    out = [f"// {HEADER}", ""]
    for name, schema in schemas.items():
        out.append(f"export interface {name} {{")
        for field, spec in schema["properties"].items():
            if spec.get("description"):
                out.append(f"  /** {spec['description']} */")
            optional = "" if field in schema.get("required", []) else "?"
            out.append(f"  readonly {field}{optional}: {ts_type(spec)};")
        out += ["}", ""]
    return "\n".join(out)


def py_type(schema: dict) -> str:
    if "$ref" in schema:
        return schema["$ref"].rsplit("/", 1)[1]
    if "enum" in schema:
        text = f"Literal[{', '.join(repr(value) for value in schema['enum'])}]"
    elif schema["type"] == "array":
        text = f"list[{py_type(schema['items'])}]"
    else:
        text = {"integer": "int", "number": "float", "string": "str", "boolean": "bool", "object": "dict[str, Any]"}[
            schema["type"]
        ]
    return f"{text} | None" if schema.get("nullable") else text


def render_python(schemas: dict[str, dict]) -> str:
    out = [f'"""{HEADER}"""', "", "from __future__ import annotations", ""]
    out += ["from typing import Any, Literal, NotRequired, TypedDict", ""]
    for name, schema in schemas.items():
        required = schema.get("required", [])
        fields = {
            field: py_type(spec) if field in required else f"NotRequired[{py_type(spec)}]"
            for field, spec in schema["properties"].items()
        }
        out.append("")
        if any(keyword.iskeyword(field) for field in fields):  # `from` cannot be a class attribute
            out += [f'{name} = TypedDict(', f'    "{name}",', "    {"]
            out += [f'        "{field}": "{text}",' for field, text in fields.items()]
            out += ["    },", ")", ""]
            continue
        out.append(f"class {name}(TypedDict):")
        for field, text in fields.items():
            if schema["properties"][field].get("description"):
                out.append(f"    # {schema['properties'][field]['description']}")
            out.append(f"    {field}: {text}")
        out.append("")
    return "\n".join(out)


# Every other integer in the kits' answers is a height, a time, a count or a byte.
RUST_SIGNED = {"value", "skill"}


def rust_type(field: str, schema: dict) -> str:
    if "$ref" in schema:
        text = schema["$ref"].rsplit("/", 1)[1]
    elif schema["type"] == "array":
        text = f"Vec<{rust_type(field, schema['items'])}>"
    elif schema["type"] == "integer":
        text = "i64" if field in RUST_SIGNED else "u64"
    else:
        text = {"number": "f64", "string": "String", "boolean": "bool", "object": "serde_json::Value"}[schema["type"]]
    return f"Option<{text}>" if schema.get("nullable") else text


def render_rust(schemas: dict[str, dict]) -> str:
    out = [f"//! {HEADER}", "", "use serde::{Deserialize, Serialize};", ""]
    for name, schema in schemas.items():
        out += ["#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]", f"pub struct {name} {{"]
        for field, spec in schema["properties"].items():
            text = rust_type(field, spec)
            notes = [spec["description"]] if spec.get("description") else []
            if "enum" in spec:
                notes.append("One of: " + ", ".join(spec["enum"]))
            out += [f"    /// {note}" for note in notes]
            if field not in schema.get("required", []):
                out.append('    #[serde(default, skip_serializing_if = "Option::is_none")]')
                text = text if text.startswith("Option<") else f"Option<{text}>"
            if field == "type":
                out.append('    #[serde(rename = "type")]')
                field = "kind"
            out.append(f"    pub {field}: {text},")
        out += ["}", ""]
    return "\n".join(out[:-1]) + "\n"


OUTPUTS = {
    ROOT / "sdks/rust-node/src/api_types.rs": render_rust,
    ROOT / "sdks/typescript/src/api-types.ts": render_typescript,
    ROOT / "sdks/python-node/wrfcoin_node/api_types.py": render_python,
}


def main() -> int:
    parser = argparse.ArgumentParser()
    parser.add_argument("--check", action="store_true")
    args = parser.parse_args()
    schemas = kit_schemas(yaml.safe_load(SPEC.read_text(encoding="utf-8")))
    stale = False
    for path, render in OUTPUTS.items():
        text = render(schemas)
        if not args.check:
            path.write_text(text, encoding="utf-8")
        elif not path.is_file() or path.read_text(encoding="utf-8") != text:
            print(f"ERROR: {path.relative_to(ROOT)} is stale; run scripts/generate_sdk_types.py")
            stale = True
    if args.check and not stale:
        print("SDK types match the spec")
    return int(stale)


if __name__ == "__main__":
    raise SystemExit(main())
