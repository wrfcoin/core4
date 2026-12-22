//! Stage 2A `pq_hybrid_sig_v1` (ordinal 45):
//! - Registered at ordinal 45, unscheduled by default, held from live scheduling
//!   (`schedulable = false`) until Stage 2B account-upgrade / block-apply wiring
//!   and crossing tests land.
//! - Older binaries without `pq_hybrid_sig_v1` halt cleanly at activation height.
//! - Strict dual-verify (`Ed25519 + ML-DSA-65` `0x10` and `Ed25519 + ML-DSA-87`
//!   `0x11`) fails closed when inactive, accepts when BOTH halves verify while
//!   active, rejects if EITHER half is tampered/stripped, and supports
//!   genesis-bound dual-authorized classical->hybrid validator key rotation.

use std::sync::Arc;

use wrfcoin_shared_protocol::crypto::agility::{
    AgilityError, CryptoSuiteId, MlDsa65KeyPair, MlDsa87KeyPair, TaggedPublicKey, TaggedSignature,
    WRFCOIN_MLDSA_CONTEXT, tagged_signing_preimage_v3,
};
use wrfcoin_shared_protocol::crypto::chain_binding::{
    ConsensusFeature, FeatureSchedule, feature_active, pq_hybrid_sig_v1_active,
};
use wrfcoin_shared_protocol::crypto::protocol_support::{
    KNOWN_FEATURES, boot_refused, upgrade_required_in_feature_schedule,
    upgrade_required_in_feature_schedule_with, upgrade_required_in_schedule,
    upgrade_required_in_schedule_with,
};
use wrfcoin_shared_protocol::crypto::rotation::{
    MIN_OVERLAP_BLOCKS, RotationError, TaggedRotationPlan, tagged_rotation_old_auth_message_v3,
    tagged_rotation_pop_message_v3,
};
use wrfcoin_shared_protocol::crypto::signature::{PrivateKey, PublicKey};
use wrfcoin_shared_protocol::crypto::signer::hybrid::{
    HybridCompositeSigner, SoftwareMlDsa65Signer, SoftwareMlDsa87Signer,
};
use wrfcoin_shared_protocol::crypto::signer::test_support::FixtureSigner;

const NAME: &str = "pq_hybrid_sig_v1";

#[test]
fn feature_is_registered_at_ordinal_45_unscheduled_and_held_in_stage_2a() {
    let feature = ConsensusFeature::PqHybridSigV1;
    assert_eq!(feature.name(), NAME);
    assert_eq!(ConsensusFeature::parse(NAME), Some(feature));
    assert_eq!(bincode::serialize(&feature).unwrap(), 45u32.to_le_bytes());
    assert_eq!(ConsensusFeature::ALL.get(45), Some(&feature));
    // `station_registrar_web_v1` (46) and `passkey_station_owner` (47) follow,
    // `weather_contract_v1` (48) follows, and `nft_mutation_v1` (49) follows; the five open-production features (50..=54) are appended last.
    assert_eq!(ConsensusFeature::ALL.len(), 56);
    assert!(feature.has_behaviour());
    assert_eq!(KNOWN_FEATURES.get(45), Some(&NAME));
    assert_eq!(KNOWN_FEATURES.len(), ConsensusFeature::ALL.len());

    // Live-schedulable as of Stage 2C-1, but remains unscheduled by default
    // until the owner signs a schedule extension.
    for node in [None, Some("ab".repeat(32)), Some("cd".repeat(32))] {
        assert!(feature.schedulable(node.as_deref()), "{node:?}");
    }

    assert!(!FeatureSchedule::default().active(feature, u64::MAX));
    for height in [0, 1, 50_000, 1_000_000, u64::MAX] {
        assert!(!feature_active(feature, height));
        assert!(!pq_hybrid_sig_v1_active(height));
    }
}

#[test]
fn older_binaries_without_pq_hybrid_sig_v1_halt_at_its_activation_height() {
    let at = 80_000;
    let schedule = FeatureSchedule::from_entries(vec![(NAME.to_string(), at)]).expect("resolves");
    assert!(schedule.active(ConsensusFeature::PqHybridSigV1, at));
    assert!(!schedule.active(ConsensusFeature::PqHybridSigV1, at - 1));
    assert_eq!(upgrade_required_in_feature_schedule(&schedule), None);
    assert_eq!(upgrade_required_in_schedule(&format!("0:v1,{at}:{NAME}")), None);

    let earlier: Vec<&str> = KNOWN_FEATURES.iter().copied().take(45).collect();
    assert_eq!(earlier.len(), 45);
    assert_eq!(earlier.last(), Some(&"bft_finality_v1"));
    let halt = upgrade_required_in_feature_schedule_with(&schedule, &earlier).expect("halts");
    assert_eq!((halt.feature.as_str(), halt.height), (NAME, at));
    let halt =
        upgrade_required_in_schedule_with(&format!("0:v1,{at}:{NAME}"), &earlier).expect("halts");
    assert_eq!((halt.feature.as_str(), halt.height), (NAME, at));
    assert!(!boot_refused(&halt, at - 1));
    assert!(boot_refused(&halt, at));
}

