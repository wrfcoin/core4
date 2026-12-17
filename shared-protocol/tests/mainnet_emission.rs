use wrfcoin_shared_protocol::{
    blockchain::{block::Block, state::{State, StateTransition}},
    common::types::{Address, Balance},
    consensus::proof_of_publishing::{EmissionRole, MAX_SUPPLY},
    crypto::{chain_binding::GenesisEmissionConfig, hash::Hash},
};

fn ledger(supply: u128, height: u64) -> State {
    let mut block = Block::new(3, Hash::default(), vec![], 1, 1);
    block.metadata.insert("chain_id".into(), "111".into());
    block.metadata.insert("network_id".into(), "mainnet".into());
    let config = GenesisEmissionConfig::from_block(&block).unwrap();
    let bytes = bincode::serialize(&config).unwrap();
    let mut state = State::new();
    state.apply_transitions_batch_at_height(1, vec![StateTransition::RecordGenesisEmissionConfig {
        config: bincode::deserialize(&bytes).unwrap(),
    }]).unwrap();
    if height > 1 {
        state.supply_authorized_minting = supply;
        state.create_account(Address([7; 20]), Balance::new(supply));
        state.open_emission_block(height);
    }
    state
}

#[test]
fn tail_starts_at_genesis_and_reprices_next_block_only() {
    let mut state = ledger(0, 1);
    assert_eq!(state.emission_ledger.partition().emission(), 80_000_000_000);
    assert_eq!(state.emission_ledger.partition().slice(EmissionRole::Faucet), 0);
    state.supply_authorized_minting = MAX_SUPPLY / 2;
    state.create_account(Address([7; 20]), Balance::new(MAX_SUPPLY / 2));
    state.open_emission_block(1);
    assert_eq!(state.emission_ledger.partition().emission(), 80_000_000_000);
    state.open_emission_block(2);
    assert_eq!(state.emission_ledger.partition().emission(), 40_000_000_000);
    state.open_emission_block(25_000);
    assert_eq!(state.emission_ledger.partition().emission(), 1_666_666_666);
}

#[test]
fn cap_dust_and_extreme_heights_floor_without_overflow() {
    for (supply, height, expected) in [
        (MAX_SUPPLY, 2, 0), (u128::MAX, 2, 0),
        (MAX_SUPPLY - 26_249, 2, 0), (MAX_SUPPLY - 26_250, 2, 1),
        (0, u64::MAX, 5_555_555),
    ] {
        assert_eq!(ledger(supply, height).emission_ledger.partition().emission(), expected);
    }
}

#[test]
fn mainnet_achievement_mint_is_rejected_without_mutation() {
    let mut state = ledger(0, 1);
    let before = state.state_root_material();
    let payout = StateTransition::ApplyGamificationReward {
        address: Address([9; 20]),
        amount: Balance::new(500),
        claim_id: "achievement".into(),
        current_block: 1,
    };
    assert!(state.apply_transition(payout).is_err());
    assert_eq!(state.state_root_material(), before);
    assert_eq!(state.issuance_committed_supply(), 0);
}

#[test]
fn mainnet_achievement_cannot_fall_back_to_a_plain_reward() {
    let mut state = ledger(0, 1);
    let reward = StateTransition::ApplyReward {
        address: Address([9; 20]),
        amount: Balance::new(500),
        reason: "reward".into(),
    };
    assert!(state.apply_transition(reward).is_err());
    assert_eq!(state.issuance_committed_supply(), 0);
}

#[test]
fn independent_floors_do_not_combine_two_dust_balances() {
    let mut state = ledger(0, 1);
    state.supply_authorized_minting = MAX_SUPPLY - 20_000;
    state.supply_authorized_burning = 20_000;
    state.create_account(Address([7; 20]), Balance::new(MAX_SUPPLY - 40_000));
    state.open_emission_block(2);
    assert_eq!(state.emission_ledger.partition().emission(), 0);
}

#[test]
fn burn_journal_changes_the_mainnet_commitment() {
    let mut state = ledger(0, 1);
    let before = state.state_root_material();
    state.supply_authorized_minting += 5_000;
    state.supply_authorized_burning += 5_000;
    assert_ne!(state.state_root_material(), before);
}

