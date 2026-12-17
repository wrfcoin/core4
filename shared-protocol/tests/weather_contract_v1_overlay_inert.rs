//! `weather_contract_v1` stays inert even when schedule data names it.
//!
//! This test installs a schedule-extension overlay entry naming the feature
//! and proves the proof-of-concept gate and the contract engine stay off
//! anyway. It has its own test binary because the overlay is process-global.

use std::collections::BTreeMap;

use wrfcoin_shared_protocol::common::types::Address;
use wrfcoin_shared_protocol::consensus::weather_contract::{
    ChainFacts, ChainView, CitedReading, Comparator, LateScoreVariable, Ledger, PolicyTerms,
    TriggerTerms, WeatherContractAction, WeatherContractBook, WeatherContractError,
};
use wrfcoin_shared_protocol::crypto::chain_binding::{
    ConsensusFeature, feature_active, feature_schedule_extension_entries,
    refresh_feature_schedule_extensions, weather_contract_v1_active,
};
use wrfcoin_shared_protocol::security::key_registry::SigningKeyRegistry;

struct Facts;

impl ChainFacts for Facts {
    fn in_oracle_set(&self, _: &str) -> bool {
        true
    }
    fn reading(&self, _: &str) -> Option<CitedReading> {
        None
    }
    fn station_registered(&self, _: &str) -> bool {
        true
    }
}

#[derive(Default)]
struct Accounts(BTreeMap<Address, u128>);

impl Ledger for Accounts {
    fn spendable(&self, account: &Address) -> u128 {
        self.0.get(account).copied().unwrap_or(0)
    }
    fn debit(&mut self, account: &Address, amount: u128) {
        *self.0.entry(*account).or_default() -= amount;
    }
    fn credit(&mut self, account: &Address, amount: u128) {
        *self.0.entry(*account).or_default() += amount;
    }
}

#[test]
fn an_applied_overlay_entry_does_not_switch_weather_contracts_on() {
    const AT: u64 = 100;
    let saved = feature_schedule_extension_entries();
    refresh_feature_schedule_extensions(vec![("weather_contract_v1".to_string(), AT)]);

    // The generic predicate follows the overlay...
    assert!(feature_active(ConsensusFeature::WeatherContractV1, AT));
    // ...but the proof-of-concept gate fails closed at every height.
    for height in [0, AT - 1, AT, AT + 1, u64::MAX] {
        assert!(!weather_contract_v1_active(height), "{height}");
    }

    // And the engine refuses every action, moving nothing.
    let insurer = Address::new([0x11; 20]);
    let insured = Address::new([0x22; 20]);
    let mut ledger = Accounts::default();
    ledger.credit(&insurer, 10_000_000);
    let before = ledger.0.clone();
    let mut book = WeatherContractBook::default();
    let registry = SigningKeyRegistry::default();
    let terms = PolicyTerms {
        insurer,
        insured,
        trigger: TriggerTerms {
            station_id: "station-01".into(),
            variable: LateScoreVariable::TemperatureC,
            comparator: Comparator::AtOrBelow,
            threshold: -200,
            window_start: 1_800_086_400,
            window_end: 1_800_604_800,
        },
        payout: 1_000_000,
        premium: 50_000,
        nonce: 1,
    };
    let view = ChainView {
        chain_id: "888",
        network_id: "wrfcoin-testnet",
        height: AT + 1,
        block_time: 1_800_000_000,
        registry: &registry,
        oracle_quorum: 1,
        facts: Facts,
    };
    let actions = [
        WeatherContractAction::Offer { terms },
        WeatherContractAction::Accept {
            policy_id: "x".into(),
        },
        WeatherContractAction::Withdraw {
            policy_id: "x".into(),
        },
        WeatherContractAction::Expire {
            policy_id: "x".into(),
        },
    ];
    for action in &actions {
        assert_eq!(
            book.apply(&mut ledger, &insurer, action, &view),
            Err(WeatherContractError::Inactive)
        );
    }
    assert_eq!(book, WeatherContractBook::default());
    assert_eq!(book.root_material(), None);
    assert_eq!(ledger.0, before);

    refresh_feature_schedule_extensions(saved);
}
