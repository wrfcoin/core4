//! `producer_turn_order_v1` on the real block producer: its append gate
//! refuses a block before its producer's turn and commits nothing, and builds
//! it once the turn has come.
//!
//! Two child processes (the feature schedule is process-wide):
//! - **gate off**: the producer builds a block one second after its parent at
//!   every height, whichever member's turn it is.
//! - **gate on (H = 3)**: below H the same. At H (3 mod 3 = 0: `house-a`, the
//!   producer here, is primary) a block 59 s after its parent is refused with
//!   `SP_CONS_NOT_YOUR_TURN` and the chain is unchanged; at 60 s it is built.
//!   At H + 1 (`house-b` primary, `house-a` rank 2) it takes 60 + 2 × 60 s.
//!   The acceptance boundary (`PopConsensusAdapter::validate_block`, gossip
//!   and IBD) accepts each in-turn block and rejects the same block re-signed
//!   one second earlier.

use std::sync::Arc;
use std::sync::atomic::{AtomicI64, Ordering};

use chrono::{DateTime, Utc};
use tokio::sync::RwLock;
use wrfcoin_native_chain::blockchain::chain::Blockchain;
use wrfcoin_native_chain::config::settings::Config;
use wrfcoin_native_chain::consensus::proof_of_publishing::ProofOfPublishing;
use wrfcoin_native_chain::mempool::pool::Mempool;
use wrfcoin_shared_protocol::blockchain::block::Block;
use wrfcoin_shared_protocol::blockchain::state::State;
use wrfcoin_shared_protocol::common::types::Address;
use wrfcoin_shared_protocol::consensus::proof_of_publishing::Clock;
use wrfcoin_shared_protocol::consensus::producer_set::ProducerMember;
use wrfcoin_shared_protocol::consensus::producer_turns::{TURN_FALLBACK_STEP_SECS, TURN_MIN_SPACING_SECS};
use wrfcoin_shared_protocol::crypto::chain_binding::{
    ConsensusFeature, feature_active, refresh_feature_schedule_extensions,
};
use wrfcoin_shared_protocol::crypto::hash::Hash;
use wrfcoin_shared_protocol::crypto::signature::{PrivateKey, PublicKey};
use wrfcoin_shared_protocol::crypto::signer::EnvKeySigner;
use wrfcoin_consensus_engines::ConsensusEngine;
use wrfcoin_shared_protocol::consensus::block_producer_auth::sign_block_producer;
use wrfcoin_shared_protocol::crypto::chain_binding::{ChainIdentity, protocol_version_at};

const H: u64 = 3;
const FEATURE: &str = "producer_turn_order_v1";
const CHILD_ENV: &str = "WRFCOIN_PRODUCER_TURN_ORDER_V1_CHILD";
const TEST_NAME: &str = "producer_turn_order_v1_producer_gate";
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
fn producer_turn_order_v1_producer_gate() {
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
    let feature_on = mode == "on";
    if feature_on {
        refresh_feature_schedule_extensions(vec![(FEATURE.to_string(), H)]);
    }
    assert_eq!(feature_active(ConsensusFeature::ProducerTurnOrderV1, H), feature_on);
    assert!(!feature_active(ConsensusFeature::ProducerTurnOrderV1, H - 1));
    tokio::runtime::Builder::new_multi_thread()
        .worker_threads(2)
        .enable_all()
        .build()
        .unwrap()
        .block_on(run(feature_on));
}

async fn run(feature_on: bool) {
    let _ = env_logger::builder().is_test(true).filter_level(log::LevelFilter::Warn).try_init();
    let mut state = State::new();
    state
        .seed_genesis_producer_set(vec![member(1, "house-a"), member(2, "house-b"), member(3, "house-c")])
        .unwrap();
    // The same PoP liveness policy on the producer and the verifier (the
    // verifier reads it from state), as the #1762 recipe sets it.
    state.governance.params.pop_liveness_policy =
        wrfcoin_shared_protocol::blockchain::state::PopLivenessPolicy { useful_work_activation_height: 0 };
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
    pop.set_pop_liveness_policy(wrfcoin_shared_protocol::blockchain::state::PopLivenessPolicy {
        useful_work_activation_height: 0,
    })
    .expect("liveness policy");
    pop.set_clock(clock.clone());
    pop.set_producer_signer(Arc::new(EnvKeySigner::from_private_key(key(1), "TEST_PRODUCER_KEY")));
    let mempool = Arc::new(RwLock::new(Mempool::new(&Config::default())));
    let payout = member(1, "house-a").payout_address;
    // The acceptance boundary, with the producer's engine parameters.
    let mut verifier = ProofOfPublishing::new(1, 60, 0, 16);
    verifier.declare_no_genesis_oracles();
    verifier
        .set_pop_liveness_policy(wrfcoin_shared_protocol::blockchain::state::PopLivenessPolicy {
            useful_work_activation_height: 0,
        })
        .expect("liveness policy");
    let adapter = wrfcoin_consensus_engines::PopConsensusAdapter::new(verifier);

    for height in 2..=H + 1 {
        let parent = chain.read().await.blocks().get(&(height - 1)).unwrap().timestamp.timestamp();
        let gated = feature_on && height >= H;
        // Rank of house-a: primary at H (3 mod 3 = 0), rank 2 at H + 1.
        let wait = if !gated {
            1
        } else if height == H {
            TURN_MIN_SPACING_SECS
        } else {
            TURN_MIN_SPACING_SECS + 2 * TURN_FALLBACK_STEP_SECS
        };
        if gated {
            clock.0.store(parent + wait - 1, Ordering::SeqCst);
            let before = chain.read().await.state.state_root;
            let err = pop.create_next_block(chain.clone(), mempool.clone(), &payout).await.expect_err("out of turn");
            assert!(err.to_string().contains("SP_CONS_NOT_YOUR_TURN"), "{err}");
            let c = chain.read().await;
            assert_eq!(c.height, height - 1, "nothing committed at {height}");
            assert_eq!(c.state.state_root, before);
        }
        clock.0.store(parent + wait, Ordering::SeqCst);
        let pre = chain.read().await.clone();
        let block = pop.create_next_block(chain.clone(), mempool.clone(), &payout).await.expect("in turn");
        assert_eq!(block.height, height);
        assert_eq!(block.timestamp.timestamp(), parent + wait);
        // Control at every height: the boundary accepts the in-turn block.
        assert!(adapter.validate_block(&block, &pre).await.unwrap(), "in-turn block accepted at {height}");
        if gated {
            assert!(adapter.validate_block(&block, &pre).await.unwrap(), "in-turn block accepted at {height}");
            let mut early = block.clone();
            early.timestamp = DateTime::<Utc>::from_timestamp(parent + wait - 1, 0).unwrap();
            early.producer_sig = sign_block_producer(&early, &key(1), ChainIdentity::active(), protocol_version_at(height))
                .producer_sig
                .to_vec();
            let early_hash = early.calculate_hash();
            early.set_hash(early_hash);
            assert!(!adapter.validate_block(&early, &pre).await.unwrap(), "out-of-turn block rejected at {height}");
        }
    }
}
