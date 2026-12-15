//! Checkpoint format migrations: format N → N+1 on boot, in place, no volume
//! wipe (#3091, root cause #2727).
//!
//! # Contract
//!
//! A checkpoint written by an OLDER binary carries a lower
//! [`CHECKPOINT_FORMAT_VERSION`] in its envelope. Instead of refusing it
//! (`EXIT_CHECKPOINT_FORMAT_VERSION_MISMATCH`), the decode path in
//! `storage.rs` walks the registered migrations from the found version up to
//! the current one and decodes the result with the current layout. Refusal
//! stays for the two cases a migration cannot cover:
//!
//! - a checkpoint written by a NEWER binary (`found > supported`) — still
//!   `EXIT_CHECKPOINT_FORMAT_VERSION_MISMATCH`;
//! - an older version with no registered path — a *named*
//!   `EXIT_CHECKPOINT_MIGRATION_UNAVAILABLE`, never a decode attempt.
//!
//! # Frozen layouts
//!
//! bincode is positional: a migration can only decode version-N bytes with
//! the version-N `State` layout. Those layouts live under
//! [`super::legacy`] as **frozen copies** that are never edited again — each
//! future format adds `state_vN.rs` for the layout it replaces. The golden
//! fixtures in `native-chain/tests/fixtures/checkpoint_state_v{N}_golden.bin`
//! (written by the real version-N code at the time) are the tripwire: if a
//! nested type a frozen layout points at ever changes shape, the frozen
//! decode of that golden fails at test time and the change is loud.
//!
//! # Write-after-verify
//!
//! A migration only produces bytes. Nothing on disk changes until the node
//! has finished every boot assertion (WAL replay, the #2219 tip commitment,
//! the producer-authority backstop); only then does `launch_api` call
//! [`super::Storage::commit_migrated_checkpoints`]. A failed migration or a
//! failed boot therefore leaves the original bytes byte-identical, and an
//! image rollback still reads them.
//!
//! # WAL
//!
//! The WAL did not change layout between formats 3 and 4: entries are
//! `WAL_V2_MAGIC ++ bincode(WalEntryV2 { block_height, transition_json })`
//! and the transition is JSON, which tolerates variants and fields added
//! later. A v3-era WAL therefore replays on a v4 binary unchanged
//! (`wal_v3_era_entry_replays_on_the_current_decoder` pins it). There is no
//! `migrate_wal_entry`; when a format does change the WAL layout, add one
//! here beside the checkpoint migration for the same version pair.

use std::collections::BTreeMap;

use thiserror::Error;
use wrfcoin_shared_protocol::accounts::authorization::AccountAuthorizationDeclaration;
use wrfcoin_shared_protocol::accounts::paymaster::PaymasterAccount;
use wrfcoin_shared_protocol::accounts::recovery::AccountRecoveryState;
use wrfcoin_shared_protocol::accounts::session_keys::OwnerSessionKeys;
use wrfcoin_shared_protocol::blockchain::state::State;
use wrfcoin_shared_protocol::common::types::Address;
use wrfcoin_shared_protocol::governance::schedule_extension::AppliedExtension;
use wrfcoin_shared_protocol::oracle::attestation::ProducerSettlementRecord;

use super::legacy;
use super::{CHECKPOINT_ENVELOPE_MAGIC, CHECKPOINT_FORMAT_VERSION};

/// Why a checkpoint could not be migrated.
#[derive(Debug, Error, PartialEq, Eq)]
pub enum MigrationError {
    /// No chain of registered migrations leads from `from` to `to`.
    #[error(
        "no registered checkpoint migration path from format {from} to format {to} (#3091)"
    )]
    NoPath { from: u32, to: u32 },
    /// The bytes do not decode as a complete `State` of the version they
    /// claim — truncated, garbage, or mislabelled. This is corruption of the
    /// stored row, not a format gap.
    #[error("checkpoint body does not decode as a complete format-{version} State: {error}")]
    Decode { version: u32, error: String },
    /// The migrated bytes failed to decode as the target version — a bug in
    /// the migration itself, never the operator's data.
    #[error("migrated checkpoint does not decode as format {version}: {error}")]
    Encode { version: u32, error: String },
}

/// One format step. Implementations decode with the FROZEN `from_version`
/// layout and emit the body (envelope stripped) of `to_version`.
pub trait CheckpointMigration: Sync {
    /// The format this migration reads (N).
    fn from_version(&self) -> u32;
    /// The format this migration writes (N+1).
    fn to_version(&self) -> u32;
    /// Migrate one checkpoint BODY (bytes after the 12-byte envelope header)
    /// from `from_version` to `to_version`.
    fn migrate(&self, body: &[u8]) -> Result<Vec<u8>, MigrationError>;
}

/// Every registered migration, one per consecutive version pair.
pub static MIGRATIONS: &[&dyn CheckpointMigration] = &[
    &MigrationV3ToV4,
    &MigrationV4ToV5,
    &MigrationV5ToV6,
    &MigrationV6ToV7,
    &MigrationV7ToV8,
    &MigrationV8ToV9,
    &MigrationV9ToV10,
    &MigrationV10ToV11,
    &MigrationV11ToV12,
    &MigrationV12ToV13,
    &MigrationV13ToV14,
    &MigrationV14ToV15,
    &MigrationV15ToV16,
    &MigrationV16ToV17,
    &MigrationV17ToV18,
    &MigrationV18ToV19,
    &MigrationV19ToV20,
    &MigrationV20ToV21,
    &MigrationV21ToV22,
];

/// The registered migration that reads `version`, if any.
pub fn migration_from(version: u32) -> Option<&'static dyn CheckpointMigration> {
    MIGRATIONS
        .iter()
        .copied()
        .find(|m| m.from_version() == version)
}

/// Whether a complete chain of migrations exists from `found` up to
/// [`CHECKPOINT_FORMAT_VERSION`].
pub fn has_path(found: u32) -> bool {
    let mut version = found;
    while version < CHECKPOINT_FORMAT_VERSION {
        match migration_from(version) {
            Some(m) => version = m.to_version(),
            None => return false,
        }
    }
    version == CHECKPOINT_FORMAT_VERSION
}

/// Wrap a body in the envelope for `version`
/// (`CHECKPOINT_ENVELOPE_MAGIC ++ version (u32 LE) ++ body`).
pub fn envelope(version: u32, body: &[u8]) -> Vec<u8> {
    let mut bytes = Vec::with_capacity(CHECKPOINT_ENVELOPE_MAGIC.len() + 4 + body.len());
    bytes.extend_from_slice(&CHECKPOINT_ENVELOPE_MAGIC);
    bytes.extend_from_slice(&version.to_le_bytes());
    bytes.extend_from_slice(body);
    bytes
}

/// Walk `found` → … → [`CHECKPOINT_FORMAT_VERSION`] and return the migrated
/// checkpoint as a COMPLETE current-version envelope, ready for the ordinary
/// decode path. `found == CHECKPOINT_FORMAT_VERSION` is the identity;
/// `found > CHECKPOINT_FORMAT_VERSION` is `NoPath` (a newer binary's bytes
/// are never touched here — the caller refuses them by name).
pub fn migrate_to_current(found: u32, body: &[u8]) -> Result<Vec<u8>, MigrationError> {
    if found > CHECKPOINT_FORMAT_VERSION || !has_path(found) {
        return Err(MigrationError::NoPath {
            from: found,
            to: CHECKPOINT_FORMAT_VERSION,
        });
    }
    let mut version = found;
    let mut current = body.to_vec();
    while version < CHECKPOINT_FORMAT_VERSION {
        let migration = migration_from(version).ok_or(MigrationError::NoPath {
            from: found,
            to: CHECKPOINT_FORMAT_VERSION,
        })?;
        current = migration.migrate(&current)?;
        version = migration.to_version();
    }
    Ok(envelope(version, &current))
}

/// The checkpoint format the reader before `nft_mutation_v1` treated as
/// current. Older checkpoints are read exactly as that reader read them:
/// migrated to this format with its steps and its error targets, then
/// decoded the way it decoded its current format.
pub const PRE_NFT_CURRENT_FORMAT: u32 = 20;

/// Whether a complete chain of migrations exists from `found` up to
/// [`PRE_NFT_CURRENT_FORMAT`] (the format-20 reader's `has_path`).
pub fn has_path_to_format20(found: u32) -> bool {
    let mut version = found;
    while version < PRE_NFT_CURRENT_FORMAT {
        match migration_from(version) {
            Some(m) => version = m.to_version(),
            None => return false,
        }
    }
    version == PRE_NFT_CURRENT_FORMAT
}

/// How many leading bytes of `bytes` the frozen format-20 layout occupies,
/// read the way the format-20 reader read its current format: its own slice
/// decoder and options (fixint, trailing bytes allowed, limit = input
/// length) with NFT properties as the JSON value, so a refusal carries
/// exactly that reader's diagnostic. Only after acceptance does a second,
/// reader-based pass measure the consumed length.
pub(super) fn format20_layout_len(bytes: &[u8]) -> Result<usize, bincode::Error> {
    use bincode::Options;
    use wrfcoin_shared_protocol::blockchain::state::audit_details_codec::{
        with_nft_properties_as_value, with_positional_codec,
    };
    let options = || {
        bincode::DefaultOptions::new()
            .with_fixint_encoding()
            .allow_trailing_bytes()
            .with_limit(bytes.len() as u64)
    };
    let _: legacy::state_v20::State = with_positional_codec(|| {
        with_nft_properties_as_value(|| options().deserialize(bytes))
    })?;
    let mut cursor = std::io::Cursor::new(bytes);
    let _: legacy::state_v20::State = with_positional_codec(|| {
        with_nft_properties_as_value(|| options().deserialize_from(&mut cursor))
    })?;
    usize::try_from(cursor.position()).map_err(|e| Box::new(bincode::ErrorKind::Custom(e.to_string())))
}

/// The format-20 reader's `migrate_to_current`, unchanged: walk `found` → …
/// → 20 with the same steps and the same errors (naming format 20), and
/// return a complete format-20 envelope.
pub fn migrate_to_format20(found: u32, body: &[u8]) -> Result<Vec<u8>, MigrationError> {
    if found > PRE_NFT_CURRENT_FORMAT || !has_path_to_format20(found) {
        return Err(MigrationError::NoPath {
            from: found,
            to: PRE_NFT_CURRENT_FORMAT,
        });
    }
    let mut version = found;
    let mut current = body.to_vec();
    while version < PRE_NFT_CURRENT_FORMAT {
        let migration = migration_from(version).ok_or(MigrationError::NoPath {
            from: found,
            to: PRE_NFT_CURRENT_FORMAT,
        })?;
        current = migration.migrate(&current)?;
        version = migration.to_version();
    }
    Ok(envelope(version, &current))
}

/// Decode a body as exactly one value of `T`, with the size limit bound to
/// the input (#2881 defence in depth) and trailing bytes REJECTED — a
/// migration must know that the body ends where the frozen layout says it
/// ends, or an appended field would land at the wrong offset.
fn decode_exact<'de, T: serde::Deserialize<'de>>(body: &'de [u8]) -> Result<T, bincode::Error> {
    // Every body decoded here is in a format-20-or-older layout (a frozen
    // layout, a migration's output, or the encoder's truncated payload), so
    // NFT properties are read with the codec those writers used: the JSON
    // value itself, exactly as before `nft_mutation_v1`.
    decode_exact_with(body, false)
}

/// [`decode_exact`] for a body in a given layout: `nft_properties_as_text`
/// for formats 21 and later.
pub(super) fn decode_exact_with<'de, T: serde::Deserialize<'de>>(
    body: &'de [u8],
    nft_properties_as_text: bool,
) -> Result<T, bincode::Error> {
    use bincode::Options;
    use wrfcoin_shared_protocol::blockchain::state::audit_details_codec::{
        with_nft_properties_as_value, with_positional_codec,
    };
    // Every layout decoded here is a checkpoint layout, current or frozen:
    // audit details are JSON text inside it (see `audit_details_codec`).
    let decode = || {
        bincode::DefaultOptions::new()
            .with_fixint_encoding()
            .reject_trailing_bytes()
            .with_limit(body.len() as u64)
            .deserialize(body)
    };
    with_positional_codec(|| {
        if nft_properties_as_text { decode() } else { with_nft_properties_as_value(decode) }
    })
}

