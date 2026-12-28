#!/usr/bin/env python3
"""Extract the launch_api method/path ledger from its Actix registration."""

from __future__ import annotations

import argparse
import json
import re
from pathlib import Path

ROUTE_RE = re.compile(
    r'\.route\(\s*"(?P<path>[^"]+)"\s*,\s*web::(?P<method>get|post|put|delete|patch)\(\)',
    re.DOTALL,
)


# `web::resource("/path")` with `.route(web::post().to(handler))` inside it.
RESOURCE_RE = re.compile(r'web::resource\(\s*"(?P<path>[^"]+)"\s*\)')
RESOURCE_ROUTE_RE = re.compile(
    r"\.route\(\s*web::(?P<method>get|post|put|delete|patch)\(\)\s*\.to\((?P<handler>[\w:]+)\)"
)
HANDLER_RE = re.compile(r"\s*\.to\((?P<handler>[\w:]+)\)")
DELEGATE_RE = re.compile(r"\b(\w+)\(\s*&?req\b")
ROLE_RE = re.compile(r"\brequire_role\([^;{]*?ApiRole::(\w+)")
CFG_RE = re.compile(r"#\[cfg\((?P<expr>[^\n]*)\)\]\s*\n(?P<stmt>\s*let\b)")
FEATURE_RE = re.compile(r'feature\s*=\s*"([^"]+)"')
_LINE_COMMENT_RE = re.compile(r"//[^\n]*")
_MASK_RE = re.compile(r'"(?:\\.|[^"\\])*"|//[^\n]*')


def _mask(source: str) -> str:
    """Blank out string literals and line comments, keeping offsets."""
    return _MASK_RE.sub(lambda m: re.sub(r"[^\n]", " ", m.group(0)), source)


def _cfg_spans(source: str) -> list[tuple[int, int, str]]:
    """(start, end, feature) for each `#[cfg(feature = ..)] let ...;` statement."""
    masked = _mask(source)
    spans = []
    for match in CFG_RE.finditer(masked):
        features = FEATURE_RE.findall(source[match.start() : match.end()])
        if not features:
            continue
        depth = 0
        index = match.start("stmt")
        while index < len(masked):
            char = masked[index]
            if char in "({[":
                depth += 1
            elif char in ")}]":
                depth -= 1
            elif char == ";" and depth == 0:
                break
            index += 1
        spans.append((match.end(), index, "+".join(features)))
    return spans


def _feature_for(route_path: str) -> str | None:
    if route_path.startswith("/debug/"):
        return "dev-endpoints"
    if route_path.startswith("/zk/"):
        return "zk"
    if route_path.startswith("/execution/"):
        return "execution"
    if route_path in {"/network/stats"} or route_path.startswith(
        "/network/peer"
    ) or route_path.startswith("/network/dht/"):
        return "p2p"
    return None


def parse_routes(path: str | Path) -> list[dict[str, str | None]]:
    source = Path(path).read_text(encoding="utf-8")
    governance_start = source.find('web::scope("/governance")')
    governance_end = source.find('.route("/enhanced_security/status"', governance_start)
    spans = _cfg_spans(source)
    routes: list[dict[str, str | None]] = []
    for match in ROUTE_RE.finditer(source):
        route_path = match.group("path")
        if governance_start <= match.start() < governance_end:
            route_path = "/governance" + route_path
        routes.append(
            {
                "method": match.group("method").upper(),
                "path": route_path,
                "feature": next(
                    (name for lo, hi, name in spans if lo <= match.start() < hi),
                    _feature_for(route_path),
                ),
                "handler": (h := HANDLER_RE.match(source, match.end())) and h.group("handler"),
            }
        )
    seen = {(item["method"], item["path"]) for item in routes}
    resources = list(RESOURCE_RE.finditer(source))
    for index, match in enumerate(resources):
        # A resource ends where the next resource or path-first route starts.
        stops = [len(source)] + [m.start() for m in resources[index + 1 : index + 2]]
        following = ROUTE_RE.search(source, match.end())
        if following:
            stops.append(following.start())
        inner = list(RESOURCE_ROUTE_RE.finditer(source, match.end(), min(stops)))
        if not inner:
            raise ValueError(f"resource without a readable route: {match.group('path')}")
        for route in inner:
            key = (route.group("method").upper(), match.group("path"))
            if key in seen:  # the same path mounted twice behind different guards
                continue
            seen.add(key)
            routes.append(
                {
                    "method": key[0],
                    "path": key[1],
                    "feature": next(
                        (name for lo, hi, name in spans if lo <= match.start() < hi),
                        _feature_for(key[1]),
                    ),
                    "handler": route.group("handler"),
                }
            )
    return sorted(routes, key=lambda item: (str(item["path"]), str(item["method"])))


def _function_body(source: str, name: str) -> str | None:
    match = re.search(
        rf"^(?P<indent>[ ]*)(?:pub(?:\([a-z]+\))? )?(?:async )?fn {name}\b", source, re.MULTILINE
    )
    if match is None:
        return None
    end = source.find(f"\n{match.group('indent')}}}\n", match.start())
    return _LINE_COMMENT_RE.sub("", source[match.start() : end])


def _role_in(source: str, name: str, seen: set[str]) -> str | None:
    seen.add(name)
    body = _function_body(source, name)
    if body is None:
        return None
    role = ROLE_RE.search(body)
    if role:
        return role.group(1).lower()
    # A handler may hand the request to a helper in the same file that checks the role.
    for helper in DELEGATE_RE.findall(body.split("{", 1)[-1]):
        if helper not in seen and (found := _role_in(source, helper, seen)):
            return found
    return None


def handler_role(routes_path: str | Path, handler: str) -> str:
    """The weakest role `handler` accepts, read from its `require_role` call.

    `public` when neither the handler nor a same-file helper it passes the request to
    makes that call; `unread` when this reader cannot tell (the websocket authenticates
    in its own handshake).
    """
    module, _, name = handler.rpartition("::")
    module = {"zk_handlers": "zk", "privacy_handlers": "privacy"}.get(module, module)
    source_path = Path(routes_path).parent / f"{module}.rs"
    if not source_path.is_file():
        return "unread"
    source = source_path.read_text(encoding="utf-8")
    if _function_body(source, name) is None:
        return "unread"
    return _role_in(source, name, set()) or "public"


def main() -> int:
    parser = argparse.ArgumentParser()
    parser.add_argument(
        "path",
        nargs="?",
        default="native-chain/src/bin/launch_api/routes/mod.rs",
    )
    parser.add_argument("--json", action="store_true")
    args = parser.parse_args()
    routes = parse_routes(args.path)
    if args.json:
        print(json.dumps(routes, indent=2))
    else:
        for route in routes:
            suffix = f" [{route['feature']}]" if route["feature"] else ""
            print(f"{route['method']} {route['path']}{suffix}")
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
