//! `nft_mutation_v1`: activation boundary and producer / applier / WAL-replay
//! parity through the real block producer, across mint, transfer and oracle
//! verify, with an inapplicable replayed mint and a stale transfer that the
//! producer must leave out.
//!
//! Two child processes (the feature schedule is process-wide):
//! - **gate off**: every `NftAction` is refused by admission and a block
//!   carrying one is invalid at every height; `nfts` stays empty, so the root
//!   has no NFT section and blocks are what an older binary produces.
//! - **gate on (H = 3)**: below H the same refusals hold. At H Alice mints a
//!   weather NFT for her station; at H + 1 she transfers it to Bob (a replayed
//!   mint in the same mempool is left out); at H + 2 the oracle verifies it (a
//!   stale transfer is left out). Producer (`create_next_block`), applier
//!   (`extract_transitions` → `apply_transitions_batch_at_height`) and WAL
//!   replay agree on `state_root` and on `nfts` at every height.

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
use wrfcoin_shared_protocol::blockchain::transaction::{
    Transaction, TransactionInput, TransactionOutput, TransactionType,
};
use wrfcoin_shared_protocol::common::types::{Address, NFTId};
use wrfcoin_shared_protocol::crypto::chain_binding::{
    ChainIdentity, ConsensusFeature, GENESIS_CHAIN_ID_KEY, feature_active,
    refresh_feature_schedule_extensions,
};
use wrfcoin_shared_protocol::crypto::hash::{Hash, hash_string};
use wrfcoin_shared_protocol::crypto::signature::{PrivateKey, PublicKey};
use wrfcoin_shared_protocol::nft::mutation::{
    NftAction, NftActionPayload, StoredObservation, signing_message, weather_nft_id,
};
use wrfcoin_shared_protocol::station_registry::{
    ContributionProvenanceClass, DataQualityTier, StationLocation, WeatherStation,
};

const H: u64 = 3;
const FEATURE: &str = "nft_mutation_v1";
const CHILD_ENV: &str = "WRFCOIN_NFT_MUTATION_CHILD";
const TEST_NAME: &str = "nft_mutation_v1_producer_applier_wal";
const STATION: &str = "PWS-NFT-PARITY";
const MODEL: &str = "davis-vp2";

fn key(seed: u8) -> PrivateKey {
    PrivateKey::from_bytes(&[seed; 32]).expect("32-byte ed25519 seed")
}
fn pk_hex(k: &PrivateKey) -> String {
    PublicKey::from_private_key(k).to_hex()
}
fn address_of(k: &PrivateKey) -> Address {
    Address::from_public_key(&PublicKey::from_private_key(k))
}

fn signed(mut action: NftAction, signer: &PrivateKey) -> NftAction {
    let sig = signer.sign(&signing_message(&ChainIdentity::active().chain_id, &action)).to_hex();
    match &mut action {
        NftAction::MintWeather { signature, .. }
        | NftAction::Transfer { signature, .. }
        | NftAction::Verify { signature, .. } => *signature = sig,
    }
    action
}

fn mint(alice: &PrivateKey, observed_at_unix: u64) -> NftAction {
    signed(
        NftAction::MintWeather {
            station_id: STATION.into(),
            model_name: MODEL.into(),
            observed_at_unix,
            observation: StoredObservation {
                temperature_c_x1000: Some(-3_250),
                wind_speed_ms_x1000: Some(7_100),
                ..StoredObservation::default()
            },
            public_key: pk_hex(alice),
            signature: String::new(),
        },
        alice,
    )
}

fn transfer(from: &PrivateKey, nft_id: &str, to: &PrivateKey, expected_updated_at: u64) -> NftAction {
    signed(
        NftAction::Transfer {
            nft_id: nft_id.into(),
            to: address_of(to).to_string(),
            expected_updated_at,
            public_key: pk_hex(from),
            signature: String::new(),
        },
        from,
    )
}

