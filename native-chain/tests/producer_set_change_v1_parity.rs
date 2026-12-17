//! `producer_set_change_v1`: activation boundary and producer / applier /
//! WAL-replay parity through the real block producer.
//!
//! Two child processes (the feature schedule is process-wide):
//! - **gate off**: a signed `ProducerSetChange` is refused by admission and a
//!   block carrying one is invalid at every height; the producer set stays the
//!   genesis set.
//! - **gate on (H = 3)**: below H the same refusals hold. At H the owner-signed
//!   change (remove `house-c`, effective H + 512) is admitted and mined; a
//!   re-signed change reusing its epoch at H + 1 is admitted but left out by
//!   the producer. Producer
//!   (`create_next_block`), applier (`extract_transitions` →
//!   `apply_transitions_batch_at_height`) and WAL replay agree on `state_root`
//!   and on `producer_set_history` at every height. A change signed by a key
//!   that is not a governance key makes a block invalid.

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
use wrfcoin_native_chain::storage::{DEFAULT_CHECKPOINT_INTERVAL, Storage};
use wrfcoin_shared_protocol::blockchain::block::Block;
use wrfcoin_shared_protocol::blockchain::state::{PopLivenessPolicy, State, StateTransition};
use wrfcoin_shared_protocol::blockchain::transaction::{Transaction, TransactionType};
use wrfcoin_shared_protocol::common::types::Address;
use wrfcoin_shared_protocol::consensus::producer_set::{
    ProducerMember, ProducerSetChange, ProducerSetChangeEnvelope,
};
use wrfcoin_shared_protocol::consensus::producer_set_tx::{
    PRODUCER_SET_CHANGE_MIN_LEAD_BLOCKS, PRODUCER_SET_SIGNING_VERSION,
    producer_set_change_transaction,
};
use wrfcoin_shared_protocol::crypto::chain_binding::{
    ChainIdentity, ConsensusFeature, feature_active, refresh_feature_schedule_extensions,
};
use wrfcoin_shared_protocol::crypto::hash::Hash;
use wrfcoin_shared_protocol::crypto::signature::{PrivateKey, PublicKey};
use wrfcoin_shared_protocol::crypto::signer::EnvKeySigner;
use wrfcoin_shared_protocol::governance::schedule_extension::install_schedule_extension_authority_for_tests;

const H: u64 = 3;
const FEATURE: &str = "producer_set_change_v1";
const CHILD_ENV: &str = "WRFCOIN_PRODUCER_SET_CHANGE_V1_CHILD";
const TEST_NAME: &str = "producer_set_change_v1_producer_applier_wal";

fn key(seed: u8) -> PrivateKey {
    PrivateKey::from_bytes(&[seed; 32]).expect("32-byte ed25519 seed")
}
fn member(seed: u8, id: &str) -> ProducerMember {
    let pk = PublicKey::from_private_key(&key(seed));
    let bytes: [u8; 32] = pk.as_bytes().try_into().unwrap();
    ProducerMember {
        producer_id: id.into(),
        payout_address: Address(bytes[0..20].try_into().unwrap()).to_string(),
        public_key: bytes,
    }
}
fn house() -> Vec<ProducerMember> {
    vec![member(1, "house-a"), member(2, "house-b"), member(3, "house-c")]
}
fn identity() -> ChainIdentity {
    ChainIdentity::new("777", "testnet")
}
fn change_tx(signer: &PrivateKey, epoch: u64, effective_height: u64) -> Transaction {
    let change = ProducerSetChange::new(epoch, effective_height, vec![member(1, "house-a"), member(2, "house-b")]);
    producer_set_change_transaction(ProducerSetChangeEnvelope::sign(
        change,
        signer,
        &identity(),
        PRODUCER_SET_SIGNING_VERSION,
    ))
}

/// The #1762 recipe: a hand-built block carrying `tx`, accepted by every gate
/// except the one under test.
async fn verify_block_with(tx: Transaction, height: u64) -> bool {
    let txs = vec![Transaction::new_coinbase("psc-miner", adjusted_block_reward(height), height), tx];
    let mut pop = ProofOfPublishing::new(1, 60, 0, 10);
    pop.set_pop_liveness_policy(PopLivenessPolicy { useful_work_activation_height: 0 }).expect("liveness policy");
    let score = pop.calculate_block_publishing_score(&txs, height);
    let mut block = Block::new(3, Hash::default(), txs, 1, height);
    block.metadata.insert("publishing_score".to_string(), format!("{score}"));
    pop.verify_block(&block, &FxHashSet::default(), 2, &[]).await.expect("verify_block returns a verdict")
}

