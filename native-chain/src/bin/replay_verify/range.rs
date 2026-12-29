//! r4.8 parallel range replay: split a from-genesis replay into ranges that
//! start from archived checkpoints, run them in parallel, and prove the
//! ranges join up (the seam check). Offline tool; no node code path uses it.
//!
//! # Archive (one directory, written by `--range-export`, filled by `--range-seed`)
//!
//! | File | Content |
//! |---|---|
//! | `boundaries.txt` | the boundary heights, one per line, ascending, first 0 |
//! | `block-1.bin` | block 1 (bincode): the chain's protocol and schedule authority |
//! | `blocks-A-B.bin` | blocks A+1..=B (bincode `Vec<Block>`) for consecutive boundaries |
//! | `window-A.bin` | blocks max(1, A-199)..=A: the chain window a worker starting at A loads, as a restarting node does |
//! | `cp-H.ckpt` | the State after block H, in the node's own checkpoint envelope (`CHECKPOINT_FORMAT_VERSION`) |
//!
//! `cp-0.ckpt` is the stored genesis anchor. Other checkpoints come from the
//! node's own checkpoint table (export) or from a seed replay; either way the
//! range replay trusts none of them (see below).
//!
//! # What one range worker checks (`--range-worker ARCHIVE A B`)
//!
//! 1. Start: `cp-A` decodes with the node's decoder; its stored root, a fresh
//!    recomputation of its root, and (A > 0) the root block A commits to in its
//!    header are all equal. A = 0 is the genesis anchor: an axiom here exactly
//!    as in the from-genesis replay.
//! 2. Blocks A+1..=B through the same follower apply path as the from-genesis
//!    replay (`replay_core::apply_and_assert_block`), every committed root
//!    asserted, heights contiguous.
//! 3. End: `cp-B` decodes; its root equals the replayed root, and the
//!    order-independent digest of the WHOLE serialized state (`canonical.rs`)
//!    equals the digest of the replayed state. Root equality alone is blind to
//!    the serialized fields outside the state root.
//!
//! It prints one `RANGE_RESULT {json}` line and exits 0 only when all hold.
//!
//! # The seam check (`--range-parallel`)
//!
//! The ranges must tile 0..=TARGET with no gap or overlap, the first must start
//! at the genesis anchor, every worker must have replayed exactly B-A blocks
//! and changed the state, and at every seam the checkpoint bytes, digest,
//! root AND boundary block hash that range k ENDED on must be the ones range
//! k+1 STARTED from. A worker's restart window must equal the archived blocks
//! it covers, so both sides of a seam stand on one block history. That is what turns N passing ranges into one claim
//! about 0..=TARGET; a worker that replays nothing, or starts from a file other
//! than the one its neighbour was compared against, fails the seam.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use serde::{Deserialize, Serialize};
use sha3::{Digest, Sha3_256};
use wrfcoin_native_chain::blockchain::block::{Block, STATE_ROOT_METADATA_KEY};
use wrfcoin_native_chain::blockchain::chain::Blockchain;
use wrfcoin_native_chain::blockchain::state::State;
use wrfcoin_native_chain::storage::{
    Storage, decode_checkpoint_archive_bytes, encode_checkpoint_archive_bytes,
};
use wrfcoin_native_chain::upgrade::refresh_schedule_from_canonical_state;

use crate::canonical::canonical_digest;
use crate::replay_core::apply_and_assert_block;

/// Blocks before a range start that the worker loads as its chain window
/// (the node's restart window is of the same order).
const WINDOW: u64 = 200;

pub const USAGE: &str = "usage:
  replay_verify --range-export DB ARCHIVE EVERY TO [H,H,..]
                                                       write blocks, windows, block 1 and the
                                                       node's own checkpoints at boundaries
                                                       (every EVERY, TO, and each extra H)
  replay_verify --range-node-checkpoints DB OUT EVERY  list the checkpoints DB holds; write each
                                                       one at a multiple of EVERY as OUT/cp-H.ckpt
  replay_verify --range-seed ARCHIVE [TO]              one process from genesis: write missing
                                                       checkpoints, check existing ones
  replay_verify --range-worker ARCHIVE A B             replay A+1..=B from cp-A, check against cp-B
  replay_verify --range-parallel ARCHIVE JOBS [TO]     all ranges in parallel + seam check
  replay_verify --range-corrupt ARCHIVE H root|nonroot|window
                                                       test only: tamper cp-H or window-H (keeps a .orig)";

/// One worker's report. Every field is a fact the seam check reads.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct RangeResult {
    pub from: u64,
    pub to: u64,
    pub blocks_replayed: u64,
    pub roots_asserted: u64,
    /// SHA3-256 of the checkpoint file bytes the worker started from.
    pub start_file_sha3: String,
    /// Canonical digest of the decoded start state.
    pub start_digest: String,
    pub start_root: String,
    /// What vouches for the start state besides the seam: `genesis` (the
    /// axiom), `header` (block A's committed root matched), or `none` (block
    /// A carries no commitment: chain 888 today; only the seam vouches).
    pub start_anchor: String,
    /// Hash of block A as the worker's restart window holds it (`genesis` for
    /// A = 0). The window must equal the archived blocks it covers.
    pub start_tip_hash: String,
    /// SHA3-256 of the checkpoint file bytes the worker compared its end to.
    pub end_file_sha3: String,
    /// Canonical digest of the decoded end checkpoint.
    pub end_checkpoint_digest: String,
    /// Canonical digest of the state this worker replayed to.
    pub final_digest: String,
    pub final_root: String,
    /// Hash of block B, the last block this worker replayed.
    pub end_tip_hash: String,
    pub ok: bool,
    pub error: Option<String>,
    // determinism-ok: offline tool; elapsed wall time is reported only, never part of a verdict
    pub wall_secs: f64,
}

impl RangeResult {
    fn failed(from: u64, to: u64, error: String) -> Self {
        RangeResult {
            from,
            to,
            blocks_replayed: 0,
            roots_asserted: 0,
            start_file_sha3: String::new(),
            start_digest: String::new(),
            start_root: String::new(),
            start_anchor: String::new(),
            start_tip_hash: String::new(),
            end_file_sha3: String::new(),
            end_checkpoint_digest: String::new(),
            final_digest: String::new(),
            final_root: String::new(),
            end_tip_hash: String::new(),
            ok: false,
            error: Some(error),
            // determinism-ok: offline tool; elapsed wall time is reported only, never part of a verdict
            wall_secs: 0.0,
        }
    }
}

// ----------------------------------------------------------------- archive io

