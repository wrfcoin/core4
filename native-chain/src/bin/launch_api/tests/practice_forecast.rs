//! Exercise admission, production and replay with one paid weather observation.
//! Compare economics across histories, but only compare roots within a history.
use super::*;
use wrfcoin_shared_protocol::{
    blockchain::{
        block::Block,
        chain::Blockchain,
        state::{ContributionRewardRecord, State},
        transaction::{ComputeReceipt, ForecastAccuracyMetrics, ForecastArtifactManifest, ForecastVerificationReceipt},
    },
    consensus::proof_of_publishing::{EmissionRole, ProofOfPublishing, effective_min_work_factor},
    rewards::emission::TokenEmissionManager,
    station_registry::ContributionProvenanceClass,
};

const COLLECTOR: u8 = 12;
const OWNER: u8 = 13;
pub(super) const AUTHOR: u8 = 27;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Work {
    Reading,
    Manifest,
    Receipt,
}

#[cfg(test)]
pub(super) async fn compare() {
    // Isolate process-wide genesis, signing domains and activation schedules.
    const NAME: &str = "tests::mainnet_station_settlement::practice_forecast_issuance";
    const CHILD: &str = "WRFCOIN_PRACTICE_TEST_CHILD";
    let arms = [Work::Reading, Work::Manifest, Work::Receipt];
    if let Ok(value) = std::env::var(CHILD) {
        let (fees, arm) = value.split_once('/').unwrap();
        let work = arms.into_iter().find(|w| format!("{w:?}") == arm).unwrap();
        run_chain(Some(work), fees == "on").await;
        return;
    }

    let mut failures = Vec::new();
    for fees in ["off", "on"] {
        let mut control = None;
        for work in arms {
            let output = std::process::Command::new(std::env::current_exe().unwrap())
                .args(["--exact", NAME, "--nocapture"])
                .env(CHILD, format!("{fees}/{work:?}"))
                .env("WRFCOIN_CHAIN_ID", CHAIN_ID)
                .env("WRFCOIN_NETWORK_ID", NETWORK_ID)
                .output()
                .unwrap();
            let log = String::from_utf8_lossy(&output.stdout);
            if !output.status.success() || !log.contains("1 passed") {
                failures.push(format!("{fees}/{work:?}: {}", String::from_utf8_lossy(&output.stderr)));
                continue;
            }
            let rows: Vec<_> = log.lines()
                .filter_map(|line| line.split_once("SETTLED ").map(|(_, row)| row.to_owned()))
                .collect();
            assert_eq!(rows.len(), 9, "expected heights 19 through 27");
            if work == Work::Reading {
                control = Some(rows);
            } else if control.as_ref() != Some(&rows) {
                failures.push(format!("payment changed or control missing: {fees}/{work:?}"));
                continue;
            }
            println!("practice {fees}/{work:?} replayed");
        }
    }
    assert!(failures.is_empty(), "{}", failures.join("\n"));
}

#[cfg(test)]
impl Work {
    pub(super) fn evidence(
        self,
        timestamp: i64,
        commit_id: &str,
        output_hash: &str,
    ) -> (Option<ForecastArtifactManifest>, Option<ForecastVerificationReceipt>) {
        if self == Self::Reading {
            return (None, None);
        }
        let manifest = ForecastArtifactManifest {
            schema_version: 1,
            model_id: "synthetic".into(),
            input_hash: hash_string("inputs").to_hex(),
            output_hash: output_hash.into(),
            produced_at: timestamp,
            region: "test".into(),
            horizon_hours: 6,
            input_variables: vec!["pressure".into(), "temperature".into()],
            output_variables: vec!["temperature".into()],
        };
        let receipt = (self == Self::Receipt).then(|| {
            let mut r = ForecastVerificationReceipt {
                manifest_digest: manifest.manifest_digest(),
                commit_id: commit_id.into(),
                oracle_id: test_public(31),
                metrics: ForecastAccuracyMetrics {
                    mae: 1.5, rmse: 2.0, bias: -0.3, skill_score: 0.95,
                },
                verified_at: timestamp + 1,
                nonce: "score".into(),
                zk_proof: None,
                signature: None,
            };
            r.signature = Some(key(31).sign(r.signing_message().as_bytes()).to_string());
            r
        });
        (Some(manifest), receipt)
    }

    pub(super) fn enqueue(self, now: i64, commits: &mut Vec<Transaction>, next: &mut Vec<Transaction>) {
        // Only the forecast has voter 32. Even a constant aggregate pool could
        // hide a diverted payment if we used the same voters for both records.
        let mut add = |work, owner, signer, tag: &str, voters: [u8; 2]| {
            let station = mobile_station_id(&PublicKey::from_private_key(&key(owner)).to_address(), 0).unwrap();
            let (commit, reveal, id) = commit_and_reveal(now, 1., &station, signer, addr(signer), tag, work, 20);
            commits.push(commit);
            next.push(reveal);
            for voter in voters {
                next.push(attestation(
                    &id, &(key(voter), test_public(voter)), now + 14400, &format!("{tag}-{voter}"),
                ));
            }
        };
        add(Self::Reading, COLLECTOR, COLLECTOR, "reading", [30, 31]);
        if self != Self::Reading {
            add(self, OWNER, AUTHOR, "forecast", [31, 32]);
        }
    }

