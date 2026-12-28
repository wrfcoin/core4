<#
For the launcher tests only; never installed. Lets a test run wrfcoin-node.ps1's own functions on a PC that also
runs a real node, without reaching its tasks, processes, registry or network.

Get-SafeLauncher reads the launcher, never runs it. It replaces each call that acts on the PC with a Test-* function,
which refuses until the test gives it a body, and then checks the result against the lists below. Anything not on
them, new or overlooked, is an error, so nothing of the launcher is loaded. Replacing the names matters: a stub with
the real name is not enough, because Windows loads the module on first use and puts the real command back over it.

    . (Join-Path (Split-Path -Parent $Launcher) 'launcher_test_guard.ps1')
    $safe = Get-SafeLauncher $Launcher $PSCommandPath
    . ([scriptblock]::Create($safe.Code))

Tests that need the real thing run on GitHub's Windows runner only (Get-RealLauncher refuses elsewhere).
#>

$GuardCommands = @{
    'Get-ScheduledTask' = 'Test-GetTask'; 'Register-ScheduledTask' = 'Test-RegisterTask'; 'Unregister-ScheduledTask' = 'Test-UnregisterTask'
    'New-ScheduledTaskAction' = 'Test-NewTaskAction'; 'New-ScheduledTaskTrigger' = 'Test-NewTaskTrigger'
    'New-ScheduledTaskSettingsSet' = 'Test-NewTaskSettings'; 'New-ScheduledTaskPrincipal' = 'Test-NewTaskPrincipal'
    'Start-Process' = 'Test-OpenProcess'; 'Stop-Process' = 'Test-StopProcess'; 'Add-Type' = 'Test-AddType'
    'Invoke-WebRequest' = 'Test-InvokeWebRequest'; 'Invoke-RestMethod' = 'Test-InvokeRestMethod'
}
$GuardMethods = @{
    '[System.Diagnostics.Process]::Start' = 'Test-StartProcess'; '[WrfcoinConsoleCtrl]::SendCtrlC' = 'Test-SendCtrlC'
    '[System.Net.WebRequest]::Create' = 'Test-WebRequest'; '[System.Windows.MessageBox]::Show' = 'Test-ShowBox'
}
$GuardSafeCommands = @('Add-Content', 'ConvertFrom-Json', 'ConvertTo-Json', 'ForEach-Object', 'Get-Content', 'Get-Date', 'Get-Item',
    'Get-NetTCPConnection', 'Get-Process', 'Join-Path', 'Measure-Object', 'Move-Item', 'New-Item', 'New-Object', 'New-TimeSpan', 'Out-Null',
    'Out-String', 'Remove-Item', 'Select-Object', 'Set-StrictMode', 'Split-Path', 'Start-Sleep', 'Test-Path', 'Where-Object', 'Write-Output')
$GuardSafeMethods = @('[DateTimeOffset]::FromUnixTimeSeconds', '[double]::TryParse', '[Environment]::GetFolderPath',
    '[Environment]::SetEnvironmentVariable', '[Math]::Floor', '[Math]::Min', '[System.InvalidOperationException]::new',
    '[System.IO.Directory]::Exists', '[System.IO.Directory]::GetAccessControl', '[System.IO.Directory]::SetAccessControl',
    '[System.IO.File]::GetAccessControl', '[System.IO.File]::Move', '[System.IO.File]::ReadAllLines', '[System.IO.File]::ReadAllText',
    '[System.IO.File]::SetAccessControl', '[System.IO.File]::WriteAllText', '[System.IO.Path]::GetFullPath',
    '[System.Security.Cryptography.RandomNumberGenerator]::Create', '[System.Security.Principal.WindowsIdentity]::GetCurrent')
$GuardSafeMembers = @('Add', 'AddAccessRule', 'AddMinutes', 'AddSeconds', 'Close', 'Contains', 'Dispose', 'GetAccessRules', 'GetBaseException',
    'GetBytes', 'GetResponse', 'GetResponseStream', 'IndexOf', 'ReadToEnd', 'ReleaseMutex', 'SetAccessRuleProtection', 'Split', 'StartsWith',
    'Substring', 'ToLocalTime', 'ToLower', 'ToString', 'ToUnixTimeSeconds', 'Trim', 'TrimEnd', 'WaitOne')
$GuardSafeObjects = @('byte[]', 'System.Diagnostics.ProcessStartInfo', 'System.IO.StreamReader', 'System.Threading.Mutex',
    'System.Security.AccessControl.DirectorySecurity', 'System.Security.AccessControl.FileSecurity',
    'System.Security.AccessControl.FileSystemAccessRule')

function Read-GuardAst([string]$Text, [string]$What) {
    $errors = $null
    $ast = [System.Management.Automation.Language.Parser]::ParseInput($Text, [ref]$null, [ref]$errors)
    if ($errors.Count -gt 0) { throw "$What does not parse: $($errors[0])" }
    return $ast
}
function Find-GuardNodes($Ast, [type]$Type) { return @($Ast.FindAll({ param($n) $n -is $Type }.GetNewClosure(), $true)) }
function Get-GuardMethod($Node) { return "$($Node.Expression.Extent.Text)::$($Node.Member.Extent.Text)" }