fn cp_path(archive: &Path, h: u64) -> PathBuf {
    archive.join(format!("cp-{h}.ckpt"))
}
fn blocks_path(archive: &Path, a: u64, b: u64) -> PathBuf {
    archive.join(format!("blocks-{a}-{b}.bin"))
}
fn window_path(archive: &Path, a: u64) -> PathBuf {
    archive.join(format!("window-{a}.bin"))
}

fn sha3_hex(bytes: &[u8]) -> String {
    hex::encode(Sha3_256::digest(bytes))
}

/// Write `bytes` to `path` through a temporary file that must not exist yet
/// (`create_new`), so the write can never truncate an existing file, whatever
/// its name; then rename it into place.
fn write_atomic(path: &Path, bytes: &[u8]) -> Result<(), String> {
    use std::io::Write;
    let tmp = path.with_extension(format!("partial-{}", std::process::id()));
    let mut file = std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&tmp)
        .map_err(|e| format!("create {}: {e}", tmp.display()))?;
    file.write_all(bytes)
        .map_err(|e| format!("write {}: {e}", tmp.display()))?;
    drop(file);
    std::fs::rename(&tmp, path).map_err(|e| format!("rename {}: {e}", path.display()))
}

/// Resolve `path` the way the kernel does, one component at a time, following
/// every symlink hop (at most 40). Returns every directory ENTRY the lookup
/// passed through (each as its symlink-free parent joined with its name;
/// intermediate symlinks at any depth included) and the final real path.
fn resolution_chain(path: &Path) -> Result<(Vec<PathBuf>, PathBuf), String> {
    use std::collections::VecDeque;
    use std::path::Component;
    let mut cur = if path.is_absolute() {
        PathBuf::from("/")
    } else {
        std::fs::canonicalize(".").map_err(|e| format!("resolve the working directory: {e}"))?
    };
    // Each queued item is one component; a symlink's target is spliced in
    // front of the components still to walk, as the kernel does.
    let mut queue: VecDeque<PathBuf> = path
        .components()
        .map(|c| PathBuf::from(c.as_os_str()))
        .collect();
    let (mut entries, mut hops) = (Vec::new(), 0u32);
    while let Some(part) = queue.pop_front() {
        match part.components().next() {
            None | Some(Component::CurDir) => {},
            Some(Component::RootDir) | Some(Component::Prefix(_)) => cur = PathBuf::from("/"),
            Some(Component::ParentDir) => {
                cur.pop();
            },
            Some(Component::Normal(name)) => {
                let entry = cur.join(name);
                entries.push(entry.clone());
                let meta = std::fs::symlink_metadata(&entry)
                    .map_err(|e| format!("open {}: {e}", entry.display()))?;
                if meta.file_type().is_symlink() {
                    hops += 1;
                    if hops > 40 {
                        return Err(format!("open {}: too many symlink hops", path.display()));
                    }
                    let target = std::fs::read_link(&entry)
                        .map_err(|e| format!("read link {}: {e}", entry.display()))?;
                    for c in target.components().rev() {
                        queue.push_front(PathBuf::from(c.as_os_str()));
                    }
                } else {
                    cur = entry;
                }
            },
        }
    }
    Ok((entries, cur))
}

/// Refuse an output directory that overlaps the input DB, so no file this
/// tool writes or renames can change what the input path opens. Every
/// directory entry the input path resolves through (its own entry, every
/// parent, and every symlink hop at any depth, see [`resolution_chain`]) and
/// its final target must lie outside the resolved output directory, and the
/// output directory must not lie at or below the target. Creates `out` first
/// so a path that does not exist yet resolves.
fn refuse_input_inside_output(db: &Path, out: &Path) -> Result<(), String> {
    output_guard(cfg!(unix), db, out)
}

/// Why every writing mode refuses off Unix: the resolver above walks Unix
/// paths only (a Windows drive or UNC prefix would be lost, and the overlap
/// check with it), so it fails closed instead of guessing.
pub const NON_UNIX_OUTPUT_REFUSAL: &str = "refused: --range-export and \
     --range-node-checkpoints run on Unix only (the input/output overlap guard \
     does not handle Windows path prefixes)";

/// [`refuse_input_inside_output`] for an explicit platform, so the fail-closed
/// branch is tested on the Unix hosts that run the tests.
fn output_guard(unix: bool, db: &Path, out: &Path) -> Result<(), String> {
    if !unix {
        return Err(NON_UNIX_OUTPUT_REFUSAL.into());
    }
    let (entries, target) = resolution_chain(db)?;
    std::fs::create_dir_all(out).map_err(|e| format!("mkdir {}: {e}", out.display()))?;
    let out_real =
        std::fs::canonicalize(out).map_err(|e| format!("resolve {}: {e}", out.display()))?;
    let hit = entries
        .iter()
        .chain(std::iter::once(&target))
        .find(|e| e.starts_with(&out_real))
        .or_else(|| out_real.starts_with(&target).then_some(&target));
    if let Some(hit) = hit {
        return Err(format!(
            "refused: the input DB {} resolves through {}, which is inside the output \
             directory {} (or contains it); write the output elsewhere",
            db.display(),
            hit.display(),
            out_real.display()
        ));
    }
    Ok(())
}

fn read_blocks(path: &Path) -> Result<Vec<Block>, String> {
    let bytes = std::fs::read(path).map_err(|e| format!("read {}: {e}", path.display()))?;
    bincode::deserialize(&bytes).map_err(|e| format!("decode {}: {e}", path.display()))
}

/// Blocks `lo..=hi` from the archive's `blocks-A-B.bin` files (the same bytes
/// the range workers replay).
fn archived_blocks(
    archive: &Path,
    boundaries: &[u64],
    lo: u64,
    hi: u64,
) -> Result<Vec<Block>, String> {
    let mut out = Vec::new();
    for pair in boundaries.windows(2) {
        let (a, b) = (pair[0], pair[1]);
        if b < lo || a + 1 > hi {
            continue;
        }
        out.extend(
            read_blocks(&blocks_path(archive, a, b))?
                .into_iter()
                .filter(|blk| blk.height >= lo && blk.height <= hi),
        );
    }
    check_contiguous(&out, lo, hi)?;
    Ok(out)
}

pub fn read_boundaries(archive: &Path) -> Result<Vec<u64>, String> {
    let path = archive.join("boundaries.txt");
    let text =
        std::fs::read_to_string(&path).map_err(|e| format!("read {}: {e}", path.display()))?;
    let mut out = Vec::new();
    for line in text.lines().filter(|l| !l.trim().is_empty()) {
        out.push(
            line.trim()
                .parse::<u64>()
                .map_err(|_| format!("boundaries.txt: not a height: {line:?}"))?,
        );
    }
    if out.first() != Some(&0) || out.windows(2).any(|w| w[0] >= w[1]) {
        return Err("boundaries.txt must start at 0 and ascend strictly".into());
    }
    Ok(out)
}

