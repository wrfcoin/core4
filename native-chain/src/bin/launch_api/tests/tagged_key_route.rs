//! Post-quantum hybrid account routes (`pq_hybrid_sig_v1`, Stage 2D):
//! status read (`GET /accounts/{address}/tagged-key`), upgrade admission
//! (`POST /accounts/tagged-key/upgrade`), and `/transactions/submit`
//! enforcement (classical switch-off + `tagged_key_auth` hybrid spends for
//! upgraded and native `addr_v2` accounts).
//!
//! Each test runs in its own child process (`isolated_chain_domain`), so the
//! process-wide feature overlay it installs cannot leak into other tests.
use super::*;

#[cfg(test)]
mod tests {
    use super::*;
    use wrfcoin_shared_protocol::accounts::tagged_key::{
        TAGGED_KEY_AUTH_MEMBER, TaggedKeySpendProofWire, TaggedKeyUpgradePayload, apply_upgrade,
        spend_proof_from_tx_data, tagged_debit_message, upgrade_current_auth_message_with_domain,
        upgrade_new_pop_message_with_domain,
    };
    use wrfcoin_shared_protocol::blockchain::transaction::transparent_transfer_authorization_message;
    use wrfcoin_shared_protocol::crypto::agility::{
        CryptoSuiteId, MlDsa65KeyPair, TaggedPublicKey, TaggedSignature, WRFCOIN_MLDSA_CONTEXT,
    };
    use wrfcoin_shared_protocol::crypto::chain_binding::{
        ChainIdentity, ConsensusFeature, refresh_feature_schedule_extensions,
    };

    const TO: &str = "0x2222222222222222222222222222222222222222";

    fn owner_ed_key() -> PrivateKey {
        PrivateKey::from_bytes(&[0x5A; 32]).unwrap()
    }

    fn owner_address() -> wrfcoin_shared_protocol::common::types::Address {
        wrfcoin_shared_protocol::common::types::Address::from_public_key(
            &PublicKey::from_private_key(&owner_ed_key()),
        )
    }

    fn hybrid_pair(tag_byte: u8) -> (PrivateKey, MlDsa65KeyPair, TaggedPublicKey) {
        let ed_sk = PrivateKey::from_bytes(&[tag_byte; 32]).unwrap();
        let ed_pk = PublicKey::from_private_key(&ed_sk);
        let pq_kp = MlDsa65KeyPair::from_seed([tag_byte.wrapping_add(1); 32]);
        let mut raw = Vec::with_capacity(32 + pq_kp.public_key.as_bytes().len());
        raw.extend_from_slice(ed_pk.as_bytes());
        raw.extend_from_slice(pq_kp.public_key.as_bytes());
        let tagged_pk = TaggedPublicKey::new(CryptoSuiteId::HybridEd25519MlDsa65, raw).unwrap();
        (ed_sk, pq_kp, tagged_pk)
    }

    fn sign_hybrid65(ed_sk: &PrivateKey, pq_kp: &MlDsa65KeyPair, msg: &[u8]) -> TaggedSignature {
        let ed_sig = ed_sk.sign(msg);
        let pq_sig = pq_kp
            .secret_key
            .sign_with_context_and_rnd(msg, WRFCOIN_MLDSA_CONTEXT, [0u8; 32])
            .unwrap();
        let mut raw = Vec::with_capacity(64 + pq_sig.as_bytes().len());
        raw.extend_from_slice(&ed_sig.as_bytes());
        raw.extend_from_slice(pq_sig.as_bytes());
        TaggedSignature::new(CryptoSuiteId::HybridEd25519MlDsa65, raw).unwrap()
    }

    fn classical_to_hybrid_upgrade(
        corrupt: bool,
    ) -> (TaggedKeyUpgradePayload, MlDsa65KeyPair, TaggedPublicKey) {
        let ed_sk = owner_ed_key();
        let ed_pk = PublicKey::from_private_key(&ed_sk);
        let account = owner_address();
        let (_, pq_kp, new_pk) = hybrid_pair(0x5A);

        let id = ChainIdentity::active();
        let auth_msg = upgrade_current_auth_message_with_domain(
            &id.chain_id,
            &id.network_id,
            &account,
            0,
            CryptoSuiteId::Ed25519,
            &new_pk,
        );
        let mut current_sig = ed_sk.sign(&auth_msg).to_hex();
        if corrupt {
            current_sig = current_sig.chars().rev().collect();
        }
        let pop_msg = upgrade_new_pop_message_with_domain(
            &id.chain_id,
            &id.network_id,
            &account,
            0,
            &new_pk,
        );
        let pop_sig = sign_hybrid65(&ed_sk, &pq_kp, &pop_msg);

        (
            TaggedKeyUpgradePayload {
                account: account.to_string(),
                nonce: 0,
                new_public_key: new_pk.to_hex(),
                current_auth_public_key: ed_pk.to_hex(),
                current_auth_signature: current_sig,
                new_key_pop_signature: pop_sig.to_hex(),
            },
            pq_kp,
            new_pk,
        )
    }

