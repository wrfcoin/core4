"""The guard in launcher_test_guard.ps1 must refuse before any launcher code runs.

Each case weakens it in one way. The name left real is a read-only one, and the launcher code is never
loaded in these cases, so even a broken guard would change nothing on the PC.
"""

from __future__ import annotations

import re
import shutil
import subprocess
import sys
import tempfile
import unittest
from pathlib import Path

HERE = Path(__file__).resolve().parent

CASES = r"""
param([string]$Launcher, [string]$Work)
$ErrorActionPreference = 'Stop'
Set-StrictMode -Version 3.0
. (Join-Path (Split-Path -Parent $Launcher) 'launcher_test_guard.ps1')
function Try-Guard([string]$Name, [string]$File, [string[]]$Leave, [string]$Test = $PSCommandPath) {
    # Only builds the text; none of it is run here.
    try { $safe = Get-SafeLauncher $File $Test $Leave; $said = "allowed $($safe.Code.Length -gt 1000)" } catch { $said = "$($_.Exception.Message)" }
    [System.IO.File]::WriteAllText((Join-Path $Work "$Name.txt"), $said)
}
function With([string]$Line) {
    $file = Join-Path $Work 'changed.ps1'
    [System.IO.File]::WriteAllText($file, [System.IO.File]::ReadAllText($Launcher) + "`nfunction Invoke-Extra {`n$Line`n}`n")
    return $file
}
Try-Guard 'as it is' $Launcher @()
$badDispatch = Join-Path $Work 'dispatch.ps1'
$source = [System.IO.File]::ReadAllText($Launcher)
$changed = $source.Replace("'BackgroundCheck' { Invoke-BackgroundCheck }", "'BackgroundCheck' { Get-Service }")
if ($source -ceq $changed) { throw 'dispatch mutation missed' }
[System.IO.File]::WriteAllText($badDispatch, $changed)
Try-Guard 'unchecked dispatch' $badDispatch @()
Try-Guard 'one real name' $Launcher @('Get-ScheduledTask')
Try-Guard 'new command' (With 'Get-Service') @()
Try-Guard 'task program' (With 'schtasks.exe /query') @()
Try-Guard 'dynamic' (With '& $name') @()
Try-Guard 'method' (With '[System.Diagnostics.Process]::GetProcesses()') @()
Try-Guard 'member' (With '$p.Kill()') @()
Try-Guard 'object' (With 'New-Object -ComObject Schedule.Service') @()
Try-Guard 'registry' (With "Test-Path 'HKCU:\Software'") @()
$own = Join-Path $Work 'own.ps1'
[System.IO.File]::WriteAllText($own, 'Get-ScheduledTask')
Try-Guard 'test script' $Launcher @() $own
$env:GITHUB_ACTIONS = ''
try { $null = Get-RealLauncher $Launcher; $said = 'allowed' } catch { $said = "$($_.Exception.Message)" }
[System.IO.File]::WriteAllText((Join-Path $Work 'real elsewhere.txt'), $said)
"""


def find_powershell() -> tuple[str, bool] | None:
    for name in ("powershell", "pwsh"):
        if exe := shutil.which(name):
            return exe, False
    if sys.platform.startswith("linux") and shutil.which("wslpath"):
        for name in ("powershell.exe", "pwsh.exe"):
            if exe := shutil.which(name):
                return exe, True
    return None


class Guard(unittest.TestCase):
    def test_every_harness_loads_the_launcher_through_the_guard(self) -> None:
        for path in sorted(HERE.glob("test_*.py")):
            text = path.read_text(encoding="utf-8")
            with self.subTest(path.name):
                if path != Path(__file__).resolve():
                    self.assertNotIn("Parser]::ParseFile", text, "loads the launcher by itself")
                for code in re.findall(r"\[scriptblock\]::Create\(([^\n]*)", text):
                    self.assertRegex(code, r"^\$(safe|real)\.Code\)|^\$a\.Extent\.Text\)")

    def test_the_guard_refuses_before_anything_runs(self) -> None:
        ps = find_powershell()
        if ps is None:
            raise unittest.SkipTest("PowerShell not available (the Windows CI job runs these)")
        exe, windows_paths = ps

        def arg(p: Path) -> str:
            return subprocess.run(["wslpath", "-w", str(p)], check=True, capture_output=True, text=True).stdout.strip() if windows_paths else str(p)

        with tempfile.TemporaryDirectory() as tmp:
            work = Path(tmp)
            (work / "cases.ps1").write_text(CASES, encoding="utf-8")
            out = subprocess.run([exe, "-NoProfile", "-NonInteractive", "-ExecutionPolicy", "Bypass", "-File", arg(work / "cases.ps1"),
                                  "-Launcher", arg(HERE / "wrfcoin-node.ps1"), "-Work", arg(work)],
                                 capture_output=True, text=True, errors="replace", timeout=180)
            said = {p.stem: p.read_text(encoding="utf-8-sig") for p in work.glob("*.txt")}
        self.assertEqual(out.returncode, 0, out.stderr or out.stdout)
        self.assertEqual(said.pop("as it is"), "allowed True")
        self.assertIn("GitHub-hosted runner only", said.pop("real elsewhere"))
        expected = {"unchecked dispatch": "Get-Service", "one real name": "Get-ScheduledTask", "new command": "Get-Service", "task program": "schtasks.exe",
                    "dynamic": "a command known only when it runs: $name", "method": "[System.Diagnostics.Process]::GetProcesses",
                    "member": ".Kill()", "object": "New-Object -ComObject", "registry": "the registry (HKCU:)",
                    "test script": "the test script's own Get-ScheduledTask"}
        self.assertEqual(set(said), set(expected))
        for name, reached in expected.items():
            with self.subTest(name):
                self.assertTrue(said[name].startswith("launcher test guard: nothing was run"), said[name])
                self.assertIn(reached, said[name])

    def test_every_test_that_loads_the_launcher_uses_the_guard(self) -> None:
        users = [p for p in HERE.glob("test_launcher_*.py") if p != Path(__file__).resolve() and "[string]$Launcher" in p.read_text(encoding="utf-8")]
        self.assertGreaterEqual(len(users), 4)
        for path in users:
            with self.subTest(path.name):
                text = path.read_text(encoding="utf-8")
                self.assertEqual(text.count("param([string]$Launcher"), len(re.findall(r"= Get-(?:Safe|Real)Launcher \$Launcher", text)))
                self.assertNotIn("Parser]::Parse", text)


if __name__ == "__main__":
    unittest.main()
