//! Normative 3-way cross-platform golden vectors for WRFCoin post-quantum
//! hybrid cryptography (`wrfcoin.pq_golden_vectors.v1`, Stage 2C-1).
//!
//! `shared-protocol/tests/fixtures/pq_golden_vectors_v1.json` is the normative
//! cross-repo contract shared by:
//! 1. `core4` (Rust portable `libcrux-ml-dsa = "=0.0.12"`),
//! 2. `frontend` (TypeScript / WASM wallet), and
//! 3. `mobile` (Flutter / Android FFI wallet).
//!
//! Binary blobs are encoded as JSON `u8` arrays (`[u8]`) so TypeScript
//! (`new Uint8Array(...)`) and Dart (`Uint8List.fromList(...)`) consume them
//! directly with zero hex-entropy secret-scanner false positives.
//!
//! Regenerate ONLY on an intentional, reviewed grammar change:
//! `WRFCOIN_REGEN_PQ_GOLDEN_VECTORS=1 cargo test -p wrfcoin-shared-protocol --test pq_golden_vectors_v1`

use std::sync::Arc;

use serde::{Deserialize, Serialize};
use sha3::{Digest, Sha3_256};
use wrfcoin_shared_protocol::accounts::tagged_key::{
    TaggedKeyUpgradePayload, apply_upgrade, tagged_debit_message,
    upgrade_current_auth_message_with_domain, upgrade_new_pop_message_with_domain,
};
use wrfcoin_shared_protocol::blockchain::transaction::{
    stake_authorization_message_with_domain,
    transparent_transfer_authorization_message_with_domain,
};
use wrfcoin_shared_protocol::common::types::Address;
use wrfcoin_shared_protocol::crypto::agility::{
    CryptoSuiteId, ML_DSA_65_SEED_DOMAIN, ML_DSA_87_SEED_DOMAIN, MlDsa65KeyPair, MlDsa87KeyPair,
    TaggedPublicKey, TaggedSignature, WRFCOIN_MLDSA_CONTEXT, derive_mldsa65_seed_from_master,
    derive_mldsa87_seed_from_master, tagged_signing_preimage_v3,
};
use wrfcoin_shared_protocol::crypto::chain_binding::{
    ConsensusFeature, FeatureSchedule, install_feature_schedule,
};
use wrfcoin_shared_protocol::crypto::signature::{PrivateKey, PublicKey};
use wrfcoin_shared_protocol::crypto::signer::hybrid::{
    SEALER_KIND_YUBIKEY_ED25519_KEK_V1, SealedPqEnvelope, YubiKeyHsmKekUnsealer,
};
use wrfcoin_shared_protocol::crypto::signer::test_support::FixtureSigner;

const FIXTURE_PATH: &str = concat!(
    env!("CARGO_MANIFEST_DIR"),
    "/tests/fixtures/pq_golden_vectors_v1.json"
);
const SCHEMA: &str = "wrfcoin.pq_golden_vectors.v1";