/// Format 3 → 4 (#3069 added Phase B producer settlement state).
///
/// The only layout difference is one field APPENDED to the end of `State`:
/// `last_producer_settlement: Option<ProducerSettlementRecord>`. Every other
/// serialized field — including the two private ones, `commit_reveal_state`
/// and `oracle_registry` — is byte-identical in position and type (verified
/// against `git show 3c7553a41:shared-protocol/src/blockchain/state.rs`,
/// the v3 layout, and the v4 golden fixture).
///
/// The migration therefore:
/// 1. decodes the body with the frozen [`legacy::state_v3::State`], trailing
///    bytes rejected, which PROVES the bytes are a complete v3 `State` and
///    that the append below lands exactly at its end;
/// 2. appends `bincode(None::<ProducerSettlementRecord>)` — the default for
///    the new field, a node that has never settled a producer;
/// 3. decodes the result with the frozen format-4 layout as a self-check.
///
/// Field-wise construction of the format-4 `State` is not possible from this
/// crate (the private fields have no public constructor), and for an
/// append-only change it would also be strictly weaker: bincode is
/// positional, so the prefix IS the migrated value.
pub struct MigrationV3ToV4;

impl CheckpointMigration for MigrationV3ToV4 {
    fn from_version(&self) -> u32 {
        3
    }

    fn to_version(&self) -> u32 {
        4
    }

    fn migrate(&self, body: &[u8]) -> Result<Vec<u8>, MigrationError> {
        let _frozen: legacy::state_v3::State =
            decode_exact(body).map_err(|e| MigrationError::Decode {
                version: 3,
                error: e.to_string(),
            })?;

        let appended = bincode::serialize(&None::<ProducerSettlementRecord>).map_err(|e| {
            MigrationError::Encode {
                version: 4,
                error: e.to_string(),
            }
        })?;
        let mut migrated = Vec::with_capacity(body.len() + appended.len());
        migrated.extend_from_slice(body);
        migrated.extend_from_slice(&appended);

        let _v4: legacy::state_v4::State =
            decode_exact(&migrated).map_err(|e| MigrationError::Encode {
                version: 4,
                error: e.to_string(),
            })?;
        Ok(migrated)
    }
}

/// Format 4 → 5 (#2172 appended durable account-recovery state).
///
/// The only layout difference is the trailing
/// `account_recovery: BTreeMap<Address, AccountRecoveryState>` field. A
/// format-4 checkpoint necessarily predates recovery activation, so its
/// deterministic migration value is the empty map. As with v3 → v4, frozen
/// decoding first proves the source body ends at the append boundary, then
/// current-layout decoding proves the emitted bytes are a valid format-5
/// state.
pub struct MigrationV4ToV5;

impl CheckpointMigration for MigrationV4ToV5 {
    fn from_version(&self) -> u32 {
        4
    }

    fn to_version(&self) -> u32 {
        5
    }

    fn migrate(&self, body: &[u8]) -> Result<Vec<u8>, MigrationError> {
        let _frozen: legacy::state_v4::State =
            decode_exact(body).map_err(|e| MigrationError::Decode {
                version: 4,
                error: e.to_string(),
            })?;

        let empty_recovery = BTreeMap::<Address, AccountRecoveryState>::new();
        let appended = bincode::serialize(&empty_recovery).map_err(|e| MigrationError::Encode {
            version: 5,
            error: e.to_string(),
        })?;
        let mut migrated = Vec::with_capacity(body.len() + appended.len());
        migrated.extend_from_slice(body);
        migrated.extend_from_slice(&appended);

        let current: legacy::state_v5::State =
            decode_exact(&migrated).map_err(|e| MigrationError::Encode {
            version: 5,
            error: e.to_string(),
        })?;
        debug_assert!(current.account_recovery.is_empty());
        Ok(migrated)
    }
}

/// Format 5 → 6 (#2170 appended durable session-key state).
///
/// The only layout difference is the trailing, owner-keyed
/// `session_keys` map. A format-5 checkpoint predates session-key activation,
/// so the deterministic migration value is empty. Frozen v5 decoding proves
/// the append boundary before current-layout decoding verifies the result.
pub struct MigrationV5ToV6;

impl CheckpointMigration for MigrationV5ToV6 {
    fn from_version(&self) -> u32 {
        5
    }

    fn to_version(&self) -> u32 {
        6
    }

    fn migrate(&self, body: &[u8]) -> Result<Vec<u8>, MigrationError> {
        let _frozen: legacy::state_v5::State =
            decode_exact(body).map_err(|e| MigrationError::Decode {
                version: 5,
                error: e.to_string(),
            })?;

        let empty_session_keys = BTreeMap::<Address, OwnerSessionKeys>::new();
        let appended =
            bincode::serialize(&empty_session_keys).map_err(|e| MigrationError::Encode {
                version: 6,
                error: e.to_string(),
            })?;
        let mut migrated = Vec::with_capacity(body.len() + appended.len());
        migrated.extend_from_slice(body);
        migrated.extend_from_slice(&appended);

        let current: legacy::state_v6::State = decode_exact(&migrated).map_err(|e| MigrationError::Encode {
            version: 6,
            error: e.to_string(),
        })?;
        debug_assert!(current.session_keys.is_empty());
        Ok(migrated)
    }
}

/// Format 6 -> 7 (#2168 appended durable authorization declarations).
pub struct MigrationV6ToV7;
impl CheckpointMigration for MigrationV6ToV7 {
    fn from_version(&self) -> u32 { 6 }
    fn to_version(&self) -> u32 { 7 }
    fn migrate(&self, body: &[u8]) -> Result<Vec<u8>, MigrationError> {
        let _frozen: legacy::state_v6::State = decode_exact(body).map_err(|e| MigrationError::Decode { version: 6, error: e.to_string() })?;
        let appended = bincode::serialize(&BTreeMap::<Address, AccountAuthorizationDeclaration>::new()).map_err(|e| MigrationError::Encode { version: 7, error: e.to_string() })?;
        let mut migrated = Vec::with_capacity(body.len() + appended.len());
        migrated.extend_from_slice(body); migrated.extend_from_slice(&appended);
        let current: legacy::state_v7::State = decode_exact(&migrated).map_err(|e| MigrationError::Encode { version: 7, error: e.to_string() })?;
        debug_assert!(current.authorization_declarations.is_empty());
        Ok(migrated)
    }
}

/// Format 7 -> 8 (#2171 appended durable paymaster accounts).
pub struct MigrationV7ToV8;

impl CheckpointMigration for MigrationV7ToV8 {
    fn from_version(&self) -> u32 {
        7
    }

    fn to_version(&self) -> u32 {
        8
    }

    fn migrate(&self, body: &[u8]) -> Result<Vec<u8>, MigrationError> {
        let _frozen: legacy::state_v7::State =
            decode_exact(body).map_err(|e| MigrationError::Decode {
                version: 7,
                error: e.to_string(),
            })?;
        let appended = bincode::serialize(&BTreeMap::<Address, PaymasterAccount>::new())
            .map_err(|e| MigrationError::Encode {
                version: 8,
                error: e.to_string(),
            })?;
        let mut migrated = Vec::with_capacity(body.len() + appended.len());
        migrated.extend_from_slice(body);
        migrated.extend_from_slice(&appended);
        let current: legacy::state_v8::State =
            decode_exact(&migrated).map_err(|e| MigrationError::Encode {
                version: 8,
                error: e.to_string(),
            })?;
        debug_assert!(current.paymasters.is_empty());
        Ok(migrated)
    }
}

/// Format 8 -> 9 (#3277 S2 appended the applied feature-schedule extension
/// list). Every format-8 volume predates the extension transaction, so the
/// list is empty by construction.
pub struct MigrationV8ToV9;

impl CheckpointMigration for MigrationV8ToV9 {
    fn from_version(&self) -> u32 {
        8
    }

    fn to_version(&self) -> u32 {
        9
    }

    fn migrate(&self, body: &[u8]) -> Result<Vec<u8>, MigrationError> {
        let _frozen: legacy::state_v8::State =
            decode_exact(body).map_err(|e| MigrationError::Decode {
                version: 8,
                error: e.to_string(),
            })?;
        let appended = bincode::serialize(&Vec::<AppliedExtension>::new()).map_err(|e| {
            MigrationError::Encode {
                version: 9,
                error: e.to_string(),
            }
        })?;
        let mut migrated = Vec::with_capacity(body.len() + appended.len());
        migrated.extend_from_slice(body);
        migrated.extend_from_slice(&appended);
        let current: legacy::state_v9::State =
            decode_exact(&migrated).map_err(|e| MigrationError::Encode {
                version: 9,
                error: e.to_string(),
            })?;
        debug_assert!(current.feature_schedule_extensions.is_empty());
        Ok(migrated)
    }
}

/// Format 9 -> 10 (#3270 appended the per-station accepting-block
/// timestamps read by the halt-aware weather skew allowance).
///
/// Append-only, like every step since 3 -> 4: the new map is the last field
/// of `State`, and its default is empty — no pre-#3270 node ever wrote it, and
/// the reveal arm writes it only once
/// `ConsensusFeature::WeatherSkewBlockTimeAllowance` is active.
pub struct MigrationV9ToV10;

impl CheckpointMigration for MigrationV9ToV10 {
    fn from_version(&self) -> u32 {
        9
    }

    fn to_version(&self) -> u32 {
        10
    }

    fn migrate(&self, body: &[u8]) -> Result<Vec<u8>, MigrationError> {
        let _frozen: legacy::state_v9::State =
            decode_exact(body).map_err(|e| MigrationError::Decode {
                version: 9,
                error: e.to_string(),
            })?;
        let appended = bincode::serialize(&BTreeMap::<String, i64>::new()).map_err(|e| {
            MigrationError::Encode {
                version: 10,
                error: e.to_string(),
            }
        })?;
        let mut migrated = Vec::with_capacity(body.len() + appended.len());
        migrated.extend_from_slice(body);
        migrated.extend_from_slice(&appended);
        let current: legacy::state_v10::State =
            decode_exact(&migrated).map_err(|e| MigrationError::Encode {
                version: 10,
                error: e.to_string(),
            })?;
        debug_assert!(current.station_weather_accepted_block_unix.is_empty());
        Ok(migrated)
    }
}

/// Append the owner ledger after the deployed weather format10 layout.
pub struct MigrationV10ToV11;
impl CheckpointMigration for MigrationV10ToV11 {
    fn from_version(&self) -> u32 {
        10
    }
    fn to_version(&self) -> u32 {
        11
    }
    fn migrate(&self, body: &[u8]) -> Result<Vec<u8>, MigrationError> {
        let _: legacy::state_v10::State =
            decode_exact(body).map_err(|e| MigrationError::Decode {
                version: 10,
                error: e.to_string(),
            })?;
        let mut migrated = body.to_vec();
        // The BTreeMap length is a u64 in the fixed-int checkpoint codec.
        migrated.extend_from_slice(&0u64.to_le_bytes());
        let current: legacy::state_v11::State = decode_exact(&migrated).map_err(|e| MigrationError::Encode {
            version: 11,
            error: e.to_string(),
        })?;
        debug_assert!(current.station_owner_ledger.is_empty());
        Ok(migrated)
    }
}

/// Append an absent Node activation marker; never fabricate activated state.
pub struct MigrationV11ToV12;
impl CheckpointMigration for MigrationV11ToV12 {
    fn from_version(&self) -> u32 { 11 }
    fn to_version(&self) -> u32 { 12 }
    fn migrate(&self, body: &[u8]) -> Result<Vec<u8>, MigrationError> {
        let _: legacy::state_v11::State = decode_exact(body).map_err(|e| MigrationError::Decode { version: 11, error: e.to_string() })?;
        let mut migrated = body.to_vec(); migrated.push(0);
        let current: legacy::state_v12::State = decode_exact(&migrated).map_err(|e| MigrationError::Encode { version: 12, error: e.to_string() })?;
        debug_assert!(current.node_bond_registry.is_none());
        Ok(migrated)
    }
}

/// Frozen v12 appends an absent receipt store. No accepted claims are invented.
pub struct MigrationV12ToV13;
impl CheckpointMigration for MigrationV12ToV13 {
    fn from_version(&self) -> u32 { 12 }
    fn to_version(&self) -> u32 { 13 }
    fn migrate(&self, body: &[u8]) -> Result<Vec<u8>, MigrationError> {
        let _: legacy::state_v12::State = decode_exact(body).map_err(|e| MigrationError::Decode { version:12, error:e.to_string() })?;
        let mut migrated = body.to_vec(); migrated.push(0);
        let _: legacy::state_v13::State = decode_exact(&migrated).map_err(|e| MigrationError::Encode { version:13, error:e.to_string() })?;
        Ok(migrated)
    }
}

