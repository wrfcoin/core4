//! `light_node` (#2188): follow a WRFCoin node by headers and verify without
//! trusting it.
//!
//! ```text
//! light_node --node http://127.0.0.1:8556 --trust trust.json \
//!            [--secret node-secret.bin] [--da required|when-committed|off] \
//!            [--trust-served-da-root] [--poll-secs 10] [--max N] [--checkpoint ckpt.json]
//! ```
//!
//! `trust.json` is the operator-verified starting point (NEVER fetched from
//! the node being followed):
//!
//! ```json
//! { "height": 0, "hash_hex": "<64 hex>",
//!   "producer_history": [ { "epoch": 0, "effective_height": 0,
//!       "members": [ { "producer_id": "mango", "payout_address": "0x…", "public_key_hex": "<64 hex>" } ] } ] }
//! ```
//!
//! Every header is accepted only after the checks in
//! `wrfcoin_da::light_client`: recomputed hash, chain linkage, producer
//! signature by a member of the tracked set, set transitions signed by a
//! current member, optional finality certificate, and data-availability
//! sampling when the header commits a DA root (#2185). `--trust-served-da-root`
//! opts into sampling against the root the *server* computes — labelled as
//! trusting the server, off by default.

use std::path::PathBuf;
use std::time::Duration;

use async_trait::async_trait;
use serde::{Deserialize, Serialize};
use wrfcoin_da::{
    ChunkResponse, DaCommitment, DaPolicy, HeaderCommit, HeaderSource, LightCheckpoint,
    LightClient, LightClientConfig, PeerPenalty, SampleFetchError, SamplePenalty, SampleSource,
    SamplingConfig, SyncError,
};
use wrfcoin_shared_protocol::blockchain::light_header::LightHeader;
use wrfcoin_shared_protocol::consensus::producer_authority::resolve_authorized_producers_at;
use wrfcoin_shared_protocol::consensus::producer_set::{ProducerMember, ProducerSetChange};
use wrfcoin_shared_protocol::crypto::chain_binding::ChainIdentity;
use wrfcoin_shared_protocol::crypto::hash::Hash;

#[derive(Debug, Deserialize)]
struct TrustMember {
    producer_id: String,
    payout_address: String,
    public_key_hex: String,
}

#[derive(Debug, Deserialize)]
struct TrustChange {
    epoch: u64,
    effective_height: u64,
    members: Vec<TrustMember>,
}

#[derive(Debug, Deserialize)]
struct TrustFile {
    height: u64,
    hash_hex: String,
    producer_history: Vec<TrustChange>,
}

impl TrustFile {
    fn into_checkpoint(self) -> Result<LightCheckpoint, String> {
        let bytes = hex::decode(self.hash_hex.trim()).map_err(|e| format!("hash_hex: {e}"))?;
        let hash: [u8; 32] = bytes
            .try_into()
            .map_err(|_| "hash_hex must be 32 bytes".to_string())?;
        let mut history = Vec::with_capacity(self.producer_history.len());
        for change in self.producer_history {
            let mut members = Vec::with_capacity(change.members.len());
            for m in change.members {
                let key = hex::decode(m.public_key_hex.trim())
                    .map_err(|e| format!("member {}: public_key_hex: {e}", m.producer_id))?;
                let public_key: [u8; 32] = key.try_into().map_err(|_| {
                    format!("member {}: public key must be 32 bytes", m.producer_id)
                })?;
                members.push(ProducerMember {
                    producer_id: m.producer_id,
                    payout_address: m.payout_address,
                    public_key,
                });
            }
            history.push(ProducerSetChange::new(
                change.epoch,
                change.effective_height,
                members,
            ));
        }
        Ok(LightCheckpoint {
            height: self.height,
            hash: Hash::from_bytes(hash),
            producer_history: history,
        })
    }
}

#[derive(Debug, Deserialize)]
struct Envelope<T> {
    ok: bool,
    data: Option<T>,
    error: Option<serde_json::Value>,
}

#[derive(Debug, Deserialize)]
struct HeaderData {
    header: LightHeader,
    da_commitment: DaCommitment,
}

#[derive(Debug, Deserialize)]
struct ChunkData {
    proof: wrfcoin_da::ChunkInclusionProof,
}

struct HttpSource {
    client: reqwest::Client,
    node: String,
    trust_served_da_root: bool,
}

#[async_trait]
impl HeaderSource for HttpSource {
    async fn header_at(
        &self,
        height: u64,
    ) -> Result<Option<(LightHeader, HeaderCommit)>, SyncError> {
        let url = format!("{}/chain/header/{height}", self.node);
        let resp = self
            .client
            .get(&url)
            .send()
            .await
            .map_err(|e| SyncError::Source(format!("GET {url}: {e}")))?;
        if resp.status() == reqwest::StatusCode::NOT_FOUND {
            return Ok(None);
        }
        let env: Envelope<HeaderData> = resp
            .json()
            .await
            .map_err(|e| SyncError::Source(format!("GET {url}: body: {e}")))?;
        let Some(data) = env.data.filter(|_| env.ok) else {
            return Err(SyncError::Source(format!("GET {url}: {:?}", env.error)));
        };
        // The commitment a light node samples against comes from the header's
        // own metadata (#2185); the served root is used only when the operator
        // explicitly chose to trust this server for it.
        let da_commitment =
            wrfcoin_da::parse_da_commitment(&data.header).or(if self.trust_served_da_root {
                Some(data.da_commitment)
            } else {
                None
            });
        Ok(Some((
            data.header,
            HeaderCommit {
                da_commitment,
                ..Default::default()
            },
        )))
    }
}

