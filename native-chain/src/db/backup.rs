//! Backup and restore for the redb-backed storage layer.
//!
//! # Strategy
//!
//! redb does not expose a built-in checkpoint-copy API (unlike RocksDB).
//! The backup strategy therefore works at the file level:
//!
//! 1. **Quiesced copy** (`create_backup`): the caller must ensure no write
//!    transaction is active while the copy runs.  In practice, call
//!    [`Storage::force_checkpoint`] first so the WAL is flushed, then
//!    let the node pause writes briefly.  The copy is performed with
//!    `std::fs::copy`, which is atomic on most platforms (copy-then-rename
//!    within the same filesystem).
//!
//! 2. **Restore** (`restore_from_backup`): copy the backup file to the
//!    destination path, then open a [`redb::Database`] on it to verify
//!    the file is well-formed.
//!
//! # Production notes
//!
//! - The backup contains only the database. It excludes the BFT vote
//!   high-water file and cannot authorize validator recovery. Restore for
//!   observation with signing disabled. See docs/security/DISASTER_RECOVERY.md.
//! - Encryption: if the source database uses storage encryption, the backup
//!   retains the same ciphertext.  The same `WRFCOIN_STORAGE_ENCRYPTION_KEY`
//!   must be available on the restore host.
//! - For live, online backups consider taking a filesystem-level snapshot
//!   (LVM, ZFS, BTRFS) instead of quiescing writes.

use std::path::{Path, PathBuf};
use thiserror::Error;

// ---------------------------------------------------------------------------
// Error type
// ---------------------------------------------------------------------------

