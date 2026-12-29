//! `producer_equivocation_v1` on the real block producer with the node's
//! durable signing watermark (`Storage::producer_signing_guard`).
//!
//! Two child processes (the feature schedule is process-wide):
//! - **off**: blocks are built one second apart; the watermark is never
//!   written unless local-proposal-reservation is enabled.
//! - **on** (`producer_turn_order_v1` and `producer_equivocation_v1` at H = 3):
//!   below H the same. At H a block before the producer's turn is refused and
//!   leaves the watermark untouched (the turn is checked before signing); the
//!   in-turn block is then built, signed over the header commitment, recorded
//!   in the watermark and accepted at the acceptance boundary. A second,
//!   different block at H is refused by the watermark, also after the
//!   database is reopened. H + 1 is built at its turn.

use std::sync::Arc;
use std::sync::atomic::{AtomicI64, Ordering};

use chrono::{DateTime, Utc};
use tokio::sync::RwLock;
use wrfcoin_consensus_engines::ConsensusEngine;
use wrfcoin_native_chain::blockchain::chain::Blockchain;
use wrfcoin_native_chain::config::settings::Config;
use wrfcoin_native_chain::consensus::proof_of_publishing::ProofOfPublishing;
use wrfcoin_native_chain::mempool::pool::Mempool;
use wrfcoin_native_chain::storage::Storage;
use wrfcoin_shared_protocol::blockchain::block::Block;
use wrfcoin_shared_protocol::blockchain::state::{PopLivenessPolicy, State};
use wrfcoin_shared_protocol::common::types::Address;
use wrfcoin_shared_protocol::consensus::block_producer_auth::{ProducerSigningGuard, block_producer_signing_digest};
use wrfcoin_shared_protocol::consensus::equivocation::SignedBlockHeader;
use wrfcoin_shared_protocol::consensus::proof_of_publishing::Clock;
use wrfcoin_shared_protocol::consensus::producer_set::ProducerMember;
use wrfcoin_shared_protocol::consensus::producer_turns::{TURN_FALLBACK_STEP_SECS, TURN_MIN_SPACING_SECS};
use wrfcoin_shared_protocol::crypto::chain_binding::{
    ChainIdentity, ConsensusFeature, feature_active, protocol_version_at, refresh_feature_schedule_extensions,
};
use wrfcoin_shared_protocol::crypto::hash::Hash;
use wrfcoin_shared_protocol::crypto::signature::{PrivateKey, PublicKey};
use wrfcoin_shared_protocol::crypto::signer::EnvKeySigner;

const H: u64 = 3;
const CHILD_ENV: &str = "WRFCOIN_PRODUCER_EQUIVOCATION_V1_CHILD";
const TEST_NAME: &str = "producer_equivocation_v1_signing_watermark";
const START: i64 = 1_765_000_000;

struct TestClock(AtomicI64);
impl Clock for TestClock {
    fn now(&self) -> DateTime<Utc> {
        DateTime::<Utc>::from_timestamp(self.0.load(Ordering::SeqCst), 0).unwrap()
    }
}

fn key(seed: u8) -> PrivateKey {
    PrivateKey::from_bytes(&[seed; 32]).expect("32-byte ed25519 seed")
}
fn member(seed: u8, id: &str) -> ProducerMember {
    let bytes: [u8; 32] = PublicKey::from_private_key(&key(seed)).as_bytes().try_into().unwrap();
    ProducerMember {
        producer_id: id.into(),
        payout_address: Address(bytes[0..20].try_into().unwrap()).to_string(),
        public_key: bytes,
    }
}

