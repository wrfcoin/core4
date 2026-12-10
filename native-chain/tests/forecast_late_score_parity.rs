//! Forecast late score (`forecast_late_score`): producer / follower / WAL
//! parity through the real block producer, over a whole lifecycle.
//!
//! One child process (the feature schedule is process-wide) with
//! `forecaster_key_binding` and `forecast_late_score` both scheduled at 0, so
//! the lane is dormant for heights 2..=1999 and in force from 2000.
//!
//! - Heights 2..=2000: empty blocks. The lane state stays empty.
//! - Then, on a manual clock: a station reading lands and is attested; three
//!   forecasters each commit and reveal a temperature and a pressure forecast
//!   (two buckets); the truth reading lands near the target; two
//!   `ForecastScore` transactions score them at target + 35 min; both buckets
//!   close a day later and pay, each at its cap. Before that, 19 warm-up
//!   rounds per forecaster and variable fill the track records the payment
//!   needs (they close unpaid), so the paid round is each record's 20th.
//! - Governance in the same block as the lane. Every score carries two
//!   oracle signatures, and the quorum moves under them, by proposals due at
//!   exact heights:
//!   - 3 → 2 in the block of the temperature score: valid only if governance
//!     is applied BEFORE the score, which is the producer's order;
//!   - 2 → 3 in the next block, which is offered the pressure score: valid
//!     before that block's governance and not after it, so the producer must
//!     leave it out and still produce the block;
//!   - 3 → 2 again in the block after, where the pressure score lands;
//!   - a forecaster's `stake_required` set in the closing block: the close
//!     locks part of her payment only if governance came first.
//!
//!   A follower that applied governance after the launch batch would fail the
//!   score blocks and diverge on the closing one.
//! - After the first score block the follower's state is thrown away and
//!   rebuilt from the store (WAL replay from an empty state), and the run
//!   continues on the rebuilt state. The checkpoint encoding of a populated
//!   lane is covered in `native-chain/src/storage.rs` (format 18 golden and
//!   migration tests).
//!
//! What this is not: the follower here calls `verify_block`,
//! `validate_block`, `extract_transitions` and
//! `apply_transitions_batch_at_height` directly. It does not go through the
//! node's P2P receive path (`p2p_events`), which wraps the same calls with
//! networking, fork choice and persistence.
//!
//! At EVERY height the block the producer built (`create_next_block`) is
//! verified by a separate follower (`verify_block`), validated against the
//! follower's own pre-block chain by the consensus adapter's `validate_block`
//! (block verification plus the launch-state replay, the check a node runs
//! on a received block before applying it), applied by the follower
//! through `extract_transitions` → `apply_transitions_batch_at_height`, and
//! persisted. The follower's `state_root`, lane state and balances must equal
//! the producer's own post-state. At the end the WAL is replayed from an empty
//! state and must reach the same root and lane state.

#[allow(dead_code, unused_imports)]
#[path = "../src/bin/launch_api/transition_extractor.rs"]
mod transition_extractor;

mod helpers {
    pub(crate) mod test_env {
        // Mount the canonical test-only lock and fixture pins (#3521).
        include!("../src/bin/launch_api/test_env.rs");
    }
}

use std::sync::Arc;
use std::sync::atomic::{AtomicI64, Ordering};

use rustc_hash::FxHashSet;
use tokio::sync::RwLock;
use transition_extractor::extract_transitions;
use wrfcoin_consensus_engines::{ConsensusEngine, PopConsensusAdapter};
use wrfcoin_native_chain::blockchain::chain::Blockchain;
use wrfcoin_native_chain::config::settings::Config;
use wrfcoin_native_chain::consensus::proof_of_publishing::{Clock, ProofOfPublishing};
use wrfcoin_native_chain::mempool::pool::Mempool;
use wrfcoin_native_chain::storage::Storage;
use wrfcoin_shared_protocol::blockchain::block::Block;
use wrfcoin_shared_protocol::blockchain::state::{
    GovernanceParameterUpdate, GovernanceProposalStatus, State, StateTransition,
};
use wrfcoin_shared_protocol::blockchain::transaction::{
    CommitPayload, ForecastArtifactManifest, OracleAttestationPayload, RevealPayload, Transaction,
    TransactionInput, TransactionOutput, TransactionType,
};
use wrfcoin_shared_protocol::common::types::{Address, Balance};
use wrfcoin_shared_protocol::consensus::forecast_late_score::{
    BUCKET_CAP, ForecastScorePayload, LateScoreVariable, MAX_FORECAST_SCORE_TXS_PER_BLOCK,
    ObservationAttestation, ObservationSignature, SCORE_OPENS_AFTER_SECS, TRACK_RECORD_LEN,
    bucket_closes_at, bucket_hour, forecast_score_message, score_outpoint, track_record_key,
};
use wrfcoin_shared_protocol::crypto::chain_binding::{
    ChainIdentity, FORECAST_LATE_SCORE_KEY_BINDING_LEAD_BLOCKS, GENESIS_CHAIN_ID_KEY,
    forecast_late_score_active, refresh_feature_schedule_extensions,
};
use wrfcoin_shared_protocol::crypto::hash::{Hash, hash_string};
use wrfcoin_shared_protocol::crypto::signature::{PrivateKey, PublicKey};
use wrfcoin_shared_protocol::station_registry::{
    ContributionProvenanceClass, DataQualityTier, StationLocation, WeatherStation,
};

