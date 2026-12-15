//! `bft_finality_v1` (ordinal 44): registered, unscheduled by default,
//! behaviour-bearing (`has_behaviour = true`), and live-schedulable
//! (`schedulable = true`, Slice 3 after 6-point multi-process proof).
//! Also pins `canonical_tagged_validator_set_hash` and
//! `tagged_validators_from_producer_set`.

use rand::{SeedableRng, rngs::StdRng};
use wrfcoin_shared_protocol::blockchain::state::State;
use wrfcoin_shared_protocol::consensus::producer_set::{ProducerMember, ProducerSetChange};
use wrfcoin_shared_protocol::consensus::validator_set::{
    DEFAULT_PRODUCER_FINALITY_WEIGHT, TaggedValidatorSetEntry, canonical_tagged_validator_set_hash,
    tagged_validators_from_producer_set,
};
use wrfcoin_shared_protocol::crypto::agility::{
    CryptoSuiteId, ML_DSA_65_PUBKEY_LEN, TaggedPublicKey,
};
use wrfcoin_shared_protocol::crypto::chain_binding::{
    ConsensusFeature, FeatureSchedule, GENESIS_ACTIVATION_SCHEDULE_KEY, bft_finality_v1_active,
    feature_active,
};
use wrfcoin_shared_protocol::crypto::protocol_support::{
    KNOWN_FEATURES, boot_refused, upgrade_required_in_schedule, upgrade_required_in_schedule_with,
};
use wrfcoin_shared_protocol::crypto::signature::{PrivateKey, PublicKey};

const NAME: &str = "bft_finality_v1";

#[test]
fn feature_is_registered_at_ordinal_44_unscheduled_and_schedulable_in_slice_3() {
    let feature = ConsensusFeature::BftFinalityV1;
    assert_eq!(feature.name(), NAME);
    assert_eq!(ConsensusFeature::parse(NAME), Some(feature));
    assert_eq!(bincode::serialize(&feature).unwrap(), 44u32.to_le_bytes());
    assert_eq!(ConsensusFeature::ALL.get(44), Some(&feature));
    // `pq_hybrid_sig_v1` (45) follows `bft_finality_v1` (44).
    // `station_registrar_web_v1` (46) and `passkey_station_owner` (47) follow,
    // `weather_contract_v1` (48) follows, and `nft_mutation_v1` (49) follows; the five open-production features (50..=54) are appended last.
    assert_eq!(ConsensusFeature::ALL.len(), 55);
    assert!(feature.has_behaviour(), "Slice 2 wires launch_api runtime behaviour");
    assert_eq!(KNOWN_FEATURES.get(44), Some(&NAME));
    assert_eq!(KNOWN_FEATURES.len(), ConsensusFeature::ALL.len());

    for node in [None, Some("ab".repeat(32)), Some("cd".repeat(32))] {
        assert!(
            feature.schedulable(node.as_deref()),
            "Slice 3 flips bft_finality_v1 schedulable after 6-point multi-process proof: {node:?}"
        );
    }

    assert!(!FeatureSchedule::default().active(feature, u64::MAX));
    for height in [0, 1, 50_000, u64::MAX] {
        assert!(!feature_active(feature, height));
        assert!(!bft_finality_v1_active(height));
    }

    // Genesis schedule naming bft_finality_v1 now resolves cleanly since Slice 2
    // implements runtime behaviour (live schedule extensions remain held until Slice 3).
    let parsed = FeatureSchedule::from_genesis_metadata(vec![(
        GENESIS_ACTIVATION_SCHEDULE_KEY,
        "0:v1,50000:bft_finality_v1",
    )])
    .expect("behaviour-bearing bft_finality_v1 resolves from genesis metadata");
    assert!(!parsed.active(feature, 49_999));
    assert!(parsed.active(feature, 50_000));

    // Older binaries without bft_finality_v1 halt cleanly at activation height.
    let at = 70_000;
    assert_eq!(upgrade_required_in_schedule(&format!("0:v1,{at}:{NAME}")), None);
    let earlier: Vec<&str> = KNOWN_FEATURES.iter().copied().take(44).collect();
    assert_eq!(earlier.len(), 44);
    assert_eq!(earlier.last(), Some(&"crypto_agility_v1"));
    let halt =
        upgrade_required_in_schedule_with(&format!("0:v1,{at}:{NAME}"), &earlier).expect("halts");
    assert_eq!((halt.feature.as_str(), halt.height), (NAME, at));
    assert!(!boot_refused(&halt, at - 1));
    assert!(boot_refused(&halt, at));

    // Empty state root stays untouched.
    let mut s1 = State::new();
    let mut s2 = State::new();
    s1.recalculate_state_root();
    s2.recalculate_state_root();
    assert_eq!(s1.state_root, s2.state_root);
}

