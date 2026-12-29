#!/usr/bin/env python3
"""Check launch_api role profiles and the measured inputs to release provenance.

General signed binaries (including Windows) and the operator image support
production, snapshots, sync and optional upgrade notice fetching. The separate
Windows client build needs HSM support but does not include peer notice fetching.
Check the exact ordered lists, not subsets: no extra feature is implicitly safe.
This checks build inputs, not hardware operation or binary reproducibility.
"""

from __future__ import annotations

import argparse
import json
import os
import re
import shlex
import sys
from pathlib import Path

ROOT = Path(__file__).resolve().parents[1]
GENERAL = "full-mining,p2p,hsm,upgrade-notice-fetch,local-proposal-reservation,pin-rejection-fence,share-block-slots"
WINDOWS_CLIENT = "full-mining,p2p,hsm"
ARM = "aarch64-unknown-linux-gnu"


def require(condition: bool, reason: str) -> None:
    if not condition:
        raise ValueError(reason)


def check_signing(text: str) -> None:
    definitions = re.findall(r"^\s*RELEASE_NODE_FEATURES:\s*(.*)$", text, re.M)
    require(definitions == [f"'{GENERAL}'"], f"signed node requires exactly {GENERAL}")
    # Narrow checks against the two known Bash array templates. Fail closed on
    # a new build shape until its artifact role has been reviewed.
    lines = [line.strip() for line in text.splitlines() if not line.lstrip().startswith("#")]
    commands = [line for line in lines if "cargo build" in line and "--bin launch_api" in line]
    expected = ('build_cmd=(cargo build --release --locked --bin launch_api '
                '--target "${{ matrix.target }}" --features "${RELEASE_NODE_FEATURES}")')
    require(commands == [expected, expected], "signed node build arrays must use the shared profile")
    require(lines.count("CARGO_FEATURES=${RELEASE_NODE_FEATURES}") == 2,
            "signed node manifest templates must record the shared profile")
    # Verify feature manifests before signing and run the pinned-signer verifier before upload.
    require("Verify release feature manifests before signing" in text,
            "sign-binaries must check CARGO_FEATURES manifests before signing")
    sign_check_pos = text.index("Verify release feature manifests before signing")
    detach_sign_pos = text.index("--detach-sign")
    require(sign_check_pos < detach_sign_pos,
            "manifest feature check must run before signing any artifact")
    pre_sign_block = text[sign_check_pos:detach_sign_pos]
    require('feature_lines=$(grep -c \'^CARGO_FEATURES=\' "$manifest" || true)' in pre_sign_block
            and 'if [[ "$feature_lines" -ne 1 ]]; then' in pre_sign_block
            and 'manifest="${binary}.build-manifest.env"' in pre_sign_block
            and 'if [[ ! -f "$manifest" ]]; then' in pre_sign_block,
            "pre-sign manifest check must check every expected binary and require exactly one CARGO_FEATURES line")
    require("Verify all signatures" in text,
            "verify-signatures must include the expected-set signature verification step")
    verify_all_pos = text.index("Verify all signatures")
    verifier_pos = text.index("Verify binary digests, pinned signer, provenance, and features")
    require(verify_all_pos < verifier_pos,
            "Verify all signatures must run before digest/signer verification")
    verify_all_block = text[verify_all_pos:verifier_pos]
    require("RELEASE_SIGNING_FINGERPRINTS: ${{ vars.RELEASE_SIGNING_FINGERPRINTS }}" in verify_all_block,
            "Verify all signatures must pass RELEASE_SIGNING_FINGERPRINTS")
    require("Verify binary digests, pinned signer, provenance, and features" in text,
            "verify-signatures must include the pinned-signer verification step")
    attach_pos = text.index("\n  attach-to-release:\n")
    require(verifier_pos < attach_pos,
            "verify_release_digest_signer.py must run before attach-to-release uploads")
    verifier_block = text[verifier_pos:attach_pos]
    for flag in (
        "scripts/verify_release_digest_signer.py",
        "--expected-fingerprint",
        "--require-provenance",
        '--expected-features "${RELEASE_NODE_FEATURES}"',
        'read -r -a fprs <<< "$RELEASE_SIGNING_FINGERPRINTS"',
        "== *$'\\n'*",
        '^[0-9A-Fa-f]{40}$',
        'gpg --batch --export "${fprs[@]}"',
    ):
        require(flag in verifier_block,
                f"verify_release_digest_signer.py step missing {flag}")


