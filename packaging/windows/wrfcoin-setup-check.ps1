<#
Setup's question before it replaces files: is a node or attester of this install running?

Exit 10: none is. Exit 11: at least one is. Any other exit means the question was not answered, and setup
must not continue. Setup carries this script itself, so the state of the installed files does not matter.
The folder arrives as an argument, so its name is never read as PowerShell.
#>
[CmdletBinding()]
param(
    [Parameter(Mandatory)][string]$InstallDir
)

# As in wrfcoin-node.ps1: started from PowerShell 7, Windows PowerShell 5.1 inherits a module path that
# leaves it without its own commands. Set it before the first cmdlet runs.
if ($PSVersionTable.PSEdition -ne 'Core') {
    $env:PSModulePath = @(
        "$env:USERPROFILE\Documents\WindowsPowerShell\Modules",
        "$env:ProgramFiles\WindowsPowerShell\Modules",
        "$env:SystemRoot\System32\WindowsPowerShell\v1.0\Modules"
    ) -join ';'
}

$ErrorActionPreference = 'Stop'
Set-StrictMode -Version 3.0

try {
    # Test hook. It can only make setup refuse.
    if ($env:WRFCOIN_SETUP_CHECK_FAIL) { throw 'check made to fail' }
    $prefix = [System.IO.Path]::GetFullPath($InstallDir).TrimEnd('\') + '\'
    # All processes, then filter: asking by name would report "none" and an error the same way.
    $ours = @(Get-Process | Where-Object {
        if ($_.ProcessName -ne 'launch_api' -and $_.ProcessName -ne 'oracle_attester') { return $false }
        $path = $null
        try { $path = $_.Path } catch { }
        # A path that cannot be read (another user's process) counts as ours.
        (-not $path) -or $path.StartsWith($prefix, [System.StringComparison]::OrdinalIgnoreCase)
    })
    if ($ours.Count -gt 0) { exit 11 }
    exit 10
} catch {
    exit 2
}