#[test]
fn hybrid_ed25519_mldsa65_and_mldsa87_strict_dual_verify_and_anti_stripping() {
    let genesis = [0x88u8; 32];

    // Everyday suite: HybridEd25519MlDsa65 (0x10)
    let ed_sk = PrivateKey::from_bytes(&[0x12; 32]).unwrap();
    let ed_pk = PublicKey::from_private_key(&ed_sk);
    let pq65 = MlDsa65KeyPair::from_seed([0x34; 32]);
    let hybrid_pk65 = TaggedPublicKey::from_hybrid_ed25519_mldsa65(&ed_pk, &pq65.public_key);

    let msg65 = tagged_signing_preimage_v3(
        "888",
        "testnet",
        &genesis,
        "wrfcoin.transparent_transfer.v3",
        CryptoSuiteId::HybridEd25519MlDsa65,
        b"transfer-body",
    );
    let ed_sig = ed_sk.sign(&msg65);
    let pq_sig = pq65
        .secret_key
        .sign_with_context_and_rnd(&msg65, WRFCOIN_MLDSA_CONTEXT, [0x56; 32])
        .unwrap();
    let hybrid_sig65 = TaggedSignature::from_hybrid_ed25519_mldsa65(&ed_sig, &pq_sig);

    // Pre-activation: fails closed even with a cryptographically valid hybrid sig.
    assert_eq!(
        hybrid_pk65.verify_consensus_at_height(&msg65, &hybrid_sig65, 100),
        Err(AgilityError::SuiteNotActiveYet(
            CryptoSuiteId::HybridEd25519MlDsa65
        ))
    );
    // Active: verifies cleanly.
    assert_eq!(
        hybrid_pk65.verify_consensus_with_policy(&msg65, &hybrid_sig65, true),
        Ok(())
    );
    // Stripping the ML-DSA half and replaying Ed25519 under 0x01 fails because
    // the v3 preimage commits CryptoSuiteId::HybridEd25519MlDsa65.
    let stripped_pk = TaggedPublicKey::from_ed25519(&ed_pk);
    let stripped_sig = TaggedSignature::from_ed25519(&ed_sig);
    let classical_msg = tagged_signing_preimage_v3(
        "888",
        "testnet",
        &genesis,
        "wrfcoin.transparent_transfer.v3",
        CryptoSuiteId::Ed25519,
        b"transfer-body",
    );
    assert_eq!(
        stripped_pk.verify_consensus_with_policy(&classical_msg, &stripped_sig, true),
        Err(AgilityError::VerificationFailed(CryptoSuiteId::Ed25519))
    );
    // Corrupting the Ed25519 half fails.
    let mut bad_ed = hybrid_sig65.to_tagged_bytes();
    bad_ed[1] ^= 0x01;
    let bad_ed_sig = TaggedSignature::from_tagged_bytes(&bad_ed).unwrap();
    assert_eq!(
        hybrid_pk65.verify_consensus_with_policy(&msg65, &bad_ed_sig, true),
        Err(AgilityError::VerificationFailed(
            CryptoSuiteId::HybridEd25519MlDsa65
        ))
    );
    // Corrupting the ML-DSA-65 half fails.
    let mut bad_pq = hybrid_sig65.to_tagged_bytes();
    bad_pq[1 + 64 + 10] ^= 0x01;
    let bad_pq_sig = TaggedSignature::from_tagged_bytes(&bad_pq).unwrap();
    assert_eq!(
        hybrid_pk65.verify_consensus_with_policy(&msg65, &bad_pq_sig, true),
        Err(AgilityError::VerificationFailed(
            CryptoSuiteId::HybridEd25519MlDsa65
        ))
    );

    // Conservative root suite: HybridEd25519MlDsa87 (0x11)
    let pq87 = MlDsa87KeyPair::from_seed([0x78; 32]);
    let hybrid_pk87 = TaggedPublicKey::from_hybrid_ed25519_mldsa87(&ed_pk, &pq87.public_key);
    let msg87 = tagged_signing_preimage_v3(
        "888",
        "testnet",
        &genesis,
        "wrfcoin.schedule_extension.v3",
        CryptoSuiteId::HybridEd25519MlDsa87,
        b"gov-schedule",
    );
    let ed_sig87 = ed_sk.sign(&msg87);
    let pq_sig87 = pq87
        .secret_key
        .sign_with_context_and_rnd(&msg87, WRFCOIN_MLDSA_CONTEXT, [0x9A; 32])
        .unwrap();
    let hybrid_sig87 = TaggedSignature::from_hybrid_ed25519_mldsa87(&ed_sig87, &pq_sig87);
    assert_eq!(
        hybrid_pk87.verify_consensus_with_policy(&msg87, &hybrid_sig87, true),
        Ok(())
    );
}

