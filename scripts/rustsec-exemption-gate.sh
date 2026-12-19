#!/usr/bin/env bash
# An advisory exception requires an independently reviewed executable guard.
# No exceptions remain. Check the lock as well as the policy so the retired
# packages cannot silently return as optional or platform-specific dependencies.
set -euo pipefail
cd "$(dirname "${BASH_SOURCE[0]}")/.."

python3 - <<'PY'
import sys
import tomllib
from pathlib import Path

config = tomllib.loads(Path(".cargo/audit.toml").read_text(encoding="utf-8"))
if config["advisories"]["ignore"] != []:
    sys.exit("::error::cargo audit exemptions require a reviewed reachability guard")

packages = tomllib.loads(Path("Cargo.lock").read_text(encoding="utf-8"))["package"]
if not packages:
    sys.exit("::error::empty Cargo.lock")
retired = {
    ("hickory-proto", "0.25.2"),
    ("tracing-subscriber", "0.2.25"),
    # Left with libp2p 0.57: yamux 0.12.1 (GHSA-vxx9-2994-q338) and the yanked
    # core2 0.4.0 (RUSTSEC-2026-0105). cargo audit reports yanked crates only as
    # informational warnings, so core2 needs this guard to stay out.
    ("yamux", "0.12.1"),
    ("core2", "0.4.0"),
}
for package in packages:
    dep = package["name"], package["version"]
    if dep in retired:
        sys.exit(f"::error::retired dependency {dep[0]} {dep[1]} returned to Cargo.lock")

print("rustsec-exemptions: no exemptions or retired packages")
PY
