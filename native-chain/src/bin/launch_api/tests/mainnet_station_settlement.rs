//! Zero balances through signed registration, commit, reveal, votes and follower replay.
use wrfcoin_shared_protocol::{
    crypto::{
        chain_binding::*,
        signature::{PrivateKey, PublicKey},
    },
    governance::schedule_extension::*,
};

#[path = "../../../../../shared-protocol/tests/common/mainnet_fixture.rs"]
mod fixture;
use fixture::{genesis, test_public};
use wrfcoin_shared_protocol::blockchain::transaction::{
    CommitPayload, OracleAttestationPayload, RevealPayload, Transaction, TransactionInput,
    TransactionOutput, TransactionType,
};
use wrfcoin_shared_protocol::crypto::hash::hash_string;
use wrfcoin_shared_protocol::oracle::ceremony::GenesisOracleCeremony;

use std::{
    collections::BTreeMap,
    sync::atomic::{AtomicI64, Ordering},
};
use wrfcoin_shared_protocol::{
    blockchain::transaction::StationRegistrationPayload,
    common::types::Address,
    consensus::{
        proof_of_publishing::Clock,
        station_registrar::{PHONE_HARDWARE_MODEL, mobile_station_id},
    },
    station_registry::DataQualityTier,
};
#[path = "practice_forecast.rs"]
mod practice_forecast;
use practice_forecast::Work;

const CHAIN_ID: &str = "111";
const NETWORK_ID: &str = "mainnet";
fn key(n: u8) -> PrivateKey {
    PrivateKey::from_bytes(&[n; 32]).unwrap()
}
fn addr(n: u8) -> Address {
    Address::from_public_key(&PublicKey::from_private_key(&key(n)))
}

#[derive(Debug)]
struct ManualClock {
    seconds: AtomicI64,
}

impl Clock for ManualClock {
    fn now(&self) -> chrono::DateTime<chrono::Utc> {
        chrono::DateTime::from_timestamp(self.seconds.load(Ordering::SeqCst), 0)
            .expect("manual clock timestamp must be representable")
    }
}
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

#[cfg(test)]
mod observations {
    use super::*;
    /// Commit + reveal for one reading or forecast. `quality` < 0.5 puts it in the Low band,
    /// which the dynamic (BFT) override quorum governs; 1.0 passes the quality
    /// gate on its own, so only the static reward quorum decides its payment.
    pub(super) fn commit_and_reveal(
        timestamp: i64,
        quality: f64,
        station: &str,
        signer: u8,
        sender: Address,
        tag: &str,
        work: Work,
    ) -> (Transaction, Transaction, String) {
        let mut payload = serde_json::json!({
            "quality": quality,
            "volume": 1.0,
            "uniqueness": 1.0,
            "temperature_c": 21.5,
            "humidity_percent": 60.0,
            "pressure_hpa": 1014.0,
            "wind_speed_ms": 2.8,
            "precipitation_mm": 0.0,
            "dewpoint_c": 13.5
        });
        let kind = if work == Work::Reading {
            "contribution"
        } else {
            payload["accuracy"] = 1.into();
            payload["complexity"] = 1.into();
            payload["usefulness"] = 1.into();
            "forecast"
        };
        let nonce = format!("nonce-{tag}");
        let commit_id = Transaction::compute_commit_id(&payload, &nonce, station, timestamp, kind);

        let commit_key = key(signer);
        let mut commit_payload = CommitPayload {
            commit_id: commit_id.clone(),
            station_id: station.to_string(),
            timestamp,
            contribution_type: kind.to_string(),
            auth_pubkey: None,
            auth_signature: None,
        };
        commit_payload.sign_authorization(&commit_key);
        // Signed synthetic receipt so a zero-balance owner can reveal without
        // declaring a fee. This exercises admission, not a field deployment.
        let mut receipt = wrfcoin_shared_protocol::blockchain::transaction::ComputeReceipt {
            task_id: commit_id.clone(),
            worker_id: test_public(signer),
            work_hash: hash_string(tag).to_hex(),
            work_factor: 1_000,
            completed_at: timestamp,
            nonce: nonce.clone(),
            signature: None,
        };
        receipt.signature = Some(
            commit_key
                .sign(receipt.signing_message().as_bytes())
                .to_hex(),
        );
        let (manifest, verification_receipt) =
            work.evidence(timestamp, &commit_id, &receipt.work_hash);
        let reveal_payload = RevealPayload {
            commit_id: commit_id.clone(),
            station_id: station.to_string(),
            timestamp,
            contribution_type: kind.to_string(),
            data: payload,
            nonce,
            data_cid: None,
            data_hash: None,
            storage_provider: None,
            provenance: None,
            manifest,
            verification_receipt,
            compute_receipt: Some(receipt),
            quality_tier: None,
        };

        let (commit_type, reveal_type) = match work {
            Work::Reading => (TransactionType::ContributionCommit, TransactionType::ContributionReveal),
            _ => (TransactionType::ForecastCommit, TransactionType::ForecastReveal),
        };
        let mut commit = build_tx(commit_type, &format!("commit-{tag}"));
        commit.data = Some(serde_json::to_string(&commit_payload).expect("commit payload"));

        let mut reveal = build_tx(reveal_type, &format!("reveal-{tag}"));
        reveal.data = Some(serde_json::to_string(&reveal_payload).expect("reveal payload"));
        reveal.sender_address = sender;
        reveal.fee = 0;
        if work != Work::Reading {
            commit.sender_address = sender;
            commit.outputs[0].address = sender.to_hex();
            reveal.outputs[0].address = sender.to_hex();
        }
        commit.set_id();
        reveal.set_id();

        (commit, reveal, commit_id)
    }

