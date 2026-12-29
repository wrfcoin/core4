//! Node-local BFT reservation outside the redb backup. The redb writer serializes
//! reservations for one store, including across cloned Storage handles.
use super::{META_TABLE, Storage, StorageError};
use redb::ReadableTable;
use serde::{Deserialize, Serialize};
use std::fs::{self, OpenOptions};
use std::io::{ErrorKind, Read, Write};
use std::path::{Path, PathBuf};

pub(super) const ENROLLED: &str = "bft_high_water_v1";
pub(super) type Vote = (u64, [u8; 32]);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RecoveryFenceReason {
    None,
    Vote,
    Proposal,
    VoteAndProposal,
}

impl RecoveryFenceReason {
    pub fn is_fenced(self) -> bool {
        !matches!(self, Self::None)
    }
}

fn refusal_for(proposal: bool, reason: impl std::fmt::Display) -> StorageError {
    if proposal {
        StorageError::ProposalGuardRefused(format!("proposal high-water record: {reason}"))
    } else {
        StorageError::BftVoteRegressionOrConflict(format!("BFT high-water record: {reason}"))
    }
}

fn refusal(reason: impl std::fmt::Display) -> StorageError {
    refusal_for(false, reason)
}

fn proposal_refusal(reason: impl std::fmt::Display) -> StorageError {
    refusal_for(true, reason)
}

