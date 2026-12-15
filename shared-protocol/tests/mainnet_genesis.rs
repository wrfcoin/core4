use wrfcoin_shared_protocol::{
    blockchain::{block::Block, state::{State, StateTransition}},
    crypto::{chain_binding::*, hash::Hash, signature::{PrivateKey, PublicKey}},
    governance::schedule_extension::*,
};

const REGISTRAR: &str = "station_registrar_keys";
const ADMISSION: &str = "bond_admission_keys";

fn test_public(i: u8) -> String {
    PublicKey::from_private_key(&PrivateKey::from_bytes(&[i; 32]).unwrap()).to_hex()
}

fn genesis() -> Block {
    let mut block = Block::new(3, Hash::default(), vec![], 1, 1);
    for (key, value) in [
        (GENESIS_CHAIN_ID_KEY, "111"), (GENESIS_NETWORK_ID_KEY, "mainnet"),
        (GENESIS_PROTOCOL_VERSION_KEY, "v2"), (GENESIS_NODE_EPOCH_KEY, "512"),
        (GENESIS_NODE_CHALLENGE_KEY, "512"),
        (GENESIS_ACTIVATION_SCHEDULE_KEY, concat!("0:v2",
            ",2:node_share_settlement",
            ",2:reward_gross_outlier_guard",
            ",2:schedule_extension",
            ",2:station_active_reward_gate",
            ",2:station_owner_actions",
            ",2:station_owner_consent",
            ",2:station_registration_nonce",
            ",2:weather_skew_block_time_allowance",
            ",2:account_authorization_dispatch",
            ",2:passkey_p256_auth",
            ",2:station_owner_slash_identity",
            ",2:verify_unit_pricing",
            ",2:passkey_bond_payout",
            ",2:security_key_spend",
            ",2:send_allowlist",
            ",2:advisory_governance",
            ",2:forecaster_key_binding",
            ",2:bond_admission_key",
            ",2:streak_replay_recipient_parity",
            ",2:attester_pay_v2",
            ",2:station_submitter_key",
            ",2:device_submission_limit",
            ",2:station_registrar_key",
            ",2:late_data_pay",
            ",2:crypto_agility_v1",
            ",2:pq_hybrid_sig_v1",
            ",2:bft_finality_v1",
        )),
    ] {
        block.metadata.insert(key.into(), value.into());
    }
    for (i, name) in [GENESIS_GOVERNANCE_KEYS_KEY, REGISTRAR, ADMISSION].iter().enumerate() {
        block.metadata.insert((*name).into(), test_public(i as u8 + 1));
    }
    block.metadata.insert("genesis_producer_keys".into(), producer_keys());
    block
}

fn producer_keys() -> String {
    let mut keys = [test_public(4), test_public(5), test_public(6)];
    keys.sort();
    keys.join(",")
}

#[test]
fn mainnet_genesis_binds_each_service_to_its_own_key() {
    let b = genesis();
    let hash = b.calculate_hash().to_hex();
    let authority = install_schedule_extension_authority_from_block1(&hash, Some(&b)).unwrap();
    assert_eq!(authority.allowlist(), &[test_public(1)]);
    assert_eq!(station_registrar_keys(&hash), vec![test_public(2)]);
    assert_eq!(bond_admission_keys(&hash), vec![test_public(3)]);
    assert!(bond_admission_keys(&"ff".repeat(32)).is_empty());
    let resolved = resolve_uncut_chain_protocol_with_schedule(
        Some(SigningProtocolVersion::V2), &ChainIdentity::new("111", "mainnet"),
        Some(&b.metadata[GENESIS_ACTIVATION_SCHEDULE_KEY]),
    ).unwrap();
    assert!(resolved.features.active(ConsensusFeature::SigningV2, 1));
    assert!(resolved.features.active(ConsensusFeature::NodeShareSettlement, 2));
    install_uncut_chain_protocol(resolved);
    let mut state = State::new();
    state.apply_transitions_batch_at_height(1, vec![StateTransition::RecordGenesisEmissionConfig {
        config: GenesisEmissionConfig::from_block(&b).unwrap(),
    }]).unwrap();
    let recorded = state.genesis_emission_config.as_ref().unwrap();
    assert_eq!(recorded.chain_id, "111");
    assert!(recorded.uses_headroom());
    assert!(state.mainnet_supply().is_some());
    state.begin_node_service_block(2, [1; 32]).unwrap();
    assert!(state.node_bond_registry.is_some());
    assert_eq!(state.issuance_committed_supply(), 0);
}