const ACTIVE: u64 = FORECAST_LATE_SCORE_KEY_BINDING_LEAD_BLOCKS;
/// Track-record warm-up rounds before the paid lifecycle: with the paid
/// round, each forecaster's record per variable is exactly full.
const WARMUP_ROUNDS: usize = TRACK_RECORD_LEN - 1;
/// Warm-up scores: one temperature and one pressure score per round.
const WARMUP_SCORES: usize = 2 * WARMUP_ROUNDS;
/// Empty blocks that carry the clock from the warm-up scores to the close of
/// every warm-up bucket (about a day). Spread over several blocks: a station
/// reading's time may lead its last accepted reading only by an allowance
/// that grows with the blocks in between.
const WARMUP_CLOSE_BLOCKS: i64 = 16;
/// Blocks of the warm-up: commit and reveal per round, the truth reading
/// (commit, reveal), the score blocks, and the closing blocks.
const WARMUP_BLOCKS: u64 = (2 * WARMUP_ROUNDS
    + 2
    + WARMUP_SCORES.div_ceil(MAX_FORECAST_SCORE_TXS_PER_BLOCK)) as u64
    + WARMUP_CLOSE_BLOCKS as u64;
/// The block that carries the temperature score and lowers the quorum to 2.
const SCORE_HEIGHT: u64 = ACTIVE + 7 + WARMUP_BLOCKS;
/// The block that raises the quorum back to 3 and is offered the pressure score.
const RAISE_HEIGHT: u64 = ACTIVE + 8 + WARMUP_BLOCKS;
/// The block that lowers the quorum to 2 again and carries the pressure score.
const RESCORE_HEIGHT: u64 = ACTIVE + 9 + WARMUP_BLOCKS;
/// The block that closes the buckets, and the stake change the close meets.
const CLOSE_HEIGHT: u64 = ACTIVE + 10 + WARMUP_BLOCKS;
/// What Alice must lock from the closing block on.
const ALICE_STAKE_REQUIRED: u128 = 10_000_000;
const CHILD_ENV: &str = "WRFCOIN_FORECAST_LATE_SCORE_PARITY_CHILD";
const TEST_NAME: &str = "forecast_late_score_producer_follower_wal";
const STATION: &str = "st-parity-1";
/// A whole hour.
const START: i64 = 1_800_000_000 - 1_800_000_000 % 3_600;
const HOUR: i64 = 3_600;
/// The lead every forecast here uses (the chain scores and pays 6 h and 12 h).
/// 12 h: the one lead both variables are paid at (pressure is not paid at 6 h).
const LEAD: u32 = 12;
const LEAD_SECS: i64 = LEAD as i64 * HOUR;

struct ManualClock(AtomicI64);
impl Clock for ManualClock {
    fn now(&self) -> chrono::DateTime<chrono::Utc> {
        chrono::DateTime::from_timestamp(self.0.load(Ordering::SeqCst), 0).expect("representable")
    }
}

fn key(seed: u8) -> PrivateKey {
    PrivateKey::from_bytes(&[seed; 32]).expect("32-byte ed25519 seed")
}
fn address_of(k: &PrivateKey) -> Address {
    Address::from_public_key(&PublicKey::from_private_key(k))
}
fn oracle_id(k: &PrivateKey) -> String {
    PublicKey::from_private_key(k).to_hex()
}

/// A transaction shell stamped with the manual clock's time, paying its own
/// sender (a forecast commit must be key-bound: sender and every output are
/// the address of the key that signed it).
fn shell(tx_type: TransactionType, sender: Address, now: i64, tag: &str) -> Transaction {
    let mut tx = Transaction::new(
        vec![TransactionInput {
            txid: hash_string(&format!("late-score-parity-{tag}")),
            vout: 0,
            signature: None,
            public_key: None,
            coinbase_data: None,
        }],
        vec![TransactionOutput {
            amount: 0,
            address: sender.to_string(),
            script: "OP_TRUE".to_string(),
            nft_data: None,
        }],
    );
    tx.tx_type = tx_type;
    tx.sender_address = sender;
    tx.timestamp = chrono::DateTime::from_timestamp(now, 0).expect("representable");
    tx
}

/// A relayed score: its one input is the outpoint derived from the signed
/// payload, as mempool admission requires.
fn score_tx(relay: Address, now: i64, payload: &ForecastScorePayload) -> Transaction {
    let identity = ChainIdentity::active();
    let mut tx = shell(TransactionType::ForecastScore, relay, now, "score");
    tx.inputs[0].txid = score_outpoint(&identity.chain_id, &identity.network_id, payload);
    with_data(tx, payload, 0)
}

fn with_data<T: serde::Serialize>(mut tx: Transaction, payload: &T, fee: u64) -> Transaction {
    tx.data = Some(serde_json::to_string(payload).expect("payload serializes"));
    tx.fee = fee;
    tx.set_id();
    tx
}

struct Pair {
    commit: Transaction,
    reveal: Transaction,
    commit_id: String,
}

