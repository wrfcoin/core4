use super::*;
use wrfcoin_shared_protocol::{
    blockchain::{
        block::{Block, STATE_ROOT_METADATA_KEY},
        chain::Blockchain,
        state::{ContributionRewardRecord, StateTransition},
    },
    common::types::{Address, Balance},
    crypto::chain_binding::{ChainIdentity, GenesisEmissionConfig, SigningProtocolVersion},
    oracle::attestation::{AttestationRecord, AttestationSet},
    station_registry::ContributionProvenanceClass,
};

fn commit_header(chain: &mut Blockchain, mut block: Block) {
    chain.state.recalculate_state_root();
    block.timestamp = chrono::DateTime::from_timestamp(2500 + block.height as i64, 0).unwrap();
    block.metadata.insert(
        STATE_ROOT_METADATA_KEY.into(),
        chain.state.state_root.to_string(),
    );
    let id = ChainIdentity::new("111", "mainnet");
    block.set_hash(block.calculate_hash_for(SigningProtocolVersion::V2, Some(&id)));
    chain.add_block(block).unwrap();
}

fn views() -> (Blockchain, Blockchain, Policy, Seal, NativeGrades) {
    let mut chain = Blockchain::default();
    let mut first = Block::new(3, Default::default(), vec![], 1, 1);
    first.metadata.insert("chain_id".into(), "111".into());
    first.metadata.insert("network_id".into(), "mainnet".into());
    let config = GenesisEmissionConfig::from_block(&first).unwrap();
    chain
        .state
        .apply_transitions_batch_at_height(
            1,
            vec![StateTransition::RecordGenesisEmissionConfig { config }],
        )
        .unwrap();
    commit_header(&mut chain, first);
    let policy = Policy {
        genesis: chain.tip.into(),
        ..policy()
    };

    // A constructed parent with a nonzero burn pool and net zero issuance.
    // These are accounting fixtures, not attestations of a valid live block.
    let parent_block = Block::new(3, chain.tip, vec![], 1, 2);
    chain.state.open_emission_block(2);
    chain.state.supply_authorized_minting = 6_552_000_000_000;
    chain.state.supply_authorized_burning = 6_552_000_000_000;
    commit_header(&mut chain, parent_block);

    let mut observed = chain.clone();
    observed.state.open_emission_block(3);
    let mut quorum = AttestationSet::default();
    for name in ["fixture-a", "fixture-b"] {
        quorum.add(AttestationRecord {
            oracle_id: name.into(),
            approved: true,
            confidence: 1_u8.into(),
            timestamp: 2400,
        });
    }
    observed.state.attestations.insert("review".into(), quorum);
    observed
        .state
        .apply_transition(StateTransition::ApplyContributionRewardDecision {
            record: ContributionRewardRecord {
                address: Address([7; 20]),
                amount: Balance::new(10_000_000),
                reason: "contribution:review".into(),
                station_id: "fixture".into(),
                provenance_class: ContributionProvenanceClass::Real,
            },
            current_block: 3,
        })
        .unwrap();
    let child = Block::new(3, chain.tip, vec![], 1, 3);
    commit_header(&mut observed, child);
    let (seal, close) = pair(&policy);
    let input = NativeGrades {
        scope: close.scope,
        batch: close.batch,
        control_evidence: close.control_evidence,
        grades: close.grades,
        expected_parent: chain.tip.into(),
        expected_child: observed.tip.into(),
    };
    (chain, observed, policy, seal, input)
}

#[test]
fn native_projection_uses_parent_sources_without_minting() {
    let (parent, after, p, seal, input) = views();
    let mut review = Review::new(p).unwrap();
    review.apply(Event::Seal(seal)).unwrap();
    let pre = parent.state.mainnet_supply().unwrap();
    let post = after.state.mainnet_supply().unwrap();
    assert_eq!(post.minted - pre.minted, 10_000_000);
    assert_eq!(post.reissuable, pre.reissuable - 10_000_000);
    let bytes = |chain: &Blockchain| bincode::serialize(&chain.state).unwrap();
    let original = (bytes(&parent), bytes(&after));
    let Event::Close(derived) = review.native_event(&parent, &after, input.clone()).unwrap() else {
        panic!("expected a close");
    };
    assert_eq!(derived.at, 2503);
    assert_eq!(derived.height, 3);
    assert_eq!(derived.parent, input.expected_parent);
    assert_eq!(derived.contribution_spent, 10_000_000);
    assert_eq!(
        (derived.fresh, derived.recycled),
        (pre.never_issued, pre.reissuable)
    );
    let out = review.apply_native(&parent, &after, input.clone()).unwrap();
    assert_eq!(out.projected_units, 2_000_000);
    let capacity = pre.never_issued * 77 / 378_000_000 + pre.reissuable * 77 / 378_000_000;
    assert_eq!(
        out.contribution_remaining,
        EmissionPartition::from_emission(capacity, None).slice(EmissionRole::Contribution)
            - 12_000_000
    );
    assert!(review.apply_native(&parent, &after, input).is_err());
    assert_eq!(original, (bytes(&parent), bytes(&after)));
    assert_eq!(after.state.mainnet_supply(), Some(post));
    for payee in out.by_payee.keys() {
        assert!(after.state.get_account(&Address(*payee)).is_none());
    }
}

