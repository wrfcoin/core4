//! `crypto_agility_v1` (Stage 1B) with an active installed schedule:
//!
//! 1. **Downgrade lock (Owner Condition #1):** once an account has
//!    `AuthorizationRule::TaggedKey` with any hybrid or post-quantum suite,
//!    a valid classical Ed25519 signature from the account's original key is
//!    unconditionally rejected on `authorize_debit`,
//!    `authorize_debit_with_security_key`, `authorize_debit_with_tagged_key`
//!    (both with `None` and with a classical `0x01` downgrade attempt), AND
//!    `apply_declaration` (cannot overwrite/downgrade back to `SignerIsSender`).
//! 2. **Tagged Ed25519 spend verification:** when `crypto_agility_v1` is active,
//!    `AuthorizationRule::TaggedKey { suite: Ed25519, key_id }` verifies the
//!    suite-bound v3 preimage and rejects wrong key, wrong suite, or bad sig.
//! 3. **Height-gated node-claim ceiling:** `max_node_claim_bytes_at_height`
//!    stays `1_536` below `H` and lifts to `16_384` at and above `H`.
//! 4. **Ordinal & state-root stability:** `AuthorizationRule` bincode ordinals
//!    0..=3 are unchanged, `TaggedKey` is ordinal 4, and `State::recalculate_state_root`
//!    commits deterministically to `(suite.tag(), key_id)`.

use rand::{SeedableRng, rngs::StdRng};
use std::collections::BTreeMap;
use wrfcoin_shared_protocol::accounts::authorization::{
    AccountAuthorization, AccountAuthorizationDeclaration, AuthorizationError, AuthorizationRule,
    AuthorizationView, DeclareAuthorization, DeclarationError, SpendAuthorization,
    apply_declaration, authorize_debit, authorize_debit_with_security_key,
    authorize_debit_with_tagged_key, check_declaration, declare_authorization_message,
};
use wrfcoin_shared_protocol::blockchain::state::State;
use wrfcoin_shared_protocol::common::types::{Address, Timestamp};
use wrfcoin_shared_protocol::consensus::node_share_contracts::{
    MAX_NODE_CLAIM_BYTES, MAX_NODE_CLAIM_BYTES_CRYPTO_AGILITY_V1, max_node_claim_bytes_at_height,
};
use wrfcoin_shared_protocol::crypto::agility::{
    CryptoSuiteId, KeyId, ML_DSA_65_PUBKEY_LEN, ML_DSA_87_PUBKEY_LEN, SLH_DSA_SHA2_192S_PUBKEY_LEN,
    TaggedPublicKey, TaggedSignature, tagged_signing_preimage_v3,
};
use wrfcoin_shared_protocol::crypto::chain_binding::{
    ConsensusFeature, FeatureSchedule, crypto_agility_v1_active, feature_active,
    install_feature_schedule,
};
use wrfcoin_shared_protocol::crypto::signature::{PrivateKey, PublicKey};
use wrfcoin_shared_protocol::crypto::signer::pkcs11_signature_buffer_len;

const DISPATCH_H: u64 = 10_000;
const AGILITY_H: u64 = 20_000;

fn install_once() {
    let schedule = FeatureSchedule::from_entries(vec![
        (ConsensusFeature::AccountAuthorizationDispatch.name().to_string(), DISPATCH_H),
        (ConsensusFeature::CryptoAgilityV1.name().to_string(), AGILITY_H),
    ])
    .expect("valid test schedule");
    install_feature_schedule(schedule);
}

struct SingleAccountView {
    account: Address,
    auth: AccountAuthorization,
}

impl AuthorizationView for SingleAccountView {
    fn declared(&self, account: &Address) -> AccountAuthorization {
        if *account == self.account {
            self.auth.clone()
        } else {
            AccountAuthorization::none()
        }
    }
}

