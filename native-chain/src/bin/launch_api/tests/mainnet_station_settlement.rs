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
#[path = "weather_gap.rs"]
mod weather_gap;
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
        reveal_height: u64,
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
        let continuous = std::env::var_os("WRFCOIN_READING_CADENCE_CHILD").is_some();
        if continuous {
            let example: Vec<serde_json::Value> = serde_json::from_str(include_str!(
                "../../../../../shared-protocol/tests/common/observation-wire.json"
            )).unwrap();
            let channel = match signer {
                40 => 0,
                43 => 1,
                14 => 2,
                _ => panic!("unrecognized synthetic contributor"),
            };
            payload = example[channel]["reveal"]["data"].clone();
            if channel != 2 {
                payload["recorded_at"] = serde_json::json!(
                    chrono::DateTime::from_timestamp(timestamp, 0).unwrap()
                        .to_rfc3339_opts(chrono::SecondsFormat::Millis, true)
                );
            }
            // Each channel reports every three blocks. Advance by 3 Pa
            // over that interval, with no discontinuity at height 17.
            let pa = 100_000 + reveal_height;
            payload["pressure_hpa"] = serde_json::json!(pa as f64 / 100.0);
        }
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
        if work == Work::Reading && std::env::var_os("WRFCOIN_UNBOUND_PROFILE_CHILD").is_none() {
            use wrfcoin_shared_protocol::weather::pressure_profile as profile;
            receipt.task_id = profile::TASK.into();
            receipt.nonce = commit_id.clone();
            receipt.work_factor = profile::required_factor(reveal_height);
            receipt.work_hash = profile::profile_hash(
                &commit_id, profile::pressure_pa(&payload).unwrap(), receipt.work_factor,
            ).unwrap();
        }
        if continuous {
            receipt.worker_id = test_public(54);
            receipt.signature = Some(key(54).sign(receipt.signing_message().as_bytes()).to_hex());
        } else {
            receipt.signature = Some(commit_key.sign(receipt.signing_message().as_bytes()).to_hex());
        }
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

fn approve_relay(id: &str, owner: u8, relay: u8) -> Transaction {
    use wrfcoin_shared_protocol::blockchain::{
        station_owner::StationSubmitterKeyPayload,
        transaction::SubmitterClass,
    };
    let mut payload = StationSubmitterKeyPayload::new(
        id, addr(owner).to_hex(), test_public(owner), Some((test_public(relay), SubmitterClass::Relay)), 1, 100,
    );
    payload.sign_with_domain(CHAIN_ID, NETWORK_ID, &key(owner));
    let mut tx = build_tx(TransactionType::StationRegistration, "approve-relay");
    tx.data = Some(serde_json::to_string(&payload).unwrap());
    tx.set_id();
    tx
}

fn spend_earned(owner: u8, receiver: u8) -> Transaction {
    use wrfcoin_shared_protocol::blockchain::transaction::TransparentTransferPayload;
    let mut payload = TransparentTransferPayload {
        from: addr(owner).to_hex(), to: addr(receiver).to_hex(), amount: 1_000, transparent_opt_out: true,
        opt_out_audit_tag: None, auth_pubkey: None, auth_signature: None,
        authority: None, authority_signature: None, passkey_auth: None, session_key_auth: None,
        sponsorship: None,
    };
    payload.sign_authorization(&key(owner), 0);
    let mut tx = build_tx(TransactionType::Transfer, &format!("earned-spend-{owner}"));
    tx.sender_address = addr(owner);
    tx.outputs[0].address = addr(owner).to_hex();
    tx.outputs[0].amount = 0;
    tx.fee = 5_000;
    tx.data = Some(serde_json::to_string(&payload).unwrap());
    tx.set_id();
    tx
}