#[test]
fn mainnet_journal_tracks_held_value_through_deposit_burn_and_return() {
    use wrfcoin_shared_protocol::{
        accounts::paymaster::PaymasterAction::*,
        consensus::producer_set::ProducerMember,
        crypto::{chain_binding::*, signature::{PrivateKey, PublicKey}},
    };
    let raw = "0:v2,2:paymaster,2:transfer_fee_burn";
    let fields = [(GENESIS_ACTIVATION_SCHEDULE_KEY, raw)];
    let table = resolve_activation_schedule(fields, SigningProtocolVersion::V2).unwrap();
    install_feature_schedule(resolve_feature_schedule(fields, &table).unwrap());
    let mut s = ledger(0, 1);
    let paymaster = Address([6; 20]);
    let key = PublicKey::from_private_key(&PrivateKey::from_bytes(&[6; 32]).unwrap());
    let producer_pubkey = key.as_bytes().try_into().unwrap();
    s.seed_genesis_producer_set(vec![ProducerMember {
        producer_id: "fixture".into(), public_key: producer_pubkey, payout_address: paymaster.to_string(),
    }]).unwrap();
    assert!(s.derive_producer_settlement(1, &producer_pubkey).is_none());
    // Shared contribution capacity is not itself evidence of station pay.
    // Exercise the ledger directly so this check is independent of which
    // decisions the state machine admits.
    let mut capacity = s.clone();
    assert!(capacity.emission_ledger.charge(EmissionRole::Contribution, 700_000));
    assert_eq!(capacity.emission_ledger.spent(EmissionRole::Contribution), 700_000);
    assert!(capacity.derive_producer_settlement(1, &producer_pubkey).is_none());
    work_credit(&mut s, "contribution", "funding", paymaster, 700_000);
    work_credit(&mut s, "contribution", "funding", paymaster, 700_000);
    let record = s.derive_producer_settlement(1, &producer_pubkey).unwrap();
    assert_eq!(record.amount, 100_000);
    let mut excess = record.clone();
    excess.amount += 1;
    assert!(s.apply_transition(StateTransition::ApplyProducerSettlement { producer_pubkey, record: excess }).is_err());
    let minted = 700_000 + record.amount;
    s.apply_transition(StateTransition::ApplyProducerSettlement { producer_pubkey, record }).unwrap();
    for (height, action, deposit, burned) in [
        (2, Stake { paymaster, amount: 100_000, unstake_delay_blocks: 2 }, 100_000, 0),
        (3, SponsorOperation { paymaster, sender: Address([8; 20]), actual_cost: 5_000, succeeded: true }, 95_000, 5_000),
        (4, RequestUnstake { paymaster }, 95_000, 5_000),
        (6, WithdrawStake { paymaster }, 0, 5_000),
    ] {
        s.apply_transitions_batch_at_height(height, vec![StateTransition::ApplyPaymasterAction {
            action, block_height: height,
        }]).unwrap();
        s.apply_block_finalization(height);
        let supply = s.mainnet_supply().unwrap();
        assert_eq!((supply.minted, supply.burned, supply.reissuable), (minted, burned, burned));
        assert_eq!(s.supply_ledger().unwrap().held().unwrap(), minted - burned);
        assert_eq!(s.get_account(&paymaster).unwrap().balance.0, minted - burned - deposit);
        assert_eq!(s.issuance_committed_supply(), minted - burned);
        assert!(s.check_supply_conservation().is_ok());
        let mut restored: State = bincode::deserialize(&bincode::serialize(&s).unwrap()).unwrap();
        restored.restore_node_emission_runtime().unwrap();
        assert_eq!(restored.mainnet_supply(), Some(supply));
        restored.supply_authorized_minting += 1;
        assert!(restored.restore_node_emission_runtime().is_err());
    }
}

#[test]
fn mainnet_policy_uses_the_exact_opaque_chain_id() {
    for (id, expected) in [("111", true), ("001", false), ("1", false), ("0111", false), ("111 ", false)] {
        let mut block = Block::new(3, Hash::default(), vec![], 1, 1);
        block.metadata.insert("chain_id".into(), id.into());
        block.metadata.insert("network_id".into(), "mainnet".into());
        let config = GenesisEmissionConfig::from_block(&block);
        assert_eq!(config.is_some(), expected, "{id:?}");
        if let Some(config) = config {
            assert_eq!(config.chain_id, id);
            assert!(config.uses_headroom());
        } else {
            block.metadata.insert("network_id".into(), "dev".into());
            let opaque = GenesisEmissionConfig::from_block(&block).unwrap();
            assert_eq!(opaque.chain_id, id);
            assert!(!opaque.uses_headroom());
        }
    }
}

#[test]
fn mainnet_refuses_any_other_or_missing_id_before_a_cut() {
    use wrfcoin_shared_protocol::crypto::chain_binding::{
        ChainIdentity, SigningProtocolVersion, resolve_uncut_chain_protocol_with_schedule,
        validate_testnet_genesis,
    };
    for id in [None, Some(""), Some("1"), Some("0111"), Some("111 "), Some("888"), Some("wrfcoin-main")] {
        let mut block = Block::new(3, Hash::default(), vec![], 1, 1);
        block.metadata.insert("network_id".into(), "mainnet".into());
        if let Some(id) = id {
            block.metadata.insert("chain_id".into(), id.into());
        }
        assert!(validate_testnet_genesis(&block).is_err(), "{id:?}");
        let identity = ChainIdentity::new(id.unwrap_or_default(), "mainnet");
        assert!(resolve_uncut_chain_protocol_with_schedule(
            Some(SigningProtocolVersion::V2), &identity, Some("0:v2"),
        ).is_err());
    }
}

