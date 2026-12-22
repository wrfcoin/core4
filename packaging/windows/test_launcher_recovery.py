"""Checks on wrfcoin-node.ps1's automatic recovery (the WRFCoin Recovery task).

-Action RecoveryTimer registers a per-user Scheduled Task, \\WRFCoin\\WRFCoin Recovery,
that runs -Action Recover every 5 minutes. One pass starts a node that crashed and
restarts one that is stuck, but only a node the user started and did not stop, at most
3 times in 24 hours, and never one that stopped or refuses blocks for a reason of its own.

The source checks need no PowerShell. The behaviour checks run the launcher's own
functions, with its own limits, under PowerShell with the clock, the node and its
answers stubbed; they are skipped where PowerShell is missing (the Windows CI job runs
them). They register no task and touch no real node.
"""

from __future__ import annotations

import json
import re
import shutil
import subprocess
import sys
import tempfile
import unittest
from pathlib import Path

HERE = Path(__file__).resolve().parent
LAUNCHER_PATH = HERE / "wrfcoin-node.ps1"
LAUNCHER = LAUNCHER_PATH.read_text(encoding="utf-8")
INSTALLER = (HERE / "wrfcoin-node.iss").read_text(encoding="utf-8")
WORKFLOW = (HERE.parent.parent / ".github" / "workflows" / "windows-node-build.yml").read_text(encoding="utf-8")


def function_body(name: str) -> str:
    start = LAUNCHER.index(f"function {name}")
    end = LAUNCHER.index("\n}\n", start)
    return LAUNCHER[start:end]


RECOVERY = LAUNCHER[LAUNCHER.index("function Write-RecoveryLog"):LAUNCHER.index("function Register-RecoveryTimer")]


class Source(unittest.TestCase):
    def test_actions_are_offered_and_dispatched(self) -> None:
        self.assertIn("'RecoveryTimer', 'Recover', 'RecoveryOff', 'StopRecoveryTimer', ", LAUNCHER)
        self.assertIn("'RecoveryTimer' { Initialize-UserState; Register-RecoveryTimer }", LAUNCHER)
        self.assertIn("'Recover' { Initialize-UserState; Invoke-Recover }", LAUNCHER)
        self.assertIn("'RecoveryOff' { Initialize-UserState; Disable-Recovery }", LAUNCHER)
        self.assertIn("'StopRecoveryTimer' { Unregister-RecoveryTimer }", LAUNCHER)

    def test_task_is_per_user_limited_and_quiet(self) -> None:
        body = function_body("Register-RecoveryTimer")
        self.assertIn("-LogonType Interactive -RunLevel Limited", body)
        self.assertIn("-RepetitionInterval (New-TimeSpan -Minutes $RecoveryIntervalMinutes)", body)
        self.assertIn("-MultipleInstances IgnoreNew", body)
        self.assertIn("-Action Recover -Quiet", body)
        self.assertIn("-WindowStyle Hidden", body)
        self.assertIn("$RecoveryIntervalMinutes = 5", LAUNCHER)
        # Only an explicit "on" clears the opt-out, and node Start respects it.
        self.assertIn("if (-not $Automatic -and (Test-Path -LiteralPath $RecoveryOptOutFile))", body)
        self.assertIn("if (Test-Path -LiteralPath $RecoveryOptOutFile) { return }", function_body("Enable-Recovery"))

    def test_stop_marks_the_node_stopped_before_anything_else(self) -> None:
        body = function_body("Stop-Node")
        self.assertLess(body.index("Set-NodeWanted 'stopped'"), body.index("Enter-NodeLock"))
        self.assertLess(body.index("Enter-NodeLock"), body.index("Get-NodeProcess"))

    def test_recovery_never_kills_or_touches_user_data(self) -> None:
        for word in ("Stop-Process", "taskkill", ".Kill(", "Remove-Item", "$DataDir", "$TokenFile", "KeyFile", "$ReachableConfig"):
            self.assertNotIn(word, RECOVERY)
        self.assertIn("Stop-Node $false", RECOVERY)

    def test_setup_removes_the_task_before_it_replaces_files(self) -> None:
        body = INSTALLER[INSTALLER.index("function PrepareToInstall"):INSTALLER.index("procedure CurUninstallStepChanged")]
        removal = body.index("-Action StopRecoveryTimer -Quiet")
        # Only once nothing runs, and what runs is checked again afterwards.
        self.assertLess(body.index("if State = 10 then"), removal)
        self.assertIn("State := CheckRunning;", body[removal:])
        self.assertLess(removal, body.index("Result := 'WRFCoin is still running"))
        # The copy setup carries has no chain-888.conf beside it.
        self.assertIn("'Stop', 'StopAttester', 'StopRecoveryTimer') -and", LAUNCHER)

    def test_uninstall_removes_the_task_before_it_stops_the_node(self) -> None:
        section = INSTALLER[INSTALLER.index("[UninstallRun]"):INSTALLER.index("[UninstallDelete]")]
        self.assertLess(section.index('RunOnceId: "StopRecoveryTimer"'), section.index('RunOnceId: "StopNode"'))
        body = function_body("Unregister-RecoveryTimer")
        self.assertLess(body.index("Set-NodeWanted 'stopped'"), body.index("Enter-NodeLock"))
        self.assertLess(body.index("Enter-NodeLock"), body.index("Remove-RecoveryTask"))

    def test_start_menu_offers_on_and_off(self) -> None:
        self.assertRegex(INSTALLER, r'Name: "\{group\}\\Automatic Recovery On";[^\n]*-Action RecoveryTimer"')
        self.assertRegex(INSTALLER, r'Name: "\{group\}\\Automatic Recovery Off";[^\n]*-Action RecoveryOff"')

    def test_windows_smoke_exercises_a_real_crash(self) -> None:
        self.assertIn("-TaskName 'WRFCoin Recovery'", WORKFLOW)
        self.assertIn("-Action Recover -Quiet", WORKFLOW)
        self.assertIn("'Automatic Recovery Off.lnk'", WORKFLOW)


