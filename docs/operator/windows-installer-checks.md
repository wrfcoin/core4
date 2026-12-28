# Windows installer: checks by hand

For a throwaway Windows machine, never a PC with a real node. The build job runs the other cases itself
(`packaging/windows/smoke_upgrade.ps1`). "Refuses" means: a clear message, no file changed, the node still running.
Keep the setup log (`setup.exe /LOG=setup.log`) and `%LOCALAPPDATA%\WRFCoin\logs\node.log` each time.

| # | Do | Expect |
|---|---|---|
| 3 | Start node and attester from the Start menu, run setup | Both stop, node log shows a graceful shutdown, node starts and resumes at its height |
| 4 | Make the node unable to stop in 120 s (suspend the process), run setup | Asks; answering No refuses |
| 8 | Delete `wrfcoin-node.ps1` from the install folder with the node running, run setup with its normal window | Asks to stop it; Yes stops the node cleanly and installs; No refuses |
| 11 | The same, started by double click | As above |
| 12 | Install under a Windows user whose name holds a space, an apostrophe and a non-English letter | Cases 3 and 8 behave the same |
| 14 | Run the node as a second Windows user, run setup as the first | Refuses, message makes sense |
| 15 | Cases 3 and 8 with the normal window | Same results as silent, apart from the question |
| 16 | Uninstall after an upgrade, with the normal window | Node stops, data kept unless you answer Yes |
| 17 | Install the published Preview 12 (check its SHA-256), Create Attester Key, upgrade with the normal window and the recovery box unticked, start the node | One task, "WRFCoin Background Check", no "WRFCoin Attester"; the status page says it starts the attester and not that it restarts the node |
| 18 | The same, but Attester Auto-Start Off before the upgrade | No task; the status page says the background check is off |
| 19 | First install with the normal window | The recovery box is ticked and says what it adds and how to turn it off; ticked: the task exists; unticked: it does not |
| 20 | Start menu, Crash Recovery Off, then run setup again with the normal window. Then the same with Crash Recovery On | The box shows Off (unticked), then On (ticked); going Back and Next keeps a change you make |

In the same run, check the "Build installer" log: four digest lines, each equal to the file in the downloaded setup
and in the installed folder.

## Sleep, upgrade and catch-up trial

Use the disposable test machine above, synthetic identities and a populated test chain.
Before an upgrade record the applied height, block hash there, and the node and attester
file comparison results. After upgrade, verify the same block and balances, the same
peer and attester identities, and application of a new block extending that tip.
Stop explicitly and confirm a later background check leaves it stopped. Never attach
keys, tokens, raw state or station data to a test report.

For a separate wake trial, sleep for at least two minutes while a peer is connected.
Arrange for the stale connection to close just after wake. Record seed retry eligibility,
reconnection and the first newly applied block separately. A level peer with a remembered
higher target may still receive a speculative request. It must not authorize a download
restart. Test zero peers, delayed replies and a validation halt separately. Only an
acknowledged restart after 30 minutes of eligible time counts against the allowance.

For each trial start a new CSV at wake or restart with a known target above the node.
Sample every ten seconds including the time spent reconnecting. Use no header. Record
elapsed seconds, applied chain height, target height and connected peer count, in that
order. Use the applied height from the node, never the downloader's speculative height.
For example, from the repository root in PowerShell:

```powershell
Get-Content -LiteralPath .\trial.csv | python packaging/windows/measure_sync.py
```

The rate is the net height gain per elapsed minute over the entire sample window.
First advancement and first catch-up are elapsed seconds to the first qualifying sample,
so their precision is the sampling interval. Catch-up requires a connection, a known
target and an applied height reaching the highest target seen so far. A later target
can place the node behind again. A null time means the event was never observed.
A height rewind invalidates this simple measurement. Record it separately and start
another trial. These measurements do not establish finality or attester inclusion.
