# Bonded node service operator CLI (S6a, default OFF)

Refs #2848 #2849 #3527. This binary refuses live scheduling until #3527 and
both S6 slices are complete and merged. These commands prepare public packets
and inspect canonical state; they do not activate the feature or establish GO.

Keep owner and payout spend signers off node hosts. Each deployment shares one
250 tWRF funded bond for serving and consuming. Governance, owner, payout,
server and consumer approvals sign the exact authorization, with chain and
network binding. Use dedicated server and consumer keys. No dry-run fetch
counts as installed service.

## Offline authorization

Start with a public `NodeBondLifecycle` transaction packet. Its sender and nonce
must match the authorization; supply real transaction inputs, a funded fee,
the owner-approved genesis, deployment, bindings and effective epoch. Never
place private keys in the packet. Deposit locks existing balance; exit and
withdrawal require separate owner-authorized packets and nonces.

Run `wrfcoin node bond sign --transaction-file packet.json --role owner
--chain-id 777 --network-id testnet --out owner-signed.json` on the owner machine.
Each required signer takes the resulting public packet and writes a new packet
using `--role server`, `consumer`, `governance` or `payout`. All five signatures
are needed for registration/update. Only the owner signs exit/withdrawal.
The signer is resolved through the production BlockSigner loader, and must
match the role's public key in the packet. Wrong-key or online exit signing is
refused before signing. Output files must be new; existing files are preserved.

From `bond_admission_key`'s activation, the co-signer on a Deposit or Update may
be a bond admission key instead of a governance key. Assemble with
`wrfcoin node bond deposit --governance-key <admission public key>
--admission-cosign` and sign with `--role admission`. Both refuse a key this
binary does not pin for the packet's genesis, so no packet can be built before a
key is pinned. An admission key can only co-sign these two actions.

For the testnet admission service (infra `testnet/services/bond-admission`):

- `wrfcoin node bond admission-request --transaction-file <server+consumer
  signed packet> --multiaddr /ip4/<public ip>/tcp/<port>/p2p/<own peer id>
  --chain-id … --network-id …` signs the packet's authorization hash and the
  address with the node's peer identity key. The service checks it.
- `wrfcoin node bond admit --transaction-file … --chain-id … --network-id …`
  checks the packet only: Deposit or Update, a pinned admission co-signer, no
  co-sign yet, valid server and consumer signatures. It prints a public summary.
  Add `--key-file <owner-only 64-hex seed file> --out <new file>` to co-sign.
  A software admission key file is accepted on `testnet` only.
- `wrfcoin node bond probe --addr /ip4/…/tcp/…/p2p/<peer id>` dials the node
  and asks the keyless bonded-fetch `Info`. It sends no key or token.

Configure the dedicated signer using `WRFCOIN_NODE_BOND_SIGNER_KEY_FILE` in a
debug build, or build with `--features hsm` and configure
`WRFCOIN_HSM_NODE_BOND_KEY_LABEL` plus the public-key label. There is no shared
HSM-key fallback. HSM PIN input uses the hidden terminal prompt; credential
variables carrying PIN values are refused. Do not pass keys or PINs in argv.

## Deposit timing

`wrfcoin node bond deposit` takes epoch timing from the node it talks to, because
a node's epoch length comes from its chain's genesis and the CLI does not read
genesis. It writes `effective_epoch` as the node's reported epoch + 1. The dry run
prints `effective_epoch`, `node_epoch`, `node_epoch_blocks`, `epoch_close_height`
and `blocks_left_in_epoch`, so compare them before collecting approvals.

All five approvals and the submission must land before `epoch_close_height`. In
the next epoch, approvals no longer match: reassemble and reapprove. The CLI
refuses rather than guesses when the reported epoch fits no known epoch length
(512 or 1,024 blocks), and when the tip is within 3 blocks of the epoch's end.

## Authenticated submission and inspection

After owner-authorized activation, use the normal CLI API credential configuration:

- `wrfcoin node bond register-bond --transaction-file fully-signed.json`
- `wrfcoin node bond inspect --deployment-id <32-byte-hex>`
- `wrfcoin node bond epoch --epoch <integer>`
- `wrfcoin node bond exit --transaction-file owner-exit.json`
- `wrfcoin node bond withdraw --transaction-file owner-withdrawal.json`
- `wrfcoin snapshot submit-receipt --transaction-file owner-receipt-batch.json`
- `wrfcoin node bond receipt --receipt-id <claim-hash-hex>`

Reader authorization is required for reads; Operator authorization is required
for submits. Bond submit authenticates the lifecycle approval and runs ordinary
bounded mempool admission at the locally observed canonical height. Admission
returns `included:false`: it is not a funded registration, withdrawal or payment.
Consensus executes state, bond funding, nonce, fee and liability checks when a
block carries the transaction. Retain the signed public packet for retry; inspect
canonical state before retrying an uncertain response.

An unavailable consensus section returns an unavailable error. Missing
registration, epoch or retained receipt is UNKNOWN, with null values rather
than a fabricated zero. Receipt inclusion comes from accepted consensus claims,
not the process-local service ledger or HTTP acknowledgement. Pruned receipts
may be UNKNOWN; retain inclusion evidence through the required horizon.

For actual service use `wrfcoin snapshot fetch --bonded --receipt-archive <dir>`
with trusted registered server signers and an isolated fresh receiver API.
That path verifies, installs, archives and obtains dedicated receiver signing.
Never target a producer or live standby database. S6b supplies receiver scheduling,
registered ON parity evidence, and outage/restart/reorg procedures; automation
and deployment are outside this S6a CLI change.

### Fetching over P2P (one forwarded port)

A bonded server that forwards only its P2P port (TCP 9000) can serve the same
fetch over libp2p. On the server, set `WRFCOIN_P2P_SERVE_BONDED_SNAPSHOTS=1`
(off by default) and `WRFCOIN_SERVICE_ID` to the bond's service alias; its HTTP
API can stay on `127.0.0.1`. On the consumer, give `--from` the server's P2P
address ending in its peer id:

```
wrfcoin snapshot fetch --bonded --auth-stdin --receipt-archive <dir> \
  --from /dns4/<host>/tcp/9000/p2p/<server peer id> --to http://127.0.0.1:<receiver port> \
  --trusted-signers <server key>
```

`--auth-stdin` then needs only `receiver_operator`. The receiver signs a
fetch-only authorization with its registered consumer key
(`POST /network/snapshot-sync/p2p-fetch-auth`, Operator); the server answers
only consumer keys in its current frozen bond roster, sent from the libp2p peer
the authorization names. The protocol (`/wrfcoin/bonded-snapshot-fetch/1.0.0`,
`p2p/src/bonded_fetch.rs`) carries the payload, export pages from one pinned
cut, the ticket and the receipt hand-back, and nothing else. An entry larger
than a page travels in slices when both the node and the CLI support them. If
either is older, an entry travels whole up to one 32 MiB frame, and the node
answers `SNAPSHOT_ENTRY_TOO_LARGE` above that. Receipts, tickets and
claims are the HTTP ones, byte for byte. HTTP serving is unchanged.