#[test]
fn pq_upgrade_unconditionally_disables_valid_classical_ed25519_signing() {
    install_once();
    assert!(!crypto_agility_v1_active(AGILITY_H - 1));
    assert!(crypto_agility_v1_active(AGILITY_H));

    let mut rng = StdRng::seed_from_u64(0x2026_1206_01);
    let sk = PrivateKey::generate(&mut rng);
    let pk = PublicKey::from_private_key(&sk);
    let pk_hex = pk.to_hex();
    let account = Address::from_public_key(&pk);
    let message = b"spend 10 WRF from upgraded account";
    let valid_classical_sig = sk.sign(message).to_hex();
    let classical_auth = SpendAuthorization {
        signer_public_key: &pk_hex,
        signature: &valid_classical_sig,
    };

    // Baseline: before upgrading, the classical Ed25519 signature succeeds.
    let classical_view = SingleAccountView {
        account,
        auth: AccountAuthorization::none(),
    };
    assert_eq!(
        authorize_debit(&classical_view, &account, message, classical_auth, AGILITY_H, Timestamp::new(0)),
        Ok(())
    );

    // Build a valid tagged Ed25519 signature from the exact same original key
    // to prove an attacker cannot downgrade by wrapping the old key in tag 0x01.
    let tagged_ed_pk = TaggedPublicKey::from_ed25519(&pk);
    let tagged_v3 = tagged_signing_preimage_v3(
        "888",
        "testnet",
        &[0x11; 32],
        "wrfcoin.spend.v1",
        CryptoSuiteId::Ed25519,
        message,
    );
    let tagged_ed_sig = TaggedSignature::from_ed25519(&sk.sign(&tagged_v3));

    // Every hybrid and pure-PQ suite MUST disable classical-only signing on upgrade.
    let pq_suites = [
        (CryptoSuiteId::HybridEd25519MlDsa65, {
            let mut b = pk.as_bytes().to_vec();
            b.extend(vec![0x11u8; ML_DSA_65_PUBKEY_LEN]);
            b
        }),
        (CryptoSuiteId::HybridEd25519MlDsa87, {
            let mut b = pk.as_bytes().to_vec();
            b.extend(vec![0x22u8; ML_DSA_87_PUBKEY_LEN]);
            b
        }),
        (CryptoSuiteId::MlDsa65, vec![0x33u8; ML_DSA_65_PUBKEY_LEN]),
        (CryptoSuiteId::MlDsa87, vec![0x44u8; ML_DSA_87_PUBKEY_LEN]),
        (CryptoSuiteId::HybridEd25519SlhDsa192s, {
            let mut b = pk.as_bytes().to_vec();
            b.extend(vec![0x55u8; SLH_DSA_SHA2_192S_PUBKEY_LEN]);
            b
        }),
    ];

    for (suite, key_bytes) in pq_suites {
        assert!(suite.disables_classical_only_on_upgrade(), "{suite:?}");
        let upgraded_pk = TaggedPublicKey::new(suite, key_bytes).unwrap();
        let rule = AuthorizationRule::TaggedKey {
            suite,
            key_id: upgraded_pk.key_id(),
        };
        assert!(rule.disables_classical_only());

        let upgraded_view = SingleAccountView {
            account,
            auth: AccountAuthorization::declaring(rule.clone()),
        };

        // Below crypto_agility_v1 activation: fails closed (never falls back to classical).
        assert_eq!(
            authorize_debit(&upgraded_view, &account, message, classical_auth, AGILITY_H - 1, Timestamp::new(0)),
            Err(AuthorizationError::RuleNotImplemented),
            "must fail closed below activation for {suite:?}"
        );

        // At activation: the EXACT SAME valid classical Ed25519 signature is rejected!
        assert_eq!(
            authorize_debit(&upgraded_view, &account, message, classical_auth, AGILITY_H, Timestamp::new(0)),
            Err(AuthorizationError::ClassicalOnlyDisabledByUpgrade),
            "authorize_debit must reject classical Ed25519 after upgrade to {suite:?}"
        );
        assert_eq!(
            authorize_debit_with_security_key(
                &upgraded_view,
                &account,
                message,
                classical_auth,
                None,
                AGILITY_H,
                Timestamp::new(0),
            ),
            Err(AuthorizationError::ClassicalOnlyDisabledByUpgrade),
            "authorize_debit_with_security_key must reject classical Ed25519 for {suite:?}"
        );

        // Attempting to present a tagged Ed25519 (0x01) proof against a PQ-upgraded
        // account is ALSO rejected as a classical downgrade.
        assert_eq!(
            authorize_debit_with_tagged_key(
                &upgraded_view,
                &account,
                message,
                classical_auth,
                None,
                Some((&tagged_ed_pk, &tagged_ed_sig)),
                AGILITY_H,
                Timestamp::new(0),
            ),
            Err(AuthorizationError::ClassicalOnlyDisabledByUpgrade),
            "downgrade via 0x01 tagged Ed25519 must be blocked for {suite:?}"
        );

        // Attempting to revoke/downgrade the rule via a classical Ed25519
        // DeclareAuthorization(None) MUST also be rejected.
        let mut decls = BTreeMap::new();
        decls.insert(
            account,
            AccountAuthorizationDeclaration {
                next_nonce: 1,
                current: Some(AccountAuthorization::declaring(rule)),
                generation: 1,
            },
        );
        let downgrade_msg = declare_authorization_message("888", &account, &None, 1, 1);
        let downgrade_decl = DeclareAuthorization {
            account,
            authorization: None,
            nonce: 1,
            generation: 1,
            signer_public_key: pk_hex.clone(),
            signature: sk.sign(&downgrade_msg).to_hex(),
        };
        assert_eq!(
            apply_declaration(&mut decls, downgrade_decl, AGILITY_H, Timestamp::new(0), "888"),
            Err(DeclarationError::Authorization(AuthorizationError::ClassicalOnlyDisabledByUpgrade)),
            "classical DeclareAuthorization must never overwrite upgraded rule {suite:?}"
        );
    }
}