#[async_trait]
impl SampleSource for HttpSource {
    async fn fetch(
        &self,
        _peer: &str,
        height: u64,
        index: u16,
    ) -> Result<ChunkResponse, SampleFetchError> {
        let url = format!("{}/da/chunk/{height}/{index}", self.node);
        let resp = self
            .client
            .get(&url)
            .send()
            .await
            .map_err(|e| SampleFetchError::Transport(e.to_string()))?;
        match resp.status() {
            reqwest::StatusCode::NOT_FOUND => return Err(SampleFetchError::Missing),
            reqwest::StatusCode::TOO_MANY_REQUESTS | reqwest::StatusCode::SERVICE_UNAVAILABLE => {
                return Err(SampleFetchError::Refused(resp.status().to_string()));
            },
            _ => {},
        }
        let env: Envelope<ChunkData> = resp
            .json()
            .await
            .map_err(|e| SampleFetchError::Transport(format!("body: {e}")))?;
        match env.data {
            Some(data) if env.ok => Ok(ChunkResponse { proof: data.proof }),
            _ => Err(SampleFetchError::Refused(format!("{:?}", env.error))),
        }
    }
}

struct LogPenalty;

impl PeerPenalty for LogPenalty {
    fn penalize(&self, peer: &str, reason: SamplePenalty) {
        eprintln!("[light_node] penalty: peer {peer}: {reason:?}");
    }
}

#[derive(Debug, Serialize)]
struct Report<'a> {
    trusted_height: u64,
    trusted_hash: String,
    stats: &'a wrfcoin_da::LightClientStats,
}

fn arg(args: &[String], name: &str) -> Option<String> {
    args.iter()
        .position(|a| a == name)
        .and_then(|i| args.get(i + 1))
        .cloned()
}

fn usage() -> ! {
    eprintln!(
        // secret-leak-ok: static usage text; `--secret <file>` is the flag name, no secret value is interpolated
        "usage: light_node --node <url> --trust <trust.json> [--secret <file>] \
         [--da required|when-committed|off] [--trust-served-da-root] [--poll-secs N] \
         [--max N] [--checkpoint <file>] [--chain-id ID --network-id ID]"
    );
    std::process::exit(64);
}

/// Load this node's private sampling secret, or create one.
///
/// The secret is what keeps sample indices unpredictable to the serving node
/// (#3124), so (review of core4#3128):
/// * a new secret file is created exclusively with mode 0600 (owner only);
/// * an existing file is opened via `open_owner_only_key_file` (regular file,
///   not a symlink, mode 0600/0400 on Unix / owner-only ACL on Windows);
/// * an existing file that is too short, too permissive, or cannot be read is
///   REFUSED rather than silently replaced: replacing it would hide a truncated
///   or tampered secret and change which chunks this node samples.
fn load_or_create_secret_at(path: &std::path::Path) -> Result<Vec<u8>, String> {
    match std::fs::symlink_metadata(path) {
        Ok(_) => {
            let mut file =
                wrfcoin_shared_protocol::security::key_file::open_owner_only_key_file(path)
                    .map_err(|e| format!("cannot read node secret {}: {e}", path.display()))?;
            let mut bytes = Vec::new();
            std::io::Read::read_to_end(&mut file, &mut bytes)
                .map_err(|e| format!("cannot read node secret {}: {e}", path.display()))?;
            if bytes.len() >= wrfcoin_da::NODE_SECRET_MIN_LEN {
                return Ok(bytes);
            }
            return Err(format!(
                // secret-leak-ok: reports only the file path, the observed length and the minimum constant, never secret bytes
                "node secret {} is {} bytes, shorter than the {}-byte minimum; refusing to replace it (remove it deliberately to generate a new one)",
                path.display(),
                bytes.len(),
                wrfcoin_da::NODE_SECRET_MIN_LEN
            ));
        },
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {},
        Err(e) => return Err(format!("cannot read node secret {}: {e}", path.display())),
    }
    let mut secret = vec![0u8; 32];
    // determinism-ok: the light node's private sampling secret, generated once on this client and never sent anywhere; it selects which chunks THIS node samples and touches no consensus state
    rand::RngCore::fill_bytes(&mut rand::rngs::OsRng, &mut secret);
    let mut options = std::fs::OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    let written = options
        .open(path)
        .and_then(|mut file| std::io::Write::write_all(&mut file, &secret));
    if let Err(e) = written {
        eprintln!(
            "[light_node] could not persist node secret to {}: {e} (using an ephemeral secret for this run)",
            path.display()
        );
    }
    Ok(secret)
}

fn load_or_create_secret(path: Option<PathBuf>) -> Vec<u8> {
    let path = path.unwrap_or_else(|| PathBuf::from("light-node-secret.bin"));
    load_or_create_secret_at(&path).unwrap_or_else(|e| {
        eprintln!("[light_node] {e}");
        std::process::exit(78)
    })
}