#[test]
fn tagged_validator_set_hash_is_order_independent_and_commits_to_crypto_suite() {
    let mut rng = StdRng::seed_from_u64(0xB471_0001);
    let pk0 = PublicKey::from_private_key(&PrivateKey::generate(&mut rng));
    let pk1 = PublicKey::from_private_key(&PrivateKey::generate(&mut rng));

    let t0 = TaggedPublicKey::from_ed25519(&pk0);
    let t1 = TaggedPublicKey::from_ed25519(&pk1);

    let h_ab = canonical_tagged_validator_set_hash([
        TaggedValidatorSetEntry { id: "ws", stake_weight: 100, public_key: &t0 },
        TaggedValidatorSetEntry { id: "n5", stake_weight: 100, public_key: &t1 },
    ]);
    let h_ba = canonical_tagged_validator_set_hash([
        TaggedValidatorSetEntry { id: "n5", stake_weight: 100, public_key: &t1 },
        TaggedValidatorSetEntry { id: "ws", stake_weight: 100, public_key: &t0 },
    ]);
    assert_eq!(h_ab, h_ba, "committee hash must be order-independent");

    // Upgrading ws from Ed25519 (0x01) to HybridEd25519MlDsa65 (0x10) MUST change the hash.
    let mut hybrid_bytes = pk0.as_bytes().to_vec();
    hybrid_bytes.extend(vec![0xAAu8; ML_DSA_65_PUBKEY_LEN]);
    let t0_pq = TaggedPublicKey::new(CryptoSuiteId::HybridEd25519MlDsa65, hybrid_bytes).unwrap();
    let h_pq = canonical_tagged_validator_set_hash([
        TaggedValidatorSetEntry { id: "ws", stake_weight: 100, public_key: &t0_pq },
        TaggedValidatorSetEntry { id: "n5", stake_weight: 100, public_key: &t1 },
    ]);
    assert_ne!(h_ab, h_pq, "suite upgrade must produce a distinct committee hash");

    // Producer-set derivation sorts canonically and assigns equal weight 100.
    let set = ProducerSetChange::new(
        2,
        100,
        vec![
            ProducerMember {
                producer_id: "ws".into(),
                payout_address: "0x1111111111111111111111111111111111111111".into(),
                public_key: pk0.as_bytes().try_into().unwrap(),
            },
            ProducerMember {
                producer_id: "mango".into(),
                payout_address: "0x2222222222222222222222222222222222222222".into(),
                public_key: pk1.as_bytes().try_into().unwrap(),
            },
        ],
    );
    let derived = tagged_validators_from_producer_set(&set).expect("valid producer set");
    assert_eq!(derived.len(), 2);
    assert_eq!(derived[0].0, "mango");
    assert_eq!(derived[0].1, DEFAULT_PRODUCER_FINALITY_WEIGHT);
    assert_eq!(derived[0].2, t1);
    assert_eq!(derived[1].0, "ws");
    assert_eq!(derived[1].2, t0);
}