fn verify(oracle: &PrivateKey, nft_id: &str, expected_updated_at: u64) -> NftAction {
    signed(
        NftAction::Verify {
            nft_id: nft_id.into(),
            approve: true,
            confidence_bps: 9_000,
            expected_updated_at,
            oracle_id: pk_hex(oracle),
            signature: String::new(),
        },
        oracle,
    )
}

fn nft_tx(action: NftAction, sender: Address, tag: &str) -> Transaction {
    let mut tx = Transaction::new(
        vec![TransactionInput {
            txid: hash_string(&format!("nft-{tag}")),
            vout: 0,
            signature: None,
            public_key: None,
            coinbase_data: None,
        }],
        vec![TransactionOutput { amount: 0, address: sender.to_string(), script: "OP_TRUE".into(), nft_data: None }],
    );
    tx.tx_type = TransactionType::NftAction;
    tx.sender_address = sender;
    tx.data = Some(serde_json::to_string(&NftActionPayload { action }).unwrap());
    tx.set_id();
    tx
}

/// The #1762 recipe: a hand-built block carrying `tx`, accepted by every gate
/// except the one under test.
async fn verify_block_with(tx: Transaction, height: u64) -> bool {
    let txs = vec![Transaction::new_coinbase("nft-miner", adjusted_block_reward(height), height), tx];
    let mut pop = ProofOfPublishing::new(1, 60, 0, 10);
    pop.set_pop_liveness_policy(PopLivenessPolicy { useful_work_activation_height: 0 }).expect("liveness policy");
    let score = pop.calculate_block_publishing_score(&txs, height);
    let mut block = Block::new(3, Hash::default(), txs, 1, height);
    block.metadata.insert("publishing_score".to_string(), format!("{score}"));
    pop.verify_block(&block, &FxHashSet::default(), 2, &[]).await.expect("verify_block returns a verdict")
}

fn genesis_fixture(alice: &PrivateKey, oracle: &PrivateKey) -> Vec<StateTransition> {
    vec![
        StateTransition::ApplyOracleRegistration {
            oracle_set: vec![pk_hex(oracle)],
            oracle_quorum: 1,
            identity: pk_hex(oracle),
            public_key: pk_hex(oracle),
            epoch: 1,
            activated_at: 0,
        },
        StateTransition::ApplyStationRegistration {
            station: WeatherStation {
                station_id: STATION.into(),
                owner_address: address_of(alice).to_string(),
                location: StationLocation { latitude: 46.7, longitude: -92.1, elevation_meters: Some(215.0) },
                hardware_model: "nft-parity".into(),
                calibration_date: None,
                is_active: true,
                reputation_score: 50,
                data_quality_tier: DataQualityTier::Gold,
                provenance_class: ContributionProvenanceClass::Real,
                ring_public_key: None,
            },
        },
    ]
}

#[test]
fn nft_mutation_v1_producer_applier_wal() {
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
    assert_eq!(feature_active(ConsensusFeature::NftMutationV1, H), feature_on);
    assert!(!feature_active(ConsensusFeature::NftMutationV1, H - 1));
    tokio::runtime::Builder::new_multi_thread()
        .worker_threads(2)
        .enable_all()
        .build()
        .unwrap()
        .block_on(run(feature_on));
}