/// S4 never upgrades a chain that activated an incomplete S2/S3 slice.
pub struct MigrationV13ToV14;
impl CheckpointMigration for MigrationV13ToV14 {
    fn from_version(&self) -> u32 { 13 }
    fn to_version(&self) -> u32 { 14 }
    fn migrate(&self, body: &[u8]) -> Result<Vec<u8>, MigrationError> {
        let frozen: legacy::state_v13::State = decode_exact(body).map_err(|e| MigrationError::Decode { version:13, error:e.to_string() })?;
        if frozen.node_bond_registry.is_some() || frozen.node_receipt_registry.is_some() {
            return Err(MigrationError::Decode { version:13, error:"activated incomplete Node slice cannot migrate into settlement".into() });
        }
        let mut migrated = body.to_vec(); migrated.push(0);
        let _: legacy::state_v14::State = decode_exact(&migrated).map_err(|e| MigrationError::Encode { version:14, error:e.to_string() })?;
        Ok(migrated)
    }
}

/// S5 cannot invent sanctions/history for a chain activated under partial S4.
pub struct MigrationV14ToV15;
impl CheckpointMigration for MigrationV14ToV15 {
    fn from_version(&self) -> u32 { 14 }
    fn to_version(&self) -> u32 { 15 }
    fn migrate(&self, body: &[u8]) -> Result<Vec<u8>, MigrationError> {
        let frozen: legacy::state_v14::State = decode_exact(body).map_err(|e| MigrationError::Decode { version:14, error:e.to_string() })?;
        if frozen.node_bond_registry.is_some() || frozen.node_receipt_registry.is_some() || frozen.node_settlement.is_some() {
            return Err(MigrationError::Decode { version:14, error:"activated incomplete Node S4 cannot migrate into sanctions".into() });
        }
        let mut migrated = body.to_vec(); migrated.push(0);
        let _: legacy::state_v15::State = decode_exact(&migrated).map_err(|e| MigrationError::Encode { version:15, error:e.to_string() })?;
        Ok(migrated)
    }
}

/// Format 16 appends the send-allowlist map (`ConsensusFeature::SendAllowlist`).
/// A format-15 checkpoint predates the feature, so the map is empty: append
/// exactly its u64 zero length. No policy is invented.
pub struct MigrationV15ToV16;
impl CheckpointMigration for MigrationV15ToV16 {
    fn from_version(&self) -> u32 { 15 }
    fn to_version(&self) -> u32 { 16 }
    fn migrate(&self, body: &[u8]) -> Result<Vec<u8>, MigrationError> {
        let _: legacy::state_v15::State = decode_exact(body).map_err(|e| MigrationError::Decode { version: 15, error: e.to_string() })?;
        let mut migrated = body.to_vec();
        migrated.extend_from_slice(&0u64.to_le_bytes());
        let _: legacy::state_v16::State = decode_exact(&migrated).map_err(|e| MigrationError::Encode { version: 16, error: e.to_string() })?;
        Ok(migrated)
    }
}

/// Format 17 appends the advisory-proposal map
/// (`ConsensusFeature::AdvisoryGovernance`). A format-16 checkpoint predates
/// the feature, so the map is empty: append exactly its u64 zero length. No
/// proposal is invented.
pub struct MigrationV16ToV17;
impl CheckpointMigration for MigrationV16ToV17 {
    fn from_version(&self) -> u32 { 16 }
    fn to_version(&self) -> u32 { 17 }
    fn migrate(&self, body: &[u8]) -> Result<Vec<u8>, MigrationError> {
        let _: legacy::state_v16::State = decode_exact(body).map_err(|e| MigrationError::Decode { version: 16, error: e.to_string() })?;
        let mut migrated = body.to_vec();
        migrated.extend_from_slice(&0u64.to_le_bytes());
        let _: legacy::state_v17::State = decode_exact(&migrated).map_err(|e| MigrationError::Encode { version: 17, error: e.to_string() })?;
        Ok(migrated)
    }
}

/// Bytes of an empty forecast late-score state in the checkpoint codec: five
/// empty maps (pending, records, buckets, pool, track records), each a u64
/// zero length.
pub(super) const EMPTY_FORECAST_LATE_SCORE_BYTES: usize = 5 * 8;

/// Format 18 appends the forecast late-score state
/// (`ConsensusFeature::ForecastLateScore`). A format-17 checkpoint predates
/// the feature, so the state is empty: append exactly its five u64 zero
/// lengths. No forecast, bucket, pool or track-record entry is invented.
pub struct MigrationV17ToV18;
impl CheckpointMigration for MigrationV17ToV18 {
    fn from_version(&self) -> u32 { 17 }
    fn to_version(&self) -> u32 { 18 }
    fn migrate(&self, body: &[u8]) -> Result<Vec<u8>, MigrationError> {
        let _: legacy::state_v17::State = decode_exact(body).map_err(|e| MigrationError::Decode { version: 17, error: e.to_string() })?;
        let mut migrated = body.to_vec();
        migrated.extend_from_slice(&[0u8; EMPTY_FORECAST_LATE_SCORE_BYTES]);
        let _: legacy::state_v18::State = decode_exact(&migrated).map_err(|e| MigrationError::Encode { version: 18, error: e.to_string() })?;
        Ok(migrated)
    }
}

/// Bytes of an empty station submitter state in the checkpoint codec: two
/// empty maps (approved keys, commit signers), each a u64 zero length.
pub(super) const EMPTY_STATION_SUBMITTERS_BYTES: usize = 2 * 8;

/// Format 19 appends the station submitter state
/// (`ConsensusFeature::StationSubmitterKey`). A format-18 checkpoint predates
/// the feature, so the state is empty: append exactly its two u64 zero
/// lengths. No key or signer record is invented.
pub struct MigrationV18ToV19;
impl CheckpointMigration for MigrationV18ToV19 {
    fn from_version(&self) -> u32 { 18 }
    fn to_version(&self) -> u32 { 19 }
    fn migrate(&self, body: &[u8]) -> Result<Vec<u8>, MigrationError> {
        let _: legacy::state_v18::State = decode_exact(body).map_err(|e| MigrationError::Decode { version: 18, error: e.to_string() })?;
        let mut migrated = body.to_vec();
        migrated.extend_from_slice(&[0u8; EMPTY_STATION_SUBMITTERS_BYTES]);
        let _: legacy::state_v19::State = decode_exact(&migrated).map_err(|e| MigrationError::Encode { version: 19, error: e.to_string() })?;
        Ok(migrated)
    }
}

/// Bytes of an empty attester payout bond map in the checkpoint codec: one
/// u64 zero length.
pub(super) const EMPTY_ATTESTER_PAYOUT_BONDS_BYTES: usize = 8;

/// Format 20 appends the attester payout bond map
/// (`ConsensusFeature::AttesterPayV2`). A format-19 checkpoint predates the
/// feature, so the map is empty: append exactly its u64 zero length. No
/// binding is invented.
pub struct MigrationV19ToV20;
impl CheckpointMigration for MigrationV19ToV20 {
    fn from_version(&self) -> u32 { 19 }
    fn to_version(&self) -> u32 { 20 }
    fn migrate(&self, body: &[u8]) -> Result<Vec<u8>, MigrationError> {
        let _: legacy::state_v19::State = decode_exact(body).map_err(|e| MigrationError::Decode { version: 19, error: e.to_string() })?;
        let mut migrated = body.to_vec();
        migrated.extend_from_slice(&[0u8; EMPTY_ATTESTER_PAYOUT_BONDS_BYTES]);
        let _: legacy::state_v20::State = decode_exact(&migrated).map_err(|e| MigrationError::Encode { version: 20, error: e.to_string() })?;
        Ok(migrated)
    }
}

/// Bytes of an empty weather NFT id set in the checkpoint codec: one u64 zero
/// length.
pub(super) const EMPTY_WEATHER_NFT_IDS_BYTES: usize = 8;

/// Format 21 appends the weather NFT id set
/// (`ConsensusFeature::NftMutationV1`). A format-20 checkpoint predates the
/// feature, so the set is empty: append exactly its u64 zero length. No
/// legacy NFT is ever promoted to a weather NFT.
pub struct MigrationV20ToV21;
impl CheckpointMigration for MigrationV20ToV21 {
    fn from_version(&self) -> u32 { 20 }
    fn to_version(&self) -> u32 { 21 }
    fn migrate(&self, body: &[u8]) -> Result<Vec<u8>, MigrationError> {
        let _: legacy::state_v20::State = decode_exact(body).map_err(|e| MigrationError::Decode { version: 20, error: e.to_string() })?;
        let mut migrated = body.to_vec();
        migrated.extend_from_slice(&[0u8; EMPTY_WEATHER_NFT_IDS_BYTES]);
        let current: legacy::state_v21::State = decode_exact_with(&migrated, true).map_err(|e| MigrationError::Encode { version: 21, error: e.to_string() })?;
        debug_assert!(current.weather_nft_ids.is_empty());
        Ok(migrated)
    }
}

/// Format 22 appends three zero u64 lengths (queued authorizations,
/// consumed offences and pending removals). All pre-feature layouts retain their old writers.
pub(super) const EMPTY_PRODUCER_DISCIPLINE_BYTES: usize = 24;

pub struct MigrationV21ToV22;
impl CheckpointMigration for MigrationV21ToV22 {
    fn from_version(&self) -> u32 { 21 }
    fn to_version(&self) -> u32 { 22 }
    fn migrate(&self, body: &[u8]) -> Result<Vec<u8>, MigrationError> {
        let _: legacy::state_v21::State = decode_exact_with(body, true)
            .map_err(|e| MigrationError::Decode { version: 21, error: e.to_string() })?;
        let mut migrated = body.to_vec();
        migrated.extend_from_slice(&[0; EMPTY_PRODUCER_DISCIPLINE_BYTES]);
        let _: State = decode_exact_with(&migrated, true)
            .map_err(|e| MigrationError::Encode { version: 22, error: e.to_string() })?;
        Ok(migrated)
    }
}