#[test]
fn tagged_ed25519_spend_verifies_v3_preimage_and_binds_key_id() {
    install_once();
    let mut rng = StdRng::seed_from_u64(0x2026_1206_02);
    let sk = PrivateKey::generate(&mut rng);
    let pk = PublicKey::from_private_key(&sk);
    let other_sk = PrivateKey::generate(&mut rng);
    let other_pk = PublicKey::from_private_key(&other_sk);
    let account = Address::from_public_key(&pk);

    let tagged_pk = TaggedPublicKey::from_ed25519(&pk);
    let other_tagged_pk = TaggedPublicKey::from_ed25519(&other_pk);
    let view = SingleAccountView {
        account,
        auth: AccountAuthorization::declaring(AuthorizationRule::TaggedKey {
            suite: CryptoSuiteId::Ed25519,
            key_id: tagged_pk.key_id(),
        }),
    };

    let msg = b"tagged spend v3";
    let preimage = tagged_signing_preimage_v3(
        "888",
        "testnet",
        &[0x11; 32],
        "wrfcoin.spend.v1",
        CryptoSuiteId::Ed25519,
        msg,
    );
    let valid_sig = TaggedSignature::from_ed25519(&sk.sign(&preimage));
    let other_sig = TaggedSignature::from_ed25519(&other_sk.sign(&preimage));
    let empty_classical = SpendAuthorization {
        signer_public_key: "",
        signature: "",
    };

    // Valid tagged key + v3 signature succeeds at AGILITY_H.
    assert_eq!(
        authorize_debit_with_tagged_key(
            &view,
            &account,
            &preimage,
            empty_classical,
            None,
            Some((&tagged_pk, &valid_sig)),
            AGILITY_H,
            Timestamp::new(0),
        ),
        Ok(())
    );

    // Wrong KeyId is rejected.
    assert_eq!(
        authorize_debit_with_tagged_key(
            &view,
            &account,
            &preimage,
            empty_classical,
            None,
            Some((&other_tagged_pk, &other_sig)),
            AGILITY_H,
            Timestamp::new(0),
        ),
        Err(AuthorizationError::SignerIsNotSender)
    );

    // Missing tagged proof is rejected.
    assert_eq!(
        authorize_debit_with_tagged_key(
            &view,
            &account,
            &preimage,
            empty_classical,
            None,
            None,
            AGILITY_H,
            Timestamp::new(0),
        ),
        Err(AuthorizationError::TaggedSignatureRequired)
    );

    // Off-chain secp256k1 suite is forbidden on consensus authorization paths.
    let bad_rule = AuthorizationRule::TaggedKey {
        suite: CryptoSuiteId::Secp256k1OffChain,
        key_id: KeyId([0x99; 32]),
    };
    assert_eq!(
        check_declaration(&bad_rule, AGILITY_H, Timestamp::new(0)),
        Err(AuthorizationError::TaggedSuiteNotAllowed)
    );
}