    pub(super) fn check_block(
        self,
        pop: &ProofOfPublishing,
        state: &State,
        block: &Block,
        follower: &Blockchain,
        accounts: &[Address],
    ) {
        let h = block.height;
        let ledger = &state.emission_ledger;
        let station = ledger.spent(EmissionRole::Contribution);
        if h != 20 {
            assert_eq!(station, 0, "unexpected credit at {h}");
            return;
        }
        assert_eq!(state.genesis_emission_chain_id(), Some(CHAIN_ID));
        assert!(state.station_scaled_settlement());
        assert!(feature_active(ConsensusFeature::ForecasterKeyBinding, h - 1));
        assert!(!forecast_late_score_active(h));
        assert_eq!(state.oracle_quorum, 2);
        assert_eq!(state.oracle_set.len(), 3);
        assert_eq!(accounts.iter().collect::<std::collections::BTreeSet<_>>().len(), accounts.len());
        let parent = &follower.state;
        assert_eq!(parent.mainnet_supply().unwrap().minted, 0);
        let commits = &follower.block_at_height(h - 1).unwrap().transactions;
        let forecasts = usize::from(self != Self::Reading);
        assert_eq!(commits.iter().filter(|t| t.tx_type == TransactionType::ForecastCommit).count(), forecasts);
        assert_eq!(block.transactions.iter().filter(|t| t.tx_type == TransactionType::ForecastReveal).count(), forecasts);

        let reading = block.transactions.iter()
            .find(|t| t.tx_type == TransactionType::ContributionReveal).unwrap();
        let id = reading.commit_id().unwrap();
        assert!(state.attestations[&id].has_quorum(2));
        for voter in [30, 31] {
            assert!(state.attestations[&id].by_oracle[&test_public(voter)].approved);
        }
        let paid = &state.contribution_reward_records[&id];
        assert!(state.finalized_contribution_rewards.contains(&id));
        assert_eq!(paid.address, addr(COLLECTOR));
        assert_eq!(paid.reason, format!("contribution:{id}"));
        assert!(paid.amount.0 > 0);
        assert_eq!(cash(state, addr(COLLECTOR))[0], paid.amount.0);

        if self != Self::Reading {
            let commit = commits.iter().find(|t| t.tx_type == TransactionType::ForecastCommit).unwrap();
            let reveal = block.transactions.iter().find(|t| t.tx_type == TransactionType::ForecastReveal).unwrap();
            assert!(commit.verify_commit_authorization_at_height(h - 1));
            assert!(commit.forecast_commit_key_bound());
            assert!(reveal.has_valid_reveal_commit());
            let r = reveal.parse_reveal_payload().unwrap();
            assert_eq!(commit.commit_id().as_deref(), Some(r.commit_id.as_str()));
            assert_eq!(r.contribution_type, "forecast");
            assert_eq!(reveal.sender_address, addr(AUTHOR));
            assert_eq!(reveal.outputs[0].address, addr(AUTHOR).to_hex());
            let registration = parent.station_registry.get(&r.station_id).unwrap();
            assert!(registration.is_active && !parent.station_owner_ledger_refuses_rewards(&r.station_id, h));
            assert_eq!(registration.owner_address.trim_start_matches("wrf").parse::<Address>().unwrap(), addr(OWNER));
            assert_eq!(state.pending_reveals[&r.commit_id].provenance_class, ContributionProvenanceClass::Real);
            let votes = &state.attestations[&r.commit_id];
            assert_eq!(votes.approvals(), 2);
            assert!(votes.has_quorum(state.oracle_quorum));
            for voter in [31, 32] {
                assert!(votes.by_oracle[&test_public(voter)].approved);
            }

            let manifest = r.manifest.as_ref().unwrap();
            manifest.validate().unwrap();
            let compute = r.compute_receipt.as_ref().unwrap();
            assert_eq!(reveal.fee, 0);
            assert!(compute.has_valid_signature() && compute.work_factor >= effective_min_work_factor(h));
            assert_eq!(compute.work_hash, manifest.output_hash);
            assert_eq!(r.verification_receipt.is_some(), self == Self::Receipt);
            let skill = if let Some(receipt) = &r.verification_receipt {
                receipt.validate().unwrap();
                assert!(receipt.has_valid_signature() && parent.oracle_set.contains(&receipt.oracle_id));
                assert_eq!(receipt.commit_id, r.commit_id);
                assert_eq!(receipt.manifest_digest, manifest.manifest_digest());
                receipt.metrics.skill_score
            } else {
                manifest_skill(manifest, compute)
            };
            // The block score uses a block-local commit map. Probe the actual
            // included pair together, separately from the settlement assertions.
            assert!(pop.calculate_block_publishing_score(&[commit.clone(), reveal.clone()], h) > 0);
            let budget = state.emission_for_tests().contribution_decision_base(h);
            let mut emission = TokenEmissionManager::default();
            emission.set_max_emission_per_block(budget as u64);
            let opportunity = emission.calculate_forecast_skill_reward(budget as u64, skill, 1., None);
            assert!(opportunity > 0 && parent.mint_headroom() > budget);
            assert!(parent.emission_for_tests().per_user_emission_cap(h) > 0);
            assert!(ledger.partition().slice(EmissionRole::Contribution) > paid.amount.0);
            assert!(!parent.emission_window_spent.contains_key(&addr(AUTHOR)));
            assert!(!state.contribution_reward_records.contains_key(&r.commit_id), "paid or pending forecast");
            assert!(!state.finalized_contribution_rewards.contains(&r.commit_id));
        }

        let entries: Vec<ContributionRewardRecord> =
            serde_json::from_str(&block.metadata["reward_entries"]).unwrap();
        assert_eq!(entries.len(), 1);
        assert_eq!(entries[0].commit_id(), Some(id.as_str()));
        assert_eq!(entries[0].amount, paid.amount);
        assert_eq!(block.metadata["rewards_minted_total"], station.to_string());
        assert_eq!(station, paid.amount.0);
        assert!(station < ledger.partition().slice(EmissionRole::Contribution));
        for key in ["forecast_rewards_decided_count", "forecast_rewards_decided_total",
                    "forecast_rewards_minted_count", "forecast_rewards_minted_total"] {
            assert_eq!(block.metadata[key], "0");
        }
        let producer = ledger.spent(EmissionRole::Producer);
        let voters = ledger.spent(EmissionRole::Attester);
        assert!(producer > 0 && voters > 0);
        assert_eq!(cash(state, accounts[(h % 3) as usize])[0], producer);
        assert_eq!(state.attester_settlements[&id].total_amount(), voters);
        assert_eq!(cash(state, addr(30))[0] + cash(state, addr(31))[0], voters);
        assert!(cash(state, addr(30))[0] > 0 && cash(state, addr(31))[0] > 0);
        assert_eq!(state.supply_authorized_minting, station + producer + voters);
    }
}