    pub(super) fn attestation(
        commit_id: &str,
        oracle: &(PrivateKey, String),
        timestamp: i64,
        tag: &str,
    ) -> Transaction {
        let mut payload = OracleAttestationPayload {
            commit_id: commit_id.to_string(),
            oracle_id: oracle.1.clone(),
            approved: true,
            signature: None,
            confidence: Some(1.0),
            timestamp,
            nonce: Some(format!("nonce-{tag}")),
        };
        payload.signature = Some(
            oracle
                .0
                .sign(payload.signing_message().as_bytes())
                .to_string(),
        );
        let mut tx = build_tx(TransactionType::OracleAttestation, &format!("att-{tag}"));
        tx.data = Some(serde_json::to_string(&payload).expect("attestation payload"));
        tx.set_id();
        tx
    }
}

use observations::{attestation, commit_and_reveal};
/// Transactions carry a wall-clock `timestamp` that block assembly measures
/// against the block's own time (the submission window). This harness runs
/// the chain on the genesis block-time schedule, so stamp each transaction
/// with the time of the block it is meant for.
fn stamped(mut tx: Transaction, at: i64) -> Transaction {
    tx.timestamp = chrono::DateTime::from_timestamp(at, 0).expect("representable timestamp");
    tx.set_id();
    tx
}

fn registration_batch(
    governance: &PrivateKey,
    set: &[String],
    quorum: usize,
    epoch: u64,
    activated_at: i64,
    submitted_at: i64,
) -> Vec<Transaction> {
    let signing: BTreeMap<String, String> = set.iter().map(|id| (id.clone(), id.clone())).collect();
    GenesisOracleCeremony::new(
        CHAIN_ID,
        NETWORK_ID,
        set.to_vec(),
        quorum,
        signing,
        epoch,
        activated_at,
        submitted_at,
    )
    .expect("ceremony inputs must be valid")
    .build(governance)
}

#[tokio::test]
async fn station_earnings_drive_both_settlements() {
    const NAME: &str = "tests::mainnet_station_settlement::station_earnings_drive_both_settlements";
    if std::env::var_os("WRFCOIN_STATION_TEST_CHILD").is_none() {
        for fees in ["off", "on"] {
            let output = std::process::Command::new(std::env::current_exe().unwrap())
                .args(["--exact", NAME, "--nocapture"])
                .env("WRFCOIN_STATION_TEST_CHILD", fees)
                .env("WRFCOIN_CHAIN_ID", CHAIN_ID)
                .env("WRFCOIN_NETWORK_ID", NETWORK_ID)
                .output()
                .unwrap();
            let log = String::from_utf8_lossy(&output.stdout);
            assert!(
                output.status.success() && log.contains("1 passed"),
                "{}",
                String::from_utf8_lossy(&output.stderr)
            );
            println!("fees={fees}\n{log}");
        }
        return;
    }
    run_chain(None, std::env::var("WRFCOIN_STATION_TEST_CHILD").unwrap() == "on").await;
}

