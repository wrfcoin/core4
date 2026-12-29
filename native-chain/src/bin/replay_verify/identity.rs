//! Read-only database identity report (`replay_verify --db-identity`).
//!
//! Opens an existing `wrfcoin.redb` strictly read-only through
//! [`Storage::open_read_only_with_encryption`], never starts a node, network,
//! signer, or migration, and prints one JSON line describing chain identity and
//! tip facts — clearly separating values `read` from values `recomputed`.
//!
//! Supported on Unix only (requires non-blocking `flock` exclusion). Always
//! pass a quiesced independent copy of `wrfcoin.redb`.

use serde::Serialize;
use std::io::Read;
use std::path::{Path, PathBuf};
use wrfcoin_native_chain::blockchain::block::STATE_ROOT_METADATA_KEY;
use wrfcoin_native_chain::storage::Storage;
use wrfcoin_shared_protocol::crypto::chain_binding::{
    ChainIdentity, GENESIS_CHAIN_ID_KEY, GENESIS_NETWORK_ID_KEY, genesis_protocol_version,
};
use wrfcoin_shared_protocol::security::key_file::open_owner_only_key_file;

const USAGE: &str = "usage: replay_verify --db-identity <DB_PATH> [--expect-chain <CHAIN_ID>[/<NETWORK_ID>]] [--expect-block-one <64-hex>] [--key-file <PATH>]";

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct IdentityArgs {
    pub db: PathBuf,
    pub expect_chain: Option<(String, Option<String>)>,
    pub expect_block_one: Option<String>,
    pub key_file: Option<PathBuf>,
}

#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
pub struct Provenance {
    pub read: Vec<&'static str>,
    pub recomputed: Vec<&'static str>,
}

#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
pub struct DbIdentityReport {
    pub chain_id: String,
    pub network_id: String,
    pub block_one_hash: String,
    pub block_one_stored_hash: Option<String>,
    pub identity_verified: bool,
    pub tip_height: u64,
    pub tip_hash: String,
    pub tip_state_root: Option<String>,
    pub highest_finalized_height: Option<u64>,
    pub provenance: Provenance,
    pub read_only: bool,
    pub key_supplied: bool,
}

fn parse_expect_chain(raw: &str) -> Result<(String, Option<String>), String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err("--expect-chain must not be empty".into());
    }
    if let Some((cid, net)) = trimmed.split_once('/') {
        let cid = cid.trim();
        let net = net.trim();
        if cid.is_empty() || net.is_empty() || net.contains('/') {
            return Err("invalid --expect-chain value (expected CHAIN_ID or CHAIN_ID/NETWORK_ID)".into());
        }
        Ok((cid.to_string(), Some(net.to_string())))
    } else {
        Ok((trimmed.to_string(), None))
    }
}

fn parse_expect_block_one(raw: &str) -> Result<String, String> {
    let trimmed = raw.trim();
    if trimmed.len() == 64
        && trimmed
            .bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
    {
        Ok(trimmed.to_string())
    } else {
        Err("--expect-block-one must be 64 lowercase hex characters".into())
    }
}

pub fn parse_args(args: &[String]) -> Result<IdentityArgs, String> {
    if args.first().map(String::as_str) != Some("--db-identity") {
        return Err(USAGE.into());
    }
    let db_raw = args.get(1).ok_or_else(|| USAGE.to_string())?;
    if db_raw.is_empty() || db_raw.starts_with('-') {
        return Err(USAGE.to_string());
    }
    let mut expect_chain = None;
    let mut expect_block_one = None;
    let mut key_file = None;
    let mut i = 2;
    while i < args.len() {
        match args[i].as_str() {
            "--expect-chain" => {
                if expect_chain.is_some() {
                    return Err("duplicate --expect-chain flag".into());
                }
                let val = args.get(i + 1).ok_or_else(|| USAGE.to_string())?;
                expect_chain = Some(parse_expect_chain(val)?);
                i += 2;
            },
            "--expect-block-one" => {
                if expect_block_one.is_some() {
                    return Err("duplicate --expect-block-one flag".into());
                }
                let val = args.get(i + 1).ok_or_else(|| USAGE.to_string())?;
                expect_block_one = Some(parse_expect_block_one(val)?);
                i += 2;
            },
            "--key-file" => {
                if key_file.is_some() {
                    return Err("duplicate --key-file flag".into());
                }
                let val = args.get(i + 1).ok_or_else(|| USAGE.to_string())?;
                if val.is_empty() || val.starts_with('-') {
                    return Err("--key-file requires a file path".into());
                }
                key_file = Some(PathBuf::from(val));
                i += 2;
            },
            arg if arg == "--key" || arg.starts_with("--key=") => {
                // Fixed text: never echo an inline key argument or value.
                return Err(
                    "refusing inline key argument; pass the storage key only via --key-file <PATH>".into(),
                );
            },
            _ => {
                // Fixed text: never echo an unknown argument (may hold secret material).
                return Err(format!("unexpected or unsupported argument\n{USAGE}"));
            },
        }
    }
    Ok(IdentityArgs {
        db: PathBuf::from(db_raw),
        expect_chain,
        expect_block_one,
        key_file,
    })
}