#[derive(Debug, Error)]
pub enum BackupError {
    #[error("I/O error during backup operation: {0}")]
    Io(#[from] std::io::Error),
    #[error("source path does not exist: {path}")]
    SourceNotFound { path: PathBuf },
    #[error("destination parent directory does not exist: {path}")]
    DestParentMissing { path: PathBuf },
    #[error("backup verification failed — restored file is not a valid redb database: {0}")]
    VerificationFailed(String),
    #[error("source and destination are the same file: {path}")]
    SameFile { path: PathBuf },
}

// ---------------------------------------------------------------------------
// Public API
// ---------------------------------------------------------------------------

/// Refuse when `src` and `dest` resolve to the same file (including aliases
/// such as `./x`, symlinks and hard links), which `std::fs::copy` would truncate.
fn refuse_same_file(src: &Path, dest: &Path) -> Result<(), BackupError> {
    let Ok(dest_meta) = std::fs::metadata(dest) else {
        return Ok(()); // dest does not exist yet
    };
    let src_meta = std::fs::metadata(src)?;
    #[cfg(unix)]
    let same = {
        use std::os::unix::fs::MetadataExt;
        src_meta.dev() == dest_meta.dev() && src_meta.ino() == dest_meta.ino()
    };
    #[cfg(not(unix))]
    let same = match (src.canonicalize(), dest.canonicalize()) {
        (Ok(a), Ok(b)) => a == b,
        _ => false,
    };
    let _ = (&src_meta, &dest_meta);
    if same {
        return Err(BackupError::SameFile {
            path: dest.to_path_buf(),
        });
    }
    Ok(())
}

/// Process-wide counter that makes staging names unique without a clock.
static STAGING_SEQ: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

/// Removes the staging file on drop unless it was published.
struct StagingGuard(Option<PathBuf>);

impl Drop for StagingGuard {
    fn drop(&mut self) {
        if let Some(p) = self.0.take() {
            let _ = std::fs::remove_file(p);
        }
    }
}

/// Verification mode run against the staged copy before atomic publish.
#[derive(Clone, Copy)]
enum VerifyMode {
    /// Skip redb inspection (used by [`create_backup`]).
    None,
    /// Legacy generic redb check (used by [`restore_from_backup`]).
    GenericRedb,
    /// Generic redb check plus read-only table-shape check for the four tables
    /// created by `Storage::open` in `native-chain/src/storage.rs`
    /// (used by [`restore_native_store_from_backup`]).
    NativeStoreSchema,
}

/// Exact table definitions created unconditionally by `Storage::open` /
/// `Storage::open_with_encryption` in `native-chain/src/storage.rs`.
///
/// NOTE: `node_receipt_archive_v1` (`TableDefinition<&[u8], &[u8]>`) is opened
/// lazily outside `Storage::open` and is therefore not required here.
const NATIVE_BLOCKS_TABLE: redb::TableDefinition<u64, &[u8]> =
    redb::TableDefinition::new("blocks");
const NATIVE_CHECKPOINTS_TABLE: redb::TableDefinition<u64, &[u8]> =
    redb::TableDefinition::new("checkpoints");
const NATIVE_WAL_TABLE: redb::TableDefinition<u64, &[u8]> = redb::TableDefinition::new("wal");
const NATIVE_META_TABLE: redb::TableDefinition<&str, &[u8]> = redb::TableDefinition::new("meta");

/// Sanitize a `redb::TableError` so typed failures never echo payload contents.
fn describe_table_error(name: &str, err: redb::TableError) -> String {
    match err {
        redb::TableError::TableDoesNotExist(_) => {
            format!("required native store table '{name}' is missing")
        },
        redb::TableError::TableTypeMismatch { .. } => {
            format!("required native store table '{name}' has unexpected key or value type")
        },
        redb::TableError::TableIsMultimap(_) => {
            format!("required native store table '{name}' must not be a multimap")
        },
        _ => format!("required native store table '{name}' failed schema check"),
    }
}

/// Validate that the staged redb database contains all four tables created by
/// `Storage::open` with their exact key and value types using a read-only
/// transaction (never creates missing tables).
fn verify_native_store_tables(read_txn: &redb::ReadTransaction) -> Result<(), String> {
    read_txn
        .open_table(NATIVE_BLOCKS_TABLE)
        .map_err(|e| describe_table_error("blocks", e))?;
    read_txn
        .open_table(NATIVE_CHECKPOINTS_TABLE)
        .map_err(|e| describe_table_error("checkpoints", e))?;
    read_txn
        .open_table(NATIVE_WAL_TABLE)
        .map_err(|e| describe_table_error("wal", e))?;
    read_txn
        .open_table(NATIVE_META_TABLE)
        .map_err(|e| describe_table_error("meta", e))?;
    Ok(())
}

/// Copy `src` to a new staging file in `dest`'s directory (same filesystem),
/// flush it, optionally verify it as a redb database, then rename it over
/// `dest` and sync the directory where supported. On any failure the staging
/// file (which this call created) is removed and `dest` is left untouched.
///
/// Order: copy -> fsync -> verify -> (re)fsync + permission clamp -> rename ->
/// directory sync. Durability limit: the directory sync runs after the rename;
/// a failure there is logged but not returned (the file is already published)
/// and it is skipped on non-Unix platforms. The rename is atomic on POSIX
/// filesystems and replace-if-exists on Windows.
fn publish_staged(src: &Path, dest: &Path, mode: VerifyMode) -> Result<(), BackupError> {
    use std::io::Write;

    let parent = match dest.parent() {
        Some(p) if !p.as_os_str().is_empty() => p.to_path_buf(),
        _ => PathBuf::from("."),
    };
    let name = dest
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_else(|| "db".to_string());
    // create_new: never reuse or clobber a file this operation does not own.
    // On Unix the staging file is created owner-only (0600) so a private source
    // or destination is never briefly readable more widely than before; the
    // final mode is clamped below, after verification. A name collision
    // (AlreadyExists) is retried with the next counter value, up to a bound.
    let (mut out, staging) = {
        let mut attempt = 0u32;
        loop {
            let seq = STAGING_SEQ.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            let candidate = parent.join(format!(".{name}.staging-{}-{seq}", std::process::id()));
            let mut opts = std::fs::OpenOptions::new();
            opts.write(true).create_new(true);
            #[cfg(unix)]
            {
                use std::os::unix::fs::OpenOptionsExt;
                opts.mode(0o600);
            }
            match opts.open(&candidate) {
                Ok(f) => break (f, candidate),
                Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists && attempt < 16 => {
                    attempt += 1;
                },
                Err(e) => return Err(e.into()),
            }
        }
    };
    // Cleanup is armed only now that this call created the staging file.
    let mut guard = StagingGuard(Some(staging.clone()));
    let mut input = std::fs::File::open(src)?;
    std::io::copy(&mut input, &mut out)?;
    out.flush()?;
    out.sync_all()?;
    drop(out);

    if !matches!(mode, VerifyMode::None) {
        // redb asserts (panics) on some truncated files instead of returning an
        // error. Contain that where unwinding is available. Under the release
        // profile (`panic = "abort"`) the process still aborts, but only after
        // staging: `dest` is untouched and only a hidden staging file remains.
        let staged = staging.clone();
        let checked = std::panic::catch_unwind(move || -> Result<(), String> {
            let db = redb::Database::open(&staged).map_err(|e| e.to_string())?;
            let read_txn = db.begin_read().map_err(|e| e.to_string())?;
            if matches!(mode, VerifyMode::NativeStoreSchema) {
                verify_native_store_tables(&read_txn)?;
            }
            Ok(())
        });
        match checked {
            Ok(Ok(())) => {},
            Ok(Err(e)) => return Err(BackupError::VerificationFailed(e)),
            Err(_) => {
                return Err(BackupError::VerificationFailed(
                    "database verification panicked (truncated or corrupt file)".to_string(),
                ))
            }
        }
    }

    // Verification (redb open) may itself write to the staging file, so flush
    // again after it and before publishing. Then clamp permissions: the
    // published file is never more permissive than the source or a
    // preexisting destination: the exact bitwise intersection, never widened
    // (a 0400 source or destination yields a 0400 result).
    {
        let f = std::fs::OpenOptions::new().write(true).open(&staging)?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::{MetadataExt, PermissionsExt};
            let mut mode = std::fs::metadata(src)?.mode() & 0o777;
            if let Ok(existing) = std::fs::metadata(dest) {
                mode &= existing.mode() & 0o777;
            }
            f.set_permissions(std::fs::Permissions::from_mode(mode))?;
        }
        f.sync_all()?;
    }