#[test]
fn producer_equivocation_v1_signing_watermark() {
    let Some(mode) = std::env::var_os(CHILD_ENV) else {
        for mode in ["off", "on"] {
            let out = std::process::Command::new(std::env::current_exe().unwrap())
                .args(["--exact", TEST_NAME, "--nocapture"])
                .env(CHILD_ENV, mode)
                .env("WRFCOIN_CHAIN_ID", "777")
                .env("WRFCOIN_NETWORK_ID", "testnet")
                .output()
                .unwrap();
            let stdout = String::from_utf8_lossy(&out.stdout);
            assert!(
                out.status.success() && stdout.contains("1 passed"),
                "child ({mode}) failed:\n{stdout}\n{}",
                String::from_utf8_lossy(&out.stderr)
            );
        }
        return;
    };
    let on = mode == "on";
    if on {
        refresh_feature_schedule_extensions(vec![
            ("producer_turn_order_v1".to_string(), H),
            ("producer_equivocation_v1".to_string(), H),
        ]);
    }
    assert_eq!(feature_active(ConsensusFeature::ProducerEquivocationV1, H), on);
    assert!(!feature_active(ConsensusFeature::ProducerEquivocationV1, H - 1));
    tokio::runtime::Builder::new_multi_thread()
        .worker_threads(2)
        .enable_all()
        .build()
        .unwrap()
        .block_on(run(on));
}

fn liveness() -> PopLivenessPolicy {
    PopLivenessPolicy { useful_work_activation_height: 0 }
}

async fn run(on: bool) {
    let dir = tempfile::tempdir().unwrap();
    let db = dir.path().join("chain.redb");
    let storage = Storage::open(&db, 1_000_000).unwrap();
    let guard = Arc::new(storage.producer_signing_guard());

    let mut state = State::new();
    state
        .seed_genesis_producer_set(vec![member(1, "house-a"), member(2, "house-b"), member(3, "house-c")])
        .unwrap();
    state.governance.params.pop_liveness_policy = liveness();
    state.recalculate_state_root();
    let mut genesis = Block::new(1, Hash::default(), Vec::new(), 1, 1);
    genesis.timestamp = DateTime::<Utc>::from_timestamp(START, 0).unwrap();
    let genesis_hash = genesis.calculate_hash();
    genesis.set_hash(genesis_hash);
    let chain = Arc::new(RwLock::new(Blockchain::default()));
    {
        let mut c = chain.write().await;
        c.state = state;
        c.add_block(genesis).expect("genesis appends");
    }
    let clock = Arc::new(TestClock(AtomicI64::new(START)));
    let mut pop = ProofOfPublishing::new(1, 60, 0, 16);
    pop.declare_no_genesis_oracles();
    pop.set_pop_liveness_policy(liveness()).expect("liveness policy");
    pop.set_clock(clock.clone());
    pop.set_producer_signer(Arc::new(EnvKeySigner::from_private_key(key(1), "TEST_PRODUCER_KEY")));
    pop.set_producer_signing_guard(guard.clone());
    let mempool = Arc::new(RwLock::new(Mempool::new(&Config::default())));
    let payout = member(1, "house-a").payout_address;
    let mut verifier = ProofOfPublishing::new(1, 60, 0, 16);
    verifier.declare_no_genesis_oracles();
    verifier.set_pop_liveness_policy(liveness()).expect("liveness policy");
    let adapter = wrfcoin_consensus_engines::PopConsensusAdapter::new(verifier);

    for height in 2..=H + 1 {
        let parent = chain.read().await.blocks().get(&(height - 1)).unwrap().timestamp.timestamp();
        let gated = on && height >= H;
        let wait = if !gated {
            1
        } else if height == H {
            TURN_MIN_SPACING_SECS
        } else {
            TURN_MIN_SPACING_SECS + 2 * TURN_FALLBACK_STEP_SECS
        };
        if gated {
            let before = guard.last().unwrap();
            clock.0.store(parent + wait - 1, Ordering::SeqCst);
            let err = pop.create_next_block(chain.clone(), mempool.clone(), &payout).await.expect_err("out of turn");
            assert!(err.to_string().contains("SP_CONS_NOT_YOUR_TURN"), "{err}");
            assert_eq!(guard.last().unwrap(), before, "a refused block does not touch the watermark");
        }
        clock.0.store(parent + wait, Ordering::SeqCst);
        let pre = chain.read().await.clone();
        let block = pop.create_next_block(chain.clone(), mempool.clone(), &payout).await.expect("in turn");
        assert_eq!(block.height, height);
        assert!(adapter.validate_block(&block, &pre).await.unwrap(), "block accepted at {height}");
        let digest = block_producer_signing_digest(
            &block,
            &block.producer_pubkey,
            ChainIdentity::active(),
            protocol_version_at(height),
        );
        if gated || cfg!(feature = "local-proposal-reservation") {
            assert_eq!(guard.last().unwrap(), Some((height, digest)), "watermark records the signed block");
            if gated {
                assert!(SignedBlockHeader::from_block(&block).verifies(ChainIdentity::active(), protocol_version_at(height)));
            }
            // A second, different block at this height is refused.
            let mut sibling = block.clone();
            sibling.metadata.insert("sibling".into(), "1".into());
            sibling.producer_sig.clear();
            assert!(pop.attach_producer_signature(&mut sibling).is_err());
            assert!(sibling.producer_sig.is_empty());
        } else {
            assert_eq!(guard.last().unwrap(), None, "inactive: the watermark is never written");
        }
    }
    if on || cfg!(feature = "local-proposal-reservation") {
        // Restart: a reopened database still refuses a sibling at the tip.
        let tip = chain.read().await.blocks().get(&(H + 1)).unwrap().clone();
        drop(pop);
        drop(guard);
        drop(storage);
        let reopened = Storage::open(&db, 1_000_000).unwrap();
        let g = reopened.producer_signing_guard();
        let mut sibling = tip.clone();
        sibling.metadata.insert("sibling".into(), "1".into());
        let d = block_producer_signing_digest(
            &sibling,
            &sibling.producer_pubkey,
            ChainIdentity::active(),
            protocol_version_at(H + 1),
        );
        assert!(g.reserve(H + 1, d).is_err());
    }
}