#[test]
fn mainnet_genesis_rejects_partial_and_mixed_inputs() {
    let good = genesis();
    validate_testnet_genesis(&good).unwrap();
    for key in [REGISTRAR, ADMISSION, GENESIS_GOVERNANCE_KEYS_KEY, GENESIS_ACTIVATION_SCHEDULE_KEY] {
        let mut bad = good.clone();
        bad.metadata.remove(key);
        assert!(validate_testnet_genesis(&bad).is_err(), "{key}");
    }
    let schedule = &good.metadata[GENESIS_ACTIVATION_SCHEDULE_KEY];
    for (key, value) in [
        (REGISTRAR, test_public(1)), (ADMISSION, test_public(2)),
        (GENESIS_PROTOCOL_VERSION_KEY, "v1".into()),
        (GENESIS_FAUCET_ALLOCATION_KEY, "1".into()), (GENESIS_FLAT_REWARD_KEY, "600".into()),
        (GENESIS_ACTIVATION_SCHEDULE_KEY, format!("{schedule},2:producer_turn_order_v1")),
        (GENESIS_ACTIVATION_SCHEDULE_KEY, schedule.replace("2:station_owner_actions", "3:station_owner_actions")),
    ] {
        let mut bad = good.clone();
        bad.metadata.insert(key.into(), value);
        assert!(validate_testnet_genesis(&bad).is_err(), "{key}");
    }
}

#[test]
fn mainnet_genesis_requires_explicit_v2_and_full_schedule_before_cut() {
    let id = ChainIdentity::new("111", "mainnet");
    assert!(resolve_uncut_chain_protocol_with_schedule(None, &id, None).is_err());
    assert!(resolve_uncut_chain_protocol_with_schedule(Some(SigningProtocolVersion::V2), &id, Some("0:v2")).is_err());
}