    std::fs::rename(&staging, dest)?;
    guard.0 = None; // published; nothing left to clean

    // Post-rename directory sync is best effort. If it fails the new file IS
    // already published (so we do not report failure), but its durability
    // across a crash is not guaranteed; the error is logged, not returned.
    #[cfg(unix)]
    match std::fs::File::open(&parent).and_then(|d| d.sync_all()) {
        Ok(()) => {},
        Err(e) => log::warn!(
            "published {} but directory sync failed ({e}); durability across a crash not guaranteed",
            dest.display()
        ),
    }
    Ok(())
}

/// Copy the live database file at `src` to `dest` as a point-in-time backup.
///
/// **Preconditions (caller's responsibility):**
/// - No active write transactions on the source database at the moment of copy.
///   Call [`crate::storage::Storage::force_checkpoint`] first to flush the WAL.
/// - `dest` must not be the same path as `src`.
///
/// On success, `dest` is a byte-for-byte copy of the source database file at
/// the moment of the call.
pub fn create_backup(src: &Path, dest: &Path) -> Result<BackupMeta, BackupError> {
    if !src.exists() {
        return Err(BackupError::SourceNotFound { path: src.to_path_buf() });
    }

    if let Some(parent) = dest.parent() {
        if !parent.as_os_str().is_empty() && !parent.exists() {
            return Err(BackupError::DestParentMissing { path: parent.to_path_buf() });
        }
    }

    refuse_same_file(src, dest)?;

    let src_size = std::fs::metadata(src)?.len();
    publish_staged(src, dest, VerifyMode::None)?;

    log::info!(
        "Backup created: {} -> {} ({} bytes)",
        src.display(),
        dest.display(),
        src_size
    );

    Ok(BackupMeta {
        source: src.to_path_buf(),
        destination: dest.to_path_buf(),
        size_bytes: src_size,
        created_at: std::time::SystemTime::now(),
    })
}

/// Restore a database from a backup file.
///
/// Copies `src` (backup file) to `dest` (runtime database path) and verifies
/// that the resulting file is a valid, readable redb database.
///
/// **Preconditions:**
/// - The live node must be **stopped** before calling this function.  Restoring
///   over a running database file will cause data corruption.
/// - `dest` will be **overwritten** if it already exists.
///
/// Success verifies the database file only. It grants no signing authority
/// and does not restore a producer's separate BFT reservation record.
pub fn restore_from_backup(src: &Path, dest: &Path) -> Result<RestoreMeta, BackupError> {
    restore_with_checks(src, dest, VerifyMode::GenericRedb)
}

/// Restore a native-chain store backup after verifying its redb table shape.
///
/// # Preconditions
///
/// Stop the node and close every open handle to the destination database.
/// A successful restore overwrites the existing destination.
///
/// Shares the exact staged copy, permission-clamp, atomic rename, and cleanup
/// mechanism of [`restore_from_backup`], but additionally opens a **read-only**
/// transaction on the staged candidate (never calling `Storage::open`, which
/// would create missing tables) and verifies that all four tables created by
/// `Storage::open` in `native-chain/src/storage.rs` exist with their exact key
/// and value types:
/// - `blocks`: `TableDefinition<u64, &[u8]>`
/// - `checkpoints`: `TableDefinition<u64, &[u8]>`
/// - `wal`: `TableDefinition<u64, &[u8]>`
/// - `meta`: `TableDefinition<&str, &[u8]>`
///
/// Note: `node_receipt_archive_v1` is created lazily outside `Storage::open`
/// and is intentionally not required by this check.
///
/// # Guarantees and limits
///
/// This is a **structure-only** check. Passing it proves only that the staged
/// file is a readable redb database containing the four required tables with
/// matching key/value types. It does **not** verify application state, chain
/// or network identity, state roots, arithmetic invariants, encryption keys,
/// or checkpoint/WAL payload format compatibility.
pub fn restore_native_store_from_backup(
    src: &Path,
    dest: &Path,
) -> Result<RestoreMeta, BackupError> {
    restore_with_checks(src, dest, VerifyMode::NativeStoreSchema)
}

