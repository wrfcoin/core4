<#
For the hosted smoke tests, before anything else they do. They install, end processes and write to or delete
%LOCALAPPDATA%\WRFCoin, where a real node keeps its keys. Two separate stops: only a GitHub-hosted runner, and only if
that folder does not exist yet, so what they change is their own.
#>
if ($env:CI -ne 'true' -or $env:GITHUB_ACTIONS -ne 'true' -or $env:RUNNER_ENVIRONMENT -ne 'github-hosted') { throw 'refusing to run: not a GitHub-hosted runner' }
if (-not $env:LOCALAPPDATA) { throw 'refusing to run: LOCALAPPDATA is not set' }
if (Test-Path -LiteralPath (Join-Path $env:LOCALAPPDATA 'WRFCoin')) { throw 'refusing to run: a WRFCoin folder already exists in LOCALAPPDATA' }

# At the end of a smoke test: its folder goes aside, so the next one starts without any.
function Move-SmokeData([string]$As) {
    for ($try = 1; ; $try++) {
        try { Rename-Item -LiteralPath (Join-Path $env:LOCALAPPDATA 'WRFCoin') -NewName "WRFCoin-smoke-$As"; return }
        catch { if ($try -ge 15) { throw }; Start-Sleep -Seconds 2 }   # a program that just ended may still hold a file
    }
}