/// A physical station enters through the governance route. The collector
/// supplies a separate sender label. Use a process-local disposable chain.
#[tokio::test]
async fn mainnet_physical_station_owner_replay() {
    if std::env::var_os("WRFCOIN_PHYSICAL_OWNER_CHILD").is_none() {
        // Even an obsolete local Testnet override cannot lower the 111 requirement.
        for floor in ["0", "1000"] {
            let output = std::process::Command::new(std::env::current_exe().unwrap())
                .args(["--exact", "tests::mainnet_station_settlement::mainnet_physical_station_owner_replay", "--nocapture"])
                .env("WRFCOIN_PHYSICAL_OWNER_CHILD", floor)
                .env("WRFCOIN_MIN_WORK_FACTOR", floor)
                .env("WRFCOIN_CHAIN_ID", CHAIN_ID)
                .env("WRFCOIN_NETWORK_ID", NETWORK_ID)
                .output().unwrap();
            let log = String::from_utf8_lossy(&output.stdout);
            assert!(output.status.success() && log.contains("1 passed"),
                "floor {floor}: {}", String::from_utf8_lossy(&output.stderr));
            println!("floor={floor}\n{log}");
        }
        return;
    }
    run_chain(None, true).await;
}

/// Cross-runtime transport fixture: two distinct physical providers and a
/// canonical phone submission use the same dedicated worker. Synthetic only.
#[tokio::test]
async fn mainnet_three_wire_observations() {
    if std::env::var_os("WRFCOIN_OBSERVATION_WIRE_CHILD").is_none() {
        let output = std::process::Command::new(std::env::current_exe().unwrap())
            .args(["--exact", "tests::mainnet_station_settlement::mainnet_three_wire_observations", "--nocapture"])
            .env("WRFCOIN_PHYSICAL_OWNER_CHILD", "1000")
            .env("WRFCOIN_OBSERVATION_WIRE_CHILD", "1")
            .env_remove("WRFCOIN_LONG_PHYSICAL_TEST")
            .env("WRFCOIN_MIN_WORK_FACTOR", "1000")
            .env("WRFCOIN_CHAIN_ID", CHAIN_ID)
            .env("WRFCOIN_NETWORK_ID", NETWORK_ID)
            .output().unwrap();
        assert!(output.status.success() && String::from_utf8_lossy(&output.stdout).contains("1 passed"),
            "{}", String::from_utf8_lossy(&output.stderr));
        return;
    }
    run_chain(None, true).await;
}

/// Use a 77-second heartbeat and rotate through three eligible reporters
/// on a fresh mock roster. Start each after registration and authorization.
#[tokio::test]
async fn mainnet_one_hundred_blocks_at_operational_cadence() {
    if std::env::var_os("WRFCOIN_READING_CADENCE_CHILD").is_none() {
        let output = std::process::Command::new(std::env::current_exe().unwrap())
            .args(["--exact", "tests::mainnet_station_settlement::mainnet_one_hundred_blocks_at_operational_cadence", "--nocapture"])
            .env("WRFCOIN_PHYSICAL_OWNER_CHILD", "1000")
            .env("WRFCOIN_OBSERVATION_WIRE_CHILD", "1")
            .env("WRFCOIN_READING_CADENCE_CHILD", "1")
            .env_remove("WRFCOIN_LONG_PHYSICAL_TEST")
            .env("WRFCOIN_MIN_WORK_FACTOR", "1000")
            .env("WRFCOIN_CHAIN_ID", CHAIN_ID)
            .env("WRFCOIN_NETWORK_ID", NETWORK_ID)
            .output().unwrap();
        assert!(output.status.success() && String::from_utf8_lossy(&output.stdout).contains("1 passed"),
            "{}", String::from_utf8_lossy(&output.stderr));
        return;
    }
    run_chain(None, true).await;
}