/// Keep the deployed writer while the new gated store is empty.
/// This is a checkpoint codec, never a signing preimage. Frozen format10
/// validation prevents an accidental field reorder from silently truncating.
pub(super) fn encode_compatible(state: &State) -> Result<Vec<u8>, bincode::Error> {
    // The checkpoint is positional: audit details go in as JSON text so they
    // read back (see `audit_details_codec`). A state without details encodes
    // to the same bytes as before.
    use wrfcoin_shared_protocol::blockchain::state::audit_details_codec::{
        with_nft_properties_as_value, with_positional_codec,
    };
    if !state.producer_discipline.is_empty() {
        let payload = with_positional_codec(|| bincode::serialize(state))?;
        return Ok(envelope(CHECKPOINT_FORMAT_VERSION, &payload));
    }
    // Use the original NFT property codec for each previous format.
    let mut payload = if state.weather_nft_ids.is_empty() {
        with_positional_codec(|| with_nft_properties_as_value(|| bincode::serialize(state)))?
    } else {
        with_positional_codec(|| bincode::serialize(state))?
    };
    let suffix = [0; EMPTY_PRODUCER_DISCIPLINE_BYTES];
    assert!(payload.ends_with(&suffix), "empty producer discipline must be the final field");
    payload.truncate(payload.len() - suffix.len());
    if !state.weather_nft_ids.is_empty() {
        return Ok(envelope(21, &payload));
    }
    // Empty (always, until `nft_mutation_v1`): drop the set's u64 zero length
    // and continue with the format-20 writer.
    // These are exactly the bytes and checks of the format-20 writer: it
    // returns a binding state's body without a frozen-layout decode, which
    // matters for a state holding legacy NFTs (their properties cannot be
    // decoded positionally, so a decode check would refuse a write the
    // format-20 writer makes).
    let suffix = [0u8; EMPTY_WEATHER_NFT_IDS_BYTES];
    assert!(payload.ends_with(&suffix), "empty weather NFT ids must be the final field");
    payload.truncate(payload.len() - suffix.len());
    // Format 20: any attester payout binding needs the format-20 layout.
    if !state.attester_payout_bonds.is_empty() {
        return Ok(envelope(20, &payload));
    }
    // Empty (always, until `attester_pay_v2`): drop the map's u64 zero length
    // and continue with the format-19 writer.
    let suffix = [0u8; EMPTY_ATTESTER_PAYOUT_BONDS_BYTES];
    assert!(payload.ends_with(&suffix), "empty attester payout bonds must be the final field");
    payload.truncate(payload.len() - suffix.len());
    let _: legacy::state_v19::State = decode_exact(&payload)?;
    // Format 19: any approved submitter key or signer record needs the format-19 layout.
    if !state.station_submitters.is_empty() {
        return Ok(envelope(19, &payload));
    }
    // Empty (always, until `station_submitter_key` / `device_submission_limit`):
    // drop its two u64 zero lengths and continue with the format-18 writer.
    let suffix = [0u8; EMPTY_STATION_SUBMITTERS_BYTES];
    assert!(payload.ends_with(&suffix), "empty station submitter state must be the final field");
    payload.truncate(payload.len() - suffix.len());
    let _: legacy::state_v18::State = decode_exact(&payload)?;
    // Format 18: any forecast late-score entry needs the format-18 layout.
    if !state.forecast_late_score.is_empty() {
        return Ok(envelope(18, &payload));
    }
    // Empty (always, until `forecast_late_score` is in force): drop its five
    // u64 zero lengths and continue with the format-17 writer.
    let suffix = [0u8; EMPTY_FORECAST_LATE_SCORE_BYTES];
    assert!(payload.ends_with(&suffix), "empty forecast late-score state must be the final field");
    payload.truncate(payload.len() - suffix.len());
    let _: legacy::state_v17::State = decode_exact(&payload)?;
    // Format 17: any advisory proposal needs the format-17 layout.
    if !state.advisory_proposals.is_empty() {
        return Ok(envelope(17, &payload));
    }
    // Empty (always, before `advisory_governance` activates): drop the map's
    // u64 zero length and continue with the format-16 writer.
    let suffix = 0u64.to_le_bytes();
    assert!(payload.ends_with(&suffix), "empty advisory proposals must be the final field");
    payload.truncate(payload.len() - suffix.len());
    let _: legacy::state_v16::State = decode_exact(&payload)?;
    // Format 16: any send-allowlist entry needs the format-16 layout.
    if !state.send_allowlists.is_empty() {
        return Ok(envelope(16, &payload));
    }
    // Empty (always, before `send_allowlist` activates): write exactly the
    // format-15 bytes and let the existing chain pick the deployed version.
    let suffix = 0u64.to_le_bytes();
    assert!(payload.ends_with(&suffix), "empty send allowlists must be the final field");
    payload.truncate(payload.len() - suffix.len());
    let _: legacy::state_v15::State = decode_exact(&payload)?;
    if state.node_fraud.is_none() {
        if state.node_settlement.is_some() { return Err(Box::new(bincode::ErrorKind::Custom("incomplete Node sanctions marker".into()))); }
        assert_eq!(payload.pop(), Some(0), "absent Node sanctions must be final");
        let _: legacy::state_v14::State = decode_exact(&payload)?;
    }
    if state.node_settlement.is_none() {
        if state.node_receipt_registry.is_some() {
            return Err(Box::new(bincode::ErrorKind::Custom("incomplete Node settlement marker".into())));
        }
        assert_eq!(payload.pop(), Some(0), "absent Node settlement must be final");
        let _: legacy::state_v13::State = decode_exact(&payload)?;
    }
    let version = if state.node_settlement.is_some() { 15 } else {
        assert_eq!(payload.pop(), Some(0), "absent Node receipt store must be final");
        let _: legacy::state_v12::State = decode_exact(&payload)?;
        if state.node_bond_registry.is_some() { 12 } else {
        assert_eq!(payload.pop(), Some(0), "absent Node registry must be the final field");
        let _: legacy::state_v11::State = decode_exact(&payload)?;
        if state.station_owner_ledger.is_empty() {
        let suffix = 0u64.to_le_bytes();
        assert!(
            payload.ends_with(&suffix),
            "empty owner ledger must be the final field"
        );
        payload.truncate(payload.len() - suffix.len());
        let _: legacy::state_v10::State = decode_exact(&payload)?;
        10
        } else { 11 }
        }
    };
    Ok(envelope(version, &payload))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn golden(version: u32) -> Vec<u8> {
        let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("tests/fixtures")
            .join(format!("checkpoint_state_v{version}_golden.bin"));
        std::fs::read(&path).unwrap_or_else(|e| panic!("read {path:?}: {e}"))
    }

    fn body(envelope: &[u8]) -> &[u8] {
        &envelope[CHECKPOINT_ENVELOPE_MAGIC.len() + 4..]
    }

    /// The format-9 append: an empty applied-extension list (#3277 S2).
    fn appended_extensions() -> Vec<u8> {
        bincode::serialize(&Vec::<AppliedExtension>::new()).expect("serialize empty extension list")
    }

    /// The format-10 append: an empty accepting-block-time map (#3270).
    fn appended_station_block_time() -> Vec<u8> {
        bincode::serialize(&BTreeMap::<String, i64>::new())
            .expect("serialize empty station block-time map")
    }

    /// Everything appended after the paymaster map: formats 9 and 10.
    fn appended_owner_ledger() -> Vec<u8> {
        0u64.to_le_bytes().to_vec()
    }

    fn appended_after_paymasters() -> Vec<u8> {
        [
            appended_extensions(),
            appended_station_block_time(),
            appended_owner_ledger(),
            vec![0, 0, 0, 0],
            vec![0; 8],
            vec![0; 8],
            vec![0; EMPTY_FORECAST_LATE_SCORE_BYTES],
            vec![0; EMPTY_STATION_SUBMITTERS_BYTES],
            vec![0; EMPTY_ATTESTER_PAYOUT_BONDS_BYTES],
            vec![0; EMPTY_WEATHER_NFT_IDS_BYTES],
            vec![0; EMPTY_PRODUCER_DISCIPLINE_BYTES],
        ]
        .concat()
    }

    #[test]
    fn registry_is_a_consecutive_chain_ending_at_the_current_version() {
        for m in MIGRATIONS {
            assert_eq!(m.to_version(), m.from_version() + 1, "migrations are N -> N+1");
            assert!(migration_from(m.from_version()).is_some());
        }
        assert!(has_path(CHECKPOINT_FORMAT_VERSION), "identity path");
        assert!(has_path(3), "v3 -> v4 -> v5 -> v6 -> v7 -> v8 is registered");
        assert!(has_path(4), "v4 -> v5 -> v6 -> v7 -> v8 is registered");
        assert!(has_path(5), "v5 -> v6 -> v7 -> v8 is registered");
        assert!(has_path(6), "v6 -> v7 -> v8 is registered");
        assert!(has_path(7), "v7 -> v8 -> v9 is registered");
        assert!(has_path(8), "v8 -> v9 -> v10 is registered");
        assert!(has_path(9), "v9 -> v10 is registered");
        assert!(!has_path(2), "v2 -> v3 is not registered (mid-struct type change, #3091)");
        assert!(!has_path(CHECKPOINT_FORMAT_VERSION + 1), "newer than this binary");
    }

    #[test]
    fn frozen_v3_layout_decodes_the_v3_golden_exactly() {
        // The tripwire: if any nested type the frozen layout points at
        // changes shape, this stops decoding and the change is loud.
        let v3 = golden(3);
        let frozen: legacy::state_v3::State = decode_exact(body(&v3)).expect("frozen v3 decode");
        assert_eq!(frozen.oracle_quorum, 1);
        assert_eq!(frozen.pending_commits.len(), 1);
    }

    #[test]
    fn v3_golden_migrates_to_a_current_envelope_that_decodes() {
        let v3 = golden(3);
        let migrated = migrate_to_current(3, body(&v3)).expect("v3 -> v4 -> v5 -> v6 -> v7 -> v8");
        assert_eq!(&migrated[..CHECKPOINT_ENVELOPE_MAGIC.len()], &CHECKPOINT_ENVELOPE_MAGIC);
        let version = u32::from_le_bytes(migrated[8..12].try_into().unwrap());
        assert_eq!(version, CHECKPOINT_FORMAT_VERSION);
        let state: State = decode_exact(body(&migrated)).expect("current decode");
        assert!(state.last_producer_settlement.is_none());
        assert!(state.account_recovery.is_empty());
        assert!(state.session_keys.is_empty());
        assert!(state.authorization_declarations.is_empty());
        assert!(state.paymasters.is_empty());
        assert_eq!(state.oracle_quorum, 1);
        assert_eq!(state.pending_commits.len(), 1);
        // The migrated body is the v3 body plus exactly the one appended
        // defaults: bincode is positional, so the prefix is byte-identical.
        assert_eq!(&body(&migrated)[..body(&v3).len()], body(&v3));
        let appended_recovery =
            bincode::serialize(&BTreeMap::<Address, AccountRecoveryState>::new())
                .expect("serialize empty recovery map");
        let appended_session_keys =
            bincode::serialize(&BTreeMap::<Address, OwnerSessionKeys>::new())
                .expect("serialize empty session-key map");
        let appended_declarations = bincode::serialize(
            &BTreeMap::<Address, AccountAuthorizationDeclaration>::new(),
        )
        .expect("serialize empty declaration map");
        let appended_paymasters =
            bincode::serialize(&BTreeMap::<Address, PaymasterAccount>::new())
                .expect("serialize empty paymaster map");
        assert_eq!(
            body(&migrated).len(),
            body(&v3).len() + 1 + appended_recovery.len() + appended_session_keys.len()
                + appended_declarations.len() + appended_paymasters.len()
                + appended_after_paymasters().len()
        );
        assert_eq!(
            &body(&migrated)
                [body(&v3).len() + 1..body(&v3).len() + 1 + appended_recovery.len()],
            appended_recovery.as_slice()
        );
        assert_eq!(
            &body(&migrated)[body(&v3).len() + 1 + appended_recovery.len()..
                body(&v3).len() + 1 + appended_recovery.len() + appended_session_keys.len()],
            appended_session_keys.as_slice()
        );
        let declarations_start =
            body(&v3).len() + 1 + appended_recovery.len() + appended_session_keys.len();
        let paymasters_start = declarations_start + appended_declarations.len();
        assert_eq!(
            &body(&migrated)[declarations_start..paymasters_start],
            appended_declarations.as_slice()
        );
        let extensions_start = paymasters_start + appended_paymasters.len();
        assert_eq!(
            &body(&migrated)[paymasters_start..extensions_start],
            appended_paymasters.as_slice()
        );
        assert_eq!(&body(&migrated)[extensions_start..], appended_after_paymasters().as_slice());
    }

    #[test]
    fn frozen_v4_layout_decodes_the_v4_golden_exactly() {
        let v4 = golden(4);
        let frozen: legacy::state_v4::State =
            decode_exact(body(&v4)).expect("frozen v4 decode");
        assert_eq!(frozen.oracle_quorum, 1);
        assert_eq!(frozen.pending_commits.len(), 1);
        assert!(frozen.last_producer_settlement.is_none());
    }

    #[test]
    fn v4_golden_migrates_to_an_empty_account_recovery_map() {
        let v4 = golden(4);
        let migrated = migrate_to_current(4, body(&v4)).expect("v4 -> v5 -> v6 -> v7 -> v8");
        assert_eq!(u32::from_le_bytes(migrated[8..12].try_into().unwrap()), CHECKPOINT_FORMAT_VERSION);
        let state: State = decode_exact(body(&migrated)).expect("current decode");
        assert!(state.account_recovery.is_empty());
        assert!(state.session_keys.is_empty());
        assert!(state.authorization_declarations.is_empty());
        assert!(state.paymasters.is_empty());
        assert_eq!(&body(&migrated)[..body(&v4).len()], body(&v4));
        let appended_recovery =
            bincode::serialize(&BTreeMap::<Address, AccountRecoveryState>::new())
                .expect("serialize empty recovery map");
        let appended_session_keys =
            bincode::serialize(&BTreeMap::<Address, OwnerSessionKeys>::new())
                .expect("serialize empty session-key map");
        let appended_declarations = bincode::serialize(&BTreeMap::<Address, AccountAuthorizationDeclaration>::new()).expect("serialize empty declaration map");
        let appended_paymasters = bincode::serialize(&BTreeMap::<Address, PaymasterAccount>::new()).expect("serialize empty paymaster map");
        assert_eq!(
            body(&migrated).len(),
            body(&v4).len() + appended_recovery.len() + appended_session_keys.len()
                + appended_declarations.len() + appended_paymasters.len()
                + appended_after_paymasters().len()
        );
        assert_eq!(
            &body(&migrated)[body(&v4).len()..body(&v4).len() + appended_recovery.len()],
            appended_recovery.as_slice()
        );
        assert_eq!(
            &body(&migrated)[body(&v4).len() + appended_recovery.len()..body(&v4).len() + appended_recovery.len() + appended_session_keys.len()],
            appended_session_keys.as_slice()
        );
        let declarations_start = body(&v4).len() + appended_recovery.len() + appended_session_keys.len();
        let paymasters_start = declarations_start + appended_declarations.len();
        assert_eq!(&body(&migrated)[declarations_start..paymasters_start], appended_declarations.as_slice());
        let extensions_start = paymasters_start + appended_paymasters.len();
        assert_eq!(&body(&migrated)[paymasters_start..extensions_start], appended_paymasters.as_slice());
        assert_eq!(&body(&migrated)[extensions_start..], appended_after_paymasters().as_slice());
    }

    #[test]
    fn frozen_v5_layout_decodes_the_v5_golden_exactly() {
        let v5 = golden(5);
        let frozen: legacy::state_v5::State =
            decode_exact(body(&v5)).expect("frozen v5 decode");
        assert!(frozen.account_recovery.is_empty());
    }

    #[test]
    fn v5_golden_migrates_to_an_empty_session_key_map() {
        let v5 = golden(5);
        let migrated = migrate_to_current(5, body(&v5)).expect("v5 -> v6 -> v7 -> v8");
        assert_eq!(u32::from_le_bytes(migrated[8..12].try_into().unwrap()), CHECKPOINT_FORMAT_VERSION);
        let state: State = decode_exact(body(&migrated)).expect("current decode");
        assert!(state.session_keys.is_empty());
        assert!(state.authorization_declarations.is_empty());
        assert!(state.paymasters.is_empty());
        assert_eq!(&body(&migrated)[..body(&v5).len()], body(&v5));
        let appended_session_keys =
            bincode::serialize(&BTreeMap::<Address, OwnerSessionKeys>::new())
                .expect("serialize empty session-key map");
        let appended_declarations = bincode::serialize(&BTreeMap::<Address, AccountAuthorizationDeclaration>::new()).expect("serialize empty declaration map");
        let appended_paymasters = bincode::serialize(&BTreeMap::<Address, PaymasterAccount>::new()).expect("serialize empty paymaster map");
        assert_eq!(
            &body(&migrated)[body(&v5).len()..],
            &[
                appended_session_keys.as_slice(),
                appended_declarations.as_slice(),
                appended_paymasters.as_slice(),
                appended_extensions().as_slice(),
                appended_station_block_time().as_slice(),
                appended_owner_ledger().as_slice(),
                &[0, 0, 0, 0], // absent bond, receipt, settlement and fraud stores
                &[0; 8], // empty send-allowlist map (format 16)
                &[0; 8], // empty advisory proposal map (format 17)
                &[0; EMPTY_FORECAST_LATE_SCORE_BYTES], // empty forecast late-score state (format 18)
                &[0; EMPTY_STATION_SUBMITTERS_BYTES], // empty station submitter state (format 19)
                &[0; EMPTY_ATTESTER_PAYOUT_BONDS_BYTES], // empty attester payout bond map (format 20)
                &[0; EMPTY_WEATHER_NFT_IDS_BYTES], // empty weather NFT id set (format 21)
                &[0; EMPTY_PRODUCER_DISCIPLINE_BYTES],
            ].concat()
        );
    }

    #[test]
    fn frozen_v6_layout_decodes_the_v6_golden_exactly() {
        let v6 = golden(6);
        let frozen: legacy::state_v6::State =
            decode_exact(body(&v6)).expect("frozen v6 decode");
        assert!(frozen.session_keys.is_empty());
    }

    #[test]
    fn v6_golden_migrates_to_empty_declaration_and_paymaster_maps() {
        let v6 = golden(6);
        let migrated = migrate_to_current(6, body(&v6)).expect("v6 -> v7 -> v8");
        let state: State = decode_exact(body(&migrated)).expect("current decode");
        assert!(state.authorization_declarations.is_empty());
        assert!(state.paymasters.is_empty());
        assert_eq!(&body(&migrated)[..body(&v6).len()], body(&v6));
        let appended_declarations = bincode::serialize(
            &BTreeMap::<Address, AccountAuthorizationDeclaration>::new(),
        )
        .expect("serialize empty declaration map");
        let appended_paymasters =
            bincode::serialize(&BTreeMap::<Address, PaymasterAccount>::new())
                .expect("serialize empty paymaster map");
        assert_eq!(
            &body(&migrated)[body(&v6).len()..],
            &[
                appended_declarations.as_slice(),
                appended_paymasters.as_slice(),
                appended_extensions().as_slice(),
                appended_station_block_time().as_slice(),
                appended_owner_ledger().as_slice(),
                &[0, 0, 0, 0], // absent bond, receipt, settlement and fraud stores
                &[0; 8], // empty send-allowlist map (format 16)
                &[0; 8], // empty advisory proposal map (format 17)
                &[0; EMPTY_FORECAST_LATE_SCORE_BYTES], // empty forecast late-score state (format 18)
                &[0; EMPTY_STATION_SUBMITTERS_BYTES], // empty station submitter state (format 19)
                &[0; EMPTY_ATTESTER_PAYOUT_BONDS_BYTES], // empty attester payout bond map (format 20)
                &[0; EMPTY_WEATHER_NFT_IDS_BYTES], // empty weather NFT id set (format 21)
                &[0; EMPTY_PRODUCER_DISCIPLINE_BYTES],
            ]
            .concat()
        );
    }

    #[test]
    fn frozen_v7_layout_decodes_the_v7_golden_exactly() {
        let v7 = golden(7);
        let frozen: legacy::state_v7::State =
            decode_exact(body(&v7)).expect("frozen v7 decode");
        assert!(frozen.authorization_declarations.is_empty());
    }

    #[test]
    fn v7_golden_migrates_by_appending_exactly_an_empty_paymaster_map() {
        let v7 = golden(7);
        let migrated = migrate_to_current(7, body(&v7)).expect("v7 -> v8");
        let state: State = decode_exact(body(&migrated)).expect("current decode");
        assert!(state.paymasters.is_empty());
        assert_eq!(&body(&migrated)[..body(&v7).len()], body(&v7));
        let appended_paymasters =
            bincode::serialize(&BTreeMap::<Address, PaymasterAccount>::new())
                .expect("serialize empty paymaster map");
        assert_eq!(
            &body(&migrated)[body(&v7).len()..],
            &[appended_paymasters.as_slice(), appended_after_paymasters().as_slice()].concat()
        );
    }

    #[test]
    fn frozen_v8_layout_decodes_the_v8_golden_exactly() {
        let v8 = golden(8);
        let frozen: legacy::state_v8::State =
            decode_exact(body(&v8)).expect("frozen v8 decode");
        assert!(frozen.paymasters.is_empty());
    }

    #[test]
    fn v8_golden_migrates_by_appending_exactly_an_empty_extension_list() {
        let v8 = golden(8);
        let migrated = migrate_to_current(8, body(&v8)).expect("v8 -> v9");
        assert_eq!(
            u32::from_le_bytes(migrated[8..12].try_into().unwrap()),
            CHECKPOINT_FORMAT_VERSION
        );
        let state: State = decode_exact(body(&migrated)).expect("current decode");
        assert!(state.feature_schedule_extensions.is_empty());
        assert!(state.station_weather_accepted_block_unix.is_empty());
        assert_eq!(&body(&migrated)[..body(&v8).len()], body(&v8));
        assert_eq!(&body(&migrated)[body(&v8).len()..], appended_after_paymasters().as_slice());
        // An empty list costs exactly its u64 length prefix.
        assert_eq!(appended_extensions(), 0u64.to_le_bytes().to_vec());
    }

    #[test]
    fn frozen_v9_layout_decodes_the_v9_golden_exactly() {
        let v9 = golden(9);
        let frozen: legacy::state_v9::State =
            decode_exact(body(&v9)).expect("frozen v9 decode");
        assert!(frozen.feature_schedule_extensions.is_empty());
    }

    /// #3270: format 10 appends exactly one empty
    /// `station_weather_accepted_block_unix` map, and the v9 prefix is
    /// byte-identical.
    #[test]
    fn v9_golden_migrates_by_appending_exactly_an_empty_station_block_time_map() {
        let v9 = golden(9);
        let migrated = migrate_to_current(9, body(&v9)).expect("v9 -> v10");
        assert_eq!(
            u32::from_le_bytes(migrated[8..12].try_into().unwrap()),
            CHECKPOINT_FORMAT_VERSION
        );
        let state: State = decode_exact(body(&migrated)).expect("current decode");
        assert!(state.station_weather_accepted_block_unix.is_empty());
        assert!(state.feature_schedule_extensions.is_empty());
        assert_eq!(&body(&migrated)[..body(&v9).len()], body(&v9));
        assert_eq!(
            &body(&migrated)[body(&v9).len()..],
            [appended_station_block_time(), appended_owner_ledger(), vec![0, 0, 0, 0], vec![0; 8], vec![0; 8], vec![0; EMPTY_FORECAST_LATE_SCORE_BYTES], vec![0; EMPTY_STATION_SUBMITTERS_BYTES], vec![0; EMPTY_ATTESTER_PAYOUT_BONDS_BYTES], vec![0; EMPTY_WEATHER_NFT_IDS_BYTES], vec![0; EMPTY_PRODUCER_DISCIPLINE_BYTES]]
                .concat()
                .as_slice()
        );
        // An empty map costs exactly its u64 length prefix.
        assert_eq!(appended_station_block_time(), 0u64.to_le_bytes().to_vec());
    }

    #[test]
    fn a_v10_body_mislabelled_as_v9_is_rejected_by_the_trailing_bytes_check() {
        let v10 = golden(10);
        match migrate_to_current(9, body(&v10)) {
            Err(MigrationError::Decode { version: 9, .. }) => {},
            other => panic!("expected Decode (trailing bytes), got {other:?}"),
        }
    }

    #[test]
    fn frozen_v10_weather_body_migrates_to_v11_without_moving_any_byte() {
        let v9 = golden(9);
        let mut weather = BTreeMap::new();
        weather.insert("station-main-weather".to_string(), 1_790_000_000i64);
        let v10_body = [body(&v9), &bincode::serialize(&weather).unwrap()].concat();
        let frozen: legacy::state_v10::State = decode_exact(&v10_body).unwrap();
        assert_eq!(frozen.station_weather_accepted_block_unix, weather);
        let migrated = migrate_to_current(10, &v10_body).unwrap();
        assert_eq!(&body(&migrated)[..v10_body.len()], &v10_body);
        assert_eq!(&body(&migrated)[v10_body.len()..], &[0; 28 + EMPTY_FORECAST_LATE_SCORE_BYTES + EMPTY_STATION_SUBMITTERS_BYTES + EMPTY_ATTESTER_PAYOUT_BONDS_BYTES + EMPTY_WEATHER_NFT_IDS_BYTES + EMPTY_PRODUCER_DISCIPLINE_BYTES]);
        let current: State = decode_exact(body(&migrated)).unwrap();
        assert_eq!(current.station_weather_accepted_block_unix, weather);
        assert!(current.station_owner_ledger.is_empty());
        assert_eq!(
            encode_compatible(&current).unwrap(),
            envelope(10, &v10_body)
        );
        let mut extra = v10_body.clone();
        extra.push(0);
        for invalid in [
            &v10_body[..v10_body.len() - 1],
            extra.as_slice(),
            body(&migrated),
        ] {
            assert!(matches!(
                migrate_to_current(10, invalid),
                Err(MigrationError::Decode { version: 10, .. })
            ));
        }
    }

    #[test]
    fn v11_golden_appends_only_the_empty_owner_ledger_to_deployed_v10() {
        let v10 = golden(10);
        let v11 = golden(11);
        let _: legacy::state_v10::State = decode_exact(body(&v10)).unwrap();
        assert_eq!(&body(&v11)[..body(&v10).len()], body(&v10));
        assert_eq!(&body(&v11)[body(&v10).len()..], 0u64.to_le_bytes());
        assert_eq!(MigrationV10ToV11.migrate(body(&v10)).unwrap(), body(&v11));
        assert_eq!(migrate_to_current(11, body(&v11)).unwrap(), golden(22));
        assert_eq!(&body(&golden(22))[body(&v11).len()..], &[0; 20 + EMPTY_FORECAST_LATE_SCORE_BYTES + EMPTY_STATION_SUBMITTERS_BYTES + EMPTY_ATTESTER_PAYOUT_BONDS_BYTES + EMPTY_WEATHER_NFT_IDS_BYTES + EMPTY_PRODUCER_DISCIPLINE_BYTES]);
    }

    #[test]
    fn v13_off_migrates_exactly_and_prior_node_activation_is_refused() {
        let v13=golden(13);
        assert_eq!(migrate_to_current(13,body(&v13)).unwrap(),golden(22));
        for receipt_marker in [false,true] {
            // Independent frozen suffix: bond Option tag/body, then the S3
            // receipt Option tag and its original three-field empty body.
            let old=body(&v13);
            assert_eq!(&old[old.len()-2..],&[0,0]);
            let mut bytes=old[..old.len()-2].to_vec();
            bytes.push(1);
            let bond=wrfcoin_shared_protocol::consensus::node_bond_registry::NodeBondRegistry::begin(3,[7;32],3,[2;32]).unwrap();
            bytes.extend(bincode::serialize(&bond).unwrap());
            bytes.push(u8::from(receipt_marker));
            if receipt_marker {
                bytes.extend(3u64.to_le_bytes());
                bytes.extend(0u64.to_le_bytes());
                bytes.extend(0u64.to_le_bytes());
            }
            let frozen:legacy::state_v13::State=decode_exact(&bytes).unwrap();
            assert!(frozen.node_bond_registry.is_some());
            assert_eq!(frozen.node_receipt_registry.is_some(),receipt_marker);
            assert!(matches!(migrate_to_current(13,&bytes),Err(MigrationError::Decode {version:13,..})));
        }
    }

    #[test]
    fn v15_golden_appends_only_the_empty_send_allowlist_map() {
        let v15 = golden(15);
        let v16 = golden(16);
        let _: legacy::state_v15::State = decode_exact(body(&v15)).unwrap();
        assert_eq!(MigrationV15ToV16.migrate(body(&v15)).unwrap(), body(&v16));
        assert_eq!(&body(&v16)[..body(&v15).len()], body(&v15));
        assert_eq!(&body(&v16)[body(&v15).len()..], &[0; 8]);
        let migrated = migrate_to_current(15, body(&v15)).unwrap();
        assert_eq!(migrated, golden(22));
        let state: State = decode_exact(body(&migrated)).unwrap();
        assert!(state.send_allowlists.is_empty());
        // Empty maps: the writer never emits format 16 or 17 (byte-identical
        // to the deployed writer). A send-allowlist entry alone: format 16.
        let written = encode_compatible(&state).unwrap();
        assert!(u32::from_le_bytes(written[8..12].try_into().unwrap()) < 16);
        let mut with_policy = state.clone();
        with_policy.send_allowlists.insert(
            Address([7; 20]),
            wrfcoin_shared_protocol::accounts::send_allowlist::AccountSendAllowlist::default(),
        );
        let written = encode_compatible(&with_policy).unwrap();
        assert_eq!(u32::from_le_bytes(written[8..12].try_into().unwrap()), 16);
        let frozen: legacy::state_v16::State = decode_exact(body(&written)).unwrap();
        assert_eq!(frozen.send_allowlists, with_policy.send_allowlists);
        let back: State = decode_exact(&migrate_to_current(16, body(&written)).unwrap()[12..]).unwrap();
        assert_eq!(back.send_allowlists, with_policy.send_allowlists);
        // A format-15 body cannot be mislabelled as 16 or vice versa.
        assert!(migrate_to_current(15, body(&v16)).is_err());
    }

    #[test]
    fn v16_golden_appends_only_the_empty_advisory_proposal_map() {
        let v16 = golden(16);
        let _: legacy::state_v16::State = decode_exact(body(&v16)).unwrap();
        let v17 = golden(17);
        assert_eq!(MigrationV16ToV17.migrate(body(&v16)).unwrap(), body(&v17));
        assert_eq!(&body(&v17)[..body(&v16).len()], body(&v16));
        assert_eq!(&body(&v17)[body(&v16).len()..], &[0; 8]);
        let migrated = migrate_to_current(16, body(&v16)).unwrap();
        assert_eq!(migrated, golden(22));
        let state: State = decode_exact(body(&migrated)).unwrap();
        assert!(state.advisory_proposals.is_empty());
        let mut with_proposal = state.clone();
        let id = wrfcoin_shared_protocol::governance::advisory::proposal_id(&Address([7; 20]), 0);
        with_proposal.advisory_proposals.insert(
            id.clone(),
            wrfcoin_shared_protocol::governance::advisory::AdvisoryProposal {
                id,
                proposer: Address([7; 20]),
                title: "T".into(),
                summary: "S".into(),
                created_at_block: 1,
                voting_deadline: 1_121,
                deposit: wrfcoin_shared_protocol::common::types::Balance::new(100_000_000),
                eligible_voters: [Address([7; 20])].into_iter().collect(),
                eligible_count: 1,
                votes: BTreeMap::new(),
                yes_votes: 0,
                no_votes: 0,
                status: wrfcoin_shared_protocol::governance::advisory::AdvisoryStatus::Active,
                finalized_at_block: None,
            },
        );
        // An advisory proposal alone: format 17, the frozen layout.
        let written = encode_compatible(&with_proposal).unwrap();
        assert_eq!(u32::from_le_bytes(written[8..12].try_into().unwrap()), 17);
        let frozen: legacy::state_v17::State = decode_exact(body(&written)).unwrap();
        assert_eq!(frozen.advisory_proposals, with_proposal.advisory_proposals);
        let back: State = decode_exact(body(&migrate_to_current(17, body(&written)).unwrap())).unwrap();
        assert_eq!(back.advisory_proposals, with_proposal.advisory_proposals);
        // A format-16 body cannot be mislabelled as 17 or vice versa.
        assert!(migrate_to_current(16, body(&v17)).is_err());
    }

    #[test]
    fn v17_golden_appends_only_the_empty_forecast_late_score_state() {
        use wrfcoin_shared_protocol::consensus::forecast_late_score::ForecastLateScoreState;
        let v17 = golden(17);
        let _: legacy::state_v17::State = decode_exact(body(&v17)).unwrap();
        let migrated = migrate_to_current(17, body(&v17)).unwrap();
        assert_eq!(migrated, golden(22));
        assert_eq!(&body(&migrated)[..body(&v17).len()], body(&v17));
        assert_eq!(
            &body(&migrated)[body(&v17).len()..],
            &[0; EMPTY_FORECAST_LATE_SCORE_BYTES + EMPTY_STATION_SUBMITTERS_BYTES + EMPTY_ATTESTER_PAYOUT_BONDS_BYTES + EMPTY_WEATHER_NFT_IDS_BYTES + EMPTY_PRODUCER_DISCIPLINE_BYTES]
        );
        assert_eq!(
            bincode::serialize(&ForecastLateScoreState::default()).unwrap(),
            vec![0u8; EMPTY_FORECAST_LATE_SCORE_BYTES],
            "the empty state must be exactly the bytes the migration appends"
        );
        let state: State = decode_exact(body(&migrated)).unwrap();
        assert!(state.forecast_late_score.is_empty());
        // Empty: the writer keeps the deployed format.
        let written = encode_compatible(&state).unwrap();
        assert!(u32::from_le_bytes(written[8..12].try_into().unwrap()) < 16);
        // Any entry in any of its maps: format 18, full layout, exact round trip.
        let mut pending = state.clone();
        pending.forecast_late_score.note_commit("c1", Address([7; 20]), 5, 8);
        let mut pooled = state.clone();
        pooled.forecast_late_score.pool.insert(3, Default::default());
        let mut tracked = state.clone();
        tracked.forecast_late_score.track_records.insert(
            "k".into(),
            wrfcoin_shared_protocol::consensus::forecast_late_score::TrackRecord {
                skills: vec![-1_000_000, 0, 640_000],
                last_scored_at: 1_700_000_000,
            },
        );
        for with_entry in [pending, pooled, tracked] {
            let written = encode_compatible(&with_entry).unwrap();
            assert_eq!(u32::from_le_bytes(written[8..12].try_into().unwrap()), 18);
            let frozen: legacy::state_v18::State = decode_exact(body(&written)).unwrap();
            assert_eq!(frozen.forecast_late_score, with_entry.forecast_late_score);
            let back: State = decode_exact(body(&migrate_to_current(18, body(&written)).unwrap())).unwrap();
            assert_eq!(back.forecast_late_score, with_entry.forecast_late_score);
        }
        // A format-17 body cannot be mislabelled as 18 or vice versa.
        assert!(migrate_to_current(17, body(&migrated)).is_err());
        assert!(decode_exact::<State>(body(&v17)).is_err());
    }

    #[test]
    fn v18_golden_appends_only_the_empty_station_submitter_state() {
        use wrfcoin_shared_protocol::blockchain::station_owner::{
            CommitSignerRecord, StationSubmitter, StationSubmitterState,
        };
        use wrfcoin_shared_protocol::blockchain::transaction::{CommitSignerClass, SubmitterClass};
        let v18 = golden(18);
        let _: legacy::state_v18::State = decode_exact(body(&v18)).unwrap();
        assert_eq!(MigrationV18ToV19.migrate(body(&v18)).unwrap(), body(&golden(19)));
        let migrated = migrate_to_current(18, body(&v18)).unwrap();
        assert_eq!(migrated, golden(22));
        assert_eq!(&body(&migrated)[..body(&v18).len()], body(&v18));
        assert_eq!(&body(&migrated)[body(&v18).len()..], &[0; EMPTY_STATION_SUBMITTERS_BYTES + EMPTY_ATTESTER_PAYOUT_BONDS_BYTES + EMPTY_WEATHER_NFT_IDS_BYTES + EMPTY_PRODUCER_DISCIPLINE_BYTES]);
        assert_eq!(
            bincode::serialize(&StationSubmitterState::default()).unwrap(),
            vec![0u8; EMPTY_STATION_SUBMITTERS_BYTES],
            "the empty state must be exactly the bytes the migration appends"
        );
        let state: State = decode_exact(body(&migrated)).unwrap();
        assert!(state.station_submitters.is_empty());
        // Empty: the writer keeps the deployed format (byte-identical).
        let written = encode_compatible(&state).unwrap();
        assert!(u32::from_le_bytes(written[8..12].try_into().unwrap()) < 16);
        // A key or a signer record: format 19, full layout, exact round trip.
        let mut keyed = state.clone();
        keyed.station_submitters.keys.insert(
            "st-1".into(),
            StationSubmitter { pubkey: "ab".repeat(32), class: SubmitterClass::Relay, set_at_height: 4 },
        );
        let mut signed = state.clone();
        signed
            .station_submitters
            .commit_signers
            .insert("c1".into(), CommitSignerRecord { class: CommitSignerClass::Device, committed_at: 9 });
        for with_entry in [keyed, signed] {
            let written = encode_compatible(&with_entry).unwrap();
            assert_eq!(u32::from_le_bytes(written[8..12].try_into().unwrap()), 19);
            let frozen: legacy::state_v19::State = decode_exact(body(&written)).unwrap();
            assert_eq!(frozen.station_submitters, with_entry.station_submitters);
            let back: State = decode_exact(body(&migrate_to_current(19, body(&written)).unwrap())).unwrap();
            assert_eq!(back.station_submitters, with_entry.station_submitters);
        }
        // A format-18 body cannot be mislabelled as 19 or vice versa.
        assert!(migrate_to_current(18, body(&golden(19))).is_err());
        assert!(decode_exact::<legacy::state_v19::State>(body(&v18)).is_err());
    }

    #[test]
    fn v19_golden_appends_only_the_empty_attester_payout_bond_map() {
        let v19 = golden(19);
        let _: legacy::state_v19::State = decode_exact(body(&v19)).unwrap();
        assert_eq!(MigrationV19ToV20.migrate(body(&v19)).unwrap(), body(&golden(20)));
        let migrated = migrate_to_current(19, body(&v19)).unwrap();
        assert_eq!(migrated, golden(22));
        assert_eq!(&body(&migrated)[..body(&v19).len()], body(&v19));
        assert_eq!(&body(&migrated)[body(&v19).len()..], &[0; EMPTY_ATTESTER_PAYOUT_BONDS_BYTES + EMPTY_WEATHER_NFT_IDS_BYTES + EMPTY_PRODUCER_DISCIPLINE_BYTES]);
        assert_eq!(
            bincode::serialize(&BTreeMap::<String, [u8; 32]>::new()).unwrap(),
            vec![0u8; EMPTY_ATTESTER_PAYOUT_BONDS_BYTES],
            "the empty map must be exactly the bytes the migration appends"
        );
        let state: State = decode_exact(body(&migrated)).unwrap();
        assert!(state.attester_payout_bonds.is_empty());
        // Empty: the writer keeps the deployed format (byte-identical).
        let written = encode_compatible(&state).unwrap();
        assert!(u32::from_le_bytes(written[8..12].try_into().unwrap()) < 16);
        // A binding: format 20, exact round trip through the frozen layout.
        let mut bound = state.clone();
        bound.attester_payout_bonds.insert("ab".repeat(32), [0x5a; 32]);
        bound.attester_payout_bonds.insert("cd".repeat(32), [0x11; 32]);
        let written = encode_compatible(&bound).unwrap();
        assert_eq!(u32::from_le_bytes(written[8..12].try_into().unwrap()), 20);
        let frozen: legacy::state_v20::State = decode_exact(body(&written)).unwrap();
        assert_eq!(frozen.attester_payout_bonds, bound.attester_payout_bonds);
        let back: State = decode_exact(body(&migrate_to_current(20, body(&written)).unwrap())).unwrap();
        assert_eq!(back.attester_payout_bonds, bound.attester_payout_bonds);
        assert_eq!(encode_compatible(&back).unwrap(), written, "the format-20 writer round-trips");
        // A format-19 body cannot be mislabelled as 20 or vice versa.
        assert!(migrate_to_current(19, body(&golden(20))).is_err());
        assert!(decode_exact::<legacy::state_v20::State>(body(&v19)).is_err());
    }

    #[test]
    fn v20_golden_appends_only_the_empty_weather_nft_id_set() {
        let v20 = golden(20);
        let _: legacy::state_v20::State = decode_exact(body(&v20)).unwrap();
        assert_eq!(MigrationV20ToV21.migrate(body(&v20)).unwrap(), body(&golden(21)));
        let migrated = migrate_to_current(20, body(&v20)).unwrap();
        assert_eq!(migrated, golden(22));
        assert_eq!(&body(&migrated)[..body(&v20).len()], body(&v20));
        assert_eq!(&body(&migrated)[body(&v20).len()..], &[0; EMPTY_WEATHER_NFT_IDS_BYTES + EMPTY_PRODUCER_DISCIPLINE_BYTES]);
        assert_eq!(
            bincode::serialize(&std::collections::BTreeSet::<String>::new()).unwrap(),
            vec![0u8; EMPTY_WEATHER_NFT_IDS_BYTES],
            "the empty set must be exactly the bytes the migration appends"
        );
        let state: State = decode_exact(body(&migrated)).unwrap();
        assert!(state.weather_nft_ids.is_empty());
        // Empty: the writer keeps the deployed format (byte-identical).
        let written = encode_compatible(&state).unwrap();
        assert!(u32::from_le_bytes(written[8..12].try_into().unwrap()) < 16);
        // Weather NFT ids: format 21, full layout, exact round trip.
        let mut minted = state.clone();
        minted.weather_nft_ids.insert("wx1-0123456789abcdef0123456789abcdef01234567".into());
        minted.weather_nft_ids.insert("wx1-fedcba9876543210fedcba9876543210fedcba98".into());
        let written = encode_compatible(&minted).unwrap();
        assert_eq!(u32::from_le_bytes(written[8..12].try_into().unwrap()), 21);
        let back: State = super::super::decode_checkpoint_archive_bytes(&written, 47474).unwrap();
        assert_eq!(back.weather_nft_ids, minted.weather_nft_ids);
        assert_eq!(encode_compatible(&back).unwrap(), written, "the format-21 writer round-trips");
        // A format-20 body cannot be mislabelled as 21 or vice versa.
        assert!(migrate_to_current(20, body(&migrated)).is_err());
        assert!(decode_exact::<State>(body(&v20)).is_err());
    }

    #[test]
    fn v21_migration_and_conditional_producer_checkpoint() {
        let old = golden(21);
        let migrated = migrate_to_current(21, body(&old)).unwrap();
        assert_eq!(migrated, golden(22));
        let mut state = super::super::decode_checkpoint_archive_bytes(&old, 47474).unwrap();
        assert!(state.producer_discipline.is_empty());
        let previous = encode_compatible(&state).unwrap();
        state.producer_discipline.authorized_at.insert(9, 47_470);
        let queued = encode_compatible(&state).unwrap();
        assert_eq!(u32::from_le_bytes(queued[8..12].try_into().unwrap()), 22);
        state.producer_discipline.consumed.insert((47_471, [3; 32]));
        state.producer_discipline.pending_removals.insert(10, vec!["house-a".into(), "house-b".into()]);
        let populated = encode_compatible(&state).unwrap();
        let restored = super::super::decode_checkpoint_archive_bytes(&populated, 47474).unwrap();
        assert_eq!(restored.producer_discipline, state.producer_discipline);
        assert_eq!(restored.state_root_material(), state.state_root_material());
        state.producer_discipline.authorized_at.clear();
        let spent = encode_compatible(&state).unwrap();
        assert_eq!(u32::from_le_bytes(spent[8..12].try_into().unwrap()), 22);
        state.producer_discipline.consumed.clear();
        assert_ne!(encode_compatible(&state).unwrap(), previous);
        state.producer_discipline.pending_removals.clear();
        assert_eq!(encode_compatible(&state).unwrap(), previous);
    }

    #[test]
    fn identity_at_the_current_version_is_a_no_op() {
        let current = golden(CHECKPOINT_FORMAT_VERSION);
        let out = migrate_to_current(CHECKPOINT_FORMAT_VERSION, body(&current)).unwrap();
        assert_eq!(out, current);
    }

    #[test]
    fn v2_golden_has_no_path_and_is_never_decoded() {
        let v2 = golden(2);
        assert_eq!(
            migrate_to_current(2, body(&v2)),
            Err(MigrationError::NoPath {
                from: 2,
                to: CHECKPOINT_FORMAT_VERSION
            })
        );
    }

    #[test]
    fn newer_than_this_binary_has_no_path() {
        assert_eq!(
            migrate_to_current(CHECKPOINT_FORMAT_VERSION + 1, &[0u8; 16]),
            Err(MigrationError::NoPath {
                from: CHECKPOINT_FORMAT_VERSION + 1,
                to: CHECKPOINT_FORMAT_VERSION
            })
        );
    }

    #[test]
    fn garbage_or_truncated_v3_body_is_a_decode_error_not_a_migration() {
        let v3 = golden(3);
        let truncated = &body(&v3)[..body(&v3).len() / 2];
        match migrate_to_current(3, truncated) {
            Err(MigrationError::Decode { version: 3, .. }) => {},
            other => panic!("expected Decode, got {other:?}"),
        }
        match migrate_to_current(3, &[0xFFu8; 64]) {
            Err(MigrationError::Decode { version: 3, .. }) => {},
            other => panic!("expected Decode, got {other:?}"),
        }
    }

    #[test]
    fn a_v4_body_mislabelled_as_v3_is_rejected_by_the_trailing_bytes_check() {
        // Without `reject_trailing_bytes` a v4 body would decode as v3 with
        // one byte left over and the migration would append a SECOND field.
        let v4 = golden(4);
        match migrate_to_current(3, body(&v4)) {
            Err(MigrationError::Decode { version: 3, .. }) => {},
            other => panic!("expected Decode (trailing bytes), got {other:?}"),
        }
    }

    /// With no weather NFT id, the checkpoint writer does exactly what
    /// `origin/main` a08aa32 (format 20, before `nft_mutation_v1`; re-verified on f6676ab) does: the
    /// same bytes for the deployed layout and for a format-20 state with
    /// payout bindings, and the same outcome for states holding legacy NFTs
    /// (one of them shaped like a weather NFT). The pins were computed by
    /// running this same test on that tree. Version-agnostic: it never names
    /// the current format number.
    #[test]
    fn empty_weather_nft_ids_keep_the_pre_feature_checkpoint_bytes() {
        use sha3::{Digest, Sha3_256};
        let [base, bound, legacy, marker, bound_legacy] = pre_feature_states();
        let got: Vec<String> = [&base, &bound, &legacy, &marker, &bound_legacy]
            .iter()
            .map(|state| match encode_compatible(state) {
                Ok(bytes) => hex::encode(Sha3_256::digest(bytes)),
                Err(e) => format!("err: {e}"),
            })
            .collect();
        println!("CHECKPOINT_WRITER={got:?}");
        assert_eq!(
            got,
            [
                "2a140642aae6617f99e3de989426c5f26284bc1ab97bec5fc42d85a1f7769900", // pragma: allowlist secret -- checkpoint digest, not a secret
                "c19ccda313bc10207cf5a3332cceb7f795e6af53a98e22c4ae065b4c16a0c7b8", // pragma: allowlist secret -- checkpoint digest, not a secret
                // The format-20 writer refuses these (its frozen-layout check
                // cannot decode NFT properties); so does this one.
                "err: io error: ",
                "err: io error: ",
                "e1f80d2db813b230214cd6970e810647b5e6d79cf41a86ed28ec5149dba7b500", // pragma: allowlist secret -- checkpoint digest, not a secret
            ]
        );
    }

    /// A format-20 checkpoint holding legacy NFTs, written by the format-20
    /// writer of `origin/main` a08aa32 (fixture `checkpoint_state_v20_legacy_nfts_main.bin`,
    /// produced by running this test there with `WRITE_LEGACY_NFT_FIXTURE=1`;
    /// legacy NFTs plus payout bindings, the one legacy-NFT state that writer
    /// writes). The checkpoint reader must read it with the codec that writer
    /// used, so it fails exactly where main's reader fails: on the NFT
    /// properties `Value`, which bincode cannot decode. Pinned with main's
    /// own error text.
    #[test]
    fn legacy_nft_checkpoint_written_by_main_reads_as_on_main() {
        use sha3::{Digest, Sha3_256};
        let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("tests/fixtures/checkpoint_state_v20_legacy_nfts_main.bin");
        if std::env::var_os("WRITE_LEGACY_NFT_FIXTURE").is_some() {
            let [.., bound_legacy] = pre_feature_states();
            std::fs::write(&path, encode_compatible(&bound_legacy).unwrap()).unwrap();
        }
        let bytes = std::fs::read(&path).unwrap();
        assert_eq!(
            hex::encode(Sha3_256::digest(&bytes)),
            "e1f80d2db813b230214cd6970e810647b5e6d79cf41a86ed28ec5149dba7b500", // pragma: allowlist secret -- checkpoint digest, not a secret
            "the fixture is the format-20 writer's bytes for legacy NFTs with bindings"
        );
        assert_eq!(u32::from_le_bytes(bytes[8..12].try_into().unwrap()), 20);
        let outcome = match super::super::decode_state_checkpoint(&bytes, 53_000) {
            Ok(state) => format!("ok nfts={}", state.nfts.len()),
            Err(e) => format!("err {e}"),
        };
        println!("LEGACY_NFT_READER={outcome}");
        // Main a08aa32 on these bytes: "err EXIT_CORRUPT_SNAPSHOT: checkpoint/snapshot
        // at height 53000 is unreadable: Bincode does not support the
        // serde::Deserializer::deserialize_any method".
        assert!(outcome.starts_with("err EXIT_CORRUPT_SNAPSHOT"), "{outcome}");
        assert!(
            outcome.contains("Bincode does not support the serde::Deserializer::deserialize_any method"),
            "read with the format-20 writer's NFT codec, as main reads it: {outcome}"
        );
    }

    /// The deployed layout, payout bindings, legacy NFTs, a legacy NFT shaped
    /// like a weather NFT, and legacy NFTs with payout bindings: states that
    /// exist before `nft_mutation_v1`.
    fn pre_feature_states() -> [State; 5] {
        use wrfcoin_shared_protocol::blockchain::state::ComputationalNFT;
        use wrfcoin_shared_protocol::common::types::{Address, Balance, NFTId, NFTMetadata};
        fn legacy_nft(id: &str, data_type: &str, properties: serde_json::Value) -> ComputationalNFT {
            ComputationalNFT {
                id: NFTId::new(id.to_string()),
                owner: Address([0x11; 20]),
                creator: Address([0x12; 20]),
                metadata: NFTMetadata {
                    name: format!("legacy {id}"),
                    description: Some("legacy".into()),
                    data_type: data_type.into(),
                    region: None,
                    accuracy: Some(0.5),
                    creation_time: serde_json::from_value(serde_json::json!(1_700_000_000u64)).unwrap(),
                    creator: Address([0x12; 20]),
                    metadata_uri: None,
                    properties,
                },
                price: Some(Balance::new(7)),
                verified: true,
                verification_count: 2,
                avg_confidence: Some(0.75),
                created_at: 1_700_000_000,
                updated_at: 1_700_000_010,
            }
        }
        let v20 = golden(20);
        let base: State = decode_exact(body(&migrate_to_current(20, body(&v20)).unwrap())).unwrap();
        let mut bound = base.clone();
        bound.attester_payout_bonds.insert("ab".repeat(32), [0x5a; 32]);
        bound.attester_payout_bonds.insert("cd".repeat(32), [0x11; 32]);
        let mut legacy = base.clone();
        legacy.add_nft(legacy_nft("nft-a", "weather_model_output", serde_json::json!({"k": [1, 2, {"deep": true}]})));
        legacy.add_nft(legacy_nft("nft-b", "weather_model_output", serde_json::json!(null)));
        let mut marker = legacy.clone();
        marker.add_nft(legacy_nft(
            "wx1-0123456789abcdef0123456789abcdef01234567",
            "weather_nft_v1",
            serde_json::json!({"station_id": "PWS-LEGACY", "observed_at_unix": 1_700_000_000u64, "verifications": []}),
        ));
        let mut bound_legacy = marker.clone();
        bound_legacy.attester_payout_bonds = bound.attester_payout_bonds.clone();
        [base, bound, legacy, marker, bound_legacy]
    }

    /// Raw (un-enveloped) checkpoint bodies written by `origin/main` f6676ab's
    /// raw path (`bincode(State)` in the positional checkpoint scope, format
    /// 20): one with payout bindings and no NFT, one with legacy NFTs and
    /// bindings. Produced by running this test there with
    /// `WRITE_RAW_FORMAT20_FIXTURES=1`. The reader must read them exactly as
    /// main's reader does: the same state (same recomputed root, bindings,
    /// NFTs) for the first, the same codec error for the second.
    #[test]
    fn raw_format20_checkpoints_written_by_main_read_as_on_main() {
        use wrfcoin_shared_protocol::blockchain::state::audit_details_codec::with_positional_codec;
        let dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures");
        let names = ["checkpoint_raw_v20_bindings_main.bin", "checkpoint_raw_v20_legacy_nfts_main.bin"];
        if std::env::var_os("WRITE_RAW_FORMAT20_FIXTURES").is_some() {
            let [_, bound, _, _, bound_legacy] = pre_feature_states();
            for (name, state) in names.iter().zip([&bound, &bound_legacy]) {
                let bytes = with_positional_codec(|| bincode::serialize(state)).unwrap();
                std::fs::write(dir.join(name), bytes).unwrap();
            }
        }
        let outcomes: Vec<String> = names
            .iter()
            .map(|name| {
                let bytes = std::fs::read(dir.join(name)).unwrap();
                assert_ne!(bytes[..8], CHECKPOINT_ENVELOPE_MAGIC, "raw, not enveloped");
                match super::super::decode_state_checkpoint(&bytes, 53_000) {
                    Ok(mut state) => {
                        state.recalculate_state_root();
                        format!(
                            "ok root={:?} nfts={} bonds={} accounts={}",
                            state.state_root,
                            state.nfts.len(),
                            state.attester_payout_bonds.len(),
                            state.accounts.len()
                        )
                    },
                    Err(e) => format!("err {e}"),
                }
            })
            .collect();
        println!("RAW_FORMAT20_READER={outcomes:?}");
        // Main f6676ab's reader on these bytes, verbatim.
        assert_eq!(
            outcomes,
            [
                "ok root=Hash([233, 7, 141, 104, 102, 124, 71, 238, 29, 49, 43, 231, 14, 44, 138, 172, 24, 146, 90, 194, 82, 192, 77, 236, 201, 198, 12, 216, 171, 199, 50, 138]) nfts=0 bonds=2 accounts=0",
                "err EXIT_INCOMPATIBLE_CHECKPOINT_FORMAT: the pre-envelope (unversioned) checkpoint/snapshot at height 53000 cannot be decoded with this binary's persistence layout (decode detail: Bincode does not support the serde::Deserializer::deserialize_any method). If this volume was written by an OLDER binary, this is a persistence-format gap, not damage — the layout changed between builds (#2727; e.g. #2508 inserted State/CommitRecord fields mid-struct) and the binary that wrote the volume can still read it. Refusing to start rather than misread persisted state. Operator options, decided BEFORE restarting: (1) roll the image back to the binary that wrote this volume — if that reads the volume fine, this was the format gap, not corruption; (2) reset the data volume and rejoin via snapshot (infra/testnet: test_reset_node_from_genesis.sh); (3) point the node at a fresh data directory. There is no in-place migration.",
            ]
        );
    }

    /// Enveloped format-20 checkpoints written by `origin/main` f6676ab's
    /// writer (`encode_compatible`) with suffix bytes appended after the body:
    /// payout bindings, and legacy NFTs with bindings. Produced by running this
    /// test there with `WRITE_ENVELOPED_SUFFIX_FIXTURES=1`. The format-20
    /// reader read its current format with trailing bytes allowed, so the
    /// reader must too: the same state for the first, the same refusal for the
    /// second, both verbatim.
    #[test]
    fn enveloped_format20_checkpoints_with_a_suffix_read_as_on_main() {
        let dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures");
        let names = [
            "checkpoint_v20_bindings_suffix_main.bin",
            "checkpoint_v20_legacy_nfts_suffix_main.bin",
        ];
        if std::env::var_os("WRITE_ENVELOPED_SUFFIX_FIXTURES").is_some() {
            let [_, bound, _, _, bound_legacy] = pre_feature_states();
            for (name, state) in names.iter().zip([&bound, &bound_legacy]) {
                let mut bytes = encode_compatible(state).unwrap();
                bytes.extend_from_slice(b"\x01trailing suffix bytes");
                std::fs::write(dir.join(name), bytes).unwrap();
            }
        }
        let outcomes: Vec<String> = names
            .iter()
            .map(|name| {
                let bytes = std::fs::read(dir.join(name)).unwrap();
                assert_eq!(bytes[..8], CHECKPOINT_ENVELOPE_MAGIC, "enveloped");
                assert_eq!(u32::from_le_bytes(bytes[8..12].try_into().unwrap()), 20);
                match super::super::decode_state_checkpoint(&bytes, 53_000) {
                    Ok(mut state) => {
                        state.recalculate_state_root();
                        format!(
                            "ok root={:?} nfts={} bonds={} accounts={}",
                            state.state_root,
                            state.nfts.len(),
                            state.attester_payout_bonds.len(),
                            state.accounts.len()
                        )
                    },
                    Err(e) => format!("err {e}"),
                }
            })
            .collect();
        println!("ENVELOPED_SUFFIX_READER={outcomes:?}");
        // Main f6676ab's reader on these bytes, verbatim.
        assert_eq!(
            outcomes,
            [
                "ok root=Hash([233, 7, 141, 104, 102, 124, 71, 238, 29, 49, 43, 231, 14, 44, 138, 172, 24, 146, 90, 194, 82, 192, 77, 236, 201, 198, 12, 216, 171, 199, 50, 138]) nfts=0 bonds=2 accounts=0",
                "err EXIT_CORRUPT_SNAPSHOT: checkpoint/snapshot at height 53000 is unreadable: Bincode does not support the serde::Deserializer::deserialize_any method",
            ]
        );
    }

    /// Damaged legacy checkpoints: deterministic truncations and byte flips of
    /// the main-written raw and enveloped format-20 fixtures. The reader must
    /// accept or refuse each exactly as `origin/main` f6676ab's reader does,
    /// with the same diagnostic text (node logs and runbooks grep it). The
    /// pattern is pinned in the clear and the texts by digest; both were
    /// produced by running this same test on main.
    #[test]
    fn damaged_legacy_checkpoints_refuse_with_mains_diagnostics() {
        use sha3::{Digest, Sha3_256};
        let dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures");
        let fixtures = [
            "checkpoint_raw_v20_bindings_main.bin",
            "checkpoint_raw_v20_legacy_nfts_main.bin",
            "checkpoint_v20_bindings_suffix_main.bin",
            "checkpoint_state_v20_legacy_nfts_main.bin",
        ];
        let mut pattern = String::new();
        let mut texts = Sha3_256::new();
        for name in fixtures {
            let original = std::fs::read(dir.join(name)).unwrap();
            let n = original.len();
            let mut variants: Vec<Vec<u8>> = Vec::new();
            for cut in [12, 20, 64, n / 3, n / 2, n - 9, n - 1] {
                variants.push(original[..cut.min(n)].to_vec());
            }
            for (at, value) in [(13, 0xff), (24, 0x7f), (n / 4, 0xff), (n / 2, 0x00), (n - 3, 0xff)] {
                let mut v = original.clone();
                v[at] = value;
                variants.push(v);
            }
            for bytes in variants {
                let outcome = match super::super::decode_state_checkpoint(&bytes, 53_000) {
                    Ok(mut state) => {
                        state.recalculate_state_root();
                        format!("ok {:?}", state.state_root)
                    },
                    Err(e) => format!("err {e}"),
                };
                pattern.push(if outcome.starts_with("ok") { 'A' } else { 'R' });
                texts.update(outcome.as_bytes());
                texts.update([0u8]);
            }
            pattern.push('|');
        }
        let digest = hex::encode(texts.finalize());
        println!("DAMAGED_PATTERN={pattern} DAMAGED_TEXTS_SHA3={digest}");
        assert_eq!(pattern, "RRRRRRRRRAAA|RRRRRRRRRRRR|RRRRRAARRAAA|RRRRRRRRRRRR|");
        assert_eq!(
            digest,
            "1890629c9cedb03d127522ce0bf3be3e494b603ea1a96ebc133539452c039098" // pragma: allowlist secret -- digest of error texts, not a secret
        );
    }

    /// Older-format checkpoints (every committed golden fixture below format
    /// 20, which are main-era bytes, plus deterministic truncations and byte
    /// flips of four of them, plus an envelope naming a format with no path)
    /// read through the reader: each outcome, accepted state and pending
    /// rewrite version or refusal text, must equal `origin/main` f6676ab's
    /// (this same test run there). Pattern in the clear, texts by digest.
    #[test]
    fn older_format_checkpoints_migrate_and_refuse_as_on_main() {
        use sha3::{Digest, Sha3_256};
        let mut inputs: Vec<Vec<u8>> = Vec::new();
        for version in 2..20u32 {
            let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
                .join("tests/fixtures")
                .join(format!("checkpoint_state_v{version}_golden.bin"));
            if let Ok(bytes) = std::fs::read(&path) {
                inputs.push(bytes);
            }
        }
        for version in [10u32, 12, 15, 19] {
            let original = golden(version);
            let n = original.len();
            for cut in [16, n / 2, n - 1] {
                inputs.push(original[..cut].to_vec());
            }
            for (at, value) in [(20, 0xff), (n / 3, 0xff), (n - 2, 0x7f)] {
                let mut v = original.clone();
                v[at] = value;
                inputs.push(v);
            }
        }
        let mut no_path = golden(10);
        no_path[8..12].copy_from_slice(&1u32.to_le_bytes());
        inputs.push(no_path);
        let mut pattern = String::new();
        let mut texts = Sha3_256::new();
        for bytes in &inputs {
            let outcome = match super::super::decode_state_checkpoint_migrating(bytes, 47_474) {
                Ok((mut state, pending)) => {
                    state.recalculate_state_root();
                    let rewrite = pending.map(|p| {
                        (p.from_version, u32::from_le_bytes(p.bytes[8..12].try_into().unwrap()), hex::encode(Sha3_256::digest(&p.bytes)))
                    });
                    format!("ok {:?} rewrite={rewrite:?}", state.state_root)
                },
                Err(e) => format!("err {e}"),
            };
            pattern.push(if outcome.starts_with("ok") { 'A' } else { 'R' });
            texts.update(outcome.as_bytes());
            texts.update([0u8]);
        }
        let digest = hex::encode(texts.finalize());
        println!("OLDER_PATTERN={pattern} OLDER_TEXTS_SHA3={digest}");
        assert_eq!(pattern, "RAAAAAAAAAAAAAAAAARRRRRRRRRRRRRRRRRRRRRRRRR");
        assert_eq!(
            digest,
            "76c1f100147f41c329f137adbd59e1ea4dde856c8a8252db2d35b647be5d6e8c" // pragma: allowlist secret -- digest of outcome texts, not a secret
        );
    }
}
