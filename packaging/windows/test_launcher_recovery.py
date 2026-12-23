"""Checks on wrfcoin-node.ps1's background check, crash recovery and clean stop.

One per-user Scheduled Task, \\WRFCoin\\WRFCoin Background Check, exists only while the
user has crash recovery or attester auto-start switched on. A pass starts a node that
crashed, but only one the user started and did not stop, at most 3 times in 24 hours,
and never one that stopped for a reason of its own. (A stuck node restarts its own
download: see sync_progress.rs.)

The source checks need no PowerShell. The behaviour checks run the launcher's own
functions, with its own limits, under PowerShell with the clock, the node and the task
cmdlets stubbed; they are skipped where PowerShell is missing (the Windows CI job runs
them). They register no task and touch no real node.
"""

from __future__ import annotations

import json
import os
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


RECOVERY = LAUNCHER[LAUNCHER.index("function Write-RecoveryLog"):LAUNCHER.index("function Read-Background")]


class Source(unittest.TestCase):
    def test_actions_are_offered_and_dispatched(self) -> None:
        self.assertIn("'RecoveryTimer', 'BackgroundCheck', 'RecoveryOff', 'StopBackgroundCheck', ", LAUNCHER)
        self.assertIn("'BackgroundCheck' { Initialize-UserState; Invoke-BackgroundCheck }", LAUNCHER)
        self.assertIn("'StopBackgroundCheck' { Stop-BackgroundCheck }", LAUNCHER)
        self.assertIn("Set-BackgroundChoice 'recovery' $true", LAUNCHER)
        self.assertIn("Set-BackgroundChoice 'recovery' $false", LAUNCHER)

    def test_there_is_one_background_task_and_it_is_per_user(self) -> None:
        body = function_body("Register-BackgroundTask")
        self.assertIn("-LogonType Interactive -RunLevel Limited", body)
        self.assertIn("-MultipleInstances IgnoreNew", body)
        self.assertIn("-Action BackgroundCheck -Quiet", body)
        self.assertIn("$BackgroundIntervalMinutes = 5", LAUNCHER)
        # The bonded node's receipt and address tasks are the only others.
        self.assertEqual(LAUNCHER.count("Register-ScheduledTask -TaskPath"), 3)

    def test_stop_marks_the_node_stopped_before_anything_else(self) -> None:
        body = function_body("Stop-Node")
        self.assertLess(body.index("Set-NodeWanted 'stopped'"), body.index("Enter-NodeLock"))
        self.assertLess(body.index("Enter-NodeLock"), body.index("Get-NodeProcess"))

    def test_recovery_never_stops_the_node_or_touches_user_data(self) -> None:
        for word in ("Stop-", "taskkill", ".Kill(", "SendCtrlC", "$DataDir", "$TokenFile", "KeyFile", "$ReachableConfig"):
            self.assertNotIn(word, RECOVERY)

    def test_the_token_goes_only_into_a_header(self) -> None:
        body = function_body("Request-NodeStop")
        self.assertEqual(body.count("$TokenFile"), 1)
        self.assertIn("$request.Headers.Add('Authorization', \"Bearer $([System.IO.File]::ReadAllText($TokenFile)", body)
        for word in ("Add-Content", "Write-", "Start-Process", "Show-Message"):
            self.assertNotIn(word, body)

    def test_setup_removes_the_task_before_it_replaces_files(self) -> None:
        body = INSTALLER[INSTALLER.index("function PrepareToInstall"):INSTALLER.index("procedure CurUninstallStepChanged")]
        removal = body.index("-Action StopBackgroundCheck -Quiet")
        self.assertLess(body.index("if State = 10 then"), removal)
        self.assertIn("State := CheckRunning;", body[removal:])
        self.assertLess(removal, body.index("Result := 'WRFCoin is still running"))
        # The copy setup carries has no chain-888.conf beside it.
        self.assertIn("'Stop', 'StopAttester', 'StopBackgroundCheck') -and", LAUNCHER)

    def test_uninstall_removes_the_task_before_it_stops_the_node(self) -> None:
        section = INSTALLER[INSTALLER.index("[UninstallRun]"):INSTALLER.index("[UninstallDelete]")]
        self.assertLess(section.index('RunOnceId: "StopBackgroundCheck"'), section.index('RunOnceId: "StopNode"'))
        body = function_body("Stop-BackgroundCheck")
        self.assertLess(body.index("Set-NodeWanted 'stopped'"), body.index("Enter-NodeLock"))
        self.assertLess(body.index("Enter-NodeLock"), body.index("Remove-BackgroundTask"))

    def test_only_a_shown_checkbox_or_the_start_menu_decides(self) -> None:
        box = re.search(r'Name: "recovery"; Description: "([^"]*)"\n', INSTALLER).group(1)
        for words in ("Restart the node after a crash", "background check", "every 5 minutes", "Turn it off", "Crash Recovery Off"):
            self.assertIn(words, box)
        self.assertRegex(INSTALLER, r"-Action RecoveryTimer -Quiet\"[^\n]*Tasks: recovery; Check: RecoveryDecided")
        self.assertRegex(INSTALLER, r"-Action RecoveryOff -Quiet\"[^\n]*Tasks: not recovery; Check: RecoveryDecided")
        self.assertIn("Result := (not WizardSilent) or TasksOnCommandLine;", INSTALLER)
        self.assertRegex(INSTALLER, r'Name: "\{group\}\\Crash Recovery On";[^\n]*-Action RecoveryTimer"')
        self.assertRegex(INSTALLER, r'Name: "\{group\}\\Crash Recovery Off";[^\n]*-Action RecoveryOff"')

    def test_an_upgrade_shows_the_choice_made_since_the_last_setup(self) -> None:
        # Setup's own memory of the box is older than a Start-menu click.
        shown = INSTALLER[INSTALLER.index("procedure CurPageChanged"):INSTALLER.index("function RunPowerShell")]
        self.assertIn("CurPageID = wpSelectTasks", shown)
        self.assertIn("PresetRecovery;", shown)
        body = INSTALLER[INSTALLER.index("procedure PresetRecovery"):INSTALLER.index("procedure CurPageChanged")]
        self.assertIn(r"{localappdata}\WRFCoin\background.json", body)
        self.assertRegex(body, r"if not LoadStringFromFile[^;]*then\s+WizardSelectTasks\('recovery'\)")
        self.assertRegex(body, r"'\"recovery\":true', Text\) > 0 then\s+WizardSelectTasks\('recovery'\)\s+else\s+WizardSelectTasks\('!recovery'\)")

    def test_the_preview_12_upgrade_runs_only_on_a_runner_and_checks_the_file_first(self) -> None:
        script = (HERE / "smoke_preview12_upgrade.ps1").read_text(encoding="utf-8")
        self.assertIn("smoke_preview12_upgrade.ps1 -Setup $setup -Preview12 $old", WORKFLOW)
        guard = script.index(". (Join-Path $PSScriptRoot 'smoke_guard.ps1')")
        checked = script.index("if ($actual -cne $expected) { throw")
        self.assertRegex(script, r"\$expected = '[0-9a-f]{64}'")
        self.assertLess(guard, checked)
        self.assertLess(checked, script.index("Invoke-Setup $Preview12"))
        for case in ("foreach ($on in $true, $false)", "/TASKS=\"recovery\"", "/TASKS=\"startup\""):
            self.assertIn(case, script)

    def test_windows_smoke_exercises_a_real_crash(self) -> None:
        self.assertIn("-TaskName 'WRFCoin Background Check'", WORKFLOW)
        self.assertIn("-Action BackgroundCheck -Quiet", WORKFLOW)
        self.assertIn("'Crash Recovery Off.lnk'", WORKFLOW)