#[tokio::main]
async fn main() {
    let args: Vec<String> = std::env::args().collect();
    let node = arg(&args, "--node").unwrap_or_else(|| usage());
    let trust_path = arg(&args, "--trust").unwrap_or_else(|| usage());
    let da_policy = match arg(&args, "--da").as_deref() {
        None | Some("when-committed") => DaPolicy::WhenCommitted,
        Some("required") => DaPolicy::Required,
        Some("off") => DaPolicy::Off,
        Some(other) => {
            eprintln!("unknown --da value {other:?}");
            usage()
        },
    };
    let trust_served_da_root = args.iter().any(|a| a == "--trust-served-da-root");
    let poll_secs: u64 = arg(&args, "--poll-secs")
        .and_then(|v| v.parse().ok())
        .unwrap_or(10);
    let max: u64 = arg(&args, "--max")
        .and_then(|v| v.parse().ok())
        .unwrap_or(u64::MAX);
    let checkpoint_path = arg(&args, "--checkpoint").map(PathBuf::from);
    let secret = load_or_create_secret(arg(&args, "--secret").map(PathBuf::from));
    // determinism-ok: light-node client identity selection; this binary verifies headers and never produces state
    let chain_id_env = std::env::var("WRFCOIN_CHAIN_ID").ok();
    // determinism-ok: light-node client identity selection; this binary verifies headers and never produces state
    let network_id_env = std::env::var("WRFCOIN_NETWORK_ID").ok();
    let chain_id = arg(&args, "--chain-id").or(chain_id_env);
    let network_id = arg(&args, "--network-id").or(network_id_env);
    let (Some(chain_id), Some(network_id)) = (chain_id, network_id) else {
        eprintln!(
            "chain identity required: --chain-id/--network-id or WRFCOIN_CHAIN_ID/WRFCOIN_NETWORK_ID"
        );
        usage()
    };

    // Resume from a saved checkpoint when one exists; otherwise start from trust.
    // Only a MISSING checkpoint file falls back to the trust file. A checkpoint
    // that exists but cannot be read, parses badly, or is older than the trust
    // anchor is refused: silently starting from an older trust point would
    // discard the last trusted restart point.
    let saved = match checkpoint_path.as_deref() {
        None => None,
        Some(p) => match load_checkpoint_file(p).and_then(|cp| match cp {
            Some(cp) => check_not_stale(&cp, &trust_path).map(|()| Some(cp)),
            None => Ok(None),
        }) {
            Ok(cp) => cp,
            Err(e) => {
                eprintln!("checkpoint {}: {e}", p.display());
                std::process::exit(e.exit_code())
            },
        },
    };
    let checkpoint = match saved {
        Some(cp) => cp,
        None => {
            let raw = std::fs::read_to_string(&trust_path).unwrap_or_else(|e| {
                eprintln!("cannot read {trust_path}: {e}");
                std::process::exit(66)
            });
            let trust: TrustFile = serde_json::from_str(&raw).unwrap_or_else(|e| {
                eprintln!("trust file invalid: {e}");
                std::process::exit(65)
            });
            trust.into_checkpoint().unwrap_or_else(|e| {
                eprintln!("trust file invalid: {e}");
                std::process::exit(65)
            })
        },
    };

    let cfg = LightClientConfig {
        sampling: SamplingConfig::default(),
        identity: ChainIdentity::new(&chain_id, &network_id),
        da_policy,
    };
    let mut client = LightClient::new(checkpoint, secret, cfg).unwrap_or_else(|e| {
        eprintln!("refusing to start: {e}");
        std::process::exit(65)
    });
    let source = HttpSource {
        client: reqwest::Client::builder()
            .timeout(Duration::from_secs(20))
            .build()
            .expect("reqwest client"),
        node: node.trim_end_matches('/').to_string(),
        trust_served_da_root,
    };
    // One HTTP node is one peer; the sampler's distinct-peer corroboration
    // needs `distinct_peers_required` distinct servers. With a single node
    // the outcome is honest: a missing chunk reads Inconclusive, not
    // Unavailable, so a lone server cannot be accused — nor trusted.
    let peers = vec![source.node.clone()];

    eprintln!(
        "[light_node] following {} from trusted height {} ({}), da={da_policy:?}, served-root-trusted={trust_served_da_root}",
        source.node,
        client.trusted_height(),
        client.trusted_hash()
    );
    let mut total = 0u64;
    loop {
        match client
            .follow(
                &source,
                &source,
                &LogPenalty,
                &peers,
                max.saturating_sub(total),
            )
            .await
        {
            Ok(n) => {
                total += n;
                if n > 0 {
                    let report = Report {
                        trusted_height: client.trusted_height(),
                        trusted_hash: client.trusted_hash().to_string(),
                        stats: client.stats(),
                    };
                    println!(
                        "{}",
                        serde_json::to_string(&report).expect("report serializes")
                    );
                    if let Some(path) = &checkpoint_path {
                        // Staged + atomic: a failed save leaves the previous
                        // checkpoint exactly as it was.
                        if let Err(e) = save_checkpoint_atomic(path, client.checkpoint()) {
                            eprintln!("[light_node] checkpoint not saved: {e}");
                        }
                    }
                }
            },
            Err(SyncError::DataInconclusive { height, reason }) => {
                eprintln!(
                    "[light_node] height {height}: data availability inconclusive ({reason}); retrying"
                );
            },
            Err(e) => {
                eprintln!(
                    "[light_node] REFUSED at height {}: {e}",
                    client.trusted_height() + 1
                );
                std::process::exit(70);
            },
        }
        if total >= max {
            break;
        }
        tokio::time::sleep(Duration::from_secs(poll_secs)).await;
    }
}

// ---------------------------------------------------------------------------
// Checkpoint persistence: never lose or silently downgrade the last trusted
// restart point.
// ---------------------------------------------------------------------------

#[derive(Debug)]
enum CheckpointError {
    /// Present but unreadable (permission, I/O, is a directory, ...).
    Io(std::io::Error),
    /// Present and readable but not a valid checkpoint.
    Corrupt(String),
    /// Older than the operator's trust anchor.
    Stale { checkpoint: u64, trust: u64 },
    /// Same height as the operator's trust anchor, but disagrees on hash or
    /// effective producer set.
    ConflictingAnchor { height: u64, detail: String },
}