/// A commit and its reveal for `contribution_type`, signed by `signer`.
fn commit_reveal(
    signer: &PrivateKey,
    contribution_type: &str,
    data: serde_json::Value,
    lead_hours: Option<u32>,
    payload_time: i64,
    tag: &str,
) -> Pair {
    let nonce = format!("nonce-{tag}");
    let commit_id =
        Transaction::compute_commit_id(&data, &nonce, STATION, payload_time, contribution_type);
    let mut commit = CommitPayload {
        commit_id: commit_id.clone(),
        station_id: STATION.to_string(),
        timestamp: payload_time,
        contribution_type: contribution_type.to_string(),
        auth_pubkey: None,
        auth_signature: None,
    };
    commit.sign_authorization(signer);
    let reveal = RevealPayload {
        commit_id: commit_id.clone(),
        station_id: STATION.to_string(),
        timestamp: payload_time,
        contribution_type: contribution_type.to_string(),
        data,
        nonce,
        data_cid: None,
        data_hash: None,
        storage_provider: None,
        provenance: None,
        manifest: lead_hours.map(|horizon_hours| ForecastArtifactManifest {
            schema_version: 1,
            model_id: "parity-model".to_string(),
            input_hash: "11".repeat(32),
            output_hash: "22".repeat(32),
            produced_at: payload_time,
            region: STATION.to_string(),
            horizon_hours,
            input_variables: vec!["temp_c".to_string()],
            output_variables: vec!["temp_c".to_string()],
        }),
        verification_receipt: None,
        compute_receipt: None,
        quality_tier: None,
    };
    let (commit_type, reveal_type) = if contribution_type == "forecast" {
        (
            TransactionType::ForecastCommit,
            TransactionType::ForecastReveal,
        )
    } else {
        (
            TransactionType::ContributionCommit,
            TransactionType::ContributionReveal,
        )
    };
    let sender = address_of(signer);
    Pair {
        commit: with_data(
            shell(commit_type, sender, payload_time, &format!("commit-{tag}")),
            &commit,
            0,
        ),
        // Non-zero fee: a zero-fee reveal needs a compute receipt.
        reveal: with_data(
            shell(reveal_type, sender, payload_time, &format!("reveal-{tag}")),
            &reveal,
            1,
        ),
        commit_id,
    }
}

fn reading(owner: &PrivateKey, now: i64, tag: &str) -> Pair {
    let data = serde_json::json!({
        "quality": 1.0, "volume": 1.0, "uniqueness": 1.0,
        "temperature_c": 20.0, "humidity_percent": 60.0, "pressure_hpa": 1014.0,
        "wind_speed_ms": 2.8, "precipitation_mm": 0.0, "dewpoint_c": 12.0
    });
    commit_reveal(owner, "contribution", data, None, now, tag)
}

fn attestation_tx(commit_id: &str, oracle: &PrivateKey, now: i64, tag: &str) -> Transaction {
    let mut payload = OracleAttestationPayload {
        commit_id: commit_id.to_string(),
        oracle_id: oracle_id(oracle),
        approved: true,
        signature: None,
        confidence: Some(1.0),
        timestamp: now,
        nonce: Some(format!("att-{tag}")),
    };
    payload.signature = Some(
        oracle
            .sign(payload.signing_message().as_bytes())
            .to_string(),
    );
    with_data(
        shell(
            TransactionType::OracleAttestation,
            address_of(oracle),
            now,
            &format!("att-{tag}"),
        ),
        &payload,
        0,
    )
}

#[test]
fn forecast_late_score_producer_follower_wal() {
    if std::env::var_os(CHILD_ENV).is_none() {
        let out = std::process::Command::new(std::env::current_exe().unwrap())
            .args(["--exact", TEST_NAME, "--nocapture"])
            .env(CHILD_ENV, "1")
            .env("WRFCOIN_CHAIN_ID", "777")
            .env("WRFCOIN_NETWORK_ID", "testnet")
            .output()
            .unwrap();
        let stdout = String::from_utf8_lossy(&out.stdout);
        assert!(
            out.status.success() && stdout.contains("1 passed"),
            "child failed:\n{stdout}\n{}",
            String::from_utf8_lossy(&out.stderr)
        );
        return;
    }
    refresh_feature_schedule_extensions(vec![
        ("forecaster_key_binding".to_string(), 0),
        ("forecast_late_score_v2".to_string(), 0),
    ]);
    assert!(!forecast_late_score_active(ACTIVE - 1));
    assert!(forecast_late_score_active(ACTIVE));
    tokio::runtime::Builder::new_multi_thread()
        .worker_threads(2)
        .enable_all()
        .build()
        .unwrap()
        .block_on(run());
}