function Get-SafeLauncher([string]$Launcher, [string]$Harness, [string[]]$LeaveReal = @()) {
    # $LeaveReal exists to prove that the check below refuses.
    $command = [System.Management.Automation.Language.CommandAst]
    $method = [System.Management.Automation.Language.InvokeMemberExpressionAst]
    $ast = Read-GuardAst ([System.IO.File]::ReadAllText($Launcher)) 'wrfcoin-node.ps1'
    $functions = @($ast.FindAll({ param($n) $n -is [System.Management.Automation.Language.FunctionDefinitionAst] }, $false))
    $text = ($functions | ForEach-Object { $_.Extent.Text }) -join "`n`n"

    # Include the dispatch in the same rewrite and allowlist pass. A
    # harness may call the checked function, never compile the raw switch.
    $dispatch = @($ast.FindAll({
        param($n)
        $n -is [System.Management.Automation.Language.SwitchStatementAst] -and $n.Condition.Extent.Text -eq '$Action'
    }, $true))
    if ($dispatch.Count -ne 1) { throw 'launcher test guard: expected one action dispatch' }
    $text += "`n`n" + 'function Invoke-GuardedDispatch([string]$Action) {' + "`n" + $dispatch[0].Extent.Text + "`n}"

    # 1. Replace, from the end so that earlier positions stay valid.
    $edits = @()
    $parsed = Read-GuardAst $text 'the launcher functions'
    foreach ($node in (Find-GuardNodes $parsed $command)) {
        $first = $node.CommandElements[0].Extent
        $name = $node.GetCommandName()
        if ($name -and $GuardCommands.Contains($name) -and $LeaveReal -notcontains $name) {
            $edits += @{ at = $first.StartOffset; to = $first.EndOffset; text = $GuardCommands[$name] }
        } elseif (-not $name -and $first.Text -ceq '$CliExe') {
            $edits += @{ at = $node.Extent.StartOffset; to = $first.EndOffset; text = 'Test-RunCli' }
        }
    }
    foreach ($node in (Find-GuardNodes $parsed $method)) {
        $name = Get-GuardMethod $node
        if ($node.Static -and $GuardMethods.Contains($name) -and $LeaveReal -notcontains $name) {
            $values = @($node.Arguments | ForEach-Object { "($($_.Extent.Text))" }) -join ' '
            $edits += @{ at = $node.Extent.StartOffset; to = $node.Extent.EndOffset; text = "($($GuardMethods[$name]) $values)" }
        }
    }
    foreach ($edit in ($edits | Sort-Object { $_.at } -Descending)) { $text = $text.Remove($edit.at, $edit.to - $edit.at).Insert($edit.at, $edit.text) }

    # 2. Check what is left, and the test script itself.
    $stubs = @($GuardCommands.Values) + @($GuardMethods.Values) + 'Test-RunCli'
    $known = @($functions | ForEach-Object { $_.Name }) + $stubs + $GuardSafeCommands
    $bad = @()
    $parsed = Read-GuardAst $text 'the guarded launcher'
    foreach ($node in (Find-GuardNodes $parsed $command)) {
        $name = $node.GetCommandName()
        if (-not $name) { $bad += "a command known only when it runs: $($node.CommandElements[0].Extent.Text)" }
        elseif ($known -notcontains $name) { $bad += $name }
        elseif ($name -eq 'New-Object' -and $GuardSafeObjects -notcontains $node.CommandElements[1].Extent.Text) { $bad += "New-Object $($node.CommandElements[1].Extent.Text)" }
        elseif ($node.CommandElements[0].Extent.Text -match '(?i)(registry::|hk(lm|cu):)') { $bad += $name }
    }
    foreach ($node in (Find-GuardNodes $parsed $method)) {
        if ($node.Static) { if ($GuardSafeMethods -notcontains (Get-GuardMethod $node)) { $bad += (Get-GuardMethod $node) } }
        elseif ($GuardSafeMembers -notcontains $node.Member.Extent.Text) { $bad += ".$($node.Member.Extent.Text)()" }
    }
    if ($text -match '(?i)(registry::|\bhk(lm|cu):|Microsoft\.Win32)') { $bad += "the registry ($($Matches[0]))" }
    $test = Read-GuardAst ([System.IO.File]::ReadAllText($Harness)) 'the test script'
    foreach ($node in (Find-GuardNodes $test $command)) { if ($GuardCommands.Contains("$($node.GetCommandName())")) { $bad += "the test script's own $($node.GetCommandName())" } }
    foreach ($node in (Find-GuardNodes $test $method)) { if ($node.Static -and $GuardMethods.Contains((Get-GuardMethod $node))) { $bad += "the test script's own $(Get-GuardMethod $node)" } }
    if ($bad.Count -gt 0) { throw "launcher test guard: nothing was run, because the code under test can still reach: $(@($bad | Sort-Object -Unique) -join ', ')" }

    $defaults = ($stubs | Where-Object { $_ -ne 'Test-WebRequest' } | ForEach-Object { "function $_ { throw 'the code under test called $_, which this test gave no body' }" }) -join "`n"
    # Only ports that the test itself listens on.
    $defaults += "`nfunction Test-WebRequest([string]`$Url) { if (@(`$script:TestPorts) -notcontains ([uri]`$Url).Port) { throw `"not a port of this test: `$Url`" }; return [System.Net.WebRequest]::Create(`$Url) }"
    return [pscustomobject]@{ Ast = $ast; Code = "$defaults`n$text" }
}

function Get-RealLauncher([string]$Launcher) {
    if ($env:GITHUB_ACTIONS -ne 'true' -or $env:RUNNER_ENVIRONMENT -ne 'github-hosted') { throw 'launcher test guard: the unguarded launcher runs on a GitHub-hosted runner only' }
    $ast = Read-GuardAst ([System.IO.File]::ReadAllText($Launcher)) 'wrfcoin-node.ps1'
    $functions = $ast.FindAll({ param($n) $n -is [System.Management.Automation.Language.FunctionDefinitionAst] }, $false)
    return [pscustomobject]@{ Ast = $ast; Code = (($functions | ForEach-Object { $_.Extent.Text }) -join "`n`n") }
}