impl CheckpointError {
    fn exit_code(&self) -> i32 {
        match self {
            CheckpointError::Io(_) => 66,
            CheckpointError::Corrupt(_)
            | CheckpointError::Stale { .. }
            | CheckpointError::ConflictingAnchor { .. } => 65,
        }
    }
}

impl std::fmt::Display for CheckpointError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            CheckpointError::Io(e) => write!(f, "cannot read checkpoint: {e}"),
            CheckpointError::Corrupt(e) => write!(f, "checkpoint file unreadable: {e}"),
            CheckpointError::Stale { checkpoint, trust } => write!(
                f,
                "checkpoint height {checkpoint} is older than the trust file height {trust}; refusing to restart from it"
            ),
            CheckpointError::ConflictingAnchor { height, detail } => write!(
                f,
                "checkpoint height {height} conflicts with the trust file anchor ({detail}); refusing to restart from it"
            ),
        }
    }
}

/// `Ok(None)` only when the file does not exist.
fn load_checkpoint_file(path: &std::path::Path) -> Result<Option<LightCheckpoint>, CheckpointError> {
    match std::fs::read(path) {
        Ok(bytes) => serde_json::from_slice::<LightCheckpoint>(&bytes)
            .map(Some)
            .map_err(|e| CheckpointError::Corrupt(e.to_string())),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(CheckpointError::Io(e)),
    }
}

/// Refuse a checkpoint older than the trust file, or one at the same height
/// that disagrees with a structurally valid trust file on block hash,
/// effective producer set at `cp.height`, or scheduled future producer-set
/// changes (`effective_height > cp.height`).
///
/// Intentional fail-closed asymmetry: a parseable `TrustFile` with a strictly
/// higher `height` blocks restart with [`CheckpointError::Stale`] before
/// structural validation of `hash_hex` or `producer_history`, so a typo in the
/// operator's newer anchor hash cannot silently fall back to an older
/// checkpoint. At equal height, a missing, unparsable, or structurally invalid
/// trust file does not block a restart when a checkpoint already exists.
fn check_not_stale(cp: &LightCheckpoint, trust_path: &str) -> Result<(), CheckpointError> {
    let Ok(raw) = std::fs::read_to_string(trust_path) else {
        return Ok(());
    };
    let Ok(trust) = serde_json::from_str::<TrustFile>(&raw) else {
        return Ok(());
    };
    if cp.height < trust.height {
        return Err(CheckpointError::Stale {
            checkpoint: cp.height,
            trust: trust.height,
        });
    }
    if cp.height == trust.height {
        let Ok(trust_cp) = trust.into_checkpoint() else {
            return Ok(());
        };
        if trust_cp.producer_history.is_empty() {
            return Ok(());
        }
        // Validate structural history before comparing; note that a valid
        // history whose first change is effective at H+1 still anchors the
        // block hash at H and constrains the upcoming height H+1.
        let Ok(mut trust_effective) =
            resolve_authorized_producers_at(&trust_cp.producer_history, trust_cp.height)
        else {
            return Ok(());
        };
        if cp.hash.as_bytes() != trust_cp.hash.as_bytes() {
            return Err(CheckpointError::ConflictingAnchor {
                height: cp.height,
                detail: format!(
                    "hash mismatch: checkpoint {} != trust {}",
                    cp.hash.to_hex(),
                    trust_cp.hash.to_hex()
                ),
            });
        }
        let mut cp_effective =
            resolve_authorized_producers_at(&cp.producer_history, cp.height).map_err(|e| {
                CheckpointError::ConflictingAnchor {
                    height: cp.height,
                    detail: format!("checkpoint producer history invalid: {e}"),
                }
            })?;
        // Canonical member equality ignores slice ordering (matches ProducerSetChange::canonical_members).
        cp_effective.sort_by(|a, b| a.producer_id.cmp(&b.producer_id));
        trust_effective.sort_by(|a, b| a.producer_id.cmp(&b.producer_id));
        if cp_effective != trust_effective {
            return Err(CheckpointError::ConflictingAnchor {
                height: cp.height,
                detail: "effective producer set mismatch".to_string(),
            });
        }
        // Also compare scheduled future producer-set authority (effective_height > H),
        // because LightClient validates H+1 next.
        let canonical_future = |history: &[ProducerSetChange]| -> Vec<(u64, Vec<ProducerMember>)> {
            history
                .iter()
                .filter(|c| c.effective_height > cp.height)
                .map(|c| {
                    let mut members = c.members.clone();
                    members.sort_by(|a, b| a.producer_id.cmp(&b.producer_id));
                    (c.effective_height, members)
                })
                .collect()
        };
        if canonical_future(&cp.producer_history) != canonical_future(&trust_cp.producer_history) {
            return Err(CheckpointError::ConflictingAnchor {
                height: cp.height,
                detail: "scheduled future producer set mismatch".to_string(),
            });
        }
    }
    Ok(())
}

fn save_checkpoint_atomic(
    path: &std::path::Path,
    checkpoint: &LightCheckpoint,
) -> std::io::Result<()> {
    save_checkpoint_atomic_with(path, checkpoint, || Ok(()))
}