def check_node_command(text: str, role: str, expected: str) -> None:
    # Join Dockerfile continuations and ignore auxiliary CLI/attester builds.
    commands = []
    for line in text.replace("\\\n", " ").splitlines():
        if line.lstrip().startswith("#") or "cargo build" not in line:
            continue
        args = shlex.split(line[line.index("cargo build"):], comments=True)
        if "launch_api" in args:
            commands.append(args)
    require(len(commands) == 1, f"{role} requires one launch_api command")
    require(commands[0] == shlex.split(expected), f"{role} launch_api command or feature list drifted")


def check_client(text: str) -> None:
    check_node_command(text, "Windows client",
                       f"cargo build --release --locked --bin launch_api --features {WINDOWS_CLIENT}")


def check_container(text: str) -> None:
    check_node_command(text, "operator container",
                       f"cargo build --release --locked -p wrfcoin-native-chain --bin launch_api --features {GENERAL}")


def unique_fields(pairs):
    result = {}
    for key, value in pairs:
        require(key not in result, f"duplicate field: {key}")
        result[key] = value
    return result


def check_evidence(manifest: Path, command_file: Path, build_info: Path, target: str) -> None:
    fields = unique_fields(line.split("=", 1) for line in manifest.read_text(encoding="utf-8").splitlines())
    for key, value in {
        "BUILD_TARGET": target,
        "CARGO_PACKAGE": "wrfcoin-native-chain",
        "CARGO_BIN": "launch_api",
        "CARGO_FEATURES": GENERAL,
    }.items():
        require(fields.get(key) == value, f"manifest {key} must be {value}")

    commit = fields.get("SOURCE_COMMIT", "")
    require(re.fullmatch(r"[0-9a-f]{40}", commit) is not None and commit != "0" * 40,
            "manifest SOURCE_COMMIT must be a full nonzero Git revision")
    command = command_file.read_text(encoding="utf-8").strip()
    info = json.loads(build_info.read_text(encoding="utf-8"), object_pairs_hook=unique_fields)
    require(isinstance(info, dict) and info.get("buildCommand") == command,
            "buildCommand differs from measured command")
    # Parse the workflow's printf %q output without executing it. Comparing all
    # arguments also refuses duplicate feature flags, -F and --all-features.
    prefix = ["RUSTFLAGS=-C target-cpu=generic"]
    if target == ARM:
        runner_temp = os.environ.get("RUNNER_TEMP", "")
        require(Path(runner_temp).is_absolute(), "ARM64 verification requires an absolute RUNNER_TEMP")
        root = Path(runner_temp) / "arm64-openssl/usr"
        target_env = target.upper().replace("-", "_")
        prefix.extend([
            f"CARGO_TARGET_{target_env}_LINKER=aarch64-linux-gnu-gcc",
            f"{target_env}_OPENSSL_INCLUDE_DIR={root}/include",
            f"{target_env}_OPENSSL_LIB_DIR={root}/lib/aarch64-linux-gnu",
        ])
    # Both build jobs record the embedded source revision after any cross
    # compiler settings. It must agree with the independent manifest field.
    prefix.append(f"WRFCOIN_BUILD_COMMIT={commit}")
    expected = prefix + ["cargo", "build", "--release", "--locked", "--bin", "launch_api",
                         "--target", target, "--features", GENERAL]
    require(len(command.splitlines()) == 1 and shlex.split(command) == expected,
            f"measured build must use the signed node profile for {target}")


def main() -> int:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--dockerfile", type=Path, help="also check infra's Dockerfile.core")
    parser.add_argument("--manifest", type=Path)
    parser.add_argument("--command-file", type=Path)
    parser.add_argument("--build-info", type=Path)
    parser.add_argument("--target")
    args = parser.parse_args()
    evidence = (args.manifest, args.command_file, args.build_info, args.target)
    if any(arg is not None for arg in evidence) and not all(evidence):
        parser.error("supply --manifest, --command-file, --build-info and --target together")
    try:
        workflows = ROOT / ".github/workflows"
        check_signing((workflows / "release-signing.yml").read_text(encoding="utf-8"))
        check_client((workflows / "windows-node-build.yml").read_text(encoding="utf-8"))
        if args.dockerfile:
            check_container(args.dockerfile.read_text(encoding="utf-8"))
        if args.target:
            check_evidence(*evidence)
    except (OSError, ValueError) as exc:
        print(f"release features: {exc}", file=sys.stderr)
        return 1
    print("Release feature profiles OK" + (f", measured inputs OK for {args.target}" if args.target else ""))
    return 0


if __name__ == "__main__":
    sys.exit(main())