#[tokio::test]
async fn producer_share_empty_block_and_full_partial_accounting() {
    use std::sync::Arc;
    use tokio::sync::RwLock;
    use wrfcoin_shared_protocol::{
        blockchain::{chain::Blockchain, state::ContributionRewardRecord},
        common::types::{Address, Balance},
        config::settings::Config,
        consensus::{producer_set::ProducerMember, proof_of_publishing::{ProofOfPublishing, EmissionRole}},
        crypto::{signature::Signature, signer::{BlockSigner, SignerProvenance}},
        mempool::pool::Mempool,
        oracle::attestation::{AttestationRecord, AttestationSet},
        station_registry::ContributionProvenanceClass,
    };
    const NAME: &str = "producer_share_empty_block_and_full_partial_accounting";
    if std::env::var_os("WRFCOIN_SHARE_TEST_CHILD").is_none() {
        let result = std::process::Command::new(std::env::current_exe().unwrap())
            .args(["--exact", NAME, "--nocapture"])
            .env("WRFCOIN_SHARE_TEST_CHILD", "1")
            .env("WRFCOIN_CHAIN_ID", "111").env("WRFCOIN_NETWORK_ID", "mainnet")
            .output().unwrap();
        assert!(result.status.success() && String::from_utf8_lossy(&result.stdout).contains("1 passed"),
            "{}", String::from_utf8_lossy(&result.stderr));
        return;
    }
    let mut b = genesis();
    b.metadata.get_mut(GENESIS_ACTIVATION_SCHEDULE_KEY).unwrap().push_str(",2:paymaster,2:transfer_fee_burn");
    install_uncut_chain_protocol(resolve_uncut_chain_protocol_with_schedule(
        Some(SigningProtocolVersion::V2), &ChainIdentity::new("111", "mainnet"),
        Some(&b.metadata[GENESIS_ACTIVATION_SCHEDULE_KEY]),
    ).unwrap());
    let mut chain = Blockchain::default();
    let mut roster: Vec<_> = ["mango-mini", "n5-node-a", "producer-standby"].into_iter()
        .enumerate().map(|(i, id)| ProducerMember {
            producer_id: id.into(), payout_address: Address([i as u8 + 4; 20]).to_string(),
            public_key: hex::decode(test_public(i as u8 + 4)).unwrap().try_into().unwrap(),
        }).collect();
    let sponsor = Address::from_public_key(&PublicKey::from_hex(&test_public(7)).unwrap());
    roster[1].payout_address = sponsor.to_hex();
    let miner = roster[1].payout_address.clone();
    chain.state.seed_genesis_producer_set(roster).unwrap();
    chain.state.recalculate_state_root();
    let blockchain = Arc::new(RwLock::new(chain));
    let pool = Arc::new(RwLock::new(Mempool::new(&Config::default())));
    let mut pop = ProofOfPublishing::new(1, 60, u64::MAX, 10);
    pop.declare_no_genesis_oracles();
    pop.set_genesis_policy_metadata(b.metadata.into_iter().collect());
    #[derive(Debug)]
    struct TestSigner(SignerProvenance);
    impl BlockSigner for TestSigner {
        fn sign(&self, bytes: &[u8]) -> anyhow::Result<Signature> {
            Ok(PrivateKey::from_bytes(&[5; 32])?.sign(bytes))
        }
        fn public_key(&self) -> PublicKey { PublicKey::from_hex(&test_public(5)).unwrap() }
        fn provenance(&self) -> &SignerProvenance { &self.0 }
    }
    pop.set_producer_signer(Arc::new(TestSigner(SignerProvenance::EnvKey { var_name: "fixture".into() })));
    let produced = pop.create_next_block(blockchain.clone(), pool, &miner).await.unwrap();
    assert_eq!(produced.metadata[GENESIS_CHAIN_ID_KEY], "111");
    assert!(GenesisEmissionConfig::from_block(&produced).unwrap().uses_headroom());
    assert_eq!(produced.transactions[0].outputs[0].amount, 0);
    let state = &blockchain.read().await.state;
    assert_eq!(state.get_account(&sponsor).unwrap().balance.0, 8_000_000_000);
    assert_eq!(state.emission_ledger.partition().emission(), 80_000_000_000);
    assert_eq!(state.emission_ledger.spent(EmissionRole::Producer), 8_000_000_000);
    assert_eq!(state.emission_ledger.remaining(EmissionRole::Contribution), 56_000_000_000);
    prove_sponsored_send(state.clone(), &produced, sponsor);
    // Replay synthetic quorum-approved decisions against the exact opened
    // partition, without conflating payment accounting with oracle admission.
    for paid in [0, 14_000_000_000, 56_000_000_000] {
        let mut scenario = state.clone();
        let mut quorum = AttestationSet::default();
        for id in ["a", "b"] {
            quorum.add(AttestationRecord { oracle_id: id.into(), approved: true, confidence: 1.0, timestamp: 7 });
        }
        scenario.attestations.insert("sample".into(), quorum);
        if paid > 0 {
            scenario.apply_transition(StateTransition::ApplyContributionRewardDecision {
                current_block: 1,
                record: ContributionRewardRecord {
                    address: Address([9; 20]), amount: Balance::new(paid),
                    reason: "contribution:sample".into(), station_id: "synthetic".into(),
                    provenance_class: ContributionProvenanceClass::Real,
                },
            }).unwrap();
        }
        let issued = scenario.issuance_committed_supply();
        assert_eq!(issued, 8_000_000_000 + paid);
        let unused: u128 = [EmissionRole::Contribution, EmissionRole::Producer, EmissionRole::Attester,
            EmissionRole::Node, EmissionRole::Faucet].into_iter().map(|r| scenario.emission_ledger.remaining(r)).sum();
        assert_eq!(issued + unused, 80_000_000_000);
    }
}