/// Stage next to `path`, fsync, run `before_rename` (test seam), rename over
/// `path`, best-effort directory sync. On any failure after the staging file
/// was created by this call, it is removed and `path` is untouched.
fn save_checkpoint_atomic_with(
    path: &std::path::Path,
    checkpoint: &LightCheckpoint,
    before_rename: impl FnOnce() -> std::io::Result<()>,
) -> std::io::Result<()> {
    let parent = match path.parent() {
        Some(p) if !p.as_os_str().is_empty() => p.to_path_buf(),
        _ => PathBuf::from("."),
    };
    let name = path
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_else(|| "checkpoint".to_string());
    // Unique staging name from pid + a process-wide counter (no wall clock). A
    // collision with a name this call did not create (AlreadyExists) is retried
    // with the next counter value, up to a bound.
    static SEQ: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    let mut before_rename = Some(before_rename);
    let mut attempt = 0u32;
    loop {
        let seq = SEQ.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let staging = parent.join(format!(".{name}.tmp-{}-{seq}", std::process::id()));
        // The seam is only consumed by an attempt that gets past create_new.
        let hook = before_rename.take().expect("hook present");
        let mut hook_slot = Some(hook);
        let r = save_checkpoint_staged(path, checkpoint, &staging, || {
            (hook_slot.take().expect("hook run once"))()
        });
        match r {
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists && attempt < 16 && hook_slot.is_some() => {
                attempt += 1;
                before_rename = hook_slot;
            },
            other => return other,
        }
    }
}

fn save_checkpoint_staged(
    path: &std::path::Path,
    checkpoint: &LightCheckpoint,
    staging: &std::path::Path,
    before_rename: impl FnOnce() -> std::io::Result<()>,
) -> std::io::Result<()> {
    use std::io::Write;
    let bytes = serde_json::to_vec(checkpoint)
        .map_err(|e| std::io::Error::new(std::io::ErrorKind::InvalidData, e))?;

    let mut opts = std::fs::OpenOptions::new();
    opts.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        opts.mode(0o600);
    }
    // create_new: if this fails the name is not ours, so return without any
    // cleanup. Cleanup is armed only after the file has been created here.
    let mut f = opts.open(staging)?;

    let result = (|| {
        f.write_all(&bytes)?;
        f.sync_all()?;
        drop(f);
        before_rename()?;
        std::fs::rename(staging, path)
    })();
    if result.is_err() {
        let _ = std::fs::remove_file(staging);
        return result;
    }
    // Published. Directory sync is best effort; a failure leaves the file in
    // place but crash-durability of the rename is not guaranteed.
    #[cfg(unix)]
    if let Some(parent) = staging.parent() {
        let parent = if parent.as_os_str().is_empty() { std::path::Path::new(".") } else { parent };
        if let Err(e) = std::fs::File::open(parent).and_then(|d| d.sync_all()) {
            eprintln!("[light_node] checkpoint saved but directory sync failed: {e}");
        }
    }
    Ok(())
}

#[cfg(test)]
mod checkpoint_tests {
    use super::*;

