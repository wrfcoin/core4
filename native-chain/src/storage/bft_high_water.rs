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

fn refusal(reason: impl std::fmt::Display) -> StorageError {
    StorageError::BftVoteRegressionOrConflict(format!("BFT high-water record: {reason}"))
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
    match fs::symlink_metadata(path) {
        Err(e) if e.kind() == ErrorKind::NotFound && !enrolled => return Ok(None),
        Err(e) => return Err(refusal(e)),
        Ok(meta) if !meta.is_file() => return Err(refusal("expected a regular file")),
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
        .map_err(refusal)?
        .take(1025)
        .read_to_end(&mut bytes)
        .map_err(refusal)?;
    if bytes.len() > 1024 {
        return Err(refusal("oversized record"));
    }
    let record: Record = serde_json::from_slice(&bytes).map_err(refusal)?;
    let vote = (record.height, record.block_hash);
    if record.height == 0 || Record::new(vote).crc32 != record.crc32 {
        return Err(refusal("invalid height or checksum"));
    }
    Ok(Some(vote))
}

pub(super) fn reconcile(
    local: Option<Vote>,
    external: Option<Vote>,
) -> Result<Option<Vote>, StorageError> {
    match (local, external) {
        (Some(a), Some(b)) if a.0 == b.0 && a.1 != b.1 => {
            Err(refusal("conflicting hashes at one height"))
        },
        _ => Ok(local.max(external)),
    }
}

/// Publish before committing redb. If that commit fails, the higher file
/// remains a conservative reservation even though no signature was issued.
pub(super) fn publish(path: &Path, vote: Vote) -> Result<(), StorageError> {
    let data = serde_json::to_vec(&Record::new(vote)).map_err(refusal)?;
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
            Err(error) => return Err(refusal(error)),
        }
    };
    file.write_all(&data).map_err(refusal)?;
    file.sync_all().map_err(refusal)?;
    drop(file);
    fs::rename(&pending, path).map_err(refusal)?;
    #[cfg(unix)]
    fs::File::open(
        path.parent()
            .ok_or_else(|| refusal("missing parent directory"))?,
    )
    .and_then(|dir| dir.sync_all())
    .map_err(refusal)?;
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
        let path = self
            .bft_record
            .as_deref()
            .ok_or_else(|| refusal("read-only archive"))?;
        let txn = self.db.begin_write()?;
        let fence = {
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
                return Ok(false);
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
        Ok(fence)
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
