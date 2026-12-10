//! #2750 — the historical-block replay harness, proven in both directions.
//!
//! Builds a fixture chain through the REAL stateful producer
//! (`ProofOfPublishing::create_next_block`, the same function the mining
//! route drives), carrying the shapes that matter to the live chain: a
//! governance-signed `Real` station registration (block 674's shape), a
//! commit, a reveal + attestation-quorum block with paid reward records
//! (716/851's shape), and filler blocks crossing checkpoint boundaries. Each
//! block is sealed with its state-root commitment exactly the way
//! `p2p_events`' committed fixtures seal theirs, then persisted.
//!
//! The replay half then re-executes those blocks through the follower path
//! (`replay_core`, mounted below — the same file the `replay_verify` binary
//! compiles) and asserts every committed root. The RED control perturbs the
//! replaying state at a chosen height and demands the harness FAIL naming
//! exactly that height — a harness never shown to fail is not evidence.

// The extractor's own #[cfg(test)] module references `crate::helpers::test_env`
// (the launch_api process-env lock). Mounting the real helpers.rs would drag
// in the whole AppState web, so this shim provides the one item that module
// needs, with the same poisoning-recovery semantics.
mod helpers {
    pub(crate) mod test_env {
        // Mount the canonical test-only lock and fixture pins (#3521).
        include!("../src/bin/launch_api/test_env.rs");
    }
}

#[allow(dead_code, unused_imports)]
#[path = "../src/bin/launch_api/transition_extractor.rs"]
mod transition_extractor;

#[allow(dead_code, unused_imports)]
#[path = "../src/bin/replay_verify/replay_core.rs"]
mod replay_core;

use std::sync::Arc;

use rand::{SeedableRng, rngs::StdRng};
use tokio::sync::RwLock;

use replay_core::{ReplayVerdict, replay_persisted_chain, replay_persisted_chain_observed};
use transition_extractor::extract_transitions;
use wrfcoin_native_chain::storage::Storage;
use wrfcoin_shared_protocol::blockchain::block::STATE_ROOT_METADATA_KEY;
use wrfcoin_shared_protocol::blockchain::chain::Blockchain;
use wrfcoin_shared_protocol::blockchain::state::StateTransition;
use wrfcoin_shared_protocol::blockchain::transaction::{
    CommitPayload, OracleAttestationPayload, RevealPayload, StationRegistrationPayload,
    Transaction, TransactionInput, TransactionOutput, TransactionType,
};
use wrfcoin_shared_protocol::common::types::{Address, Balance};
use wrfcoin_shared_protocol::config::settings::Config;
use wrfcoin_shared_protocol::consensus::proof_of_publishing::ProofOfPublishing;
use wrfcoin_shared_protocol::crypto::hash::hash_string;
use wrfcoin_shared_protocol::crypto::signature::{PrivateKey, PublicKey};
use wrfcoin_shared_protocol::mempool::pool::Mempool;
use wrfcoin_shared_protocol::station_registry::{ContributionProvenanceClass, DataQualityTier};

const GOVERNANCE_ENV: &str = "WRFCOIN_ORACLE_GOVERNANCE_PUBKEYS";
/// Small on purpose: the fixture's 8 blocks cross two checkpoint boundaries
/// (heights 4 and 8), exercising the checkpoint write+prune path, and the
/// final block lands ON a boundary so the retained latest checkpoint is an
/// assertable anchor (storage keeps only the newest non-genesis checkpoint).
const CHECKPOINT_INTERVAL: u64 = 4;
const FIXTURE_TS: i64 = 1_700_800_000;

fn tmp_db(tag: &str) -> std::path::PathBuf {
    std::env::temp_dir().join(format!("wrfcoin-2750-{tag}-{}.redb", fastrand::u64(..)))
}

// --- transaction builders, copied from the 2537 production-path suite -------

fn build_tx(tx_type: TransactionType, tag: &str) -> Transaction {
    let mut tx = Transaction::new(
        vec![TransactionInput {
            txid: hash_string(&format!("input-{tag}")),
            vout: 0,
            signature: None,
            public_key: None,
            coinbase_data: None,
        }],
        vec![TransactionOutput {
            amount: 1,
            address: format!("wrf-{tag}"),
            script: "OP_TRUE".to_string(),
            nft_data: None,
        }],
    );
    tx.tx_type = tx_type;
    tx.set_id();
    tx
}

fn oracle_identity(seed: u64) -> (PrivateKey, String) {
    let mut rng = StdRng::seed_from_u64(seed);
    let private_key = PrivateKey::generate(&mut rng);
    let oracle_id = PublicKey::from_private_key(&private_key).to_string();
    (private_key, oracle_id)
}

fn registration_tx(
    station_id: &str,
    owner_address: &str,
    owner_key: &PrivateKey,
    governance_key: &PrivateKey,
) -> Transaction {
    let mut payload = StationRegistrationPayload::new(
        station_id,
        owner_address,
        46.7867,
        -92.1005,
        "replay-fixture-station",
        DataQualityTier::Gold,
        ContributionProvenanceClass::Real,
    );
    payload.sign_ownership(owner_key);
    payload.sign(governance_key);
    let mut tx = build_tx(TransactionType::StationRegistration, "station-reg-2750");
    tx.data = Some(serde_json::to_string(&payload).expect("serialize registration"));
    tx.set_id();
    tx
}

fn weather_commit_and_reveal(station_id: &str) -> (CommitPayload, RevealPayload, String) {
    let payload = serde_json::json!({
        "quality": 1.0,
        "volume": 1.0,
        "uniqueness": 1.0,
        "temperature_c": 21.5,
        "humidity_percent": 60.0,
        "pressure_hpa": 1014.0,
        "wind_speed_ms": 2.8,
        "precipitation_mm": 0.0,
        "dewpoint_c": 13.5
    });
    let nonce = "nonce-2750".to_string();
    let commit_id = Transaction::compute_commit_id(
        &payload,
        &nonce,
        station_id,
        FIXTURE_TS,
        "contribution",
    );
    let mut rng = StdRng::seed_from_u64(27_500);
    let auth_key = PrivateKey::generate(&mut rng);
    let mut commit_payload = CommitPayload {
        commit_id: commit_id.clone(),
        station_id: station_id.to_string(),
        timestamp: FIXTURE_TS,
        contribution_type: "contribution".to_string(),
        auth_pubkey: None,
        auth_signature: None,
    };
    commit_payload.sign_authorization(&auth_key);

    let reveal_payload = RevealPayload {
        commit_id: commit_id.clone(),
        station_id: station_id.to_string(),
        timestamp: FIXTURE_TS,
        contribution_type: "contribution".to_string(),
        data: payload,
        nonce,
        data_cid: None,
        data_hash: None,
        storage_provider: None,
        provenance: None,
        manifest: None,
        verification_receipt: None,
        compute_receipt: None,
        quality_tier: None,
    };
    (commit_payload, reveal_payload, commit_id)
}

fn signed_attestation_tx(
    commit_id: &str,
    private_key: &PrivateKey,
    oracle_id: &str,
    timestamp: i64,
    tag: &str,
) -> Transaction {
    let mut payload = OracleAttestationPayload {
        commit_id: commit_id.to_string(),
        oracle_id: oracle_id.to_string(),
        approved: true,
        signature: None,
        confidence: Some(1.0),
        timestamp,
        nonce: Some(format!("nonce-{tag}")),
    };
    payload.signature =
        Some(private_key.sign(payload.signing_message().as_bytes()).to_string());
    let mut tx = build_tx(TransactionType::OracleAttestation, &format!("att-{tag}"));
    tx.data = Some(serde_json::to_string(&payload).expect("serialize attestation"));
    tx.set_id();
    tx
}