HARNESS = r"""
param([string]$Launcher, [string]$Conf, [string]$Root, [string]$OutFile)
$ErrorActionPreference = 'Stop'
Set-StrictMode -Version 3.0
. (Join-Path (Split-Path -Parent $Launcher) 'launcher_test_guard.ps1')
$safe = Get-SafeLauncher $Launcher $PSCommandPath
$ast = $safe.Ast
. ([scriptblock]::Create($safe.Code))
$Quiet = $true; $NoBrowser = $true; $Action = 'Recover'
$DataDir = Join-Path $Root 'data'; $LogDir = Join-Path $Root 'logs'
foreach ($d in $DataDir, $LogDir) { $null = New-Item -ItemType Directory -Path $d -Force }
$LogFile = Join-Path $LogDir 'node.log'
# The launcher's own limits, file names and Ctrl+C helper, not copies of them.
foreach ($a in $ast.EndBlock.Statements) {
    if ($a -is [System.Management.Automation.Language.AssignmentStatementAst] -and
        $a.Left.Extent.Text -match '^\$(Recovery|SyncRecovery|Background|Legacy|NodeWanted|NodeExit|NodeLock|script:NodeLock|script:FailThrows|ConsoleCtrl)') {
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
$AttesterOptOutFile = Join-Path $Root 'attester-autostart.off'
[System.IO.File]::WriteAllText($TokenFile, 'test-operator-token')
$results = [ordered]@{}
# Kept apart from the output, which a native command may also use.
trap { [System.IO.File]::WriteAllText("$OutFile.error", "$_ $($_.InvocationInfo.PositionMessage)"); exit 1 }

# ---- the real pieces first: the stop request, the command line, start and stop ----
$NodeConfig = $Config
$listener = New-Object System.Net.Sockets.TcpListener([System.Net.IPAddress]::Loopback, 0)
$listener.Start()
$port = $listener.LocalEndpoint.Port
[System.IO.File]::WriteAllText($ReachableConfig, "WRFCOIN_API_PORT=$port`r`nWRFCOIN_P2P_PORT=$(if ($port -eq 9010) { 9011 } else { 9010 })`r`n")
$server = [powershell]::Create().AddScript({
    param($l)
    foreach ($status in '202 Accepted', '403 Forbidden') {
        $c = $l.AcceptTcpClient(); $s = $c.GetStream()
        $buf = New-Object byte[] 4096; $n = $s.Read($buf, 0, 4096)
        [Text.Encoding]::ASCII.GetString($buf, 0, $n)
        $bytes = [Text.Encoding]::ASCII.GetBytes("HTTP/1.1 $status`r`nContent-Length: 2`r`nConnection: close`r`n`r`n{}")
        $s.Write($bytes, 0, $bytes.Length); $s.Flush(); $c.Close()
    }
}).AddArgument($listener)
$async = $server.BeginInvoke()
$script:TestPorts = @($port)
# This process holds the port, so it plays the node; any other id does not.
$answers = @((Request-NodeStop ($PID + 1)), (Request-NodeStop $PID), (Request-NodeStop $PID))
$results['requests'] = @($server.EndInvoke($async)); $listener.Stop()
$results['stop answers'] = $answers + @((Request-NodeStop $PID))
Remove-Item -LiteralPath $ReachableConfig

$script:Registered = 0
function Restore-BackgroundTask { $script:Registered++ }
function Test-OracleKey { $false }
function Get-AttesterProcess { @() }
$script:Up = 0; $script:HealthCalls = 0
function Get-NodeProcess { if ($script:Up -gt 0) { @(1) } else { @() } }
# Nothing else answers before the start; the node answers after it.
function Test-Url([string]$Url) { $script:HealthCalls++; return ($script:HealthCalls -gt 1) }
$Exe = Join-Path $Root 'fake node.exe'
[System.IO.File]::WriteAllText($Exe, '')
$script:Launched = @()
function Test-StartProcess($Info) { $script:Launched += $Info.Arguments }
Start-Node | Out-Null
$results['launched'] = @($script:Launched)
$results['after start'] = @([System.IO.File]::ReadAllText($NodeWantedFile), $script:Registered, ($null -eq $script:NodeLock), ($env:WRFCOIN_LAUNCHER_STATE_DIR -eq $Root))

# Stop asks the API first and needs no Ctrl+C when it is taken.
$script:Asked = 0; $script:Up = 1; $node = [pscustomobject]@{ Id = 4242 }
function Get-NodeProcess { if ($script:Up -gt 0) { @($node) } else { @() } }
function Stop-Attester([bool]$Report = $true) { }
function Request-NodeStop([int]$NodeId) { $script:Asked = $NodeId; $script:Up = 0; return $true }
Stop-Node | Out-Null
$results['after stop'] = @([System.IO.File]::ReadAllText($NodeWantedFile), ($null -eq $script:NodeLock), $script:Asked, ((Test-Path -LiteralPath $LauncherLog) -and [System.IO.File]::ReadAllText($LauncherLog) -match 'sending Ctrl'))
# Not taken: Ctrl+C on the node's console is the fallback.
function Request-NodeStop([int]$NodeId) { return $false }
$script:Signalled = 0; $script:Up = 1
function Test-AddType($TypeDefinition) { }
function Test-SendCtrlC($Id) { $script:Signalled = $Id; $script:Up = 0; return 0 }
Stop-Node | Out-Null
$results['fallback'] = @($script:Signalled, ([System.IO.File]::ReadAllText($LauncherLog) -match 'did not take the request; sending Ctrl\+C'))
function Get-NodeProcess { if ($script:Up -gt 0) { @(1) } else { @() } }
$script:HealthCalls = 0; $script:Launched = @()
Start-Node $false | Out-Null
$results['recovery start after a stop'] = $script:Launched.Count

# ---- one pass at a time against a stubbed clock and node ----
$script:Now = 1800000000; $script:Starts = 0; $script:UserStops = $false
function Get-UnixNow { $script:Now }
function Start-Node([bool]$ByUser = $true) {
    if ($ByUser) { Set-NodeWanted 'running'; Reset-Recovery } elseif (-not (Test-NodeWanted)) { return }
    if (Test-Path -LiteralPath $NodeExitFile) { Remove-Item -LiteralPath $NodeExitFile }
    $script:Up = 1; $script:Starts++
    if ($script:UserStops) { Set-NodeWanted 'stopped' }
}
function Fresh {
    # A node the user started, with a clean history and log.
    foreach ($f in $RecoveryStateFile, $NodeExitFile, $RecoveryLog, $LogFile, $SyncRecoveryFile) { if (Test-Path -LiteralPath $f) { Remove-Item -LiteralPath $f } }
    $script:UserStops = $false
    Start-Node | Out-Null
    $script:Starts = 0
}
function Crash([string]$Code = '-1073740791') { $script:Up = 0; [System.IO.File]::WriteAllText($NodeExitFile, "$Code`r`n") }
function Pass([string]$Name) {
    Invoke-Recover
    $lines = @(Get-Content -LiteralPath $RecoveryLog)
    $results[$Name] = [ordered]@{ log = ($lines | ForEach-Object { $_ -replace '^\S+ ', '' }); starts = $script:Starts; up = $script:Up; locked = ($null -ne $script:NodeLock) }
}

Fresh; Crash; Pass 'crash'
foreach ($c in '0', '1', '70', '71', '101', '-1', '-1073741510') { Fresh; Crash $c; Pass "exit $c" }
Fresh; $script:Up = 0; Pass 'exit not recorded'
Fresh; Crash; Set-NodeWanted 'stopped'; Pass 'crash after a user stop'
Fresh; Crash; Remove-Item -LiteralPath $NodeWantedFile; Pass 'never started'
Fresh; Pass 'running'
Fresh; Crash; $script:UserStops = $true; Pass 'user stops during the start'
foreach ($line in 'REFUSING TO START: x', 'P2P sync VALIDATION HALT at height 5', 'P2P checkpoint persistence failed source=x', 'redb storage error: x', 'EXIT_UPGRADE_REQUIRED: x') {
    Fresh; Crash; [System.IO.File]::WriteAllText($LogFile, "ok`r`n$line`r`nthread panicked`r`n"); Pass "crash after log: $line"
}
Fresh; Crash; [System.IO.File]::WriteAllText($SyncRecoveryFile, '{"resets":[],"gave_up":false,"hold":"validation_halt"}'); Pass 'crash after a halt'
Fresh; Crash; [System.IO.File]::WriteAllText($SyncRecoveryFile, '{"resets":[],"gave_up":false,"hold":null}'); Pass 'crash without a halt'
Fresh; Crash; [System.IO.File]::WriteAllText($SyncRecoveryFile, 'not json'); Pass 'crash, hold unreadable'

Fresh; Crash
$other = [powershell]::Create().AddScript({ param($n) $m = New-Object System.Threading.Mutex($true, $n); Start-Sleep -Seconds 4; $m.ReleaseMutex() }).AddArgument($NodeLockName)
$async = $other.BeginInvoke(); Start-Sleep -Seconds 2; Pass 'another start or stop'; $null = $other.EndInvoke($async)

# Limits, on the launcher's own numbers, across passes that keep nothing in memory.
Fresh; Crash; Pass 'limit: 1st'
$script:Now += 1799; Crash; Pass 'limit: too soon'
$script:Now += 1; Pass 'limit: 2nd'
$script:Now += 7199; Crash; Pass 'limit: too soon for the 3rd'
$script:Now += 1; Pass 'limit: 3rd'
$script:Now += 20000; Crash; Pass 'limit: 4th'
$script:Now += 864000; Pass 'limit: ten days on'
$results['state'] = [System.IO.File]::ReadAllText($RecoveryStateFile)
Start-Node | Out-Null; Crash; Pass 'limit: after a user start'
Fresh; Crash; Pass 'window: 1st'; $script:Now += 90000; Crash; Pass 'window: next day'
$results['window state'] = [System.IO.File]::ReadAllText($RecoveryStateFile)
# Something else holds the file for a moment: the pass waits and still counts.
Fresh; Crash; [System.IO.File]::WriteAllText("$RecoveryStateFile.tmp", '{}')
$hold = [powershell]::Create().AddScript({ param($p) $h = [System.IO.File]::Open($p, 'Open', 'Read', 'None'); Start-Sleep -Milliseconds 900; $h.Close() }).AddArgument("$RecoveryStateFile.tmp")
$async = $hold.BeginInvoke(); Start-Sleep -Milliseconds 400; Pass 'file held'; $null = $hold.EndInvoke($async)
$results['held state'] = [System.IO.File]::ReadAllText($RecoveryStateFile)
foreach ($bad in '{"restarts":[', '{}', '') { Fresh; Crash; [System.IO.File]::WriteAllText($RecoveryStateFile, $bad); Pass "bad state $bad" }

# ---- the task's own settings ----
$AppDir = $Root
function Test-NewTaskAction($Execute, $Argument, $WorkingDirectory) { }
function Test-NewTaskTrigger([switch]$Once, $At, $RepetitionInterval) { }
function Test-NewTaskPrincipal($UserId, $LogonType, $RunLevel) { return [pscustomobject]@{ RunLevel = $RunLevel } }
# As Windows makes them: priority 7 unless told otherwise.
function Test-NewTaskSettings([switch]$StartWhenAvailable, [switch]$AllowStartIfOnBatteries, [switch]$DontStopIfGoingOnBatteries, $MultipleInstances, $ExecutionTimeLimit) { return [pscustomobject]@{ Priority = 7; ExecutionTimeLimit = $ExecutionTimeLimit } }
function Test-RegisterTask($TaskPath, $TaskName, $Action, $Trigger, $Settings, $Principal, $Description, [switch]$Force) {
    $results['settings'] = [ordered]@{ name = $TaskName; priority = $Settings.Priority; limit = "$($Settings.ExecutionTimeLimit)"; level = "$($Principal.RunLevel)" }
}
Register-BackgroundTask

# ---- the task: only by the user's choice, one for both jobs ----
. ([scriptblock]::Create($safe.Code))   # its own functions again, in place of the stubs above
function Get-UnixNow { $script:Now }
$script:Tasks = @{}; $script:Ran = @()
function Test-GetTask($TaskPath, $TaskName, $ErrorAction) { if ($script:Tasks.Contains($TaskName)) { return [pscustomobject]@{ Actions = @([pscustomobject]@{ Arguments = $script:Tasks[$TaskName] }) } } }
function Test-UnregisterTask($TaskPath, $TaskName, [switch]$Confirm) { $script:Tasks.Remove($TaskName) }
function Register-BackgroundTask { $script:Tasks[$BackgroundTaskName] = "-File `"$PSCommandPath`"" }
function Invoke-Recover { $script:Ran += 'recovery' }
function Invoke-AttesterAutoStart { $script:Ran += 'attester' }
function Task([string]$Name) {
    $script:Ran = @(); Invoke-BackgroundCheck; $b = Read-Background
    $results["task: $Name"] = [ordered]@{ tasks = (@($script:Tasks.Keys | Sort-Object) -join ','); ran = ($script:Ran -join ','); last = (Get-JsonField (Read-JsonFile $BackgroundCheckFile) 'last_check_unix') }
}
Restore-BackgroundTask; Task 'nothing chosen'
Set-BackgroundChoice 'recovery' $true; Task 'recovery on'
$results['choices'] = [System.IO.File]::ReadAllText($BackgroundFile)
Set-BackgroundChoice 'attester' $true; Task 'both on'
Stop-BackgroundCheck | Out-Null; Task 'removed by setup'
Restore-BackgroundTask; Task 'back at the next start'
# 'Off' clicked while a pass is writing: the click must win.
$clock = ${function:Get-UnixNow}
function Get-UnixNow { Set-BackgroundChoice 'recovery' $false; $script:Now }
Invoke-BackgroundCheck; $b = Read-Background
${function:Get-UnixNow} = $clock
$results['off during a pass'] = @($b.recovery, $b.attester)
Set-BackgroundChoice 'recovery' $false; Task 'recovery off'
Set-BackgroundChoice 'attester' $false; Task 'both off'
Restore-BackgroundTask; Task 'both off, next start'
$script:Tasks[$LegacyAttesterTaskName] = 'old'; Restore-BackgroundTask; Task 'from preview 12'
Set-BackgroundChoice 'attester' $false; [System.IO.File]::WriteAllText($AttesterOptOutFile, 'off')
$script:Tasks[$LegacyAttesterTaskName] = 'old'; Restore-BackgroundTask; Task 'from preview 12, opted out'

[System.IO.File]::WriteAllText($OutFile, (ConvertTo-Json -InputObject $results -Depth 5), (New-Object System.Text.UTF8Encoding($false)))
"""