HARNESS = r"""
param([string]$Launcher, [string]$Conf, [string]$Root, [string]$OutFile)
$ErrorActionPreference = 'Stop'
Set-StrictMode -Version 3.0
$parseErrors = $null
$ast = [System.Management.Automation.Language.Parser]::ParseFile($Launcher, [ref]$null, [ref]$parseErrors)
if ($parseErrors.Count -gt 0) { throw "wrfcoin-node.ps1 does not parse: $($parseErrors[0])" }
foreach ($fn in $ast.FindAll({ param($n) $n -is [System.Management.Automation.Language.FunctionDefinitionAst] }, $false)) {
    . ([scriptblock]::Create($fn.Extent.Text))
}
$Quiet = $true; $NoBrowser = $true; $Action = 'Recover'
$DataDir = Join-Path $Root 'data'; $LogDir = Join-Path $Root 'logs'
foreach ($d in $DataDir, $LogDir) { $null = New-Item -ItemType Directory -Path $d -Force }
$LogFile = Join-Path $LogDir 'node.log'
# The launcher's own limits, file names and Ctrl+C helper, not copies of them.
foreach ($a in $ast.EndBlock.Statements) {
    if ($a -is [System.Management.Automation.Language.AssignmentStatementAst] -and
        $a.Left.Extent.Text -match '^\$(Recovery|NodeWanted|NodeExit|NodeLock|script:NodeLock|script:FailThrows|ConsoleCtrl)') {
        . ([scriptblock]::Create($a.Extent.Text))
    }
}
$NodeLockName = "Local\WRFCoinRecoveryTest$PID"
$NodeLockWaitMs = 1000
$Config = $Conf
$ReachableConfig = Join-Path $Root 'reachable.conf'
$LauncherLog = Join-Path $LogDir 'launcher.log'
$TokenFile = Join-Path $Root 'operator.token'
$ServerKeyFile = Join-Path $Root 'server.key'
$OraclePublicFile = Join-Path $Root 'oracle-public.txt'
$ReachableKeys = @('WRFCOIN_API_PORT', 'WRFCOIN_P2P_PORT'); $PortKeys = $ReachableKeys
$StopWaitSeconds = 2
[System.IO.File]::WriteAllText($TokenFile, 'test-operator-token')
$results = [ordered]@{}
# The Ctrl+C check gives up this process's console, so errors go to a file.
trap { [System.IO.File]::WriteAllText("$OutFile.error", "$_ $($_.InvocationInfo.PositionMessage)"); exit 1 }

# ---- the real pieces first: HTTP, the command line, start and stop ----
$listener = New-Object System.Net.Sockets.TcpListener([System.Net.IPAddress]::Loopback, 0)
$listener.Start()
$port = $listener.LocalEndpoint.Port
$server = [powershell]::Create().AddScript({
    param($l)
    foreach ($status in '503 Service Unavailable', '200 OK') {
        $c = $l.AcceptTcpClient(); $s = $c.GetStream()
        $buf = New-Object byte[] 4096; $null = $s.Read($buf, 0, 4096)
        $body = '{"status":"' + $status.Substring(0, 3) + '"}'
        $bytes = [Text.Encoding]::ASCII.GetBytes("HTTP/1.1 $status`r`nContent-Type: application/json`r`nContent-Length: $($body.Length)`r`nConnection: close`r`n`r`n$body")
        $s.Write($bytes, 0, $bytes.Length); $s.Flush(); $c.Close()
    }
}).AddArgument($listener)
$async = $server.BeginInvoke()
$first = Read-NodeJson "http://127.0.0.1:$port/readyz"
$second = Read-NodeJson "http://127.0.0.1:$port/readyz"
$null = $server.EndInvoke($async); $listener.Stop()
$none = Read-NodeJson "http://127.0.0.1:$port/readyz"
$results['http'] = @((Get-JsonField $first 'status'), (Get-JsonField $second 'status'), ($null -eq $none))

$script:Registered = 0
function Enable-Recovery { $script:Registered++ }
function Test-OracleKey { $false }
function Get-AttesterProcess { @() }
$script:Up = 0; $script:HealthCalls = 0
function Get-NodeProcess { if ($script:Up -gt 0) { @(1) } else { @() } }
# Nothing else answers before the start; the node answers after it.
function Test-Url([string]$Url) { $script:HealthCalls++; return ($script:HealthCalls -gt 1) }
$Exe = Join-Path $Root 'fake node.cmd'
function Start-Fake([string]$Code) {
    [System.IO.File]::WriteAllText($Exe, "@echo ran`r`n@exit /b $Code`r`n")
    $script:HealthCalls = 0
    Start-Node | Out-Null
    $deadline = (Get-Date).AddSeconds(20)
    while ((Get-Date) -lt $deadline) {
        try { $t = [System.IO.File]::ReadAllText($NodeExitFile).Trim(); if ($t) { return $t } } catch { }
        Start-Sleep -Milliseconds 100
    }
    return 'no exit code'
}
$results['exit codes'] = @((Start-Fake '-1073740791'), (Start-Fake '70'), (Start-Fake '0'))
$results['node log'] = [System.IO.File]::ReadAllText($LogFile).Trim()
$results['after start'] = @([System.IO.File]::ReadAllText($NodeWantedFile), $script:Registered, ($null -eq $script:NodeLock), ($env:WRFCOIN_AUTO_RESTART_STATUS_FILE -eq $RecoveryStateFile))
Stop-Node | Out-Null
$results['after stop'] = @([System.IO.File]::ReadAllText($NodeWantedFile), ($null -eq $script:NodeLock))
Remove-Item -LiteralPath $NodeExitFile; $script:HealthCalls = 0
Start-Node $false | Out-Null
Start-Sleep -Milliseconds 500
$results['recovery start after a stop'] = (Test-Path -LiteralPath $NodeExitFile)

# A process that sent Ctrl+C must still start children that obey Ctrl+C.
Add-Type -TypeDefinition $ConsoleCtrl
$obeyed = @()
foreach ($i in 1, 2) {
    $psi = New-Object System.Diagnostics.ProcessStartInfo
    $psi.FileName = Join-Path $env:SystemRoot 'System32\ping.exe'
    $psi.Arguments = '-n 60 127.0.0.1'
    $psi.UseShellExecute = $false; $psi.CreateNoWindow = $true
    $child = [System.Diagnostics.Process]::Start($psi)
    Start-Sleep -Seconds 1
    $null = [WrfcoinConsoleCtrl]::SendCtrlC([uint32]$child.Id)
    $obeyed += $child.WaitForExit(5000)
    if (-not $child.HasExited) { $child.Kill() }
}
$results['ctrl c'] = $obeyed

# ---- one pass at a time against a stubbed clock and node ----
$script:Now = 1800000000
$script:Starts = 0; $script:Stops = 0; $script:AttUp = $false; $script:AttStarts = 0
$script:StopWorks = $true; $script:UserStops = $false; $script:Answers = $true
function Get-UnixNow { $script:Now }
function Get-AttesterProcess { if ($script:AttUp) { @(1) } else { @() } }
function Start-Attester { $script:AttUp = $true; $script:AttStarts++ }
function Start-Node([bool]$ByUser = $true) {
    if ($ByUser) { Set-NodeWanted 'running'; Reset-Recovery } elseif (-not (Test-NodeWanted)) { return }
    if (Test-Path -LiteralPath $NodeExitFile) { Remove-Item -LiteralPath $NodeExitFile }
    $script:Up = 1; $script:Starts++
}
function Stop-Node([bool]$ByUser = $true) {
    $script:Stops++; $script:AttUp = $false
    if ($script:UserStops) { Set-NodeWanted 'stopped' }
    if (-not $script:StopWorks) { Fail 'the node is still shutting down after 120 s' }
    $script:Up = 0
}
function Read-NodeJson([string]$Url) {
    if (-not $script:Answers) { return $null }
    if ($Url -like '*/readyz') { return $script:Ready }
    return $script:Sync
}
function Healthy {
    $script:Ready = ConvertFrom-Json '{"checks":{"state_divergence":{"status":"ok"},"block_sync":{"sync_state":"downloading"}}}'
    $script:Sync = ConvertFrom-Json '{"chain_height":66203,"peer_count":3,"p2p_sync":{"state":"downloading","target_height":66900},"progress":{"no_progress_secs":1800,"import_refused":null,"auto_restart":null}}'
}
function Fresh([bool]$Running) {
    # A node the user started, with a clean history and log.
    foreach ($f in $RecoveryStateFile, $NodeExitFile, $RecoveryLog, $LogFile, $RecoveryOptOutFile) { if (Test-Path -LiteralPath $f) { Remove-Item -LiteralPath $f } }
    Healthy; Start-Node | Out-Null
    $script:Up = [int]$Running; $script:Starts = 0; $script:Stops = 0; $script:AttUp = $false; $script:AttStarts = 0
    $script:StopWorks = $true; $script:UserStops = $false; $script:Answers = $true
}
function Crash([string]$Code = '-1073740791') { $script:Up = 0; [System.IO.File]::WriteAllText($NodeExitFile, "$Code`r`n") }
function Pass([string]$Name) {
    Invoke-Recover
    $lines = @(Get-Content -LiteralPath $RecoveryLog)
    $results[$Name] = [ordered]@{ log = ($lines | ForEach-Object { $_ -replace '^\S+ ', '' }); starts = $script:Starts; stops = $script:Stops
        up = $script:Up; att = $script:AttStarts; locked = ($null -ne $script:NodeLock) }
}

Fresh $false; Crash; Pass 'crash'
foreach ($c in '0', '1', '70', '71', '101', '-1', '-1073741510') { Fresh $false; Crash $c; Pass "exit $c" }
Fresh $false; Pass 'exit not recorded'
Fresh $false; Crash; Set-NodeWanted 'stopped'; Pass 'crash after a user stop'
Fresh $false; Crash; Remove-Item -LiteralPath $NodeWantedFile; Pass 'never started'
Fresh $false; Crash; [System.IO.File]::WriteAllText($RecoveryOptOutFile, 'off'); Pass 'opted out'
foreach ($line in 'REFUSING TO START: x', 'P2P sync VALIDATION HALT at height 5', 'P2P checkpoint persistence failed source=x', 'redb storage error: x', 'EXIT_UPGRADE_REQUIRED: x') {
    Fresh $false; Crash; [System.IO.File]::WriteAllText($LogFile, "ok`r`n$line`r`nthread panicked`r`n"); Pass "crash after log: $line"
}
Fresh $true; $script:Sync.p2p_sync.state = 'validation_halted'; Pass 'halt seen'; Crash; Pass 'crash after a halt'

Fresh $true; Pass 'stuck'
Fresh $true; $script:AttUp = $true; Pass 'stuck with attester'
Fresh $true; $script:Sync.progress.no_progress_secs = 1799; Pass 'slow'
Fresh $true; $script:Sync.peer_count = 0; Pass 'no peers'
Fresh $true; $script:Sync.p2p_sync.target_height = 66203; Pass 'at the tip'
Fresh $true; $script:Answers = $false; Pass 'api silent'
Fresh $true; $script:Ready.checks.state_divergence.status = 'diverged'; Pass 'diverged'
Fresh $true; $script:Ready.checks.block_sync.sync_state = 'validation_halted'; Pass 'validation halt'
Fresh $true; $script:Ready.checks.block_sync.sync_state = 'stalled'; Pass 'missing genesis parent'
Fresh $true; $script:Sync.progress.import_refused = 'local_failure'; Pass 'refuses the block'
Fresh $true; [System.IO.File]::WriteAllText($LogFile, "Reorg aborted: failed to load checkpoint: x`r`n"); Pass 'storage error in the log'
Fresh $true; $script:Sync = ConvertFrom-Json '{"chain_height":66203,"peer_count":3,"p2p_sync":{"state":"downloading","target_height":66900}}'; Pass 'older node'
Fresh $true; $script:Ready = ConvertFrom-Json '{"status":"not_ready"}'; Pass 'readyz without checks'

Fresh $true; $script:UserStops = $true; Pass 'user stops during the restart'
Fresh $true; $script:StopWorks = $false; Pass 'slow stop'; Pass 'slow stop, next pass'
$script:Up = 0; [System.IO.File]::WriteAllText($NodeExitFile, '0'); $script:Now += 300; Pass 'slow stop, gone'

Fresh $true
$other = [powershell]::Create().AddScript({ param($n) $m = New-Object System.Threading.Mutex($true, $n); Start-Sleep -Seconds 4; $m.ReleaseMutex() }).AddArgument($NodeLockName)
$async = $other.BeginInvoke(); Start-Sleep -Seconds 2; Pass 'another start or stop'; $null = $other.EndInvoke($async)

# Limits, on the launcher's own numbers, across passes that keep nothing in memory.
Fresh $false; Crash; Pass 'limit: 1st'
$script:Now += 1799; Crash; Pass 'limit: too soon'
$script:Now += 1; Pass 'limit: 2nd'
$script:Now += 7199; Crash; Pass 'limit: too soon for the 3rd'
$script:Now += 1; Pass 'limit: 3rd'
$script:Now += 20000; Crash; Pass 'limit: 4th'
$script:Now += 864000; Pass 'limit: ten days on'
$results['state'] = [System.IO.File]::ReadAllText($RecoveryStateFile)
Start-Node | Out-Null; Crash; Pass 'limit: after a user start'
Fresh $false; Crash; Pass 'window: 1st'; $script:Now += 90000; Crash; Pass 'window: next day'
$results['window state'] = [System.IO.File]::ReadAllText($RecoveryStateFile)
# Something else holds the file for a moment: the pass waits and still counts.
Fresh $false; Crash; [System.IO.File]::WriteAllText("$RecoveryStateFile.tmp", '{}')
$hold = [powershell]::Create().AddScript({ param($p) $h = [System.IO.File]::Open($p, 'Open', 'Read', 'None'); Start-Sleep -Milliseconds 900; $h.Close() }).AddArgument("$RecoveryStateFile.tmp")
$async = $hold.BeginInvoke(); Start-Sleep -Milliseconds 400; Pass 'file held'; $null = $hold.EndInvoke($async)
$results['held state'] = [System.IO.File]::ReadAllText($RecoveryStateFile)
foreach ($bad in '{"restarts":[', '{}', '') { Fresh $false; Crash; [System.IO.File]::WriteAllText($RecoveryStateFile, $bad); Pass "bad state $bad" }

[System.IO.File]::WriteAllText($OutFile, (ConvertTo-Json -InputObject $results -Depth 5), (New-Object System.Text.UTF8Encoding($false)))
"""


