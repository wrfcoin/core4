#!/usr/bin/env python3
"""scripts/fast_checks.py must name every script that a pull request runs in CI."""
import unittest

import fast_checks

WORKFLOW = """
on:
  pull_request:
jobs:
  one:
    steps:
      - run: python3 scripts/new_check.py --strict value
      - run: |
          # python3 scripts/only_a_comment.py
          set -e; node --test scripts/new.test.mjs | tee log
          if ! bash scripts/new_probe.sh; then exit 1; fi
          python3 scripts/long.py \\\\
            --option x -- test --not-an-option
          python3 scripts/chosen.py "${args[@]}"
          python scripts/plain_python.py
          python3 -m pip install pyyaml
"""


class FastChecks(unittest.TestCase):
    def ci_calls(self):
        calls = set()
        for path in fast_checks.WORKFLOWS.glob("*.yml"):
            calls |= fast_checks.workflow_calls(path.read_text())
        return calls

    def test_every_script_that_ci_runs_is_listed(self):
        calls = self.ci_calls()
        self.assertGreater(len(calls), 60, "the workflows were not read")
        missing = sorted(" ".join([script, *options]) for script, options in fast_checks.unknown_calls(calls))
        self.assertEqual(missing, [], "add these to CHECKS, or to NOT_RUN with a reason, in scripts/fast_checks.py")

    def test_what_is_left_out_is_still_in_ci(self):
        calls = self.ci_calls()
        scripts = {script for script, _ in calls}
        for name in fast_checks.NOT_RUN:
            script, options = fast_checks.signature(name.split())
            self.assertTrue((script, options) in calls if options else script in scripts, f"{name} left CI")

    def test_every_listed_file_exists(self):
        for command in fast_checks.CHECKS:
            script, _ = fast_checks.signature(command.split()[1:])
            self.assertTrue((fast_checks.ROOT / script).is_file(), command)

    def test_a_new_check_is_noticed(self):
        calls = fast_checks.workflow_calls(WORKFLOW)
        self.assertEqual(
            calls,
            {
                ("scripts/new_check.py", ("--strict",)),
                ("scripts/new.test.mjs", ("--test",)),
                ("scripts/new_probe.sh", ()),
                ("scripts/long.py", ("--option",)),
                ("scripts/chosen.py", (fast_checks.ANY,)),
                ("scripts/plain_python.py", ()),
            },
        )
        self.assertEqual(fast_checks.unknown_calls(calls), calls)
        # A listed script with an option that is not listed is a new check too.
        self.assertTrue(fast_checks.unknown_calls({("scripts/check_secret_leak.py", ("--new",))}))
        self.assertFalse(fast_checks.unknown_calls({("scripts/check_secret_leak.py", ())}))

    def test_a_workflow_that_pull_requests_do_not_start_is_ignored(self):
        self.assertEqual(fast_checks.workflow_calls(WORKFLOW.replace("pull_request", "workflow_dispatch")), set())


if __name__ == "__main__":
    unittest.main()
