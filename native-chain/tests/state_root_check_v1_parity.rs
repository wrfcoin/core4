//! `state_root_check_v1`: producer / applier parity through the real block
//! producer at signing version 1.
//!
//! Two child processes (the feature schedule is process-wide):
//! - **gate off**: no block carries `state_root`, `verify_block` accepts a V1
//!   block without one at every height, and the checked finalization ignores
//!   a wrong one. Blocks are what an older binary produces.
//! - **gate on (H = 3)**: below H the same holds. From H the producer commits
//!   its post-state root, `verify_block` refuses a block without a well-formed
//!   one, and the applier's checked finalization accepts the honest block and
//!   rejects the same block with its root removed or changed.

#[allow(dead_code, unused_imports)]
#[path = "../src/bin/launch_api/transition_extractor.rs"]
mod transition_extractor;

mod helpers {
    pub(crate) mod test_env {
        include!("../src/bin/launch_api/test_env.rs");
    }
}

use std::sync::Arc;

use rustc_hash::FxHashSet;
use tokio::sync::RwLock;
use transition_extractor::extract_transitions;
use wrfcoin_native_chain::blockchain::chain::Blockchain;
use wrfcoin_native_chain::config::settings::Config;
use wrfcoin_native_chain::consensus::proof_of_publishing::{ProofOfPublishing, adjusted_block_reward};
use wrfcoin_native_chain::mempool::pool::Mempool;
use wrfcoin_shared_protocol::blockchain::block::{Block, STATE_ROOT_METADATA_KEY};
use wrfcoin_shared_protocol::blockchain::state::{PopLivenessPolicy, State, StateError};
use wrfcoin_shared_protocol::blockchain::transaction::Transaction;
use wrfcoin_shared_protocol::common::types::Address;
use wrfcoin_shared_protocol::crypto::chain_binding::{
    ConsensusFeature, GENESIS_CHAIN_ID_KEY, SigningProtocolVersion, feature_active,
    protocol_version_at, refresh_feature_schedule_extensions,
};
use wrfcoin_shared_protocol::crypto::hash::Hash;

const H: u64 = 3;
const FEATURE: &str = "state_root_check_v1";
const CHILD_ENV: &str = "WRFCOIN_STATE_ROOT_CHECK_V1_CHILD";
const TEST_NAME: &str = "state_root_check_v1_producer_applier";

/// The #1762 recipe: a hand-built block that passes every gate but the
/// commitment, optionally carrying a well-formed `state_root`.
async fn verify_block_with(height: u64, root: Option<&str>) -> bool {
    let txs = vec![Transaction::new_coinbase("srv1-miner", adjusted_block_reward(height), height)];
    let mut pop = ProofOfPublishing::new(1, 60, 0, 10);
    pop.set_pop_liveness_policy(PopLivenessPolicy { useful_work_activation_height: 0 }).expect("liveness policy");
    let score = pop.calculate_block_publishing_score(&txs, height);
    let mut block = Block::new(3, Hash::default(), txs, 1, height);
    block.metadata.insert("publishing_score".to_string(), format!("{score}"));
    if let Some(root) = root {
        block.metadata.insert(STATE_ROOT_METADATA_KEY.to_string(), root.to_string());
    }
    pop.verify_block(&block, &FxHashSet::default(), 2, &[]).await.expect("verify_block returns a verdict")
}

#[test]
fn state_root_check_v1_producer_applier() {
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
    assert_eq!(feature_active(ConsensusFeature::StateRootCheckV1, H), feature_on);
    assert!(!feature_active(ConsensusFeature::StateRootCheckV1, H - 1));
    tokio::runtime::Builder::new_multi_thread()
        .worker_threads(2)
        .enable_all()
        .build()
        .unwrap()
        .block_on(run(feature_on));
}

async fn run(feature_on: bool) {
    // verify_block: presence/shape only, from H when on.
    let shaped = "ab".repeat(32);
    for height in [H - 1, H, H + 1] {
        let required = feature_on && height >= H;
        assert_eq!(verify_block_with(height, None).await, !required, "no root at {height}");
        assert!(verify_block_with(height, Some(&shaped)).await, "well-formed root at {height}");
        assert_eq!(verify_block_with(height, Some("not-hex")).await, !required, "malformed root at {height}");
    }

    let mut genesis = Block::new(1, Hash::default(), Vec::new(), 1, 1);
    genesis.metadata.insert(GENESIS_CHAIN_ID_KEY.into(), "777".into());
    let genesis_transitions = extract_transitions(&State::new(), &genesis, 1, 0);
    let mut applier = State::new();
    applier.apply_transitions_batch_at_height(1, genesis_transitions).unwrap();
    let chain = Arc::new(RwLock::new(Blockchain::default()));
    {
        let mut c = chain.write().await;
        c.height = 1;
        c.state = applier.clone();
    }
    let mut pop = ProofOfPublishing::new(1, 60, 0, 16);
    pop.declare_no_genesis_oracles();
    let mempool = Arc::new(RwLock::new(Mempool::new(&Config::default())));
    let miner = Address([0x52; 20]).to_string();

    for height in 2..=H + 2 {
        assert_eq!(protocol_version_at(height), SigningProtocolVersion::V1, "chain stays at V1");
        let before = applier.clone();
        let block = pop.create_next_block(chain.clone(), mempool.clone(), &miner).await.expect("block");
        assert_eq!(block.height, height);
        let producer = chain.read().await.state.clone();
        let committed = block.metadata.get(STATE_ROOT_METADATA_KEY).cloned();
        if feature_on && height >= H {
            assert_eq!(committed, Some(producer.state_root.to_string()), "producer commits its root at {height}");
        } else {
            assert_eq!(committed, None, "no commitment at {height}");
        }

        let transitions = extract_transitions(&before, &block, block.height, block.timestamp.timestamp());
        let apply = |b: &Block| -> Result<State, StateError> {
            let mut s = before.clone();
            s.apply_transitions_batch_at_height_deferring_root(b.height, transitions.iter().cloned())?;
            s.apply_block_finalization_checked_at(protocol_version_at(b.height), b)?;
            Ok(s)
        };
        let applied = apply(&block).expect("the honest block applies");
        assert_eq!(applied.state_root, producer.state_root, "applier root at {height}");

        let mut wrong = block.clone();
        wrong.metadata.insert(STATE_ROOT_METADATA_KEY.into(), "cd".repeat(32));
        let mut missing = block.clone();
        missing.metadata.remove(STATE_ROOT_METADATA_KEY);
        if feature_on && height >= H {
            assert!(matches!(apply(&wrong), Err(StateError::StateRootMismatch { .. })), "wrong root at {height}");
            assert!(
                matches!(apply(&missing), Err(StateError::MissingStateRootCommitment { .. })),
                "missing root at {height}"
            );
        } else {
            assert!(apply(&wrong).is_ok(), "a V1 root is not read at {height}");
            assert!(apply(&missing).is_ok(), "no root needed at {height}");
        }
        applier = applied;
    }
}
