<#
Upgrades from the published Preview 12 to the setup under test. Run by the Windows build job after smoke_upgrade.ps1.

Only on a GitHub-hosted runner without a WRFCoin folder (smoke_guard.ps1): it installs, registers Scheduled Tasks and deletes %LOCALAPPDATA%\WRFCoin.

  on    Preview 12's attester auto-start is on: the upgrade keeps it, inside the one background task.
  off   its owner had turned it off: the upgrade keeps it off, and node Start makes no task.
  box   setup with /TASKS, which runs the [Run] lines that follow the recovery box.
#>
param([Parameter(Mandatory)][string]$Setup, [Parameter(Mandatory)][string]$Preview12)
$ErrorActionPreference = 'Stop'
Set-StrictMode -Version 3.0
. (Join-Path $PSScriptRoot 'smoke_guard.ps1')

# The published file, and nothing else, before it runs.
$expected = '1957c0622a273be5794aca702c2a1e20eacc3686b9d3c541b60a820835b919c2'  # pragma: allowlist secret -- the published SHA-256 of a public release file
$actual = (Get-FileHash -LiteralPath $Preview12 -Algorithm SHA256).Hash.ToLower()
if ($actual -cne $expected) { throw "Preview 12 setup has SHA-256 $actual, expected $expected" }

$ps5 = "$env:SystemRoot\System32\WindowsPowerShell\v1.0\powershell.exe"
$logs = Join-Path $PWD 'target\installer'
$app = Join-Path $env:RUNNER_TEMP 'wrfcoin-p12\app'
$root = Join-Path $env:LOCALAPPDATA 'WRFCoin'
$choices = Join-Path $root 'background.json'