async fn run() {
    let owner = key(0x01);
    let (alice, bob, carol) = (key(0x11), key(0x12), key(0x13));
    let (oracle_a, oracle_b, oracle_c) = (key(0x21), key(0x22), key(0x23));
    let oracle_set: FxHashSet<String> = [&oracle_a, &oracle_b, &oracle_c]
        .into_iter()
        .map(oracle_id)
        .collect();
    let (proposer, voter) = (Address([0x51; 20]), Address([0x52; 20]));

    // Genesis, with the station and the oracle set as WAL transitions.
    let mut genesis = Block::new(1, Hash::default(), Vec::new(), 1, 1);
    genesis
        .metadata
        .insert(GENESIS_CHAIN_ID_KEY.into(), "777".into());
    let mut genesis_transitions = extract_transitions(&State::new(), &genesis, 1, 0);
    genesis_transitions.push(StateTransition::ApplyStationRegistration {
        station: WeatherStation {
            station_id: STATION.to_string(),
            owner_address: address_of(&owner).to_string(),
            location: StationLocation {
                latitude: 46.7867,
                longitude: -92.1005,
                elevation_meters: Some(215.0),
            },
            hardware_model: "parity-station".to_string(),
            calibration_date: None,
            is_active: true,
            reputation_score: 50,
            data_quality_tier: DataQualityTier::Gold,
            // Not `Real`: a real reading needs same-block quorum to be mined,
            // which is a different fence from the one under test. An
            // unclassified reading counts for the skill rule.
            provenance_class: ContributionProvenanceClass::Unclassified,
            ring_public_key: None,
        },
    });
    // Three oracles and a quorum of 3, until governance lowers it to 2 in
    // the score block.
    genesis_transitions.push(StateTransition::SetOracleConfig {
        oracle_set: oracle_set.iter().cloned().collect(),
        oracle_quorum: 3,
    });
    // A funded proposer, a staked voter, and the two proposals, voted.
    genesis_transitions.extend([
        StateTransition::ApplyReward {
            address: proposer,
            amount: Balance::new(10_000),
            reason: "parity-genesis".to_string(),
        },
        StateTransition::ApplyReward {
            address: voter,
            amount: Balance::new(100),
            reason: "parity-genesis".to_string(),
        },
        StateTransition::LockToStake {
            address: voter,
            amount: Balance::new(100),
        },
    ]);
    for (proposal_id, update, voting_deadline) in [
        (
            "quorum-to-2",
            GovernanceParameterUpdate::OracleQuorum(2),
            SCORE_HEIGHT,
        ),
        (
            "quorum-to-3",
            GovernanceParameterUpdate::OracleQuorum(3),
            RAISE_HEIGHT,
        ),
        (
            "quorum-to-2-again",
            GovernanceParameterUpdate::OracleQuorum(2),
            RESCORE_HEIGHT,
        ),
        (
            "alice-stake",
            GovernanceParameterUpdate::StakeRequired {
                address: address_of(&alice),
                amount: Balance::new(ALICE_STAKE_REQUIRED),
            },
            CLOSE_HEIGHT,
        ),
    ] {
        genesis_transitions.push(StateTransition::CreateGovernanceProposal {
            proposer,
            proposal_id: proposal_id.to_string(),
            update,
            voting_deadline,
            deposit: Balance::new(1_000),
            created_at_block: 1,
            current_timestamp: 0,
        });
        genesis_transitions.push(StateTransition::VoteGovernanceProposal {
            proposal_id: proposal_id.to_string(),
            voter,
            approve: true,
            voting_power: 100,
            current_block: 1,
        });
    }
    let mut follower = State::new();
    follower
        .apply_transitions_batch_at_height(1, genesis_transitions.clone())
        .unwrap();
    let chain = Arc::new(RwLock::new(Blockchain::default()));
    {
        let mut c = chain.write().await;
        c.height = 1;
        c.state = follower.clone();
    }
    let db = std::env::temp_dir().join(format!(
        "forecast-late-score-parity-{}.redb",
        std::process::id()
    ));
    let _ = std::fs::remove_file(&db);
    // No checkpoint inside the run, so the WAL keeps every block for the replay.
    let mut storage = Storage::open(&db, 1_000_000).unwrap();
    storage
        .persist_block(genesis, genesis_transitions, None)
        .await
        .unwrap();

    let clock = Arc::new(ManualClock(AtomicI64::new(START)));
    let mut producer_pop = ProofOfPublishing::new(1, 60, 0, 32);
    producer_pop.declare_no_genesis_oracles();
    producer_pop.set_clock(clock.clone());
    let mut verifier_pop = ProofOfPublishing::new(1, 60, 0, 32);
    verifier_pop.declare_no_genesis_oracles();
    verifier_pop.set_clock(clock.clone());
    // The node's received-block validation: the consensus adapter, on a
    // follower chain that holds only the pre-block state and tip.
    let mut validator_pop = ProofOfPublishing::new(1, 60, 0, 32);
    validator_pop.declare_no_genesis_oracles();
    validator_pop.set_clock(clock.clone());
    let validator = PopConsensusAdapter::new(validator_pop);
    let mempool = Arc::new(RwLock::new(Mempool::new(&Config::default())));
    let miner = Address([0x41; 20]).to_string();

    // One block: admit `txs`, produce, verify as a follower, apply as a
    // follower, persist, compare. Returns the block's own timestamp.
    let mut height = 1u64;
    // The oracle quorum in force for the next block.
    let mut quorum_now = 3usize;
    // How many offered transactions the producer must leave out of the next block.
    let expect_left_out = std::cell::Cell::new(0usize);
    macro_rules! block {
        ($now:expr, $txs:expr) => {{
            height += 1;
            let now: i64 = $now;
            clock.0.store(now, Ordering::SeqCst);
            let txs: Vec<(&str, Transaction)> = $txs;
            let carried = txs.len();
            for (tag, tx) in txs {
                let signing_keys = chain.read().await.state.signing_keys.clone();
                mempool
                    .write()
                    .await
                    .add_transaction_with_signing_keys_at_height(
                        tx,
                        Some(&signing_keys),
                        Some(height - 1),
                    )
                    .unwrap_or_else(|e| {
                        panic!("{tag} refused at admission for height {height}: {e}")
                    });
            }
            let before = follower.clone();
            let block = producer_pop
                .create_next_block(chain.clone(), mempool.clone(), &miner)
                .await
                .unwrap_or_else(|e| panic!("producer failed at {height}: {e}"));
            assert_eq!(block.height, height);
            // Coinbase plus every transaction offered, less the ones this
            // block must leave out.
            assert_eq!(
                block.transactions.len(),
                carried + 1 - expect_left_out.replace(0),
                "transactions carried at {height}"
            );
            let block_time = block.timestamp.timestamp();
            assert!(
                verifier_pop
                    .verify_block(&block, &oracle_set, quorum_now, &[])
                    .await
                    .expect("verdict"),
                "a follower rejects the producer's block at {height}"
            );
            {
                let mut pre_block = Blockchain::default();
                pre_block.height = height - 1;
                pre_block.tip = block.prev_block_hash;
                pre_block.state = before.clone();
                assert!(
                    validator
                        .validate_block(&block, &pre_block)
                        .await
                        .unwrap_or_else(|e| panic!("validate_block failed at {height}: {e}")),
                    "validate_block refuses the producer's block at {height}"
                );
            }
            let producer = chain.read().await.state.clone();
            let transitions = extract_transitions(&before, &block, block.height, block_time);
            follower
                .apply_transitions_batch_at_height(block.height, transitions.clone())
                .unwrap_or_else(|e| panic!("follower apply failed at {height}: {e}"));
            storage
                .persist_block(block, transitions, None)
                .await
                .unwrap();
            assert_eq!(
                follower.forecast_late_score, producer.forecast_late_score,
                "lane state at {height}"
            );
            assert_eq!(
                follower.state_root, producer.state_root,
                "follower root at {height}"
            );
            for who in [&alice, &bob, &carol, &owner] {
                let balance = |s: &State| {
                    s.get_account(&address_of(who))
                        .map(|a| (a.balance, a.stake_locked, a.spendable_balance))
                };
                assert_eq!(
                    balance(&follower),
                    balance(&producer),
                    "balance at {height}"
                );
            }
            mempool.write().await.clear_all();
            block_time
        }};
    }

    // ---- Dormant: empty blocks up to the effective height. ----
    let mut now = START;
    while height < ACTIVE {
        now += 60;
        block!(now, Vec::new());
        assert!(
            follower.forecast_late_score.is_empty(),
            "the lane is empty at {height}"
        );
    }
    assert_eq!(height, ACTIVE);

    // ---- A station reading lands and reaches quorum (the window). ----
    now += 60;
    let window = reading(&owner, now, "window");
    block!(now, vec![("window commit", window.commit.clone())]);
    now += 60;
    block!(
        now,
        vec![
            ("window reveal", window.reveal.clone()),
            (
                "window att a",
                attestation_tx(&window.commit_id, &oracle_a, now, "window-a")
            ),
            (
                "window att b",
                attestation_tx(&window.commit_id, &oracle_b, now, "window-b")
            ),
            // A third attestation: the warm-up scores run at quorum 3.
            (
                "window att c",
                attestation_tx(&window.commit_id, &oracle_c, now, "window-c")
            ),
        ]
    );

    // ---- Track-record warm-up: 19 scored rounds per forecaster and
    // variable, through real blocks at quorum 3. Their buckets close before
    // the paid lifecycle with nothing paid (no record is full yet); the paid
    // round below is each record's 20th score. ----
    let warm_values = [
        (&alice, 2_040i64, 101_440i64, "alice"),
        (&bob, 2_150, 101_550, "bob"),
        (&carol, 2_010, 101_410, "carol"),
    ];
    // (commit height, commit time, temperature ids, pressure ids)
    let mut warm_rounds: Vec<(u64, i64, Vec<String>, Vec<String>)> = Vec::new();
    for round in 0..WARMUP_ROUNDS {
        now += HOUR;
        let mut temp = Vec::new();
        let mut pres = Vec::new();
        for (who, t, p, name) in warm_values {
            temp.push(commit_reveal(
                who,
                "forecast",
                serde_json::json!({ "temp_c_centi": t }),
                Some(LEAD),
                now,
                &format!("warm{round}-{name}"),
            ));
            pres.push(commit_reveal(
                who,
                "forecast",
                serde_json::json!({ "pressure_pa": p }),
                Some(LEAD),
                now,
                &format!("warm{round}-{name}-p"),
            ));
        }
        let commit_time = block!(
            now,
            temp.iter()
                .chain(&pres)
                .map(|f| ("warm-up commit", f.commit.clone()))
                .collect()
        );
        let commit_height = height;
        now += 60;
        block!(
            now,
            temp.iter()
                .chain(&pres)
                .map(|f| ("warm-up reveal", f.reveal.clone()))
                .collect()
        );
        let ids = |pairs: &[Pair]| pairs.iter().map(|f| f.commit_id.clone()).collect();
        warm_rounds.push((commit_height, commit_time, ids(&temp), ids(&pres)));
    }
    // One truth reading for every warm-up round: it lands above all of their
    // commit heights.
    now += HOUR;
    // Not the same weather values as the other readings: identical
    // consecutive readings of a station are not all accepted.
    let warm_truth = commit_reveal(
        &owner,
        "contribution",
        serde_json::json!({
            "quality": 1.0, "volume": 1.0, "uniqueness": 1.0,
            "temperature_c": 19.0, "humidity_percent": 62.0, "pressure_hpa": 1013.0,
            "wind_speed_ms": 2.1, "precipitation_mm": 0.0, "dewpoint_c": 11.0
        }),
        None,
        now,
        "warm-truth",
    );
    block!(now, vec![("warm-up truth commit", warm_truth.commit.clone())]);
    now += 60;
    block!(
        now,
        vec![
            ("warm-up truth reveal", warm_truth.reveal.clone()),
            (
                "warm-up truth att a",
                attestation_tx(&warm_truth.commit_id, &oracle_a, now, "warm-truth-a")
            ),
            (
                "warm-up truth att b",
                attestation_tx(&warm_truth.commit_id, &oracle_b, now, "warm-truth-b")
            ),
            (
                "warm-up truth att c",
                attestation_tx(&warm_truth.commit_id, &oracle_c, now, "warm-truth-c")
            ),
        ]
    );
    let warm_score = |commit_height: u64,
                      commit_time: i64,
                      variable,
                      truth_value: i64,
                      ids: &[String]| {
        let attestation = ObservationAttestation {
            station_id: STATION.to_string(),
            variable,
            lead_hours: LEAD,
            commit_height,
            commit_time,
            target: commit_time + LEAD_SECS,
            truth: truth_value,
            truth_commit_id: warm_truth.commit_id.clone(),
            reference: 300,
            mean24: truth_value - 100,
            last: truth_value + 100,
            window_hash: "5a".repeat(32),
            window_commit_ids: vec![window.commit_id.clone()],
        };
        let mut forecast_commit_ids = ids.to_vec();
        forecast_commit_ids.sort();
        let identity = ChainIdentity::active();
        let message = forecast_score_message(
            &identity.chain_id,
            &identity.network_id,
            &attestation,
            &forecast_commit_ids,
        );
        let mut signatures: Vec<ObservationSignature> = [&oracle_a, &oracle_b, &oracle_c]
            .into_iter()
            .map(|oracle| ObservationSignature {
                oracle: oracle_id(oracle),
                ed25519: oracle.sign(&message).to_hex(),
            })
            .collect();
        signatures.sort_by(|a, b| a.oracle.cmp(&b.oracle));
        ForecastScorePayload {
            attestation,
            signatures,
            forecast_commit_ids,
        }
    };
    let mut warm_scores = Vec::new();
    for (commit_height, commit_time, temp, pres) in &warm_rounds {
        warm_scores.push(warm_score(
            *commit_height,
            *commit_time,
            LateScoreVariable::TemperatureC,
            2_000,
            temp,
        ));
        warm_scores.push(warm_score(
            *commit_height,
            *commit_time,
            LateScoreVariable::PressureHpa,
            101_400,
            pres,
        ));
    }
    assert_eq!(warm_scores.len(), WARMUP_SCORES);
    let last_warm_target = warm_rounds.last().map(|r| r.1 + LEAD_SECS).unwrap();
    now = last_warm_target + SCORE_OPENS_AFTER_SECS;
    let warm_relay = Address([0x78; 20]);
    for chunk in warm_scores.chunks(MAX_FORECAST_SCORE_TXS_PER_BLOCK) {
        block!(
            now,
            chunk
                .iter()
                .map(|payload| ("warm-up score", score_tx(warm_relay, now, payload)))
                .collect()
        );
        now += 60;
    }
    let record_len = |s: &State, who: &PrivateKey, variable| {
        s.forecast_late_score
            .track_records
            .get(&track_record_key(&address_of(who), STATION, variable, LEAD))
            .map_or(0, |record| record.skills.len())
    };
    for who in [&alice, &bob, &carol] {
        for variable in [LateScoreVariable::TemperatureC, LateScoreVariable::PressureHpa] {
            assert_eq!(record_len(&follower, who, variable), WARMUP_ROUNDS);
        }
    }
    // Every warm-up bucket closes; no record is full, so nothing is paid.
    let warm_closed = bucket_closes_at(bucket_hour(last_warm_target).unwrap());
    let step = (warm_closed - now) / WARMUP_CLOSE_BLOCKS + 1;
    for _ in 0..WARMUP_CLOSE_BLOCKS {
        now = (now + step).min(warm_closed);
        block!(now, Vec::new());
    }
    assert_eq!(now, warm_closed);
    {
        let lane = &follower.forecast_late_score;
        assert!(lane.buckets.is_empty() && lane.records.is_empty());
        assert!(lane.pool.is_empty(), "no warm-up bucket paid");
        for who in [&alice, &bob, &carol] {
            assert_eq!(follower.get_account(&address_of(who)).map_or(0, |a| a.balance.into_inner()), 0);
        }
    }
    assert_eq!(height, ACTIVE + 2 + WARMUP_BLOCKS);

    // ---- Three forecasters, 12 h lead, temperature and pressure: two
    // buckets, all six commits in one block. ----
    now += 60;
    let forecast = |who: &PrivateKey, data: serde_json::Value, tag: &str| {
        commit_reveal(who, "forecast", data, Some(LEAD), now, tag)
    };
    let f_alice = forecast(&alice, serde_json::json!({"temp_c_centi": 2_040}), "alice");
    let f_bob = forecast(&bob, serde_json::json!({"temp_c_centi": 2_150}), "bob");
    let f_carol = forecast(&carol, serde_json::json!({"temp_c_centi": 2_010}), "carol");
    let p_alice = forecast(&alice, serde_json::json!({"pressure_pa": 101_440}), "alice-p");
    let p_bob = forecast(&bob, serde_json::json!({"pressure_pa": 101_550}), "bob-p");
    let p_carol = forecast(&carol, serde_json::json!({"pressure_pa": 101_410}), "carol-p");
    let forecasts = [&f_alice, &f_bob, &f_carol, &p_alice, &p_bob, &p_carol];
    let commit_time = block!(
        now,
        forecasts
            .iter()
            .map(|f| ("forecast commit", f.commit.clone()))
            .collect()
    );
    let commit_height = height;
    assert_eq!(
        follower.forecast_late_score.pending[&f_alice.commit_id].commit_time,
        Some(commit_time),
        "the end-of-block close stamped the commit block's time"
    );
    now += 60;
    block!(
        now,
        forecasts
            .iter()
            .map(|f| ("forecast reveal", f.reveal.clone()))
            .collect()
    );
    let target = commit_time + LEAD_SECS;
    {
        let lane = &follower.forecast_late_score;
        assert_eq!(lane.records.len(), 6);
        assert_eq!(lane.buckets.len(), 2);
        let record = &lane.records[&f_alice.commit_id];
        assert_eq!(record.forecaster, address_of(&alice));
        assert_eq!(
            (record.commit_height, record.commit_time, record.target),
            (commit_height, commit_time, target)
        );
        assert!(lane.pending.is_empty());
    }

    // ---- The truth reading lands near the target. ----
    now = target - 60;
    let truth = reading(&owner, now, "truth");
    block!(now, vec![("truth commit", truth.commit.clone())]);
    now = target;
    block!(
        now,
        vec![
            ("truth reveal", truth.reveal.clone()),
            (
                "truth att a",
                attestation_tx(&truth.commit_id, &oracle_a, now, "truth-a")
            ),
            (
                "truth att b",
                attestation_tx(&truth.commit_id, &oracle_b, now, "truth-b")
            ),
        ]
    );

    // ---- Score at target + 35 min. Each score carries two signatures. The
    // temperature score goes in the block where governance lowers the quorum
    // from 3 to 2. ----
    let score = |variable, truth_value: i64, ids: [&Pair; 3]| {
        let attestation = ObservationAttestation {
            station_id: STATION.to_string(),
            variable,
            lead_hours: LEAD,
            commit_height,
            commit_time,
            target,
            truth: truth_value,
            truth_commit_id: truth.commit_id.clone(),
            reference: 300,
            mean24: truth_value - 100,
            last: truth_value + 100,
            window_hash: "5a".repeat(32),
            window_commit_ids: vec![window.commit_id.clone()],
        };
        let mut forecast_commit_ids: Vec<String> =
            ids.iter().map(|f| f.commit_id.clone()).collect();
        forecast_commit_ids.sort();
        let identity = ChainIdentity::active();
        let message = forecast_score_message(
            &identity.chain_id,
            &identity.network_id,
            &attestation,
            &forecast_commit_ids,
        );
        let mut signatures: Vec<ObservationSignature> = [&oracle_a, &oracle_b]
            .into_iter()
            .map(|oracle| ObservationSignature {
                oracle: oracle_id(oracle),
                ed25519: oracle.sign(&message).to_hex(),
            })
            .collect();
        signatures.sort_by(|a, b| a.oracle.cmp(&b.oracle));
        ForecastScorePayload {
            attestation,
            signatures,
            forecast_commit_ids,
        }
    };
    let temperature = score(
        LateScoreVariable::TemperatureC,
        2_000,
        [&f_alice, &f_bob, &f_carol],
    );
    let pressure = score(
        LateScoreVariable::PressureHpa,
        101_400,
        [&p_alice, &p_bob, &p_carol],
    );
    now = target + SCORE_OPENS_AFTER_SECS;
    let relay = Address([0x77; 20]);
    assert_eq!(height + 1, SCORE_HEIGHT);
    assert_eq!(follower.oracle_quorum, 3, "two signatures are below the quorum before this block");
    // The quorum the block is verified under is the one its own governance
    // transition puts in force.
    quorum_now = 2;
    block!(
        now,
        vec![(
            "temperature score",
            score_tx(relay, now, &temperature)
        )]
    );
    assert_eq!(follower.oracle_quorum, 2);
    assert_eq!(
        follower.governance.proposals["quorum-to-2"].status,
        GovernanceProposalStatus::Executed
    );
    assert!(follower.forecast_late_score.records[&p_alice.commit_id].skill.is_none());

    // ---- Restore: the follower's state is thrown away and rebuilt from the
    // store (WAL replay from an empty state, as a restarting node does), and
    // the run continues on the rebuilt state. ----
    {
        let rows = storage.load_wal_transitions_range(1, height).unwrap();
        let mut restored = State::new();
        for h in 1..=height {
            restored
                .apply_transitions_batch_at_height(
                    h,
                    rows.iter()
                        .filter(|(row_height, _)| *row_height == h)
                        .map(|(_, t)| t.clone()),
                )
                .unwrap_or_else(|e| panic!("mid-run restore failed at {h}: {e}"));
        }
        assert_eq!(restored.state_root, follower.state_root);
        assert_eq!(restored.forecast_late_score, follower.forecast_late_score);
        assert!(!restored.forecast_late_score.is_empty());
        follower = restored;
    }

    // ---- The pressure score is offered to the block that raises the quorum
    // back to 3. It passes admission and is valid against the state before
    // the block (quorum 2), but not after the block's governance: the
    // producer leaves it out and still produces the block. ----
    // The producer that leaves it out drops it from its pool, so the same
    // signed score (same outpoint) can be offered again.
    let pressure_tx = |now: i64, _offer: &str| score_tx(relay, now, &pressure);
    now += 60;
    assert_eq!(height + 1, RAISE_HEIGHT);
    quorum_now = 3;
    expect_left_out.set(1);
    block!(now, vec![("pressure score", pressure_tx(now, "score-p1"))]);
    assert_eq!(follower.oracle_quorum, 3);
    assert!(follower.forecast_late_score.records[&p_alice.commit_id].skill.is_none());
    // ---- Offered again to the block that lowers it to 2: it lands. ----
    now += 60;
    assert_eq!(height + 1, RESCORE_HEIGHT);
    quorum_now = 2;
    block!(now, vec![("pressure score", pressure_tx(now, "score-p2"))]);
    assert_eq!(follower.oracle_quorum, 2);
    {
        let lane = &follower.forecast_late_score;
        for (temp, pres) in [(&f_alice, &p_alice), (&f_bob, &p_bob), (&f_carol, &p_carol)] {
            assert!(lane.records[&temp.commit_id].skill.is_some());
            assert_eq!(
                lane.records[&temp.commit_id].skill,
                lane.records[&pres.commit_id].skill,
                "the same error against the same reference"
            );
        }
        assert_eq!(lane.records[&f_alice.commit_id].skill, Some(866_667));
        assert_eq!(lane.records[&f_bob.commit_id].skill, Some(500_000));
        assert_eq!(lane.records[&f_carol.commit_id].skill, Some(966_667));
    }
    // The paid round is each record's 20th score: every record is full.
    for who in [&alice, &bob, &carol] {
        for variable in [LateScoreVariable::TemperatureC, LateScoreVariable::PressureHpa] {
            assert_eq!(record_len(&follower, who, variable), TRACK_RECORD_LEN);
        }
    }

    // ---- The buckets close a day after the end of their hour, in the block
    // where governance sets Alice's stake requirement, and pay at the cap. ----
    let closes_at = bucket_closes_at(bucket_hour(target).unwrap());
    assert_eq!(
        follower.forecast_late_score.buckets.len(),
        2,
        "open until the day is up"
    );
    let account = |who: &PrivateKey, s: &State| {
        s.get_account(&address_of(who)).map_or((0, 0), |a| {
            (a.balance.into_inner(), a.stake_locked.into_inner())
        })
    };
    let before: Vec<(u128, u128)> = [&alice, &bob, &carol]
        .iter()
        .map(|who| account(who, &follower))
        .collect();
    assert!(before.iter().all(|(_, locked)| *locked == 0));
    now = closes_at;
    assert_eq!(height + 1, CLOSE_HEIGHT);
    block!(now, Vec::new());
    {
        let lane = &follower.forecast_late_score;
        assert!(
            lane.buckets.is_empty() && lane.records.is_empty(),
            "closed and deleted"
        );
        assert_eq!(lane.pool.len(), 1, "the epoch ledger records the payments");
        let after: Vec<(u128, u128)> = [&alice, &bob, &carol]
            .iter()
            .map(|who| account(who, &follower))
            .collect();
        let paid: Vec<u128> = after.iter().zip(&before).map(|(a, b)| a.0 - b.0).collect();
        // Nominal skill pay is 0.866667 + 0.5 + 0.966667 = 2.333334 WRF per
        // bucket: over the 2 WRF bucket cap, so each of the two buckets is
        // scaled down to exactly the cap, pro rata.
        let ledger = lane.pool.values().next().unwrap();
        assert_eq!(paid, [148_571_444, 85_714_262, 165_714_294]);
        assert_eq!(paid.iter().sum::<u128>(), 2 * BUCKET_CAP);
        assert_eq!(ledger.paid.into_inner(), 2 * BUCKET_CAP);
        assert_eq!(ledger.unissued.into_inner(), 0);
        // Governance came first: the stake requirement was in force when the
        // close credited Alice, so part of her payment is locked.
        assert_eq!(
            follower.governance.proposals["alice-stake"].status,
            GovernanceProposalStatus::Executed
        );
        assert_eq!(after[0].1, ALICE_STAKE_REQUIRED);
        assert_eq!(after[1].1, 0);
    }
    now += 60;
    block!(now, Vec::new());
    let last = height;
    let producer = chain.read().await.state.clone();

    // ---- WAL replay from an empty state. ----
    let rows = storage.load_wal_transitions_range(1, last).unwrap();
    let mut wal = State::new();
    for h in 1..=last {
        wal.apply_transitions_batch_at_height(
            h,
            rows.iter()
                .filter(|(height, _)| *height == h)
                .map(|(_, t)| t.clone()),
        )
        .unwrap_or_else(|e| panic!("WAL replay failed at {h}: {e}"));
    }
    assert_eq!(wal.state_root, producer.state_root, "WAL replay root");
    assert_eq!(
        wal.forecast_late_score, producer.forecast_late_score,
        "WAL replay lane state"
    );

    drop(storage);
    std::fs::remove_file(db).unwrap();
}