    fn station(owner_address: String) -> wrfcoin_shared_protocol::station_registry::WeatherStation {
        use wrfcoin_shared_protocol::station_registry::{
            ContributionProvenanceClass, DataQualityTier, StationLocation, WeatherStation,
        };
        WeatherStation {
            station_id: "synthetic-owner".into(),
            owner_address,
            location: StationLocation {
                latitude: 0.0,
                longitude: 0.0,
                elevation_meters: None,
            },
            hardware_model: "fixture".into(),
            calibration_date: None,
            is_active: true,
            reputation_score: 0,
            data_quality_tier: DataQualityTier::Unverified,
            provenance_class: ContributionProvenanceClass::Synthetic,
            ring_public_key: None,
        }
    }

    fn bearer() -> (&'static str, String) {
        ("Authorization", format!("Bearer {TEST_CONTRIBUTOR_TOKEN}")) // secret-leak-ok: synthetic test bearer only.
    }

    fn activate() {
        refresh_feature_schedule_extensions(vec![
            (ConsensusFeature::AccountAuthorizationDispatch.name().to_string(), 0),
            (ConsensusFeature::CryptoAgilityV1.name().to_string(), 1),
            (ConsensusFeature::PqHybridSigV1.name().to_string(), 1),
        ]);
    }

    #[actix_web::test]
    async fn inactive_feature_reports_status_and_refuses_upgrade_and_spend() {
        const NAME: &str = "tests::tagged_key_route::tests::inactive_feature_reports_status_and_refuses_upgrade_and_spend";
        if crate::helpers::test_env::isolated_chain_domain(
            NAME,
            "777",
            "testnet",
            "0x2727272727272727272727272727272727272727",
            "none",
        ) {
            return;
        }
        let server = test_state(None);
        server
            .blockchain
            .write()
            .await
            .state
            .register_weather_station(station(owner_address().to_string()))
            .unwrap();
        let app = test::init_service(test_app(server.clone())).await;

        let status = test::call_service(
            &app,
            test::TestRequest::get()
                .uri(&format!("/accounts/{}/tagged-key", owner_address()))
                .to_request(),
        )
        .await;
        assert_eq!(status.status(), StatusCode::OK);
        let body: serde_json::Value = test::read_body_json(status).await;
        assert_eq!(body["data"]["feature_active_at_next_height"], false, "{body}");
        assert_eq!(body["data"]["upgraded"], false);
        assert_eq!(body["data"]["classical_disabled"], false);
        assert_eq!(body["data"]["next_nonce"], 0);

        let (upgrade_payload, pq_sk, new_pk) = classical_to_hybrid_upgrade(false);
        let unauth = test::call_service(
            &app,
            test::TestRequest::post()
                .uri("/accounts/tagged-key/upgrade")
                .set_json(&upgrade_payload)
                .to_request(),
        )
        .await;
        assert_eq!(unauth.status(), StatusCode::UNAUTHORIZED);

        let inactive = test::call_service(
            &app,
            test::TestRequest::post()
                .uri("/accounts/tagged-key/upgrade")
                .insert_header(bearer())
                .set_json(&upgrade_payload)
                .to_request(),
        )
        .await;
        assert_eq!(inactive.status(), StatusCode::SERVICE_UNAVAILABLE);

        let from = owner_address().to_string();
        let inner = transparent_transfer_authorization_message(&from, TO, 10, 0);
        let debit = tagged_debit_message(CryptoSuiteId::HybridEd25519MlDsa65, &inner);
        let sig = sign_hybrid65(&owner_ed_key(), &pq_sk, &debit);
        let spend_inactive = test::call_service(
            &app,
            test::TestRequest::post()
                .uri("/transactions/submit")
                .insert_header(bearer())
                .set_json(json!({
                    "from": from,
                    "to": TO,
                    "amount": 10,
                    "nonce": "0",
                    "transparent_opt_out": true,
                    TAGGED_KEY_AUTH_MEMBER: TaggedKeySpendProofWire {
                        public_key: new_pk.to_hex(),
                        signature: sig.to_hex(),
                    },
                }))
                .to_request(),
        )
        .await;
        assert_eq!(spend_inactive.status(), StatusCode::SERVICE_UNAVAILABLE);
        assert!(server.mempool.read().await.get_all_transactions().is_empty());
    }

