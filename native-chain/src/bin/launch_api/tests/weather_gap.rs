//! Disposable native chain. The three mock signers exchange actual vote
//! and certificate bytes in memory. Nothing contacts a node or device.
use super::{CHAIN_ID, NETWORK_ID};
use crate::bft_runtime::{
    BftFinalityRuntime, InboundCertOutcome, InboundVoteOutcome, VoteCastOutcome,
};
use crate::finality_events::{ConsumerExit, run_finality_event_loop};
use std::sync::{Arc, atomic::AtomicU64};
use tokio::sync::RwLock;
use wrfcoin_native_chain::storage::Storage;
use wrfcoin_shared_protocol::{
    blockchain::chain::Blockchain, consensus::finality::finality_signal_channel,
    crypto::signer::BlockSigner, invariants::finality::SharedFinalityInvariant,
};

#[tokio::test]
async fn weather_outage_with_finalized_spends_and_vote_recovery() {
    if std::env::var_os("WRFCOIN_TEST_WEATHER_GAP").is_none() {
        let result = std::process::Command::new(std::env::current_exe().unwrap())
            .args([
                "--exact",
                concat!(
                    module_path!(),
                    "::weather_outage_with_finalized_spends_and_vote_recovery"
                )
                .strip_prefix("launch_api::")
                .expect("launch_api test target"),
                "--nocapture",
            ])
            .env("WRFCOIN_PHYSICAL_OWNER_CHILD", "1000")
            .env("WRFCOIN_OBSERVATION_WIRE_CHILD", "1")
            .env("WRFCOIN_READING_CADENCE_CHILD", "1")
            .env("WRFCOIN_TEST_WEATHER_GAP", "1")
            .env_remove("WRFCOIN_LONG_PHYSICAL_TEST")
            .env("WRFCOIN_MIN_WORK_FACTOR", "1000")
            .env("WRFCOIN_CHAIN_ID", CHAIN_ID)
            .env("WRFCOIN_NETWORK_ID", NETWORK_ID)
            .output()
            .unwrap();
        assert!(
            result.status.success()
                && String::from_utf8_lossy(&result.stdout).contains("1 passed")
                && String::from_utf8_lossy(&result.stdout).contains("WEATHER_TRIAL_COMPLETE"),
            "{}",
            String::from_utf8_lossy(&result.stderr)
        );
        return;
    }
    super::run_chain(None, true).await;
}

pub(super) fn spend(height: u64) -> Option<(u8, u8)> {
    match height {
        21 => Some((12, 42)),
        31 => Some((13, 44)),
        41 => Some((14, 45)),
        _ => None,
    }
}

pub(super) struct Trial {
    voters: Vec<(BftFinalityRuntime, Arc<RwLock<Storage>>)>,
    invariant: SharedFinalityInvariant,
    last: u64,
    stalls: [usize; 3],
    advances: usize,
    sends: usize,
}

fn runtime(signer: Option<Arc<dyn BlockSigner>>) -> BftFinalityRuntime {
    BftFinalityRuntime::new(
        CHAIN_ID,
        NETWORK_ID,
        None,
        None,
        signer,
        Arc::new(AtomicU64::new(0)),
    )
}

impl Trial {
    pub(super) fn new(signers: Vec<Arc<dyn BlockSigner>>, root: &std::path::Path) -> Self {
        assert_eq!(signers.len(), 3);
        let voters = signers
            .into_iter()
            .enumerate()
            .map(|(i, key)| {
                let store = Storage::open(&root.join(format!("voter-{i}.redb")), 10).unwrap();
                (runtime(Some(key)), Arc::new(RwLock::new(store)))
            })
            .collect();
        Self {
            voters,
            invariant: SharedFinalityInvariant::new(),
            last: 0,
            stalls: [0; 3],
            advances: 0,
            sends: 0,
        }
    }