fn restore_with_checks(
    src: &Path,
    dest: &Path,
    mode: VerifyMode,
) -> Result<RestoreMeta, BackupError> {
    if !src.exists() {
        return Err(BackupError::SourceNotFound { path: src.to_path_buf() });
    }

    refuse_same_file(src, dest)?;

    let src_size = std::fs::metadata(src)?.len();
    // Copy to a staging file next to `dest`, verify it there, and only then
    // atomically replace `dest`. A bad backup never touches the existing `dest`.
    publish_staged(src, dest, mode)?;

    log::info!(
        "Restore complete: {} -> {} ({} bytes, verified OK)",
        src.display(),
        dest.display(),
        src_size
    );

    Ok(RestoreMeta {
        source: src.to_path_buf(),
        destination: dest.to_path_buf(),
        size_bytes: src_size,
        restored_at: std::time::SystemTime::now(),
    })
}

// ---------------------------------------------------------------------------
// Metadata types
// ---------------------------------------------------------------------------

/// Information about a successfully created backup.
#[derive(Debug)]
pub struct BackupMeta {
    pub source: PathBuf,
    pub destination: PathBuf,
    /// Byte size of the backup file.
    pub size_bytes: u64,
    pub created_at: std::time::SystemTime,
}

/// Information about a successful restore operation.
#[derive(Debug)]
pub struct RestoreMeta {
    pub source: PathBuf,
    pub destination: PathBuf,
    /// Byte size of the restored file.
    pub size_bytes: u64,
    pub restored_at: std::time::SystemTime,
}