function Case([string]$Name) { Write-Host "=== Preview 12 upgrade: $Name" }
function Invoke-Launcher([string]$Action) {
    $p = Start-Process $ps5 -ArgumentList "-NoProfile -WindowStyle Hidden -ExecutionPolicy Bypass -File `"$app\wrfcoin-node.ps1`" -Action $Action -Quiet -NoBrowser" -PassThru
    $null = $p.Handle
    if (-not $p.WaitForExit(300000)) { throw "$Action did not return" }
    if ($p.ExitCode -ne 0) { Get-Content "$root\logs\launcher.log" -Tail 20 -ErrorAction SilentlyContinue; throw "$Action exited $($p.ExitCode)" }
}
function Invoke-Setup([string]$File, [string]$Name, [string]$More = '') {
    $p = Start-Process $File -ArgumentList "/VERYSILENT /SUPPRESSMSGBOXES /NORESTART /CURRENTUSER /DIR=`"$app`" /LOG=`"$logs\p12-$Name.log`" $More" -PassThru
    $null = $p.Handle
    if (-not $p.WaitForExit(600000)) { $p | Stop-Process -Force; throw "setup did not return ($Name)" }
    if ($p.ExitCode -ne 0) { Get-Content "$logs\p12-$Name.log"; throw "setup exit $($p.ExitCode) ($Name)" }
}
function Get-Tasks { (@(Get-ScheduledTask -TaskPath '\WRFCoin\' -ErrorAction SilentlyContinue) | ForEach-Object TaskName | Sort-Object) -join ',' }
function Assert-Tasks([string]$Want, [string]$When) { $have = Get-Tasks; if ($have -cne $Want) { throw "tasks $When are '$have', expected '$Want'" } }
function Assert-Choices([bool]$Recovery, [bool]$Attester, [string]$When) {
    $c = Get-Content -LiteralPath $choices -Raw | ConvertFrom-Json
    if ($c.recovery -ne $Recovery -or $c.attester -ne $Attester) { throw "choices $When are $($c | ConvertTo-Json -Compress)" }
}
function Get-Node { @(Get-Process launch_api -ErrorAction SilentlyContinue | Where-Object { $_.Path -and $_.Path.StartsWith("$app\", [StringComparison]::OrdinalIgnoreCase) }) }
function Uninstall {
    if (-not (Test-Path -LiteralPath "$app\unins000.exe")) { return }
    $p = Start-Process "$app\unins000.exe" -ArgumentList '/VERYSILENT /SUPPRESSMSGBOXES /NORESTART' -PassThru
    $null = $p.Handle
    if (-not $p.WaitForExit(600000)) { throw 'uninstall did not return' }
    Start-Sleep -Seconds 10
    Assert-Tasks '' 'after the uninstall'
}
function Reset-Machine {
    Uninstall
    if (Get-Node) { throw 'a node still runs' }
    if (Test-Path -LiteralPath $root) { Remove-Item -LiteralPath $root -Recurse -Force }
}
$check = 'WRFCoin Background Check'

try {
    foreach ($on in $true, $false) {
        $name = if ($on) { 'on' } else { 'off' }
        Case "attester auto-start $name"
        Reset-Machine
        Invoke-Setup $Preview12 "$name-12"
        Invoke-Launcher 'NewOracleKey'   # Preview 12 turns auto-start on with the key
        Assert-Tasks 'WRFCoin Attester' 'on Preview 12'
        if (-not $on) { Invoke-Launcher 'AttesterAutoStartOff'; Assert-Tasks '' 'on Preview 12, turned off' }
        $key = (Get-FileHash -LiteralPath "$root\oracle.key").Hash
        Invoke-Launcher 'Start'          # setup must stop a running Preview 12 node
        if (@(Get-Node).Count -ne 1) { throw 'Preview 12 did not start its node' }

        Invoke-Setup $Setup "$name-13"
        if (Get-Node) { throw 'the Preview 12 node still runs after the upgrade' }
        Assert-Tasks '' 'right after the upgrade'
        if ((Get-FileHash -LiteralPath "$root\oracle.key").Hash -ne $key) { throw 'the upgrade changed the attester key' }
        if ($on) { Assert-Choices $false $true 'after the upgrade' }
        elseif (Test-Path -LiteralPath $choices) { Assert-Choices $false $false 'after the upgrade' }

        Invoke-Launcher 'Start'
        Assert-Tasks $(if ($on) { $check } else { '' }) 'after the first start'
        if ($on) {
            Invoke-Launcher 'BackgroundCheck'
            if (-not (Test-Path "$root\logs\attester-auto.log")) { throw 'the background check did not run the attester part' }
            if (Test-Path "$root\logs\recovery.log") { throw 'crash recovery ran without being chosen' }
        }
        Invoke-Launcher 'Stop'
        Write-Host "attester auto-start ${name}: kept across the upgrade, key and node data untouched"
    }

    Case 'the recovery box'
    Reset-Machine
    Invoke-Setup $Setup 'box-silent'
    Assert-Tasks '' 'after a silent first install'
    if (Test-Path -LiteralPath $choices) { throw 'a silent first install made a choice' }
    Invoke-Setup $Setup 'box-ticked' '/TASKS="recovery"'
    Assert-Choices $true $false 'after setup with the box ticked'
    Assert-Tasks $check 'after setup with the box ticked'
    Invoke-Setup $Setup 'box-silent-again'
    Assert-Choices $true $false 'after a silent upgrade'
    Invoke-Launcher 'Start'
    Assert-Tasks $check 'after a silent upgrade and a start'

    # What the task itself starts runs at normal priority. A runner may have no signed-in desktop for it.
    $node = @(Get-Node)
    Add-Type -Namespace P12 -Name Native -MemberDefinition '[System.Runtime.InteropServices.DllImport("kernel32.dll")] public static extern bool TerminateProcess(System.IntPtr h, uint code);'
    if (-not [P12.Native]::TerminateProcess($node[0].Handle, [uint32]3221226505)) { throw 'could not end the node' }   # 0xC0000409
    $null = $node[0].WaitForExit(30000); Start-Sleep -Seconds 2
    Start-ScheduledTask -TaskPath '\WRFCoin\' -TaskName $check
    $until = (Get-Date).AddMinutes(3)
    while ((Get-Date) -lt $until -and -not (Get-Node)) { Start-Sleep -Seconds 5 }
    if (Get-Node) {
        $class = @(Get-Node)[0].PriorityClass
        if ("$class" -ne 'Normal') { throw "the task started the node at priority $class" }
        Write-Host 'the task itself started the crashed node again, at normal priority'
    } else {
        $info = Get-ScheduledTaskInfo -TaskPath '\WRFCoin\' -TaskName $check
        if (Test-Path "$root\logs\recovery.log") { Get-Content "$root\logs\recovery.log"; throw 'the task ran but did not start the node' }
        Write-Host "::warning::the task did not run on this runner (last result $($info.LastTaskResult)); its priority is checked by its setting only"
    }
    $priority = (Get-ScheduledTask -TaskPath '\WRFCoin\' -TaskName $check).Settings.Priority
    if ($priority -notin 4, 5, 6) { throw "task priority $priority is not normal" }
    Invoke-Launcher 'Stop'

    Invoke-Setup $Setup 'box-unticked' '/TASKS="startup"'
    Assert-Choices $false $false 'after setup with the box unticked'
    Assert-Tasks '' 'after setup with the box unticked'
    Write-Host 'the recovery box: ticked and unticked are carried out, a silent setup changes nothing'
} finally {
    Get-Content "$root\logs\launcher.log" -Tail 40 -ErrorAction SilentlyContinue
    Uninstall
}
Write-Host 'Preview 12 upgrade cases: all passed'
