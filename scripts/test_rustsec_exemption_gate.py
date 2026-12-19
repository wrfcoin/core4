"""Offline checks for the advisory policy. No registry access or Rust compiler required."""

import shutil
import subprocess
import tempfile
import unittest
from pathlib import Path


class RustSecPolicy(unittest.TestCase):
    def setUp(self):
        temp = tempfile.TemporaryDirectory()
        self.addCleanup(temp.cleanup)
        root = Path(temp.name)
        (root / "scripts").mkdir()
        (root / ".cargo").mkdir()
        self.script = root / "scripts" / "rustsec-exemption-gate.sh"
        shutil.copyfile(Path(__file__).with_name(self.script.name), self.script)
        self.policy = root / ".cargo" / "audit.toml"
        self.lock = root / "Cargo.lock"
        self.policy.write_text("[advisories]\nignore = []\n")
        self.lock.write_text('[[package]]\nname = "hickory-proto"\nversion = "0.26.4"\n')

    def run_gate(self):
        return subprocess.run(["bash", self.script], capture_output=True, text=True)

    def test_current_lock_and_no_exceptions(self):
        self.assertEqual(self.run_gate().returncode, 0)

    def test_exception_requires_review(self):
        self.policy.write_text('[advisories]\nignore = ["RUSTSEC-2026-0118"]\n')
        result = self.run_gate()
        self.assertNotEqual(result.returncode, 0)
        self.assertIn("require a reviewed", result.stderr)

    def test_retired_package_alongside_supported_one(self):
        for name, version in [
            ("hickory-proto", "0.25.2"),
            ("tracing-subscriber", "0.2.25"),
            ("yamux", "0.12.1"),
            ("core2", "0.4.0"),
        ]:
            with self.subTest(name=name):
                with self.lock.open("a") as lock:
                    lock.write(f'[[package]]\nname = "{name}"\nversion = "{version}"\n')
                result = self.run_gate()
                self.assertNotEqual(result.returncode, 0)
                self.assertIn(f"{name} {version}", result.stderr)
                self.lock.write_text('[[package]]\nname = "hickory-proto"\nversion = "0.26.4"\n')

    def test_missing_or_malformed_inputs_fail(self):
        for path in [self.lock, self.policy]:
            original = path.read_text()
            for value in ["", "bad ["]:
                with self.subTest(path=path.name, value=value):
                    path.write_text(value)
                    self.assertNotEqual(self.run_gate().returncode, 0)
            path.write_text(original)


if __name__ == "__main__":
    unittest.main()
