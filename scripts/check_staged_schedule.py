#!/usr/bin/env python3
"""One-time offline review of a fixture against three pinned public source files."""

from hashlib import sha256
import json
from pathlib import Path
import re
import sys

ROOT = Path(__file__).resolve().parents[1]
# Public PR head and SHA-256 hashes of the reviewed Rust files only.
BASE = "adb8896864414c3616d5df89c7c5d732b7c07b45"  # pragma: allowlist secret
FIXTURE = ROOT / "shared-protocol/tests/common/staged-mainnet-schedule.json"
SOURCES = {
    "src/crypto/mainnet.rs": "0c7ebf2983a02275d862e2b5d0271317d374ab4e78144cc78805fca3bbd50fd7",  # pragma: allowlist secret
    "src/crypto/chain_binding.rs": "225b48a468810f961846742339f491374fa36d39fde9325ba69ad8954da4157c",  # pragma: allowlist secret
    "tests/common/mainnet_fixture.rs": "7f7ea4b6f60720053337f9d467613a0ab82a03662f632ac246033fec5b479a3f",  # pragma: allowlist secret
}
DEFERRED = ["paymaster", "transfer_fee_burn"]
KEY = "station_submitter_key"
LIMIT = "device_submission_limit"
PAY = "late_data_pay"


def require(ok, message):
    if not ok:
        raise ValueError(message)


def unique(pairs):
    result = dict(pairs)
    require(len(result) == len(pairs), "duplicate JSON field")
    return result


def read(path):
    return json.loads(path.read_text(encoding="utf-8"), object_pairs_hook=unique)


def source(root=ROOT):
    files = {}
    for name, expected in SOURCES.items():
        data = (root / "shared-protocol" / name).read_bytes()
        require(sha256(data).hexdigest() == expected, "review source drift in " + name)
        files[name] = data.decode("utf-8")
    spec = files["src/crypto/mainnet.rs"]
    body = spec.split("const FEATURES: &[&str] = &[", 1)[1].split("];", 1)[0]
    names = re.findall(r'"([a-z0-9_]+)"', body)
    original = (
        files["tests/common/mainnet_fixture.rs"].split('concat!("0:v2",', 1)[1].split(")),", 1)[0]
    )
    ordered = re.findall(r'",2:([a-z0-9_]+)"', original)
    require(
        len(ordered) == len(set(names)) == len(names) == 27 and set(ordered) == set(names),
        "base roster",
    )
    require(set(names).isdisjoint(DEFERRED), "base fee pair")
    rules = files["src/crypto/chain_binding.rs"]
    for constant in (
        "DEVICE_SUBMISSION_LIMIT_SUBMITTER_KEY_LEAD_BLOCKS",
        "LATE_DATA_PAY_DEVICE_LIMIT_LEAD_BLOCKS",
    ):
        require("pub const " + constant + ": u64 = 2_000;" in rules, "station lead rule changed")
    return ordered


def check(packet, ordered):
    require(
        type(packet) is dict
        and set(packet) == {"purpose", "chain_id", "network_id", "deferred", "entries"},
        "fixture fields",
    )
    require(packet["purpose"] == "review_only", "review scope")
    require((packet["chain_id"], packet["network_id"]) == ("111", "mainnet"), "network identity")
    require(packet["deferred"] == DEFERRED, "fee pair must stay deferred")
    entries = packet["entries"]
    require(
        type(entries) is list and len(entries) == 28 and entries[0] == "0:v2", "version or count"
    )
    heights = {}
    for field in entries[1:]:
        require(
            isinstance(field, str) and re.fullmatch(r"[1-9][0-9]{0,19}:[a-z][a-z0-9_]*", field),
            "entry format",
        )
        number, name = field.split(":")
        require(name not in heights and name not in DEFERRED, "duplicate or deferred feature")
        heights[name] = int(number)
    require(list(heights) == ordered, "roster or order")
    require(heights[LIMIT] >= heights[KEY] + 2000, "device lead")
    require(heights[PAY] >= heights[LIMIT] + 2000, "late pay lead")
    require(
        heights == {name: {LIMIT: 2002, PAY: 4002}.get(name, 2) for name in ordered},
        "unexpected activation",
    )
    return heights


def flags(heights, h):
    keys = h >= heights[KEY]
    limit = h >= heights[LIMIT]
    effective = limit and h >= heights[KEY] + 2000
    return (keys, limit, effective, h >= heights[PAY])


def main():
    if len(sys.argv) > 2:
        raise ValueError("usage: check_staged_schedule.py [fixture.json]")
    ordered = source()
    staged = check(read(Path(sys.argv[1]) if len(sys.argv) == 2 else FIXTURE), ordered)
    original = dict.fromkeys(ordered, 2)
    print("Review source", BASE)
    print("27 named entries, 25 unchanged at 2, both fee features deferred")
    print(
        "height   current   proposed    bits: submitter, device flag, effective device limit, late pay"
    )
    for h in (1, 2, 2001, 2002, 4001, 4002):
        before, after = (
            "".join(str(int(bit)) for bit in flags(row, h)) for row in (original, staged)
        )
        print(f"{h:>6}   {before}      {after}")
    print(
        "HOLD: both lead intervals fit, but this revision requires all 27 base features at height 2."
    )


if __name__ == "__main__":
    try:
        main()
    except (ValueError, OSError, KeyError, IndexError, TypeError) as exc:
        print("REFUSED:", exc, file=sys.stderr)
        sys.exit(1)