#[test]
fn mainnet_genesis_rejects_service_keys_reused_by_any_producer() {
    let b = genesis();
    for field in [REGISTRAR, ADMISSION, GENESIS_GOVERNANCE_KEYS_KEY] {
        for key in 4..=6 {
            let mut bad = b.clone();
            bad.metadata.insert(field.into(), test_public(key));
            assert!(validate_testnet_genesis(&bad).is_err());
        }
    }
}

#[test]
fn mainnet_genesis_overrides_local_oracle_configuration() {
    use wrfcoin_shared_protocol::crypto::domain_signing::*;
    if std::env::var_os("WRFCOIN_ORACLE_CONFIG_TEST_CHILD").is_none() {
        let result = std::process::Command::new(std::env::current_exe().unwrap())
            .args(["--exact", "mainnet_genesis_overrides_local_oracle_configuration", "--nocapture"])
            .env("WRFCOIN_ORACLE_CONFIG_TEST_CHILD", "1")
            .env("WRFCOIN_CHAIN_ID", "111").env("WRFCOIN_NETWORK_ID", "mainnet")
            .env(ORACLE_GOVERNANCE_PUBKEYS_ENV, test_public(8))
            .output().unwrap();
        assert!(result.status.success() && String::from_utf8_lossy(&result.stdout).contains("1 passed"));
        return;
    }
    let b = genesis();
    install_schedule_extension_authority_from_block1(&b.calculate_hash().to_hex(), Some(&b)).unwrap();
    assert_eq!(oracle_governance_pubkeys(), vec![test_public(1)]);
    assert!(is_authorized_oracle_governance(&test_public(1)));
    assert!(!is_authorized_oracle_governance(&test_public(8)));
}

#[test]
fn fee_and_paymaster_boot_as_a_pair_only() {
    let mut b = genesis();
    let base = b.metadata[GENESIS_ACTIVATION_SCHEDULE_KEY].clone();
    let domain = ChainIdentity::new("111", "mainnet");
    for suffix in [",2:transfer_fee_burn", ",2:paymaster", ",2:paymaster,3:transfer_fee_burn",
        ",2:paymaster,2:paymaster,2:transfer_fee_burn"] {
        let raw = format!("{base}{suffix}");
        b.metadata.insert(GENESIS_ACTIVATION_SCHEDULE_KEY.into(), raw.clone());
        assert!(validate_testnet_genesis(&b).is_err());
        assert!(resolve_uncut_chain_protocol_with_schedule(Some(SigningProtocolVersion::V2), &domain, Some(&raw)).is_err());
    }
    let raw = format!("{base},2:transfer_fee_burn,2:paymaster");
    b.metadata.insert(GENESIS_ACTIVATION_SCHEDULE_KEY.into(), raw.clone());
    validate_testnet_genesis(&b).unwrap();
    let boot = resolve_uncut_chain_protocol_with_schedule(Some(SigningProtocolVersion::V2), &domain, Some(&raw)).unwrap();
    for feature in [ConsensusFeature::TransferFeeBurn, ConsensusFeature::Paymaster] {
        assert!(!boot.features.active(feature, 1));
        assert!(boot.features.active(feature, 2));
    }
}

#[test]
fn mainnet_genesis_has_no_gamification_operator_even_if_configured() {
    use wrfcoin_shared_protocol::crypto::domain_signing::*;
    const NAME: &str = "mainnet_genesis_has_no_gamification_operator_even_if_configured";
    if std::env::var_os("WRFCOIN_EMPTY_OPERATOR_TEST_CHILD").is_none() {
        let result = std::process::Command::new(std::env::current_exe().unwrap())
            .args(["--exact", NAME, "--nocapture"])
            .env("WRFCOIN_EMPTY_OPERATOR_TEST_CHILD", "1")
            .env("WRFCOIN_CHAIN_ID", "111").env("WRFCOIN_NETWORK_ID", "mainnet")
            .env(GAMIFICATION_OPERATOR_PUBKEYS_ENV, test_public(8))
            .output().unwrap();
        assert!(result.status.success() && String::from_utf8_lossy(&result.stdout).contains("1 passed"));
        return;
    }
    assert!(gamification_operator_pubkeys().is_empty());
    let mut b = genesis();
    install_schedule_extension_authority_from_block1(&b.calculate_hash().to_hex(), Some(&b)).unwrap();
    assert!(gamification_operator_pubkeys().is_empty());
    b.metadata.insert("gamification_operator_pubkeys".into(), test_public(8));
    assert!(validate_testnet_genesis(&b).is_err());
}

