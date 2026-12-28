#!/usr/bin/env python3
"""Run the quick repository checks that CI runs on a pull request, on your own computer.

    python3 scripts/fast_checks.py            # compare with origin/main
    python3 scripts/fast_checks.py --base REF # compare with another base
    python3 scripts/fast_checks.py --list     # what runs, and what does not and why

About a minute. Commit first: some checks compare commits. It needs git, node and
`pip install pyyaml detect-secrets==1.5.0`. It never builds: `cargo` is replaced
by a stub that fails, so nothing here can start a Rust build.

CHECKS and NOT_RUN below are the one list. scripts/test_fast_checks.py reads the
workflows and fails when a pull request runs a script that neither of them names.
It does not notice test suites (`npm test`, `python -m unittest`) or commands
written out in a workflow.
"""
import argparse
import concurrent.futures
import json
import os
import re
import subprocess
import sys
import tempfile
import time
from pathlib import Path

ROOT = Path(__file__).resolve().parents[1]
WORKFLOWS = ROOT / ".github" / "workflows"
CHECK_TIMEOUT_SECONDS = 300

# One command per line, as CI runs it. {base} is the merge base, {base_tree} a copy
# of the files there, {tmp} an empty folder.
CHECKS = """
python3 scripts/check_secret_leak.py
python3 scripts/test_check_secret_leak.py
python3 scripts/check_secret_copies.py
python3 scripts/check_wycheproof_vendor.py
python3 scripts/check_wycheproof_vendor.py --self-test
python3 scripts/check_determinism_fixture_shape.py
python3 scripts/check_determinism_fixture_shape.py --self-test
node scripts/check-package-commands.mjs
node --test scripts/check-package-commands.test.mjs
node --test scripts/package-scripts.test.mjs
node scripts/check-cross-chain-release-surface.mjs
node scripts/check-cross-chain-release-surface.mjs --self-test
node sdks/extensions/check-retired-components.mjs
python3 scripts/generate_sdk_types.py --check
python3 scripts/check_launch_api_spec.py
python3 scripts/test_check_launch_api_spec.py
python3 scripts/check_rpc_surface.py
python3 scripts/check_toolchain_pin.py
python3 scripts/check_toolchain_pin.py --self-test
python3 scripts/check_disclaimer_surfaces.py
python3 scripts/check_bincode_boundary_attrs.py
python3 scripts/check_bincode_boundary_attrs.py --self-test
python3 scripts/test_check_bincode_boundary_attrs.py
python3 scripts/check_determinism.py --baseline scripts/determinism_baseline.json --anchor-ref {base}
python3 scripts/check_determinism.py --check-workflow-paths
python3 scripts/check_serde_json_float_features.py --self-test
python3 scripts/check_no_panic_on_input.py --baseline scripts/panic_input_baseline.json
python3 scripts/check_no_panic_on_input.py --ratchet {base_tree}/scripts/panic_input_baseline.json scripts/panic_input_baseline.json --migrations scripts/panic_input_baseline.migrations
python3 scripts/check_no_panic_on_input.py --self-test
python3 scripts/check_unsafe_justified.py --baseline scripts/unsafe_baseline.json --base-root {base_tree}
python3 scripts/check_unsafe_justified.py --self-test
python3 scripts/check_public_workflow_policy.py
python3 scripts/test_public_workflow_policy.py
python3 scripts/test_public_admission_outcomes.py
python3 scripts/test_hosted_heavy_build_disk.py
python3 scripts/schedule_trigger_lint.py
python3 scripts/test_ratchet_covers_admission_inputs.py
python3 scripts/test_fast_checks.py
python3 scripts/check_terminal_skip_guards.py
python3 scripts/test_assert_gate_results.py
python3 scripts/test_determinism_matrix_gate.py
python3 scripts/check_workflow_path_coverage.py --anchor-ref {base}
python3 scripts/check_workflow_path_coverage.py --self-test
python3 scripts/test_check_workflow_path_coverage.py
python3 scripts/check_workflow_inventory.py
python3 scripts/check_workflow_inventory.py --self-test
python3 scripts/test_check_workflow_inventory.py
python3 scripts/test_relevance_nightly.py
python3 scripts/check_named_test_targets.py --preflight-only
python3 scripts/check_named_test_targets.py --self-test
python3 scripts/cargo_test_nonvacuous.py --self-test
python3 scripts/test_cargo_test_nonvacuous.py
python3 scripts/test_check_crate_execution_floor.py
python3 scripts/package_test_baseline_gate.py --preflight-only
python3 scripts/package_test_baseline_gate.py --self-test
python3 scripts/test_package_test_baseline_gate.py
python3 scripts/check_merge_admission.py --self-test
python3 scripts/test_check_merge_admission.py
python3 scripts/test_compare_state_roots.py
python3 scripts/test_public_fixture_checkout.py
python3 scripts/test_release_gates.py
python3 scripts/test_release_records.py
python3 scripts/adversarial_suite.py --self-test
python3 scripts/adversarial_suite.py --check-corpus
bash scripts/adversarial_pipefail_probe.sh
bash scripts/attest_build.sh --self-test
node --test packaging/windows/test_sync_status.cjs
node tests/security/check-collector-health.test.cjs
node tests/security/fetch-ambient-weather-multi.test.cjs
""".strip().splitlines()