    fn dir(tag: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("light-node-ckpt-{}-{tag}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).unwrap();
        d
    }

    fn cp(height: u64) -> LightCheckpoint {
        LightCheckpoint {
            height,
            hash: Hash::from_bytes([7u8; 32]),
            producer_history: Vec::new(),
        }
    }

    fn names(d: &std::path::Path) -> Vec<String> {
        let mut v: Vec<String> = std::fs::read_dir(d)
            .unwrap()
            .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
            .collect();
        v.sort();
        v
    }

    #[test]
    fn missing_checkpoint_is_none_so_trust_start_applies() {
        let d = dir("missing");
        assert!(load_checkpoint_file(&d.join("ckpt.json")).unwrap().is_none());
    }

    #[test]
    fn unreadable_checkpoint_is_an_error_not_a_trust_fallback() {
        let d = dir("unreadable");
        // A directory at the checkpoint path: exists, cannot be read as a file.
        let p = d.join("ckpt.json");
        std::fs::create_dir(&p).unwrap();
        let err = load_checkpoint_file(&p).unwrap_err();
        assert!(matches!(err, CheckpointError::Io(_)), "{err:?}");
        assert_eq!(err.exit_code(), 66);
    }

    #[cfg(unix)]
    #[test]
    fn permission_denied_checkpoint_is_an_error_not_a_trust_fallback() {
        use std::os::unix::fs::PermissionsExt;
        let d = dir("perm");
        let p = d.join("ckpt.json");
        save_checkpoint_atomic(&p, &cp(5)).unwrap();
        std::fs::set_permissions(&p, std::fs::Permissions::from_mode(0o000)).unwrap();
        if std::fs::read(&p).is_ok() {
            eprintln!("running with DAC override (root); permission case not exercisable here");
            return;
        }
        assert!(matches!(
            load_checkpoint_file(&p),
            Err(CheckpointError::Io(_))
        ));
    }

    #[test]
    fn corrupt_checkpoint_is_refused() {
        let d = dir("corrupt");
        let p = d.join("ckpt.json");
        std::fs::write(&p, b"{not json").unwrap();
        let err = load_checkpoint_file(&p).unwrap_err();
        assert!(matches!(err, CheckpointError::Corrupt(_)), "{err:?}");
        assert_eq!(err.exit_code(), 65);
    }

    #[test]
    fn valid_checkpoint_round_trips_and_restarts() {
        let d = dir("roundtrip");
        let p = d.join("ckpt.json");
        save_checkpoint_atomic(&p, &cp(42)).unwrap();
        let got = load_checkpoint_file(&p).unwrap().unwrap();
        assert_eq!(got.height, 42);
        assert_eq!(names(&d), vec!["ckpt.json"], "no staging left behind");
    }

    #[test]
    fn interrupted_save_keeps_previous_checkpoint_byte_identical() {
        let d = dir("interrupt");
        let p = d.join("ckpt.json");
        save_checkpoint_atomic(&p, &cp(10)).unwrap();
        let before = std::fs::read(&p).unwrap();
        let r = save_checkpoint_atomic_with(&p, &cp(11), || {
            Err(std::io::Error::new(std::io::ErrorKind::Other, "injected"))
        });
        assert!(r.is_err());
        assert_eq!(std::fs::read(&p).unwrap(), before);
        assert_eq!(load_checkpoint_file(&p).unwrap().unwrap().height, 10);
        assert_eq!(names(&d), vec!["ckpt.json"], "staging must be cleaned");
    }

    #[test]
    fn existing_staging_name_is_not_ours_and_is_left_untouched() {
        let d = dir("foreign_staging");
        let p = d.join("ckpt.json");
        save_checkpoint_atomic(&p, &cp(10)).unwrap();
        let before = std::fs::read(&p).unwrap();
        let staging = d.join(".ckpt.json.tmp-foreign");
        std::fs::write(&staging, b"someone else's file").unwrap();

        let err = save_checkpoint_staged(&p, &cp(11), &staging, || Ok(())).unwrap_err();
        assert_eq!(err.kind(), std::io::ErrorKind::AlreadyExists);
        assert_eq!(std::fs::read(&staging).unwrap(), b"someone else's file");
        assert_eq!(std::fs::read(&p).unwrap(), before, "checkpoint untouched");
    }

    #[test]
    fn stale_checkpoint_older_than_trust_is_refused() {
        let d = dir("stale");
        let trust = d.join("trust.json");
        std::fs::write(
            &trust,
            br#"{"height":100,"hash_hex":"00","producer_history":[]}"#,
        )
        .unwrap();
        let t = trust.to_string_lossy().into_owned();
        let err = check_not_stale(&cp(99), &t).unwrap_err();
        assert!(matches!(err, CheckpointError::Stale { checkpoint: 99, trust: 100 }));
        assert!(check_not_stale(&cp(100), &t).is_ok());
        assert!(check_not_stale(&cp(101), &t).is_ok());
        // no trust file: restart is not blocked
        assert!(check_not_stale(&cp(1), &d.join("absent.json").to_string_lossy()).is_ok());
    }

    fn member_json(id: &str, byte: u8, payout_byte: u8) -> (ProducerMember, serde_json::Value) {
        use wrfcoin_shared_protocol::common::types::Address;
        use wrfcoin_shared_protocol::crypto::signature::{PrivateKey, PublicKey};
        use rand::SeedableRng;
        let mut rng = rand::rngs::StdRng::seed_from_u64(u64::from(byte));
        let sk = PrivateKey::generate(&mut rng);
        let pk = PublicKey::from_private_key(&sk);
        let key: [u8; 32] = pk.as_bytes().try_into().unwrap();
        let addr = Address([payout_byte; 20]).to_string();
        let m = ProducerMember {
            producer_id: id.to_string(),
            payout_address: addr.clone(),
            public_key: key,
        };
        let j = serde_json::json!({
            "producer_id": id,
            "payout_address": addr,
            "public_key_hex": hex::encode(key),
        });
        (m, j)
    }

    fn write_trust(
        path: &std::path::Path,
        height: u64,
        hash: [u8; 32],
        history: serde_json::Value,
    ) {
        let doc = serde_json::json!({
            "height": height,
            "hash_hex": hex::encode(hash),
            "producer_history": history,
        });
        std::fs::write(path, serde_json::to_vec(&doc).unwrap()).unwrap();
    }

    #[test]
    fn equal_height_anchor_accepts_match_and_refuses_hash_conflict_without_touching_files() {
        let d = dir("equal_height_hash");
        let ckpt_path = d.join("ckpt.json");
        let trust_path = d.join("trust.json");
        let (ma, ja) = member_json("alpha", 1, 0x11);
        let cp_anchor = LightCheckpoint {
            height: 100,
            hash: Hash::from_bytes([0xaa; 32]),
            producer_history: vec![ProducerSetChange::new(0, 0, vec![ma])],
        };
        save_checkpoint_atomic(&ckpt_path, &cp_anchor).unwrap();
        write_trust(
            &trust_path,
            100,
            [0xaa; 32],
            serde_json::json!([{ "epoch": 0, "effective_height": 0, "members": [ja] }]),
        );
        let t = trust_path.to_string_lossy().into_owned();
        assert!(check_not_stale(&cp_anchor, &t).is_ok());

        // Now write a conflicting hash at the exact same height.
        write_trust(
            &trust_path,
            100,
            [0xbb; 32],
            serde_json::json!([{ "epoch": 0, "effective_height": 0, "members": [ja] }]),
        );
        let ckpt_before = std::fs::read(&ckpt_path).unwrap();
        let trust_before = std::fs::read(&trust_path).unwrap();
        let err = check_not_stale(&cp_anchor, &t).unwrap_err();
        assert!(matches!(err, CheckpointError::ConflictingAnchor { height: 100, .. }));
        assert_eq!(err.exit_code(), 65);
        assert_eq!(std::fs::read(&ckpt_path).unwrap(), ckpt_before);
        assert_eq!(std::fs::read(&trust_path).unwrap(), trust_before);
    }

    #[test]
    fn equal_height_anchor_compares_effective_producer_set_and_canonical_order() {
        let d = dir("equal_height_producers");
        let trust_path = d.join("trust.json");
        let t = trust_path.to_string_lossy().into_owned();
        let (ma, ja) = member_json("alpha", 1, 0x11);
        let (mb, jb) = member_json("beta", 2, 0x22);
        let (_mc, jc) = member_json("gamma", 3, 0x33);

        // Rotation boundary: epoch 0 active before height 100, epoch 1 active at/after height 100.
        let cp_at_99 = LightCheckpoint {
            height: 99,
            hash: Hash::from_bytes([0xaa; 32]),
            producer_history: vec![
                ProducerSetChange::new(0, 0, vec![ma.clone()]),
                ProducerSetChange::new(1, 100, vec![mb.clone()]),
            ],
        };
        let cp_at_100 = LightCheckpoint {
            height: 100,
            hash: Hash::from_bytes([0xaa; 32]),
            producer_history: vec![
                ProducerSetChange::new(0, 0, vec![ma.clone()]),
                ProducerSetChange::new(1, 100, vec![mb.clone()]),
            ],
        };
        // At 99, effective set is [alpha] AND scheduled future rotation at 100 is [beta].
        // Trust omitting the scheduled rotation at 100 must be refused (LightClient validates 100 next).
        write_trust(
            &trust_path,
            99,
            [0xaa; 32],
            serde_json::json!([{ "epoch": 0, "effective_height": 0, "members": [ja] }]),
        );
        assert!(matches!(
            check_not_stale(&cp_at_99, &t),
            Err(CheckpointError::ConflictingAnchor { height: 99, .. })
        ));
        // Trust agreeing on both effective [alpha] and scheduled [beta]@100 passes.
        write_trust(
            &trust_path,
            99,
            [0xaa; 32],
            serde_json::json!([
                { "epoch": 0, "effective_height": 0, "members": [ja] },
                { "epoch": 1, "effective_height": 100, "members": [jb] }
            ]),
        );
        assert!(check_not_stale(&cp_at_99, &t).is_ok());
        // History first effective at H+1 (100) still enforces hash comparison at H (99).
        write_trust(
            &trust_path,
            99,
            [0xcc; 32],
            serde_json::json!([{ "epoch": 1, "effective_height": 100, "members": [jb] }]),
        );
        assert!(matches!(
            check_not_stale(&cp_at_99, &t),
            Err(CheckpointError::ConflictingAnchor { height: 99, .. })
        ));

        // At 100, effective set is [beta]; trust claiming [alpha] fails, trust claiming [beta] passes.
        write_trust(
            &trust_path,
            100,
            [0xaa; 32],
            serde_json::json!([{ "epoch": 0, "effective_height": 0, "members": [ja] }]),
        );
        assert!(matches!(
            check_not_stale(&cp_at_100, &t),
            Err(CheckpointError::ConflictingAnchor { height: 100, .. })
        ));
        // Equivalent representation: single epoch at height 100 with effective set [beta] matches.
        write_trust(
            &trust_path,
            100,
            [0xaa; 32],
            serde_json::json!([{ "epoch": 5, "effective_height": 50, "members": [jb] }]),
        );
        assert!(check_not_stale(&cp_at_100, &t).is_ok());

        // Changed member (payout address changed) must fail.
        let (_, jb_payout_changed) = member_json("beta", 2, 0x99);
        write_trust(
            &trust_path,
            100,
            [0xaa; 32],
            serde_json::json!([{ "epoch": 1, "effective_height": 100, "members": [jb_payout_changed] }]),
        );
        assert!(matches!(
            check_not_stale(&cp_at_100, &t),
            Err(CheckpointError::ConflictingAnchor { height: 100, .. })
        ));

        // Changed member (different key) must fail.
        write_trust(
            &trust_path,
            100,
            [0xaa; 32],
            serde_json::json!([{ "epoch": 1, "effective_height": 100, "members": [jc] }]),
        );
        assert!(matches!(
            check_not_stale(&cp_at_100, &t),
            Err(CheckpointError::ConflictingAnchor { height: 100, .. })
        ));

        // Member order equivalence: [alpha, beta] vs [beta, alpha] passes.
        let cp_two = LightCheckpoint {
            height: 100,
            hash: Hash::from_bytes([0xaa; 32]),
            producer_history: vec![ProducerSetChange::new(0, 0, vec![ma, mb])],
        };
        write_trust(
            &trust_path,
            100,
            [0xaa; 32],
            serde_json::json!([{ "epoch": 0, "effective_height": 0, "members": [jb, ja] }]),
        );
        assert!(check_not_stale(&cp_two, &t).is_ok());
    }

    #[test]
    fn restart_table_for_trust_file_states_with_and_without_checkpoint() {
        let d = dir("restart_table");
        let (ma, ja) = member_json("alpha", 1, 0x11);
        let cp_valid = LightCheckpoint {
            height: 100,
            hash: Hash::from_bytes([0xaa; 32]),
            producer_history: vec![ProducerSetChange::new(0, 0, vec![ma])],
        };

        // Case 1: missing trust file
        let missing = d.join("missing.json");
        assert!(check_not_stale(&cp_valid, &missing.to_string_lossy()).is_ok());
        assert!(std::fs::read_to_string(&missing).is_err()); // no checkpoint -> start fails (exit 66)

        // Case 2: unreadable trust file (directory)
        let unreadable = d.join("unreadable_dir");
        std::fs::create_dir(&unreadable).unwrap();
        assert!(check_not_stale(&cp_valid, &unreadable.to_string_lossy()).is_ok());
        assert!(std::fs::read_to_string(&unreadable).is_err()); // no checkpoint -> start fails (exit 66)

        // Case 3: malformed JSON trust file
        let malformed = d.join("malformed.json");
        std::fs::write(&malformed, b"{not json").unwrap();
        assert!(check_not_stale(&cp_valid, &malformed.to_string_lossy()).is_ok());
        assert!(serde_json::from_str::<TrustFile>(&std::fs::read_to_string(&malformed).unwrap()).is_err());

        // Case 4: semantically invalid trust file (short hash_hex)
        let bad_hash = d.join("bad_hash.json");
        std::fs::write(
            &bad_hash,
            serde_json::to_vec(&serde_json::json!({
                "height": 100,
                "hash_hex": "00",
                "producer_history": [{ "epoch": 0, "effective_height": 0, "members": [ja] }]
            }))
            .unwrap(),
        )
        .unwrap();
        assert!(check_not_stale(&cp_valid, &bad_hash.to_string_lossy()).is_ok());
        let parsed_bad_hash: TrustFile =
            serde_json::from_str(&std::fs::read_to_string(&bad_hash).unwrap()).unwrap();
        assert!(parsed_bad_hash.into_checkpoint().is_err());

        // Case 4b: malformed-newer trust file (short hash_hex at height 101 > cp height 100)
        // deliberately returns Stale before structural validation (fail-closed against downgrade).
        let bad_hash_newer = d.join("bad_hash_newer.json");
        std::fs::write(
            &bad_hash_newer,
            serde_json::to_vec(&serde_json::json!({
                "height": 101,
                "hash_hex": "00",
                "producer_history": [{ "epoch": 0, "effective_height": 0, "members": [ja] }]
            }))
            .unwrap(),
        )
        .unwrap();
        assert!(matches!(
            check_not_stale(&cp_valid, &bad_hash_newer.to_string_lossy()),
            Err(CheckpointError::Stale { checkpoint: 100, trust: 101 })
        ));

        // Case 5: semantically invalid trust file (empty producer_history)
        let empty_hist = d.join("empty_hist.json");
        write_trust(&empty_hist, 100, [0xbb; 32], serde_json::json!([]));
        assert!(check_not_stale(&cp_valid, &empty_hist.to_string_lossy()).is_ok());

        // Case 6: semantically invalid trust file (non-monotonic producer_history)
        let non_mono = d.join("non_mono.json");
        write_trust(
            &non_mono,
            100,
            [0xbb; 32],
            serde_json::json!([
                { "epoch": 2, "effective_height": 50, "members": [ja] },
                { "epoch": 1, "effective_height": 10, "members": [ja] }
            ]),
        );
        assert!(check_not_stale(&cp_valid, &non_mono.to_string_lossy()).is_ok());
    }

    #[test]
    fn newer_checkpoint_vs_older_trust_anchor_compares_height_only_no_ancestry_proof() {
        let d = dir("newer_vs_older");
        let (ma, _ja) = member_json("alpha", 1, 0x11);
        let (_mb, jb) = member_json("beta", 2, 0x22);
        let cp_newer = LightCheckpoint {
            height: 105,
            hash: Hash::from_bytes([0xaa; 32]),
            producer_history: vec![ProducerSetChange::new(0, 0, vec![ma])],
        };
        // Older anchor at height 100 with unrelated hash and unrelated producer set:
        // LightCheckpoint and TrustFile carry no header chain / descent proof, so
        // check_not_stale only enforces `cp.height >= trust.height` (NOT ancestry).
        let trust_older = d.join("trust_older.json");
        write_trust(
            &trust_older,
            100,
            [0xdd; 32],
            serde_json::json!([{ "epoch": 0, "effective_height": 0, "members": [jb] }]),
        );
        assert!(check_not_stale(&cp_newer, &trust_older.to_string_lossy()).is_ok());
    }
}

#[cfg(test)]
mod secret_file_tests {
    use super::load_or_create_secret_at;

