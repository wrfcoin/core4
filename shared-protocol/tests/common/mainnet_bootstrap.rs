//! Starts with the actual produced block-one state. Exercise the settlement
//! transitions with synthetic oracle decisions and synthetic service receipts.
#[allow(dead_code, unused_imports)]
#[path = "node_receipt_fixture.rs"]
mod fixture;

use fixture::bonds::{address, key, pk};
use wrfcoin_shared_protocol::{
    blockchain::{
        state::{ContributionRewardRecord, State, StateTransition as Step},
        transaction::OracleAttestationPayload,
    },
    common::types::Balance,
    consensus::{
        node_bond_registry::{NodeBondLifecycle, NODE_BOND_UNITS, epoch_close},
        node_receipt_registry::batch_hash,
        node_settlement::EpochStatus,
        node_share_contracts::*,
        proof_of_publishing::EmissionRole,
    },
    crypto::{
        chain_binding::{ChainIdentity, SigningProtocolVersion},
        domain_signing::{DomainSeparated, sign_domain_for},
    },
    station_registry::ContributionProvenanceClass,
};

fn domain() -> ChainIdentity { ChainIdentity::new("111", "mainnet") }

fn sign<T: DomainSeparated>(value: &T, n: u8) -> Vec<u8> {
    sign_domain_for(&key(n), value, &domain(), SigningProtocolVersion::V2).as_bytes().to_vec()
}

fn deposit(genesis: [u8; 32], owner: u8, deployment: u8) -> NodeBondLifecycle {
    let mut op = fixture::bonds::auth(owner, deployment, 0, NodeBondAction::Deposit, 1);
    op.signed.authorization.genesis_hash = genesis;
    op.signed.authorization.payout_account = address(owner + 3);
    op.payout_key = Some(pk(owner + 3));
    let a = &op.signed.authorization;
    op.signed.owner_signature = sign(a, owner);
    op.payout_signature = sign(a, owner + 3);
    op.governance_key = Some(pk(3));
    op.governance_signature = sign(a, 3);
    let possession = |role| NodeBondPossession {
        role, authorization_preimage_hash: node_contract_digest(a, &domain()),
    };
    op.signed.server_signature = sign(&possession(NodeBondKeyRole::Server), owner + 1);
    op.signed.consumer_signature = sign(&possession(NodeBondKeyRole::Consumer), owner + 2);
    op
}

fn service(state: &State, h: u64) -> Step {
    let mut c = fixture::claim(state, 1);
    c.ticket.context.chain_id = "111".into();
    c.ticket.context.network_id = "mainnet".into();
    c.receipt.receipt.chain_height = h;
    c.manifest.payload.height = h;
    c.manifest.payload.finalized_height = h;
    c.receipt.signature = sign(&c.receipt.receipt, 22);
    c.manifest.signature = key(11).sign(c.manifest.canonical_signing_message_for(&domain()).as_bytes()).to_hex();
    c.ticket.signed_receipt_hash = BondedServiceClaim::receipt_hash(&c.receipt).unwrap();
    c.ticket.signed_manifest_hash = BondedServiceClaim::manifest_hash(&c.manifest).unwrap();
    c.server_signature = sign(&c.ticket, 11);
    c.consumer_signature = sign(&NodeSettlementEndorsement {
        ticket_preimage_hash: node_contract_digest(&c.ticket, &domain()),
    }, 22);
    let genesis = c.ticket.context.genesis_hash;
    let mut op = fixture::submission(vec![c], 1);
    op.authorization.genesis_hash = genesis;
    op.authorization.batch_hash = batch_hash(&op.batch).unwrap();
    op.owner_signature = sign(&op.authorization, 10);
    Step::ApplyNodeServiceBatch { payload: op, block_height: h }
}

fn votes(state: &mut State, decision: &str, height: u64) {
    for n in [30, 31] {
        let mut payload = OracleAttestationPayload {
            commit_id: decision.into(), oracle_id: hex::encode(pk(n)), approved: true,
            signature: None, confidence: Some(1.0), timestamp: 1_700_000_000,
            nonce: Some(format!("fixture-{height}-{decision}-{n}")),
        };
        payload.signature = Some(key(n).sign(payload.signing_message().as_bytes()).to_string());
        state.apply_transition(Step::RecordOracleAttestation { payload, current_block: height }).unwrap();
    }
}

fn finish(state: &mut State, h: u64) {
    state.apply_block_finalization(h);
    assert!(state.supply_violation.is_none(), "height {h}");
    let supply = state.mainnet_supply().unwrap();
    assert_eq!(supply.in_existence, state.supply_ledger().unwrap().held().unwrap());
    assert_eq!(state.issuance_committed_supply(), supply.in_existence + state.outstanding_node_reserves());
}