#[cfg(feature = "execution")]
#[cfg(test)]
fn manifest_skill(manifest: &ForecastArtifactManifest, compute: &ComputeReceipt) -> f64 {
    use wrfcoin_execution_engine::verify::ExecutionEngineForecastVerifier;
    use wrfcoin_shared_protocol::consensus::forecast_verification::ForecastVerifier;
    let result = ExecutionEngineForecastVerifier::new().verify_manifest(manifest, Some(compute));
    assert!(result.verified);
    result.skill_score
}

#[cfg(not(feature = "execution"))]
#[cfg(test)]
fn manifest_skill(_: &ForecastArtifactManifest, _: &ComputeReceipt) -> f64 {
    0.1 // Bare PoP's unverified manifest fallback.
}

fn cash(state: &State, address: Address) -> [u128; 4] {
    state.get_account(&address).map_or([0; 4], |a| {
        [a.balance.0, a.earned_balance_total.0, a.stake_locked.0, a.spendable_balance.0]
    })
}

pub(super) fn check_replay(state: &State, follower: &State, wal: &State, accounts: &[Address]) {
    let ledger = &state.emission_ledger;
    let supply = state.mainnet_supply().unwrap();
    assert!(state.supply_violation.is_none());
    assert_eq!(supply.minted, state.supply_authorized_minting);
    assert_eq!(supply.in_existence, supply.minted);
    assert_eq!(state.issuance_committed_supply(), supply.in_existence + state.outstanding_node_reserves());
    for n in [OWNER, AUTHOR, 32] {
        assert_eq!(cash(state, addr(n)), [0; 4]);
    }
    let balances = |s: &State| accounts.iter().map(|a| cash(s, *a)).collect::<Vec<_>>();
    for replay in [follower, wal] {
        assert!(replay.supply_violation.is_none());
        assert_eq!(replay.mainnet_supply(), Some(supply));
        assert_eq!(replay.outstanding_node_reserves(), state.outstanding_node_reserves());
        assert_eq!(replay.contribution_reward_records, state.contribution_reward_records);
        assert_eq!(replay.finalized_contribution_rewards, state.finalized_contribution_rewards);
        assert_eq!(replay.attester_settlements, state.attester_settlements);
        assert_eq!(replay.last_producer_settlement, state.last_producer_settlement);
        assert_eq!(replay.emission_window_spent, state.emission_window_spent);
        assert_eq!(balances(replay), balances(state));
    }
    println!(
        "SETTLED {} {:?} {} {} {} {} {:?}",
        ledger.height(), supply, state.outstanding_node_reserves(),
        ledger.spent(EmissionRole::Contribution), ledger.spent(EmissionRole::Producer),
        ledger.spent(EmissionRole::Attester), balances(state)
    );
}