REAL = r"""
param([string]$Launcher, [string]$Root, [string]$OutFile)
$ErrorActionPreference = 'Stop'
Set-StrictMode -Version 3.0
. (Join-Path (Split-Path -Parent $Launcher) 'launcher_test_guard.ps1')
$real = Get-RealLauncher $Launcher
. ([scriptblock]::Create($real.Code))
trap { [System.IO.File]::WriteAllText("$OutFile.error", "$_ $($_.InvocationInfo.PositionMessage)"); exit 1 }
foreach ($a in $real.Ast.EndBlock.Statements) {
    if ($a -is [System.Management.Automation.Language.AssignmentStatementAst] -and $a.Left.Extent.Text -eq '$ConsoleCtrl') { . ([scriptblock]::Create($a.Extent.Text)) }
}
$results = [ordered]@{}
function Start-Hidden([string]$File, [string]$Arguments) {
    $psi = New-Object System.Diagnostics.ProcessStartInfo
    $psi.FileName = Join-Path $env:SystemRoot "System32\$File"
    $psi.Arguments = $Arguments
    $psi.UseShellExecute = $false; $psi.CreateNoWindow = $true
    return [System.Diagnostics.Process]::Start($psi)
}
# The command line that records the node's exit code.
$exe = Join-Path $Root 'fake node.cmd'; $log = Join-Path $Root 'node.log'; $exit = Join-Path $Root 'node.exit'
$results['exit codes'] = @(foreach ($code in '-1073740791', '70', '0') {
    [System.IO.File]::WriteAllText($exe, "@echo ran`r`n@exit /b $code`r`n")
    if (Test-Path -LiteralPath $log) { Remove-Item -LiteralPath $log }
    $null = (Start-Hidden 'cmd.exe' (Get-NodeCommandLine $exe $log $exit)).WaitForExit(20000)
    [System.IO.File]::ReadAllText($exit).Trim()
})
$results['node log'] = [System.IO.File]::ReadAllText($log).Trim()
# A process that sent Ctrl+C must still start children that obey Ctrl+C.
# The hosted runner may start this process with Ctrl+C ignored, which children inherit: obey it first.
Add-Type -Namespace WrfcoinTest -Name Console -MemberDefinition '[DllImport("kernel32.dll", SetLastError = true)] public static extern bool SetConsoleCtrlHandler(IntPtr handler, bool add);'
$null = [WrfcoinTest.Console]::SetConsoleCtrlHandler([IntPtr]::Zero, $false)
Add-Type -TypeDefinition $ConsoleCtrl
$results['ctrl c'] = @(foreach ($i in 1, 2) {
    $child = Start-Hidden 'ping.exe' '-n 60 127.0.0.1'
    Start-Sleep -Seconds 1
    $err = [WrfcoinConsoleCtrl]::SendCtrlC([uint32]$child.Id)
    $stopped = $child.WaitForExit(5000)
    if (-not $stopped) { $child.Kill() }
    "stopped=$stopped error=$err"
})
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


def run_harness(text: str, conf: bool) -> dict:
    ps = find_powershell()
    if ps is None:
        raise unittest.SkipTest("PowerShell not available (the Windows CI job runs these)")
    exe, windows_paths = ps
    with tempfile.TemporaryDirectory() as tmp:
        root = Path(tmp)
        (root / "state").mkdir()
        harness = root / "harness.ps1"
        harness.write_text(text, encoding="utf-8")

        def arg(p: Path) -> str:
            if not windows_paths:
                return str(p)
            return subprocess.run(["wslpath", "-w", str(p)], check=True, capture_output=True, text=True).stdout.strip()

        out = subprocess.run(
            [exe, "-NoProfile", "-NonInteractive", "-ExecutionPolicy", "Bypass", "-File", arg(harness),
             "-Launcher", arg(LAUNCHER_PATH), *(["-Conf", arg(HERE / "chain-888.conf")] if conf else []),
             "-Root", arg(root / "state"), "-OutFile", arg(root / "results.json")],
            capture_output=True, text=True, encoding="utf-8", errors="replace", timeout=300,
        )
        if out.returncode != 0 or not (root / "results.json").exists():
            error = root / "results.json.error"
            detail = error.read_text(encoding="utf-8-sig") if error.exists() else (out.stderr or out.stdout)
            raise AssertionError(f"harness failed ({out.returncode}): {detail}")
        return json.loads((root / "results.json").read_text(encoding="utf-8-sig"))


@unittest.skipUnless(os.environ.get("GITHUB_ACTIONS") == "true", "starts real processes: GitHub's Windows runner only")
class RealProcesses(unittest.TestCase):
    r: dict = {}

    @classmethod
    def setUpClass(cls) -> None:
        cls.r = run_harness(REAL, conf=False)

    def test_cmd_records_the_exit_code(self) -> None:
        self.assertEqual(self.r["exit codes"], ["-1073740791", "70", "0"])
        self.assertEqual(self.r["node log"], "ran")

    def test_a_node_started_after_a_ctrl_c_can_itself_be_stopped(self) -> None:
        self.assertEqual(self.r["ctrl c"], ["stopped=True error=0"] * 2)


class Behaviour(unittest.TestCase):
    r: dict = {}

    @classmethod
    def setUpClass(cls) -> None:
        cls.r = run_harness(HARNESS, conf=True)

    def log(self, name: str) -> list[str]:
        log = self.r[name]["log"]
        return [log] if isinstance(log, str) else log

    def assert_untouched(self, name: str, pattern: str) -> None:
        with self.subTest(name):
            step = self.r[name]
            self.assertEqual(step["starts"], 0, step)
            self.assertRegex(self.log(name)[-1], pattern)
            self.assertFalse(step["locked"])

    # a. only a node the user wants
    def test_start_and_stop_record_what_the_user_wants(self) -> None:
        self.assertEqual(self.r["after start"], ["running", 1, True, True])
        self.assertEqual(self.r["after stop"][:2], ["stopped", True])
        self.assertEqual(self.r["recovery start after a stop"], 0, "a recovery start ran after the user's stop")

    def test_a_stopped_node_stays_stopped(self) -> None:
        self.assert_untouched("crash after a user stop", "you stopped the node")
        self.assert_untouched("never started", "nothing to do")
        self.assert_untouched("running", "the node is running")

    def test_a_stop_during_a_start_wins(self) -> None:
        self.assertEqual(self.log("user stops during the start")[-1], "you stopped the node in the meantime")

    def test_stop_asks_the_api_of_our_own_node_first(self) -> None:
        # Another process on the port: not asked. 202: taken. 403 and no answer: not taken.
        self.assertEqual(self.r["stop answers"], [False, True, False, False])
        self.assertEqual(len(self.r["requests"]), 2)
        request = self.r["requests"][0]
        self.assertTrue(request.startswith("POST /node/shutdown HTTP/1.1"))
        self.assertIn("Authorization: Bearer test-operator-token", request)
        # Taken: no Ctrl+C. Not taken: Ctrl+C, and the log says so.
        self.assertEqual(self.r["after stop"][2:], [4242, False])
        self.assertEqual(self.r["fallback"], [4242, True])

    def test_the_task_exists_only_by_choice_and_does_only_what_was_chosen(self) -> None:
        one = "WRFCoin Background Check"
        expected = {"nothing chosen": ("", ""), "recovery on": (one, "recovery"), "both on": (one, "recovery,attester"),
                    "removed by setup": ("", "recovery,attester"), "back at the next start": (one, "recovery,attester"),
                    "recovery off": (one, "attester"), "both off": ("", ""), "both off, next start": ("", ""),
                    "from preview 12": (one, "attester"), "from preview 12, opted out": ("", "")}
        for name, want in expected.items():
            with self.subTest(name):
                step = self.r[f"task: {name}"]
                self.assertEqual((step["tasks"], step["ran"]), want)
        self.assertGreater(self.r["task: recovery on"]["last"], 0, "the page shows when it last ran")

    def test_the_launcher_writes_what_setup_looks_for(self) -> None:
        self.assertIn('"recovery":true', self.r["choices"].replace(" ", ""))

    def test_what_the_task_starts_runs_at_normal_priority(self) -> None:
        # Task priorities 4 to 6 are the normal class; 7, the default, is below it.
        self.assertIn(self.r["settings"]["priority"], (4, 5, 6))
        self.assertEqual((self.r["settings"]["name"], self.r["settings"]["level"]), ("WRFCoin Background Check", "Limited"))

    def test_a_choice_made_during_a_pass_is_kept(self) -> None:
        self.assertEqual(self.r["off during a pass"], [False, True])

    def test_a_pass_never_overlaps_a_start_or_stop(self) -> None:
        self.assert_untouched("another start or stop", "is under way")

    # b. crash and stuck
    def test_the_node_is_started_once_with_its_exit_code_recorded(self) -> None:
        # That cmd.exe really does it is checked on the runner (RealProcesses).
        self.assertEqual(len(self.r["launched"]), 1)
        self.assertRegex(self.r["launched"][0], r'^/d /c ""[^"]+fake node\.exe" >> "[^"]+node\.log" 2>&1 & >"[^"]+node\.exit" call echo %\^ERRORLEVEL%"$')

    def test_a_crash_is_started_again(self) -> None:
        step = self.r["crash"]
        self.assertEqual((step["starts"], step["up"]), (1, 1))
        self.assertEqual(self.log("crash"), ["starting the node again (1 of 3 in 24 hours): the node crashed (exit 0xC0000409)", "node started again"])
        self.assertEqual(self.r["crash without a halt"]["starts"], 1)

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
        self.assert_untouched("crash after a halt", "before that the node had halted: validation_halt")
        self.assert_untouched("crash, hold unreadable", "sync-recovery.json cannot be read")

    # d. bounded, and a clean stop only
    def test_at_most_three_restarts_with_backoff_then_it_stops_trying(self) -> None:
        starts = {n: self.r[f"limit: {n}"]["starts"] for n in ("1st", "too soon", "2nd", "too soon for the 3rd", "3rd", "4th", "ten days on")}
        self.assertEqual(starts, {"1st": 1, "too soon": 1, "2nd": 2, "too soon for the 3rd": 2, "3rd": 3, "4th": 3, "ten days on": 3})
        self.assertRegex(self.log("limit: too soon")[-1], r"^the node crashed; waiting until .* before start 2 of 3$")
        self.assertRegex(self.log("limit: 4th")[-1], "stopped trying: 3 starts within 24 hours did not help")
        state = json.loads(self.r["state"])
        self.assertTrue(state["gave_up"])
        self.assertEqual(len(state["restarts"]), 3)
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

    # e. one line per decision, nothing secret
    def test_each_decision_is_one_line_and_repeats_are_not_rewritten(self) -> None:
        for name, step in self.r.items():
            if isinstance(step, dict) and "log" in step:
                with self.subTest(name):
                    self.assertGreaterEqual(len(self.log(name)), 1)
                    self.assertNotIn("test-operator-token", "\n".join(self.log(name)))
        self.assertEqual(self.log("limit: ten days on"), self.log("limit: 4th"))
        for line in re.findall(r"Write-RecoveryLog .*", LAUNCHER):
            self.assertNotRegex(line, r"(?i)token|key")


if __name__ == "__main__":
    unittest.main()