    #[actix_web::test]
    async fn active_feature_admits_valid_upgrade_and_refuses_forged() {
        const NAME: &str = "tests::tagged_key_route::tests::active_feature_admits_valid_upgrade_and_refuses_forged";
        if crate::helpers::test_env::isolated_chain_domain(
            NAME,
            "777",
            "testnet",
            "0x2727272727272727272727272727272727272727",
            "none",
        ) {
            return;
        }
        activate();
        let server = test_state(None);
        server
            .blockchain
            .write()
            .await
            .state
            .register_weather_station(station(TO.to_string()))
            .unwrap();
        let app = test::init_service(test_app(server.clone())).await;

        let (forged_payload, _, _) = classical_to_hybrid_upgrade(true);
        let forged = test::call_service(
            &app,
            test::TestRequest::post()
                .uri("/accounts/tagged-key/upgrade")
                .insert_header(bearer())
                .set_json(&forged_payload)
                .to_request(),
        )
        .await;
        assert_eq!(forged.status(), StatusCode::BAD_REQUEST);
        let body: serde_json::Value = test::read_body_json(forged).await;
        assert!(body.to_string().contains("TAGGED_KEY_UPGRADE_REJECTED"), "{body}");
        assert!(server.mempool.read().await.get_all_transactions().is_empty());

        let (valid_payload, _, _) = classical_to_hybrid_upgrade(false);
        let ok = test::call_service(
            &app,
            test::TestRequest::post()
                .uri("/accounts/tagged-key/upgrade")
                .insert_header(bearer())
                .set_json(&valid_payload)
                .to_request(),
        )
        .await;
        let status = ok.status();
        let body: serde_json::Value = test::read_body_json(ok).await;
        assert_eq!(status, StatusCode::ACCEPTED, "{body}");
        assert_eq!(body["data"]["suite_tag"], 16);
        let pending = server.mempool.read().await.get_all_transactions();
        assert_eq!(pending.len(), 1);
        assert_eq!(pending[0].tx_type, TransactionType::TaggedKeyUpgrade);
    }

    #[actix_web::test]
    async fn registered_owner_refuses_first_upgrade_but_can_rotate_an_existing_key() {
        const NAME: &str = "tests::tagged_key_route::tests::registered_owner_refuses_first_upgrade_but_can_rotate_an_existing_key";
        if crate::helpers::test_env::isolated_chain_domain(
            NAME,
            "777",
            "testnet",
            "0x2727272727272727272727272727272727272727",
            "none",
        ) {
            return;
        }
        activate();
        let server = test_state(None);
        let account = owner_address();
        let alias = format!("wrf{}", hex::encode_upper(account.as_bytes()));
        server
            .blockchain
            .write()
            .await
            .state
            .register_weather_station(station(alias))
            .unwrap();
        let app = test::init_service(test_app(server.clone())).await;
        let (first, current_pq, current_pk) = classical_to_hybrid_upgrade(false);
        let post = |payload: &TaggedKeyUpgradePayload| {
            test::TestRequest::post()
                .uri("/accounts/tagged-key/upgrade")
                .insert_header(bearer())
                .set_json(payload)
                .to_request()
        };
        let refused = test::call_service(&app, post(&first)).await;
        assert_eq!(refused.status(), StatusCode::CONFLICT);
        let body: serde_json::Value = test::read_body_json(refused).await;
        assert!(body.to_string().contains("TAGGED_KEY_UPGRADE_STATION_OWNER"), "{body}");
        assert!(server.mempool.read().await.get_all_transactions().is_empty());

        // Model a previously upgraded account in the committed state.
        let id = ChainIdentity::active();
        {
            let mut chain = server.blockchain.write().await;
            assert!(!chain.state.authorization_declarations.contains_key(&account));
            apply_upgrade(
                &mut chain.state.authorization_declarations,
                &first,
                1,
                &id.chain_id,
                &id.network_id,
            )
            .unwrap();
        }
        let (next_ed, next_pq, next_pk) = hybrid_pair(0x61);
        let auth = upgrade_current_auth_message_with_domain(
            &id.chain_id,
            &id.network_id,
            &account,
            1,
            current_pk.suite(),
            &next_pk,
        );
        let pop = upgrade_new_pop_message_with_domain(
            &id.chain_id,
            &id.network_id,
            &account,
            1,
            &next_pk,
        );
        let rotation = TaggedKeyUpgradePayload {
            account: account.to_string(),
            nonce: 1,
            new_public_key: next_pk.to_hex(),
            current_auth_public_key: current_pk.to_hex(),
            current_auth_signature: sign_hybrid65(&owner_ed_key(), &current_pq, &auth).to_hex(),
            new_key_pop_signature: sign_hybrid65(&next_ed, &next_pq, &pop).to_hex(),
        };
        let admitted = test::call_service(&app, post(&rotation)).await;
        let status = admitted.status();
        let body: serde_json::Value = test::read_body_json(admitted).await;
        assert_eq!(status, StatusCode::ACCEPTED, "{body}");
        assert_eq!(body["data"]["nonce"], 1);
        let pending = server.mempool.read().await.get_all_transactions();
        assert_eq!(pending.len(), 1);
        assert_eq!(pending[0].tx_type, TransactionType::TaggedKeyUpgrade);
    }