// --- the fixture producer ---------------------------------------------------

/// What the fixture builder reports about the chain it built, so tests can
/// assert against real numbers instead of magic constants.
struct FixtureSummary {
    db_path: std::path::PathBuf,
    blocks: u64,
    registration_height: u64,
    reward_height: u64,
}

/// Build a fixture chain through the real stateful producer and persist it —
/// genesis state, then one block each for registration / commit /
/// reveal+quorum, then filler blocks to cross two checkpoint boundaries.
async fn build_fixture(tag: &str) -> FixtureSummary {
    // Env is process-global: hold the lock for the whole build (signing AND
    // block application read the governance allowlist).
    let _env = helpers::test_env::lock();
    let mut rng = StdRng::seed_from_u64(2_055_215);
    let governance_key = PrivateKey::generate(&mut rng);
    std::env::set_var(
        GOVERNANCE_ENV,
        PublicKey::from_private_key(&governance_key).to_hex(),
    );
    let owner_key = PrivateKey::generate(&mut rng);
    let contributor = Address::from_public_key(&PublicKey::from_private_key(&owner_key));
    let miner_hex = format!("0x{}", hex::encode([0x4d_u8; 20]));

    let (oracle_a_key, oracle_a) = oracle_identity(27_510);
    let (oracle_b_key, oracle_b) = oracle_identity(27_520);

    // Genesis content: oracle config + contributor account, exactly the class
    // of state the live chain carries at its cut.
    let mut chain = Blockchain::default();
    chain.state.create_account(contributor, Balance::new(0));
    chain
        .apply_state_transition(StateTransition::SetOracleConfig {
            oracle_set: vec![oracle_a.clone(), oracle_b.clone()],
            oracle_quorum: 2,
        })
        .expect("set oracle config");

    let db_path = tmp_db(tag);
    let mut storage = Storage::open(&db_path, CHECKPOINT_INTERVAL).expect("open fixture db");
    storage
        .persist_genesis_state(&chain.state)
        .await
        .expect("persist genesis state");

    let station_id = "PWS-REPLAY-FIXTURE-674";
    let (commit_payload, reveal_payload, commit_id) = weather_commit_and_reveal(station_id);

    let blockchain = Arc::new(RwLock::new(chain));
    let mempool = Arc::new(RwLock::new(Mempool::new(&Config::default())));
    let mut pop = ProofOfPublishing::new(1, 60, 0, 16);
    pop.declare_no_genesis_oracles();

    let mut blocks = 0u64;
    let mut registration_height = 0u64;
    let mut reward_height = 0u64;

    for plan in 1..=8u64 {
        // Enqueue this block's transactions.
        {
            let mut mp = mempool.write().await;
            match plan {
                1 => {
                    mp.add_transaction(registration_tx(
                        station_id,
                        &contributor.to_string(),
                        &owner_key,
                        &governance_key,
                    ))
                    .expect("enqueue registration");
                },
                2 => {
                    let mut tx = build_tx(TransactionType::ContributionCommit, "commit-2750");
                    tx.data = Some(
                        serde_json::to_string(&commit_payload).expect("serialize commit"),
                    );
                    tx.set_id();
                    mp.add_transaction(tx).expect("enqueue commit");
                },
                3 => {
                    let signing_keys =
                        { blockchain.read().await.state.signing_keys.clone() };
                    let mut reveal_tx =
                        build_tx(TransactionType::ContributionReveal, "reveal-2750");
                    reveal_tx.data = Some(
                        serde_json::to_string(&reveal_payload).expect("serialize reveal"),
                    );
                    reveal_tx.sender_address = contributor;
                    reveal_tx.fee = 1;
                    reveal_tx.set_id();
                    mp.add_transaction(reveal_tx).expect("enqueue reveal");
                    mp.add_transaction_with_signing_keys(
                        signed_attestation_tx(
                            &commit_id,
                            &oracle_a_key,
                            &oracle_a,
                            FIXTURE_TS + 1,
                            "a",
                        ),
                        Some(&signing_keys),
                    )
                    .expect("enqueue attestation a");
                    mp.add_transaction_with_signing_keys(
                        signed_attestation_tx(
                            &commit_id,
                            &oracle_b_key,
                            &oracle_b,
                            FIXTURE_TS + 2,
                            "b",
                        ),
                        Some(&signing_keys),
                    )
                    .expect("enqueue attestation b");
                },
                _ => {}, // filler blocks: coinbase only
            }
        }

        // Producer state BEFORE this block — the extractor's contract.
        let pre_state = { blockchain.read().await.state.clone() };

        let mut block = pop
            .create_next_block(blockchain.clone(), mempool.clone(), &miner_hex)
            .await
            .expect("fixture block should be produced by the real stateful producer");

        // Seal the state-root commitment exactly the way the p2p committed
        // fixtures do: root into metadata, re-hash, rebuild the chain so its
        // tip is the sealed hash.
        {
            let produced = blockchain.read().await;
            block.metadata.insert(
                STATE_ROOT_METADATA_KEY.to_string(),
                produced.state.state_root.to_string(),
            );
            block.set_hash(block.calculate_hash());
            let mut window = produced.blocks().clone();
            window.insert(block.height, block.clone());
            let rebuilt = Blockchain::from_persisted(
                produced.height,
                block.hash.expect("sealed block has a hash"),
                produced.state.clone(),
                window,
                produced.total_block_count(),
                produced.finalized_height(),
            );
            drop(produced);
            *blockchain.write().await = rebuilt;
        }

        let transitions = extract_transitions(
            &pre_state,
            &block,
            block.height,
            block.timestamp.timestamp(),
        );
        let post_state = { blockchain.read().await.state.clone() };
        let checkpoint = storage
            .checkpoint_state_bytes(block.height, &post_state)
            .expect("checkpoint bytes");
        let height = block.height;
        storage
            .persist_block(block, transitions, checkpoint)
            .await
            .expect("persist fixture block");

        blocks += 1;
        match plan {
            1 => registration_height = height,
            3 => reward_height = height,
            _ => {},
        }
    }

    // The fixture must genuinely carry the live-chain shapes, or the harness
    // green run proves less than it claims.
    {
        let chain = blockchain.read().await;
        let station = chain
            .state
            .station_registry
            .get(station_id)
            .expect("fixture chain must carry a registered station (the 674 shape)");
        assert_eq!(station.provenance_class, ContributionProvenanceClass::Real);
        let paid = chain.state.contribution_reward_aggregate(&contributor).real_paid.0;
        assert!(paid > 0, "fixture chain must carry a PAID reward record (the 716 shape)");
    }

    FixtureSummary {
        db_path,
        blocks,
        registration_height,
        reward_height,
    }
}

// --- the harness, proven in both directions ---------------------------------

