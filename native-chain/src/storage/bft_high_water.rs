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
    let pending = path.with_extension("json.pending");
    let mut options = OpenOptions::new();
    options.create_new(true).write(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    let mut file = options.open(&pending).map_err(refusal)?;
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

    /// A stale store can follow the network, but must not load a producer
    /// signer on this boot. Re-entry requires a restart beyond the fence and
    /// the same archived block at the reserved height.
    pub fn bft_recovery_fenced(&self, tip: u64) -> Result<bool, StorageError> {
        let (local, external) = self.vote_records()?;
        let Some(highest) = local.max(external) else {
            return Ok(false);
        };
        let height = highest.0;
        if local == Some(highest) {
            return Ok(tip < height);
        }
        if tip <= height {
            return Ok(true);
        }
        let blocks = self.load_blocks_range(height, height)?;
        Ok(!matches!(blocks.as_slice(), [block] if matches_block(block, highest)))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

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
    async fn publication_failure_and_read_only_handles_never_advance() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("chain.redb");
        let db = Storage::open(&path, 100).unwrap();
        let file = path_for(&path).unwrap();
        fs::write(file.with_extension("json.pending"), b"incomplete").unwrap();
        assert!(db.persist_bft_last_voted(1, [1; 32]).await.is_err());
        assert_eq!(db.load_bft_last_voted().unwrap(), None);
        drop(db);
        let archive = Storage::open_read_only(&path).unwrap();
        assert!(archive.persist_bft_last_voted(1, [1; 32]).await.is_err());
        assert!(!file.exists());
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