#[test]
fn native_projection_rejects_uncommitted_spend_drift() {
    let (parent, mut after, p, seal, input) = views();
    let mut review = Review::new(p).unwrap();
    let anchor = review.apply(Event::Seal(seal)).unwrap().anchor;
    let root = after.state.state_root_material();
    assert!(
        after
            .state
            .emission_ledger
            .charge(EmissionRole::Contribution, 1)
    );
    assert_eq!(after.state.state_root_material(), root);
    let error = review.apply_native(&parent, &after, input).unwrap_err();
    assert_eq!(error.to_string(), "contribution debit mismatch");
    assert_eq!(review.anchor(), anchor);
}

#[test]
fn native_projection_rejects_bad_identity_and_stale_state() {
    let (parent, after, p, seal, input) = views();
    let mut review = Review::new(p).unwrap();
    let anchor = review.apply(Event::Seal(seal)).unwrap().anchor;
    let mut bad = input.clone();
    bad.expected_child = [1; 32];
    assert!(review.apply_native(&parent, &after, bad).is_err());
    let mut bad = input.clone();
    bad.expected_parent = [2; 32];
    assert!(review.apply_native(&parent, &after, bad).is_err());
    let mut foreign = parent.clone();
    foreign
        .state
        .genesis_emission_config
        .as_mut()
        .unwrap()
        .chain_id = "888".into();
    assert!(
        review
            .apply_native(&foreign, &after, input.clone())
            .is_err()
    );
    let mut stale = after.clone();
    stale.state.state_root.0[0] ^= 1;
    assert!(review.apply_native(&parent, &stale, input.clone()).is_err());
    let mut corrupt = after.clone();
    corrupt.state.supply_authorized_minting += 1;
    assert!(
        review
            .apply_native(&parent, &corrupt, input.clone())
            .is_err()
    );
    let mut stale = parent.clone();
    stale.state.open_emission_block(4);
    assert!(review.apply_native(&stale, &after, input.clone()).is_err());
    assert_eq!(review.anchor(), anchor);
    let mut wrong = Review::new(Policy {
        genesis: [77; 32],
        ..p
    })
    .unwrap();
    let mut bad = input;
    bad.scope = wrong.policy.scope().unwrap();
    assert_eq!(
        wrong
            .apply_native(&parent, &after, bad)
            .unwrap_err()
            .to_string(),
        "unexpected native block"
    );
}

#[test]
fn native_projection_journal_matches_memory_and_refuses_replay() {
    let (parent, after, p, seal, input) = views();
    let mut review = Review::new(p).unwrap();
    review.apply(Event::Seal(seal.clone())).unwrap();
    let expected = review.apply_native(&parent, &after, input.clone()).unwrap();
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("native-review");
    let mut journal = Journal::create(&path, p).unwrap();
    journal.append(Event::Seal(seal)).unwrap();
    let before = std::fs::read(&path).unwrap();
    let mut bad = input.clone();
    bad.control_evidence = [0; 32];
    assert!(journal.append_native(&parent, &after, bad).is_err());
    assert_eq!(std::fs::read(&path).unwrap(), before);
    assert_eq!(
        journal
            .append_native(&parent, &after, input.clone())
            .unwrap(),
        expected
    );
    drop(journal);
    let mut reopened = Journal::open(&path, p, expected.anchor).unwrap();
    assert!(reopened.append_native(&parent, &after, input).is_err());
    assert_eq!(reopened.anchor(), expected.anchor);
}

#[test]
fn native_projection_binds_the_exact_child_even_for_equal_balances() {
    let (parent, after, p, seal, mut input) = views();
    let mut review = Review::new(p).unwrap();
    let mut alternative = Review::new(p).unwrap();
    review.apply(Event::Seal(seal.clone())).unwrap();
    let initial = alternative.apply(Event::Seal(seal)).unwrap().anchor;
    let first = review.apply_native(&parent, &after, input.clone()).unwrap();

    let mut sibling = parent.clone();
    sibling.state = after.state.clone();
    let mut block = after.last_block().unwrap().clone();
    block
        .metadata
        .insert("fixture".into(), "different block".into());
    commit_header(&mut sibling, block);
    assert_ne!(after.tip, sibling.tip);
    assert_eq!(after.state.state_root, sibling.state.state_root);
    assert!(
        alternative
            .apply_native(&parent, &sibling, input.clone())
            .is_err()
    );
    assert_eq!(alternative.anchor(), initial);
    input.expected_child = sibling.tip.into();
    let second = alternative.apply_native(&parent, &sibling, input).unwrap();
    assert_eq!(first.projected_units, second.projected_units);
    assert_eq!(first.by_payee, second.by_payee);
    assert_ne!(first.anchor, second.anchor);
}