/// GREEN: the candidate binary replays the fixture chain and reproduces every
/// committed state root, including across two checkpoint boundaries.
#[tokio::test]
async fn a_committed_fixture_chain_replays_to_verified() {
    let fixture = build_fixture("green").await;
    // Signing verification during replay reads the same env the build used.
    let _env = helpers::test_env::lock();
    let mut rng = StdRng::seed_from_u64(2_055_215);
    let governance_key = PrivateKey::generate(&mut rng);
    std::env::set_var(
        GOVERNANCE_ENV,
        PublicKey::from_private_key(&governance_key).to_hex(),
    );

    let storage = Storage::open(&fixture.db_path, CHECKPOINT_INTERVAL).expect("reopen fixture");
    let verdict = replay_persisted_chain(&storage, None);

    match verdict {
        ReplayVerdict::Verified {
            blocks_replayed,
            roots_asserted,
            checkpoints_asserted,
            first_height,
            last_height,
        } => {
            assert_eq!(blocks_replayed, fixture.blocks);
            assert_eq!(
                roots_asserted, fixture.blocks,
                "every fixture block carries a commitment; every one must be asserted"
            );
            // A checkpoint write keeps every checkpoint inside the reorg
            // window (MAX_REORG_DEPTH blocks; the fixture is far shorter), so
            // every boundary checkpoint is retained and must be compared — the
            // fixture's final block sits on a boundary so the latest is among
            // them.
            assert!(fixture.blocks < 100, "fixture must fit inside the reorg window");
            assert_eq!(
                checkpoints_asserted,
                fixture.blocks / CHECKPOINT_INTERVAL,
                "every retained checkpoint anchor must actually be compared"
            );
            assert_eq!(first_height, 1);
            assert_eq!(last_height, fixture.blocks);
        },
        other => panic!("expected Verified, got {other:?}"),
    }
    let _ = std::fs::remove_file(&fixture.db_path);
}

/// Compare mode (`replay_verify --compare-metadata`): on the producer-built
/// fixture chain, the metadata a validating follower derives equals what every
/// block carries. The same comparison flags an edited copy of the reward
/// block, so a zero count is a finding rather than a check that cannot fire.
#[tokio::test]
async fn compare_mode_finds_no_metadata_difference_on_the_fixture_chain() {
    use replay_core::replay_persisted_chain_with_block_precheck;
    use wrfcoin_consensus_engines::{ConsensusFactory, ConsensusType};
    use wrfcoin_shared_protocol::blockchain::state::ContributionRewardRecord;

    let fixture = build_fixture("compare").await;
    let _env = helpers::test_env::lock();
    let mut rng = StdRng::seed_from_u64(2_055_215);
    let governance_key = PrivateKey::generate(&mut rng);
    std::env::set_var(
        GOVERNANCE_ENV,
        PublicKey::from_private_key(&governance_key).to_hex(),
    );

    // The node's own consensus construction, as `replay_verify` builds it.
    let adapter = ConsensusFactory::create_pop_adapter(&ConsensusFactory::default_config(
        ConsensusType::ProofOfPublishing,
    ));
    let storage = Storage::open(&fixture.db_path, CHECKPOINT_INTERVAL).expect("reopen fixture");
    let mut compared = 0u64;
    let mut differences = Vec::new();
    let mut reward_blocks_compared = 0u64;
    let mut edited_reward_block_codes = Vec::new();
    let verdict = replay_persisted_chain_with_block_precheck(
        &storage,
        None,
        |state, block| {
            compared += 1;
            for mismatch in adapter.producer_metadata_mismatches_blocking(state, block) {
                differences.push((block.height, mismatch));
            }
            let Some(raw) = block.metadata.get("reward_entries") else {
                return;
            };
            reward_blocks_compared += 1;
            let mut entries: Vec<ContributionRewardRecord> =
                serde_json::from_str(raw).expect("fixture reward_entries decode");
            entries[0].address = Address([0x5a; 20]);
            let mut edited = block.clone();
            edited.metadata.insert(
                "reward_entries".to_string(),
                serde_json::to_string(&entries).expect("entries serialize"),
            );
            edited_reward_block_codes.extend(
                adapter
                    .producer_metadata_mismatches_blocking(state, &edited)
                    .into_iter()
                    .map(|mismatch| mismatch.code),
            );
        },
        |_| {},
    );

    assert!(
        matches!(verdict, ReplayVerdict::Verified { .. }),
        "compare mode must not change the replay itself, got {verdict:?}"
    );
    assert_eq!(compared, fixture.blocks, "every fixture block is compared");
    assert!(
        reward_blocks_compared >= 1,
        "vacuity guard: the fixture carries a block with reward_entries"
    );
    assert_eq!(
        differences,
        Vec::new(),
        "a producer-built chain carries exactly the metadata a follower derives"
    );
    assert_eq!(
        edited_reward_block_codes,
        vec!["SP_CONS_METADATA_REWARD_ENTRIES_MISMATCH"],
        "the comparison must flag a reward entry with a changed payee"
    );
    let _ = std::fs::remove_file(&fixture.db_path);
}

/// The governance-order probe of `replay_verify --compare-metadata`. A block
/// with no governance transitions is not probed. With a governance batch that
/// commutes with the block's other transitions (a transfer between two
/// accounts the block does not otherwise touch), both orders reach one root.
/// A batch that cannot apply at all is reported as a failure, never as
/// agreement.
#[tokio::test]
async fn the_governance_order_probe_reports_whether_the_two_orders_agree() {
    use replay_core::probe_governance_order;

    let fixture = build_fixture("order-probe").await;
    let _env = helpers::test_env::lock();
    let storage = Storage::open(&fixture.db_path, CHECKPOINT_INTERVAL).expect("reopen fixture");
    let mut state = storage
        .load_genesis_state()
        .expect("genesis state loads")
        .expect("fixture persists a genesis state");
    let block = storage
        .load_blocks_range(1, 1)
        .expect("block 1 loads")
        .pop()
        .expect("fixture has block 1");
    assert!(
        probe_governance_order(&state, &block).is_none(),
        "a block without governance transitions is not probed"
    );

    let payer = Address([0x61; 20]);
    let payee = Address([0x62; 20]);
    state.create_account(payer, Balance::new(1_000));
    state.recalculate_state_root();
    let transfer = |amount: u128| {
        serde_json::to_string(&vec![StateTransition::BalanceTransfer {
            from: payer,
            to: payee,
            amount: Balance::new(amount),
            nonce: Some(0),
            current_block: 1,
        }])
        .expect("transition list serializes")
    };

    let mut commuting = block.clone();
    commuting.metadata.insert("governance_transitions".to_string(), transfer(10));
    let probe = probe_governance_order(&state, &commuting).expect("a governance block is probed");
    assert_eq!(probe.governance_transitions, 1);
    assert!(
        probe.transitions_before_governance > 0,
        "vacuity guard: the block has transitions the follower applies before governance, so \
         two different orders were really applied: {probe:?}"
    );
    assert!(probe.launch_first.is_ok() && probe.governance_first.is_ok(), "{probe:?}");
    assert!(probe.orders_agree(), "an unrelated transfer commutes: {probe:?}");
    // The fixture block commits to the root of a state without the extra
    // account and transfer, so the comparison with it must report a mismatch
    // here, and must report nothing for a block that carries no commitment.
    assert_eq!(probe.launch_first_matches_committed(), Some(false), "{probe:?}");
    let mut uncommitted = commuting.clone();
    uncommitted.metadata.remove(STATE_ROOT_METADATA_KEY);
    let probe_uncommitted =
        probe_governance_order(&state, &uncommitted).expect("a governance block is probed");
    assert_eq!(probe_uncommitted.launch_first_matches_committed(), None);

    // A batch neither order can apply (the payer does not have the funds):
    // the probe must report a failure rather than agreement.
    let mut failing = block.clone();
    failing.metadata.insert("governance_transitions".to_string(), transfer(1_000_000));
    let probe = probe_governance_order(&state, &failing).expect("a governance block is probed");
    assert!(
        !probe.orders_agree() && probe.launch_first.is_err() && probe.governance_first.is_err(),
        "a batch that cannot apply must not read as agreement: {probe:?}"
    );
    let _ = std::fs::remove_file(&fixture.db_path);
}