#[test]
fn producer_set_change_v1_producer_applier_wal() {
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
    install_schedule_extension_authority_for_tests(
        "777",
        "testnet",
        &"ab".repeat(32),
        vec![PublicKey::from_private_key(&key(0x60)).to_hex()],
    );
    if feature_on {
        refresh_feature_schedule_extensions(vec![(FEATURE.to_string(), H)]);
    }
    assert_eq!(feature_active(ConsensusFeature::ProducerSetChangeV1, H), feature_on);
    assert!(!feature_active(ConsensusFeature::ProducerSetChangeV1, H - 1));
    tokio::runtime::Builder::new_multi_thread()
        .worker_threads(2)
        .enable_all()
        .build()
        .unwrap()
        .block_on(run(feature_on));
}

async fn run(feature_on: bool) {
    let governance = key(0x60);
    let effective = H + PRODUCER_SET_CHANGE_MIN_LEAD_BLOCKS;

    // Block classifier.
    assert!(!verify_block_with(change_tx(&governance, 1, H - 1 + PRODUCER_SET_CHANGE_MIN_LEAD_BLOCKS), H - 1).await, "below H");
    assert_eq!(verify_block_with(change_tx(&governance, 1, effective), H).await, feature_on, "at H");
    assert!(!verify_block_with(change_tx(&key(0x61), 1, effective), H).await, "not a governance key");
    assert!(!verify_block_with(change_tx(&governance, 1, effective - 1), H).await, "run-up too short");

    let mut genesis_state = State::new();
    genesis_state.seed_genesis_producer_set(house()).expect("seed");
    genesis_state.recalculate_state_root();
    let genesis = Block::new(1, Hash::default(), Vec::new(), 1, 1);
    let chain = Arc::new(RwLock::new(Blockchain::default()));
    {
        let mut c = chain.write().await;
        c.height = 1;
        c.state = genesis_state.clone();
    }
    let mut applier = genesis_state.clone();
    let db = std::env::temp_dir().join(format!("producer-set-change-v1-{}-{}.redb", std::process::id(), feature_on));
    let _ = std::fs::remove_file(&db);
    let mut storage = Storage::open(&db, DEFAULT_CHECKPOINT_INTERVAL).unwrap();
    storage.persist_block(genesis, Vec::new(), None).await.unwrap();
    let mut pop = ProofOfPublishing::new(1, 60, 0, 16);
    pop.declare_no_genesis_oracles();
    pop.set_producer_signer(Arc::new(EnvKeySigner::from_private_key(key(1), "TEST_PRODUCER_KEY")));
    let mempool = Arc::new(RwLock::new(Mempool::new(&Config::default())));
    let payout = member(1, "house-a").payout_address;

    let last = H + 2;
    for height in 2..=last {
        let (tx, mined) = match height {
            2 => (Some(change_tx(&governance, 1, 2 + PRODUCER_SET_CHANGE_MIN_LEAD_BLOCKS)), false),
            3 => (Some(change_tx(&governance, 1, effective)), feature_on),
            // A re-signed change reusing epoch 1 (later effective height, so it
            // passes the state-free checks): the epoch is no longer new, so the
            // producer leaves it out.
            4 => (Some(change_tx(&governance, 1, effective + 10)), false),
            _ => (None, false),
        };
        let mut expected = Vec::new();
        if let Some(tx) = tx {
            let id = tx.id;
            let admitted = mempool.write().await.add_transaction_with_signing_keys_at_height(tx, None, Some(height - 1));
            assert_eq!(admitted.is_ok(), feature_active(ConsensusFeature::ProducerSetChangeV1, height), "admission at {height}: {admitted:?}");
            if mined {
                expected.push(id);
            }
        }
        let before = applier.clone();
        let block = pop.create_next_block(chain.clone(), mempool.clone(), &payout).await.expect("block");
        assert_eq!(block.height, height);
        let carried: Vec<_> =
            block.transactions.iter().filter(|t| t.tx_type == TransactionType::ProducerSetChange).map(|t| t.id).collect();
        assert_eq!(carried, expected, "producer-set changes mined at {height}");
        let producer = chain.read().await.state.clone();
        let transitions = extract_transitions(&before, &block, block.height, block.timestamp.timestamp());
        applier.apply_transitions_batch_at_height(block.height, transitions.clone()).unwrap();
        storage.persist_block(block, transitions, None).await.unwrap();
        assert_eq!(applier.state_root, producer.state_root, "applier root at {height}");
        assert_eq!(applier.producer_set_history, producer.producer_set_history, "history at {height}");
        mempool.write().await.clear_all();
    }
    let producer = chain.read().await.state.clone();
    if feature_on {
        assert_eq!(producer.producer_set_history.len(), 2);
        let last_change = producer.producer_set_history.last().unwrap();
        assert_eq!((last_change.epoch, last_change.effective_height), (1, effective));
        assert_eq!(last_change.members.len(), 2);
    } else {
        assert_eq!(producer.producer_set_history.len(), 1, "genesis set only");
    }

    let rows = storage.load_wal_transitions_range(1, last).unwrap();
    let mut wal = genesis_state.clone();
    for height in 2..=last {
        wal.apply_transitions_batch_at_height(height, rows.iter().filter(|(h, _)| *h == height).map(|(_, t)| t.clone()))
            .unwrap();
    }
    assert_eq!(wal.state_root, producer.state_root, "WAL replay root");
    assert_eq!(wal.producer_set_history, producer.producer_set_history, "WAL replay history");
    assert_eq!(wal.producer_discipline, producer.producer_discipline);
    assert_eq!(applier.producer_discipline, producer.producer_discipline);
    let bytes = wrfcoin_native_chain::storage::encode_checkpoint_archive_bytes(&producer, last).unwrap();
    assert_eq!(u32::from_le_bytes(bytes[8..12].try_into().unwrap()) == 22, feature_on);
    let restored = wrfcoin_native_chain::storage::decode_checkpoint_archive_bytes(&bytes, last).unwrap();
    assert_eq!(restored.producer_discipline, producer.producer_discipline);
    if feature_on {
        assert_eq!(restored.producer_discipline.authorized_at.get(&1), Some(&H));
    } else {
        assert!(restored.producer_discipline.is_empty());
    }

    if feature_on {
        // Consume a real evidence transaction on the producer. The
        // pre-existing owner change is cancelled. The applier and WAL must
        // clear its authorization and commit the same spent offence.
        use wrfcoin_shared_protocol::consensus::{
            block_producer_auth::{MemoryProducerSigningGuard, sign_block_producer},
            equivocation::{EquivocationEvidence, SignedBlockHeader, equivocation_evidence_transaction},
        };
        let height = last + 1;
        refresh_feature_schedule_extensions(vec![
            (FEATURE.into(), H), ("producer_equivocation_v1".into(), height),
        ]);
        pop.set_producer_signing_guard(Arc::new(MemoryProducerSigningGuard::default()));
        let header = |variant: &str| {
            let mut b = Block::new(1, Hash::default(), vec![], 1, height);
            b.metadata.insert("variant".into(), variant.into());
            b.producer_pubkey = member(2, "house-b").public_key;
            b.producer_sig = sign_block_producer(
                &b, &key(2), ChainIdentity::active(),
                wrfcoin_shared_protocol::crypto::chain_binding::protocol_version_at(height),
            ).producer_sig.to_vec();
            SignedBlockHeader::from_block(&b)
        };
        let proof = EquivocationEvidence::Producer { a: header("a"), b: header("b") };
        mempool.write().await.add_transaction_with_signing_keys_at_height(
            equivocation_evidence_transaction(&proof), None, Some(last),
        ).unwrap();
        let block = pop.create_next_block(chain.clone(), mempool.clone(), &payout).await.unwrap();
        assert!(block.transactions.iter().any(|tx| tx.tx_type == TransactionType::EquivocationEvidence));
        let steps = extract_transitions(&applier, &block, height, block.timestamp.timestamp());
        applier.apply_transitions_batch_at_height(height, steps.clone()).unwrap();
        applier.apply_block_finalization(height);
        storage.persist_block(block, steps, None).await.unwrap();
        let rows = storage.load_wal_transitions_range(height, height).unwrap();
        wal.apply_transitions_batch_at_height(height, rows.into_iter().map(|(_, step)| step)).unwrap();
        wal.apply_block_finalization(height);
        let produced = chain.read().await.state.clone();
        assert_eq!(produced.producer_discipline.consumed.len(), 1);
        assert!(produced.producer_discipline.authorized_at.is_empty());
        let bytes = wrfcoin_native_chain::storage::encode_checkpoint_archive_bytes(&produced, height).unwrap();
        let mut restored = wrfcoin_native_chain::storage::decode_checkpoint_archive_bytes(&bytes, height).unwrap();
        restored.recalculate_state_root();
        for peer in [&applier, &wal, &restored] {
            assert_eq!(peer.state_root, produced.state_root);
            assert_eq!(peer.producer_discipline, produced.producer_discipline);
            assert_eq!(peer.producer_set_history, produced.producer_set_history);
        }
        assert!(restored.apply_transition(StateTransition::ApplyEquivocationEvidence {
            evidence: proof, block_height: height + 1,
        }).is_err());
    }

    // A peer refuses the transition forced below the activation.
    let mut forced = genesis_state.clone();
    let payload = wrfcoin_shared_protocol::consensus::producer_set_tx::ProducerSetChangePayload::parse(&change_tx(
        &governance,
        1,
        H - 1 + PRODUCER_SET_CHANGE_MIN_LEAD_BLOCKS,
    ))
    .unwrap();
    assert!(forced
        .apply_transitions_batch_at_height(H - 1, vec![StateTransition::ApplyProducerSetChangeTx { payload, block_height: H - 1, block_timestamp: 0 }])
        .is_err());
    drop(storage);
    std::fs::remove_file(db).unwrap();
}