/// The checkpoint file at `h`: raw bytes, their hash, the decoded state.
fn load_cp(archive: &Path, h: u64) -> Result<(Vec<u8>, String, State), String> {
    let path = cp_path(archive, h);
    let bytes = std::fs::read(&path).map_err(|e| format!("read {}: {e}", path.display()))?;
    let state = decode_checkpoint_archive_bytes(&bytes, h)
        .map_err(|e| format!("decode {}: {e}", path.display()))?;
    let sha = sha3_hex(&bytes);
    Ok((bytes, sha, state))
}

fn committed_root(block: &Block) -> Option<String> {
    block.metadata.get(STATE_ROOT_METADATA_KEY).cloned()
}

fn recomputed_root(state: &State) -> String {
    let mut copy = state.clone();
    copy.recalculate_state_root();
    copy.state_root.to_string()
}

fn read_block1(archive: &Path) -> Result<Block, String> {
    let path = archive.join("block-1.bin");
    let bytes = std::fs::read(&path).map_err(|e| format!("read {}: {e}", path.display()))?;
    let block1: Block =
        bincode::deserialize(&bytes).map_err(|e| format!("decode {}: {e}", path.display()))?;
    if block1.height != 1 {
        return Err(format!("block-1.bin holds height {}", block1.height));
    }
    Ok(block1)
}

fn install_protocol(archive: &Path) -> Result<(), String> {
    install_protocol_from(&read_block1(archive)?)
}

/// Checkpoint decoding and block apply both read the chain's protocol, so
/// it is installed from block 1 before either.
fn install_protocol_from(block1: &Block) -> Result<(), String> {
    if block1.height != 1 {
        return Err(format!("block-1.bin holds height {}", block1.height));
    }
    // Same as the from-genesis replay: version, base schedule with the
    // block-1-keyed bootstrap, and the schedule-extension authority.
    wrfcoin_shared_protocol::crypto::chain_binding::install_protocol_from_block1(block1)
        .map_err(|e| format!("block 1's protocol schedule could not be resolved: {e}"))?;
    wrfcoin_native_chain::upgrade::install_schedule_extension_authority_for_block1(block1);
    Ok(())
}

// ----------------------------------------------------------------- node checkpoints

/// List every checkpoint `db` holds (newest first, the genesis anchor left
/// out) and write each one whose height is a multiple of `every` as
/// `out/cp-H.ckpt`, in the same archive encoding [`export`] writes. Used to
/// collect a producer's own checkpoints from an offline DB copy, which holds
/// only the few checkpoints the node has not yet pruned, at heights the tip
/// alone decides; no block range or tip has to be known in advance.
///
/// `db` is opened read-only ([`Storage::open_read_only`]) and must not lie
/// inside `out`. On Unix, `open_read_only` acquires a non-blocking shared
/// `flock` (`LOCK_SH | LOCK_NB`) and refuses exclusively locked live files:
/// always pass a quiesced independent copy.
/// Heights are listed from the table's keys, so a checkpoint
/// that does not decode is named (`NODE_CHECKPOINT_UNREADABLE h=H`), the
/// readable ones are still written, and the run fails. Prints one
/// `NODE_CHECKPOINTS held=[..] written=[..] unreadable=[..]` line.
pub fn node_checkpoints(db: &Path, out: &Path, every: u64) -> Result<(Vec<u64>, Vec<u64>), String> {
    if every == 0 {
        return Err("EVERY must be positive".into());
    }
    refuse_input_inside_output(db, out)?;
    let storage = Storage::open_read_only(db).map_err(|e| format!("open {}: {e}", db.display()))?;
    let block1 = storage
        .load_blocks_range(1, 1)
        .map_err(|e| format!("block 1: {e}"))?
        .into_iter()
        .next()
        .ok_or("block 1 missing")?;
    install_protocol_from(&block1)?;

    let mut heights = storage
        .checkpoint_heights()
        .map_err(|e| format!("list checkpoints: {e}"))?;
    heights.retain(|&h| h > 0);
    heights.reverse();
    let (mut held, mut written, mut unreadable) = (Vec::new(), Vec::new(), Vec::new());
    for h in heights {
        match storage.load_checkpoint_at(h) {
            Ok(Some(state)) => {
                held.push(h);
                if h % every == 0 {
                    write_atomic(
                        &cp_path(out, h),
                        &encode_checkpoint_archive_bytes(&state, h)
                            .map_err(|e| format!("encode cp-{h}: {e}"))?,
                    )?;
                    written.push(h);
                }
            },
            Ok(None) => return Err(format!("checkpoint {h} vanished while listing")),
            Err(e) => {
                println!("NODE_CHECKPOINT_UNREADABLE h={h}: {e}");
                unreadable.push(h);
            },
        }
    }
    println!(
        "NODE_CHECKPOINTS held={held:?} written={written:?} unreadable={unreadable:?} every={every}"
    );
    if !unreadable.is_empty() {
        return Err(format!(
            "{} checkpoint(s) could not be read: {unreadable:?}",
            unreadable.len()
        ));
    }
    Ok((held, written))
}

// ----------------------------------------------------------------- export