/// RED control: perturb the replaying state at a chosen height and the
/// harness must FAIL and name exactly that height. This is the harness's
/// permanently-wired proof that it can detect divergence at all — the height
/// chosen is a filler block AFTER the reward block, so the divergence is
/// introduced mid-chain, not at the end.
#[tokio::test]
async fn red_control_a_perturbed_replay_diverges_at_the_named_height() {
    let fixture = build_fixture("red").await;
    let _env = helpers::test_env::lock();
    let mut rng = StdRng::seed_from_u64(2_055_215);
    let governance_key = PrivateKey::generate(&mut rng);
    std::env::set_var(
        GOVERNANCE_ENV,
        PublicKey::from_private_key(&governance_key).to_hex(),
    );

    let perturb_at = fixture.reward_height + 2;
    assert!(perturb_at < fixture.blocks, "perturbation must land mid-chain");
    let storage = Storage::open(&fixture.db_path, CHECKPOINT_INTERVAL).expect("reopen fixture");
    let verdict = replay_persisted_chain_observed(&storage, None, |height, state| {
        if height == perturb_at {
            // The smallest consensus-visible perturbation: one balance unit.
            let victim = Address([0x77; 20]);
            state.create_account(victim, Balance::new(1));
        }
    });

    match verdict {
        ReplayVerdict::Diverged {
            height,
            committed,
            applied,
            blocks_replayed,
        } => {
            assert_eq!(
                height, perturb_at,
                "the harness must name the FIRST height where divergence began"
            );
            assert_eq!(
                blocks_replayed,
                perturb_at - 1,
                "every block before the perturbation replayed clean"
            );
            assert_ne!(committed, applied, "the two roots must actually differ");
        },
        other => panic!("a perturbed replay must diverge, got {other:?}"),
    }
    let _ = std::fs::remove_file(&fixture.db_path);
}

/// A missing fixture asserts nothing and must say so — never pass.
#[tokio::test]
async fn an_empty_database_is_unverified_not_a_pass() {
    let db_path = tmp_db("empty");
    let storage = Storage::open(&db_path, CHECKPOINT_INTERVAL).expect("open empty db");
    match replay_persisted_chain(&storage, None) {
        ReplayVerdict::Unverified { reason } => {
            assert!(
                reason.contains("genesis"),
                "the reason must name what was missing, got: {reason}"
            );
        },
        other => panic!("an empty database must be UNVERIFIED, got {other:?}"),
    }
    let _ = std::fs::remove_file(&db_path);
}

/// Genesis state but zero blocks: still UNVERIFIED — a replay of nothing is
/// not evidence of anything.
#[tokio::test]
async fn genesis_without_blocks_is_unverified_not_a_pass() {
    let db_path = tmp_db("noblocks");
    let storage = Storage::open(&db_path, CHECKPOINT_INTERVAL).expect("open db");
    let chain = Blockchain::default();
    storage
        .persist_genesis_state(&chain.state)
        .await
        .expect("persist genesis");
    match replay_persisted_chain(&storage, None) {
        ReplayVerdict::Unverified { reason } => {
            assert!(
                reason.contains("zero blocks"),
                "the reason must name the absence, got: {reason}"
            );
        },
        other => panic!("zero persisted blocks must be UNVERIFIED, got {other:?}"),
    }
    let _ = std::fs::remove_file(&db_path);
}

/// Blocks that carry NO state-root commitments replay without asserting
/// anything — and a zero-assertion run must be UNVERIFIED, never Verified.
/// This is the vacuity guard: a version-skipped or commitment-stripped chain
/// cannot silently read as proof.
#[tokio::test]
async fn a_chain_with_no_commitments_is_unverified_not_a_pass() {
    let db_path = tmp_db("nocommit");
    let mut storage = Storage::open(&db_path, CHECKPOINT_INTERVAL).expect("open db");
    let mut chain = Blockchain::default();
    storage
        .persist_genesis_state(&chain.state)
        .await
        .expect("persist genesis");

    // One empty block, sealed WITHOUT a state-root commitment.
    let mut block =
        wrfcoin_shared_protocol::blockchain::block::Block::new(1, chain.tip, vec![], 1, 1);
    block.set_hash(block.calculate_hash());
    chain.state.apply_block_finalization(1);
    chain.add_block(block.clone()).expect("add block");
    let checkpoint = storage
        .checkpoint_state_bytes(1, &chain.state)
        .expect("checkpoint bytes");
    storage
        .persist_block(block, vec![], checkpoint)
        .await
        .expect("persist block");

    match replay_persisted_chain(&storage, None) {
        ReplayVerdict::Unverified { reason } => {
            assert!(
                reason.contains("NONE carried a state-root commitment"),
                "the reason must name the vacuity, got: {reason}"
            );
        },
        other => panic!("a zero-assertion replay must be UNVERIFIED, got {other:?}"),
    }
    let _ = std::fs::remove_file(&db_path);
}

// #3317: execute the shipped replay CLI against genuine persisted v1 blocks.
async fn checkpoint_only_cli_fixture(tampered: bool, anchored: bool) -> std::path::PathBuf {
    checkpoint_cli_fixture_with_schedule(tampered, anchored, None, false).await
}

async fn checkpoint_cli_fixture_with_schedule(
    tampered: bool,
    anchored: bool,
    signing_schedule: Option<&str>,
    first_root: bool,
) -> std::path::PathBuf {
    let db_path = tmp_db("checkpoint-cli-3317");
    let mut storage = Storage::open(&db_path, if anchored { 2 } else { 4 }).expect("open");
    let mut chain = Blockchain::default();
    storage
        .persist_genesis_state(&chain.state)
        .await
        .expect("genesis");
    for height in 1..=2 {
        let mut block =
            wrfcoin_shared_protocol::blockchain::block::Block::new(1, chain.tip, vec![], 1, height);
        block.timestamp = chrono::DateTime::from_timestamp(FIXTURE_TS + height as i64, 0).unwrap();
        if height == 1 {
            if let Some(schedule) = signing_schedule {
                block.metadata.insert(
                    wrfcoin_shared_protocol::crypto::chain_binding::GENESIS_ACTIVATION_SCHEDULE_KEY
                        .into(),
                    schedule.into(),
                );
                if schedule.starts_with("0:v2") {
                    block.metadata.insert(
                        wrfcoin_shared_protocol::crypto::chain_binding::GENESIS_PROTOCOL_VERSION_KEY.into(),
                        "v2".into(),
                    );
                }
            }
        }
        chain.state.apply_block_finalization(height);
        if first_root && height == 1 {
            block.metadata.insert(
                STATE_ROOT_METADATA_KEY.into(),
                chain.state.state_root.to_string(),
            );
        } else {
            assert!(!block.metadata.contains_key(STATE_ROOT_METADATA_KEY));
        }
        let signing_version = if signing_schedule
            .is_some_and(|raw| raw.starts_with("0:v2") || (raw.contains("2:v2") && height >= 2))
        {
            wrfcoin_shared_protocol::crypto::chain_binding::SigningProtocolVersion::V2
        } else {
            wrfcoin_shared_protocol::crypto::chain_binding::SigningProtocolVersion::V1
        };
        // Header version stays1: signing semantics come from the durable schedule.
        block.set_hash(block.calculate_hash_for(signing_version, None));
        chain.add_block(block.clone()).expect("add fixture block");
        let mut checkpoint_state = chain.state.clone();
        if tampered && height == 2 {
            checkpoint_state.create_account(Address([0x91; 20]), Balance::new(1));
            checkpoint_state.recalculate_state_root();
        }
        let checkpoint = storage
            .checkpoint_state_bytes(height, &checkpoint_state)
            .expect("checkpoint");
        storage
            .persist_block(block, vec![], checkpoint)
            .await
            .expect("persist");
    }
    db_path
}