# What a pull request can run in CI and is left out here, and why. A name alone
# means every use of that script that is not in CHECKS.
NOT_RUN = {
    "scripts/release_intake.py": "The digests command needs the four real Windows outputs. test_release_records.py covers the intake fixtures.",
    "scripts/check_determinism.py --self-test": "takes almost a minute; run it when you change that script",
    "scripts/determinism_repair_probe.sh": "takes half a minute; run it when you change check_determinism.py",
    "scripts/check_named_test_targets.py": "starts a Rust build or test",
    "scripts/check_serde_json_float_features.py": "asks cargo for the dependency tree",
    "scripts/integration_test_ratchet.py": "asks cargo for the list of test targets; needed when you add a test file",
    "scripts/check_toolchain_pin.py --runtime": "asks the installed Rust toolchain",
    "scripts/cargo_test_nonvacuous.py": "starts a Rust build or test",
    "scripts/package_test_baseline_gate.py --package": "starts a Rust build or test",
    "scripts/adversarial_suite.py --run": "starts a Rust build or test",
    "scripts/adversarial_suite.py --compare --roots": "compares the results of two Rust runs",
    "scripts/emit_determinism_matrix.py": "starts a Rust build or test",
    "scripts/compare_state_roots.py": "compares the results of several CI machines",
    "scripts/check_crate_execution_floor.py": "reads the log of a Rust test run",
    "scripts/run-phase3c-security-api.sh": "starts a Rust build or test",
    "scripts/check_first_transfer.py": "builds the developer kits and runs their first programs, Rust among them",
    "tools/cli/WrfcoinCLI/scripts/launch_api_contract_smoke.sh": "needs a built node",
    "tests/security/test-quality-events-restart-consistency.sh": "starts a node",
    "sdks/java/regenerate.sh": "needs Docker",
    "scripts/assert_gate_results.py": "reads the results of other CI jobs",
    "scripts/check_merge_admission.py --repo": "asks GitHub; its CI step may fail",
    "scripts/check_unsafe_justified.py --inventory": "only prints a list",
    "scripts/check_workflow_inventory.py --workflows-dir": "CI expects this one to fail, on a broken example",
}

# detect-secrets is called by the workflow itself, not by a script of ours.
SECRET_SCAN_SKIPS = re.compile(
    r"^\.secrets\.baseline$|\.lock$|package-lock\.json$|node_modules/"
    r"|^shared-protocol/tests/fixtures/wycheproof/upstream/|^tests/integration/fixtures/determinism/expected_roots\.json$"
)

_CALL = re.compile(r"(?:^|[;&|(]|\bif\s|!\s|\bthen\s|\bdo\s)\s*(?:python3?|node|bash|sh)\s+(?P<args>[^;&|)]*)|(?:^|[;&|(]\s*)(?P<direct>\./[\w./-]+\.(?:sh|py)[^;&|)]*)")
_FILE = re.compile(r"^(?:\./)?([\w.-]+/)*[\w.-]+\.(?:py|mjs|cjs|js|sh)$")


ANY = "options chosen while the step runs"


def signature(words):
    """(script, its options without their values) of one command, or None."""
    for at, word in enumerate(words):
        if _FILE.match(word):
            before = [w for w in words[:at] if w.startswith("--")]
            after = []
            for w in words[at + 1:]:
                if w == "--" or w.startswith((">", "2>", "<")):
                    break
                if w.startswith("--"):
                    after.append(w.split("=")[0])
                elif "[@]" in w:
                    after.append(ANY)
            return word.removeprefix("./"), tuple(sorted(set(before + after)))
        if not word.startswith("-"):
            return None
    return None


def workflow_calls(text):
    """Every repository script that one workflow runs on a pull request."""
    import yaml

    document = yaml.safe_load(text) or {}
    events = document.get("on", document.get(True)) or {}
    if "pull_request" not in events:
        return set()
    calls = set()
    for job in (document.get("jobs") or {}).values():
        for step in job.get("steps") or []:
            run = re.sub(r"\\\n\s*", " ", step.get("run") or "")
            for line in run.splitlines():
                if line.strip().startswith("#"):
                    continue
                for match in _CALL.finditer(line.strip()):
                    found = signature((match["args"] or match["direct"]).replace('"', "").replace("'", "").split())
                    if found:
                        calls.add(found)
    return calls


