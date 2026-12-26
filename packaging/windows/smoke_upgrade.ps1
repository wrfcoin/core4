<#
Upgrade and repair cases for the installer, silent. Run by the Windows build job after the install smoke test.

Only on a GitHub-hosted runner without a WRFCoin folder (smoke_guard.ps1): it installs, stops and ends WRFCoin processes. Case numbers are
those of the release review; cases it cannot run are on the hand list in docs/operator/windows-installer-checks.md.
#>
param([Parameter(Mandatory)][string]$Setup)
$ErrorActionPreference = 'Stop'
Set-StrictMode -Version 3.0
. (Join-Path $PSScriptRoot 'smoke_guard.ps1')

$ps5 = "$env:SystemRoot\System32\WindowsPowerShell\v1.0\powershell.exe"
$logs = Join-Path $PWD 'target\installer'
$work = Join-Path $env:RUNNER_TEMP 'wrfcoin-upgrade'
$app = Join-Path $work 'app'
$root = Join-Path $env:LOCALAPPDATA 'WRFCoin'
$nodeLog = Join-Path $root 'logs\node.log'
$installed = 'launch_api.exe', 'wrfcoin.exe', 'oracle_attester.exe', 'chain-888.conf', 'attester-888.conf', 'wrfcoin-node.ps1'