pub fn run(mut state: State, genesis: [u8; 32]) {
    assert_eq!(state.mainnet_supply().unwrap().minted, 0);
    state.begin_node_service_block(2, genesis).unwrap();
    let unfunded = deposit(genesis, 10, 1);
    let mut probe = state.clone();
    assert!(unfunded.verify(&domain(), &genesis, &[super::test_public(1)], 2).is_ok());
    assert!(fixture::bonds::apply(&mut probe, unfunded, 2).is_err());
    let mut oracle_set = vec![hex::encode(pk(30)), hex::encode(pk(31))];
    oracle_set.sort();
    state.apply_transition(Step::SetOracleConfig { oracle_set, oracle_quorum: 2 }).unwrap();
    // A quorum in an unfunded block closes unpaid. Later votes cannot
    // revive it or dilute the next block's legitimate settlement.
    let mut quiet = state.clone();
    votes(&mut quiet, "quiet", 2);
    assert!(quiet.attester_settlement_due.contains_key("quiet"));
    assert!(quiet.derive_due_attester_settlements(2).unwrap().is_empty());
    finish(&mut quiet, 2);
    assert!(quiet.attester_settlement_due.is_empty());
    assert_eq!(quiet.attester_settlements["quiet"].total_amount(), 0);
    quiet.begin_node_service_block(3, [9; 32]).unwrap();
    votes(&mut quiet, "quiet", 3);
    votes(&mut quiet, "new", 3);
    quiet.apply_transition(Step::ApplyContributionRewardDecision {
        current_block: 3, record: ContributionRewardRecord {
            address: address(10), amount: Balance::new(14_001), station_id: "new".into(),
            reason: "contribution:new".into(), provenance_class: ContributionProvenanceClass::Real,
        },
    }).unwrap();
    let records = quiet.derive_due_attester_settlements(3).unwrap();
    assert_eq!(records.len(), 1);
    assert_eq!(records[0].decision_id, "new");
    assert_eq!(records[0].total_amount(), 3_000);
    let mut excess = records.clone();
    excess[0].allocations[0].amount += 1;
    assert!(quiet.apply_transition(Step::ApplyAttesterSettlements { records: excess }).is_err());
    quiet.apply_transition(Step::ApplyAttesterSettlements { records }).unwrap();
    finish(&mut quiet, 3);
    assert!(quiet.attester_settlement_due.is_empty());
    assert_eq!(quiet.attester_settlements["quiet"].finalization_height, 2);

    for (owner, id) in [(10, "station-a"), (20, "station-b")] {
        votes(&mut state, id, 2);
        state.apply_transition(Step::ApplyContributionRewardDecision {
            record: ContributionRewardRecord {
                address: address(owner), amount: Balance::new(u128::from(NODE_BOND_UNITS)),
                reason: format!("contribution:{id}"), station_id: id.into(),
                provenance_class: ContributionProvenanceClass::Real,
            },
            current_block: 2,
        }).unwrap();
        assert_eq!(state.get_account(&address(owner)).unwrap().balance.0, u128::from(NODE_BOND_UNITS));
    }
    let slice = state.emission_ledger.remaining(EmissionRole::Attester);
    let records = state.derive_due_attester_settlements(2).unwrap();
    state.apply_transition(Step::ApplyAttesterSettlements { records }).unwrap();
    let paid = |n| state.get_account(&address(n)).unwrap().balance.0;
    assert!(paid(30) > 0 && paid(31) > 0);
    assert_eq!(paid(30) + paid(31), slice * 50_000_000_000 / state.emission_ledger.partition().slice(EmissionRole::Contribution));
    for (owner, id) in [(10, 1), (20, 2)] {
        use wrfcoin_shared_protocol::{config::settings::Config, mempool::pool::Mempool};
        let op = deposit(genesis, owner, id);
        let mut pool = Mempool::new(&Config::default());
        pool.add_transaction_with_signing_keys_at_height(
            fixture::bonds::transaction(&op, 100_000), None, Some(2),
        ).expect("mainnet bond passes admission");
        fixture::bonds::apply(&mut state, op, 2).unwrap();
        assert_eq!(state.get_account(&address(owner)).unwrap().spendable_balance.0, 0);
    }
    finish(&mut state, 2);
    let close = epoch_close(2, 1).unwrap();
    let mut maturity = 0;
    let mut award = 0;
    for h in 3..=close + 513 {
        state.begin_node_service_block(h, [(h % 251) as u8; 32]).unwrap();
        if h == 514 { state.apply_transition(service(&state, h)).unwrap(); }
        finish(&mut state, h);
        if h == close {
            let epoch = &state.node_settlement.as_ref().unwrap().epochs[&1];
            assert_eq!(epoch.status, EpochStatus::Provisional);
            maturity = epoch.maturity_height;
            award = epoch.reserved;
            assert_eq!(maturity, close + 513);
            assert!(award > 0);
        }
        if h < maturity { assert!(state.get_account(&address(13)).is_none()); }
    }
    assert!(award > 0);
    assert_eq!(state.get_account(&address(13)).unwrap().balance.0, award);
    assert_eq!(state.get_account(&address(13)).unwrap().spendable_balance.0, award);
    assert!(state.get_account(&address(23)).is_none());
}