    #[actix_web::test]
    async fn upgraded_account_refuses_classical_send_and_admits_hybrid_send() {
        const NAME: &str = "tests::tagged_key_route::tests::upgraded_account_refuses_classical_send_and_admits_hybrid_send";
        if crate::helpers::test_env::isolated_chain_domain(
            NAME,
            "777",
            "testnet",
            "0x2727272727272727272727272727272727272727",
            "none",
        ) {
            return;
        }
        activate();
        let server = test_state(None);
        let (upgrade_payload, pq_sk, new_pk) = classical_to_hybrid_upgrade(false);
        {
            let mut chain = server.blockchain.write().await;
            chain.state.create_account(
                owner_address(),
                wrfcoin_shared_protocol::common::types::Balance::new(1_000),
            );
            let id = ChainIdentity::active();
            apply_upgrade(
                &mut chain.state.authorization_declarations,
                &upgrade_payload,
                1,
                &id.chain_id,
                &id.network_id,
            )
            .unwrap();
        }
        let app = test::init_service(test_app(server.clone())).await;

        let status = test::call_service(
            &app,
            test::TestRequest::get()
                .uri(&format!("/accounts/{}/tagged-key", owner_address()))
                .to_request(),
        )
        .await;
        assert_eq!(status.status(), StatusCode::OK);
        let status_body: serde_json::Value = test::read_body_json(status).await;
        assert_eq!(status_body["data"]["upgraded"], true, "{status_body}");
        assert_eq!(status_body["data"]["suite_tag"], 16);
        assert_eq!(status_body["data"]["classical_disabled"], true);
        assert_eq!(status_body["data"]["next_nonce"], 1);
        assert_eq!(status_body["data"]["key_id"], hex::encode(new_pk.key_id().as_bytes()));

        let from = owner_address().to_string();
        let inner = transparent_transfer_authorization_message(&from, TO, 10, 0);
        let ed_sig = owner_ed_key().sign(&inner).to_hex();

        // Owner Condition #1: classical Ed25519 send is refused immediately.
        let classical = test::call_service(
            &app,
            test::TestRequest::post()
                .uri("/transactions/submit")
                .insert_header(bearer())
                .set_json(json!({
                    "from": from,
                    "to": TO,
                    "amount": 10,
                    "nonce": "0",
                    "transparent_opt_out": true,
                    "auth_pubkey": PublicKey::from_private_key(&owner_ed_key()).to_hex(),
                    "auth_signature": ed_sig,
                }))
                .to_request(),
        )
        .await;
        assert_eq!(classical.status(), StatusCode::BAD_REQUEST);
        let c_body: serde_json::Value = test::read_body_json(classical).await;
        assert!(c_body.to_string().contains("TAGGED_KEY_REQUIRED"), "{c_body}");
        assert!(server.mempool.read().await.get_all_transactions().is_empty());

        // Tampered ML-DSA half is refused.
        let debit = tagged_debit_message(CryptoSuiteId::HybridEd25519MlDsa65, &inner);
        let good_sig = sign_hybrid65(&owner_ed_key(), &pq_sk, &debit);
        let mut bad_bytes = good_sig.to_tagged_bytes();
        bad_bytes[1 + 64 + 10] ^= 0x01;
        let bad_resp = test::call_service(
            &app,
            test::TestRequest::post()
                .uri("/transactions/submit")
                .insert_header(bearer())
                .set_json(json!({
                    "from": from,
                    "to": TO,
                    "amount": 10,
                    "nonce": "0",
                    "transparent_opt_out": true,
                    TAGGED_KEY_AUTH_MEMBER: TaggedKeySpendProofWire {
                        public_key: new_pk.to_hex(),
                        signature: hex::encode(&bad_bytes),
                    },
                }))
                .to_request(),
        )
        .await;
        assert_eq!(bad_resp.status(), StatusCode::BAD_REQUEST);
        assert!(server.mempool.read().await.get_all_transactions().is_empty());

        // Valid hybrid PQ spend is admitted with `tagged_key_auth` intact.
        let ok = test::call_service(
            &app,
            test::TestRequest::post()
                .uri("/transactions/submit")
                .insert_header(bearer())
                .set_json(json!({
                    "from": from,
                    "to": TO,
                    "amount": 10,
                    "nonce": "0",
                    "transparent_opt_out": true,
                    TAGGED_KEY_AUTH_MEMBER: TaggedKeySpendProofWire {
                        public_key: new_pk.to_hex(),
                        signature: good_sig.to_hex(),
                    },
                }))
                .to_request(),
        )
        .await;
        let ok_status = ok.status();
        let ok_body: serde_json::Value = test::read_body_json(ok).await;
        assert_eq!(ok_status, StatusCode::ACCEPTED, "{ok_body}");
        let pending = server.mempool.read().await.get_all_transactions();
        assert_eq!(pending.len(), 1);
        assert_eq!(pending[0].tx_type, TransactionType::Transfer);
        let embedded = spend_proof_from_tx_data(pending[0].data.as_deref()).unwrap();
        assert_eq!(embedded.public_key, new_pk.to_hex());
        assert_eq!(embedded.signature, good_sig.to_hex());
    }