#[test]
fn fee_pair_requires_one_height_for_admission_and_consensus() {
    for (chain, network) in [("111", "mainnet"), ("888", "testnet")] {
        let mut ext = FeatureScheduleExtension {
            chain_id: chain.into(), network_id: network.into(), genesis_hash: "ab".repeat(32),
            sequence: 0, entries: vec![], version_steps: vec![], min_protocol_version: 3,
            release_commit: "ab".repeat(20),
        };
        let sponsor = ScheduleEntry::new("paymaster", 50_000);
        let fee = ScheduleEntry::new("transfer_fee_burn", 50_000);
        for entries in [vec![sponsor.clone()], vec![fee.clone()],
            vec![sponsor.clone(), ScheduleEntry::new("transfer_fee_burn", 50_001)]] {
            ext.entries = entries;
            assert!(check_admission_policy(&ext, Some(&ext.genesis_hash)).is_err());
            assert!(ext.check_well_formed().is_err());
        }
        ext.entries = vec![sponsor, fee];
        ext.check_well_formed().unwrap();
        check_admission_policy(&ext, Some(&ext.genesis_hash)).unwrap();
    }
}

fn prove_sponsored_send(mut state: State, block: &Block, sponsor: wrfcoin_shared_protocol::common::types::Address) {
    use wrfcoin_shared_protocol::{
        accounts::paymaster::{SponsorAuthorization, sponsored_send_authorization_message_with_domain},
        blockchain::{state::ContributionRewardRecord, transaction::{
            StationRegistrationPayload, Transaction, TransactionOutput, TransactionType, TransparentTransferPayload,
        }},
        common::types::{Address, Balance},
        consensus::{station_registrar::{mobile_station_id, PHONE_HARDWARE_MODEL}, transfer_fee::transfer_fee_at},
        oracle::attestation::{AttestationRecord, AttestationSet},
        station_registry::{ContributionProvenanceClass, DataQualityTier},
    };
    let hash = block.calculate_hash();
    install_schedule_extension_authority_from_block1(&hash.to_hex(), Some(block)).unwrap();
    assert_eq!(transfer_fee_at(1), None);
    assert_eq!(transfer_fee_at(2), Some(5_000));
    let ext = FeatureScheduleExtension {
        chain_id: "111".into(), network_id: "mainnet".into(), genesis_hash: hash.to_hex(),
        sequence: 0, entries: vec![ScheduleEntry::new("paymaster", 50_000), ScheduleEntry::new("transfer_fee_burn", 50_000)],
        version_steps: vec![], min_protocol_version: 3, release_commit: String::new(),
    };
    check_admission_policy(&ext, Some(&ext.genesis_hash)).unwrap();
    state.begin_node_service_block(2, *hash.as_bytes()).unwrap();
    let owner = PrivateKey::from_bytes(&[12; 32]).unwrap();
    let pk = PublicKey::from_private_key(&owner);
    let user = Address::from_public_key(&pk);
    let to = Address([13; 20]);
    let balance = |s: &State, a: Address| s.get_account(&a).map_or(0, |a| a.balance.0);
    let output = || TransactionOutput {
        amount: 0, address: user.to_hex(), script: "OP_TRUE".into(), nft_data: None,
    };
    let transfer = |sponsorship| {
        let mut payload = TransparentTransferPayload {
            from: user.to_hex(), to: to.to_hex(), amount: 1_000, transparent_opt_out: true,
            opt_out_audit_tag: None, auth_pubkey: None, auth_signature: None,
            authority: None, authority_signature: None, passkey_auth: None, session_key_auth: None, sponsorship,
        };
        payload.sign_authorization(&owner, 0);
        let mut tx = Transaction::new(vec![], vec![output()]);
        tx.tx_type = TransactionType::Transfer;
        tx.sender_address = user;
        tx.fee = 5_000;
        tx.data = Some(serde_json::to_string(&payload).unwrap());
        tx.set_id();
        StateTransition::ProcessGovernanceTransaction { tx, current_block: 2 }
    };
    assert_eq!(balance(&state, user), 0);
    let err = state.apply_transition(transfer(None)).unwrap_err();
    assert!(matches!(err, wrfcoin_shared_protocol::blockchain::state::StateError::AccountNotFound
        | wrfcoin_shared_protocol::blockchain::state::StateError::InsufficientSpendableBalance
        | wrfcoin_shared_protocol::blockchain::state::StateError::InsufficientBalance), "{err:?}");
    let id = mobile_station_id(&pk.to_address(), 0).unwrap();
    let mut registration = StationRegistrationPayload::new(
        id.clone(), pk.to_address(), 0.0, 0.0, PHONE_HARDWARE_MODEL,
        DataQualityTier::Unverified, ContributionProvenanceClass::Real,
    ).with_expected_nonce(0);
    registration.sign_ownership(&owner);
    registration.sign(&PrivateKey::from_bytes(&[2; 32]).unwrap());
    let mut tx = Transaction::new(vec![], vec![output()]);
    tx.tx_type = TransactionType::StationRegistration;
    tx.data = Some(serde_json::to_string(&registration).unwrap());
    tx.set_id();
    state.apply_transition(tx.station_registration_step(2).unwrap()).unwrap();
    assert_eq!(state.station_registry.get(&id).unwrap().owner_address, pk.to_address());
    assert_eq!(balance(&state, user), 0);

    // Synthetic oracle decision isolates payout and sponsorship from collection.
    let mut votes = AttestationSet::default();
    for voter in ["a", "b"] {
        votes.add(AttestationRecord { oracle_id: voter.into(), approved: true, confidence: 1.0, timestamp: 7 });
    }
    state.attestations.insert("first".into(), votes);
    state.apply_transition(StateTransition::ApplyContributionRewardDecision {
        current_block: 2, record: ContributionRewardRecord {
            address: user, amount: Balance::new(1_000), reason: "contribution:first".into(),
            station_id: id, provenance_class: ContributionProvenanceClass::Real,
        },
    }).unwrap();
    assert_eq!(balance(&state, user), 1_000);
    let mut auth = SponsorAuthorization {
        sponsor: sponsor.to_hex(), fee: 5_000, expires_at_height: 12, balance_floor: 0,
        first_send_only: true, sponsor_public_key: String::new(), signature: String::new(),
    };
    let payer = PrivateKey::from_bytes(&[7; 32]).unwrap();
    auth.sign(&payer, &user.to_hex(), &to.to_hex(), 1_000, 0);
    let foreign = sponsored_send_authorization_message_with_domain(
        "888", "testnet", &sponsor.to_hex(), &user.to_hex(), &to.to_hex(), 1_000, 0, 5_000, 12, 0, true,
    );
    let mut wrong = auth.clone();
    wrong.signature = payer.sign(&foreign).to_hex();
    assert!(wrong.verify_signature(&user.to_hex(), &to.to_hex(), 1_000, 0).is_err());
    let before = state.mainnet_supply().unwrap();
    state.apply_transition(transfer(Some(auth))).unwrap();
    assert_eq!(balance(&state, user), 0);
    assert_eq!(balance(&state, to), 1_000);
    assert_eq!(balance(&state, sponsor), 8_000_000_000 - 5_000);
    let after = state.mainnet_supply().unwrap();
    assert_eq!(after.in_existence, before.in_existence - 5_000);
    assert_eq!((after.burned, after.reissuable), (5_000, 5_000));
    state.check_supply_conservation().unwrap();
}