pub(super) fn path_for(db: &Path) -> Result<PathBuf, StorageError> {
    let db = db.canonicalize().map_err(refusal)?;
    let mut name = db
        .file_name()
        .ok_or_else(|| refusal("invalid database path"))?
        .to_owned();
    if name == "wrfcoin.redb" {
        return Ok(db.with_file_name("bft_high_water.json"));
    }
    // Independent named stores may share a directory.
    name.push(".bft_high_water.json");
    Ok(db.with_file_name(name))
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Record {
    height: u64,
    block_hash: [u8; 32],
    crc32: u32,
}

impl Record {
    fn new((height, block_hash): Vote) -> Self {
        let mut checksum = crc32fast::Hasher::new();
        checksum.update(&height.to_le_bytes());
        checksum.update(&block_hash);
        Self {
            height,
            block_hash,
            crc32: checksum.finalize(),
        }
    }
}

pub(super) fn read(path: &Path, enrolled: bool) -> Result<Option<Vote>, StorageError> {
    read_labeled(path, enrolled, false)
}

fn read_labeled(
    path: &Path,
    enrolled: bool,
    proposal: bool,
) -> Result<Option<Vote>, StorageError> {
    let err = |reason: String| refusal_for(proposal, reason);
    match fs::symlink_metadata(path) {
        Err(e) if e.kind() == ErrorKind::NotFound && !enrolled => return Ok(None),
        Err(e) => return Err(err(e.to_string())),
        Ok(meta) if !meta.is_file() => return Err(err("expected a regular file".into())),
        Ok(_) => {},
    }
    let mut options = OpenOptions::new();
    options.read(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.custom_flags(libc::O_NOFOLLOW);
    }
    let mut bytes = Vec::new();
    options
        .open(path)
        .map_err(|e| err(e.to_string()))?
        .take(1025)
        .read_to_end(&mut bytes)
        .map_err(|e| err(e.to_string()))?;
    if bytes.len() > 1024 {
        return Err(err("oversized record".into()));
    }
    let record: Record = serde_json::from_slice(&bytes).map_err(|e| err(e.to_string()))?;
    let vote = (record.height, record.block_hash);
    if record.height == 0 || Record::new(vote).crc32 != record.crc32 {
        return Err(err("invalid height or checksum".into()));
    }
    Ok(Some(vote))
}

pub(super) fn reconcile(
    local: Option<Vote>,
    external: Option<Vote>,
) -> Result<Option<Vote>, StorageError> {
    reconcile_labeled(local, external, false)
}

fn reconcile_labeled(
    local: Option<Vote>,
    external: Option<Vote>,
    proposal: bool,
) -> Result<Option<Vote>, StorageError> {
    match (local, external) {
        (Some(a), Some(b)) if a.0 == b.0 && a.1 != b.1 => {
            Err(refusal_for(proposal, "conflicting hashes at one height"))
        },
        _ => Ok(local.max(external)),
    }
}

/// Publish before committing redb. If that commit fails, the higher file
/// remains a conservative reservation even though no signature was issued.
pub(super) fn publish(path: &Path, vote: Vote) -> Result<(), StorageError> {
    publish_labeled(path, vote, false)
}

pub(super) fn publish_proposal(path: &Path, vote: Vote) -> Result<(), StorageError> {
    publish_labeled(path, vote, true)
}

fn publish_labeled(path: &Path, vote: Vote, proposal: bool) -> Result<(), StorageError> {
    let err = |reason: String| refusal_for(proposal, reason);
    let data = serde_json::to_vec(&Record::new(vote)).map_err(|e| err(e.to_string()))?;
    // Never reuse or remove a previous attempt. A crash or failed sync
    // can leave a partial file, but only the final pathname is authoritative.
    static SEQUENCE: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    let mut options = OpenOptions::new();
    options.create_new(true).write(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    let mut collisions = 0;
    let (pending, mut file) = loop {
        let seq = SEQUENCE.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let pending = path.with_extension(format!("json.pending-{}-{seq}", std::process::id()));
        match options.open(&pending) {
            Ok(file) => break (pending, file),
            Err(error) if error.kind() == ErrorKind::AlreadyExists && collisions < 32 => {
                collisions += 1;
            },
            Err(error) => return Err(err(error.to_string())),
        }
    };
    file.write_all(&data).map_err(|e| err(e.to_string()))?;
    file.sync_all().map_err(|e| err(e.to_string()))?;
    drop(file);
    fs::rename(&pending, path).map_err(|e| err(e.to_string()))?;
    #[cfg(unix)]
    fs::File::open(
        path.parent()
            .ok_or_else(|| err("missing parent directory".into()))?,
    )
    .and_then(|dir| dir.sync_all())
    .map_err(|e| err(e.to_string()))?;
    Ok(())
}

pub(super) fn matches_block(block: &super::Block, (height, hash): Vote) -> bool {
    block.height == height && block.hash.map(<[u8; 32]>::from) == Some(hash)
}

impl Storage {
    pub(super) fn vote_records(&self) -> Result<(Option<Vote>, Option<Vote>), StorageError> {
        let txn = self.db.begin_read()?;
        let meta = txn.open_table(META_TABLE)?;
        let local = match meta.get(super::META_BFT_LAST_VOTED)? {
            Some(v) => Some(super::decode_bft_last_voted(
                &self.decrypt_value(v.value())?,
            )?),
            None => None,
        };
        let external = match &self.bft_record {
            Some(path) => read(path, meta.get(ENROLLED)?.is_some())?,
            None => None, // Offline read-only overlays describe the archive alone.
        };
        reconcile(local, external)?;
        Ok((local, external))
    }

    /// Producer startup only. Enroll the last legacy vote before resolving
    /// a signer, even if the voter never gets a chance to cast another vote.
    /// This uses the same redb writer lock as persist_bft_last_voted_sync.
    /// A stale store follows without signing until a supervised restart past
    /// the reserved height with matching archived history.
    pub fn bft_recovery_fenced(&self, tip: u64) -> Result<bool, StorageError> {
        self.bft_recovery_fence_reason(tip)
            .map(RecoveryFenceReason::is_fenced)
    }

    pub fn bft_recovery_fence_reason(&self, tip: u64) -> Result<RecoveryFenceReason, StorageError> {
        let proposal_fenced = cfg!(feature = "proposal-restore-fence")
            && self.producer_signing_guard().proposal_fenced(tip)?;
        let path = self
            .bft_record
            .as_deref()
            .ok_or_else(|| refusal("read-only archive"))?;
        let txn = self.db.begin_write()?;
        let vote_fenced = {
            let mut meta = txn.open_table(META_TABLE)?;
            let local = match meta.get(super::META_BFT_LAST_VOTED)? {
                Some(v) => Some(super::decode_bft_last_voted(
                    &self.decrypt_value(v.value())?,
                )?),
                None => None,
            };
            let enrolled = meta.get(ENROLLED)?.is_some();
            let external = read(path, enrolled)?;
            let Some(highest) = reconcile(local, external)? else {
                // Fresh store with no previous reservation.
                return Ok(if proposal_fenced {
                    RecoveryFenceReason::Proposal
                } else {
                    RecoveryFenceReason::None
                });
            };
            let height = highest.0;
            if height == 0 {
                return Err(refusal("invalid legacy vote height"));
            }
            if external != Some(highest) {
                publish(path, highest)?;
            }
            // Also mark a restored pre-enrollment database when an external
            // reservation survives. Never copy that reservation into the old
            // vote slot: doing so would erase evidence that this is a restore.
            if !enrolled {
                meta.insert(ENROLLED, &[1u8][..])?;
            }
            if local == Some(highest) {
                tip < height
            } else if tip <= height {
                true
            } else {
                let blocks = txn.open_table(super::BLOCKS_TABLE)?;
                let matches = match blocks.get(height)? {
                    None => false,
                    Some(raw) => {
                        let block: super::Block =
                            bincode::deserialize(&self.decrypt_value(raw.value())?)
                                .map_err(|_| refusal("invalid archived block"))?;
                        matches_block(&block, highest)
                    },
                };
                !matches
            }
        };
        txn.commit()?;
        Ok(match (vote_fenced, proposal_fenced) {
            (false, false) => RecoveryFenceReason::None,
            (true, false) => RecoveryFenceReason::Vote,
            (false, true) => RecoveryFenceReason::Proposal,
            (true, true) => RecoveryFenceReason::VoteAndProposal,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn legacy_vote(db: &Storage, height: u64, hash: [u8; 32]) {
        let txn = db.db.begin_write().unwrap();
        {
            let mut meta = txn.open_table(META_TABLE).unwrap();
            let mut bytes = height.to_le_bytes().to_vec();
            bytes.extend_from_slice(&hash);
            meta.insert(super::super::META_BFT_LAST_VOTED, bytes.as_slice())
                .unwrap();
        }
        txn.commit().unwrap();
    }

    #[tokio::test]
    async fn legacy_vote_is_protected_before_any_new_vote() {
        use crate::db::backup::{create_backup, restore_native_store_from_backup};

        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("wrfcoin.redb");
        let backup = dir.path().join("old.redb");
        let db = Storage::open(&path, 100).unwrap();
        legacy_vote(&db, 10, [10; 32]);
        drop(db);
        create_backup(&path, &backup).unwrap();
        let db = Storage::open(&path, 100).unwrap();
        legacy_vote(&db, 15, [15; 32]);
        drop(db);
        let file = path_for(&path).unwrap();
        let db = Storage::open(&path, 100).unwrap();
        assert!(!file.exists());
        assert!(!db.bft_recovery_fenced(15).unwrap());
        drop(db);

        // No vote is cast between upgrade and restore.
        restore_native_store_from_backup(&backup, &path).unwrap();
        let recovered = Storage::open(&path, 100).unwrap();
        assert!(recovered.bft_recovery_fenced(10).unwrap());
        assert_eq!(
            recovered.load_bft_last_voted().unwrap(),
            Some((15, [15; 32]))
        );
        assert!(
            recovered
                .persist_bft_last_voted(15, [16; 32])
                .await
                .is_err()
        );
        fs::remove_file(file).unwrap();
        assert!(recovered.bft_recovery_fenced(15).is_err());
    }

    #[test]
    fn legacy_enrollment_preserves_interrupted_staging_file() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("wrfcoin.redb");
        let db = Storage::open(&path, 100).unwrap();
        legacy_vote(&db, 15, [15; 32]);
        let pending = path_for(&path).unwrap().with_extension("json.pending");
        fs::write(&pending, b"interrupted").unwrap();
        assert!(!db.bft_recovery_fenced(15).unwrap());
        assert_eq!(fs::read(pending).unwrap(), b"interrupted");
        assert_eq!(
            read(&path_for(&path).unwrap(), true).unwrap(),
            Some((15, [15; 32]))
        );
    }

    #[tokio::test]
    async fn enrolled_store_refuses_missing_corrupt_and_conflicting_records() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("wrfcoin.redb");
        let db = Storage::open(&path, 100).unwrap();
        let file = path_for(&path).unwrap();
        db.persist_bft_last_voted(15, [1; 32]).await.unwrap();
        assert!(!db.bft_recovery_fenced(15).unwrap());
        fs::remove_file(&file).unwrap();
        assert!(db.load_bft_last_voted().is_err());
        assert!(db.persist_bft_last_voted(16, [2; 32]).await.is_err());
        fs::write(&file, b"{").unwrap();
        assert!(db.bft_recovery_fenced(20).is_err());
        let mut damaged = Record::new((15, [1; 32]));
        damaged.height -= 1;
        fs::write(&file, serde_json::to_vec(&damaged).unwrap()).unwrap();
        assert!(db.load_bft_last_voted().is_err());
        publish(&file, (15, [2; 32])).unwrap();
        assert!(db.load_bft_last_voted().is_err());
        assert!(db.persist_bft_last_voted(16, [3; 32]).await.is_err());
    }

    #[tokio::test]
    async fn interrupted_publication_retries_without_discarding_evidence() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("chain.redb");
        let db = Storage::open(&path, 100).unwrap();
        let file = path_for(&path).unwrap();
        let old_pending = file.with_extension("json.pending");
        fs::write(&old_pending, b"incomplete").unwrap();
        db.persist_bft_last_voted(1, [1; 32]).await.unwrap();
        assert_eq!(fs::read(&old_pending).unwrap(), b"incomplete");
        drop(db);
        let archive = Storage::open_read_only(&path).unwrap();
        assert!(archive.persist_bft_last_voted(2, [2; 32]).await.is_err());
        assert_eq!(read(&file, true).unwrap(), Some((1, [1; 32])));
    }

    #[test]
    fn failed_rename_leaves_unique_evidence_and_next_publish_succeeds() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("bft_high_water.json");
        // A directory in place of the destination forces rename to fail
        // after writing and syncing the staging record.
        fs::create_dir(&file).unwrap();
        assert!(publish(&file, (10, [10; 32])).is_err());
        let pending = fs::read_dir(dir.path())
            .unwrap()
            .map(|entry| entry.unwrap().path())
            .find(|path| path.is_file())
            .unwrap();
        fs::remove_dir(&file).unwrap();
        publish(&file, (11, [11; 32])).unwrap();
        assert_eq!(read(&file, true).unwrap(), Some((11, [11; 32])));
        assert_eq!(read(&pending, true).unwrap(), Some((10, [10; 32])));
    }

    #[tokio::test]
    async fn conflicting_recovered_branch_stays_fenced_beyond_vote() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("chain.redb");
        let mut db = Storage::open(&path, 100).unwrap();
        publish(&path_for(&path).unwrap(), (1, [1; 32])).unwrap();
        let mut parent = super::super::Hash::default();
        for h in 1..=2 {
            let mut block = super::super::Block::new(1, parent, vec![], 1, h);
            parent = block.calculate_hash();
            block.set_hash(parent);
            db.persist_block(block, vec![], None).await.unwrap();
        }
        assert!(db.bft_recovery_fenced(2).unwrap());
        assert!(db.persist_bft_last_voted(2, parent.into()).await.is_err());
    }
}