    #[actix_web::test]
    async fn native_addr_v2_hybrid_account_spends_without_prior_upgrade() {
        const NAME: &str = "tests::tagged_key_route::tests::native_addr_v2_hybrid_account_spends_without_prior_upgrade";
        if crate::helpers::test_env::isolated_chain_domain(
            NAME,
            "777",
            "testnet",
            "0x2727272727272727272727272727272727272727",
            "none",
        ) {
            return;
        }
        activate();
        let (ed_sk, pq_sk, new_pk) = hybrid_pair(0x7B);
        let addr_v2 = new_pk.derive_address_v2();
        let server = test_state(None);
        {
            let mut chain = server.blockchain.write().await;
            chain.state.create_account(
                addr_v2,
                wrfcoin_shared_protocol::common::types::Balance::new(1_000),
            );
        }
        let app = test::init_service(test_app(server.clone())).await;
        let from = addr_v2.to_string();
        let inner = transparent_transfer_authorization_message(&from, TO, 25, 0);
        let debit = tagged_debit_message(CryptoSuiteId::HybridEd25519MlDsa65, &inner);
        let sig = sign_hybrid65(&ed_sk, &pq_sk, &debit);

        let ok = test::call_service(
            &app,
            test::TestRequest::post()
                .uri("/transactions/submit")
                .insert_header(bearer())
                .set_json(json!({
                    "from": from,
                    "to": TO,
                    "amount": 25,
                    "nonce": "0",
                    "transparent_opt_out": true,
                    TAGGED_KEY_AUTH_MEMBER: TaggedKeySpendProofWire {
                        public_key: new_pk.to_hex(),
                        signature: sig.to_hex(),
                    },
                }))
                .to_request(),
        )
        .await;
        let status = ok.status();
        let body: serde_json::Value = test::read_body_json(ok).await;
        assert_eq!(status, StatusCode::ACCEPTED, "{body}");
        assert_eq!(server.mempool.read().await.get_all_transactions().len(), 1);
    }
}