/// Write the archive's blocks, windows, block 1, the genesis anchor, and any
/// checkpoint the node itself stored at a boundary. `db` is opened read-only
/// ([`Storage::open_read_only`]): export never creates or changes it. On Unix,
/// `open_read_only` acquires a non-blocking shared `flock` (`LOCK_SH | LOCK_NB`)
/// and refuses exclusively locked live files: always pass a quiesced independent copy.
///
/// Boundaries are every `every` blocks, `to`, and each height in `extra`
/// (`1..=to`). Extra heights let a checkpoint the node stored at a height
/// off the grid (a shutdown checkpoint, or a collected producer checkpoint)
/// be a seam: nothing downstream assumes evenly spaced boundaries.
pub fn export(db: &Path, archive: &Path, every: u64, to: u64, extra: &[u64]) -> Result<(), String> {
    if every == 0 || to == 0 {
        return Err("EVERY and TO must be positive".into());
    }
    if let Some(bad) = extra.iter().find(|&&h| h == 0 || h > to) {
        return Err(format!("extra boundary {bad} is outside 1..={to}"));
    }
    refuse_input_inside_output(db, archive)?;
    // Read-only by construction: a missing path is refused (never created)
    // and the file is opened read-only by the OS.
    let storage = Storage::open_read_only(db).map_err(|e| format!("open {}: {e}", db.display()))?;
    let mut boundaries: Vec<u64> = (0..=to).step_by(every as usize).collect();
    if *boundaries.last().unwrap_or(&0) != to {
        boundaries.push(to);
    }
    boundaries.extend_from_slice(extra);
    boundaries.sort_unstable();
    boundaries.dedup();

    let block1 = storage
        .load_blocks_range(1, 1)
        .map_err(|e| format!("block 1: {e}"))?
        .into_iter()
        .next()
        .ok_or("block 1 missing")?;
    install_protocol_from(&block1)?;

    let genesis = storage
        .load_genesis_state()
        .map_err(|e| format!("genesis anchor: {e}"))?
        .ok_or("no genesis anchor in the DB")?;
    write_atomic(
        &cp_path(archive, 0),
        &encode_checkpoint_archive_bytes(&genesis, 0).map_err(|e| format!("encode cp-0: {e}"))?,
    )?;

    write_atomic(
        &archive.join("block-1.bin"),
        &bincode::serialize(&block1).map_err(|e| e.to_string())?,
    )?;

    for pair in boundaries.windows(2) {
        let (a, b) = (pair[0], pair[1]);
        let blocks = storage
            .load_blocks_range(a + 1, b)
            .map_err(|e| format!("blocks {}..={b}: {e}", a + 1))?;
        check_contiguous(&blocks, a + 1, b)?;
        write_atomic(
            &blocks_path(archive, a, b),
            &bincode::serialize(&blocks).map_err(|e| e.to_string())?,
        )?;
    }
    let mut node_checkpoints = Vec::new();
    for &a in boundaries.iter().filter(|&&a| a > 0) {
        let lo = a.saturating_sub(WINDOW - 1).max(1);
        let window = storage
            .load_blocks_range(lo, a)
            .map_err(|e| format!("window {lo}..={a}: {e}"))?;
        check_contiguous(&window, lo, a)?;
        write_atomic(
            &window_path(archive, a),
            &bincode::serialize(&window).map_err(|e| e.to_string())?,
        )?;
        match storage.load_checkpoint_at_or_before(a) {
            Ok(Some((h, state))) if h == a => {
                write_atomic(
                    &cp_path(archive, a),
                    &encode_checkpoint_archive_bytes(&state, a)
                        .map_err(|e| format!("encode cp-{a}: {e}"))?,
                )?;
                node_checkpoints.push(a);
            },
            Ok(_) => {},
            // Not fatal (a seed run can still derive it), but never silent.
            Err(e) => println!("EXPORT_NODE_CHECKPOINT_UNREADABLE h={a}: {e}"),
        }
    }
    let text: String = boundaries.iter().map(|b| format!("{b}\n")).collect();
    write_atomic(&archive.join("boundaries.txt"), text.as_bytes())?;
    println!(
        "EXPORTED boundaries={} first=0 last={to} node_checkpoints={node_checkpoints:?}",
        boundaries.len()
    );
    Ok(())
}

fn check_contiguous(blocks: &[Block], lo: u64, hi: u64) -> Result<(), String> {
    if blocks.len() as u64 != hi + 1 - lo {
        return Err(format!(
            "expected {} blocks for {lo}..={hi}, the DB has {}",
            hi + 1 - lo,
            blocks.len()
        ));
    }
    for (i, block) in blocks.iter().enumerate() {
        if block.height != lo + i as u64 {
            return Err(format!(
                "gap: expected height {}, found {}",
                lo + i as u64,
                block.height
            ));
        }
    }
    Ok(())
}

// ----------------------------------------------------------------- one range

/// What to do at boundaries strictly inside the range and at its end.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Mode {
    /// Range worker: compare the end to `cp-B`; ignore inner boundaries.
    Verify,
    /// Seed: at every boundary, write `cp-H` when missing (and read it back),
    /// compare it when present.
    Seed,
}