#[tokio::test]
async fn practice_forecast_issuance() {
    practice_forecast::compare().await;
}

#[cfg(test)]
async fn run_chain(practice: Option<Work>, fees: bool) {
    use std::sync::Arc;
    use tokio::sync::RwLock;
    use wrfcoin_shared_protocol::{
        blockchain::chain::Blockchain,
        config::settings::Config,
        consensus::{
            producer_set::ProducerMember,
            proof_of_publishing::{EmissionRole, ProofOfPublishing},
        },
        crypto::{
            signature::Signature,
            signer::{BlockSigner, SignerProvenance},
        },
        mempool::pool::Mempool,
        station_registry::ContributionProvenanceClass,
    };

    let mut b = genesis();
    if fees {
        b.metadata
            .get_mut(GENESIS_ACTIVATION_SCHEDULE_KEY)
            .unwrap()
            .push_str(",2:paymaster,2:transfer_fee_burn");
    }
    install_uncut_chain_protocol(
        resolve_uncut_chain_protocol_with_schedule(
            Some(SigningProtocolVersion::V2),
            &ChainIdentity::new("111", "mainnet"),
            Some(&b.metadata[GENESIS_ACTIVATION_SCHEDULE_KEY]),
        )
        .unwrap(),
    );
    let mut chain = Blockchain::default();
    let mut roster: Vec<_> = ["mango-mini", "n5-node-a", "producer-standby"]
        .into_iter()
        .enumerate()
        .map(|(i, id)| ProducerMember {
            producer_id: id.into(),
            payout_address: Address([i as u8 + 4; 20]).to_string(),
            public_key: hex::decode(test_public(i as u8 + 4))
                .unwrap()
                .try_into()
                .unwrap(),
        })
        .collect();
    let sponsor = Address::from_public_key(&PublicKey::from_hex(&test_public(7)).unwrap());
    roster[1].payout_address = sponsor.to_hex();

    chain
        .state
        .seed_genesis_producer_set(roster.clone())
        .unwrap();
    chain.state.recalculate_state_root();
    let mut follower = chain.clone();
    let blockchain = Arc::new(RwLock::new(chain));
    let pool = Arc::new(RwLock::new(Mempool::new(&Config::default())));
    let mut pop = ProofOfPublishing::new(1, 10, 600_000, 1000);

    pop.set_genesis_policy_metadata(b.metadata.into_iter().collect());
    #[derive(Debug)]
    struct TestSigner(SignerProvenance, u8);
    impl BlockSigner for TestSigner {
        fn sign(&self, bytes: &[u8]) -> anyhow::Result<Signature> {
            Ok(PrivateKey::from_bytes(&[self.1; 32])?.sign(bytes))
        }
        fn public_key(&self) -> PublicKey {
            PublicKey::from_hex(&test_public(self.1)).unwrap()
        }
        fn provenance(&self) -> &SignerProvenance {
            &self.0
        }
    }

    wrfcoin_shared_protocol::crypto::mainnet::pin_cut_governance(test_public(1)).unwrap();
    let clock = Arc::new(ManualClock {
        seconds: AtomicI64::new(0),
    });
    pop.set_clock(clock.clone());
    let mut verify = ProofOfPublishing::new(1, 10, 600_000, 1000);
    verify.set_clock(clock.clone());
    // Use the same manifest verifier as the launch adapter in execution builds.
    #[cfg(feature = "execution")]
    if practice.is_some() {
        use wrfcoin_execution_engine::verify::ExecutionEngineForecastVerifier;
        pop.set_forecast_verifier(Arc::new(ExecutionEngineForecastVerifier::new()));
        verify.set_forecast_verifier(Arc::new(ExecutionEngineForecastVerifier::new()));
    }
    let mut ids = vec![test_public(30), test_public(31), test_public(32)];
    ids.sort();
    pop.set_genesis_oracle_declaration(ids.join(","), "2".into());
    use wrfcoin_native_chain::storage::{DEFAULT_CHECKPOINT_INTERVAL, Storage};
    let directory = tempfile::tempdir().unwrap();
    let db = directory.path().join("station.redb");
    // Exercise a real checkpoint in the short CI run too.
    let long = practice.is_none() && std::env::var_os("WRFCOIN_LONG_STATION_TEST").is_some();
    let interval = if practice.is_some() {
        // Reload the reveal from the persisted WAL before the next checkpoint.
        21
    } else if long {
        DEFAULT_CHECKPOINT_INTERVAL
    } else {
        20
    };
    let mut storage = Storage::open(&db, interval).unwrap();
    let mut wal = follower.state.clone();
    let mut queue = vec![];
    let mut accounts = vec![Address([4; 20]), sponsor, Address([6; 20])];
    accounts.extend((12..=26).chain([30, 31, 32]).map(addr));
    let last_height = match practice {
        Some(_) => {
            accounts.push(addr(practice_forecast::AUTHOR));
            27 // include the next emission window
        }
        None if long => 360,
        None => 22,
    };
    for h in 1..=last_height {
        let now = 1800000000 + ((h - 1) * 14400) as i64;
        clock.seconds.store(now, Ordering::SeqCst);
        let i = (h % 3) as usize;
        pop.set_producer_signer(Arc::new(TestSigner(
            SignerProvenance::EnvKey {
                var_name: "fixture".into(),
            },
            4 + i as u8,
        )));
        let mut txs = std::mem::take(&mut queue);
        if h == 1 {
            txs = registration_batch(&key(1), &ids, 2, 1, now, now);
        }
        for owner in 12..=26 {
            let pk = PublicKey::from_private_key(&key(owner));
            let id = mobile_station_id(&pk.to_address(), 0).unwrap();
            if h == u64::from(owner) - 10 {
                let mut reg = StationRegistrationPayload::new(
                    id.clone(),
                    pk.to_address(),
                    0.,
                    0.,
                    PHONE_HARDWARE_MODEL,
                    DataQualityTier::Unverified,
                    ContributionProvenanceClass::Real,
                )
                .with_expected_nonce(0);
                reg.sign_ownership(&key(owner));
                reg.sign(&key(2));
                let mut t = build_tx(TransactionType::StationRegistration, &id);
                t.data = Some(serde_json::to_string(&reg).unwrap());
                txs.push(t);
            }
            if practice.is_none() && h >= 19 && h % 2 == 1 && (h % 4 == 3 || owner < 15) {
                let tag = format!("{h}-{owner}");
                let (c, r, cid) =
                    commit_and_reveal(now, 1., &id, owner, addr(owner), &tag, Work::Reading);
                txs.push(c);
                queue.push(r);
                for j in [30, 31, 32]
                    .into_iter()
                    .filter(|j| *j != 30 + (h % 3) as u8)
                {
                    queue.push(attestation(
                        &cid,
                        &(key(j), test_public(j)),
                        now + 14400,
                        &format!("{tag}-{j}"),
                    ));
                }
            }
        }
        if let Some(work) = practice {
            if h == 19 {
                work.enqueue(now, &mut txs, &mut queue);
            }
        }
        let keys = blockchain.read().await.state.signing_keys.clone();
        for t in txs {
            let ty = t.tx_type.clone();
            pool.write()
                .await
                .add_transaction_with_chain_commits(
                    stamped(t, now),
                    Some(&keys),
                    Some(h - 1),
                    &|id| wal.pending_commits.contains_key(id),
                )
                .unwrap_or_else(|e| panic!("h={h} {ty:?} {e}"));
        }
        let mut block = pop
            .create_next_block(blockchain.clone(), pool.clone(), &roster[i].payout_address)
            .await
            .unwrap_or_else(|e| panic!("h={h} {e:?}"));
        assert_eq!(block.height, h);
        assert_eq!(block.transactions[0].outputs[0].amount, 0);
        let state = &blockchain.read().await.state;
        let s = state.mainnet_supply().unwrap();
        let l = &state.emission_ledger;
        let bal = accounts
            .iter()
            .map(|a| state.get_account(a).map_or(0, |a| a.balance.0))
            .collect::<Vec<_>>();
        let station = l.spent(EmissionRole::Contribution);
        let ceiling = l.partition().slice(EmissionRole::Contribution);
        assert_eq!(s.in_existence, bal.iter().sum::<u128>());
        assert_eq!(s.burned, 0);
        if let Some(work) = practice {
            work.check_block(&pop, state, &block, &follower, &accounts);
        } else if h < 20 || h % 2 == 1 {
            assert_eq!(station, 0);
        } else if h % 4 == 0 {
            assert_eq!(station, ceiling);
        } else {
            assert!(station > 0 && station < ceiling);
        }
        for role in [EmissionRole::Producer, EmissionRole::Attester] {
            assert_eq!(
                l.spent(role),
                l.partition().slice(role) * station / ceiling,
                "height {h}"
            );
        }
        if h < 20 {
            assert_eq!(s.minted, 0);
        }
        if h == 20 && practice.is_none() {
            assert!(bal[3..18].iter().all(|b| *b > 0));
        }
        println!(
            "ROW {h} {} {} {} {} {} {} {} {} {} {:?}",
            block.transactions.len(),
            l.partition().emission(),
            l.spent(EmissionRole::Contribution),
            l.spent(EmissionRole::Producer),
            l.spent(EmissionRole::Attester),
            s.minted,
            s.burned,
            s.in_existence,
            state.outstanding_node_reserves(),
            bal
        );
        if h == 17 || h == 18 {
            assert_eq!(
                block.metadata["useful_work_liveness_fallback"],
                "empty_liveness"
            );
        }
        assert!(state.attester_settlement_due.is_empty());
        let steps = crate::transition_extractor::extract_transitions(
            &wal,
            &block,
            h,
            block.timestamp.timestamp(),
        );
        let checkpoint = storage.checkpoint_state_bytes(h, state).unwrap();
        let due = storage.needs_checkpoint(h);
        assert_eq!(checkpoint.is_some(), due, "checkpoint at {h}");
        storage
            .persist_block(block.clone(), steps.clone(), checkpoint)
            .await
            .unwrap();
        if h == 20 || due {
            drop(storage);
            storage = Storage::open(&db, interval).unwrap();
        }
        // A successful checkpoint can prune WAL rows through this height.
        // Still verify the extracted batch against its parent before resuming
        // from the persisted checkpoint.
        let replay = if due {
            steps
        } else {
            storage
                .load_wal_transitions_range(h, h)
                .unwrap()
                .into_iter()
                .map(|(_, t)| t)
                .collect()
        };
        wal.apply_transitions_batch_at_height(h, replay).unwrap();
        wal.apply_block_finalization_checked(&block)
            .unwrap_or_else(|e| panic!("WAL height {h}: {e}"));
        assert_eq!(wal.state_root, state.state_root);
        if due {
            wal = storage
                .load_checkpoint_at(h)
                .unwrap()
                .expect("durable checkpoint");
            wal.recalculate_state_root();
        }
        assert_eq!(wal.state_root, state.state_root);
        assert_eq!(wal.mainnet_supply(), state.mainnet_supply());
        if practice.is_some() && h >= 19 {
            assert!(verify.producer_metadata_mismatches(&follower.state, &block).is_empty());
        }
        verify.set_verification_parent(&follower.state);
        verify.set_oracle_signing_keys(follower.state.signing_keys.clone());
        let recent = follower
            .blocks()
            .values()
            .rev()
            .take(11)
            .map(|b| b.timestamp.timestamp())
            .collect::<Vec<_>>();
        assert!(
            verify
                .verify_block_chained(
                    &block,
                    &follower.tip,
                    follower.state.oracle_registry().oracle_set(),
                    follower.state.oracle_quorum,
                    &recent
                )
                .await
                .unwrap()
        );
        verify
            .replay_received_block_for_test_support(&mut follower, &mut block)
            .unwrap();
        if h == 1 {
            install_schedule_extension_authority_from_block1(
                &block.calculate_hash().to_hex(),
                Some(&block),
            )
            .unwrap();
        }
        assert_eq!(state.state_root, follower.state.state_root);
        if practice.is_some() && h >= 19 {
            practice_forecast::check_replay(state, &follower.state, &wal, &accounts);
        }
    }
}
