# Validator recovery and safe catch-up

**Keep signing disabled during recovery.** A readable backup proves neither a canonical chain nor the last action a validator authorized. The previous generic disaster-recovery plan is retired. Its example services, commands and recovery times are not an operational procedure.

For service dependencies, release identity, monitoring and the explicit Mainnet hold, see the [infrastructure recovery runbook](https://github.com/wrfcoin/infra/blob/main/docs/MAINNET_V1_DR_RUNBOOK.md). Testnet commands and rollback images cannot authorize Mainnet recovery.

## Before restoring anything

1. Identify the network, chain, block-one hash, release, role, epoch and last independently verified finalized block and state root. Record the last authorized vote and proposal heights and digests separately.
2. Fence the original producer and account for every copy and automatic restart path. If exclusive custody or the last safe signing position is uncertain, stop. Keep the original storage intact for independent comparison. Never attempt simultaneous recovery with the same identity.
3. Keep the operator's latest high-water evidence apart from all restorable data. Verify the retained backup digest and storage version. Restore only to isolated, non-producing storage. Never overwrite running storage. Do not copy signing material or enable a heartbeat in a recovery environment.
4. For observation and catch-up use an explicitly non-producing deployment with `WRFCOIN_SYNC_ONLY=1`, compatible topology and genesis cutting disabled. Remove access to signing devices and credentials. Check the rendered configuration and actual process role. A software switch alone cannot protect against another running copy.

## What the local guard protects

The native store reserves a vote before the runtime requests a signature. For `wrfcoin.redb` the separate record is the sibling `bft_high_water.json`. Other database names use a filename-specific suffix. The node syncs a temporary file, renames it and on Unix syncs the parent directory before committing the database vote. A crash between those operations may leave the file ahead. Treat it as a reservation even if a signature was never emitted.

A single-file redb backup excludes this record. **A full-volume rollback can roll back both copies.** The file checksum detects accidental damage. It cannot authenticate a backup, prevent host tampering or discover a second signer. Keep the latest record independently protected. Never edit, remove or replace it with an older copy to clear a refusal. Each publication uses a fresh staging name. A failed attempt can leave a partial file. Preserve it for investigation. The voter can retry without replacing that file. Only the published record is authoritative.

- **Legacy enrollment checkpoint.** Before upgrading a previously active producer, independently reconcile its intact latest database with the retained vote and proposal heights and hashes. Keep all signing access fenced. A legacy database alone cannot reveal whether it already came from a stale backup. If the latest evidence is unavailable or inconsistent, remain explicitly sync-only and stop recovery.
- During a reviewed in-place upgrade, producer startup holds the database writer lock, durably publishes the higher vote reservation and records enrollment before producer eligibility. No new vote is needed. Retain the verified record separately before any subsequent restore. Explicit sync-only startup does not enroll a producer. Never use an old backup or an empty replacement as the source for first enrollment.
- An enrolled database with a missing record, malformed data or contradictory same-height hashes refuses producer startup. An explicitly sync-only node can follow a database-only restore without the external record. It cannot vote or load a producer signer. A downgraded producer, or a sync-only store with present or unreadable vote or proposal history, also skips local snapshot signer lookup. This does not repair or replace missing evidence.
- An ordinary Testnet joiner with no validator history can still opt into the [software snapshot server](../operator/windows-node.md) for snapshots and bonded tickets. A completely empty replacement can look like such a joiner. Keep all credentials, including software server configuration, away from recovery environments. Preserve both records and investigate. An ordinary restart with matching reservations retains the same-block retry behavior.
- If the file leads the database, a configured producer remains non-producing through the recorded height. Its readiness result reports `bft_recovery_fenced`. Catch-up does not turn signing on in that process. A later supervised restart requires the tip to be beyond that height with matching archived history. Missing or conflicting history keeps the fence closed.

## Before considering re-entry

Compare the original and recovered chain at the same height using an independent reader. Verify the prior vote, proposal and finalized commitments and account for every later operation. The BFT sidecar does not externalize proposal reservations or make an empty replacement host safe. An old archive, a different database path, an unavailable latest record or an unresolved disagreement requires an independent recovery decision. Do not infer safety from an advancing tip or matching balances.

Only after separate approval and a controlled restart should an operator verify actual participation, advancing raw BFT finality, identical finalized hashes and state roots, service health and alert clearance. Retain recovery evidence and the untouched originals until the incident is closed.