fn read_key_file(path: &Path) -> Result<String, String> {
    let mut file = open_owner_only_key_file(path)
        .map_err(|e| format!("cannot open storage key file safely: {e}"))?;
    let mut raw = String::new();
    file.read_to_string(&mut raw)
        .map_err(|_| "cannot read storage key file as UTF-8 text".to_string())?;
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err("storage key file is empty".into());
    }
    Ok(trimmed.to_string())
}

pub fn inspect_db(args: &IdentityArgs) -> Result<DbIdentityReport, String> {
    #[cfg(not(unix))]
    {
        let _ = args;
        return Err(
            "read-only database identity inspection is supported on Unix only (requires flock exclusion)".into(),
        );
    }

    #[cfg(unix)]
    {
        let key = match args.key_file.as_ref() {
            Some(path) => Some(read_key_file(path)?),
            None => None,
        };
        let key_supplied = key.is_some();
        let storage = Storage::open_read_only_with_encryption(&args.db, key.as_deref())
            .map_err(|e| format!("open {} read-only failed: {e}", args.db.display()))?;
        let raw = storage
            .read_db_identity()
            .map_err(|e| format!("read DB identity failed: {e}"))?;

        if raw.height == 0 {
            return Err("inconsistent database: chain height is 0".into());
        }
        if let Some(finalized) = raw.finalized_height {
            if finalized > raw.height {
                return Err(format!(
                    "inconsistent database: finalized height {finalized} exceeds tip height {}",
                    raw.height
                ));
            }
        }
        if raw.block1.height != 1 {
            return Err(format!(
                "damaged block 1: expected height 1, found {}",
                raw.block1.height
            ));
        }
        let chain_id = raw
            .block1
            .metadata
            .get(GENESIS_CHAIN_ID_KEY)
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty())
            .ok_or_else(|| "damaged block 1: missing chain_id metadata".to_string())?;
        let network_id = raw
            .block1
            .metadata
            .get(GENESIS_NETWORK_ID_KEY)
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty())
            .ok_or_else(|| "damaged block 1: missing network_id metadata".to_string())?;

        if let Some((exp_chain, exp_net)) = args.expect_chain.as_ref() {
            if &chain_id != exp_chain {
                return Err(format!(
                    "wrong chain: database has chain_id={chain_id}, expected {exp_chain}"
                ));
            }
            if let Some(net) = exp_net.as_ref() {
                if &network_id != net {
                    return Err(format!(
                        "wrong network: database has network_id={network_id}, expected {net}"
                    ));
                }
            }
        }

        let pairs: Vec<(&str, &str)> = raw
            .block1
            .metadata
            .iter()
            .map(|(k, v)| (k.as_str(), v.as_str()))
            .collect();
        let protocol_version = genesis_protocol_version(pairs)
            .map_err(|e| format!("damaged block 1 protocol version: {e}"))?
            .unwrap_or_default();
        let identity = ChainIdentity::new(chain_id.clone(), network_id.clone());
        let recomputed_block1 = raw
            .block1
            .calculate_hash_for(protocol_version, Some(&identity));
        let block_one_hash = recomputed_block1.to_hex();
        let block_one_stored_hash = raw.block1.hash.map(|h| h.to_hex());
        if let Some(stored) = block_one_stored_hash.as_deref() {
            if stored != block_one_hash {
                return Err(format!(
                    "damaged block 1: stored hash {stored} does not match recomputed hash {block_one_hash}"
                ));
            }
        }

        let identity_verified = match args.expect_block_one.as_deref() {
            Some(expected) => {
                if block_one_hash != expected {
                    return Err(format!(
                        "block-one mismatch: recomputed {block_one_hash}, expected {expected}"
                    ));
                }
                true
            },
            None => false,
        };

        if raw.tip_block.height != raw.height {
            return Err(format!(
                "inconsistent tip block: metadata height is {}, block height is {}",
                raw.height, raw.tip_block.height
            ));
        }

        let tip_hash = raw.tip.to_hex();
        if let Some(stored_tip) = raw.tip_block.hash.map(|h| h.to_hex()) {
            if stored_tip != tip_hash {
                return Err(format!(
                    "inconsistent tip: META_TIP {tip_hash} does not match tip block hash {stored_tip}"
                ));
            }
        }
        if raw.height == 1 && tip_hash != block_one_hash {
            return Err(format!(
                "inconsistent height-1 tip: META_TIP {tip_hash} does not match recomputed block-one hash {block_one_hash}"
            ));
        }

        let tip_state_root = match raw.tip_block.metadata.get(STATE_ROOT_METADATA_KEY) {
            Some(_) => {
                if !raw.tip_block.has_well_formed_state_root_commitment() {
                    return Err("malformed tip state_root commitment (expected 64 hex chars)".into());
                }
                raw.tip_block
                    .metadata
                    .get(STATE_ROOT_METADATA_KEY)
                    .cloned()
            },
            None => None,
        };

        Ok(DbIdentityReport {
            chain_id,
            network_id,
            block_one_hash,
            block_one_stored_hash,
            identity_verified,
            tip_height: raw.height,
            tip_hash,
            tip_state_root,
            highest_finalized_height: raw.finalized_height,
            provenance: Provenance {
                read: vec![
                    "chain_id",
                    "network_id",
                    "block_one_stored_hash",
                    "tip_height",
                    "tip_hash",
                    "tip_state_root",
                    "highest_finalized_height",
                ],
                recomputed: vec!["block_one_hash"],
            },
            read_only: true,
            key_supplied,
        })
    }
}

