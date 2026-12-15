use wrfcoin_shared_protocol::{
    blockchain::{block::Block, state::{State, StateTransition}},
    common::types::{Address, Balance},
    consensus::proof_of_publishing::{EmissionRole, MAX_SUPPLY},
    crypto::{chain_binding::GenesisEmissionConfig, hash::Hash},
};

fn ledger(supply: u128, height: u64) -> State {
    let mut block = Block::new(3, Hash::default(), vec![], 1, 1);
    block.metadata.insert("chain_id".into(), "001".into());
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
    let record = s.derive_producer_settlement(1, &producer_pubkey).unwrap();
    let minted = record.amount;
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