pub(super) const PROPOSAL_ENROLLED: &str = "proposal_high_water_v1";

pub(super) fn proposal_path(vote: &Path) -> PathBuf {
    vote.with_extension("proposal.json")
}

impl super::StorageProducerSigningGuard {
    pub(super) fn proposal_records(
        &self,
        meta: &impl ReadableTable<&'static str, &'static [u8]>,
    ) -> Result<(Option<Vote>, Option<Vote>), StorageError> {
        let local = match meta.get(super::META_PRODUCER_LAST_SIGNED)? {
            Some(raw) => {
                let decrypted = super::decrypt_value(self.encryption.as_ref(), raw.value())?;
                if cfg!(feature = "proposal-restore-fence") {
                    Some(super::decode_high_water_pair(
                        super::META_PRODUCER_LAST_SIGNED,
                        &decrypted,
                    )?)
                } else {
                    Some(super::decode_bft_last_voted(&decrypted)?)
                }
            },
            None => None,
        };
        if !cfg!(feature = "proposal-restore-fence") {
            return Ok((local, None));
        }
        if matches!(local, Some((0, _))) {
            return Err(proposal_refusal("invalid proposal height"));
        }
        let external = match &self.record {
            Some(path) => read_labeled(
                path,
                meta.get(PROPOSAL_ENROLLED)?.is_some(),
                true,
            )?,
            None => None,
        };
        reconcile_labeled(local, external, true)?;
        Ok((local, external))
    }