async fn run(feature_on: bool) {
    let alice = key(0xA1);
    let bob = key(0xB2);
    let oracle = key(0x0C);
    let now = chrono::Utc::now().timestamp() as u64;
    let observed = now - 30;
    let id = weather_nft_id(&ChainIdentity::active().chain_id, STATION, MODEL, observed);

    // Block classifier: below H a carried action invalidates the block on
    // every node; from H a well-signed one is accepted, a forged one is not.
    let probe = || nft_tx(mint(&alice, observed), address_of(&alice), "probe");
    assert!(!verify_block_with(probe(), H - 1).await, "below H: block invalid");
    assert_eq!(verify_block_with(probe(), H).await, feature_on, "at H: valid only when on");
    let mut forged_action = mint(&alice, observed);
    if let NftAction::MintWeather { observation, .. } = &mut forged_action {
        observation.temperature_c_x1000 = Some(30_000);
    }
    assert!(!verify_block_with(nft_tx(forged_action, address_of(&alice), "forged"), H).await, "forged mint");

    let mut genesis = Block::new(1, Hash::default(), Vec::new(), 1, 1);
    genesis.metadata.insert(GENESIS_CHAIN_ID_KEY.into(), "777".into());
    let mut genesis_transitions = extract_transitions(&State::new(), &genesis, 1, 0);
    genesis_transitions.extend(genesis_fixture(&alice, &oracle));
    let mut applier = State::new();
    applier.apply_transitions_batch_at_height(1, genesis_transitions.clone()).unwrap();
    let chain = Arc::new(RwLock::new(Blockchain::default()));
    {
        let mut c = chain.write().await;
        c.height = 1;
        c.state = applier.clone();
    }
    let db = std::env::temp_dir().join(format!("nft-mutation-v1-{}-{}.redb", std::process::id(), feature_on));
    let _ = std::fs::remove_file(&db);
    let mut storage = Storage::open(&db, DEFAULT_CHECKPOINT_INTERVAL).unwrap();
    storage.persist_block(genesis, genesis_transitions, None).await.unwrap();
    let mut pop = ProofOfPublishing::new(1, 60, 0, 16);
    pop.declare_no_genesis_oracles();
    let mempool = Arc::new(RwLock::new(Mempool::new(&Config::default())));
    let miner = Address([0x41; 20]).to_string();

    let last = H + 3;
    let mut first_transfer: Option<NftAction> = None;
    for height in 2..=last {
        let tip = chain.read().await.state.clone();
        let version = tip.nfts.get(&NFTId::new(id.clone())).map(|n| n.updated_at);
        let txs: Vec<(&str, Transaction, bool)> = match height {
            // (tag, tx, expected in the block when the feature is on)
            2 => vec![("mint-below-h", nft_tx(mint(&alice, observed), address_of(&alice), "mint-below-h"), false)],
            3 => vec![("mint-at-h", nft_tx(mint(&alice, observed), address_of(&alice), "mint-at-h"), true)],
            4 => {
                let to_bob = transfer(&alice, &id, &bob, version.unwrap_or_default());
                first_transfer = Some(to_bob.clone());
                vec![
                    ("transfer", nft_tx(to_bob, address_of(&alice), "transfer"), true),
                    ("mint-replay", nft_tx(mint(&alice, observed), address_of(&alice), "mint-replay"), false),
                ]
            },
            5 => vec![
                ("verify", nft_tx(verify(&oracle, &id, version.unwrap_or_default()), address_of(&oracle), "verify"), true),
            ],
            6 => vec![(
                "transfer-replay",
                nft_tx(first_transfer.clone().unwrap(), address_of(&alice), "transfer-replay"),
                false,
            )],
            _ => Vec::new(),
        };
        let mut expected_ids = Vec::new();
        for (tag, tx, mined) in txs {
            let tx_id = tx.id;
            let admitted = mempool.write().await.add_transaction_with_signing_keys_at_height(tx, None, Some(height - 1));
            match admitted {
                Ok(_) => assert!(feature_active(ConsensusFeature::NftMutationV1, height), "{tag} admitted while inactive"),
                Err(e) => assert!(
                    !feature_active(ConsensusFeature::NftMutationV1, height),
                    "{tag} refused while active: {e}"
                ),
            }
            if mined && feature_on {
                expected_ids.push((tag, tx_id));
            }
        }
        let before = applier.clone();
        let block = pop.create_next_block(chain.clone(), mempool.clone(), &miner).await.expect("the producer builds the block");
        assert_eq!(block.height, height);
        let carried: Vec<_> =
            block.transactions.iter().filter(|t| t.tx_type == TransactionType::NftAction).map(|t| t.id).collect();
        assert_eq!(
            carried,
            expected_ids.iter().map(|(_, id)| *id).collect::<Vec<_>>(),
            "NFT actions mined at {height} (inapplicable ones left out): {expected_ids:?}"
        );
        let producer = chain.read().await.state.clone();
        let transitions = extract_transitions(&before, &block, block.height, block.timestamp.timestamp());
        applier.apply_transitions_batch_at_height(block.height, transitions.clone()).unwrap();
        storage.persist_block(block, transitions, None).await.unwrap();
        assert_eq!(applier.state_root, producer.state_root, "applier root at {height}");
        assert_eq!(
            serde_json::to_value(&applier.nfts.values().collect::<Vec<_>>()).unwrap(),
            serde_json::to_value(&producer.nfts.values().collect::<Vec<_>>()).unwrap(),
            "nfts at {height}"
        );
        assert_eq!(applier.weather_nft_ids, producer.weather_nft_ids, "weather NFT ids at {height}");
        if height < H || !feature_on {
            assert!(producer.nfts.is_empty(), "no NFT state at {height}");
        }
        mempool.write().await.clear_all();
    }
    let producer = chain.read().await.state.clone();

    let rows = storage.load_wal_transitions_range(1, last).unwrap();
    let mut wal = State::new();
    for height in 1..=last {
        wal.apply_transitions_batch_at_height(height, rows.iter().filter(|(h, _)| *h == height).map(|(_, t)| t.clone()))
            .unwrap();
    }
    assert_eq!(wal.state_root, producer.state_root, "WAL replay root");

    if feature_on {
        let nft = &producer.nfts[&NFTId::new(id.clone())];
        assert_eq!(nft.owner, address_of(&bob));
        assert_eq!(nft.creator, address_of(&alice));
        assert!(nft.verified);
        assert_eq!((nft.verification_count, nft.avg_confidence), (1, Some(0.9)));
        assert_eq!(producer.nfts.len(), 1, "the replayed mint made nothing");
        assert_eq!(producer.weather_nft_ids.iter().collect::<Vec<_>>(), vec![&id]);
    } else {
        assert!(producer.nfts.is_empty());
        assert!(producer.weather_nft_ids.is_empty());
    }
    assert_eq!(wal.weather_nft_ids, producer.weather_nft_ids, "WAL replay weather NFT ids");

    // A checkpoint restart keeps the weather NFT (its JSON properties go
    // through the positional checkpoint codec) and the provenance set.
    storage.force_checkpoint(&producer, last).await.unwrap();
    drop(storage);
    let reopened = Storage::open(&db, DEFAULT_CHECKPOINT_INTERVAL).unwrap();
    let (at_height, mut restored) = reopened.load_checkpoint_at_or_before(last).unwrap().expect("checkpoint");
    assert_eq!(at_height, last);
    assert_eq!(restored.weather_nft_ids, producer.weather_nft_ids, "restored weather NFT ids");
    let sorted = |state: &State| {
        let mut v: Vec<_> = state.nfts.values().map(|n| serde_json::to_string(n).unwrap()).collect();
        v.sort();
        v
    };
    assert_eq!(sorted(&restored), sorted(&producer), "restored nfts");
    restored.recalculate_state_root();
    assert_eq!(restored.state_root, producer.state_root, "recomputed root after restart");
    let storage = reopened;

    // A peer refuses an NftAction transition forced below the activation.
    let mut forced = applier.clone();
    assert!(forced
        .apply_transitions_batch_at_height(
            H - 1,
            vec![StateTransition::ApplyNftAction {
                action: mint(&alice, observed),
                block_height: H - 1,
                block_timestamp: now as i64,
            }],
        )
        .is_err());

    drop(storage);
    std::fs::remove_file(db).unwrap();
}