    pub(super) async fn verify(&mut self, follower: &Blockchain, store: Storage) -> Storage {
        let _vote_guard = crate::bft_runtime::BFT_VOTE_COUNTER_GUARD.lock().await;
        let h = follower.height;
        let hash: [u8; 32] = follower.tip.into();
        let mut fork_copy = follower.clone();
        fork_copy.set_finalized_height(self.last);
        let chain = Arc::new(RwLock::new(fork_copy));
        let skip = match h {
            63..=65 => Some(0),
            73..=75 => Some(1),
            83..=85 => Some(2),
            _ => None,
        };
        let mut gather = runtime(None);
        let mut cert = None;
        let mut count = 0;
        for (idx, (voter, db)) in self.voters.iter_mut().enumerate() {
            if skip == Some(idx) {
                continue;
            }
            let result = voter.maybe_cast_vote(&chain, db, None, None).await;
            if h == 1 {
                assert_eq!(result, VoteCastOutcome::Inactive);
                continue;
            }
            let VoteCastOutcome::Voted {
                vote,
                certificate: None,
            } = result
            else {
                panic!("expected one vote for height {h} by seat {idx}");
            };
            count += 1;
            assert_eq!(
                db.read().await.load_bft_last_voted().unwrap(),
                Some((h, hash))
            );
            let received = gather
                .handle_inbound_vote("test-seat", &vote.to_wire().unwrap(), &chain, None, None)
                .await;
            let InboundVoteOutcome::Accepted { certificate } = received else {
                panic!("unaccepted vote at height {h}");
            };
            assert_eq!(certificate.is_some(), count == 3);
            cert = certificate;
        }
        if h == 1 {
            assert_eq!(count, 0);
            assert!(cert.is_none());
            return store;
        }
        let old = self.last;
        let (tx, rx) = finality_signal_channel();
        if let Some(i) = skip {
            assert_eq!(count, 2);
            assert!(cert.is_none());
            self.stalls[i] += 1;
        } else {
            let proof = cert.expect("unanimous committee");
            assert_eq!(proof.votes.len(), 3);
            assert_eq!(proof.block_height, h);
            let outcome = runtime(None)
                .handle_inbound_cert(
                    "fixture-source",
                    &proof.to_wire().unwrap(),
                    &chain,
                    None,
                    Some(&tx),
                )
                .await;
            assert_eq!(
                outcome,
                InboundCertOutcome::Accepted {
                    block_height: h,
                    participation_bps: 10_000,
                }
            );
        }
        drop(tx);
        let persistent = Arc::new(RwLock::new(store));
        let outcome = tokio::time::timeout(
            std::time::Duration::from_secs(10),
            run_finality_event_loop(
                rx,
                chain.clone(),
                Some(persistent.clone()),
                self.invariant.clone(),
            ),
        )
        .await
        .expect("the test channel must close");
        assert!(matches!(outcome, ConsumerExit::ChannelClosed));
        let verified = chain.read().await;
        self.last = verified.finalized_height();
        assert_eq!(verified.tip, follower.tip);
        assert_eq!(verified.state.state_root, follower.state.state_root);
        assert_eq!(self.last, if skip.is_none() { h } else { old });
        if skip.is_none() {
            self.advances += 1;
            if matches!(h, 66 | 76 | 86) {
                assert_eq!(h - old, 4);
            }
        }
        // The retained transaction view must use this verified prefix
        // even while the tip continues during a partial quorum.
        let block = verified.block_at_height(h).unwrap();
        let tx = if spend(h).is_some() {
            block
                .transactions
                .iter()
                .find(|tx| tx.parse_transparent_transfer_payload().is_some())
                .unwrap()
        } else {
            &block.transactions[0]
        };
        let project = |cached, diverged| {
            crate::routes::chain::retained_block_evidence(
                &verified,
                block,
                tx.hash(),
                cached,
                diverged,
            )
        };
        let row = project(None, false).expect("simulation has a retained block one");
        assert_eq!(row["tx_id"], tx.hash().to_hex());
        assert_eq!(row["hash"], verified.tip.to_hex());
        assert_eq!(row["height"], h);
        assert_eq!(row["chain_id"], "111");
        assert_eq!(row["network_id"], "mainnet");
        assert_eq!(row["tip"], h);
        assert_eq!(row["raw_bft"], self.last);
        assert_eq!(row["raw_bft"].as_u64().unwrap() >= h, skip.is_none());
        assert!(project(None, true).is_none());
        assert!(project(Some("ab".repeat(32)), false).is_none());
        if spend(h).is_some() || matches!(h, 63 | 65 | 66) {
            use crate::tests::{TEST_READER_TOKEN, test_app, test_state};
            use actix_web::test;
            let state = test_state(None);
            *state.blockchain.write().await = verified.clone();
            let api = test::init_service(test_app(state.clone())).await;
            for mismatch in [false, true] {
                state
                    .state_diverged
                    .store(mismatch, std::sync::atomic::Ordering::SeqCst);
                let response = test::call_service(
                    &api,
                    test::TestRequest::get()
                        .uri(&format!("/transactions/{}/status", tx.hash()))
                        .insert_header(("Authorization", format!("Bearer {TEST_READER_TOKEN}"))) // secret-leak-ok: fixed test bearer, never a deployed credential.
                        .to_request(),
                )
                .await;
                assert!(response.status().is_success());
                let out: serde_json::Value = test::read_body_json(response).await;
                let data = &out["data"];
                assert_eq!(data["tx_id"], row["tx_id"]);
                assert_eq!(data["status"], "included");
                assert_eq!(data["block_height"], h);
                if mismatch {
                    assert!(data["block_evidence"].is_null());
                } else {
                    assert_eq!(data["block_evidence"], row);
                    for key in ["from", "to", "sender", "amount", "station_id", "payload"] {
                        assert!(data.get(key).is_none() && row.get(key).is_none());
                    }
                }
            }
        }
        if spend(h).is_some() {
            assert_eq!(self.last, h);
            self.sends += 1;
        }
        drop(verified);
        Arc::try_unwrap(persistent).ok().unwrap().into_inner()
    }

    pub(super) fn finish(&self) {
        assert_eq!(self.last, 100);
        assert_eq!(self.sends, 3);
        assert_eq!(self.advances, 90);
        assert_eq!(self.stalls, [3; 3]);
        println!("WEATHER_TRIAL_COMPLETE heights=100 approvals=90 finalized_transfers=3");
    }
}