#[test]
fn local_policy_reserves_exact_digest_before_failed_dispatch() {
    use std::sync::atomic::AtomicUsize;
    use wrfcoin_native_chain::storage::StorageProducerSigningGuard;
    use wrfcoin_shared_protocol::crypto::signature::Signature;
    use wrfcoin_shared_protocol::crypto::signer::{BlockSigner, SignerProvenance};

    #[derive(Debug)]
    struct Synthetic {
        guard: StorageProducerSigningGuard,
        calls: AtomicUsize,
        source: SignerProvenance,
    }
    impl BlockSigner for Synthetic {
        fn sign(&self, _: &[u8]) -> anyhow::Result<Signature> {
            panic!("heightless dispatch")
        }
        fn sign_at_height(&self, payload: &[u8], height: u64) -> anyhow::Result<Signature> {
            let expected = cfg!(feature = "local-proposal-reservation")
                .then(|| (height, <[u8; 32]>::try_from(payload).unwrap()));
            assert_eq!(self.guard.last().unwrap(), expected);
            self.calls.fetch_add(1, Ordering::SeqCst);
            anyhow::bail!("synthetic uncertain outcome")
        }
        fn public_key(&self) -> PublicKey {
            PublicKey::from_private_key(&key(1))
        }
        fn provenance(&self) -> &SignerProvenance {
            &self.source
        }
    }

    let local = cfg!(feature = "local-proposal-reservation");
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("chain.redb");
    let db = Storage::open(&path, 100).unwrap();
    let signer = Arc::new(Synthetic {
        guard: db.producer_signing_guard(),
        calls: AtomicUsize::new(0),
        source: SignerProvenance::EnvKey { var_name: "fixture".into() },
    });
    let mut pop = ProofOfPublishing::new(1, 60, 0, 16);
    pop.set_producer_signing_guard(Arc::new(db.producer_signing_guard()));
    pop.set_producer_signer(signer.clone());
    let mut block = Block::new(1, Hash::default(), vec![], 1, 2);
    assert!(!feature_active(ConsensusFeature::ProducerEquivocationV1, block.height));
    pop.stamp_producer_pubkey(&mut block);
    block.set_hash(block.calculate_hash());
    let error = pop.attach_producer_signature(&mut block).unwrap_err();
    assert!(error.to_string().contains("synthetic uncertain outcome"));
    assert_eq!(signer.calls.load(Ordering::SeqCst), 1);
    block.metadata.insert("sibling".into(), "1".into());
    block.set_hash(block.calculate_hash());
    assert!(pop.attach_producer_signature(&mut block).is_err());
    assert_eq!(signer.calls.load(Ordering::SeqCst), if local { 1 } else { 2 });
    assert!(block.producer_sig.is_empty());
}