/// What a worker starts from: chain, cp file SHA3, digest, root, anchor,
/// tip block hash.
type Start = (Blockchain, String, String, String, &'static str, String);

fn start_chain(archive: &Path, boundaries: &[u64], from: u64) -> Result<Start, String> {
    // A range worker comes to hold a chain here, so it reaches the block-1
    // inputs here (schedule_extension_node_paths_3277 ledger): protocol
    // version + base schedule, and the schedule-extension authority. Both
    // are needed before the checkpoint decodes and before any block applies.
    let block1 = read_block1(archive)?;
    wrfcoin_shared_protocol::crypto::chain_binding::install_protocol_from_block1(&block1)
        .map_err(|e| format!("block 1's protocol schedule could not be resolved: {e}"))?;
    wrfcoin_native_chain::upgrade::install_schedule_extension_authority_for_block1(&block1);
    let (_bytes, sha, state) = load_cp(archive, from)?;
    let stored = state.state_root.to_string();
    let recomputed = recomputed_root(&state);
    if recomputed != stored {
        return Err(format!(
            "cp-{from}: recomputed root {recomputed} differs from its stored root {stored}"
        ));
    }
    let digest = canonical_digest(&state)?;
    let mut anchor = "genesis";
    let mut tip_hash = "genesis".to_string();
    let chain = if from == 0 {
        // The genesis anchor is the axiom, as in the from-genesis replay.
        let mut chain = Blockchain::default();
        chain.state = state;
        chain
    } else {
        let lo = from.saturating_sub(WINDOW - 1).max(1);
        let window = read_blocks(&window_path(archive, from))?;
        check_contiguous(&window, lo, from)?;
        // The restart window is a separate file: it must be exactly the
        // archived blocks (the ones the left neighbour replayed), or a range
        // could start on a history its neighbour never applied.
        let archived = archived_blocks(archive, boundaries, lo, from)?;
        for (w, a) in window.iter().zip(&archived) {
            if canonical_digest(w)? != canonical_digest(a)? {
                return Err(format!(
                    "window-{from}: block {} differs from the archived block at that height",
                    w.height
                ));
            }
        }
        let tip_block = window.last().ok_or("empty window")?;
        // A block that commits to a root anchors the checkpoint on chain.
        // One that does not (chain 888 so far: no block carries the
        // commitment) leaves the seam as the only thing vouching for it.
        match committed_root(tip_block) {
            Some(header) if header != stored => {
                return Err(format!(
                    "cp-{from}: root {stored} is not the root block {from} commits to ({header})"
                ));
            },
            Some(_) => anchor = "header",
            None => anchor = "none",
        }
        let tip = tip_block
            .hash
            .ok_or_else(|| format!("block {from} has no hash"))?;
        tip_hash = tip.to_string();
        let window: BTreeMap<u64, Block> = window.into_iter().map(|b| (b.height, b)).collect();
        Blockchain::from_persisted(from, tip, state, window, from, 0)
    };
    refresh_schedule_from_canonical_state(&chain.state, "replay_verify range anchor");
    Ok((chain, sha, digest, stored, anchor, tip_hash))
}

fn run_range(archive: &Path, from: u64, to: u64, mode: Mode) -> RangeResult {
    // determinism-ok: offline tool; elapsed time is reported only, never fed into state or a verdict
    let started = std::time::Instant::now();
    let mut result = match run_range_inner(archive, from, to, mode) {
        Ok(r) => r,
        Err(e) => RangeResult::failed(from, to, e),
    };
    result.wall_secs = started.elapsed().as_secs_f64();
    result
}

fn run_range_inner(archive: &Path, from: u64, to: u64, mode: Mode) -> Result<RangeResult, String> {
    if from >= to {
        return Err(format!("empty range {from}..{to}"));
    }
    let boundaries = read_boundaries(archive)?;
    if !boundaries.contains(&from) || !boundaries.contains(&to) {
        return Err(format!("{from} and {to} must both be archive boundaries"));
    }
    let (mut chain, start_sha, start_digest, start_root, anchor, start_tip) =
        start_chain(archive, &boundaries, from)?;

    let mut result = RangeResult::failed(from, to, String::new());
    result.start_file_sha3 = start_sha;
    result.start_digest = start_digest;
    result.start_root = start_root;
    result.start_anchor = anchor.to_string();
    result.start_tip_hash = start_tip;
    result.error = None;

    let inner: Vec<u64> = boundaries
        .iter()
        .copied()
        .filter(|&b| b >= from && b <= to)
        .collect();
    let mut noop = |_: u64, _: &mut State| {};
    for pair in inner.windows(2) {
        let (a, b) = (pair[0], pair[1]);
        let blocks = read_blocks(&blocks_path(archive, a, b))?;
        check_contiguous(&blocks, a + 1, b)?;
        for block in blocks {
            let height = block.height;
            match apply_and_assert_block(&mut chain, &block, &mut noop) {
                Ok(true) => result.roots_asserted += 1,
                Ok(false) => {},
                Err((committed, applied)) => {
                    return Err(format!(
                        "DIVERGED at height {height}: committed {committed}, applied {applied}"
                    ));
                },
            }
            let hash = block
                .hash
                .ok_or_else(|| format!("block {height} has no hash"))?;
            // As the from-genesis loop and `apply_p2p_block_at`: append, then
            // refresh the effective schedule from the new state (#3332).
            chain
                .add_block(block)
                .map_err(|e| format!("block {height} failed chain-continuity validation: {e}"))?;
            refresh_schedule_from_canonical_state(
                &chain.state,
                "replay_verify range applied block",
            );
            result.end_tip_hash = hash.to_string();
            result.blocks_replayed += 1;
        }
        if mode == Mode::Seed {
            seed_boundary(archive, b, &chain.state)?;
        }
    }

    result.final_root = chain.state.state_root.to_string();
    result.final_digest = canonical_digest(&chain.state)?;
    let (_bytes, end_sha, end_state) = load_cp(archive, to)?;
    result.end_file_sha3 = end_sha;
    result.end_checkpoint_digest = canonical_digest(&end_state)?;
    let end_root = end_state.state_root.to_string();
    // An end mismatch keeps the replayed facts in the report (ok = false), so
    // the seam lines show WHICH of file, digest and root disagree instead of
    // a bare failure with every fact blank.
    result.error = if end_root != result.final_root {
        Some(format!(
            "cp-{to} root {end_root} differs from the replayed root {}",
            result.final_root
        ))
    } else if result.end_checkpoint_digest != result.final_digest {
        Some(format!(
            "cp-{to}: same root, but the full-state digest differs (checkpoint {}, replayed {}): \
             a field outside the state root does not match a replay",
            result.end_checkpoint_digest, result.final_digest
        ))
    } else if result.blocks_replayed != to - from {
        Some(format!(
            "replayed {} blocks, expected {}",
            result.blocks_replayed,
            to - from
        ))
    } else {
        None
    };
    result.ok = result.error.is_none();
    Ok(result)
}

/// Seed mode at boundary `b`: write `cp-b` if missing (read back and digest
/// compared), or check an existing one (e.g. the node's own) against the
/// replayed state.
fn seed_boundary(archive: &Path, b: u64, state: &State) -> Result<(), String> {
    let live = canonical_digest(state)?;
    let path = cp_path(archive, b);
    if path.exists() {
        let (_, sha, cp) = load_cp(archive, b)?;
        let ok = cp.state_root == state.state_root && canonical_digest(&cp)? == live;
        println!("SEED_CHECK h={b} file_sha3={sha} match={ok}");
        if !ok {
            return Err(format!("existing cp-{b} does not match the seed replay"));
        }
    } else {
        let bytes =
            encode_checkpoint_archive_bytes(state, b).map_err(|e| format!("encode cp-{b}: {e}"))?;
        let back =
            decode_checkpoint_archive_bytes(&bytes, b).map_err(|e| format!("cp-{b}: {e}"))?;
        if canonical_digest(&back)? != live {
            return Err(format!("cp-{b} does not read back to the replayed state"));
        }
        write_atomic(&path, &bytes)?;
        println!(
            "SEED_WROTE h={b} file_sha3={} root={}",
            sha3_hex(&bytes),
            state.state_root
        );
    }
    Ok(())
}

// ----------------------------------------------------------------- seam check

/// The seam check over all worker reports. Empty = every range passed AND
/// the ranges join into one replay of `0..=target`.
pub fn check_seams(target: u64, results: &[RangeResult]) -> Vec<String> {
    let mut failures = Vec::new();
    if results.is_empty() {
        return vec!["no range reports: nothing was replayed".into()];
    }
    let mut sorted: Vec<&RangeResult> = results.iter().collect();
    sorted.sort_by_key(|r| (r.from, r.to));
    if sorted[0].from != 0 || sorted[0].start_anchor != "genesis" {
        failures.push(format!(
            "first range starts at {} (anchor {:?}), not at the genesis anchor 0",
            sorted[0].from, sorted[0].start_anchor
        ));
    }
    if sorted[sorted.len() - 1].to != target {
        failures.push(format!(
            "last range ends at {}, not at {target}",
            sorted[sorted.len() - 1].to
        ));
    }
    let is_digest = |s: &str| s.len() == 64 && s.bytes().all(|c| c.is_ascii_hexdigit());
    for r in &sorted {
        let id = format!("range {}..={}", r.from, r.to);
        if !r.ok {
            failures.push(format!(
                "{id}: FAILED: {}",
                r.error.as_deref().unwrap_or("no reason given")
            ));
            continue;
        }
        if r.to <= r.from || r.blocks_replayed != r.to - r.from {
            failures.push(format!(
                "{id}: replayed {} blocks, expected {}",
                r.blocks_replayed,
                r.to.saturating_sub(r.from)
            ));
        }
        // Vacuity guard: a range that applied nothing ends where it began.
        // (Chain 888 blocks carry no root commitment, so `roots_asserted` is
        // 0 there; the end-checkpoint digest is the range's assertion.)
        if r.final_digest == r.start_digest {
            failures.push(format!(
                "{id}: the state did not change across the range; nothing was applied"
            ));
        }
        for (name, v) in [
            ("start_file_sha3", &r.start_file_sha3),
            ("start_digest", &r.start_digest),
            ("end_file_sha3", &r.end_file_sha3),
            ("end_checkpoint_digest", &r.end_checkpoint_digest),
            ("final_digest", &r.final_digest),
        ] {
            if !is_digest(v) {
                failures.push(format!("{id}: {name} is missing or not a digest"));
            }
        }
        if r.final_digest != r.end_checkpoint_digest {
            failures.push(format!(
                "{id}: replayed state digest differs from its end checkpoint"
            ));
        }
    }
    for pair in sorted.windows(2) {
        let (k, n) = (pair[0], pair[1]);
        let seam = format!("seam at {}", k.to);
        if k.to != n.from {
            failures.push(if k.to < n.from {
                format!("gap: heights {}..={} are in no range", k.to + 1, n.from)
            } else {
                format!(
                    "overlap: ranges {}..={} and {}..={}",
                    k.from, k.to, n.from, n.to
                )
            });
            continue;
        }
        if k.end_file_sha3 != n.start_file_sha3 {
            failures.push(format!(
                "{seam}: range ended on a different checkpoint file than the next started from"
            ));
        }
        if k.final_digest != n.start_digest {
            failures.push(format!("{seam}: full-state digest differs across the seam"));
        }
        if k.final_root != n.start_root {
            failures.push(format!("{seam}: state root differs across the seam"));
        }
        if k.end_tip_hash.is_empty() || k.end_tip_hash != n.start_tip_hash {
            failures.push(format!(
                "{seam}: the block the range ended on is not the block the next range's window ends on"
            ));
        }
    }
    failures
}

// ----------------------------------------------------------------- parallel

fn parse_result_line(stdout: &str) -> Option<RangeResult> {
    stdout
        .lines()
        .rev()
        .find_map(|l| l.strip_prefix("RANGE_RESULT "))
        .and_then(|json| serde_json::from_str(json).ok())
}

fn parallel(archive: &Path, jobs: usize, to: Option<u64>) -> Result<bool, String> {
    let boundaries = read_boundaries(archive)?;
    let target = to.unwrap_or(*boundaries.last().unwrap_or(&0));
    if !boundaries.contains(&target) || target == 0 {
        return Err(format!("TO {target} must be a non-zero archive boundary"));
    }
    let heights: Vec<u64> = boundaries.into_iter().filter(|&b| b <= target).collect();
    // Ascending; workers pop() from the END, so the latest (costliest: state
    // grows with height) ranges start first.
    let plan: Vec<(u64, u64)> = heights.windows(2).map(|w| (w[0], w[1])).collect();
    let exe = std::env::current_exe().map_err(|e| format!("current_exe: {e}"))?;
    println!("PLAN ranges={} jobs={jobs} target={target}", plan.len());

    // determinism-ok: offline tool; wall time is reported only
    let started = std::time::Instant::now();
    let queue = Arc::new(Mutex::new(plan.clone()));
    let results = Arc::new(Mutex::new(Vec::new()));
    let mut handles = Vec::new();
    for _ in 0..jobs.max(1) {
        let (queue, results, exe, archive) = (
            Arc::clone(&queue),
            Arc::clone(&results),
            exe.clone(),
            archive.to_path_buf(),
        );
        handles.push(std::thread::spawn(move || {
            loop {
                let next = queue.lock().map(|mut q| q.pop()).unwrap_or(None);
                let Some((a, b)) = next else { break };
                let out = std::process::Command::new(&exe)
                    .arg("--range-worker")
                    .arg(&archive)
                    .arg(a.to_string())
                    .arg(b.to_string())
                    .output();
                let report = match out {
                    Ok(out) => {
                        let stdout = String::from_utf8_lossy(&out.stdout);
                        parse_result_line(&stdout).unwrap_or_else(|| {
                            let err = String::from_utf8_lossy(&out.stderr);
                            let tail: String =
                                err.lines().rev().take(3).collect::<Vec<_>>().join(" | ");
                            RangeResult::failed(
                                a,
                                b,
                                format!(
                                    "worker printed no RANGE_RESULT (exit {:?}): {tail}",
                                    out.status.code()
                                ),
                            )
                        })
                    },
                    Err(e) => RangeResult::failed(a, b, format!("could not start worker: {e}")),
                };
                println!(
                    "RANGE {}..={} ok={} anchor={} blocks={} roots={} secs={:.1}{}",
                    report.from,
                    report.to,
                    report.ok,
                    report.start_anchor,
                    report.blocks_replayed,
                    report.roots_asserted,
                    report.wall_secs,
                    report
                        .error
                        .as_deref()
                        .map(|e| format!(" error={e}"))
                        .unwrap_or_default()
                );
                if let Ok(mut r) = results.lock() {
                    r.push(report);
                }
            }
        }));
    }
    for h in handles {
        let _ = h.join();
    }
    let wall = started.elapsed().as_secs_f64();
    let results = results.lock().map(|r| r.clone()).unwrap_or_default();
    if results.len() != plan.len() {
        println!(
            "SEAM_BROKEN: {} of {} ranges reported",
            results.len(),
            plan.len()
        );
        return Ok(false);
    }
    let mut sorted = results.clone();
    sorted.sort_by_key(|r| r.from);
    for pair in sorted.windows(2) {
        let (k, n) = (&pair[0], &pair[1]);
        println!(
            "SEAM h={} file={} digest={} root={} block={}",
            k.to,
            if k.end_file_sha3 == n.start_file_sha3 {
                "same"
            } else {
                "DIFFERENT"
            },
            if !k.final_digest.is_empty() && k.final_digest == n.start_digest {
                "same"
            } else {
                "DIFFERENT"
            },
            if !k.final_root.is_empty() && k.final_root == n.start_root {
                "same"
            } else {
                "DIFFERENT"
            },
            if !k.end_tip_hash.is_empty() && k.end_tip_hash == n.start_tip_hash {
                "same"
            } else {
                "DIFFERENT"
            },
        );
    }
    let failures = check_seams(target, &results);
    // determinism-ok: offline tool; timing summary is printed only, never part of a verdict
    let worker_secs: f64 = results.iter().map(|r| r.wall_secs).sum();
    // determinism-ok: offline tool; timing summary is printed only, never part of a verdict
    let longest = results.iter().map(|r| r.wall_secs).fold(0.0, f64::max);
    println!(
        "TIMING wall_secs={wall:.1} sum_of_range_secs={worker_secs:.1} longest_range_secs={longest:.1}"
    );
    if failures.is_empty() {
        let blocks: u64 = results.iter().map(|r| r.blocks_replayed).sum();
        let roots: u64 = results.iter().map(|r| r.roots_asserted).sum();
        println!(
            "SEAMS_OK: 0..={target} in {} ranges, {blocks} blocks, {roots} committed roots, {} seams equal (file, full-state digest, root, boundary block)",
            results.len(),
            results.len() - 1
        );
        Ok(true)
    } else {
        for f in &failures {
            println!("SEAM_FAIL {f}");
        }
        println!("SEAM_BROKEN: {} failure(s)", failures.len());
        Ok(false)
    }
}

// ----------------------------------------------------------------- corrupt (tests)

fn corrupt(archive: &Path, h: u64, kind: &str) -> Result<(), String> {
    install_protocol(archive)?;
    if kind == "window" {
        // Swap the boundary block in window-H for a different block at the
        // same height that keeps the original hash field: only a comparison
        // with the archived blocks can see it.
        let path = window_path(archive, h);
        let bytes = std::fs::read(&path).map_err(|e| format!("read {}: {e}", path.display()))?;
        let backup = path.with_extension("bin.orig");
        if !backup.exists() {
            write_atomic(&backup, &bytes)?;
        }
        let mut window = read_blocks(&path)?;
        let tip = window.last_mut().ok_or("empty window")?;
        tip.metadata.insert("r48-corrupt".into(), "swapped".into());
        write_atomic(
            &path,
            &bincode::serialize(&window).map_err(|e| e.to_string())?,
        )?;
        println!(
            "CORRUPTED window-{h} kind=window backup={}",
            backup.display()
        );
        return Ok(());
    }
    let (bytes, _, mut state) = load_cp(archive, h)?;
    let backup = cp_path(archive, h).with_extension("ckpt.orig");
    if !backup.exists() {
        write_atomic(&backup, &bytes)?;
    }
    match kind {
        // In the state root: the stored root field is left as it was, so only
        // a recomputation (or the next block's root) can see it.
        "root" => {
            state.spent_oracle_nonces.insert("r48-corrupt".into());
        },
        // Outside the state root: invisible to every root comparison.
        "nonroot" => {
            state
                .spent_oracle_nonces_height
                .insert("r48-corrupt".into(), 0);
        },
        other => return Err(format!("unknown corruption kind {other:?}")),
    }
    let out = encode_checkpoint_archive_bytes(&state, h).map_err(|e| format!("encode: {e}"))?;
    write_atomic(&cp_path(archive, h), &out)?;
    println!("CORRUPTED cp-{h} kind={kind} backup={}", backup.display());
    Ok(())
}

// ----------------------------------------------------------------- cli

/// `replay_verify --range-*` entry point. Returns the process exit code.
/// An optional comma-separated height list (`53100,53142`); absent = none.
fn parse_heights(arg: Option<&str>) -> Result<Vec<u64>, String> {
    let Some(list) = arg else {
        return Ok(Vec::new());
    };
    list.split(',')
        .map(|h| {
            h.trim()
                .parse::<u64>()
                .map_err(|_| format!("not a height: {h:?}"))
        })
        .collect()
}

pub fn main(args: &[String]) -> i32 {
    let _ = env_logger::try_init();
    let arg = |i: usize| args.get(i).map(String::as_str);
    let num = |i: usize| arg(i).and_then(|v| v.parse::<u64>().ok());
    let outcome: Result<i32, String> = match (arg(0), arg(1)) {
        (Some("--range-export"), Some(db)) => match (arg(2), num(3), num(4)) {
            // Nothing may follow the optional list: a space-separated list
            // would otherwise apply only its first height.
            (Some(_), Some(_), Some(_)) if arg(6).is_some() => Err(format!(
                "unexpected argument after the extra heights: {:?}\n{USAGE}",
                arg(6).unwrap_or("")
            )),
            (Some(a), Some(every), Some(to)) => parse_heights(arg(5))
                .and_then(|extra| export(Path::new(db), Path::new(a), every, to, &extra))
                .map(|_| 0),
            _ => Err(USAGE.into()),
        },
        (Some("--range-node-checkpoints"), Some(db)) => match (arg(2), num(3)) {
            (Some(o), Some(every)) => {
                node_checkpoints(Path::new(db), Path::new(o), every).map(|_| 0)
            },
            _ => Err(USAGE.into()),
        },
        (Some("--range-seed"), Some(a)) => {
            let archive = Path::new(a);
            read_boundaries(archive).and_then(|b| {
                let to = num(2).unwrap_or(*b.last().unwrap_or(&0));
                let r = run_range(archive, 0, to, Mode::Seed);
                println!(
                    "SEED 0..={to} ok={} blocks={} roots={} secs={:.1}{}",
                    r.ok,
                    r.blocks_replayed,
                    r.roots_asserted,
                    r.wall_secs,
                    r.error
                        .as_deref()
                        .map(|e| format!(" error={e}"))
                        .unwrap_or_default()
                );
                Ok(if r.ok { 0 } else { 1 })
            })
        },
        (Some("--range-worker"), Some(a)) => match (num(2), num(3)) {
            (Some(from), Some(to)) => {
                let r = run_range(Path::new(a), from, to, Mode::Verify);
                let code = if r.ok { 0 } else { 1 };
                serde_json::to_string(&r)
                    .map(|json| {
                        println!("RANGE_RESULT {json}");
                        code
                    })
                    .map_err(|e| e.to_string())
            },
            _ => Err(USAGE.into()),
        },
        (Some("--range-parallel"), Some(a)) => match arg(2).and_then(|v| v.parse::<usize>().ok()) {
            Some(jobs) => parallel(Path::new(a), jobs, num(3)).map(|ok| if ok { 0 } else { 1 }),
            None => Err(USAGE.into()),
        },
        (Some("--range-corrupt"), Some(a)) => match (num(2), arg(3)) {
            (Some(h), Some(kind)) => corrupt(Path::new(a), h, kind).map(|_| 0),
            _ => Err(USAGE.into()),
        },
        _ => Err(USAGE.into()),
    };
    match outcome {
        Ok(code) => code,
        Err(e) => {
            eprintln!("{e}");
            2
        },
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Codex round 25 (#273): off Unix the overlap guard cannot be trusted
    /// (Windows prefixes), so every writing mode refuses with a fixed error,
    /// before creating anything. On Unix the same inputs pass.
    #[test]
    fn the_output_guard_fails_closed_off_unix() {
        let root = std::env::temp_dir().join(format!("wrfcoin-r48-guard-{}", fastrand::u64(..)));
        std::fs::create_dir_all(&root).expect("mkdir");
        let db = root.join("chain.redb");
        std::fs::write(&db, b"db").expect("db");
        let out = root.join("archive");
        assert_eq!(
            output_guard(false, &db, &out),
            Err(NON_UNIX_OUTPUT_REFUSAL.to_string())
        );
        assert!(
            !out.exists(),
            "the refused guard created the output directory"
        );
        assert_eq!(output_guard(true, &db, &out), Ok(()));
        let _ = std::fs::remove_dir_all(&root);
    }

    const D1: &str = "1111111111111111111111111111111111111111111111111111111111111111";
    const D2: &str = "2222222222222222222222222222222222222222222222222222222222222222";
    const D3: &str = "3333333333333333333333333333333333333333333333333333333333333333";

    /// A passing report for `from..=to` whose start/end facts are `s`/`e`.
    fn r(from: u64, to: u64, s: &str, e: &str) -> RangeResult {
        RangeResult {
            from,
            to,
            blocks_replayed: to - from,
            roots_asserted: to - from,
            start_file_sha3: s.into(),
            start_digest: s.into(),
            start_root: format!("root-{s}"),
            start_anchor: if from == 0 { "genesis" } else { "none" }.into(),
            start_tip_hash: if from == 0 {
                "genesis".into()
            } else {
                format!("blk-{from}")
            },
            end_file_sha3: e.into(),
            end_checkpoint_digest: e.into(),
            final_digest: e.into(),
            final_root: format!("root-{e}"),
            end_tip_hash: format!("blk-{to}"),
            ok: true,
            error: None,
            wall_secs: 1.0,
        }
    }

    fn good() -> Vec<RangeResult> {
        vec![r(0, 10, D1, D2), r(10, 20, D2, D3)]
    }

    #[test]
    fn joined_ranges_pass_the_seam_check() {
        assert_eq!(check_seams(20, &good()), Vec::<String>::new());
    }

    #[test]
    fn nothing_replayed_is_not_a_pass() {
        assert!(!check_seams(20, &[]).is_empty());
    }

    #[test]
    fn a_failed_range_fails() {
        let mut v = good();
        v[1].ok = false;
        v[1].error = Some("DIVERGED".into());
        assert!(check_seams(20, &v).iter().any(|f| f.contains("FAILED")));
    }

    #[test]
    fn a_range_that_replayed_nothing_fails() {
        // A severed worker: started and "ended" on the same state, no blocks.
        let mut v = good();
        v[0].blocks_replayed = 0;
        v[0].roots_asserted = 0;
        let f = check_seams(20, &v);
        assert!(f.iter().any(|f| f.contains("replayed 0 blocks")), "{f:?}");
        // Even when it claims the right block count, an unchanged state is
        // caught (its end checkpoint would have to equal its start).
        let mut v = good();
        v[0].final_digest = D1.into();
        v[0].end_checkpoint_digest = D1.into();
        v[0].end_file_sha3 = D1.into();
        v[1].start_digest = D1.into();
        v[1].start_file_sha3 = D1.into();
        let f = check_seams(20, &v);
        assert!(f.iter().any(|f| f.contains("did not change")), "{f:?}");
    }

    #[test]
    fn a_gap_or_overlap_fails() {
        let v = vec![r(0, 10, D1, D2), r(12, 20, D2, D3)];
        assert!(check_seams(20, &v).iter().any(|f| f.starts_with("gap")));
        let v = vec![r(0, 12, D1, D2), r(10, 20, D2, D3)];
        assert!(check_seams(20, &v).iter().any(|f| f.starts_with("overlap")));
        let v = vec![r(10, 20, D2, D3)];
        assert!(
            check_seams(20, &v)
                .iter()
                .any(|f| f.contains("genesis anchor"))
        );
        assert!(
            check_seams(30, &good())
                .iter()
                .any(|f| f.contains("not at 30"))
        );
    }

    #[test]
    fn a_seam_with_equal_roots_but_different_state_fails() {
        // The seam-blindness case: roots agree, the rest of the state does not.
        let mut v = good();
        v[1].start_digest = D1.into();
        assert_eq!(v[0].final_root, v[1].start_root, "roots still agree");
        let f = check_seams(20, &v);
        assert!(
            f.iter()
                .any(|f| f.contains("full-state digest differs across the seam")),
            "{f:?}"
        );
    }

    /// Codex #272: equal state on both sides of a seam is not enough; both
    /// sides must stand on the same block at the boundary height.
    #[test]
    fn a_seam_with_a_swapped_boundary_block_fails() {
        let mut v = good();
        v[1].start_tip_hash = "blk-other".into();
        let f = check_seams(20, &v);
        assert!(
            f.iter()
                .any(|f| f.contains("seam at 10: the block the range ended on")),
            "{f:?}"
        );
        let mut v = good();
        v[0].end_tip_hash = String::new();
        v[1].start_tip_hash = String::new();
        assert!(
            !check_seams(20, &v).is_empty(),
            "blank hashes are not a match"
        );
    }

    #[test]
    fn a_seam_across_different_checkpoint_files_fails() {
        let mut v = good();
        v[1].start_file_sha3 = D1.into();
        let f = check_seams(20, &v);
        assert!(
            f.iter().any(|f| f.contains("different checkpoint file")),
            "{f:?}"
        );
    }

    #[test]
    fn a_range_whose_end_differs_from_its_checkpoint_fails_even_if_marked_ok() {
        let mut v = good();
        v[0].end_checkpoint_digest = D3.into();
        assert!(!check_seams(20, &v).is_empty());
    }

    #[test]
    fn missing_digests_fail() {
        let mut v = good();
        v[0].final_digest = String::new();
        v[1].start_digest = String::new();
        let f = check_seams(20, &v);
        assert!(
            f.iter().any(|f| f.contains("final_digest is missing")),
            "{f:?}"
        );
    }
}
