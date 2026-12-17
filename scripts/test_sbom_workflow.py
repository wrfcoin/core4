#!/usr/bin/env python3
"""Offline regression checks for the CycloneDX publishing gate."""

import shlex
import unittest
from pathlib import Path

import yaml

WORKFLOW = Path(__file__).resolve().parents[1] / ".github/workflows/sbom-generate.yml"
JOBS = yaml.safe_load(WORKFLOW.read_text())["jobs"]


class SbomWorkflow(unittest.TestCase):
    def test_generate_the_declared_schema(self):
        steps = JOBS["generate-sbom"]["steps"]
        runs = {step["name"]: step["run"] for step in steps if "run" in step}
        # The npm generator defaults to 1.7, unsupported by CLI v0.27.1.
        npm = runs["Generate Node.js SBOM (CycloneDX)"].replace("\\\n", " ")
        command = shlex.split(next(line for line in npm.splitlines() if "cyclonedx-npm" in line))
        self.assertEqual(command[0], "cyclonedx-npm")
        self.assertIn("npm install -g @cyclonedx/cyclonedx-npm@7.0.1", runs["Install SBOM tools"])
        self.assertIn("--spec-version", command)
        self.assertEqual(command[command.index("--spec-version") + 1], "1.5")
        self.assertIn("cyclone_dx_json_1_5", runs["Generate Rust SBOM (CycloneDX)"])
        self.assertEqual(runs["Merge SBOMs"].count('"format": "CycloneDX 1.5"'), 2)

    def test_strict_validation_before_upload_and_after_download(self):
        for job in ("generate-sbom", "verify-sbom"):
            with self.subTest(job=job):
                steps = JOBS[job]["steps"]
                if job == "generate-sbom":
                    upload = next(
                        i
                        for i, step in enumerate(steps)
                        if step.get("uses", "").startswith("actions/upload-artifact@")
                    )
                    steps = steps[:upload]
                else:
                    download = next(
                        i
                        for i, step in enumerate(steps)
                        if step.get("uses", "").startswith("actions/download-artifact@")
                    )
                    steps = steps[download + 1 :]
                commands = [
                    shlex.split(line)
                    for step in steps
                    if not step.get("continue-on-error") and "if" not in step
                    for line in step.get("run", "").splitlines()
                    if line.strip().startswith("cyclonedx validate ")
                ]
                for ecosystem in ("npm", "rust"):
                    self.assertIn(
                        [
                            "cyclonedx",
                            "validate",
                            "--input-file",
                            f"sbom/{ecosystem}-sbom.cdx.json",
                            "--input-format",
                            "json",
                            "--fail-on-errors",
                        ],
                        commands,
                    )


if __name__ == "__main__":
    unittest.main()
