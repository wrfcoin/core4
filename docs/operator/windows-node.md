# Running a WRFCoin node on Windows

One download, no WSL, Docker, Rust or command line. The installer sets up a
**sync-only** node for testnet chain 888: it downloads and checks the whole chain
from the public seed, makes outbound connections only, and holds no
block-signing key.

Requirements: 64-bit Windows 10 or 11, free disk space for the chain (it grows),
and an internet connection. No administrator rights are needed.

## Install

Install the preview offered on [wrfcoin.com/downloads](https://wrfcoin.com/downloads).

1. Download `wrfcoin-node-<version>-windows-x86_64-setup.exe` and its `SHA256SUMS`
   into the same folder, from [wrfcoin.com/downloads](https://wrfcoin.com/downloads)
   or the [releases page](https://github.com/wrfcoin/core4/releases). Check the file
   before you run it: open PowerShell in that folder and paste
   [the download check](#check-the-download).
2. Run the installer. **It is not code-signed yet**, so Windows may say it protected
   your PC. If the hash matched, click **More info**, then **Run anyway**. See
   [If Windows warns you](#if-windows-warns-you).
3. Click through the wizard. You can tick "Start the WRFCoin node when I sign in to
   Windows" (off by default). On the last page, leave "Start the WRFCoin node now"
   ticked.

The installer puts the program in `%LOCALAPPDATA%\Programs\WRFCoin Node` and adds
a **WRFCoin Node** folder to the Start menu.

### Check the download

Paste this into PowerShell in the folder that holds the installer and
`SHA256SUMS`. It finds the installer, computes its SHA-256 and compares it with
the line for that file in `SHA256SUMS`:

```powershell
$f = Get-ChildItem .\wrfcoin-node-*-windows-x86_64-setup.exe | Sort-Object LastWriteTime | Select-Object -Last 1
$want = ((Get-Content .\SHA256SUMS | Where-Object { $_ -match [regex]::Escape($f.Name) + '$' }) -split '\s+')[0]
$got = (Get-FileHash $f.FullName -Algorithm SHA256).Hash
if ($want -and $got -eq $want) { "OK: $($f.Name) matches SHA256SUMS" } else { "STOP: $($f.Name) does not match SHA256SUMS. Delete it and do not run it." }
```

It must print `OK`. Anything else (`STOP`, or an error because a file is
missing) means: do not run the installer. Delete it and download both files
again. If more than one installer is in the folder, it checks the newest one.

`certutil -hashfile <file> SHA256` works too (in Command Prompt as well); compare
its output with `SHA256SUMS` by eye.

### If Windows warns you

The installer is not code-signed yet, so Windows may say it protected your PC and
Microsoft Defender may flag it. A matching SHA-256 proves this is the file we
published, not that it is harmless.

If Defender quarantines it, leave it there: **do not add an antivirus exclusion or
turn Defender off**. Update Defender, download again and check the hash. If it is
still flagged, wait for a newer build and
[tell us](https://github.com/wrfcoin/testnet-support/issues/new/choose) on the
public Testnet tracker. Leave out account details.

Check [Windows Security protection history](https://support.microsoft.com/en-us/windows/security/windows-security/protection-history-in-the-windows-security-app).
If a threat remains active, use the recommended protection actions and seek help
from a trusted security professional. Keep backups, keys and personal details private.

## Start and stop

- **Start:** Start menu → **WRFCoin Node**. The node starts in the background (no
  window) and your browser opens its status page once it is up. Choosing the
  entry again while the node runs just opens the page again.
- **Stop from the status page:** press **Stop node** on the page and confirm. The
  node disconnects from other nodes, saves its place and exits (the same steps as
  Ctrl+C); once it no longer answers, the page says "Node stopped. Start it again
  from Start menu → WRFCoin Node." The button only works on a page opened from the
  **WRFCoin Node** entry (or after you paste the operator token, below).
- **Stop from the Start menu:** Start menu → **Stop WRFCoin Node**. This asks the
  node to stop, the same way as the page's button (or with Ctrl+C on its hidden
  console if it does not answer), waits until it has saved its place and
  exited, and then says so. It always works, even with the page closed.

The next start resumes from where the node stopped.

The node keeps running after you close the browser. It writes its log to
`%LOCALAPPDATA%\WRFCoin\logs\node.log` (the previous run's log is `node.log.1`).
Only one node can run at a time (it uses ports 8556 and 9000 on this PC). To run
it next to another node on the same PC, see [Two nodes on one PC](#two-nodes-on-one-pc).

### The firewall prompt

Windows may ask whether to allow `launch_api.exe` on networks. A sync-only node
needs **no inbound access**: it only connects out to the seed. Choose **Cancel**
(deny); the node syncs either way. (If you later open your port, below, you
remove that "deny" again.)

## Check that it is syncing

Start menu → **WRFCoin Node Status** opens `http://127.0.0.1:8556/dashboard` in
your browser (on the port you chose, if you moved it: see
[Two nodes on one PC](#two-nodes-on-one-pc)). The chain panel shows the height climbing and the number of peers.
The raw numbers are at `http://127.0.0.1:8556/network/info`: look for
`"chain_id":"888"`, `chain_height` going up, and `peer_count` of 1 or more.

From an empty folder the node reached about 9,700 blocks in 15 minutes on a laptop.
The page only answers on this PC (127.0.0.1); nothing is exposed to your network.

### The operator token, and how the page gets it

The **Stop node** button and the host panel (CPU, memory, disks) need this
node's operator token. It is in `%LOCALAPPDATA%\WRFCoin\operator.token`
(created at install, unique to this PC, readable only by your Windows account).
You do not need it to watch the sync.

When you open the page with Start menu → **WRFCoin Node** or **WRFCoin Node
Status**, the launcher hands the
token over for you: it opens `http://127.0.0.1:8556/dashboard#operator=<token>`.
The part after `#` is a URL *fragment*: browsers never send it to the node, so it
appears in no request and no log. The page moves it into that browser tab's
session storage (gone when the tab closes) and immediately removes it from the
address bar. A typed or bookmarked URL opens the page without the token; there, paste the token into the field under
**Host** (on another computer, or a node you run some other way, paste works the
same). **Forget** clears it from the tab.

## Open your port (optional)

By default the node only connects out. Opening one port lets other nodes connect
to yours, which a bonded node needs. You do it in four steps: give the PC a fixed
address on your network, forward the port on your router, allow it in Windows
Firewall, and tell the node its public address. Only **TCP 9000** (the node's
peer-to-peer port) is opened; the status page and its API stay on this PC
(127.0.0.1) and are never reachable from outside.

**1. This PC's address on your network.** In PowerShell:

```powershell
Get-NetIPAddress -AddressFamily IPv4 | Where-Object { $_.PrefixOrigin -in 'Dhcp','Manual' } | Select-Object InterfaceAlias, IPAddress
```

Note the address of the adapter you use (for example `192.168.1.20`). In your
router's settings, reserve that address for this PC (often called "DHCP
reservation" or "static lease"), so the forward below keeps pointing at it.

**2. Router: forward TCP 9000.** In the router's port-forwarding page add one
rule: protocol **TCP**, external port **9000**, internal address = the address
from step 1, internal port **9000**. Nothing else. Also note your router's
**public (WAN) address**, shown on its status page (or search "what is my IP"
from this PC). If it changes now and then, a free dynamic-DNS name for it works
too.

**3. Windows Firewall: allow the node on TCP 9000.** Open PowerShell **as
administrator** (Start → type PowerShell → Run as administrator) and run the
lines below. If Windows asked for a *different* administrator account's
password, replace `$env:LOCALAPPDATA` with `C:\Users\<your user name>\AppData\Local`.

```powershell
$node = "$env:LOCALAPPDATA\Programs\WRFCoin Node\launch_api.exe"
# If you answered "Cancel" to the first firewall prompt, Windows created block
# rules for the node; a block rule wins over an allow rule, so remove them.
Get-NetFirewallApplicationFilter -Program $node | Get-NetFirewallRule |
  Where-Object { $_.Direction -eq 'Inbound' -and $_.Action -eq 'Block' } | Remove-NetFirewallRule
New-NetFirewallRule -DisplayName 'WRFCoin node P2P (TCP 9000)' -Direction Inbound -Action Allow `
  -Protocol TCP -LocalPort 9000 -Program $node -Profile Any
```

The rule admits only `launch_api.exe`, only on TCP 9000. To undo it later:
`Remove-NetFirewallRule -DisplayName 'WRFCoin node P2P (TCP 9000)'`.

**4. Tell the node.** Create `%LOCALAPPDATA%\WRFCoin\reachable.conf`
(`notepad "$env:LOCALAPPDATA\WRFCoin\reachable.conf"`) with these two lines,
your public address in the second:

```
WRFCOIN_P2P_HOST=0.0.0.0
WRFCOIN_P2P_EXTERNAL_ADDR=/ip4/203.0.113.7/tcp/9000
```

(With a dynamic-DNS name: `WRFCOIN_P2P_EXTERNAL_ADDR=/dns4/yourname.example.org/tcp/9000`.)
The first line makes the node listen on your network instead of only on this PC;
the second is the address it tells other nodes to dial. The file may contain only
these two settings, the two bonded-mode settings (see [Bonded mode](#bonded-mode-testnet))
and `#` comment lines: anything else, a typo or a malformed
address stops the start with a message saying which line is wrong, and
`launch_api.exe` settings from the installed `chain-888.conf` stay as they are.
Restart the node (Start menu → **Stop WRFCoin Node**, then **WRFCoin Node**).

**Check it.**

- The status page shows your address under **Reachable at** (it says "outbound
  only" while no address is set).
- `Get-NetTCPConnection -LocalPort 9000 -State Listen` lists `0.0.0.0` port 9000.
- From **outside** your network, for example a phone on mobile data with a port
  checker app, or a friend's PC: `Test-NetConnection 203.0.113.7 -Port 9000`
  (your address) should report `TcpTestSucceeded : True`. Testing your public
  address from inside your own network often fails even when everything is
  right, because many routers do not loop back.

To close the port again: delete `reachable.conf`, restart the node, and remove
the router rule and the firewall rule.

## Two nodes on one PC

The node uses two ports on this PC: **8556** for its local API and status page,
and **9000** for P2P. If another node already uses them (for example one in WSL
or Docker on the same PC), the WRFCoin Node start stops with "another program
already answers on http://127.0.0.1:8556". Give this node its own ports in
`%LOCALAPPDATA%\WRFCoin\reachable.conf` (create the file if it is not there):

```
WRFCOIN_API_PORT=8566
WRFCOIN_P2P_PORT=9010
```

Each value is a whole number from 1024 to 65535, and the two must differ (also
from the default of the one you leave out). Any other value stops the start
with a message naming the line. Stop the node, save the file, start it again.
Then the status page is at `http://127.0.0.1:8566/dashboard`; the
**WRFCoin Node Status** entry, the attester and the receipt and address timers
all follow the new API port by themselves.

If you also opened your port or run in bonded mode, use the new P2P port
everywhere [Open your port](#open-your-port-optional) says 9000: the router
rule, the firewall rule and the end of `WRFCOIN_P2P_EXTERNAL_ADDR`
(`/ip4/203.0.113.7/tcp/9010`). The status page's port guide still says 9000. To
go back to the defaults, remove the two lines.

## Where the data lives

| What | Where |
|---|---|
| Program (`launch_api.exe`, `wrfcoin.exe`), chain-888 config, launcher | `%LOCALAPPDATA%\Programs\WRFCoin Node` |
| Chain database (`WRFCOIN_DATA_DIR`) | `%LOCALAPPDATA%\WRFCoin\data` |
| Node identity key | `%LOCALAPPDATA%\WRFCoin\data\peer_identity.key` |
| Local API operator token | `%LOCALAPPDATA%\WRFCoin\operator.token` |
| Server key (only if you bond, below) | `%LOCALAPPDATA%\WRFCoin\server.key` |
| Open-port settings (optional) | `%LOCALAPPDATA%\WRFCoin\reachable.conf` |
| Node log, launcher errors | `%LOCALAPPDATA%\WRFCoin\logs\node.log`, `logs\launcher.log` |
| Crash recovery decisions | `%LOCALAPPDATA%\WRFCoin\logs\recovery.log` |

`%LOCALAPPDATA%\WRFCoin` is restricted to your Windows account: the launcher
removes inherited permissions and grants only your user, so other accounts on the
PC cannot read the identity key or token. Start menu → **WRFCoin Node Data Folder**
opens it.

## Server key for bonding (testnet only)

A bonded node registers a **server key** and signs every snapshot it serves with
it. Linux nodes keep that key in a hardware token (PKCS#11); on testnet a Windows
node may keep it in a file instead. Create it once, in PowerShell:

```powershell
& "$env:LOCALAPPDATA\Programs\WRFCoin Node\wrfcoin-node.ps1" -Action ServerKey
```

This writes `%LOCALAPPDATA%\WRFCoin\server.key` (a random ed25519 seed, 64 hex
characters), readable only by your Windows account. It never replaces an
existing key. Start the node again (Start menu → **Stop WRFCoin Node**, then
**WRFCoin Node**); from then on the launcher passes the file to the node as
`WRFCOIN_SNAPSHOT_SERVER_KEY_FILE` and `node.log` shows

```
[signer] TESTNET software server key active: KeyFileSigner(...server.key) (public key <64 hex>)
```

That public key is the `--server-key` of your bond. The node still never
produces blocks; it now signs the snapshots it serves. The operator CLI that the
installer puts next to the node prints the same key without starting anything:

```powershell
$cli = "$env:LOCALAPPDATA\Programs\WRFCoin Node\wrfcoin.exe"
& $cli --output json node bond key-info --key-file "$env:LOCALAPPDATA\WRFCoin\server.key"
```

Rules the node enforces (it refuses to start otherwise):

- **Testnet only.** The key file is accepted only when the node runs with
  `WRFCOIN_NETWORK_ID=testnet` and a testnet chain id (chain 888). Any other
  network, mainnet included, still requires a hardware token.
- **Only your account can read it.** The file's owner and every allow entry
  must be you, SYSTEM or Administrators. The launcher locks the file on every
  start; if you copy it elsewhere, lock it again (`icacls <file> /inheritance:r
  /grant:r "%USERNAME%:F"`).
- **Not together with an HSM.** If `WRFCOIN_HSM_MODULE_PATH` is also set, the node
  stops: the token is the default signer, so pick one.

Back up `server.key` somewhere only you can read: a new key means a new bond. To
stop serving as a bonded node, turn bonded mode off (below), or stop the node and
move the file out of the folder.

## Bonded mode (testnet)

A bonded node answers other bonded nodes' snapshot fetches over its P2P port and
is paid for an epoch when one of them fetched from it and the receipt was
submitted in time. Bonded mode is **off** unless you switch it on, and it is all
or nothing. You need, in this order:

1. your port open: [Open your port](#open-your-port-optional), steps 1-4, so
   `reachable.conf` already has `WRFCOIN_P2P_HOST=0.0.0.0` and your
   `WRFCOIN_P2P_EXTERNAL_ADDR`;
2. a server key: [Server key for bonding](#server-key-for-bonding-testnet-only);
3. your bond's **service alias**: the `--service-alias` of `wrfcoin node bond
   deposit`. Receipts name this node by it, so it must be the same string.

Then add two lines to `%LOCALAPPDATA%\WRFCoin\reachable.conf`:

```
WRFCOIN_P2P_HOST=0.0.0.0
WRFCOIN_P2P_EXTERNAL_ADDR=/ip4/203.0.113.7/tcp/9000
WRFCOIN_P2P_SERVE_BONDED_SNAPSHOTS=1
WRFCOIN_SERVICE_ID=tony-laptop
```

and restart the node (Start menu → **Stop WRFCoin Node**, then **WRFCoin Node**).

The launcher checks the whole set before it starts anything. It refuses to start,
with a message saying what is missing, when:

- `WRFCOIN_P2P_SERVE_BONDED_SNAPSHOTS` is anything but `1` (to turn bonded mode
  off, delete the line; `0` or `true` is refused, so a typo never looks like "on");
- `WRFCOIN_SERVICE_ID` is missing, or is not 1-128 characters of `A-Z a-z 0-9 . _ -`
  starting with a letter or digit, or is set without bonded mode;
- `WRFCOIN_P2P_HOST` is missing or a `127.x` address, or `WRFCOIN_P2P_EXTERNAL_ADDR`
  is missing (other nodes could not reach you);
- `server.key` does not exist.

The node stays a **sync-only** node in bonded mode (`WRFCOIN_SYNC_ONLY=1` from
`chain-888.conf`): it never makes blocks and needs no block-producer key. The
server key still loads (it is resolved before the sync-only check) and signs the
snapshots and tickets the node serves.

**Check it.**

- The status page shows **Mode: Bonded (tony-laptop)** and the ladder marks
  **Bonded node: You are here**. "Bonded, no server key" or "Bonded, port not
  set" means a piece is missing.
- `node.log` has `Serving bonded snapshot fetches over P2P` and the
  `TESTNET software server key active` line with your server key.
- `http://127.0.0.1:8556/network/peer_id` shows
  `"bonded":{"serving":true,"service_id":"tony-laptop","server_key":"<64 hex>"}`;
  `server_key` must be the `--server-key` of your bond.

## Receipts: getting paid each epoch (testnet)

A bonded node is paid for an epoch only if its **owner** signs and submits that
epoch's receipt before the epoch closes. The launcher can do this for you every
30 minutes while you are signed in, with no window and no admin rights.

You need:

1. bonded mode working ([Bonded mode](#bonded-mode-testnet));
2. the bond owner's key as `%LOCALAPPDATA%\WRFCoin\owner.key` (the key file of
   your bond's `--sender`/owner account). The launcher locks it to your user;
3. `%LOCALAPPDATA%\WRFCoin\bond.conf` with exactly these three lines:

```
WRFCOIN_BOND_DEPLOYMENT_ID=<your bond id, 64 lowercase hex>
WRFCOIN_BOND_OWNER_ADDRESS=<the bond owner, 0x + 40 lowercase hex>
WRFCOIN_CLAIM_MAILBOX_URL=https://wrfcoin.com/api/claim-mailbox/claims
```

The claim mailbox is not open yet; this section works once it is.

Then switch the timer on (PowerShell):

```powershell
powershell -NoProfile -ExecutionPolicy Bypass -File "$env:LOCALAPPDATA\Programs\WRFCoin Node\wrfcoin-node.ps1" -Action ReceiptTimer
```

It checks bond.conf and owner.key first and refuses with a message if anything is
missing or wrong. It then adds a Scheduled Task, **\WRFCoin\WRFCoin receipt**,
for your user only. Each run:

- reads this epoch's claim for your bond from the claim mailbox (another bonded
  node fetched from yours and left it there; nothing is sent to the mailbox);
- checks it, signs it **once** with owner.key and keeps the signed packet in
  `%LOCALAPPDATA%\WRFCoin\receipts\`;
- posts it to your own node, and on later runs posts the **same** packet again
  until it is included;
- stops 60 blocks before the epoch closes. A missed epoch costs only that epoch's
  pay: no penalty, and the bond is untouched.

Each run writes one line to `logs\receipt.log`: `exit=0 (done)` when there was
nothing to do or the receipt is included, `exit=2 (posted, retry later)` while it
waits for a block. `LOW_OWNER_BALANCE` means the owner account holds under
0.05 WRF; each receipt costs a 0.01 WRF fee, so top it up.

The task runs only while you are signed in and the PC is awake. Remove it with
`-Action StopReceiptTimer` (uninstalling also removes it).

## Address record: letting other nodes find yours (testnet)

The chain names each bond's server key but not where that node is. A bonded
node therefore publishes a signed **address record** once per epoch: "this
server key is at this address", signed with `server.key` and the node's peer
key. The launcher can do this for you every hour while you are signed in, with
no window and no admin rights. It is off until you switch it on.

You need:

1. bonded mode working ([Bonded mode](#bonded-mode-testnet)), with
   `WRFCOIN_P2P_EXTERNAL_ADDR=/ip4/<your public address>/tcp/<port>` in
   reachable.conf (a `/dns4/` name is not accepted in the record);
2. `%LOCALAPPDATA%\WRFCoin\address.conf` with exactly these two lines:

```
WRFCOIN_BOND_DEPLOYMENT_ID=<your bond id, 64 lowercase hex>
WRFCOIN_ADDRESS_MAILBOX_URL=https://wrfcoin.com/api/node-addresses
```

The address mailbox is not open yet. Until it is, each run just notes
`mailbox not open yet, retry later` once and tries again the next hour; that
is normal, not an error.

Then switch the timer on (PowerShell):

```powershell
powershell -NoProfile -ExecutionPolicy Bypass -File "$env:LOCALAPPDATA\Programs\WRFCoin Node\wrfcoin-node.ps1" -Action AddressTimer
```

It checks bonded mode and address.conf first and refuses with a message if
anything is missing or wrong. It then adds a Scheduled Task,
**\WRFCoin\WRFCoin address**, for your user only. Each run:

- reads the address your node announces (`/network/peer_id`); if the node is
  not running it waits for the next run;
- runs `wrfcoin.exe node address publish`, which checks the bond is registered
  with this server key, signs the record **once** per epoch (kept in
  `%LOCALAPPDATA%\WRFCoin\addresses\`) and posts it; later runs in the same
  epoch post the same record again.

`logs\address.log` gets one line when the outcome changes (a repeat of the same
outcome is not written again): `exit=0 (done)` once the mailbox stored the
record, `exit=2 (retry later)` while it is busy. The log never holds your
address.

Remove the task with `-Action StopAddressTimer` (uninstalling also removes it).

## The operator CLI (wrfcoin.exe)

The installer also puts `wrfcoin.exe`, the WRFCoin operator command line, in
`%LOCALAPPDATA%\Programs\WRFCoin Node`. You need it only to bond (faucet grant
request, bond signatures, receipts); the node runs without it. It refuses any key
or token file that another Windows account can read: the file's owner and every
allow entry must be you, SYSTEM or Administrators (on Linux the same commands
require mode 0600). Files in `%LOCALAPPDATA%\WRFCoin` pass; for a key you keep
elsewhere, restrict it with `icacls <file> /inheritance:r /grant:r "%USERNAME%:F"`.

For example, the faucet bond-grant request, signed with the server key and the
node's peer identity:

```powershell
$cli = "$env:LOCALAPPDATA\Programs\WRFCoin Node\wrfcoin.exe"
& $cli --output json node bond grant-request --owner-address 0x<your owner address> `
  --api-url http://127.0.0.1:8556 `
  --key-file "$env:LOCALAPPDATA\WRFCoin\server.key" `
  --p2p-key-file "$env:LOCALAPPDATA\WRFCoin\data\peer_identity.key" `
  --out "$env:USERPROFILE\Desktop\grant-request.json"
```

A server key file is accepted for the grant request only when the node reports
network `testnet`.

## YubiKey (PKCS#11) signing

`launch_api.exe` and `wrfcoin.exe` can sign with a key that lives on a YubiKey,
the same way the Linux producers do. Today that is for **reading the key and
the CLI's signing commands** (`ceremony`, the bond signer). The node the app
starts is sync-only: it never loads the module or asks the YubiKey for anything
(it only refuses to start when `WRFCOIN_HSM_MODULE_PATH` is set together with a
`server.key`). If you made a `server.key`, that software key still signs
the snapshots and bonded tickets the node serves, exactly as before. Producing
blocks from a Windows PC needs a later release.

You need:

- A **YubiKey 5 with firmware 5.7 or later** (the first with Ed25519 in PIV).
- **YubiKey Manager** (`ykman`) and **Yubico PIV Tool 2.6.1 or later** for
  Windows (64-bit), from Yubico's download pages. The PIV Tool installs
  `libykcs11.dll`, Yubico's PKCS#11 module, together with the DLLs it needs, in
  `C:\Program Files\Yubico\Yubico PIV Tool\bin`.

### Step 1: find the right YubiKey and check slot 9c

```powershell
ykman list                                # one line per YubiKey: model, firmware, serial
ykman --device <serial> info              # firmware must be 5.7 or later
ykman --device <serial> piv info          # PIV status, including any certificate in each slot
ykman --device <serial> piv keys info 9c  # what key slot 9c holds, if any
```

Use `--device <serial>` on every command so they all go to the YubiKey you
mean, even with two plugged in. These commands only read.

- **Slot 9c already holds a key** (`piv keys info 9c` shows an algorithm, or
  `piv info` lists a certificate for slot 9c): **do not generate.** If it is an
  Ed25519 key you want to use, go straight to step 3. If it is anything else,
  stop and ask before touching that YubiKey.
- **Slot 9c is empty** (`piv keys info 9c` reports no key, and `piv info` lists
  no certificate for slot 9c): go to step 2.

### Step 2: make the key (only on an empty slot 9c)

> **Warning:** generating a key in a slot that already holds one **replaces it
> for good**. The old private key cannot be recovered, and anything registered
> to it (a producer seat, a bond) is lost with it. Check step 1 first, every
> time.

```powershell
ykman --device <serial> piv keys generate --algorithm ED25519 9c pub.pem
ykman --device <serial> piv certificates generate --subject "CN=wrfcoin" 9c pub.pem
```

The private key is made on the YubiKey and never leaves it. See
[docs/hsm/yubikey.md](../hsm/yubikey.md) for the PIN and management key.

### Step 3: point the CLI at the module and read the public key

On Windows the module path must be the **full path** to the DLL; a relative
path is refused. The DLLs the module needs are loaded only from the module's
own folder and from System32, never from `PATH` or the current folder, so
nothing has to be added to `PATH`. Set it in the PowerShell window you use, not
as a permanent Windows setting: a node started with `WRFCOIN_HSM_MODULE_PATH`
and a `server.key` refuses to start (two signers for one role).

```powershell
$env:WRFCOIN_HSM_MODULE_PATH = 'C:\Program Files\Yubico\Yubico PIV Tool\bin\libykcs11.dll'
```

To see the public keys on the YubiKey (read-only: no PIN asked, nothing
signed or changed):

```powershell
$cli = "$env:LOCALAPPDATA\Programs\WRFCoin Node\wrfcoin.exe"
Set-Content "$env:TEMP\custody.json" '{"version":1,"entries":[]}' -Encoding ascii
& $cli --output json ceremony custody --check --manifest "$env:TEMP\custody.json"
```

`observed` lists every Ed25519 key on the token: its serial, label (slot 9c is
`Public key for Digital Signature`), `cka_id` and the 64-hex `public_key`. That
hex is what a producer or bond registration asks for.

Which module each command uses:

- `ceremony custody --check` (read-only listing): `--module <full path>` if you
  give it, else `WRFCOIN_HSM_MODULE_PATH`, else Yubico's default
  `C:\Program Files\Yubico\Yubico PIV Tool\bin\libykcs11.dll`.
- Everything that signs (`ceremony sign`, the bond signer, and on Linux the
  node): only `WRFCOIN_HSM_MODULE_PATH`. With it unset they use no token, only
  their key-file options, as on Linux.
  The CLI's signing commands (`ceremony sign`, the bond signer) ask for the PIN
  at a hidden prompt and refuse to run if a PIN is in the environment. (A Linux
  producer node is different: it reads its PIN from the environment variable
  that `WRFCOIN_HSM_PIN_ENV` names.) Token and key labels are set the Linux way:
  `WRFCOIN_HSM_TOKEN_LABEL` (e.g. `YubiKey PIV #12345678`) and the role's key
  label variables, see [hsm-migration.md](hsm-migration.md).

If the module path is wrong you get `PKCS#11 module not found: <path> is not a
file`. A relative path gives `... is not absolute`. If the file is there but will
not load, you get `failed to load PKCS#11 module at <path>`; check that the
module's DLLs are still next to it (reinstall the Yubico PIV Tool).

## Keeping a laptop in sync

Windows can turn off the display while the node keeps running. Windows sleep and
hibernation pause the node and attester. The installer leaves your power plan alone.

If the laptop supports operating with the lid closed, open **Control Panel →
Power Options → Choose what closing the lid does**. Select **Do nothing** for
**Plugged in** and keep **Sleep** for battery use. In **Settings → System →
Power & battery**, set a short display timeout and choose **Never** for automatic
sleep on AC power if you want continuous operation. Check for a separate
hibernate timer. Save work and put the device to sleep before carrying it.
See Microsoft's [lid actions](https://learn.microsoft.com/en-us/windows-hardware/customize/power-settings/power-button-and-lid-settings-lid-switch-close-action)
and [screen and sleep settings](https://support.microsoft.com/en-gb/windows/experience/power-battery/power-settings-in-windows-11).

After waking or reconnecting, open **WRFCoin Node Status**. The current target
comes from peers and can move during catch-up. A zero peer count means there
is no active source. The next seed retry is an estimate. The download rate
and estimated time to the current target use recent observations in this tab.
A long gap between samples clears the old rate. A transfer failure count is
cumulative since startup. Check for new progress before intervening.

[Reconnecting on a narrow screen](preview12-mobile.png) · [Downloading on a wide screen](preview12-desktop.png)
(both examples use simulated data).

Check the applied height before and after a few block intervals. If it stays
flat, inspect `/node/sync/status` and `/network/stats` locally. A validation
halt requires investigation. Preserve the node data and avoid repeated restarts.
A running attester can still be waiting for sync. The attester card reports
polling and inclusion in the local block window separately. To verify recovery,
compare the same block hash with a synced node and check for a new attestation
in a block produced after the catch-up.

## If the node crashes or gets stuck

**Stuck** means the node is connected and behind its last known target but has
not added a block for at least ten minutes. The status page shows how long it has
waited, even if the peer that reported the higher block has left. During a large
download, the network task can wait while the node applies blocks. Each new
block resets the missing-status timer. Time spent applying a block pauses it.
If the network task stays silent for three minutes at the same readable height,
the page hides stale peer counts and asks you to stop the node and start it again.

Only time with a peer recently reporting a higher block counts toward an automatic
restart. After 30 such minutes the node restarts its own download: it forgets what it had asked
for, reconnects, and asks again from its last block. The program keeps running. A
slow PC adds a block every 8 to 12 seconds, so slow is not stuck, and time asleep
or without a connection does not count. The decisions are in `logs\node.log`, marked `[sync-recovery]`.

A request counts as a download restart only after the downloader confirms it.
After three refused requests at one height or two minutes without an answer,
the page asks you to stop the node and start it again. An unanswered request
is never duplicated. If the process ends before confirmation, the outcome
is unknown. Automatic download restarts then wait up to 24 hours from the
request or until you start the node yourself.

**Crashed:** if you switch on **crash recovery**, a background check starts the node
again. You choose it with a checkbox during setup, or later with Start menu →
**Crash Recovery On** and **Crash Recovery Off**. Running setup again shows the
choice as it is now. While it is on there is one
Windows task, **WRFCoin Background Check** (in Task Scheduler, under `WRFCoin`), that
runs every 5 minutes while you are signed in, without administrator rights. The
attester's auto-start uses the same task. The status page says whether it is on,
what it does and when it last ran. Crash Recovery Off waits for any start already
under way to finish. To stop a node that started during that wait, use Stop.
Its decisions are in `logs\recovery.log`.

Neither acts on a node you stopped, nor on one that stopped or refuses blocks for a
reason of its own: a block that fails its checks, a state that differs from its
peers, a required update, a refused start or a disk error. A restart cures none of
those. After Windows restarts or you sign out, the node starts again only if you
chose **Start the WRFCoin node when I sign in**.

Each is tried at most 3 times in 24 hours, waiting longer each time (30 minutes,
then 2 hours). After that it stops until you start the node yourself. Your chain
data, keys and settings are never touched.

## Which version am I running? Updating

The status page shows the version under **Node version**, for example
`v0.12.0 (68f6d291)`: the version number, then the commit the installer was built
from. The same pair is in the installer's file name
(`wrfcoin-node-0.12.0-g68f6d291-windows-x86_64-setup.exe`) and in Settings → Apps →
**WRFCoin Node**. Each Windows preview raises the version: preview N is 0.N.0. What
is new in each one is in its notes on the
[releases page](https://github.com/wrfcoin/core4/releases).

**Check for updates** under the version opens wrfcoin.com/downloads, which lists the
newest installer with its version and SHA-256. The status page itself never
contacts anything but this node, so it does not know about every new release. It
does know what the chain itself has scheduled, and says so in a box at the top:

- **Update needed before block N** (amber): the network turns on new rules at
  block N that this version does not have. The node stops syncing at that block,
  so update before then. The box says roughly how long is left.
- **Update needed: this node can no longer follow the chain** (red): that block
  has passed and the node has stopped following the chain. Update to carry on.
- **A node release is announced** (blue): a signed upgrade notice names a
  different release. This version can still follow the chain; updating is optional.
- **Network change scheduled at block N** (blue): a scheduled change this version
  already has. Nothing to do.

To update: download the new installer, [check the download](#check-the-download),
and run it.
It stops a running node cleanly first, replaces only the program files, and keeps
your chain data, keys and settings in `%LOCALAPPDATA%\WRFCoin`. Then start the node
from the Start menu; it continues from where it stopped.

## Uninstall

Start menu → **Uninstall WRFCoin Node**, or Settings → Apps → **WRFCoin Node** →
Uninstall. The uninstaller stops a running node cleanly first, then asks whether to delete the chain
data and identity key too; answer **No** to keep them, so a reinstall resumes
where it stopped. To remove them later, delete `%LOCALAPPDATA%\WRFCoin`.

## Troubleshooting

- **Nothing happens, or a window flashes and nothing opens:** look in
  `%LOCALAPPDATA%\WRFCoin\logs\launcher.log`. The shortcuts run the launcher with
  `-ExecutionPolicy Bypass`, which a company Group Policy can override; ask your
  administrator, or use a personal PC.
- **"The node stopped during startup":** the message shows the end of
  `node.log`. "Address in use" means another node (or another program on port
  8556 or 9000) is already running; see [Two nodes on one PC](#two-nodes-on-one-pc).
- **Height stays at 0:** check the internet connection; the seed is
  `seed.wrfcoin.com` port 9000 (outbound TCP).

## Oracle attester (testnet only)

An oracle attester checks new weather readings against physical ranges and a
reference station and signs its votes. The installer ships `oracle_attester.exe`
next to the node. It does nothing until its identity is registered on chain
(an oracle-set change signed by the oracle governance key); until then its
votes are refused.

1. Start menu → **WRFCoin Node** → **Create Attester Key**. This writes
   `%LOCALAPPDATA%\WRFCoin\oracle.key` (a random ed25519 seed, readable only by
   your account, never shown and never replaced) and `oracle.token` (the node's
   Oracle-role API token). It shows only the **public key** (the oracle id) and
   writes it to `oracle-public.txt` in the same folder and to
   `wrfcoin-oracle-public.txt` on your Desktop. The CLI prints the same key:
   `wrfcoin.exe oracle public-key --key-file "%LOCALAPPDATA%\WRFCoin\oracle.key"`.
2. Restart the node (**Stop WRFCoin Node**, then **WRFCoin Node**) so it accepts
   the attester token.
3. **Start WRFCoin Attester** / **Stop WRFCoin Attester**. Output goes to
   `logs\attester.log`; its first lines show
   `TESTNET software oracle key active` and `oracle id <public key>`.
   **Stop WRFCoin Node** stops the attester too.

The attester's settings come from `attester-888.conf` next to the node (the
public keys of the other signing roles: the attester refuses to run if its key
is one of them, and your own `server.key`, if any, is added automatically; the
reference station; poll and freshness windows), with your own
`%LOCALAPPDATA%\WRFCoin\attester.conf` on top. Upgrades replace the first and
never touch the second. The reference mode is a setting you must choose, so the
attester does not start until `attester.conf` has it, for example:

```
WRFCOIN_ATTESTER_REFERENCE_MODE=fixed
```

(`shadow` and `per_station` also need `WRFCOIN_ATTESTER_MAX_REFERENCE_KM=<km>`.)
Only the reference and timing settings may be set there; the refused keys, the
node address and the token always come from the package.

Rules the attester enforces (it refuses to start otherwise): testnet only
(`WRFCOIN_NETWORK_ID=testnet`, a non-mainnet chain id), only your account can
read the key file, and not together with an HSM. Back up `oracle.key` somewhere
only you can read: a new key means a new oracle registration.

### Auto-start after seating

Start menu → **Attester Auto-Start On** switches this on (it is off until you do; an
attester that already had it in Preview 12 keeps it). It uses the one task
[**WRFCoin Background Check**](#if-the-node-crashes-or-gets-stuck). Every 5 minutes it checks, on your own node,
whether your oracle id is in the chain's oracle set. It starts the attester only
once your seat is at least 3 blocks deep: the tip must be 3 blocks past the
first height the check saw you seated (kept in `attester-seat.json`). Until
then it waits. If your id leaves the set, the count starts again; it never stops
an attester you started yourself. One line per change goes to
`logs\attester-auto.log`.

- To turn it off: Start menu → **Attester Auto-Start Off**. The task goes too,
  unless crash recovery uses it. A running attester keeps running until you stop it.
- To turn it back on: **Attester Auto-Start On**
  (`-Action AttesterTimer`).
- Uninstalling removes the task.

You still choose the reference mode in `attester.conf` (above). Until you do,
the auto-start check logs which setting is missing and does not start.

## Not done yet

- **Update notice.** The node does not yet tell you when a newer version exists;
  use **Check for updates**. A later version can learn the newest version from
  the seed over P2P.
- **Code signing.** The installer and `launch_api.exe` are unsigned (see
  [If Windows warns you](#if-windows-warns-you)).
- **Windows Service / tray icon.** The node runs in the background only while you
  are signed in, and there is no tray icon. A service would run it without a window and before sign-in; it needs
  a service host (the node binary does not speak the Service Control Manager
  protocol yet: either native support via the `windows-service` crate, or a
  wrapper), a dedicated low-privilege account and a data folder ACL'd to that
  account instead of the user, an installer that runs elevated (per-machine), and
  the graceful-stop path wired to the service stop request.

## For maintainers: how the package is built

`packaging/windows/` holds everything; `.github/workflows/windows-node-build.yml`
builds `launch_api.exe` (`--features full-mining,p2p,hsm`) and `wrfcoin.exe` (the
`wrfcoin_cli` crate, `--features hsm`; both checked to carry the PKCS#11 signer, and
the installed CLI checked to name the missing Yubico module), runs the PKCS#11 signer
unit tests on Windows (`hsm-signer` job), packages them with Inno
Setup 6, installs it silently on the runner, starts it through its Start-menu
shortcut (checking it has no visible window), checks `/network/info` reports
chain 888 with the pinned genesis hash and that `/dashboard` carries the Stop
button, stops it through the "Stop" shortcut (checking `node.log` shows a graceful
shutdown), starts it again and stops it through the dashboard's route
`POST /node/shutdown` (refused without the operator token and with a wrong one,
accepted with the installed token, then the same graceful shutdown in `node.log`),
creates a testnet server key (`-Action ServerKey`), starts with it and checks the
node logs it, checks that `wrfcoin.exe` derives the same public key from it, checks that
`launch_api.exe` and `wrfcoin.exe` both refuse a copy of the key that
`BUILTIN\Users` can read, starts it with a `reachable.conf` (checks the `0.0.0.0:9000` listener, the
announced address on `/network/peer_id` and the dashboard's "Reachable at"),
starts it in bonded mode (checks `node.log` and the `bonded` status on
`/network/peer_id`, server key equal to the CLI's), checks that a bonded
`reachable.conf` without a service id and one with any other key stop the start, starts it on
`WRFCOIN_API_PORT=8566` / `WRFCOIN_P2P_PORT=9010` (checks the API answers there and not on 8556, the
9010 listener, and that the Status entry and an attester auto-start pass follow the port), checks that
clashing or malformed ports and a stand-in program already answering on 8556 stop the start, uninstalls it, and uploads `wrfcoin-node-windows-x86_64-setup` (installer +
`SHA256SUMS`).

The node is configured only by environment variables. `chain-888.conf` is the
exact set, one `KEY=VALUE` per line with no comments or quotes, generated from the
infra repository and committed:

```sh
python3 packaging/windows/gen_chain888_config.py --infra ../infra          # write
python3 packaging/windows/gen_chain888_config.py --infra ../infra --check  # verify
```

It reads infra `testnet/cut-pins.env` (chain identity and genesis pins, parsed the
same way as infra `testnet/scripts/chain-identity.py`, so inline `# comments`
after quoted JSON are handled) and the `wrfcoin-node` service of
`testnet/docker-compose.testnet.yml` (oracle-governance allowlist, producer-auth
flag), and refuses any missing, placeholder or malformed pin. Regenerate and
commit it whenever the cut pins change. The launcher `wrfcoin-node.ps1` adds the
two per-user values, `WRFCOIN_DATA_DIR` and `WRFCOIN_OPERATOR_TOKEN`, and the
optional `reachable.conf` overrides, limited to `WRFCOIN_P2P_HOST`,
`WRFCOIN_P2P_EXTERNAL_ADDR` and the bonded-mode pair
`WRFCOIN_P2P_SERVE_BONDED_SNAPSHOTS`/`WRFCOIN_SERVICE_ID` (checked together by
`Resolve-NodeMode`; `packaging/windows/test_launcher_bonded.py` runs the
launcher's own parser against good and bad files wherever PowerShell exists).