#[test]
fn classical_to_hybrid_rotation_v3_requires_genesis_binding_and_dual_auth() {
    let genesis = [0x42u8; 32];
    let wrong_genesis = [0x99u8; 32];

    let old_sk = PrivateKey::from_bytes(&[0x21; 32]).unwrap();
    let old_pk = TaggedPublicKey::from_ed25519(&PublicKey::from_private_key(&old_sk));

    let new_ed = Arc::new(FixtureSigner::from_private_key(
        PrivateKey::from_bytes(&[0x22; 32]).unwrap(),
        "NEW_HYBRID_ED",
    ));
    let new_pq = Arc::new(SoftwareMlDsa65Signer::from_seed([0x23; 32], "new-mldsa65"));
    let composite = HybridCompositeSigner::new(new_ed, new_pq).unwrap();
    let new_pk = composite.tagged_public_key().clone();

    let effective_height = 500;
    let old_auth_msg = tagged_rotation_old_auth_message_v3(
        "888",
        "testnet",
        &genesis,
        &old_pk,
        &new_pk,
        effective_height,
    );
    let old_auth = TaggedSignature::from_ed25519(&old_sk.sign(&old_auth_msg));

    let new_pop_msg = tagged_rotation_pop_message_v3(
        "888",
        "testnet",
        &genesis,
        &old_pk,
        &new_pk,
        effective_height,
    );
    let new_pop = composite.sign_tagged(&new_pop_msg).unwrap();

    let plan = TaggedRotationPlan {
        old: old_pk.clone(),
        new: new_pk.clone(),
        effective_height,
        overlap_blocks: MIN_OVERLAP_BLOCKS,
        proof: Some(new_pop),
    };

    // Inactive fails closed with SuiteNotActiveYet.
    assert_eq!(
        plan.validate_authorized_v3(400, "888", "testnet", &genesis, &old_auth, false),
        Err(RotationError::SuiteNotActiveYet(
            CryptoSuiteId::HybridEd25519MlDsa65
        ))
    );
    // Active succeeds with matching genesis + both old-key auth and new-key PoP.
    assert_eq!(
        plan.validate_authorized_v3(400, "888", "testnet", &genesis, &old_auth, true),
        Ok(())
    );
    // Wrong genesis hash fails closed.
    assert_eq!(
        plan.validate_authorized_v3(400, "888", "testnet", &wrong_genesis, &old_auth, true),
        Err(RotationError::OldKeyNotAuthorized)
    );
    // Forged old-key authorization fails closed.
    let rogue_sk = PrivateKey::from_bytes(&[0xEE; 32]).unwrap();
    let rogue_auth = TaggedSignature::from_ed25519(&rogue_sk.sign(&old_auth_msg));
    assert_eq!(
        plan.validate_authorized_v3(400, "888", "testnet", &genesis, &rogue_auth, true),
        Err(RotationError::OldKeyNotAuthorized)
    );
    // Downgrading hybrid back to classical is permanently forbidden.
    let downgrade = TaggedRotationPlan {
        old: new_pk.clone(),
        new: old_pk,
        effective_height: 600,
        overlap_blocks: MIN_OVERLAP_BLOCKS,
        proof: None,
    };
    assert_eq!(
        downgrade.validate_authorized_v3(500, "888", "testnet", &genesis, &old_auth, true),
        Err(RotationError::DowngradeToClassicalForbidden {
            old: CryptoSuiteId::HybridEd25519MlDsa65,
            new: CryptoSuiteId::Ed25519,
        })
    );

    // Upgrading hybrid ML-DSA-65 -> conservative hybrid ML-DSA-87 succeeds with dual hybrid auth.
    let gov_ed = Arc::new(FixtureSigner::from_private_key(
        PrivateKey::from_bytes(&[0x24; 32]).unwrap(),
        "NEW_HYBRID_ED87",
    ));
    let gov_pq = Arc::new(SoftwareMlDsa87Signer::from_seed([0x25; 32], "new-mldsa87"));
    let gov_comp = HybridCompositeSigner::new(gov_ed, gov_pq).unwrap();
    let gov_pk = gov_comp.tagged_public_key().clone();
    let old_hybrid_auth_msg = tagged_rotation_old_auth_message_v3(
        "888",
        "testnet",
        &genesis,
        &new_pk,
        &gov_pk,
        700,
    );
    let old_hybrid_auth = composite.sign_tagged(&old_hybrid_auth_msg).unwrap();
    let gov_pop_msg = tagged_rotation_pop_message_v3(
        "888",
        "testnet",
        &genesis,
        &new_pk,
        &gov_pk,
        700,
    );
    let gov_pop = gov_comp.sign_tagged(&gov_pop_msg).unwrap();
    let upgrade_to_87 = TaggedRotationPlan {
        old: new_pk,
        new: gov_pk,
        effective_height: 700,
        overlap_blocks: MIN_OVERLAP_BLOCKS,
        proof: Some(gov_pop),
    };
    assert_eq!(
        upgrade_to_87.validate_authorized_v3(600, "888", "testnet", &genesis, &old_hybrid_auth, true),
        Ok(())
    );
}