/// Capture the deployed writer, root and canonical snapshot on cb40d00f.
/// Include the legacy governance path while the new features are off.
#[test]
fn inactive_producer_history_matches_888_main_bytes() {
    use wrfcoin_native_chain::storage::encode_checkpoint_archive_bytes;
    use wrfcoin_shared_protocol::{
        blockchain::state_snapshot::export_state_entries,
        crypto::chain_binding::GenesisEmissionConfig,
    };
    let mut genesis = Block::new(3, Hash::default(), vec![], 1, 1);
    genesis.metadata.insert("chain_id".into(), "888".into());
    genesis.metadata.insert("network_id".into(), "testnet".into());
    let mut s = State::new();
    s.seed_genesis_producer_set(house()).unwrap();
    s.genesis_emission_config = GenesisEmissionConfig::from_block(&genesis);
    assert_eq!(s.genesis_emission_chain_id(), Some("888"));
    for feature in [
        ConsensusFeature::StateRootCheckV1,
        ConsensusFeature::ProducerSetChangeV1,
        ConsensusFeature::ProducerTurnOrderV1,
        ConsensusFeature::ProducerEquivocationV1,
        ConsensusFeature::AttesterEquivocationV1,
    ] {
        assert!(!feature_active(feature, 1_000));
        assert!(!wrfcoin_shared_protocol::crypto::chain_binding::FeatureSchedule::default().active(feature, u64::MAX));
    }
    s.apply_transitions_batch_at_height(1_000, vec![StateTransition::ApplyProducerSetChange {
        change: ProducerSetChange::new(1, 1_600, house()), block_height: 1_000,
    }]).unwrap();
    s.apply_block_finalization(1_000);
    assert!(s.producer_discipline.is_empty());
    let checkpoint = encode_checkpoint_archive_bytes(&s, 1_000).unwrap();
    let snapshot = bincode::serialize(&export_state_entries(&s).unwrap()).unwrap();
    let digests = [hex::encode(s.state_root.0), Hash::hash_bytes(&checkpoint).to_hex(), Hash::hash_bytes(&snapshot).to_hex()];
    assert_eq!(digests, [
        "4ae38d02323aa8b415f51440b5f04cc48cd49e3b595fbfc903310bf99739eca3", // pragma: allowlist secret -- root
        "3356b8900c823159e668dc9ec0d2bf2ac81189b0db991e950f22d7db60acef9e", // pragma: allowlist secret -- checkpoint digest
        "7ca7b7c1aa970176e718d558c0ad7c6b63053dadc28940eacb88d2992e1d2589", // pragma: allowlist secret -- snapshot digest
    ]);
}