fn sha3_256(bytes: &[u8]) -> [u8; 32] {
    Sha3_256::digest(bytes).into()
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
struct PqGoldenVectorsV1 {
    schema: String,
    chain_id: String,
    network_id: String,
    genesis_hash: [u8; 32],
    mldsa_context: String,
    mldsa65_seed_domain: String,
    mldsa87_seed_domain: String,
    bip39_derivation: Bip39DerivationVector,
    hybrid65_v3_sign: HybridSignVector,
    hybrid87_v3_sign: HybridSignVector,
    tagged_key_upgrade: TaggedKeyUpgradeVector,
    hybrid_debit: HybridDebitVector,
    yubikey_kek_challenge: YubiKeyKekChallengeVector,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
struct Bip39DerivationVector {
    master_seed: Vec<u8>,
    ed25519_seed: [u8; 32],
    ed25519_pubkey: [u8; 32],
    classical_address: [u8; 20],
    mldsa65_seed: [u8; 32],
    mldsa87_seed: [u8; 32],
    hybrid65_tagged_pubkey_len: usize,
    hybrid65_tagged_pubkey_sha3: [u8; 32],
    hybrid65_key_id: [u8; 32],
    hybrid65_addr_v2: [u8; 20],
    hybrid87_tagged_pubkey_len: usize,
    hybrid87_tagged_pubkey_sha3: [u8; 32],
    hybrid87_key_id: [u8; 32],
    hybrid87_addr_v2: [u8; 20],
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
struct HybridSignVector {
    suite_tag: u8,
    domain: String,
    body_utf8: String,
    preimage_bytes: Vec<u8>,
    signing_rnd: [u8; 32],
    signature_len: usize,
    signature_sha3: [u8; 32],
    signature_prefix_32: [u8; 32],
    signature_suffix_32: [u8; 32],
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
struct TaggedKeyUpgradeVector {
    account: [u8; 20],
    nonce: u64,
    current_auth_message_bytes: Vec<u8>,
    new_pop_message_bytes: Vec<u8>,
    current_auth_sig_bytes: Vec<u8>,
    new_pop_sig_sha3: [u8; 32],
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
struct HybridDebitVector {
    from: [u8; 20],
    to: [u8; 20],
    amount: u64,
    nonce: u64,
    transfer_inner_bytes: Vec<u8>,
    transfer_tagged_debit_bytes: Vec<u8>,
    transfer_hybrid_sig_sha3: [u8; 32],
    stake_inner_bytes: Vec<u8>,
    stake_tagged_debit_bytes: Vec<u8>,
    stake_hybrid_sig_sha3: [u8; 32],
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
struct YubiKeyKekChallengeVector {
    suite: String,
    salt: [u8; 32],
    challenge_digest: [u8; 32],
}

fn build_vectors() -> PqGoldenVectorsV1 {
    let chain_id = "888";
    let network_id = "testnet";
    let genesis_hash = [0x88u8; 32];

    let master_seed: Vec<u8> = (0u8..64u8).map(|i| i.wrapping_mul(3).wrapping_add(1)).collect();
    let ed_seed: [u8; 32] = (0u8..32u8)
        .map(|i| i.wrapping_add(0x10))
        .collect::<Vec<_>>()
        .try_into()
        .unwrap();
    let ed_sk = PrivateKey::from_bytes(&ed_seed).unwrap();
    let ed_pk = PublicKey::from_private_key(&ed_sk);
    let classical_address = Address::from_public_key(&ed_pk);

    let mldsa65_seed = derive_mldsa65_seed_from_master(&master_seed);
    let mldsa87_seed = derive_mldsa87_seed_from_master(&master_seed);

    let kp65 = MlDsa65KeyPair::from_seed(mldsa65_seed);
    let kp87 = MlDsa87KeyPair::from_seed(mldsa87_seed);
    let hybrid65_pk = TaggedPublicKey::from_hybrid_ed25519_mldsa65(&ed_pk, &kp65.public_key);
    let hybrid87_pk = TaggedPublicKey::from_hybrid_ed25519_mldsa87(&ed_pk, &kp87.public_key);

    let hybrid65_pk_bytes = hybrid65_pk.to_tagged_bytes();
    let hybrid87_pk_bytes = hybrid87_pk.to_tagged_bytes();

    // Deterministic hybrid 0x10 & 0x11 signatures (all-zero FIPS 204 `rnd` = deterministic mode).
    let rnd = [0u8; 32];
    let domain65 = "wrfcoin.transparent_transfer.v3";
    let body65 = "wrfcoin-stage2c-golden-65";
    let preimage65 = tagged_signing_preimage_v3(
        chain_id,
        network_id,
        &genesis_hash,
        domain65,
        CryptoSuiteId::HybridEd25519MlDsa65,
        body65.as_bytes(),
    );
    let ed_sig65 = ed_sk.sign(&preimage65);
    let pq_sig65 = kp65
        .secret_key
        .sign_with_context_and_rnd(&preimage65, WRFCOIN_MLDSA_CONTEXT, rnd)
        .unwrap();
    let hybrid_sig65 = TaggedSignature::from_hybrid_ed25519_mldsa65(&ed_sig65, &pq_sig65);
    assert_eq!(
        hybrid65_pk.verify_consensus_with_policy(&preimage65, &hybrid_sig65, true),
        Ok(())
    );
    let sig65_bytes = hybrid_sig65.to_tagged_bytes();

    let domain87 = "wrfcoin.governance_root.v3";
    let body87 = "wrfcoin-stage2c-golden-87";
    let preimage87 = tagged_signing_preimage_v3(
        chain_id,
        network_id,
        &genesis_hash,
        domain87,
        CryptoSuiteId::HybridEd25519MlDsa87,
        body87.as_bytes(),
    );
    let ed_sig87 = ed_sk.sign(&preimage87);
    let pq_sig87 = kp87
        .secret_key
        .sign_with_context_and_rnd(&preimage87, WRFCOIN_MLDSA_CONTEXT, rnd)
        .unwrap();
    let hybrid_sig87 = TaggedSignature::from_hybrid_ed25519_mldsa87(&ed_sig87, &pq_sig87);
    assert_eq!(
        hybrid87_pk.verify_consensus_with_policy(&preimage87, &hybrid_sig87, true),
        Ok(())
    );
    let sig87_bytes = hybrid_sig87.to_tagged_bytes();

    // TaggedKeyUpgrade preimages + signatures (verified via real apply_upgrade).
    let upg_nonce = 0u64;
    let current_auth_msg = upgrade_current_auth_message_with_domain(
        chain_id,
        network_id,
        &classical_address,
        upg_nonce,
        CryptoSuiteId::Ed25519,
        &hybrid65_pk,
    );
    let new_pop_msg = upgrade_new_pop_message_with_domain(
        chain_id,
        network_id,
        &classical_address,
        upg_nonce,
        &hybrid65_pk,
    );
    let upg_cur_sig = ed_sk.sign(&current_auth_msg);
    let upg_pop_sig = TaggedSignature::from_hybrid_ed25519_mldsa65(
        &ed_sk.sign(&new_pop_msg),
        &kp65
            .secret_key
            .sign_with_context_and_rnd(&new_pop_msg, WRFCOIN_MLDSA_CONTEXT, rnd)
            .unwrap(),
    );
    let upg_payload = TaggedKeyUpgradePayload {
        account: classical_address.to_hex(),
        nonce: upg_nonce,
        new_public_key: hybrid65_pk.to_hex(),
        current_auth_public_key: ed_pk.to_hex(),
        current_auth_signature: upg_cur_sig.to_hex(),
        new_key_pop_signature: upg_pop_sig.to_hex(),
    };
    let mut decls = std::collections::BTreeMap::new();
    apply_upgrade(&mut decls, &upg_payload, 10_000, chain_id, network_id)
        .expect("golden upgrade payload must apply cleanly");

    // Hybrid Transfer & Stake debit preimages + deterministic signatures.
    let to = Address([0x22; 20]);
    let debit_amount = 1_250u64;
    let debit_nonce = 7u64;
    let from_hex = classical_address.to_hex();
    let to_hex = to.to_hex();
    let transfer_inner = transparent_transfer_authorization_message_with_domain(
        chain_id,
        network_id,
        &from_hex,
        &to_hex,
        debit_amount,
        debit_nonce,
    );
    let transfer_tagged = tagged_debit_message(CryptoSuiteId::HybridEd25519MlDsa65, &transfer_inner);
    let transfer_sig = TaggedSignature::from_hybrid_ed25519_mldsa65(
        &ed_sk.sign(&transfer_tagged),
        &kp65
            .secret_key
            .sign_with_context_and_rnd(&transfer_tagged, WRFCOIN_MLDSA_CONTEXT, rnd)
            .unwrap(),
    );
    assert_eq!(
        hybrid65_pk.verify_consensus_with_policy(&transfer_tagged, &transfer_sig, true),
        Ok(())
    );

    let stake_inner = stake_authorization_message_with_domain(
        chain_id,
        network_id,
        &from_hex,
        debit_amount,
        false,
        debit_nonce,
    );
    let stake_tagged = tagged_debit_message(CryptoSuiteId::HybridEd25519MlDsa65, &stake_inner);
    let stake_sig = TaggedSignature::from_hybrid_ed25519_mldsa65(
        &ed_sk.sign(&stake_tagged),
        &kp65
            .secret_key
            .sign_with_context_and_rnd(&stake_tagged, WRFCOIN_MLDSA_CONTEXT, rnd)
            .unwrap(),
    );
    assert_eq!(
        hybrid65_pk.verify_consensus_with_policy(&stake_tagged, &stake_sig, true),
        Ok(())
    );

    // YubiKey KEK challenge vector (deterministic envelope challenge digest).
    let yk = Arc::new(FixtureSigner::from_private_key(ed_sk, "GOLDEN_YK"));
    let unsealer = YubiKeyHsmKekUnsealer::new(yk);
    let salt = [0x5Au8; 32];
    let dummy_env = SealedPqEnvelope {
        version: 1,
        suite: "ml_dsa_65".into(),
        pq_public_key_hex: hex::encode(kp65.public_key.as_bytes()),
        sealer_kind: SEALER_KIND_YUBIKEY_ED25519_KEK_V1.into(),
        sealer_binding: unsealer.binding_id(),
        salt_hex: hex::encode(salt),
        nonce_hex: hex::encode([0x33u8; 12]),
        ciphertext_hex: hex::encode([0x44u8; 48]),
    };
    let challenge_digest = YubiKeyHsmKekUnsealer::challenge_digest(&dummy_env).unwrap();

    PqGoldenVectorsV1 {
        schema: SCHEMA.into(),
        chain_id: chain_id.into(),
        network_id: network_id.into(),
        genesis_hash,
        mldsa_context: String::from_utf8(WRFCOIN_MLDSA_CONTEXT.to_vec()).unwrap(),
        mldsa65_seed_domain: String::from_utf8(ML_DSA_65_SEED_DOMAIN.to_vec()).unwrap(),
        mldsa87_seed_domain: String::from_utf8(ML_DSA_87_SEED_DOMAIN.to_vec()).unwrap(),
        bip39_derivation: Bip39DerivationVector {
            master_seed,
            ed25519_seed: ed_seed,
            ed25519_pubkey: ed_pk.as_bytes().try_into().unwrap(),
            classical_address: classical_address.0,
            mldsa65_seed,
            mldsa87_seed,
            hybrid65_tagged_pubkey_len: hybrid65_pk_bytes.len(),
            hybrid65_tagged_pubkey_sha3: sha3_256(&hybrid65_pk_bytes),
            hybrid65_key_id: *hybrid65_pk.key_id().as_bytes(),
            hybrid65_addr_v2: hybrid65_pk.derive_address_v2().0,
            hybrid87_tagged_pubkey_len: hybrid87_pk_bytes.len(),
            hybrid87_tagged_pubkey_sha3: sha3_256(&hybrid87_pk_bytes),
            hybrid87_key_id: *hybrid87_pk.key_id().as_bytes(),
            hybrid87_addr_v2: hybrid87_pk.derive_address_v2().0,
        },
        hybrid65_v3_sign: HybridSignVector {
            suite_tag: CryptoSuiteId::HybridEd25519MlDsa65.tag(),
            domain: domain65.into(),
            body_utf8: body65.into(),
            preimage_bytes: preimage65,
            signing_rnd: rnd,
            signature_len: sig65_bytes.len(),
            signature_sha3: sha3_256(&sig65_bytes),
            signature_prefix_32: sig65_bytes[..32].try_into().unwrap(),
            signature_suffix_32: sig65_bytes[sig65_bytes.len() - 32..].try_into().unwrap(),
        },
        hybrid87_v3_sign: HybridSignVector {
            suite_tag: CryptoSuiteId::HybridEd25519MlDsa87.tag(),
            domain: domain87.into(),
            body_utf8: body87.into(),
            preimage_bytes: preimage87,
            signing_rnd: rnd,
            signature_len: sig87_bytes.len(),
            signature_sha3: sha3_256(&sig87_bytes),
            signature_prefix_32: sig87_bytes[..32].try_into().unwrap(),
            signature_suffix_32: sig87_bytes[sig87_bytes.len() - 32..].try_into().unwrap(),
        },
        tagged_key_upgrade: TaggedKeyUpgradeVector {
            account: classical_address.0,
            nonce: upg_nonce,
            current_auth_message_bytes: current_auth_msg,
            new_pop_message_bytes: new_pop_msg,
            current_auth_sig_bytes: upg_cur_sig.as_bytes().to_vec(),
            new_pop_sig_sha3: sha3_256(&upg_pop_sig.to_tagged_bytes()),
        },
        hybrid_debit: HybridDebitVector {
            from: classical_address.0,
            to: to.0,
            amount: debit_amount,
            nonce: debit_nonce,
            transfer_inner_bytes: transfer_inner,
            transfer_tagged_debit_bytes: transfer_tagged,
            transfer_hybrid_sig_sha3: sha3_256(&transfer_sig.to_tagged_bytes()),
            stake_inner_bytes: stake_inner,
            stake_tagged_debit_bytes: stake_tagged,
            stake_hybrid_sig_sha3: sha3_256(&stake_sig.to_tagged_bytes()),
        },
        yubikey_kek_challenge: YubiKeyKekChallengeVector {
            suite: "ml_dsa_65".into(),
            salt,
            challenge_digest,
        },
    }
}

#[test]
fn pq_golden_vectors_v1_match_normative_fixture_byte_for_byte() {
    install_feature_schedule(
        FeatureSchedule::from_entries(vec![
            (ConsensusFeature::AccountAuthorizationDispatch.name().to_string(), 1),
            (ConsensusFeature::CryptoAgilityV1.name().to_string(), 1),
            (ConsensusFeature::PqHybridSigV1.name().to_string(), 1),
        ])
        .unwrap(),
    );

    let actual = build_vectors();
    if std::env::var_os("WRFCOIN_REGEN_PQ_GOLDEN_VECTORS").is_some() {
        let pretty = serde_json::to_string_pretty(&actual).expect("serialize vectors");
        std::fs::write(FIXTURE_PATH, format!("{pretty}\n")).expect("write fixture");
        return;
    }

    let raw = std::fs::read_to_string(FIXTURE_PATH).expect(
        "missing normative fixture shared-protocol/tests/fixtures/pq_golden_vectors_v1.json",
    );
    let expected: PqGoldenVectorsV1 = serde_json::from_str(&raw).expect("parse golden fixture");
    assert_eq!(actual, expected, "PQ golden vectors drifted from normative fixture");
}