def find_powershell() -> tuple[str, bool] | None:
    """(executable, needs Windows paths). Windows PowerShell first: the task runs under it."""
    for name in ("powershell", "pwsh"):
        exe = shutil.which(name)
        if exe:
            return exe, False
    if sys.platform.startswith("linux") and shutil.which("wslpath"):
        for name in ("powershell.exe", "pwsh.exe"):
            exe = shutil.which(name)
            if exe:
                return exe, True
    return None


class Behaviour(unittest.TestCase):
    r: dict = {}

    @classmethod
    def setUpClass(cls) -> None:
        ps = find_powershell()
        if ps is None:
            raise unittest.SkipTest("PowerShell not available (the Windows CI job runs these)")
        exe, windows_paths = ps
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            (root / "state").mkdir()
            harness = root / "harness.ps1"
            harness.write_text(HARNESS, encoding="utf-8")

            def arg(p: Path) -> str:
                if not windows_paths:
                    return str(p)
                return subprocess.run(["wslpath", "-w", str(p)], check=True, capture_output=True, text=True).stdout.strip()

            out = subprocess.run(
                [exe, "-NoProfile", "-NonInteractive", "-ExecutionPolicy", "Bypass", "-File", arg(harness),
                 "-Launcher", arg(LAUNCHER_PATH), "-Conf", arg(HERE / "chain-888.conf"), "-Root", arg(root / "state"),
                 "-OutFile", arg(root / "results.json")],
                capture_output=True, text=True, encoding="utf-8", errors="replace", timeout=300,
            )
            if out.returncode != 0 or not (root / "results.json").exists():
                error = root / "results.json.error"
                detail = error.read_text(encoding="utf-8-sig") if error.exists() else (out.stderr or out.stdout)
                raise AssertionError(f"harness failed ({out.returncode}): {detail}")
            cls.r = json.loads((root / "results.json").read_text(encoding="utf-8-sig"))

    def log(self, name: str) -> list[str]:
        log = self.r[name]["log"]
        return [log] if isinstance(log, str) else log

    def assert_untouched(self, name: str, pattern: str) -> None:
        with self.subTest(name):
            step = self.r[name]
            self.assertEqual((step["starts"], step["stops"]), (0, 0), step)
            self.assertRegex(self.log(name)[-1], pattern)
            self.assertFalse(step["locked"])

    # a. only a node the user wants
    def test_start_and_stop_record_what_the_user_wants(self) -> None:
        self.assertEqual(self.r["after start"], ["running", 3, True, True])
        self.assertEqual(self.r["after stop"], ["stopped", True])
        self.assertFalse(self.r["recovery start after a stop"], "a recovery start ran after the user's stop")

    def test_a_stopped_or_opted_out_node_stays_stopped(self) -> None:
        self.assert_untouched("crash after a user stop", "you stopped the node")
        self.assert_untouched("never started", "nothing to do")
        self.assert_untouched("opted out", r"off \(recovery\.off\)")

    def test_a_stop_during_a_restart_wins(self) -> None:
        step = self.r["user stops during the restart"]
        self.assertEqual((step["stops"], step["starts"], step["up"]), (1, 0, 0))
        self.assertEqual(self.log("user stops during the restart")[-1], "not started again: you stopped the node")

    def test_a_pass_never_overlaps_a_start_or_stop(self) -> None:
        self.assert_untouched("another start or stop", "is under way")

    # b. crash and stuck
    def test_cmd_records_the_exit_code(self) -> None:
        self.assertEqual(self.r["exit codes"], ["-1073740791", "70", "0"])
        self.assertEqual(self.r["node log"], "ran")

    def test_a_crash_is_started_again(self) -> None:
        step = self.r["crash"]
        self.assertEqual((step["starts"], step["stops"], step["up"]), (1, 0, 1))
        self.assertEqual(self.log("crash"), ["restarting (1 of 3 in 24 hours): the node crashed (exit 0xC0000409)", "node started again"])

    def test_a_stuck_node_is_stopped_cleanly_and_started(self) -> None:
        step = self.r["stuck"]
        self.assertEqual((step["starts"], step["stops"], step["up"], step["att"]), (1, 1, 1, 0))
        self.assertIn("stuck at block 66203 for 30 minutes with 3 peer(s) and target 66900", self.log("stuck")[0])
        self.assertEqual(self.r["stuck with attester"]["att"], 1, "the attester went down with the node and must come back")

    def test_slow_offline_or_current_is_not_stuck(self) -> None:
        self.assert_untouched("slow", "catching up")
        self.assert_untouched("no peers", "no peers")
        self.assert_untouched("at the tip", "up to date")
        self.assert_untouched("api silent", "does not answer")

    # c. never
    def test_a_deliberate_exit_is_left_alone(self) -> None:
        for code, why in {"0": "stopped cleanly", "1": "refused to run", "70": "update is required", "71": "older than the chain data",
                          "101": "refused to run", "-1": "ended by hand", "-1073741510": r"Ctrl\+C"}.items():
            self.assert_untouched(f"exit {code}", f"^left stopped: .*{why}")
        self.assert_untouched("exit not recorded", "was not recorded")

    def test_a_crash_after_a_halt_or_storage_error_is_left_alone(self) -> None:
        names = [n for n in self.r if n.startswith("crash after log: ")]
        self.assertEqual(len(names), 5)
        for name in names:
            self.assert_untouched(name, "^left stopped: exit 0xC0000409, and logs")
        self.assert_untouched("crash after a halt", "before that: it stopped on a block that fails its checks")

    def test_a_node_that_stands_still_on_purpose_is_left_alone(self) -> None:
        self.assert_untouched("diverged", "state divergence")
        self.assert_untouched("validation halt", "validation halt")
        self.assert_untouched("halt seen", "validation halt")
        self.assert_untouched("missing genesis parent", "missing genesis parent")
        self.assert_untouched("refuses the block", r"refuses the next block \(local_failure\)")
        self.assert_untouched("storage error in the log", "Reorg aborted: failed to load")

    def test_a_missing_fact_means_no_restart(self) -> None:
        self.assert_untouched("older node", "does not report everything")
        self.assert_untouched("readyz without checks", "does not report everything")

    def test_readyz_is_read_when_it_answers_503(self) -> None:
        self.assertEqual(self.r["http"], ["503", "200", True])

    # d. bounded, and a clean stop only
    def test_at_most_three_restarts_with_backoff_then_it_stops_trying(self) -> None:
        starts = {n: self.r[f"limit: {n}"]["starts"] for n in ("1st", "too soon", "2nd", "too soon for the 3rd", "3rd", "4th", "ten days on")}
        self.assertEqual(starts, {"1st": 1, "too soon": 1, "2nd": 2, "too soon for the 3rd": 2, "3rd": 3, "4th": 3, "ten days on": 3})
        self.assertRegex(self.log("limit: too soon")[-1], r"^the node crashed; waiting until .* before restart 2 of 3$")
        self.assertRegex(self.log("limit: 4th")[-1], "stopped trying: 3 automatic restarts within 24 hours did not help")
        state = json.loads(self.r["state"])
        self.assertTrue(state["gave_up"])
        self.assertEqual((len(state["restarts"]), state["last_reason"]), (3, "crash"))
        # Only the user's own start resets it (starts: 3 + theirs + 1).
        self.assertEqual(self.r["limit: after a user start"]["starts"], 5)

    def test_old_restarts_leave_the_window(self) -> None:
        self.assertEqual(self.r["window: next day"]["starts"], 2)
        self.assertEqual(len(json.loads(self.r["window state"])["restarts"]), 1)

    def test_a_file_held_for_a_moment_does_not_lose_the_count(self) -> None:
        self.assertEqual(self.r["file held"]["starts"], 1, self.log("file held"))
        self.assertEqual(len(json.loads(self.r["held state"])["restarts"]), 1)

    def test_an_unreadable_history_means_no_restart(self) -> None:
        for bad in ('{"restarts":[', "{}", ""):
            self.assert_untouched(f"bad state {bad}", "recovery.json cannot be read")

    def test_a_slow_stop_is_never_forced_and_is_finished_later(self) -> None:
        self.assertEqual((self.r["slow stop"]["stops"], self.r["slow stop"]["starts"]), (1, 0))
        self.assertEqual((self.r["slow stop, next pass"]["stops"], self.r["slow stop, next pass"]["starts"]), (1, 0))
        self.assertEqual(self.log("slow stop, next pass")[-1], "waiting for the node to finish shutting down")
        self.assertEqual((self.r["slow stop, gone"]["stops"], self.r["slow stop, gone"]["starts"]), (1, 1))

    def test_a_node_started_after_a_ctrl_c_can_itself_be_stopped(self) -> None:
        self.assertEqual(self.r["ctrl c"], [True, True])

    # e. one line per decision, nothing secret
    def test_each_decision_is_one_line_and_repeats_are_not_rewritten(self) -> None:
        for name, step in self.r.items():
            if isinstance(step, dict):
                with self.subTest(name):
                    self.assertGreaterEqual(len(self.log(name)), 1)
                    self.assertNotIn("test-operator-token", "\n".join(self.log(name)))
        self.assertEqual(self.log("limit: ten days on"), self.log("limit: 4th"))
        for line in re.findall(r"Write-RecoveryLog .*", LAUNCHER):
            self.assertNotRegex(line, r"(?i)token|key")


if __name__ == "__main__":
    unittest.main()