// ---------------------------------------------------------------------------
// Integration tests
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;
    use redb::{Database, TableDefinition};

    const TEST_TABLE: TableDefinition<&str, &str> = TableDefinition::new("test_data");

    /// Helper: create a small redb database at `path` with one record.
    fn create_test_db(path: &Path) {
        let db = Database::create(path).expect("create db");
        let txn = db.begin_write().expect("begin write");
        {
            let mut table = txn.open_table(TEST_TABLE).expect("open table");
            table.insert("key", "value").expect("insert");
        }
        txn.commit().expect("commit");
    }

    fn tmp_path(suffix: &str) -> PathBuf {
        std::env::temp_dir().join(format!(
            "wrfcoin_backup_test_{}_{}.redb",
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap_or_default()
                .subsec_nanos(),
            suffix,
        ))
    }

    /// Create a database, back it up, and verify the backup file exists and
    /// the returned metadata looks correct.
    #[test]
    fn test_create_backup_produces_valid_file() {
        let src = tmp_path("src");
        let dest = tmp_path("dest");
        create_test_db(&src);

        let meta = create_backup(&src, &dest).expect("backup should succeed");
        assert!(dest.exists(), "backup file must exist");
        assert!(meta.size_bytes > 0, "backup size must be non-zero");
        assert_eq!(meta.source, src);
        assert_eq!(meta.destination, dest);

        // Cleanup
        let _ = std::fs::remove_file(&src);
        let _ = std::fs::remove_file(&dest);
    }

    /// Back up a database with data, restore it to a new path, then verify
    /// the restored database is readable and contains the expected record.
    #[test]
    fn test_backup_restore_round_trip() {
        let src = tmp_path("src_rt");
        let backup = tmp_path("backup_rt");
        let restored = tmp_path("restored_rt");

        create_test_db(&src);
        create_backup(&src, &backup).expect("backup");
        let restore_meta = restore_from_backup(&backup, &restored).expect("restore");

        assert!(restored.exists(), "restored file must exist");
        assert!(restore_meta.size_bytes > 0);

        // Verify the restored database is readable and has correct data.
        let db = Database::open(&restored).expect("open restored db");
        let txn = db.begin_read().expect("read txn");
        let table = txn.open_table(TEST_TABLE).expect("open table");
        let val = table.get("key").expect("get").expect("value present");
        assert_eq!(val.value(), "value", "restored data should match original");

        // Cleanup
        let _ = std::fs::remove_file(&src);
        let _ = std::fs::remove_file(&backup);
        let _ = std::fs::remove_file(&restored);
    }

    /// Attempt to restore from a non-existent backup file; expect an error.
    #[test]
    fn test_restore_from_missing_src_returns_error() {
        let missing = std::path::Path::new("/tmp/wrfcoin_definitely_does_not_exist.redb");
        let dest = tmp_path("dest_missing");
        let result = restore_from_backup(missing, &dest);
        assert!(result.is_err(), "restore of missing file should fail");
    }

    /// Attempt to back up from a non-existent source; expect an error.
    #[test]
    fn test_backup_from_missing_src_returns_error() {
        let missing = std::path::Path::new("/tmp/wrfcoin_definitely_does_not_exist.redb");
        let dest = tmp_path("dest_missing_backup");
        let result = create_backup(missing, &dest);
        assert!(result.is_err(), "backup of missing file should fail");
    }

    // ---- preserve the last valid backup destination ----

    fn tmp_dir(tag: &str) -> PathBuf {
        let d = tmp_path(tag).with_extension("d");
        std::fs::create_dir_all(&d).unwrap();
        d
    }

    fn dir_names(d: &Path) -> Vec<String> {
        let mut v: Vec<String> = std::fs::read_dir(d)
            .unwrap()
            .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
            .collect();
        v.sort();
        v
    }

    fn assert_readable(path: &Path) {
        let db = Database::open(path).expect("dest must stay a readable redb db");
        let txn = db.begin_read().unwrap();
        let t = txn.open_table(TEST_TABLE).unwrap();
        assert_eq!(t.get("key").unwrap().unwrap().value(), "value");
    }

    #[test]
    fn restore_corrupt_src_keeps_existing_dest_byte_identical() {
        let d = tmp_dir("a2_corrupt");
        let dest = d.join("live.redb");
        create_test_db(&dest);
        let before = std::fs::read(&dest).unwrap();
        let bad = d.join("bad.redb");
        std::fs::write(&bad, b"this is not a redb database at all").unwrap();

        let err = restore_from_backup(&bad, &dest).unwrap_err();
        assert!(matches!(err, BackupError::VerificationFailed(_)), "{err:?}");
        assert_eq!(std::fs::read(&dest).unwrap(), before, "dest bytes changed");
        assert_readable(&dest);
        assert_eq!(dir_names(&d), vec!["bad.redb", "live.redb"], "staging leaked");
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn restore_truncated_src_keeps_existing_dest() {
        let d = tmp_dir("a2_trunc");
        let dest = d.join("live.redb");
        create_test_db(&dest);
        let before = std::fs::read(&dest).unwrap();
        let good = d.join("good.redb");
        create_test_db(&good);
        let bytes = std::fs::read(&good).unwrap();
        let trunc = d.join("trunc.redb");
        std::fs::write(&trunc, &bytes[..bytes.len() / 3]).unwrap();

        assert!(restore_from_backup(&trunc, &dest).is_err());
        assert_eq!(std::fs::read(&dest).unwrap(), before);
        assert_readable(&dest);
        assert_eq!(dir_names(&d), vec!["good.redb", "live.redb", "trunc.redb"]);
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn restore_valid_src_replaces_existing_dest() {
        let d = tmp_dir("a2_ok");
        let dest = d.join("live.redb");
        {
            let db = Database::create(&dest).unwrap();
            let txn = db.begin_write().unwrap();
            {
                let mut t = txn.open_table(TEST_TABLE).unwrap();
                t.insert("key", "OLD").unwrap();
            }
            txn.commit().unwrap();
        }
        let good = d.join("good.redb");
        create_test_db(&good);
        restore_from_backup(&good, &dest).expect("restore");
        assert_readable(&dest);
        assert_eq!(std::fs::read(&dest).unwrap(), std::fs::read(&good).unwrap());
        assert_eq!(dir_names(&d), vec!["good.redb", "live.redb"], "staging leaked");
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn restore_same_file_is_refused_and_leaves_it_intact() {
        let d = tmp_dir("a2_same");
        let f = d.join("live.redb");
        create_test_db(&f);
        let before = std::fs::read(&f).unwrap();
        assert!(restore_from_backup(&f, &f).is_err());
        assert_eq!(std::fs::read(&f).unwrap(), before);
        assert_readable(&f);
        // same file through a different spelling of the path
        let alias = d.join(".").join("live.redb");
        assert!(restore_from_backup(&f, &alias).is_err());
        assert_eq!(std::fs::read(&f).unwrap(), before);
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn restore_publish_failure_keeps_dest_and_cleans_staging() {
        // dest is a non-empty directory: the final rename cannot succeed.
        let d = tmp_dir("a2_rename");
        let good = d.join("good.redb");
        create_test_db(&good);
        let dest = d.join("dest_is_dir");
        std::fs::create_dir(&dest).unwrap();
        std::fs::write(dest.join("keep"), b"x").unwrap();
        assert!(restore_from_backup(&good, &dest).is_err());
        assert_eq!(std::fs::read(dest.join("keep")).unwrap(), b"x");
        assert_eq!(dir_names(&d), vec!["dest_is_dir", "good.redb"], "staging leaked");
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn backup_same_file_is_refused_and_leaves_it_intact() {
        let d = tmp_dir("a2_bsame");
        let f = d.join("live.redb");
        create_test_db(&f);
        let before = std::fs::read(&f).unwrap();
        assert!(create_backup(&f, &f).is_err());
        assert_eq!(std::fs::read(&f).unwrap(), before);
        assert_readable(&f);
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn backup_publish_failure_keeps_previous_backup_and_cleans_staging() {
        let d = tmp_dir("a2_bfail");
        let src = d.join("src.redb");
        create_test_db(&src);
        // destination exists as a non-empty directory: publish must fail cleanly.
        let dest = d.join("backup_is_dir");
        std::fs::create_dir(&dest).unwrap();
        std::fs::write(dest.join("keep"), b"x").unwrap();
        assert!(create_backup(&src, &dest).is_err());
        assert_eq!(std::fs::read(dest.join("keep")).unwrap(), b"x");
        assert_eq!(dir_names(&d), vec!["backup_is_dir", "src.redb"], "staging leaked");
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn backup_over_existing_backup_replaces_it_whole() {
        let d = tmp_dir("a2_brepl");
        let src = d.join("src.redb");
        create_test_db(&src);
        let dest = d.join("backup.redb");
        std::fs::write(&dest, b"stale").unwrap();
        create_backup(&src, &dest).unwrap();
        assert_eq!(std::fs::read(&dest).unwrap(), std::fs::read(&src).unwrap());
        assert_eq!(dir_names(&d), vec!["backup.redb", "src.redb"]);
        let _ = std::fs::remove_dir_all(&d);
    }

    #[cfg(unix)]
    mod perms {
        use super::*;
        use std::os::unix::fs::PermissionsExt;

        fn mode(p: &Path) -> u32 {
            std::fs::metadata(p).unwrap().permissions().mode() & 0o777
        }
        fn set(p: &Path, m: u32) {
            std::fs::set_permissions(p, std::fs::Permissions::from_mode(m)).unwrap();
        }

        #[test]
        fn private_source_and_private_dest_stay_0600() {
            let d = tmp_dir("a2_perm_restore");
            let src = d.join("backup.redb");
            create_test_db(&src);
            set(&src, 0o600);
            let dest = d.join("live.redb");
            create_test_db(&dest);
            set(&dest, 0o600);
            restore_from_backup(&src, &dest).unwrap();
            assert_eq!(mode(&dest), 0o600, "restored dest must stay private");
            let _ = std::fs::remove_dir_all(&d);
        }

        #[test]
        fn published_mode_never_wider_than_source_or_existing_dest() {
            let d = tmp_dir("a2_perm_clamp");
            let src = d.join("backup.redb");
            create_test_db(&src);
            set(&src, 0o644);
            let dest = d.join("live.redb");
            create_test_db(&dest);
            set(&dest, 0o600);
            restore_from_backup(&src, &dest).unwrap();
            assert_eq!(mode(&dest), 0o600, "existing 0600 dest must not widen");

            // private source, wide pre-existing dest -> source bound applies
            set(&src, 0o600);
            set(&dest, 0o644);
            restore_from_backup(&src, &dest).unwrap();
            assert_eq!(mode(&dest), 0o600, "0600 source must not become wider");
            let _ = std::fs::remove_dir_all(&d);
        }

        #[test]
        fn read_only_source_or_dest_is_not_widened() {
            let d = tmp_dir("a2_perm_ro");
            let src = d.join("backup.redb");
            create_test_db(&src);
            set(&src, 0o400);
            let dest = d.join("live.redb");
            create_test_db(&dest);
            set(&dest, 0o600);
            restore_from_backup(&src, &dest).unwrap();
            assert_eq!(mode(&dest), 0o400, "0400 source must give exactly 0400");

            set(&src, 0o600);
            set(&dest, 0o400);
            restore_from_backup(&src, &dest).unwrap();
            assert_eq!(mode(&dest), 0o400, "0400 dest must stay exactly 0400");

            // backup (no verification path) of a read-only source
            set(&src, 0o400);
            let out = d.join("copy.redb");
            create_backup(&src, &out).unwrap();
            assert_eq!(mode(&out), 0o400);
            let _ = std::fs::remove_dir_all(&d);
        }

        #[test]
        fn create_backup_of_private_source_is_private() {
            let d = tmp_dir("a2_perm_backup");
            let src = d.join("src.redb");
            create_test_db(&src);
            set(&src, 0o600);
            let dest = d.join("backup.redb");
            create_backup(&src, &dest).unwrap();
            assert_eq!(mode(&dest), 0o600);
            let _ = std::fs::remove_dir_all(&d);
        }

        #[test]
        fn native_store_restore_clamps_permissions_on_unix() {
            let d = tmp_dir("native_restore_perm_native");
            let src = d.join("src.redb");
            create_native_store_db(&src, Some("perm-marker"));
            set(&src, 0o644);
            let dest = d.join("dest.redb");
            create_native_store_db(&dest, Some("dest-sentinel"));
            set(&dest, 0o600);
            restore_native_store_from_backup(&src, &dest).unwrap();
            assert_eq!(mode(&dest), 0o600);

            set(&src, 0o400);
            set(&dest, 0o600);
            restore_native_store_from_backup(&src, &dest).unwrap();
            assert_eq!(mode(&dest), 0o400);
            let _ = std::fs::remove_dir_all(&d);
        }
    }

    // Native store restore controls.

    fn create_native_store_db(path: &Path, marker: Option<&str>) {
        let db = Database::create(path).expect("create native store db");
        let txn = db.begin_write().expect("begin write");
        {
            let _ = txn.open_table(NATIVE_BLOCKS_TABLE).expect("blocks");
            let _ = txn.open_table(NATIVE_CHECKPOINTS_TABLE).expect("checkpoints");
            let _ = txn.open_table(NATIVE_WAL_TABLE).expect("wal");
            let mut meta = txn.open_table(NATIVE_META_TABLE).expect("meta");
            if let Some(m) = marker {
                meta.insert("marker", m.as_bytes()).expect("insert marker");
            }
        }
        txn.commit().expect("commit");
    }

    fn read_native_marker(path: &Path) -> Option<Vec<u8>> {
        let db = Database::open(path).expect("open native store db");
        let txn = db.begin_read().expect("begin read");
        let meta = txn.open_table(NATIVE_META_TABLE).expect("open meta");
        meta.get("marker").expect("get marker").map(|v| v.value().to_vec())
    }

    fn create_native_store_missing_one(path: &Path, omit: &str) {
        let db = Database::create(path).expect("create partial native db");
        let txn = db.begin_write().expect("begin write");
        {
            if omit != "blocks" {
                let _ = txn.open_table(NATIVE_BLOCKS_TABLE).expect("blocks");
            }
            if omit != "checkpoints" {
                let _ = txn.open_table(NATIVE_CHECKPOINTS_TABLE).expect("checkpoints");
            }
            if omit != "wal" {
                let _ = txn.open_table(NATIVE_WAL_TABLE).expect("wal");
            }
            if omit != "meta" {
                let mut meta = txn.open_table(NATIVE_META_TABLE).expect("meta");
                meta.insert("payload", b"SYNTH_SECRET_MARKER".as_slice()).unwrap();
            }
        }
        txn.commit().expect("commit");
    }

    #[test]
    fn native_restore_rejects_blank_unrelated_redb_and_preserves_dest_and_foreign() {
        let d = tmp_dir("native_restore_blank");
        let dest = d.join("live.redb");
        create_native_store_db(&dest, Some("sentinel-v1"));
        let before = std::fs::read(&dest).unwrap();
        let foreign = d.join("unrelated.txt");
        std::fs::write(&foreign, b"keep-me").unwrap();

        let blank = d.join("blank.redb");
        {
            let db = Database::create(&blank).unwrap();
            let txn = db.begin_write().unwrap();
            {
                let mut t = txn.open_table(TEST_TABLE).unwrap();
                t.insert("k", "SYNTH_BLANK_PAYLOAD").unwrap();
            }
            txn.commit().unwrap();
        }

        let err = restore_native_store_from_backup(&blank, &dest).unwrap_err();
        let msg = err.to_string();
        assert!(matches!(err, BackupError::VerificationFailed(_)), "{err:?}");
        assert!(msg.contains("missing"), "must report missing table: {msg}");
        assert!(!msg.contains("SYNTH_BLANK_PAYLOAD"), "must not echo payload");
        assert_eq!(std::fs::read(&dest).unwrap(), before);
        assert_eq!(read_native_marker(&dest), Some(b"sentinel-v1".to_vec()));
        assert_eq!(std::fs::read(&foreign).unwrap(), b"keep-me");
        assert_eq!(dir_names(&d), vec!["blank.redb", "live.redb", "unrelated.txt"]);
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn native_restore_rejects_each_missing_required_table() {
        for missing in ["blocks", "checkpoints", "wal", "meta"] {
            let d = tmp_dir(&format!("native_restore_missing_{missing}"));
            let dest = d.join("live.redb");
            create_native_store_db(&dest, Some("sentinel-keep"));
            let before = std::fs::read(&dest).unwrap();
            let foreign = d.join("foreign.keep");
            std::fs::write(&foreign, b"stay").unwrap();

            let cand = d.join("cand.redb");
            create_native_store_missing_one(&cand, missing);

            let err = restore_native_store_from_backup(&cand, &dest).unwrap_err();
            let msg = err.to_string();
            assert!(
                msg.contains(&format!("'{missing}' is missing")),
                "expected missing table '{missing}', got: {msg}"
            );
            assert!(!msg.contains("SYNTH_SECRET_MARKER"), "must not echo payload");
            assert_eq!(std::fs::read(&dest).unwrap(), before);
            assert_eq!(read_native_marker(&dest), Some(b"sentinel-keep".to_vec()));
            assert_eq!(std::fs::read(&foreign).unwrap(), b"stay");
            assert_eq!(dir_names(&d), vec!["cand.redb", "foreign.keep", "live.redb"]);
            let _ = std::fs::remove_dir_all(&d);
        }
    }

    #[test]
    fn native_restore_rejects_wrong_key_or_value_types() {
        let wrong_blocks: TableDefinition<&str, &[u8]> = TableDefinition::new("blocks");
        let wrong_checkpoints: TableDefinition<&str, &str> = TableDefinition::new("checkpoints");
        let wrong_wal: TableDefinition<u64, &str> = TableDefinition::new("wal");
        let wrong_meta: TableDefinition<u64, &[u8]> = TableDefinition::new("meta");

        for case in ["blocks", "checkpoints", "wal", "meta"] {
            let d = tmp_dir(&format!("native_restore_type_{case}"));
            let dest = d.join("live.redb");
            create_native_store_db(&dest, Some("sentinel-type"));
            let before = std::fs::read(&dest).unwrap();
            let foreign = d.join("keep.bin");
            std::fs::write(&foreign, b"intact").unwrap();

            let cand = d.join("wrong_type.redb");
            {
                let db = Database::create(&cand).unwrap();
                let txn = db.begin_write().unwrap();
                {
                    if case == "blocks" {
                        let mut t = txn.open_table(wrong_blocks).unwrap();
                        t.insert("bad", b"SYNTH_TYPE_PAYLOAD".as_slice()).unwrap();
                    } else {
                        let _ = txn.open_table(NATIVE_BLOCKS_TABLE).unwrap();
                    }
                    if case == "checkpoints" {
                        let mut t = txn.open_table(wrong_checkpoints).unwrap();
                        t.insert("bad", "SYNTH_TYPE_PAYLOAD").unwrap();
                    } else {
                        let _ = txn.open_table(NATIVE_CHECKPOINTS_TABLE).unwrap();
                    }
                    if case == "wal" {
                        let mut t = txn.open_table(wrong_wal).unwrap();
                        t.insert(1, "SYNTH_TYPE_PAYLOAD").unwrap();
                    } else {
                        let _ = txn.open_table(NATIVE_WAL_TABLE).unwrap();
                    }
                    if case == "meta" {
                        let mut t = txn.open_table(wrong_meta).unwrap();
                        t.insert(1, b"SYNTH_TYPE_PAYLOAD".as_slice()).unwrap();
                    } else {
                        let _ = txn.open_table(NATIVE_META_TABLE).unwrap();
                    }
                }
                txn.commit().unwrap();
            }

            let err = restore_native_store_from_backup(&cand, &dest).unwrap_err();
            let msg = err.to_string();
            assert!(
                msg.contains(&format!("'{case}' has unexpected key or value type")),
                "expected type mismatch for '{case}', got: {msg}"
            );
            assert!(!msg.contains("SYNTH_TYPE_PAYLOAD"), "must not echo payload");
            assert_eq!(std::fs::read(&dest).unwrap(), before);
            assert_eq!(read_native_marker(&dest), Some(b"sentinel-type".to_vec()));
            assert_eq!(std::fs::read(&foreign).unwrap(), b"intact");
            assert_eq!(dir_names(&d), vec!["keep.bin", "live.redb", "wrong_type.redb"]);
            let _ = std::fs::remove_dir_all(&d);
        }
    }

    #[test]
    fn native_restore_accepts_valid_store_and_preserves_source_bytes() {
        let d = tmp_dir("native_restore_valid");
        let dest = d.join("live.redb");
        create_native_store_db(&dest, Some("old-marker"));
        let src = d.join("backup.redb");
        create_native_store_db(&src, Some("new-marker"));
        let src_before = std::fs::read(&src).unwrap();

        let meta = restore_native_store_from_backup(&src, &dest).expect("valid native restore");
        assert_eq!(meta.size_bytes, src_before.len() as u64);
        assert_eq!(read_native_marker(&dest), Some(b"new-marker".to_vec()));
        assert_eq!(std::fs::read(&src).unwrap(), src_before, "source bytes changed");
        assert_eq!(dir_names(&d), vec!["backup.redb", "live.redb"]);
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn legacy_restore_still_accepts_generic_redb_without_native_tables() {
        let d = tmp_dir("native_restore_legacy_generic");
        let src = d.join("generic.redb");
        let dest = d.join("dest.redb");
        create_test_db(&src);
        restore_from_backup(&src, &dest).expect("legacy generic helper must stay working");
        assert_readable(&dest);
        assert_eq!(dir_names(&d), vec!["dest.redb", "generic.redb"]);
        let _ = std::fs::remove_dir_all(&d);
    }
}