def unknown_calls(calls, checks=None, not_run=None):
    """The calls that neither CHECKS nor NOT_RUN names."""
    run_here = {signature(c.split()[1:]) for c in (CHECKS if checks is None else checks)}
    left_out = {signature(name.split()) for name in (NOT_RUN if not_run is None else not_run)}
    scripts_run_here = {script for script, _ in run_here}
    return {
        (script, options)
        for script, options in calls
        if (script, options) not in run_here | left_out
        and (script, ()) not in left_out
        and not (ANY in options and script in scripts_run_here)
    }


def scan_changed_files_for_secrets(base, env):
    """CI scans every file; here the ones this branch changes, against the same baseline."""
    names = subprocess.run(
        ["git", "diff", "--name-only", "--diff-filter=d", "-z", base], cwd=ROOT, check=True, capture_output=True, text=True
    ).stdout.split("\0")
    names = [n for n in names if n and not SECRET_SCAN_SKIPS.search(n)]
    if not names:
        return 0, "no file to scan"
    scan = subprocess.run(
        [sys.executable, "-m", "detect_secrets", "scan", "--no-verify", *names], cwd=ROOT, env=env, capture_output=True, text=True
    )
    if scan.returncode:
        return 1, scan.stderr or "detect-secrets failed; pip install detect-secrets==1.5.0"
    baseline = json.loads((ROOT / ".secrets.baseline").read_text())["results"]
    new = [
        f"not in .secrets.baseline: {name}:{hit['line_number']} {hit['type']}"
        for name, hits in json.loads(scan.stdout)["results"].items()
        for hit in hits
        if hit["hashed_secret"] not in {known_hit["hashed_secret"] for known_hit in baseline.get(name, [])}
    ]
    return int(bool(new)), "\n".join(new)


def main():
    parser = argparse.ArgumentParser(description=__doc__.split("\n")[0])
    parser.add_argument("--base", default="origin/main")
    parser.add_argument("--jobs", type=int, default=min(8, os.cpu_count() or 1))
    parser.add_argument("--list", action="store_true")
    options = parser.parse_args()
    if options.list:
        print("runs:", *(f"  {c}" for c in CHECKS), "  detect-secrets on the changed files", sep="\n")
        print("does not run:", *(f"  {name}: {why}" for name, why in NOT_RUN.items()), sep="\n")
        return 0

    def git(*args):
        return subprocess.run(["git", *args], cwd=ROOT, check=True, capture_output=True, text=True).stdout.strip()

    base = git("merge-base", options.base, "HEAD")
    print(git("log", "-1", "--format=%H %s"))
    print(f"base {base}")
    before = git("status", "--porcelain")
    if before:
        print("note: there are uncommitted changes; a pull request will not have them")

    with tempfile.TemporaryDirectory(prefix="core4-fast-checks-") as folder:
        tmp = Path(folder)
        for name in ("bin", "base", "tmp"):
            (tmp / name).mkdir()
        stub = tmp / "bin" / "cargo"
        stub.write_text('#!/bin/sh\necho "fast_checks.py does not start cargo: cargo $*" >&2\nexit 97\n')
        stub.chmod(0o755)
        archive = subprocess.run(["git", "archive", base], cwd=ROOT, check=True, capture_output=True).stdout
        subprocess.run(["tar", "-x", "-C", tmp / "base"], input=archive, check=True)
        python = str(Path(sys.executable).parent)
        env = {
            **os.environ,
            "PATH": os.pathsep.join([str(tmp / "bin"), python, os.environ["PATH"]]),
            "PYTHONDONTWRITEBYTECODE": "1",
        }

        def run(command):
            started = time.monotonic()
            if command is None:
                name = "detect-secrets on the changed files"
                code, output = scan_changed_files_for_secrets(base, env)
            else:
                name = command
                filled = [w.format(base=base, base_tree=tmp / "base", tmp=tmp / "tmp") for w in command.split()]
                try:
                    done = subprocess.run(
                        filled, cwd=ROOT, env=env, stdin=subprocess.DEVNULL, stdout=subprocess.PIPE,
                        stderr=subprocess.STDOUT, text=True, errors="replace", timeout=CHECK_TIMEOUT_SECONDS,
                    )
                    code, output = done.returncode, done.stdout
                except subprocess.TimeoutExpired:
                    code, output = 1, f"no result after {CHECK_TIMEOUT_SECONDS} seconds"
            return name, code, output, time.monotonic() - started

        failed = 0
        with concurrent.futures.ThreadPoolExecutor(options.jobs) as pool:
            for name, code, output, seconds in pool.map(run, [None, *CHECKS]):
                print(f"{'ok  ' if code == 0 else 'FAIL'} {seconds:5.1f}s  {name}")
                if code:
                    failed += 1
                    print("\n".join("          " + line[:240] for line in output.rstrip().splitlines()[-20:]))
    if git("status", "--porcelain") != before:
        failed += 1
        print("FAIL        a check changed files in this folder; see `git status`")
    print(f"{len(CHECKS) + 1} checks, {failed} failed. Rust tests and clippy are not among them.")
    return int(failed > 0)


if __name__ == "__main__":
    sys.exit(main())