    // A proposal digest is not a block hash. Never clear an external lead
    // from tip progress alone or silently promote it into the local slot.
    fn proposal_fenced(&self, tip: u64) -> Result<bool, StorageError> {
        let path = self
            .record
            .as_deref()
            .ok_or_else(|| proposal_refusal("read-only archive"))?;
        let txn = self.db.begin_write()?;
        let fenced = {
            let mut meta = txn.open_table(META_TABLE)?;
            let (local, external) = self.proposal_records(&meta)?;
            let Some(highest) = local.max(external) else {
                return Ok(false);
            };
            if external != Some(highest) {
                publish_proposal(path, highest)?;
            }
            if meta.get(PROPOSAL_ENROLLED)?.is_none() {
                meta.insert(PROPOSAL_ENROLLED, &[1u8][..])?;
            }
            external > local || tip < highest.0
        };
        txn.commit()?;
        Ok(fenced)
    }
}

#[cfg(all(test, feature = "proposal-restore-fence"))]
mod restore_tests {
    use super::*;
    use crate::db::backup::{create_backup, restore_native_store_from_backup};
    use wrfcoin_shared_protocol::consensus::block_producer_auth::ProducerSigningGuard;

    #[test]
    fn proposal_only_restore_blocks_conflict_and_catch_up() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("wrfcoin.redb");
        let backup = dir.path().join("old.redb");
        let db = Storage::open(&path, 100).unwrap();
        db.producer_signing_guard().reserve(7, [7; 32]).unwrap();
        drop(db);
        create_backup(&path, &backup).unwrap();
        let db = Storage::open(&path, 100).unwrap();
        db.producer_signing_guard().reserve(8, [8; 32]).unwrap();
        drop(db);
        restore_native_store_from_backup(&backup, &path).unwrap();
        let db = Storage::open(&path, 100).unwrap();
        let guard = db.producer_signing_guard();
        assert!(guard.reserve(8, [9; 32]).is_err());
        assert_eq!(db.load_bft_last_voted().unwrap(), None);
        assert_eq!(guard.last().unwrap(), Some((8, [8; 32])));
        for tip in [7, 8, 9] {
            assert!(db.bft_recovery_fenced(tip).unwrap());
        }
        assert!(guard.reserve(9, [9; 32]).is_err());
    }

    #[test]
    fn truncated_local_history_refuses_startup() {
        for key in [
            super::super::META_BFT_LAST_VOTED,
            super::super::META_PRODUCER_LAST_SIGNED,
        ] {
            let dir = tempfile::tempdir().unwrap();
            let db = Storage::open(&dir.path().join("chain.redb"), 100).unwrap();
            assert!(!db.bft_recovery_fenced(0).unwrap());
            let txn = db.db.begin_write().unwrap();
            txn.open_table(META_TABLE)
                .unwrap()
                .insert(key, &[1u8][..])
                .unwrap();
            txn.commit().unwrap();
            assert!(db.bft_recovery_fenced(1).is_err());
        }
    }

    #[tokio::test]
    async fn paired_rollback_loses_both_newer_reservations() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("wrfcoin.redb");
        let backup = dir.path().join("old.redb");
        let mut db = Storage::open(&path, 100).unwrap();
        let vote = path_for(&path).unwrap();
        let proposal = proposal_path(&vote);
        let mut block = super::super::Block::new(1, Default::default(), vec![], 1, 1);
        let hash = block.calculate_hash();
        block.set_hash(hash);
        db.persist_block(block, vec![], None).await.unwrap();
        db.persist_bft_last_voted(1, hash.into()).await.unwrap();
        let first = hash;
        db.producer_signing_guard().reserve(1, [2; 32]).unwrap();
        drop(db);
        create_backup(&path, &backup).unwrap();
        let saved = [fs::read(&vote).unwrap(), fs::read(&proposal).unwrap()];
        let mut db = Storage::open(&path, 100).unwrap();
        let mut block = super::super::Block::new(1, first, vec![], 3, 2);
        let hash = block.calculate_hash();
        block.set_hash(hash);
        db.persist_block(block, vec![], None).await.unwrap();
        db.persist_bft_last_voted(2, hash.into()).await.unwrap();
        let original = hash;
        db.producer_signing_guard().reserve(2, [4; 32]).unwrap();
        drop(db);
        restore_native_store_from_backup(&backup, &path).unwrap();
        fs::write(vote, &saved[0]).unwrap();
        fs::write(proposal, &saved[1]).unwrap();
        let mut db = Storage::open(&path, 100).unwrap();
        // Characterization only. Local state has no evidence of height two.
        assert!(!db.bft_recovery_fenced(1).unwrap());
        let mut block = super::super::Block::new(1, first, vec![], 5, 2);
        let hash = block.calculate_hash();
        block.set_hash(hash);
        db.persist_block(block, vec![], None).await.unwrap();
        db.persist_bft_last_voted(2, hash.into()).await.unwrap();
        assert_ne!(original, hash);
        db.producer_signing_guard().reserve(2, [6; 32]).unwrap();
    }

    #[tokio::test]
    async fn legacy_and_stale_files_remain_independent() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("chain.redb");
        let db = Storage::open(&path, 100).unwrap();
        let vote = path_for(&path).unwrap();
        let proposal = proposal_path(&vote);
        let txn = db.db.begin_write().unwrap();
        let mut bytes = 5u64.to_le_bytes().to_vec();
        bytes.extend_from_slice(&[2; 32]);
        txn.open_table(META_TABLE)
            .unwrap()
            .insert(super::super::META_PRODUCER_LAST_SIGNED, bytes.as_slice())
            .unwrap();
        txn.commit().unwrap();
        db.persist_bft_last_voted(5, [1; 32]).await.unwrap();
        assert!(db.bft_recovery_fenced(4).unwrap());
        for tip in [5, 6] {
            assert!(!db.bft_recovery_fenced(tip).unwrap());
            assert_eq!(read(&vote, true).unwrap(), Some((5, [1; 32])));
            assert_eq!(read(&proposal, true).unwrap(), Some((5, [2; 32])));
            publish(&vote, (3, [3; 32])).unwrap();
            publish(&proposal, (3, [4; 32])).unwrap();
        }
        assert!(db.bft_recovery_fenced(4).unwrap());
        assert_eq!(read(&vote, true).unwrap(), Some((5, [1; 32])));
        assert_eq!(read(&proposal, true).unwrap(), Some((5, [2; 32])));
    }

    #[test]
    fn proposal_damage_and_interrupted_commit_fail_closed() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("chain.redb");
        let db = Storage::open(&path, 100).unwrap();
        let proposal = proposal_path(&path_for(&path).unwrap());
        let guard = db.producer_signing_guard();
        guard.reserve(5, [2; 32]).unwrap();
        assert!(db.bft_recovery_fenced(4).unwrap());
        for damage in 0..3 {
            match damage {
                0 => fs::remove_file(&proposal).unwrap(),
                1 => fs::write(&proposal, b"{").unwrap(),
                _ => publish(&proposal, (5, [3; 32])).unwrap(),
            }
            assert!(db.bft_recovery_fenced(6).is_err());
            assert!(guard.last().is_err());
            assert!(guard.reserve(6, [4; 32]).is_err());
        }
        // Rename succeeded, redb commit did not.
        publish(&proposal, (6, [6; 32])).unwrap();
        assert!(db.bft_recovery_fenced(7).unwrap());
        assert!(guard.reserve(6, [6; 32]).is_err());
    }

    #[test]
    fn proposal_only_fence_reason_and_errors_name_proposal_record() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("chain.redb");
        let db = Storage::open(&path, 100).unwrap();
        let proposal = proposal_path(&path_for(&path).unwrap());
        let guard = db.producer_signing_guard();
        guard.reserve(5, [2; 32]).unwrap();
        assert_eq!(
            db.bft_recovery_fence_reason(4).unwrap(),
            RecoveryFenceReason::Proposal
        );
        assert_eq!(
            db.bft_recovery_fence_reason(5).unwrap(),
            RecoveryFenceReason::None
        );
        fs::write(&proposal, b"{").unwrap();
        let err = db.bft_recovery_fence_reason(6).unwrap_err().to_string();
        assert!(err.contains("proposal anti-equivocation guard refused"), "{err}");
        assert!(err.contains("proposal high-water record"), "{err}");
        assert!(!err.to_ascii_lowercase().contains("bft"), "{err}");
        assert!(!err.to_ascii_lowercase().contains("vote"), "{err}");

        // Truncated local META_PRODUCER_LAST_SIGNED must also identify only the proposal key.
        let dir2 = tempfile::tempdir().unwrap();
        let db2 = Storage::open(&dir2.path().join("chain.redb"), 100).unwrap();
        let txn = db2.db.begin_write().unwrap();
        txn.open_table(META_TABLE)
            .unwrap()
            .insert(super::super::META_PRODUCER_LAST_SIGNED, &[1u8][..])
            .unwrap();
        txn.commit().unwrap();
        let db_err = db2.bft_recovery_fence_reason(1).unwrap_err().to_string();
        assert!(db_err.contains(super::super::META_PRODUCER_LAST_SIGNED), "{db_err}");
        assert!(!db_err.to_ascii_lowercase().contains("bft"), "{db_err}");
        assert!(!db_err.to_ascii_lowercase().contains("vote"), "{db_err}");
    }

    #[tokio::test]
    async fn both_vote_and_proposal_above_tip_report_vote_and_proposal() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("chain.redb");
        let db = Storage::open(&path, 100).unwrap();
        db.persist_bft_last_voted(10, [1; 32]).await.unwrap();
        db.producer_signing_guard().reserve(10, [2; 32]).unwrap();
        assert_eq!(
            db.bft_recovery_fence_reason(9).unwrap(),
            RecoveryFenceReason::VoteAndProposal
        );
    }

    #[test]
    fn identical_repeat_reservation_does_not_rewrite_agreeing_record() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("chain.redb");
        let db = Storage::open(&path, 100).unwrap();
        let proposal = proposal_path(&path_for(&path).unwrap());
        let guard = db.producer_signing_guard();
        guard.reserve(5, [2; 32]).unwrap();
        let bytes_before = fs::read(&proposal).unwrap();
        #[cfg(unix)]
        let ino_before = {
            use std::os::unix::fs::MetadataExt;
            fs::metadata(&proposal).unwrap().ino()
        };
        guard.reserve(5, [2; 32]).unwrap();
        assert_eq!(fs::read(&proposal).unwrap(), bytes_before);
        #[cfg(unix)]
        {
            use std::os::unix::fs::MetadataExt;
            assert_eq!(fs::metadata(&proposal).unwrap().ino(), ino_before);
        }
    }
}