fn run_to_streams(args: &[String]) -> (i32, String, String) {
    let parsed = match parse_args(args) {
        Ok(a) => a,
        Err(e) => return (2, String::new(), format!("{e}\n")),
    };
    match inspect_db(&parsed) {
        Ok(report) => match serde_json::to_string(&report) {
            Ok(json) => (0, format!("{json}\n"), String::new()),
            Err(e) => (1, String::new(), format!("failed to encode JSON report: {e}\n")),
        },
        Err(e) => (1, String::new(), format!("REFUSED: {e}\n")),
    }
}

pub fn main(args: &[String]) -> i32 {
    let (code, out, err) = run_to_streams(args);
    if !out.is_empty() {
        print!("{out}");
    }
    if !err.is_empty() {
        eprint!("{err}");
    }
    code
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;
    use redb::{Database, ReadableTable, TableDefinition};
    use sha2::{Digest, Sha256};
    use std::os::unix::fs::PermissionsExt;
    use std::time::SystemTime;
    use wrfcoin_native_chain::blockchain::block::Block;
    use wrfcoin_native_chain::crypto::hash::Hash;
    use wrfcoin_shared_protocol::crypto::chain_binding::{
        GENESIS_PROTOCOL_VERSION_KEY, SigningProtocolVersion,
    };

    const META_TABLE: TableDefinition<&str, &[u8]> = TableDefinition::new("meta");
    const BLOCKS_TABLE: TableDefinition<u64, &[u8]> = TableDefinition::new("blocks");

    #[derive(Debug, PartialEq, Eq)]
    struct DirSnapshot {
        sha256: String,
        mtime: SystemTime,
        entries: Vec<String>,
    }

    fn snap(db: &Path) -> DirSnapshot {
        let bytes = std::fs::read(db).expect("read db bytes");
        let sha256 = hex::encode(Sha256::digest(bytes));
        let mtime = std::fs::metadata(db)
            .expect("stat db")
            .modified()
            .expect("mtime");
        // determinism-ok: test helper, the names are sorted right below before any comparison
        let mut entries: Vec<String> = std::fs::read_dir(db.parent().expect("parent"))
            .expect("readdir")
            .map(|e| e.expect("entry").file_name().to_string_lossy().into_owned())
            .collect();
        entries.sort();
        DirSnapshot {
            sha256,
            mtime,
            entries,
        }
    }

    fn build_synthetic_db(
        path: &Path,
        chain_id: &str,
        network_id: &str,
        version: SigningProtocolVersion,
        encryption_key: Option<&str>,
        tip_height: u64,
        finalized: u64,
        tip_root: Option<&str>,
        corrupt_block1_hash: bool,
        omit_chain_meta: bool,
    ) -> (String, String) {
        let rt = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .expect("rt");
        let id = ChainIdentity::new(chain_id.to_string(), network_id.to_string());
        let mut b1_hash_hex = String::new();
        let mut tip_hash_hex = String::new();
        let ver_str = match version {
            SigningProtocolVersion::V1 => "1",
            SigningProtocolVersion::V2 => "2",
        };

        rt.block_on(async {
            let mut storage = Storage::open_with_encryption(path, encryption_key, 100)
                .expect("open synthetic db");
            let mut prev = Hash::default();
            for h in 1u64..=tip_height {
                let mut block = Block::new(1, prev, vec![], 1, h);
                if h == 1 {
                    if !omit_chain_meta {
                        block
                            .metadata
                            .insert(GENESIS_CHAIN_ID_KEY.into(), chain_id.into());
                        block
                            .metadata
                            .insert(GENESIS_NETWORK_ID_KEY.into(), network_id.into());
                    }
                    block
                        .metadata
                        .insert(GENESIS_PROTOCOL_VERSION_KEY.into(), ver_str.into());
                }
                if h == tip_height {
                    if let Some(root) = tip_root {
                        block
                            .metadata
                            .insert(STATE_ROOT_METADATA_KEY.into(), root.to_string());
                    }
                }
                let hash = block.calculate_hash_for(version, Some(&id));
                if h == 1 {
                    b1_hash_hex = hash.to_hex();
                    block.hash = if corrupt_block1_hash {
                        Some(Hash::from_bytes([0x55u8; 32]))
                    } else {
                        Some(hash)
                    };
                } else {
                    block.hash = Some(hash);
                }
                if h == tip_height {
                    tip_hash_hex = hash.to_hex();
                }
                prev = hash;
                storage
                    .persist_block_with_finalized(block, vec![], None, finalized.min(h))
                    .await
                    .expect("persist synthetic block");
            }
        });
        (b1_hash_hex, tip_hash_hex)
    }

    fn tmp_dir(tag: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("wrfcoin-db-id-{tag}-{}", fastrand::u64(..)));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).expect("mkdir");
        dir
    }

    fn write_meta_override(path: &Path, key: &str, value: &[u8]) {
        let db = Database::open(path).expect("raw redb open");
        let w = db.begin_write().expect("begin write");
        {
            let mut meta = w.open_table(META_TABLE).expect("meta table");
            meta.insert(key, value).expect("insert meta");
        }
        w.commit().expect("commit");
    }

    fn remove_meta_key(path: &Path, key: &str) {
        let db = Database::open(path).expect("raw redb open");
        let w = db.begin_write().expect("begin write");
        {
            let mut meta = w.open_table(META_TABLE).expect("meta table");
            meta.remove(key).expect("remove meta");
        }
        w.commit().expect("commit");
    }

    fn rewrite_block(path: &Path, height: u64, mutator: impl FnOnce(&mut Block)) {
        let db = Database::open(path).expect("raw redb open");
        let w = db.begin_write().expect("begin write");
        {
            let mut blocks = w.open_table(BLOCKS_TABLE).expect("blocks table");
            let mut blk: Block = {
                let raw = blocks.get(height).expect("get").expect("exists");
                bincode::deserialize(raw.value()).expect("deserialize")
            };
            mutator(&mut blk);
            let enc = bincode::serialize(&blk).expect("serialize");
            blocks.insert(height, enc.as_slice()).expect("insert");
        }
        w.commit().expect("commit");
    }

    #[test]
    fn happy_path_plaintext_and_expect_block_one_and_snapshot_unchanged() {
        let dir = tmp_dir("plain");
        let db = dir.join("wrfcoin.redb");
        let tip_root = "aa".repeat(32);
        let (b1_hex, tip_hex) = build_synthetic_db(
            &db,
            "888",
            "testnet",
            SigningProtocolVersion::V1,
            None,
            3,
            2,
            Some(&tip_root),
            false,
            false,
        );
        let before = snap(&db);

        // Without --expect-block-one: identity_verified MUST be false.
        let unverified = inspect_db(&parse_args(&[
            "--db-identity".into(),
            db.to_string_lossy().into(),
            "--expect-chain".into(),
            "888/testnet".into(),
        ]).unwrap()).expect("inspect unverified");
        assert!(!unverified.identity_verified);
        assert!(!unverified.key_supplied);
        assert_eq!(snap(&db), before, "bytes, mtime, and siblings unchanged after unverified run");

        // With matching --expect-block-one: identity_verified MUST be true.
        let report = inspect_db(&parse_args(&[
            "--db-identity".into(),
            db.to_string_lossy().into(),
            "--expect-chain".into(),
            "888/testnet".into(),
            "--expect-block-one".into(),
            b1_hex.clone(),
        ]).unwrap()).expect("inspect verified");
        assert!(report.identity_verified);
        assert_eq!(report.chain_id, "888");
        assert_eq!(report.network_id, "testnet");
        assert_eq!(report.block_one_hash, b1_hex);
        assert_eq!(report.block_one_stored_hash.as_deref(), Some(b1_hex.as_str()));
        assert_eq!(report.tip_height, 3);
        assert_eq!(report.tip_hash, tip_hex);
        assert_eq!(report.tip_state_root.as_deref(), Some(tip_root.as_str()));
        assert_eq!(report.highest_finalized_height, Some(2));
        assert!(report.read_only);
        assert!(!report.key_supplied);
        assert_eq!(report.provenance.recomputed, vec!["block_one_hash"]);
        assert_eq!(snap(&db), before, "bytes, mtime, and siblings unchanged after verified run");

        // With wrong --expect-block-one: REFUSED, snapshot unchanged.
        let err = inspect_db(&parse_args(&[
            "--db-identity".into(),
            db.to_string_lossy().into(),
            "--expect-block-one".into(),
            "ff".repeat(32),
        ]).unwrap()).unwrap_err();
        assert!(err.contains("block-one mismatch"), "got: {err}");
        assert_eq!(snap(&db), before, "bytes, mtime, and siblings unchanged after refusal");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn happy_path_v2_mainnet_fixture_and_absent_optional_fields() {
        let dir = tmp_dir("v2-mainnet");
        let db = dir.join("wrfcoin.redb");
        let (b1_hex, tip_hex) = build_synthetic_db(
            &db,
            "111",
            "mainnet",
            SigningProtocolVersion::V2,
            None,
            2,
            1,
            None,
            false,
            false,
        );
        // Remove META_FINALIZED_HEIGHT to verify true absence reports None (not 0).
        remove_meta_key(&db, "finalized_height");
        let before = snap(&db);

        let report = inspect_db(&IdentityArgs {
            db: db.clone(),
            expect_chain: Some(("111".into(), Some("mainnet".into()))),
            expect_block_one: Some(b1_hex.clone()),
            key_file: None,
        })
        .expect("v2 mainnet inspect ok");
        assert!(report.identity_verified);
        assert_eq!(report.chain_id, "111");
        assert_eq!(report.network_id, "mainnet");
        assert_eq!(report.block_one_hash, b1_hex);
        assert_eq!(report.tip_hash, tip_hex);
        assert_eq!(report.tip_state_root, None);
        assert_eq!(report.highest_finalized_height, None);
        assert_eq!(snap(&db), before);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn encrypted_key_file_and_plaintext_with_key_refused() {
        let dir = tmp_dir("enc");
        let db = dir.join("wrfcoin.redb");
        let key_hex = "11".repeat(32);
        let wrong_hex = "22".repeat(32);
        let (b1_hex, _) = build_synthetic_db(
            &db,
            "111",
            "mainnet",
            SigningProtocolVersion::V2,
            Some(&key_hex),
            2,
            1,
            None,
            false,
            false,
        );

        let key_path = dir.join("storage.key");
        std::fs::write(&key_path, format!("{key_hex}\n")).expect("write key");
        std::fs::set_permissions(&key_path, std::fs::Permissions::from_mode(0o600)).expect("chmod");

        // Snapshot immediately around the successful encrypted call.
        let before_ok = snap(&db);
        let (rc, out, err) = run_to_streams(&[
            "--db-identity".into(),
            db.to_string_lossy().into(),
            "--expect-block-one".into(),
            b1_hex,
            "--key-file".into(),
            key_path.to_string_lossy().into(),
        ]);
        assert_eq!(rc, 0, "{err}");
        assert!(out.contains("\"key_supplied\":true"));
        assert!(!out.contains(&key_hex) && !err.contains(&key_hex));
        assert_eq!(snap(&db), before_ok, "encrypted DB bytes, mtime, and siblings unchanged on success");

        // Wrong key canary must NEVER appear on stderr.
        let wrong_path = dir.join("wrong.key");
        std::fs::write(&wrong_path, format!("{wrong_hex}\n")).expect("write wrong");
        std::fs::set_permissions(&wrong_path, std::fs::Permissions::from_mode(0o600)).expect("chmod");
        let before_wrong = snap(&db);
        let (rc, _, err) = run_to_streams(&[
            "--db-identity".into(),
            db.to_string_lossy().into(),
            "--key-file".into(),
            wrong_path.to_string_lossy().into(),
        ]);
        assert_ne!(rc, 0);
        assert!(!err.contains(&wrong_hex), "got: {err}");
        assert_eq!(snap(&db), before_wrong);

        // Plaintext DB opened WITH a valid key file must be refused.
        let plain_db = dir.join("plain.redb");
        build_synthetic_db(&plain_db, "888", "testnet", SigningProtocolVersion::V1, None, 1, 1, None, false, false);
        let (rc, _, _) = run_to_streams(&[
            "--db-identity".into(),
            plain_db.to_string_lossy().into(),
            "--key-file".into(),
            key_path.to_string_lossy().into(),
        ]);
        assert_ne!(rc, 0, "plaintext DB with key must be refused");

        // Over-permissive key file (0644) refused.
        std::fs::set_permissions(&key_path, std::fs::Permissions::from_mode(0o644)).expect("chmod");
        let before_perm = snap(&db);
        let (rc, _, _) = run_to_streams(&[
            "--db-identity".into(),
            db.to_string_lossy().into(),
            "--key-file".into(),
            key_path.to_string_lossy().into(),
        ]);
        assert_ne!(rc, 0);
        assert_eq!(snap(&db), before_perm);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn refuses_malformed_key_hex_with_exact_fixed_error() {
        let dir = tmp_dir("badhex");
        let db = dir.join("wrfcoin.redb");
        build_synthetic_db(
            &db,
            "111",
            "mainnet",
            SigningProtocolVersion::V2,
            None,
            1,
            1,
            None,
            false,
            false,
        );
        let bad_hex_path = dir.join("badhex.key");
        std::fs::write(&bad_hex_path, "CANARY_BADHEX_ZZZ999\n").expect("write badhex");
        std::fs::set_permissions(&bad_hex_path, std::fs::Permissions::from_mode(0o600)).expect("chmod");
        let before = snap(&db);
        let (rc, _, err) = run_to_streams(&[
            "--db-identity".into(),
            db.to_string_lossy().into(),
            "--key-file".into(),
            bad_hex_path.to_string_lossy().into(),
        ]);
        assert_eq!(rc, 1);
        let expected = format!(
            "REFUSED: open {} read-only failed: storage encryption error: storage encryption key is invalid (expected 64-character hex / 32 bytes)\n",
            db.display()
        );
        assert_eq!(err, expected, "unexpected key decoding error text");
        assert_eq!(snap(&db), before);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn refuses_inline_key_and_unknown_args_without_echo() {
        for bad_args in [
            vec!["--db-identity".into(), "/tmp/x.redb".into(), "--key=ARG_CANARY_XYZ".into()],
            vec!["--db-identity".into(), "/tmp/x.redb".into(), "--key".into(), "ARG_CANARY_XYZ".into()],
            vec!["--db-identity".into(), "/tmp/x.redb".into(), "--unknown=ARG_CANARY_XYZ".into()],
        ] {
            let (rc, _, err) = run_to_streams(&bad_args);
            assert_eq!(rc, 2);
            assert!(!err.contains("ARG_CANARY_XYZ"), "leaked canary: {err}");
        }
    }

    #[test]
    fn refuses_meta_tip_mismatch_with_tip_block_hash() {
        let dir = tmp_dir("tip-mismatch");
        let db = dir.join("tip-mismatch.redb");
        build_synthetic_db(&db, "888", "testnet", SigningProtocolVersion::V1, None, 2, 1, None, false, false);
        let fake_tip = bincode::serialize(&Hash::from_bytes([0x99u8; 32])).expect("ser");
        write_meta_override(&db, "tip", &fake_tip);
        let before = snap(&db);
        let err = inspect_db(&IdentityArgs { db: db.clone(), expect_chain: None, expect_block_one: None, key_file: None }).unwrap_err();
        assert!(err.contains("META_TIP"), "got: {err}");
        assert_eq!(snap(&db), before);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn refuses_meta_tip_mismatch_with_recomputed_block_one_at_height_1() {
        let dir = tmp_dir("h1-tip");
        let db = dir.join("h1-tip.redb");
        build_synthetic_db(&db, "888", "testnet", SigningProtocolVersion::V1, None, 1, 1, None, false, false);
        rewrite_block(&db, 1, |b| { b.hash = None; });
        let fake_tip = bincode::serialize(&Hash::from_bytes([0x99u8; 32])).expect("ser");
        write_meta_override(&db, "tip", &fake_tip);
        let before = snap(&db);
        let err = inspect_db(&IdentityArgs { db: db.clone(), expect_chain: None, expect_block_one: None, key_file: None }).unwrap_err();
        assert!(err.contains("height-1 tip"), "got: {err}");
        assert_eq!(snap(&db), before);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn refuses_finalized_height_above_tip() {
        let dir = tmp_dir("fin-above");
        let db = dir.join("fin-above.redb");
        build_synthetic_db(&db, "888", "testnet", SigningProtocolVersion::V1, None, 2, 1, None, false, false);
        write_meta_override(&db, "finalized_height", &9u64.to_le_bytes());
        let before = snap(&db);
        let err = inspect_db(&IdentityArgs { db: db.clone(), expect_chain: None, expect_block_one: None, key_file: None }).unwrap_err();
        assert!(err.contains("finalized height"), "got: {err}");
        assert_eq!(snap(&db), before);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn refuses_zero_chain_height() {
        let dir = tmp_dir("zero-h");
        let db = dir.join("zero-h.redb");
        build_synthetic_db(&db, "888", "testnet", SigningProtocolVersion::V1, None, 1, 0, None, false, false);
        write_meta_override(&db, "height", &0u64.to_le_bytes());
        let before = snap(&db);
        let err = inspect_db(&IdentityArgs { db: db.clone(), expect_chain: None, expect_block_one: None, key_file: None }).unwrap_err();
        assert!(err.contains("chain height is 0"), "got: {err}");
        assert_eq!(snap(&db), before);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn refuses_malformed_tip_state_root() {
        let dir = tmp_dir("bad-root");
        let db = dir.join("bad-root.redb");
        build_synthetic_db(&db, "888", "testnet", SigningProtocolVersion::V1, None, 2, 1, Some("not-hex-root"), false, false);
        let before = snap(&db);
        let err = inspect_db(&IdentityArgs { db: db.clone(), expect_chain: None, expect_block_one: None, key_file: None }).unwrap_err();
        assert!(err.contains("malformed tip state_root"), "got: {err}");
        assert_eq!(snap(&db), before);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn refuses_missing_empty_directory_and_corrupt_paths() {
        let dir = tmp_dir("badpath");
        assert!(inspect_db(&IdentityArgs { db: dir.join("missing.redb"), expect_chain: None, expect_block_one: None, key_file: None }).is_err());
        let empty = dir.join("empty.redb");
        std::fs::write(&empty, b"").expect("write empty");
        let s_empty = snap(&empty);
        assert!(inspect_db(&IdentityArgs { db: empty.clone(), expect_chain: None, expect_block_one: None, key_file: None }).is_err());
        assert_eq!(snap(&empty), s_empty);
        assert!(inspect_db(&IdentityArgs { db: dir.clone(), expect_chain: None, expect_block_one: None, key_file: None }).is_err());
        let corrupt = dir.join("corrupt.redb");
        std::fs::write(&corrupt, b"not-a-valid-redb-database-file").expect("write");
        let s_corrupt = snap(&corrupt);
        assert!(inspect_db(&IdentityArgs { db: corrupt.clone(), expect_chain: None, expect_block_one: None, key_file: None }).is_err());
        assert_eq!(snap(&corrupt), s_corrupt);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn refuses_locked_db_while_node_handle_is_open() {
        let dir = tmp_dir("locked");
        let db = dir.join("wrfcoin.redb");
        build_synthetic_db(&db, "888", "testnet", SigningProtocolVersion::V1, None, 1, 1, None, false, false);
        let live = Storage::open(&db, 100).expect("hold live writer lock");
        let before = snap(&db);
        let err = inspect_db(&IdentityArgs { db: db.clone(), expect_chain: None, expect_block_one: None, key_file: None }).unwrap_err();
        assert!(err.contains("locked"), "expected lock refusal, got: {err}");
        assert_eq!(snap(&db), before, "refused lock check must leave file and siblings unchanged");
        drop(live);
        assert!(inspect_db(&IdentityArgs { db, expect_chain: None, expect_block_one: None, key_file: None }).is_ok());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn refuses_wrong_chain_and_damaged_block_one() {
        let dir = tmp_dir("badchain");
        let db = dir.join("wrfcoin.redb");
        build_synthetic_db(&db, "888", "testnet", SigningProtocolVersion::V1, None, 2, 1, None, false, false);
        let err = inspect_db(&IdentityArgs { db: db.clone(), expect_chain: Some(("111".into(), Some("mainnet".into()))), expect_block_one: None, key_file: None }).unwrap_err();
        assert!(err.contains("wrong chain"), "got: {err}");

        let bad_hash = dir.join("bad-hash.redb");
        build_synthetic_db(&bad_hash, "888", "testnet", SigningProtocolVersion::V1, None, 2, 1, None, true, false);
        let err = inspect_db(&IdentityArgs { db: bad_hash, expect_chain: None, expect_block_one: None, key_file: None }).unwrap_err();
        assert!(err.contains("does not match recomputed hash"), "got: {err}");

        let no_meta = dir.join("no-meta.redb");
        build_synthetic_db(&no_meta, "888", "testnet", SigningProtocolVersion::V1, None, 2, 1, None, false, true);
        let err = inspect_db(&IdentityArgs { db: no_meta, expect_chain: None, expect_block_one: None, key_file: None }).unwrap_err();
        assert!(err.contains("missing chain_id"), "got: {err}");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn recomputes_block_one_hash_when_stored_hash_is_none() {
        let dir = tmp_dir("nohash");
        let db = dir.join("wrfcoin.redb");
        let (expected_b1, _) = build_synthetic_db(&db, "888", "testnet", SigningProtocolVersion::V1, None, 1, 1, None, false, false);
        rewrite_block(&db, 1, |b| { b.hash = None; });
        let before = snap(&db);
        let report = inspect_db(&IdentityArgs {
            db: db.clone(),
            expect_chain: Some(("888".into(), Some("testnet".into()))),
            expect_block_one: Some(expected_b1.clone()),
            key_file: None,
        }).expect("inspect ok");
        assert!(report.identity_verified);
        assert_eq!(report.block_one_stored_hash, None);
        assert_eq!(report.block_one_hash, expected_b1);
        assert_eq!(snap(&db), before);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn killed_writer_child_helper() {
        // Only active when re-execed by `reads_real_sigkill_writer_copy_without_modifying_it`.
        let Ok(db_raw) = std::env::var("WRFCOIN_TEST_KILLED_WRITER_DB") else {
            return;
        };
        let ready_raw = std::env::var("WRFCOIN_TEST_KILLED_WRITER_READY").expect("ready path");
        let db_path = PathBuf::from(db_raw);
        let ready_path = PathBuf::from(ready_raw);
        let rt = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .expect("rt");
        let id = ChainIdentity::new("111".to_string(), "mainnet".to_string());
        rt.block_on(async {
            let mut storage = Storage::open(&db_path, 100).expect("child open storage");
            let mut prev = Hash::default();
            let mut b1_hex = String::new();
            for h in 1u64..=2 {
                let mut block = Block::new(1, prev, vec![], 1, h);
                if h == 1 {
                    block.metadata.insert(GENESIS_CHAIN_ID_KEY.into(), "111".into());
                    block.metadata.insert(GENESIS_NETWORK_ID_KEY.into(), "mainnet".into());
                    block.metadata.insert(GENESIS_PROTOCOL_VERSION_KEY.into(), "2".into());
                }
                let hash = block.calculate_hash_for(SigningProtocolVersion::V2, Some(&id));
                if h == 1 {
                    b1_hex = hash.to_hex();
                }
                block.hash = Some(hash);
                prev = hash;
                storage
                    .persist_block_with_finalized(block, vec![], None, h)
                    .await
                    .expect("child persist");
            }
            // Write ready signal while keeping `storage` open with LOCK_EX held.
            std::fs::write(&ready_path, format!("{b1_hex}\n")).expect("write ready");
            // The parent kills this process long before; never stay behind if the parent is gone.
            std::thread::sleep(std::time::Duration::from_secs(120));
            panic!("child writer was not killed");
        });
    }

    #[test]
    fn reads_real_sigkill_writer_copy_without_modifying_it() {
        use std::os::unix::process::ExitStatusExt;
        use std::process::Command;

        let dir = tmp_dir("sigkill-writer");
        let live_db = dir.join("live.redb");
        let ready = dir.join("ready.txt");
        let exe = std::env::current_exe().expect("current_exe");

        let mut child = Command::new(exe)
            .args(["--exact", "identity::tests::killed_writer_child_helper", "--nocapture"])
            .env("WRFCOIN_TEST_KILLED_WRITER_DB", &live_db)
            .env("WRFCOIN_TEST_KILLED_WRITER_READY", &ready)
            .spawn()
            .expect("spawn child writer");

        // Wait up to 60s for committed height 2 signal.
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(60);
        let b1_hex = loop {
            if let Ok(text) = std::fs::read_to_string(&ready) {
                let t = text.trim().to_string();
                if t.len() == 64 {
                    break t;
                }
            }
            if let Some(status) = child.try_wait().expect("try_wait") {
                panic!("child exited early before ready signal: {status}");
            }
            if std::time::Instant::now() >= deadline {
                let _ = child.kill();
                let _ = child.wait();
                panic!("timed out waiting for child writer");
            }
            std::thread::sleep(std::time::Duration::from_millis(20));
        };

        // Terminate child abruptly with SIGKILL (no normal Drop / close) and reap it.
        let pid = child.id() as libc::pid_t;
        // SAFETY: `pid` is the live child process we just spawned and have not yet waited on.
        assert_eq!(unsafe { libc::kill(pid, libc::SIGKILL) }, 0, "SIGKILL child");
        let status = child.wait().expect("wait killed child");
        assert_eq!(status.signal(), Some(libc::SIGKILL), "child must exit by SIGKILL, got {status}");

        let copy_dir = dir.join("copy");
        std::fs::create_dir_all(&copy_dir).expect("mkdir copy");
        let copy_db = copy_dir.join("killed-copy.redb");
        std::fs::copy(&live_db, &copy_db).expect("copy killed-writer db");

        let before = snap(&copy_db);
        let report = inspect_db(&IdentityArgs {
            db: copy_db.clone(),
            expect_chain: Some(("111".into(), Some("mainnet".into()))),
            expect_block_one: Some(b1_hex.clone()),
            key_file: None,
        })
        .expect("killed-writer copy should be readable offline");
        assert!(report.identity_verified);
        assert_eq!(report.chain_id, "111");
        assert_eq!(report.network_id, "mainnet");
        assert_eq!(report.block_one_hash, b1_hex);
        assert_eq!(report.tip_height, 2);
        assert_eq!(report.highest_finalized_height, Some(2));
        assert_eq!(snap(&copy_db), before, "killed-writer copy bytes, mtime, and entries unchanged");
        let _ = std::fs::remove_dir_all(&dir);
    }
}