fn replay_cli_3317(db_path: &std::path::Path) -> std::process::Output {
    std::process::Command::new(env!("CARGO_BIN_EXE_replay_verify"))
        .arg(db_path)
        .env_remove("WRFCOIN_PROTOCOL_FEATURE_SCHEDULE_JSON")
        .output()
        .expect("execute replay_verify")
}

#[tokio::test]
async fn v1_checkpoint_cli_reports_distinct_evidence_3317() {
    let db_path = checkpoint_only_cli_fixture(false, true).await;
    let output = replay_cli_3317(&db_path);
    let stdout = String::from_utf8(output.stdout).expect("stdout UTF8");
    let stderr = String::from_utf8(output.stderr).expect("stderr UTF8");
    assert_eq!(output.status.code(), Some(3), "{stdout}\n{stderr}");
    assert!(stdout.contains("VERIFIED_BY_CHECKPOINT:"), "{stdout}");
    assert!(stdout.contains("checkpoint_height=2"), "{stdout}");
    assert!(stdout.contains("checkpoint_root="), "{stdout}");
    assert!(stdout.contains("replayed_root="), "{stdout}");
    assert!(stdout.contains(" MATCH"), "{stdout}");
    assert!(stdout.contains("checkpoints_asserted=1"), "{stdout}");
    assert!(stdout.contains("final_replayed_root="), "{stdout}");
    assert!(stdout.contains("0 per-block"), "{stdout}");
    let storage = Storage::open(&db_path, 2).expect("read persisted checkpoint");
    let (height, checkpoint) = storage.load_checkpoint_at_or_before(2).unwrap().unwrap();
    assert_eq!(height, 2);
    let expected_root = checkpoint.state_root.to_string();
    assert!(
        stdout.contains(&format!("checkpoint_root={expected_root}")),
        "{stdout}"
    );
    assert!(
        stdout.contains(&format!("replayed_root={expected_root}")),
        "{stdout}"
    );
    assert!(
        stdout.contains(&format!("final_replayed_root={expected_root}")),
        "{stdout}"
    );
    drop(storage);
    let _ = std::fs::remove_file(db_path);
}

#[tokio::test]
async fn v1_tampered_checkpoint_cli_names_mismatch_3317() {
    let db_path = checkpoint_only_cli_fixture(true, true).await;
    let output = replay_cli_3317(&db_path);
    let stdout = String::from_utf8(output.stdout).expect("stdout UTF8");
    let stderr = String::from_utf8(output.stderr).expect("stderr UTF8");
    assert_eq!(output.status.code(), Some(1), "{stdout}\n{stderr}");
    assert!(stdout.contains("checkpoint_height=2"), "{stdout}");
    assert!(stdout.contains(" MISMATCH"), "{stdout}");
    assert!(stderr.contains("DIVERGED at height 2"), "{stderr}");
    assert!(stdout.contains("checkpoints_asserted=1"), "{stdout}");
    let _ = std::fs::remove_file(db_path);
}

#[tokio::test]
async fn v1_no_anchor_cli_remains_unverified_3317() {
    let db_path = checkpoint_only_cli_fixture(false, false).await;
    let output = replay_cli_3317(&db_path);
    let stdout = String::from_utf8(output.stdout).expect("stdout UTF8");
    let stderr = String::from_utf8(output.stderr).expect("stderr UTF8");
    assert_eq!(output.status.code(), Some(2), "{stdout}\n{stderr}");
    assert!(stderr.contains("UNVERIFIED:"), "{stderr}");
    assert!(stdout.contains("checkpoints_asserted=0"), "{stdout}");
    assert!(!stdout.contains("VERIFIED_BY_CHECKPOINT:"), "{stdout}");
    let _ = std::fs::remove_file(db_path);
}

#[tokio::test]
async fn mandatory_root_history_is_not_checkpoint_evidence_3317() {
    for (schedule, first_root, expected_height) in [
        ("0:v2", false, 1),
        ("0:v1,2:v2", false, 2),
        ("0:v2", true, 2),
    ] {
        let db_path =
            checkpoint_cli_fixture_with_schedule(false, true, Some(schedule), first_root).await;
        let storage = Storage::open(&db_path, 2).expect("checkpoint control");
        assert_eq!(
            storage.load_checkpoint_at_or_before(2).unwrap().unwrap().0,
            2
        );
        drop(storage);
        let output = replay_cli_3317(&db_path);
        let stdout = String::from_utf8(output.stdout).unwrap();
        let stderr = String::from_utf8(output.stderr).unwrap();
        assert_eq!(
            output.status.code(),
            Some(1),
            "schedule={schedule} first_root={first_root}: {stdout}\n{stderr}"
        );
        assert!(
            stderr.contains(&format!("DIVERGED at height {expected_height}")),
            "{stderr}"
        );
        assert!(stderr.contains("mandatory"), "{stderr}");
        assert!(!stdout.contains("VERIFIED_BY_CHECKPOINT:"), "{stdout}");
        let _ = std::fs::remove_file(db_path);
    }
}

// --- r4.8 parallel range replay (`replay_verify --range-*`) -------------------