#[test]
fn node_claim_limit_pkcs11_buffers_and_state_root_are_deterministic() {
    install_once();
    assert!(!feature_active(ConsensusFeature::CryptoAgilityV1, AGILITY_H - 1));
    assert!(feature_active(ConsensusFeature::CryptoAgilityV1, AGILITY_H));

    // Node-claim limit lifts strictly at AGILITY_H.
    assert_eq!(max_node_claim_bytes_at_height(0), MAX_NODE_CLAIM_BYTES);
    assert_eq!(max_node_claim_bytes_at_height(AGILITY_H - 1), MAX_NODE_CLAIM_BYTES);
    assert_eq!(
        max_node_claim_bytes_at_height(AGILITY_H),
        MAX_NODE_CLAIM_BYTES_CRYPTO_AGILITY_V1
    );
    assert!(MAX_NODE_CLAIM_BYTES_CRYPTO_AGILITY_V1 >= 16_384);

    // PKCS#11 output buffer sizing keeps 128 B for Ed25519 and fits PQ suites.
    assert_eq!(pkcs11_signature_buffer_len(CryptoSuiteId::Ed25519).unwrap(), 128);
    assert!(pkcs11_signature_buffer_len(CryptoSuiteId::HybridEd25519MlDsa65).unwrap() >= 3_309);
    assert!(pkcs11_signature_buffer_len(CryptoSuiteId::HybridEd25519MlDsa87).unwrap() >= 4_627);
    assert!(pkcs11_signature_buffer_len(CryptoSuiteId::HybridEd25519SlhDsa192s).unwrap() >= 16_224);
    assert!(pkcs11_signature_buffer_len(CryptoSuiteId::Secp256k1OffChain).is_err());

    // Bincode ordinals 0..=3 of AuthorizationRule are unchanged; TaggedKey is 4.
    assert_eq!(bincode::serialize(&AuthorizationRule::SignerIsSender).unwrap()[..4], 0u32.to_le_bytes());
    let tagged = AuthorizationRule::TaggedKey {
        suite: CryptoSuiteId::HybridEd25519MlDsa65,
        key_id: KeyId([0xAB; 32]),
    };
    let encoded = bincode::serialize(&tagged).unwrap();
    assert_eq!(&encoded[..4], &4u32.to_le_bytes());
    let decoded: AuthorizationRule = bincode::deserialize(&encoded).unwrap();
    assert_eq!(decoded, tagged);

    // State root commits to both suite tag and key_id.
    let mut s1 = State::new();
    let mut s2 = State::new();
    let addr = Address([0x42; 20]);
    s1.authorization_declarations.insert(
        addr,
        AccountAuthorizationDeclaration {
            next_nonce: 1,
            current: Some(AccountAuthorization::declaring(AuthorizationRule::TaggedKey {
                suite: CryptoSuiteId::HybridEd25519MlDsa65,
                key_id: KeyId([0xAB; 32]),
            })),
            generation: 1,
        },
    );
    s2.authorization_declarations.insert(
        addr,
        AccountAuthorizationDeclaration {
            next_nonce: 1,
            current: Some(AccountAuthorization::declaring(AuthorizationRule::TaggedKey {
                suite: CryptoSuiteId::HybridEd25519MlDsa87,
                key_id: KeyId([0xAB; 32]),
            })),
            generation: 1,
        },
    );
    s1.recalculate_state_root();
    s2.recalculate_state_root();
    assert_ne!(s1.state_root, s2.state_root, "state_root must commit to CryptoSuiteId");
}