    fn scratch(name: &str) -> std::path::PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "light-node-secret-test-{}-{name}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir.join("secret.bin")
    }

    #[cfg(unix)]
    #[test]
    fn a_new_secret_is_created_owner_only_and_reused() {
        use std::os::unix::fs::PermissionsExt;
        let path = scratch("create");
        let first = load_or_create_secret_at(&path).unwrap();
        assert_eq!(first.len(), 32);
        let mode = std::fs::metadata(&path).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode, 0o600, "the key file must be owner-only"); // secret-leak-ok: test; prints only the file mode
        // Compared without printing either value on failure.
        assert!(
            load_or_create_secret_at(&path).unwrap() == first,
            "an existing file is reused"
        ); // secret-leak-ok: test; assert! with a static message never prints the compared bytes
    }

    #[test]
    fn a_too_short_existing_secret_is_refused_not_replaced() {
        let path = scratch("short");
        std::fs::write(&path, b"short").unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600)).unwrap();
        }
        let err = load_or_create_secret_at(&path).unwrap_err(); // secret-leak-ok: test; checks refusal reason only
        assert!(err.contains("shorter than"), "unexpected error: {err}");
        assert_eq!(
            std::fs::read(&path).unwrap(),
            b"short",
            "the file is left untouched"
        );
    }

    #[cfg(unix)]
    #[test]
    fn a_group_or_world_readable_secret_is_refused_not_loaded() {
        use std::os::unix::fs::PermissionsExt;
        let path = scratch("permissive");
        let payload = vec![0x42u8; 32];
        std::fs::write(&path, &payload).unwrap();
        for bad_mode in [0o640u32, 0o644u32] {
            std::fs::set_permissions(&path, std::fs::Permissions::from_mode(bad_mode)).unwrap();
            let err = load_or_create_secret_at(&path).unwrap_err(); // secret-leak-ok: test; checks mode refusal only
            assert!(err.contains("looser than 0600"), "mode {bad_mode:o}: {err}");
            assert_eq!(std::fs::read(&path).unwrap(), payload, "file untouched");
        }
        let link = path.with_file_name("secret-link.bin");
        std::os::unix::fs::symlink(&path, &link).unwrap();
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600)).unwrap();
        let link_err = load_or_create_secret_at(&link).unwrap_err(); // secret-leak-ok: test; checks symlink refusal only
        assert!(link_err.contains("not a regular file"), "symlink: {link_err}");
        assert!(load_or_create_secret_at(&path).unwrap() == payload); // secret-leak-ok: test; message-free assert! never prints the compared bytes
    }
}
