"""The hosted smoke tests delete a WRFCoin folder, so smoke_guard.ps1 must stop them anywhere else."""

from __future__ import annotations

import subprocess
import tempfile
import unittest
from pathlib import Path

from test_launcher_attester_autostart import find_powershell

HERE = Path(__file__).resolve().parent
WORKFLOW = (HERE.parent.parent / ".github" / "workflows" / "windows-node-build.yml").read_text(encoding="utf-8")

# The guard itself only reads; LOCALAPPDATA points into a scratch folder first.
CASES = r"""
param([string]$Guard, [string]$Work)
$ErrorActionPreference = 'Stop'
$env:LOCALAPPDATA = $Work
function Try-Guard([string]$Name, $Ci, $Actions, $Runner) {
    $env:CI = $Ci; $env:GITHUB_ACTIONS = $Actions; $env:RUNNER_ENVIRONMENT = $Runner
    try { . $Guard; "$Name|runs" } catch { "$Name|$($_.Exception.Message)" }
}
Try-Guard 'hosted' 'true' 'true' 'github-hosted'
Try-Guard 'self-hosted' 'true' 'true' 'self-hosted'
Try-Guard 'no runner kind' 'true' 'true' $null
Try-Guard 'a PC' $null $null $null
$null = New-Item -ItemType Directory -Path (Join-Path $Work 'WRFCoin')
Try-Guard 'hosted, folder exists' 'true' 'true' 'github-hosted'
. { $env:CI = 'true'; Remove-Item (Join-Path $Work 'WRFCoin'); . $Guard; $null = New-Item -ItemType Directory -Path (Join-Path $Work 'WRFCoin'); Move-SmokeData 'x' }
Try-Guard 'after moving aside' 'true' 'true' 'github-hosted'
"kept|$(Test-Path -LiteralPath (Join-Path $Work 'WRFCoin-smoke-x'))"
"""


class SmokeGuard(unittest.TestCase):
    def test_each_smoke_test_starts_with_the_guard(self) -> None:
        for name, line, first in (("smoke_upgrade.ps1", ". (Join-Path $PSScriptRoot 'smoke_guard.ps1')", "\nAssert-Installs"),
                                  ("smoke_preview12_upgrade.ps1", ". (Join-Path $PSScriptRoot 'smoke_guard.ps1')", "\ntry {")):
            text = (HERE / name).read_text(encoding="utf-8")
            with self.subTest(name):
                self.assertLess(text.index("\n" + line + "\n"), text.index(first))
                self.assertLess(text.index("\n" + line + "\n"), text.index("Start-Process"))
        step = WORKFLOW[WORKFLOW.index("- name: Smoke test - install"):]
        self.assertLess(step.index("          . .\\packaging\\windows\\smoke_guard.ps1\n"), step.index("Start-Process"))
        # Each leaves no folder for the next.
        self.assertIn("\n          Move-SmokeData 'install'\n", step)
        self.assertIn("\nMove-SmokeData 'upgrade'\n", (HERE / "smoke_upgrade.ps1").read_text(encoding="utf-8"))

    def test_only_a_hosted_runner_without_the_folder_goes_on(self) -> None:
        ps = find_powershell()
        if ps is None:
            self.skipTest("PowerShell not available (the Windows CI job runs this)")
        exe, windows_paths = ps

        def arg(p: Path) -> str:
            return subprocess.run(["wslpath", "-w", str(p)], check=True, capture_output=True, text=True).stdout.strip() if windows_paths else str(p)

        with tempfile.TemporaryDirectory() as tmp:
            (Path(tmp) / "work").mkdir()
            cases = Path(tmp) / "cases.ps1"
            cases.write_text(CASES, encoding="utf-8")
            out = subprocess.run([exe, "-NoProfile", "-NonInteractive", "-ExecutionPolicy", "Bypass", "-File", arg(cases),
                                  "-Guard", arg(HERE / "smoke_guard.ps1"), "-Work", arg(Path(tmp) / "work")],
                                 capture_output=True, text=True, errors="replace", timeout=120)
        self.assertEqual(out.returncode, 0, out.stderr or out.stdout)
        said = dict(line.split("|", 1) for line in out.stdout.splitlines() if "|" in line)
        hosted = "refusing to run: not a GitHub-hosted runner"
        self.assertEqual(said, {"hosted": "runs", "self-hosted": hosted, "no runner kind": hosted, "a PC": hosted,
                                "hosted, folder exists": "refusing to run: a WRFCoin folder already exists in LOCALAPPDATA",
                                "after moving aside": "runs", "kept": "True"})


if __name__ == "__main__":
    unittest.main()