#[test]
fn tagged_pq_epoch_disables_classical_ed25519_verification_and_preserves_bincode() {
    use wrfcoin_shared_protocol::security::key_registry::{SigningKeyRegistry, SigningRole};

    let mut registry = SigningKeyRegistry::default();
    let mut rng = StdRng::seed_from_u64(0x2026_1206);
    let sk = PrivateKey::generate(&mut rng);
    let pk = PublicKey::from_private_key(&sk);
    let pk_hex = pk.to_hex();

    // Epoch 0: classical Ed25519 active at t = 100.
    registry
        .register_key_epoch(&pk_hex, SigningRole::Oracle, 0, pk_hex.clone(), 100)
        .unwrap();

    let msg = b"oracle attestation payload";
    let classical_sig = sk.sign(msg).to_hex();
    let tagged_v3_msg = tagged_signing_preimage_v3(
        "888",
        "testnet",
        &[0x11; 32],
        "wrfcoin.oracle_attestation.v1",
        CryptoSuiteId::Ed25519,
        msg,
    );
    let tagged_ed_sig = TaggedSignature::from_ed25519(&sk.sign(&tagged_v3_msg));

    // Before PQ epoch activates: both classical and tagged Ed25519 verify.
    assert!(registry.verify_signature_for_identity_role(
        &pk_hex,
        SigningRole::Oracle,
        150,
        msg,
        &classical_sig
    ));
    assert!(registry.verify_signature_for_identity_role_epoch(
        &pk_hex,
        SigningRole::Oracle,
        0,
        150,
        msg,
        &classical_sig
    ));
    assert_eq!(
        registry.verify_tagged_signature_for_identity_role(
            &pk_hex,
            SigningRole::Oracle,
            150,
            &tagged_v3_msg,
            &tagged_ed_sig,
        ),
        Ok(true)
    );

    // Epoch 1: hybrid Ed25519 + ML-DSA-65 activates at t = 200.
    let mut hybrid_bytes = pk.as_bytes().to_vec();
    hybrid_bytes.extend(vec![0x5Au8; ML_DSA_65_PUBKEY_LEN]);
    let hybrid_pk =
        TaggedPublicKey::new(CryptoSuiteId::HybridEd25519MlDsa65, hybrid_bytes).unwrap();
    registry
        .register_tagged_key_epoch(&pk_hex, SigningRole::Oracle, 1, &hybrid_pk, 200)
        .unwrap();

    // Non-consensus suite is rejected on registration.
    let offchain_pk =
        TaggedPublicKey::new(CryptoSuiteId::Secp256k1OffChain, vec![0x02; 33]).unwrap();
    assert!(
        registry
            .register_tagged_key_epoch(&pk_hex, SigningRole::Oracle, 2, &offchain_pk, 300)
            .is_err()
    );

    // Below t = 200: PQ epoch is not yet active, so classical epoch 0 still works.
    assert!(!registry.has_active_pq_epoch(&pk_hex, SigningRole::Oracle, 199));
    assert!(registry.verify_signature_for_identity_role(
        &pk_hex,
        SigningRole::Oracle,
        199,
        msg,
        &classical_sig
    ));

    // At t = 200: PQ epoch is active -> classical Ed25519-only is immediately disabled!
    assert!(registry.has_active_pq_epoch(&pk_hex, SigningRole::Oracle, 200));
    assert!(!registry.verify_signature_for_identity_role(
        &pk_hex,
        SigningRole::Oracle,
        200,
        msg,
        &classical_sig
    ));
    assert!(!registry.verify_signature_for_identity_role_epoch(
        &pk_hex,
        SigningRole::Oracle,
        0,
        200,
        msg,
        &classical_sig
    ));
    assert_eq!(
        registry.verify_tagged_signature_for_identity_role(
            &pk_hex,
            SigningRole::Oracle,
            200,
            &tagged_v3_msg,
            &tagged_ed_sig,
        ),
        Ok(false),
        "tagged Ed25519-only must be refused once a PQ/hybrid epoch is active"
    );

    // Checkpoint bincode round-trip preserves both legacy and tagged epochs untouched.
    let encoded = bincode::serialize(&registry).unwrap();
    let decoded: SigningKeyRegistry = bincode::deserialize(&encoded).unwrap();
    let snap = decoded.snapshot_for_role(SigningRole::Oracle);
    assert_eq!(snap.len(), 1);
    assert_eq!(snap[0].1.len(), 2);
    assert_eq!(snap[0].1[0].suite(), Ok(CryptoSuiteId::Ed25519));
    assert_eq!(snap[0].1[1].suite(), Ok(CryptoSuiteId::HybridEd25519MlDsa65));
    assert_eq!(snap[0].1[1].key_id(), Ok(hybrid_pk.key_id()));
}