function Case([string]$Name) { Write-Host "=== Case $Name" }
function Get-Ours([string]$Dir) {
    @(Get-Process -Name launch_api, oracle_attester -ErrorAction SilentlyContinue |
        Where-Object { $_.Path -and $_.Path.StartsWith("$Dir\", [System.StringComparison]::OrdinalIgnoreCase) })
}
function Get-Ids([string]$Dir) { (@(Get-Ours $Dir) | ForEach-Object Id | Sort-Object) -join ',' }
function Get-Snapshot([string]$Dir) {
    (Get-ChildItem -LiteralPath $Dir -File | Sort-Object Name |
        ForEach-Object { "$($_.Name)=$((Get-FileHash -LiteralPath $_.FullName).Hash)" }) -join ';'
}
function Get-SetupArguments([string]$Name, [string]$Dir) {
    "/VERYSILENT /SUPPRESSMSGBOXES /NORESTART /CURRENTUSER /DIR=`"$Dir`" /LOG=`"$logs\upgrade-$Name.log`""
}
function Invoke-Setup([string]$Name, [string]$Dir) {
    $p = Start-Process $Setup -ArgumentList (Get-SetupArguments $Name $Dir) -PassThru
    $null = $p.Handle
    if (-not $p.WaitForExit(600000)) { $p | Stop-Process -Force; throw "setup did not return ($Name)" }
    $p.ExitCode
}
function Assert-Installs([string]$Name, [string]$Dir) {
    $code = Invoke-Setup $Name $Dir
    if ($code -ne 0) { Get-Content "$logs\upgrade-$Name.log"; throw "setup exit $code ($Name)" }
    foreach ($f in $installed) { if (-not (Test-Path -LiteralPath (Join-Path $Dir $f))) { throw "not installed: $f ($Name)" } }
}
# Refused: non-zero exit, no file changed, whatever was running still runs.
function Assert-Refused([string]$Name, [string]$Dir) {
    $files = Get-Snapshot $Dir
    $ids = Get-Ids $Dir
    $code = Invoke-Setup $Name $Dir
    if ($code -eq 0) { Get-Content "$logs\upgrade-$Name.log"; throw "setup went ahead ($Name)" }
    if ((Get-Snapshot $Dir) -ne $files) { throw "files changed by a refused setup ($Name)" }
    if ((Get-Ids $Dir) -ne $ids) { throw "processes changed by a refused setup ($Name)" }
    Write-Host "refused with exit $code, nothing changed"
}
function Start-Node([string]$Dir) {
    $p = Start-Process $ps5 -ArgumentList "-NoProfile -WindowStyle Hidden -ExecutionPolicy Bypass -File `"$Dir\wrfcoin-node.ps1`" -Action Start -Quiet -NoBrowser" -PassThru
    $null = $p.Handle
    if (-not $p.WaitForExit(180000)) { throw 'the launcher did not return' }
    if (@(Get-Ours $Dir).Count -eq 0) { Get-Content $nodeLog -Tail 50; throw 'the node did not start' }
}
# Stand-ins are the system's ping.exe under our names.
function Start-Standin([string]$Path) {
    Copy-Item -LiteralPath "$env:SystemRoot\System32\PING.EXE" -Destination $Path -Force
    $p = Start-Process $Path -ArgumentList '-n 3600 127.0.0.1' -WindowStyle Hidden -PassThru
    Start-Sleep -Seconds 2
    if ($p.HasExited) { throw "stand-in $Path did not stay running" }
    $p
}
function Stop-Ours([string]$Dir) {
    Get-Ours $Dir | Stop-Process -Force
    Start-Sleep -Seconds 3
}
function Assert-Stopped([string]$Dir) { if (@(Get-Ours $Dir).Count -ne 0) { throw 'still running' } }
function Assert-GracefulSince([int]$Before) {
    $now = @(Select-String -Path $nodeLog -Pattern 'initiating graceful shutdown').Count
    if ($now -le $Before) { throw 'node.log shows no new graceful shutdown' }
}
function Get-Graceful { @(Select-String -Path $nodeLog -Pattern 'initiating graceful shutdown' -ErrorAction SilentlyContinue).Count }

Remove-Item $work -Recurse -Force -ErrorAction SilentlyContinue
New-Item -ItemType Directory -Force $work | Out-Null

Case '1 first install'
Assert-Installs 'c1' $app

Case '2 upgrade with nothing running'
Set-Content -LiteralPath (Join-Path $root 'reachable.conf') -Value 'WRFCOIN_API_PORT=8556' -Encoding ascii
$kept = 'operator.token', 'reachable.conf' | ForEach-Object { (Get-FileHash -LiteralPath (Join-Path $root $_)).Hash }
Assert-Installs 'c2' $app
$after = 'operator.token', 'reachable.conf' | ForEach-Object { (Get-FileHash -LiteralPath (Join-Path $root $_)).Hash }
if (($kept -join ',') -ne ($after -join ',')) { throw 'an upgrade changed the token or reachable.conf' }

Case '3 upgrade over a running node'
Start-Node $app
$before = Get-Graceful
Assert-Installs 'c3' $app
Assert-Stopped $app
Assert-GracefulSince $before
Start-Node $app
Stop-Ours $app

Case '5 configuration missing, nothing running: the repair'
Remove-Item -LiteralPath "$app\chain-888.conf"
Assert-Installs 'c5' $app
Start-Node $app
Stop-Ours $app

Case '6 launcher missing, then damaged, nothing running'
Remove-Item -LiteralPath "$app\wrfcoin-node.ps1"
Assert-Installs 'c6a' $app
Set-Content -LiteralPath "$app\wrfcoin-node.ps1" -Value 'this is not a script {' -Encoding ascii
Assert-Installs 'c6b' $app

Case '7 configuration missing, node running: Stop does not read it, so setup stops the node and repairs'
Start-Node $app
Remove-Item -LiteralPath "$app\chain-888.conf"
$before = Get-Graceful
Assert-Installs 'c7' $app
Assert-Stopped $app
Assert-GracefulSince $before

Case '8 launcher missing, node running: a silent setup refuses'
Start-Node $app
Remove-Item -LiteralPath "$app\wrfcoin-node.ps1"
Assert-Refused 'c8' $app

Case '11 the same, with setup started from Windows PowerShell (this script is PowerShell 7)'
$files = Get-Snapshot $app
$inner = "`$p = Start-Process -FilePath '$Setup' -ArgumentList '$(Get-SetupArguments 'c11' $app)' -PassThru; `$null = `$p.Handle; `$p.WaitForExit(); exit `$p.ExitCode"
$encoded = [Convert]::ToBase64String([System.Text.Encoding]::Unicode.GetBytes($inner))
$p = Start-Process $ps5 -ArgumentList "-NoProfile -EncodedCommand $encoded" -PassThru
$null = $p.Handle
if (-not $p.WaitForExit(600000)) { throw 'setup did not return (c11)' }
if ($p.ExitCode -eq 0) { throw 'setup went ahead (c11)' }
if ((Get-Snapshot $app) -ne $files -or @(Get-Ours $app).Count -eq 0) { throw 'a refused setup changed something (c11)' }
Stop-Ours $app
Assert-Installs 'c11-after' $app

Case '9 only the attester running and Stop broken'
Remove-Item -LiteralPath "$app\wrfcoin-node.ps1"
$null = Start-Standin "$app\oracle_attester.exe"
Assert-Refused 'c9' $app
Stop-Ours $app
Assert-Installs 'c9-after' $app

Case '10 the check itself fails'
$env:WRFCOIN_SETUP_CHECK_FAIL = '1'
try { Assert-Refused 'c10' $app } finally { Remove-Item Env:WRFCOIN_SETUP_CHECK_FAIL }
if (-not (Select-String -Path "$logs\upgrade-c10.log" -Pattern 'Running-node check: 2' -Quiet)) { throw 'c10 refused for another reason' }

Case '13 another launch_api.exe running from another folder'
New-Item -ItemType Directory -Force "$work\other" | Out-Null
$other = Start-Standin "$work\other\launch_api.exe"
Assert-Installs 'c13' $app
if ($other.HasExited) { throw 'setup ended a program that is not ours' }
$other | Stop-Process -Force

Case '12 a folder with a space, both apostrophes and a non-English letter'
$odd = Join-Path $work ("O'Brien " + [char]0x2019 + ' ' + [char]0x00FC + ' app')
Assert-Installs 'c12-first' $odd
Start-Node $odd
Assert-Installs 'c12-running' $odd
Assert-Stopped $odd
Remove-Item -LiteralPath "$odd\chain-888.conf"
Assert-Installs 'c12-repair' $odd
Start-Node $odd
Remove-Item -LiteralPath "$odd\wrfcoin-node.ps1"
Assert-Refused 'c12-refused' $odd
Stop-Ours $odd
Assert-Installs 'c12-after' $odd

Case '16 uninstall after an upgrade'
Start-Node $odd
$p = Start-Process "$odd\unins000.exe" -ArgumentList '/VERYSILENT /SUPPRESSMSGBOXES /NORESTART' -PassThru
$null = $p.Handle
if (-not $p.WaitForExit(600000)) { throw 'uninstall did not return' }
Start-Sleep -Seconds 15
Assert-Stopped $odd
if (-not (Test-Path -LiteralPath (Join-Path $root 'data'))) { throw 'a silent uninstall removed the data folder' }
Move-SmokeData 'upgrade'
Write-Host 'upgrade and repair cases: all passed'