#[test]
fn leading_zero_literal_is_confined_to_opaque_id_controls() {
    use std::{fs, path::Path};
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).parent().unwrap();
    let controls = [
        ("native-chain/src/bin/launch_api/main.rs", "opaque_chain_id_crosses_native_boundaries"),
        ("tools/cli/WrfcoinCLI/src/forecast_receipt.rs", "opaque_chain_id_receipt_keeps_leading_zeroes"),
        ("shared-protocol/tests/mainnet_emission.rs", "mainnet_policy_uses_the_exact_opaque_chain_id"),
    ];
    let mut seen = [false; 3];
    let needle = format!("{:?}", concat!("00", "1"));
    for krate in ["shared-protocol", "native-chain", "consensus-engines", "tools/cli/WrfcoinCLI", "p2p", "forecast-score"] {
        for sub in ["src", "tests"] {
            let mut dirs = vec![root.join(krate).join(sub)];
            while let Some(dir) = dirs.pop() {
                if !dir.exists() { continue; }
                for entry in fs::read_dir(dir).unwrap() {
                    let entry = entry.unwrap();
                    let path = entry.path();
                    if entry.file_type().unwrap().is_dir() { dirs.push(path); continue; }
                    if path.extension().is_none_or(|ext| ext != "rs") { continue; }
                    let source = fs::read_to_string(&path).unwrap();
                    for (offset, _) in source.match_indices(&needle) {
                        let found = controls.iter().position(|(file, name)| {
                            if path != root.join(file) { return false; }
                            let start = source.find(&format!("fn {name}(")).unwrap();
                            let end = source[start..].find("\n}").map_or(source.len(), |n| start + n);
                            let indent = source[..start].rsplit_once('\n').unwrap().1;
                            let close = format!("\n{}}}", " ".repeat(indent.len() - indent.trim_start().len()));
                            let end = source[start..end].find(&close).map_or(end, |n| start + n);
                            (start..end).contains(&offset)
                        });
                        let i = found.unwrap_or_else(|| panic!("unexpected old chain literal in {} at byte {offset}", path.display()));
                        seen[i] = true;
                    }
                }
            }
        }
    }
    assert!(seen.into_iter().all(|v| v), "preserve all three leading-zero controls");
}

fn work_credit(state: &mut State, kind: &str, id: &str, address: Address, amount: u128) {
    let decision = work_decision(state, kind, id, address, amount);
    state.apply_transition(decision).unwrap();
}

fn work_decision(state: &mut State, kind: &str, id: &str, address: Address, amount: u128) -> StateTransition {
    use wrfcoin_shared_protocol::{
        blockchain::state::ContributionRewardRecord,
        oracle::attestation::{AttestationRecord, AttestationSet},
        station_registry::ContributionProvenanceClass,
    };
    let mut votes = AttestationSet::default();
    for i in 1..=3 {
        votes.add(AttestationRecord {
            oracle_id: Address([i; 20]).to_hex(), approved: true, confidence: 1., timestamp: 7,
        });
    }
    state.attestations.insert(id.into(), votes);
    StateTransition::ApplyContributionRewardDecision {
        current_block: state.emission_ledger.height(),
        record: ContributionRewardRecord {
            address, amount: Balance::new(amount), reason: format!("{kind}:{id}"),
            station_id: id.into(), provenance_class: ContributionProvenanceClass::Real,
        },
    }
}

#[test]
fn mainnet_practice_forecast_decisions_refused_before_payment_or_deferral() {
    for (amount, quorum) in [(700_000, true), (700_000, false), (0, true)] {
        let mut state = ledger(0, 1);
        let address = Address([9; 20]);
        let decision = work_decision(&mut state, "forecast", "model", address, amount);
        if !quorum {
            state.attestations.clear();
        }
        let before = state.state_root_material();
        assert!(state.apply_transition(decision).is_err(), "{amount}, quorum={quorum}");
        assert_eq!(state.state_root_material(), before);
        assert!(state.get_account(&address).is_none());
        assert!(state.contribution_reward_records.is_empty());
        assert!(state.finalized_contribution_rewards.is_empty());
        assert_eq!(state.emission_ledger.total_spent(), 0);
        assert_eq!(state.issuance_committed_supply(), 0);
    }
}