fn wire_pair(index: usize, station: &str, now: i64, owner: u8) -> (Transaction,Transaction,String) {
    let examples: Vec<serde_json::Value> = serde_json::from_str(include_str!(
        "../../../../../shared-protocol/tests/common/observation-wire.json"
    )).unwrap();
    let sample = &examples[index];
    let commit: CommitPayload = serde_json::from_value(sample["commit"].clone()).unwrap();
    let reveal: RevealPayload = serde_json::from_value(sample["reveal"].clone()).unwrap();
    assert_eq!(sample["lane"], ["ambient","ecowitt","phone"][index]);
    assert_eq!(commit.timestamp,now);
    assert_eq!(commit.station_id,station);
    assert_eq!(commit.commit_id,reveal.commit_id);
    assert_eq!(commit.auth_pubkey,Some(test_public([40,43,14][index])));
    assert_ne!(commit.auth_pubkey,Some(reveal.compute_receipt.as_ref().unwrap().worker_id.clone()));
    assert!(reveal.data.get("quality").is_none());
    assert!(wrfcoin_shared_protocol::weather::pressure_profile::valid(&reveal,20));
    let mut tx=build_tx(TransactionType::ContributionCommit,&format!("wire-commit-{index}"));
    tx.data=Some(serde_json::to_string(&commit).unwrap());
    tx.sender_address=addr(owner);
    tx.set_id();
    assert!(tx.verify_commit_authorization_at_height(19));
    let mut opening=build_tx(TransactionType::ContributionReveal,&format!("wire-reveal-{index}"));
    opening.data=Some(serde_json::to_string(&reveal).unwrap());
    opening.fee=0;
    opening.sender_address=addr(owner);
    opening.set_id();
    (tx,opening,commit.commit_id)
}

/// A positive declared work factor and a valid signature alone cannot
/// substitute for a reproducible result tied to this observation.
#[tokio::test]
async fn mainnet_rejects_unbound_pressure_work() {
    if std::env::var_os("WRFCOIN_UNBOUND_PROFILE_CHILD").is_none() {
        let output = std::process::Command::new(std::env::current_exe().unwrap())
            .args(["--exact", "tests::mainnet_station_settlement::mainnet_rejects_unbound_pressure_work", "--nocapture"])
            .env("WRFCOIN_UNBOUND_PROFILE_CHILD", "1")
            .env("WRFCOIN_MIN_WORK_FACTOR", "1000")
            .env("WRFCOIN_CHAIN_ID", CHAIN_ID)
            .env("WRFCOIN_NETWORK_ID", NETWORK_ID)
            .output().unwrap();
        assert!(output.status.success() && String::from_utf8_lossy(&output.stdout).contains("1 passed"),
            "{}", String::from_utf8_lossy(&output.stderr));
        return;
    }
    run_chain(None, true).await;
}

#[tokio::test]
async fn practice_forecast_issuance() {
    practice_forecast::compare().await;
}

