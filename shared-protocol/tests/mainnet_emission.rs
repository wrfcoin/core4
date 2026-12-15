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