fn range_cli(args: &[&str], governance_hex: &str) -> (i32, String) {
    let output = std::process::Command::new(env!("CARGO_BIN_EXE_replay_verify"))
        .args(args)
        .env(GOVERNANCE_ENV, governance_hex)
        .env_remove("WRFCOIN_PROTOCOL_FEATURE_SCHEDULE_JSON")
        .output()
        .expect("execute replay_verify");
    let text = format!(
        "{}\n{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    (output.status.code().unwrap_or(-1), text)
}

/// GREEN then RED on the producer-built fixture chain: export an archive with
/// boundaries every 2 blocks (the node's own checkpoints at 4 and 8 included),
/// seed the missing checkpoints with one from-genesis run (which must also
/// match the node's checkpoints in FULL state, not just root), replay the four
/// ranges in parallel and require every seam equal. Then tamper one
/// checkpoint, outside the state root and inside it, and require the seam
/// check to fail each time — a check never seen failing is not evidence.
// The writing modes are Unix-only (they fail closed elsewhere).
#[cfg(unix)]
#[tokio::test]
async fn parallel_ranges_join_and_a_tampered_checkpoint_breaks_the_seam() {
    let fixture = build_fixture("range").await;
    assert_eq!(fixture.blocks, 8, "the fixture is 8 blocks with checkpoints at 4 and 8");
    let governance_hex = {
        let mut rng = StdRng::seed_from_u64(2_055_215);
        PublicKey::from_private_key(&PrivateKey::generate(&mut rng)).to_hex()
    };
    let archive = std::env::temp_dir().join(format!("wrfcoin-r48-range-{}", fastrand::u64(..)));
    let a = archive.to_str().expect("utf8 path");
    let db = fixture.db_path.to_str().expect("utf8 path");

    // Export opens the source DB read-only: a missing path is refused and
    // not created, and an existing DB is byte-for-byte unchanged afterwards.
    let missing = archive.with_extension("missing.redb");
    let (code, out) = range_cli(
        &["--range-export", missing.to_str().expect("utf8"), a, "2", "8"],
        &governance_hex,
    );
    assert_ne!(code, 0, "{out}");
    assert!(!missing.exists(), "export created the missing input DB");
    let db_before = std::fs::read(&fixture.db_path).expect("read fixture db");

    let (code, out) = range_cli(&["--range-export", db, a, "2", "8"], &governance_hex);
    assert_eq!(code, 0, "{out}");
    assert!(out.contains("node_checkpoints=[4, 8]"), "{out}");
    assert!(
        std::fs::read(&fixture.db_path).expect("read fixture db") == db_before,
        "export changed the input DB"
    );

    let (code, out) = range_cli(&["--range-seed", a], &governance_hex);
    assert_eq!(code, 0, "{out}");
    assert!(out.contains("SEED_WROTE h=2"), "{out}");
    assert!(out.contains("SEED_WROTE h=6"), "{out}");
    // The producer's own checkpoints equal a follower replay in full state.
    assert!(out.contains("SEED_CHECK h=4") && out.contains("SEED_CHECK h=8"), "{out}");
    assert!(!out.contains("match=false"), "{out}");

    let (code, out) = range_cli(&["--range-parallel", a, "4"], &governance_hex);
    assert_eq!(code, 0, "{out}");
    assert!(out.contains("SEAMS_OK: 0..=8 in 4 ranges, 8 blocks"), "{out}");
    assert_eq!(out.matches("SEAM h=").count(), 3, "{out}");
    assert!(!out.contains("DIFFERENT"), "{out}");

    // RED 1: a field OUTSIDE the state root. Every root check still agrees;
    // only the full-state digest can see it.
    let (code, out) = range_cli(&["--range-corrupt", a, "4", "nonroot"], &governance_hex);
    assert_eq!(code, 0, "{out}");
    let (code, out) = range_cli(&["--range-parallel", a, "4"], &governance_hex);
    assert_eq!(code, 1, "{out}");
    assert!(out.contains("SEAM_BROKEN"), "{out}");
    assert!(out.contains("SEAM h=4 file=same digest=DIFFERENT root=same"), "{out}");
    assert!(out.contains("same root, but the full-state digest differs"), "{out}");

    // RED 2: a field INSIDE the state root, stored root left unchanged.
    std::fs::rename(archive.join("cp-4.ckpt.orig"), archive.join("cp-4.ckpt")).expect("restore");
    let (code, out) = range_cli(&["--range-parallel", a, "4"], &governance_hex);
    assert_eq!(code, 0, "restored archive must pass again: {out}");
    let (code, out) = range_cli(&["--range-corrupt", a, "4", "root"], &governance_hex);
    assert_eq!(code, 0, "{out}");
    let (code, out) = range_cli(&["--range-parallel", a, "4"], &governance_hex);
    assert_eq!(code, 1, "{out}");
    assert!(out.contains("recomputed root"), "{out}");
    assert!(out.contains("SEAM_BROKEN"), "{out}");

    // RED 3: the boundary block in a restart window swapped for a different
    // block at the same height (same hash field). The state checkpoints are
    // all intact; only the window-vs-archive check can see it.
    std::fs::rename(archive.join("cp-4.ckpt.orig"), archive.join("cp-4.ckpt")).expect("restore");
    let (code, out) = range_cli(&["--range-parallel", a, "4"], &governance_hex);
    assert_eq!(code, 0, "restored archive must pass again: {out}");
    assert_eq!(out.matches("block=same").count(), 3, "{out}");
    let (code, out) = range_cli(&["--range-corrupt", a, "4", "window"], &governance_hex);
    assert_eq!(code, 0, "{out}");
    let (code, out) = range_cli(&["--range-parallel", a, "4"], &governance_hex);
    assert_eq!(code, 1, "{out}");
    assert!(out.contains("window-4: block 4 differs from the archived block"), "{out}");
    assert!(out.contains("SEAM_BROKEN"), "{out}");

    let _ = std::fs::remove_dir_all(&archive);
    let _ = std::fs::remove_file(&fixture.db_path);
}

/// `--range-node-checkpoints` on the producer-built fixture chain (node
/// checkpoints at 4 and 8): it lists what the DB holds without being told a
/// tip, writes only the multiples of EVERY, never changes or creates the DB,
/// and the files it writes are archive checkpoints the range replay accepts.
// The writing modes are Unix-only (they fail closed elsewhere).
#[cfg(unix)]
#[tokio::test]
async fn node_checkpoints_lists_held_heights_and_writes_usable_archive_checkpoints() {
    let fixture = build_fixture("nodecp").await;
    assert_eq!(fixture.blocks, 8, "the fixture is 8 blocks with checkpoints at 4 and 8");
    let governance_hex = {
        let mut rng = StdRng::seed_from_u64(2_055_215);
        PublicKey::from_private_key(&PrivateKey::generate(&mut rng)).to_hex()
    };
    let root = std::env::temp_dir().join(format!("wrfcoin-r48-nodecp-{}", fastrand::u64(..)));
    let archive = root.join("archive");
    let only8 = root.join("only8");
    let a = archive.to_str().expect("utf8 path");
    let db = fixture.db_path.to_str().expect("utf8 path");

    let missing = root.join("missing.redb");
    let (code, out) = range_cli(
        &["--range-node-checkpoints", missing.to_str().expect("utf8"), a, "4"],
        &governance_hex,
    );
    assert_ne!(code, 0, "{out}");
    assert!(!missing.exists(), "the mode created the missing input DB");

    // An archive whose node checkpoints are then removed, so the range
    // replay below can only pass on the files this mode writes.
    let (code, out) = range_cli(&["--range-export", db, a, "4", "8"], &governance_hex);
    assert_eq!(code, 0, "{out}");
    for h in [4, 8] {
        std::fs::remove_file(archive.join(format!("cp-{h}.ckpt"))).expect("remove exported cp");
    }
    let db_before = std::fs::read(&fixture.db_path).expect("read fixture db");

    let (code, out) = range_cli(&["--range-node-checkpoints", db, a, "4"], &governance_hex);
    assert_eq!(code, 0, "{out}");
    assert!(out.contains("NODE_CHECKPOINTS held=[8, 4] written=[8, 4] unreadable=[] every=4"), "{out}");

    let o8 = only8.to_str().expect("utf8 path");
    let (code, out) = range_cli(&["--range-node-checkpoints", db, o8, "8"], &governance_hex);
    assert_eq!(code, 0, "{out}");
    assert!(out.contains("NODE_CHECKPOINTS held=[8, 4] written=[8] unreadable=[] every=8"), "{out}");
    let mut names: Vec<String> = std::fs::read_dir(&only8)
        .expect("read only8")
        .map(|e| e.expect("entry").file_name().to_string_lossy().into_owned())
        .collect();
    names.sort();
    assert_eq!(names, vec!["cp-8.ckpt".to_string()]);

    assert!(
        std::fs::read(&fixture.db_path).expect("read fixture db") == db_before,
        "the mode changed the input DB"
    );

    let (code, out) = range_cli(&["--range-parallel", a, "2"], &governance_hex);
    assert_eq!(code, 0, "{out}");
    assert!(out.contains("SEAMS_OK: 0..=8 in 2 ranges, 8 blocks"), "{out}");

    let _ = std::fs::remove_dir_all(&root);
    let _ = std::fs::remove_file(&fixture.db_path);
}

/// Codex round 21 (#273), finding 1: an output directory that holds the input
/// DB under a name the writer produces (`cp-H.ckpt`, `block-1.bin`, ...) must be
/// refused before anything is written, and the input bytes must survive.
// The writing modes are Unix-only (they fail closed elsewhere).
#[cfg(unix)]
#[tokio::test]
async fn an_output_directory_holding_the_input_db_is_refused() {
    let fixture = build_fixture("alias").await;
    let governance_hex = {
        let mut rng = StdRng::seed_from_u64(2_055_215);
        PublicKey::from_private_key(&PrivateKey::generate(&mut rng)).to_hex()
    };
    let root = std::env::temp_dir().join(format!("wrfcoin-r48-alias-{}", fastrand::u64(..)));
    std::fs::create_dir_all(&root).expect("mkdir");
    let original = std::fs::read(&fixture.db_path).expect("read fixture db");

    // The DB named like the checkpoint the mode would write, in OUT itself.
    let db = root.join("cp-8.ckpt");
    std::fs::write(&db, &original).expect("place db");
    let (d, o) = (db.to_str().expect("utf8"), root.to_str().expect("utf8"));
    let (code, out) = range_cli(&["--range-node-checkpoints", d, o, "8"], &governance_hex);
    assert_ne!(code, 0, "{out}");
    assert!(out.contains("inside the output directory"), "{out}");
    assert!(std::fs::read(&db).expect("read db") == original, "the input DB was overwritten");

    // Same for export, through a differently spelled path to the same dir.
    let db = root.join("block-1.bin");
    std::fs::write(&db, &original).expect("place db");
    let dotted = root.join(".").join("sub").join("..");
    let (d, o) = (db.to_str().expect("utf8"), dotted.to_str().expect("utf8"));
    let (code, out) = range_cli(&["--range-export", d, o, "4", "8"], &governance_hex);
    assert_ne!(code, 0, "{out}");
    assert!(out.contains("inside the output directory"), "{out}");
    assert!(std::fs::read(&db).expect("read db") == original, "the input DB was overwritten");

    let _ = std::fs::remove_dir_all(&root);
    let _ = std::fs::remove_file(&fixture.db_path);
}

/// Codex round 21 (#273), finding 2: a damaged newest checkpoint must not end
/// the listing silently. The older readable one is still listed and written,
/// the damaged height is named, and the exit is non-zero.
// The writing modes are Unix-only (they fail closed elsewhere).
#[cfg(unix)]
#[tokio::test]
async fn an_unreadable_checkpoint_is_named_and_fails_the_run() {
    let fixture = build_fixture("unreadable").await;
    let governance_hex = {
        let mut rng = StdRng::seed_from_u64(2_055_215);
        PublicKey::from_private_key(&PrivateKey::generate(&mut rng)).to_hex()
    };
    {
        // Damage the stored checkpoint at height 8 directly in the table.
        use redb::ReadableTable;
        let table: redb::TableDefinition<u64, &[u8]> = redb::TableDefinition::new("checkpoints");
        let db = redb::Database::open(&fixture.db_path).expect("open fixture db");
        let txn = db.begin_write().expect("begin write");
        {
            let mut t = txn.open_table(table).expect("checkpoints table");
            assert!(t.get(8u64).expect("get 8").is_some(), "fixture has a checkpoint at 8");
            t.insert(8u64, b"not a checkpoint".as_slice()).expect("damage 8");
        }
        txn.commit().expect("commit");
    }
    let out_dir = std::env::temp_dir().join(format!("wrfcoin-r48-unread-{}", fastrand::u64(..)));
    let (d, o) = (fixture.db_path.to_str().expect("utf8"), out_dir.to_str().expect("utf8"));
    let (code, out) = range_cli(&["--range-node-checkpoints", d, o, "4"], &governance_hex);
    assert_ne!(code, 0, "{out}");
    assert!(out.contains("NODE_CHECKPOINT_UNREADABLE h=8"), "{out}");
    assert!(out.contains("NODE_CHECKPOINTS held=[4] written=[4] unreadable=[8]"), "{out}");
    assert!(out_dir.join("cp-4.ckpt").exists(), "the readable checkpoint was not written");
    assert!(!out_dir.join("cp-8.ckpt").exists(), "the damaged checkpoint was written");

    let _ = std::fs::remove_dir_all(&out_dir);
    let _ = std::fs::remove_file(&fixture.db_path);
}

/// Codex round 22 (#273): the input given as a SYMLINK inside OUT, named like a
/// file the writer produces, whose target is outside OUT. Resolving the target
/// alone would let the final rename replace the input's directory entry. It
/// must be refused, and both the symlink and its target must stay intact.
#[cfg(unix)]
#[tokio::test]
async fn an_input_symlink_inside_the_output_directory_is_refused() {
    let fixture = build_fixture("symlink").await;
    let governance_hex = {
        let mut rng = StdRng::seed_from_u64(2_055_215);
        PublicKey::from_private_key(&PrivateKey::generate(&mut rng)).to_hex()
    };
    let root = std::env::temp_dir().join(format!("wrfcoin-r48-symlink-{}", fastrand::u64(..)));
    let out_dir = root.join("out");
    std::fs::create_dir_all(&out_dir).expect("mkdir");
    let original = std::fs::read(&fixture.db_path).expect("read fixture db");

    for (name, mode) in [
        ("cp-8.ckpt", "--range-node-checkpoints"),
        ("block-1.bin", "--range-export"),
    ] {
        let link = out_dir.join(name);
        std::os::unix::fs::symlink(&fixture.db_path, &link).expect("symlink");
        let (l, o) = (link.to_str().expect("utf8"), out_dir.to_str().expect("utf8"));
        let args: Vec<&str> = if mode == "--range-export" {
            vec![mode, l, o, "4", "8"]
        } else {
            vec![mode, l, o, "8"]
        };
        let (code, out) = range_cli(&args, &governance_hex);
        assert_ne!(code, 0, "{mode}: {out}");
        assert!(out.contains("inside the output directory"), "{mode}: {out}");
        let meta = std::fs::symlink_metadata(&link).expect("link still there");
        assert!(meta.file_type().is_symlink(), "{mode}: the input symlink was replaced");
        assert_eq!(std::fs::read_link(&link).expect("read link"), fixture.db_path);
        assert!(
            std::fs::read(&fixture.db_path).expect("read db") == original,
            "{mode}: target changed"
        );
        std::fs::remove_file(&link).expect("unlink");
    }

    let _ = std::fs::remove_dir_all(&root);
    let _ = std::fs::remove_file(&fixture.db_path);
}

/// Codex round 23 (#273): every entry the input path RESOLVES THROUGH is
/// protected, not only the first and last. Two shapes, for both writers:
/// (a) a symlink chain alias (outside OUT) -> OUT/<generated name> (symlink)
///     -> the DB outside OUT;
/// (b) a symlinked parent directory: outside/dirlink -> OUT/<generated name>
///     (symlink) -> a directory outside OUT holding the DB, input
///     outside/dirlink/<db>.
/// Each run is refused, and every link and the DB bytes stay as they were.
#[cfg(unix)]
#[tokio::test]
async fn every_entry_in_the_input_resolution_chain_is_protected() {
    use std::os::unix::fs::symlink;
    let fixture = build_fixture("chain").await;
    let governance_hex = {
        let mut rng = StdRng::seed_from_u64(2_055_215);
        PublicKey::from_private_key(&PrivateKey::generate(&mut rng)).to_hex()
    };
    let root = std::env::temp_dir().join(format!("wrfcoin-r48-chain-{}", fastrand::u64(..)));
    let out_dir = root.join("out");
    let outside = root.join("outside");
    let real_dir = root.join("real");
    for d in [&out_dir, &outside, &real_dir] {
        std::fs::create_dir_all(d).expect("mkdir");
    }
    let real_db = real_dir.join("chain.redb");
    std::fs::copy(&fixture.db_path, &real_db).expect("copy db");
    let original = std::fs::read(&real_db).expect("read db");
    let o = out_dir.to_str().expect("utf8").to_string();

    for (name, mode) in [
        ("cp-8.ckpt", "--range-node-checkpoints"),
        ("block-1.bin", "--range-export"),
    ] {
        let hop = out_dir.join(name);
        for shape in ["chain", "parent"] {
            let input = if shape == "chain" {
                symlink(&real_db, &hop).expect("hop -> db");
                let alias = outside.join("alias.redb");
                symlink(&hop, &alias).expect("alias -> hop");
                alias
            } else {
                symlink(&real_dir, &hop).expect("hop -> dir");
                let dirlink = outside.join("dirlink");
                symlink(&hop, &dirlink).expect("dirlink -> hop");
                dirlink.join("chain.redb")
            };
            let i = input.to_str().expect("utf8");
            let args: Vec<&str> = if mode == "--range-export" {
                vec![mode, i, &o, "4", "8"]
            } else {
                vec![mode, i, &o, "8"]
            };
            let (code, out) = range_cli(&args, &governance_hex);
            assert_ne!(code, 0, "{mode} {shape}: {out}");
            assert!(out.contains("inside the output directory"), "{mode} {shape}: {out}");
            let meta = std::fs::symlink_metadata(&hop).expect("hop still there");
            assert!(meta.file_type().is_symlink(), "{mode} {shape}: OUT/{name} was replaced");
            assert!(
                std::fs::read(&input).expect("input still opens") == original,
                "{mode} {shape}: the input path no longer opens the DB"
            );
            std::fs::remove_file(&hop).expect("unlink hop");
            for l in ["alias.redb", "dirlink"] {
                let _ = std::fs::remove_file(outside.join(l));
            }
        }
    }

    let _ = std::fs::remove_dir_all(&root);
    let _ = std::fs::remove_file(&fixture.db_path);
}

/// Off Unix both writing modes refuse with the fixed error (review rounds 25
/// and 27 on #273) and create no output. Runs on non-Unix test hosts only.
#[cfg(not(unix))]
#[tokio::test]
async fn off_unix_the_writing_modes_refuse_and_write_nothing() {
    let fixture = build_fixture("nonunix").await;
    let db = fixture.db_path.to_str().expect("utf8 path");
    for mode in ["--range-export", "--range-node-checkpoints"] {
        let out_dir =
            std::env::temp_dir().join(format!("wrfcoin-r48-nonunix-{}", fastrand::u64(..)));
        let o = out_dir.to_str().expect("utf8 path");
        let args: Vec<&str> = if mode == "--range-export" {
            vec![mode, db, o, "4", "8"]
        } else {
            vec![mode, db, o, "8"]
        };
        let (code, out) = range_cli(&args, "00");
        assert_ne!(code, 0, "{mode}: {out}");
        assert!(out.contains("run on Unix only"), "{mode}: {out}");
        assert!(!out_dir.exists(), "{mode}: created the output directory");
    }
    let _ = std::fs::remove_file(&fixture.db_path);
}

/// `--range-export ... EVERY TO H,H`: extra boundaries off the EVERY grid.
/// A node checkpoint at an extra height is exported (the use: a shutdown or
/// collected producer checkpoint as a seam), a non-checkpoint extra height is
/// seeded, the uneven ranges still join, and bad heights are refused.
// The writing modes are Unix-only (they fail closed elsewhere).
#[cfg(unix)]
#[tokio::test]
async fn export_extra_boundaries_become_seams() {
    let fixture = build_fixture("extra").await;
    assert_eq!(fixture.blocks, 8, "the fixture is 8 blocks with checkpoints at 4 and 8");
    let governance_hex = {
        let mut rng = StdRng::seed_from_u64(2_055_215);
        PublicKey::from_private_key(&PrivateKey::generate(&mut rng)).to_hex()
    };
    let root = std::env::temp_dir().join(format!("wrfcoin-r48-extra-{}", fastrand::u64(..)));
    let db = fixture.db_path.to_str().expect("utf8 path");
    let boundaries = |dir: &std::path::Path| {
        std::fs::read_to_string(dir.join("boundaries.txt")).expect("read boundaries")
    };

    // EVERY=8 alone would be [0, 8]; extra 4 is the node's own checkpoint.
    let grid = root.join("grid");
    let g = grid.to_str().expect("utf8 path");
    let (code, out) = range_cli(&["--range-export", db, g, "8", "8", "4"], &governance_hex);
    assert_eq!(code, 0, "{out}");
    assert!(out.contains("node_checkpoints=[4, 8]"), "{out}");
    assert_eq!(boundaries(&grid), "0\n4\n8\n");

    for bad in ["9", "0", "4,x"] {
        let dir = root.join(format!("bad-{}", bad.replace(',', "_")));
        let d = dir.to_str().expect("utf8 path");
        let (code, out) = range_cli(&["--range-export", db, d, "4", "8", bad], &governance_hex);
        assert_ne!(code, 0, "extra {bad} accepted: {out}");
        assert!(!dir.join("boundaries.txt").exists(), "extra {bad} wrote an archive");
    }
    // A space-separated list must not silently drop the heights after the
    // first (review round 23 on #274): anything after the list is refused.
    let dir = root.join("bad-spaces");
    let d = dir.to_str().expect("utf8 path");
    let (code, out) = range_cli(&["--range-export", db, d, "4", "8", "3", "5"], &governance_hex);
    assert_ne!(code, 0, "a trailing argument was accepted: {out}");
    assert!(!dir.join("boundaries.txt").exists(), "a trailing argument wrote an archive");

    // Uneven ranges 0..=3, 3..=4, 4..=8 seed, check the node's checkpoints in
    // full state, and join.
    let uneven = root.join("uneven");
    let a = uneven.to_str().expect("utf8 path");
    let (code, out) = range_cli(&["--range-export", db, a, "4", "8", "3"], &governance_hex);
    assert_eq!(code, 0, "{out}");
    assert_eq!(boundaries(&uneven), "0\n3\n4\n8\n");
    let (code, out) = range_cli(&["--range-seed", a], &governance_hex);
    assert_eq!(code, 0, "{out}");
    assert!(out.contains("SEED_WROTE h=3"), "{out}");
    assert!(out.contains("SEED_CHECK h=4") && out.contains("SEED_CHECK h=8"), "{out}");
    assert!(!out.contains("match=false"), "{out}");
    let (code, out) = range_cli(&["--range-parallel", a, "3"], &governance_hex);
    assert_eq!(code, 0, "{out}");
    assert!(out.contains("SEAMS_OK: 0..=8 in 3 ranges, 8 blocks"), "{out}");

    let _ = std::fs::remove_dir_all(&root);
    let _ = std::fs::remove_file(&fixture.db_path);
}
