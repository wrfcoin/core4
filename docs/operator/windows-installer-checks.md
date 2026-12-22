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

In the same run, check the "Build installer" log: four digest lines, each equal to the file in the downloaded setup
and in the installed folder.
