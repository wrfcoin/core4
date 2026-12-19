//! Privacy transaction types are refused by every node at every height (block
//! classifier and protocol sink). Transition behaviour stays byte-identical
//! (pinned separately by `tests/privacy_legacy_3413.rs`).

use super::*;
use crate::blockchain::state::{State, StateTransition};
use crate::station_registry::{StationLocation, WeatherStation};
use crate::blockchain::transaction::{
    ConfidentialTransferPayload, PrivacyLevel, RewardClaimPayload, Transaction, TransactionType,
    REWARD_CLAIM_EPOCH_BLOCKS,
};
use wrfcoin_privacy::ring_signatures::{KeyImage, MLSAGSignature, RingMember};


fn keypair() -> ([u8; 32], [u8; 32]) {
    use rand::RngCore;
    let mut wide = [0u8; 64];
    rand::rngs::OsRng.fill_bytes(&mut wide); // determinism-ok: test-only key material
    let scalar = wrfcoin_privacy::Scalar::from_bytes_mod_order_wide(&wide);
    (scalar.to_bytes(), wrfcoin_privacy::scalar_to_public_key(&scalar))
}

fn ring(n: usize) -> Vec<RingMember> {
    (0..n).map(|_| RingMember { public_key: keypair().1 }).collect()
}

/// Signs `payload` in place (v2 preimage) with `sk` over `decoys`.
fn sign_ct(payload: &mut ConfidentialTransferPayload, sk: &[u8; 32], decoys: &[RingMember]) {
    payload.ring_signature = None;
    payload.signed_message = None;
    let message = payload.authorization_message();
    let sig = MLSAGSignature::sign(&message, sk, decoys).expect("ring signature");
    payload.ring_signature = Some(hex::encode(serde_json::to_vec(&sig).unwrap()));
    payload.signed_message = Some(hex::encode(message));
}

fn ct_payload(sk: &[u8; 32], decoys: usize) -> ConfidentialTransferPayload {
    let key_image = KeyImage::generate(sk).unwrap();
    let mut payload = ConfidentialTransferPayload {
        output_commitments: vec![hex::encode(keypair().1)],
        range_proof: Some("62".repeat(32)),
        stealth_data: Some("63".repeat(32)),
        ring_signature: None,
        key_images: vec![hex::encode(key_image.to_bytes())],
        encrypted_payload: Some("64".repeat(32)),
        privacy_level: PrivacyLevel::High,
        selective_disclosures: Vec::new(),
        signed_message: None,
    };
    sign_ct(&mut payload, sk, &ring(decoys));
    payload
}

fn tx_of(kind: TransactionType, data: String) -> Transaction {
    let mut tx = Transaction::new(vec![], vec![]);
    tx.tx_type = kind;
    tx.data = Some(data);
    tx.set_id();
    tx
}

fn station(i: usize, pk: &[u8; 32]) -> WeatherStation {
    WeatherStation {
        station_id: format!("ct-v1-station-{i}"),
        owner_address: format!("owner-{i}"),
        location: StationLocation { latitude: 0.0, longitude: 0.0, elevation_meters: None }, // determinism-ok: test fixture station location
        hardware_model: "test".into(),
        calibration_date: None,
        is_active: true,
        reputation_score: 50,
        data_quality_tier: Default::default(),
        provenance_class: crate::station_registry::ContributionProvenanceClass::Real,
        ring_public_key: Some(hex::encode(pk)),
    }
}

/// State with 8 ring stations, the signer's key and the decoys.
fn reward_claim_fixture() -> (State, [u8; 32], Vec<RingMember>) {
    let mut state = State::new();
    let keys: Vec<_> = (0..8).map(|_| keypair()).collect();
    for (i, (_, pk)) in keys.iter().enumerate() {
        state.station_registry.register(station(i, pk)).unwrap();
    }
    let decoys = keys[1..].iter().map(|(_, pk)| RingMember { public_key: *pk }).collect();
    (state, keys[0].0, decoys)
}

fn reward_claim(sk: &[u8; 32], decoys: &[RingMember], height: u64, key_image_hex: String) -> RewardClaimPayload {
    let mut payload = RewardClaimPayload {
        epoch: height / REWARD_CLAIM_EPOCH_BLOCKS,
        ring_signature: String::new(),
        key_image: key_image_hex,
        amount_commitment: hex::encode(keypair().1),
        range_proof: "ff".repeat(32),
        destination: "wrf1destination".into(),
    };
    let sig = MLSAGSignature::sign(&payload.authorization_message(), sk, decoys).unwrap();
    payload.ring_signature = hex::encode(serde_json::to_vec(&sig).unwrap());
    payload
}

fn ctx_at(height: u64, empty: &FxHashSet<String>) -> BlockTxValidationCtx<'_> {
    BlockTxValidationCtx {
        native_mainnet: false,
        height,
        block_time: chrono::Utc::now().timestamp() as u64, // determinism-ok: test fixture block time, not consensus input
        check_quality: false,
        check_privacy: false,
        check_compute_fee: false,
        check_disclosure: false,
        check_tx_signatures: false,
        low_quality_quorum_commit_ids: empty,
        selective_disclosure_verifier_keys: &[],
    }
}

/// Every node's block classifier and the protocol sink refuse both types.
#[test]
fn privacy_types_refused_at_every_height() {
    let pop = ProofOfPublishing::new(1, 60, 0, 10);
    let empty = FxHashSet::default();
    let (sk, _) = keypair();
    let ct = tx_of(TransactionType::ConfidentialTransfer, serde_json::to_string(&ct_payload(&sk, 6)).unwrap());
    let (mut state, sk, decoys) = reward_claim_fixture();
    let claim = reward_claim(&sk, &decoys, 0, hex::encode(KeyImage::generate(&sk).unwrap().to_bytes()));
    let rc = tx_of(TransactionType::RewardClaim, serde_json::to_string(&claim).unwrap());
    for height in [0, 5, 53_142, 1_000_000_000] {
        for tx in [&ct, &rc] {
            let reason = pop.classify_block_transaction(&ctx_at(height, &empty), tx, 0, &mut BlockTxValidationAccumulators::default());
            assert_eq!(reason.as_deref(), Some("SP_PRIVACY_TRANSFERS_INACTIVE"), "{:?} at {height}", tx.tx_type);
        }
    }
    let root = state.state_root;
    let err = state
        .apply_transition(StateTransition::ProcessGovernanceTransaction { tx: rc.clone(), current_block: 0 })
        .expect_err("sink must refuse")
        .to_string();
    assert!(err.contains("SP_PRIVACY_TRANSFERS_INACTIVE"), "{err}");
    assert_eq!(state.state_root, root);
    assert!(state.reward_claim_key_images.is_empty());
}
