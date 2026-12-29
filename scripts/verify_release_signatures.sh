#!/usr/bin/env bash
#
# Verify that every artifact a release is supposed to produce carries a valid
# detached GPG signature (#2300).
#
# WHY THIS IS NOT A LOOP OVER *.asc
#
# The previous verification step in .github/workflows/release-signing.yml was:
#
#     for sig in *.asc; do
#       base_file="${sig%.asc}"
#       if [ -f "$base_file" ]; then gpg --verify "$sig" "$base_file" || FAILED=true; fi
#     done
#
# With no signatures present, Bash leaves `*.asc` literal, `*` is not a file, the
# body never runs, and the step prints "All signatures verified successfully!" and
# exits 0. A signature gate that reports success when NOTHING is signed is worse
# than no gate, because a release manager reads the green and ships.
#
# `shopt -s nullglob` alone does not fix this. It turns the bogus single iteration
# into zero iterations — still exit 0. The defect is not the glob; it is that the
# loop is driven by what was FOUND rather than by what was EXPECTED. A loop over
# discovered signatures can never notice a missing one.
#
# So this script derives the expected set from what the release actually builds,
# and asserts a signature for each. The expected set mirrors
# release-signing.yml's own "Sign all binaries" and "Create combined checksum
# file" steps:
#
#   * every `wrfcoin-node-*` artifact that is not itself a
#     .sha256/.sha512/.sig/.asc side-file, and
#   * CHECKSUMS.txt, and
#   * SHA256SUMS (#2151), which "Sign SHA256SUMS" also signs
#
# Structure is checked before crypto, deliberately: "no signature exists" and
# "the signature is invalid" are different failures and a release manager needs
# to be told which. It also means the structural half is testable without keys.
#
# Usage:  RELEASE_SIGNING_FINGERPRINTS="<40-hex> [...]" verify_release_signatures.sh [artifacts-dir]
#     or: verify_release_signatures.sh [artifacts-dir] --expected-fingerprint <40-hex> [...]
# Exit:   0 all expected artifacts present and validly signed by a pinned primary key
#         1 anything missing, orphaned, duplicated, unpinned or cryptographically invalid

set -uo pipefail

SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
DIR="artifacts"
DIR_SET=0
CLI_FPRS=()
FAILED=0

while [ $# -gt 0 ]; do
    case "$1" in
        --expected-fingerprint)
            if [ $# -lt 2 ]; then
                echo "::error::--expected-fingerprint requires a 40-hex primary fingerprint" >&2
                exit 1
            fi
            CLI_FPRS+=("$2")
            shift 2
            ;;
        *)
            if [ "$DIR_SET" -ne 0 ]; then
                echo "::error::unexpected argument '$1'" >&2
                exit 1
            fi
            DIR="$1"
            DIR_SET=1
            shift
            ;;
    esac
done

fail() {
    echo "  ERROR: $*" >&2
    FAILED=1
}

# --- Pinned primary-key allowlist (required; fail closed when omitted) --------
PINNED_FPRS=()
if [ "${#CLI_FPRS[@]}" -gt 0 ]; then
    for raw in "${CLI_FPRS[@]}"; do
        if [[ "$raw" == *$'\n'* || "$raw" == *$'\r'* ]]; then
            echo "::error::expected fingerprint must be a single line" >&2
            exit 1
        fi
        norm="${raw// /}"
        norm="${norm^^}"
        if [[ ! "$norm" =~ ^[0-9A-F]{40}$ ]]; then
            echo "::error::expected fingerprint '$raw' is not a 40-hex primary fingerprint" >&2
            exit 1
        fi
        PINNED_FPRS+=("$norm")
    done
else
    RAW_PINS="${RELEASE_SIGNING_FINGERPRINTS:-}"
    if [[ "$RAW_PINS" == *$'\n'* || "$RAW_PINS" == *$'\r'* ]]; then
        echo "::error::RELEASE_SIGNING_FINGERPRINTS must be a single line of space-separated 40-hex primary fingerprints" >&2
        exit 1
    fi
    if [[ -z "${RAW_PINS// /}" ]]; then
        echo "::error::RELEASE_SIGNING_FINGERPRINTS is required and must pin at least one 40-hex primary fingerprint" >&2
        exit 1
    fi
    read -r -a RAW_LIST <<< "$RAW_PINS"
    for raw in "${RAW_LIST[@]}"; do
        norm="${raw^^}"
        if [[ ! "$norm" =~ ^[0-9A-F]{40}$ ]]; then
            echo "::error::RELEASE_SIGNING_FINGERPRINTS entry '$raw' is not a 40-hex primary fingerprint" >&2
            exit 1
        fi
        PINNED_FPRS+=("$norm")
    done
fi

if [ "${#PINNED_FPRS[@]}" -eq 0 ]; then
    echo "::error::at least one pinned 40-hex primary fingerprint is required" >&2
    exit 1
fi

PIN_ARGS=()
for fpr in "${PINNED_FPRS[@]}"; do
    PIN_ARGS+=(--expected-fingerprint "$fpr")
done

if [ ! -d "$DIR" ]; then
    echo "::error::artifact directory '$DIR' does not exist" >&2
    exit 1
fi

cd "$DIR" || exit 1

echo "Verifying release signatures in $(pwd)"