/// An unpayable forecast must stay unpayable after a cold checkpoint + WAL restart.
#[tokio::test]
async fn forecast_receipt_cold_replay() {
    const CHILD: &str = "WRFCOIN_RECEIPT_REPLAY_CHILD";
    if std::env::var_os(CHILD).is_some() {
        run_chain(Some(Work::Receipt), false).await;
        return;
    }
    let result = std::process::Command::new(std::env::current_exe().unwrap())
        .args(["--exact", "tests::mainnet_station_settlement::forecast_receipt_cold_replay", "--nocapture"])
        .env(CHILD, "1")
        .env("WRFCOIN_CHAIN_ID", CHAIN_ID)
        .env("WRFCOIN_NETWORK_ID", NETWORK_ID)
        .output().unwrap();
    assert!(result.status.success() && String::from_utf8_lossy(&result.stdout).contains("COLD_RECEIPT_OK"),
        "{}", String::from_utf8_lossy(&result.stderr));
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

    let physical = std::env::var_os("WRFCOIN_PHYSICAL_OWNER_CHILD").is_some();
    let continuous = std::env::var_os("WRFCOIN_READING_CADENCE_CHILD").is_some();
    let weather_gap = continuous && std::env::var_os("WRFCOIN_TEST_WEATHER_GAP").is_some();
    let wire = physical && std::env::var_os("WRFCOIN_OBSERVATION_WIRE_CHILD").is_some();
    let extended = physical && std::env::var_os("WRFCOIN_LONG_PHYSICAL_TEST").is_some();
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
    let long = !physical && practice.is_none() && std::env::var_os("WRFCOIN_LONG_STATION_TEST").is_some();
    let interval = if wire {
        // A fresh verifier must recover block one's policy before the
        // collector commitments and before their mixed-type reveals.
        10
    } else if practice == Some(Work::Receipt) && std::env::var_os("WRFCOIN_RECEIPT_REPLAY_CHILD").is_some() {
        // Place both the commit and the reveal after the last checkpoint.
        18
    } else if practice.is_some() {
        // Reload the reveal from the persisted WAL before the next checkpoint.
        21
    } else if long {
        DEFAULT_CHECKPOINT_INTERVAL
    } else {
        20
    };
    let mut storage = Storage::open(&db, interval).unwrap();
    let mut votes = weather_gap.then(|| {
        let signers = (4..=6).map(|id| {
            Arc::new(TestSigner(SignerProvenance::EnvKey { var_name: "fixture".into() }, id))
                as Arc<dyn BlockSigner>
        }).collect();
        weather_gap::Trial::new(signers, directory.path())
    });
    let mut wal = follower.state.clone();
    let mut reopened: Option<(Blockchain,ProofOfPublishing)> = None;
    let mut queue = vec![];
    let mut accounts = vec![Address([4; 20]), sponsor, Address([6; 20])];
    accounts.extend((12..=26).chain([30, 31, 32]).map(addr));
    if physical {
        accounts.push(addr(42));
        if wire { accounts.extend([addr(44), addr(45)]); }
    }
    let last_height = match practice {
        Some(_) => {
            accounts.push(addr(practice_forecast::AUTHOR));
            27 // include the next emission window
        }
        None if continuous => 100,
        None if extended => 3_002,
        None if long => 360,
        None => 22,
    };
    let cadence = if continuous { 77 } else { 14_400 };
    let mut paid = std::collections::BTreeSet::new();
    let mut outage_opening = None;
    for h in 1..=last_height {
        let now = 1800000000 + (h as i64 - 1) * cadence;
        clock.seconds.store(now, Ordering::SeqCst);
        let i = (h % 3) as usize;
        pop.set_producer_signer(Arc::new(TestSigner(
            SignerProvenance::EnvKey {
                var_name: "fixture".into(),
            },
            4 + i as u8,
        )));
        let mut txs = std::mem::take(&mut queue);
        if weather_gap {
            if let Some((sender, receiver)) = weather_gap::spend(h) {
                txs.push(spend_earned(sender, receiver));
            }
        }
        if h == 1 {
            txs = registration_batch(&key(1), &ids, 2, 1, now, now);
        }
        for owner in 12..=26 {
            let pk = PublicKey::from_private_key(&key(owner));
            let hosted = physical && (owner == 12 || (wire && owner == 13));
            let relay = if owner == 13 { 43 } else { 40 };
            let id = if hosted { format!("pws-{:016x}", owner + 30) }
                else { mobile_station_id(&pk.to_address(), 0).unwrap() };
            if h == u64::from(owner) - 10 {
                let mut reg = StationRegistrationPayload::new(
                    id.clone(),
                    pk.to_address(),
                    0.,
                    0.,
                    if hosted { "personal-weather-station" } else { PHONE_HARDWARE_MODEL },
                    DataQualityTier::Unverified,
                    ContributionProvenanceClass::Real,
                )
                .with_expected_nonce(0);
                reg.sign_ownership(&key(owner));
                reg.sign(&key(if hosted { 1 } else { 2 }));
                let mut t = build_tx(TransactionType::StationRegistration, &id);
                t.data = Some(serde_json::to_string(&reg).unwrap());
                if hosted {
                    assert!(t.station_registration_step(h).is_some(), "valid physical enrollment");
                    let mut other = t.clone();
                    reg.sign_ownership(&key(40));
                    reg.sign(&key(1));
                    other.data = Some(serde_json::to_string(&reg).unwrap());
                    other.set_id();
                    assert!(other.station_registration_step(h).is_none(), "unbound owner at h{h}");
                }
                txs.push(t);
            }
            if hosted && h == u64::from(owner) - 9 {
                txs.push(approve_relay(&id,owner,relay));
            }
            if !continuous && h == 21 && (hosted || (wire && owner == 14)) {
                txs.push(spend_earned(owner,if owner==12 {42} else {owner+31}));
            }
            let due = if continuous {
                (4..100).contains(&h)
                    && !(weather_gap && (20..50).contains(&h))
                    && owner == 12 + ((h - 4) % 3) as u8
            } else if extended && h > 22 {
                hosted && matches!(h, 2_000 | 2_002 | 2_998 | 3_000)
            } else {
                h >= 19 && h % 2 == 1 && (h % 4 == 3 || owner < 15)
            };
            if practice.is_none() && due {
                let tag = format!("{h}-{owner}");
                let (c, mut r, cid) = if !continuous && wire && h==19 && owner<=14 {
                    wire_pair(usize::from(owner-12), &id, now, owner)
                } else {
                    commit_and_reveal(now, 1., &id, if hosted { relay } else { owner }, addr(owner), &tag, Work::Reading, h + 1)
                };
                if hosted {
                    r.sender_address = addr(relay);
                    r.outputs[0].address = addr(41).to_hex();
                    r.set_id();
                    assert!(wrfcoin_shared_protocol::weather::pressure_profile::valid(
                        &r.parse_reveal_payload().unwrap(), h + 1,
                    ));
                }
                txs.push(c);
                queue.push(r);
                for j in [30, 31, 32]
                    .into_iter()
                    .filter(|j| *j != 30 + (h % 3) as u8)
                {
                    queue.push(attestation(
                        &cid,
                        &(key(j), test_public(j)),
                        now + cadence,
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
            // Chain before pool, as the node's own routes do: station traffic
            // is admitted against the parent it will be built on.
            let parent = blockchain.read().await;
            let mut pool = pool.write().await;
            let admitted = if ty
                == wrfcoin_native_chain::blockchain::transaction::TransactionType::StationRegistration
            {
                pool.add_owner_transaction(stamped(t, now), &parent)
            } else {
                pool.add_transaction_with_chain_commits(
                    stamped(t, now),
                    Some(&keys),
                    Some(h - 1),
                    &|id| wal.pending_commits.contains_key(id),
                )
            };
            admitted.unwrap_or_else(|e| panic!("h={h} {ty:?} {e}"));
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
        if std::env::var_os("WRFCOIN_UNBOUND_PROFILE_CHILD").is_some() && h == 20 {
            assert_eq!(station, 0, "unbound signed work paid a station");
            assert!(!block.transactions.iter().any(|tx| tx.tx_type == TransactionType::ContributionReveal));
            assert_eq!(s.in_existence, 0);
            return;
        }
        if physical && h >= 3 {
            let relay = state.station_submitter(&format!("pws-{:016x}", 42)).unwrap();
            assert_eq!(relay.pubkey, test_public(40));
        }
        if physical && !continuous && h == 20 {
            let mut seen = 0;
            for reveal in block.transactions.iter().filter_map(Transaction::parse_reveal_payload) {
                let actual = crate::routes::transactions::receipt_in_block(&block, &reveal.commit_id);
                assert!(actual.is_some());
                assert_eq!(actual, reveal.compute_receipt);
                seen += 1;
            }
            assert_eq!(seen, 15);
            if wire {
                let examples: Vec<serde_json::Value> = serde_json::from_str(include_str!(
                    "../../../../../shared-protocol/tests/common/observation-wire.json"
                )).unwrap();
                ProofOfPublishing::verify_launch_state_invariants(&follower, &block)
                    .expect("wire observations with quorum must replay");
                for (item,owner) in examples.iter().zip([12,13,14]) {
                    let cid=item["commit"]["commit_id"].as_str().unwrap();
                    let mut without_votes = block.clone();
                    let count = without_votes.transactions.len();
                    without_votes.transactions.retain(|tx| {
                        !tx.parse_oracle_attestation_payload().is_some_and(|a| a.commit_id == cid)
                    });
                    assert_eq!(without_votes.transactions.len() + 2, count);
                    let error = ProofOfPublishing::verify_launch_state_invariants(&follower, &without_votes)
                        .expect_err("no native payment when its votes are absent");
                    assert!(error.to_string().contains("SP_CONS_INV_REAL_REVEAL_NO_QUORUM"));
                    let earned=state.contribution_reward_records.get(cid).expect("wire credit");
                    assert!(state.finalized_contribution_rewards.contains(cid),"unfinalized wire {owner}");
                    assert_eq!(earned.address,addr(owner));
                    assert!(earned.amount.0>=6000,"no spendable wire payment for {owner}");
                    println!("SYNTHETIC_WIRE_CREDIT {} {}", item["lane"], earned.amount.0);
                    assert_eq!(state.get_account(&addr(owner)).unwrap().spendable_balance.0, earned.amount.0);
                }
            }
            assert!(crate::routes::transactions::receipt_in_block(&block, "unrelated").is_none());
        }
        if physical && h >= 20 {
            assert!(bal[3] > 0, "registered physical owner must earn");
            for other in [addr(40), addr(41)] {
                assert_eq!(state.get_account(&other).map_or(0, |a| a.balance.0), 0);
            }
        }
        assert_eq!(s.in_existence, bal.iter().sum::<u128>());
        if physical && !continuous && h >= 21 {
            assert_eq!(s.burned, if wire {15_000} else {5_000});
            if wire {
                for (owner, receiver) in [(13,44),(14,45)] {
                    let balance = |state: &wrfcoin_shared_protocol::blockchain::state::State, n|
                        state.get_account(&addr(n)).map_or(0, |a| a.spendable_balance.0);
                    assert_eq!(balance(state, receiver), 1000);
                    if h==21 {
                        assert_eq!(balance(state, owner)+6000,balance(&follower.state,owner));
                    }
                }
                assert_eq!(state.get_account(&addr(43)).map_or(0, |a| a.balance.0),0);
            }
            assert_eq!(state.get_account(&addr(42)).unwrap().spendable_balance.0, 1_000);
            if h == 21 {
                let opening = follower.state.get_account(&addr(12)).unwrap().spendable_balance.0;
                assert_eq!(state.get_account(&addr(12)).unwrap().spendable_balance.0 + 6_000, opening);
            }
        } else if weather_gap {
            let spends = [21, 31, 41].into_iter().filter(|&n| n<=h).count() as u128;
            assert_eq!(s.burned, 5_000 * spends);
            if let Some((sender, receiver)) = weather_gap::spend(h) {
                let opening = follower.state.get_account(&addr(sender)).unwrap().spendable_balance.0;
                assert_eq!(state.get_account(&addr(sender)).unwrap().spendable_balance.0 + 6_000, opening);
                assert_eq!(state.get_account(&addr(receiver)).unwrap().spendable_balance.0, 1_000);
            }
            if h==20 { outage_opening = Some(s.minted); }
        } else {
            assert_eq!(s.burned, 0);
        }
        if continuous {
            if h<5 {
                assert_eq!(s.minted,0);
            } else if weather_gap && (21..=50).contains(&h) {
                assert_eq!(s.minted, outage_opening.unwrap());
                assert_eq!(station,0);
                assert!(block.transactions.iter().all(|t| t.parse_reveal_payload().is_none()));
            } else {
                let openings: Vec<_> = block.transactions.iter()
                    .filter_map(Transaction::parse_reveal_payload).collect();
                assert_eq!(openings.len(),1,"height {h}");
                let commit_id = &openings[0].commit_id;
                let owner = addr(12 + ((h - 5) % 3) as u8);
                let record = state.contribution_reward_records.get(commit_id).expect("credit for current reading");
                assert!(state.finalized_contribution_rewards.contains(commit_id), "quorum missing at {h}");
                assert_eq!(record.address,owner);
                assert!(record.amount.0 > 0, "zero credit at {h}");
                assert_eq!(station,record.amount.0);
                let before = follower.state.get_account(&owner).map_or(0,|a|a.earned_balance_total.0);
                let after = state.get_account(&owner).unwrap().earned_balance_total.0;
                assert_eq!(after - before,record.amount.0);
                assert!(paid.insert(commit_id.clone()));
            }
        } else if let Some(work) = practice {
            work.check_block(&pop, state, &block, &follower, &accounts);
        } else if extended && h > 22 {
            let paid = matches!(h, 2_001 | 2_003 | 2_999 | 3_001);
            assert_eq!(station > 0, paid, "physical observation at {h}");
            if paid {
                let before = follower.state.get_account(&addr(12)).unwrap().spendable_balance.0;
                assert_eq!(state.get_account(&addr(12)).unwrap().spendable_balance.0, before + station);
            }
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
        if !continuous && h < 20 {
            assert_eq!(s.minted, 0);
        }
        if !continuous && h == 20 && practice.is_none() {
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
        if !continuous && (h == 17 || h == 18) {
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
        assert!(wal.station_scaled_settlement() && state.station_scaled_settlement());
        assert_eq!(wal.genesis_emission_chain_id(), Some("111"));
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
        if wire && h > 10 {
            let (restored, fresh) = reopened.as_mut().expect("checkpoint ten was reopened");
            assert_eq!(restored.tip, follower.tip);
            assert_eq!(restored.state.state_root, follower.state.state_root);
            assert!(restored.state.station_scaled_settlement());
            fresh.sync_engine_from_state(&restored.state).unwrap();
            fresh.set_verification_parent(&restored.state);
            assert!(fresh.producer_metadata_mismatches(&restored.state, &block).is_empty(),
                    "restored metadata at {h}");
            assert!(fresh.verify_block_chained(
                &block, &restored.tip, restored.state.oracle_registry().oracle_set(),
                restored.state.oracle_quorum, &recent,
            ).await.unwrap(), "restored full verification at {h}");
            let mut copy = block.clone();
            fresh.replay_received_block_for_test_support(restored, &mut copy).unwrap();
            assert_eq!(state.state_root, restored.state.state_root);
            assert_eq!(copy.calculate_hash(), block.calculate_hash());
            assert_eq!(state.mainnet_supply(), restored.state.mainnet_supply());
        }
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
        assert!(follower.state.station_scaled_settlement());
        if wire && h == 10 {
            assert!(due);
            let mut restored = follower.clone();
            restored.state = storage.load_checkpoint_at(10).unwrap().expect("checkpoint bytes");
            restored.state.recalculate_state_root();
            assert_eq!(restored.state.state_root, follower.state.state_root);
            let mut fresh = ProofOfPublishing::new(1, 10, 600_000, 1000);
            fresh.set_clock(clock.clone());
            reopened = Some((restored,fresh));
        }
        if physical && h == 1 {
            let mut lost = wal.clone();
            lost.genesis_emission_config = None;
            assert!(lost.begin_node_service_block(2, *block.calculate_hash().as_bytes()).is_err());
            lost.genesis_emission_config = wal.genesis_emission_config.clone();
            lost.genesis_emission_config.as_mut().unwrap().policy = None;
            assert!(lost.begin_node_service_block(2, *block.calculate_hash().as_bytes()).is_err());
        }
        if physical && h >= 20 {
            for address in [addr(12), addr(40), addr(41), addr(42)] {
                let spendable = |s: &wrfcoin_shared_protocol::blockchain::state::State|
                    s.get_account(&address).map_or(0, |a| a.spendable_balance.0);
                assert_eq!(spendable(state), spendable(&wal));
                assert_eq!(spendable(state), spendable(&follower.state));
            }
        }
        if let Some(trial) = votes.as_mut() {
            storage = trial.verify(&follower, storage).await;
            if matches!(h, 30|40|50|70|80|90|100) {
                drop(storage);
                storage = Storage::open(&db, interval).unwrap();
                // Use the startup path after every reopen. Resolve the durable
                // block-one schedule before replaying any remaining WAL entries.
                let (version, restored) = wrfcoin_native_chain::storage::gate_then_load_state(&storage, |db| {
                    wrfcoin_native_chain::upgrade::arm_block1_protocol_at_boot(
                        db,
                        Some(SigningProtocolVersion::V2),
                        &ChainIdentity::new("111", "mainnet"),
                    )
                })
                .expect("install the recorded protocol before replay");
                assert_eq!(version, SigningProtocolVersion::V2); // secret-leak-ok: public protocol version enum, no key material.
                let persisted = restored.expect("checkpoint and raw finality");
                assert_eq!(persisted.height, h);
                assert_eq!(persisted.finalized_height(), h);
                assert_eq!(persisted.state.state_root, state.state_root);
            }
        }
        if practice.is_some() && h >= 19 {
            practice_forecast::check_replay(state, &follower.state, &wal, &accounts);
        }
    }
    if practice == Some(Work::Receipt) && std::env::var_os("WRFCOIN_RECEIPT_REPLAY_CHILD").is_some() {
        // No in-memory transition fallback. Reopen only after all nine later blocks have landed.
        drop(storage);
        let disk = Storage::open(&db, interval).unwrap();
        assert_eq!((interval, last_height), (18, 27));
        let mut recovered = disk.load_checkpoint_at(18).unwrap().expect("height 18 checkpoint");
        let blocks = disk.load_blocks_range(19, 27).unwrap();
        assert_eq!(blocks.len(), 9);
        for (height, block) in (19..=27).zip(blocks) {
            let rows = disk.load_wal_transitions_range(height, height).unwrap();
            assert!(!rows.is_empty() && rows.iter().all(|(h, _)| *h == height));
            if height == 20 {
                use wrfcoin_shared_protocol::blockchain::state::StateTransition;
                let receipts = rows.iter().filter(|(_, step)| matches!(step,
                    StateTransition::ApplyReveal { payload, block_height: 20, .. }
                        if payload.contribution_type == "forecast"
                            && payload.verification_receipt.is_some())).count();
                assert_eq!(receipts, 1, "missing or repeated persisted forecast receipt");
            }
            let batch = rows.into_iter().map(|(_, transition)| transition).collect::<Vec<_>>();
            recovered.apply_transitions_batch_at_height(height, batch).unwrap();
            recovered.apply_block_finalization_checked(&block).unwrap();
        }
        assert_eq!(recovered.state_root, follower.state.state_root);
        assert_eq!(recovered.state_root, wal.state_root);
        practice_forecast::check_replay(&wal, &follower.state, &recovered, &accounts);
        let (_, boot) = wrfcoin_native_chain::storage::gate_then_load_state(&disk, |db| {
            wrfcoin_native_chain::upgrade::arm_block1_protocol_at_boot(
                db, Some(SigningProtocolVersion::V2), &ChainIdentity::new("111", "mainnet"),
            )
        }).expect("recover the durable schedule before loading state");
        let boot = boot.expect("load a persisted chain");
        assert_eq!(boot.height, last_height);
        assert_eq!(boot.state.state_root, follower.state.state_root);
        println!("COLD_RECEIPT_OK");
    }
    if extended {
        let floor = std::env::var("WRFCOIN_PHYSICAL_OWNER_CHILD").unwrap_or_default();
        println!("MAINNET_LONG_HEIGHT_VERIFIED variant=physical_work_factor_{floor} height={last_height}");
    } else if long {
        let fees_label = if fees { "on" } else { "off" };
        println!("MAINNET_LONG_HEIGHT_VERIFIED variant=station_fees_{fees_label} height={last_height}");
    }
    if let Some(trial) = votes {
        trial.finish();
        assert_eq!(paid.len(),66,"30 silent heights, one credit at every other eligible height");
    } else if continuous {
        assert_eq!(paid.len(),96,"one distinct closing from 5 through 100");
    }
}