# --- Expected set -------------------------------------------------------------
# Built from the artifacts themselves, not from the signatures, so a missing
# signature is visible. `nullglob` so a non-matching pattern yields nothing
# rather than the literal pattern.
shopt -s nullglob

EXPECTED=()
for f in wrfcoin-node-*; do
    if [ -L "$f" ]; then
        fail "refusing symlinked release artifact '$f'"
        continue
    fi
    [ -f "$f" ] || continue
    case "$f" in
        *.sha256 | *.sha512 | *.sig | *.asc) continue ;;
    esac
    EXPECTED+=("$f")
done

# A release with no binaries is not a release. Without this, an empty directory
# would satisfy "every expected artifact is signed" vacuously — the same
# emptiness bug one level up.
if [ ${#EXPECTED[@]} -eq 0 ]; then
    echo "::error::no release binaries (wrfcoin-node-*) found in $DIR — refusing to report success over an empty artifact set" >&2
    exit 1
fi

# The signed checksum file is part of the contract, not optional.
if [ -L CHECKSUMS.txt ]; then
    fail "refusing symlinked CHECKSUMS.txt"
elif [ -f CHECKSUMS.txt ]; then
    EXPECTED+=("CHECKSUMS.txt")
else
    fail "CHECKSUMS.txt is missing; the release must publish a signed checksum file"
fi

if [ -f SHA256SUMS ]; then
    EXPECTED+=("SHA256SUMS")
else
    fail "SHA256SUMS is missing; the release must publish a signed SHA256SUMS"
fi

echo "Expected signed artifacts (${#EXPECTED[@]}):"
for f in "${EXPECTED[@]}"; do echo "    $f"; done

# --- Structural checks --------------------------------------------------------
echo ""
echo "Checking every expected artifact has exactly one signature..."
for f in "${EXPECTED[@]}"; do
    if [ -L "$f.asc" ]; then
        fail "refusing symlinked signature file '$f.asc'"
    elif [ ! -f "$f.asc" ]; then
        fail "$f is NOT SIGNED (expected $f.asc)"
    elif [ ! -s "$f.asc" ]; then
        fail "$f.asc is empty"
    else
        # Exactly ONE detached signature per artifact (#2300 criterion 2). A duplicate or
        # extra signature still passes `gpg --verify`, which succeeds on any one valid
        # signature and never counts them. So "duplicated", which this gate's contract
        # promises to reject, has to be checked structurally, before crypto. The release
        # signs each artifact once with one key.
        #
        # Count actual OpenPGP signature PACKETS, not ASCII-armor headers (#2350). Two
        # valid signature packets can live under a SINGLE `BEGIN PGP SIGNATURE` header
        # (dearmor two detached sigs, concatenate the packets, re-armor as one block);
        # `gpg --verify` accepts that and reports both good, while `grep -c` on the header
        # still returns 1 — so counting headers is fail-open for a duplicated signature.
        # `gpg --list-packets` parses the OpenPGP structure and emits one
        # `:signature packet:` record per signature, catching both the multi-header and
        # the multi-packet-single-header representations.
        sig_packets=$(gpg --list-packets -- "$f.asc" 2>/dev/null | grep -c ':signature packet:' || true)
        if [ "${sig_packets:-0}" -ne 1 ]; then
            fail "$f.asc contains ${sig_packets:-0} signature packet(s); exactly one is required (duplicate or malformed signature)"
        fi
    fi
done

# Orphaned signatures: an .asc whose base artifact is absent means either the
# artifact was dropped or the signature belongs to something unpublished.
echo "Checking for orphaned or unexpected signatures..."
for sig in *.asc; do
    if [ -L "$sig" ]; then
        fail "refusing symlinked signature file '$sig'"
        continue
    fi
    base="${sig%.asc}"
    if [ ! -f "$base" ]; then
        fail "orphaned signature $sig has no corresponding artifact '$base'"
        continue
    fi
    is_expected=0
    for f in "${EXPECTED[@]}"; do
        [ "$f" = "$base" ] && is_expected=1 && break
    done
    if [ "$is_expected" -eq 0 ]; then
        fail "unexpected signature $sig — '$base' is not in the expected artifact set"
    fi
done

if [ "$FAILED" -ne 0 ]; then
    echo ""
    echo "::error::release artifact set failed structural signature checks — see errors above" >&2
    exit 1
fi

# --- Cryptographic verification against pinned primary allowlist --------------
echo ""
echo "Verifying signatures with GPG against pinned primary key allowlist..."
KEYRING="$(mktemp)"
trap 'rm -f "$KEYRING"' EXIT
if ! gpg --batch --export "${PINNED_FPRS[@]}" > "$KEYRING" || [ ! -s "$KEYRING" ]; then
    echo "::error::pinned GPG keyring export is empty" >&2
    exit 1
fi
for f in "${EXPECTED[@]}"; do
    if err=$(python3 "$SCRIPT_DIR/verify_release_digest_signer.py" \
        --verify-detached-only \
        --data "$f" \
        --sig "$f.asc" \
        --keyring "$KEYRING" \
        "${PIN_ARGS[@]}" 2>&1 >/dev/null); then
        echo "  OK    $f"
    else
        fail "$f.asc failed pinned-signer verification: $err"
    fi
done

if [ "$FAILED" -ne 0 ]; then
    echo ""
    echo "::error::one or more signatures failed GPG verification" >&2
    exit 1
fi

echo ""
echo "All ${#EXPECTED[@]} expected artifacts are present and validly signed."
