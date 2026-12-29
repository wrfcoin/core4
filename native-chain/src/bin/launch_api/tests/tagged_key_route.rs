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

    fn activate_owner_guard() {
        use ConsensusFeature::*;
        refresh_feature_schedule_extensions(vec![
            (AccountAuthorizationDispatch.name().to_string(), 0),
            (CryptoAgilityV1.name().to_string(), 1),
            (PqHybridSigV1.name().to_string(), 1),
            (StationOwnerConsent.name().to_string(), 1),
            (StationOwnerUpgradeGuardV1.name().to_string(), 1),
        ]);
    }

    #[cfg(feature = "p2p")]
    #[actix_web::test]
    async fn owner_guard_rechecks_http_and_gossip_on_parent_change() {
        const NAME: &str = "tests::tagged_key_route::tests::owner_guard_rechecks_http_and_gossip_on_parent_change";
        if crate::helpers::test_env::isolated_chain_domain(
            NAME, "777", "testnet", "0x2727272727272727272727272727272727272727", "none",
        ) { return; }
        use crate::p2p_events::{GossipIngest, ingest_gossiped_transaction_with_chain_commits};
        use wrfcoin_shared_protocol::{config::settings::Config, mempool::pool::Mempool};
        activate_owner_guard();
        let server = test_state(None);
        let (payload, _, _) = classical_to_hybrid_upgrade(false);
        let sender = owner_address().to_string();
        let submit = || crate::helpers::enqueue_protocol_transaction_with_nonce(
            server.clone(), TransactionType::TaggedKeyUpgrade, &sender,
            serde_json::to_value(&payload).unwrap(), 0,
        );
        submit().await.unwrap();
        let tx = server.mempool.read().await.get_all_transactions()[0].as_ref().clone();
        server.mempool.write().await.remove_transaction(&tx.id.unwrap());
        let gossip = |chain: &wrfcoin_shared_protocol::blockchain::chain::Blockchain| {
            let mut pool = Mempool::new(&Config::default());
            ingest_gossiped_transaction_with_chain_commits(
                &mut pool, tx.clone(), &chain.state.signing_keys, Some(chain.height),
                &|id| chain.state.pending_commits.contains_key(id), Some(chain),
            )
        };
        let prefilter = |chain: &wrfcoin_shared_protocol::blockchain::chain::Blockchain| {
            crate::p2p_events::admissible_gossip_txs(&chain.state, chain.height, vec![tx.clone()])
        };
        assert_eq!(prefilter(&*server.blockchain.read().await).len(), 1);
        assert_eq!(gossip(&*server.blockchain.read().await), GossipIngest::Admitted);
        let mut owned = station(sender.clone());
        owned.is_active = false;
        server.blockchain.write().await.state.register_weather_station(owned).unwrap();
        assert!(prefilter(&*server.blockchain.read().await).is_empty());
        // Deliberately bypass the prefilter with the previously valid switch.
        assert_eq!(gossip(&*server.blockchain.read().await), GossipIngest::Rejected);
        let err = submit().await.err().expect("stale owner switch accepted");
        assert!(err.contains("SP_STATION_OWNER_UPGRADE_REFUSED"), "{err}");
        assert_eq!(server.mempool.read().await.size(), 0);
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
    async fn owner_account_form_at_next_block() {
        const NAME: &str = "tests::tagged_key_route::tests::owner_account_form_at_next_block";
        if crate::helpers::test_env::isolated_chain_domain(
            NAME, "777", "testnet", "0x2727272727272727272727272727272727272727", "none",
        ) {
            return;
        }
        use ConsensusFeature::*;
        refresh_feature_schedule_extensions(vec![
            (AccountAuthorizationDispatch.name().to_string(), 0),
            (CryptoAgilityV1.name().to_string(), 1),
            (PqHybridSigV1.name().to_string(), 1),
            (StationOwnerUpgradeGuardV1.name().to_string(), 2),
        ]);
        let (payload, _, _) = classical_to_hybrid_upgrade(false);
        for (tip, expected) in [(0, StatusCode::ACCEPTED), (1, StatusCode::CONFLICT)] {
            let server = test_state(None);
            {
                let mut chain = server.blockchain.write().await;
                chain.height = tip;
                let alias = format!("0xwrf{}", hex::encode(owner_address().as_bytes()));
                chain.state.register_weather_station(station(alias)).unwrap();
            }
            let app = test::init_service(test_app(server.clone())).await;
            let request = test::TestRequest::post()
                .uri("/accounts/tagged-key/upgrade")
                .insert_header(bearer())
                .set_json(&payload)
                .to_request();
            let response = test::call_service(&app, request).await;
            assert_eq!(response.status(), expected);
            if expected == StatusCode::CONFLICT {
                let body: serde_json::Value = test::read_body_json(response).await;
                assert!(body.to_string().contains("TAGGED_KEY_UPGRADE_STATION_OWNER"), "{body}");
                assert!(server.mempool.read().await.get_all_transactions().is_empty());
            } else {
                assert_eq!(server.mempool.read().await.get_all_transactions().len(), 1);
            }
        }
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

    #[actix_web::test]
    async fn owner_guard_producer_peer_and_reopened_wal_share_order() {
        const NAME: &str = "tests::tagged_key_route::tests::owner_guard_producer_peer_and_reopened_wal_share_order";
        if crate::helpers::test_env::isolated_chain_domain(
            NAME,
            "owner-fixture",
            "dev",
            "0x2727272727272727272727272727272727272727",
            "none",
        ) {
            return;
        }
        use std::sync::Arc;
        use wrfcoin_native_chain::storage::Storage;
        use wrfcoin_shared_protocol::{
            blockchain::{
                state::StateTransition,
                transaction::{StationRegistrationPayload, Transaction},
            },
            config::settings::Config,
            consensus::{
                proof_of_publishing::ProofOfPublishing,
                station_registrar::{PHONE_HARDWARE_MODEL, mobile_station_id},
            },
            crypto::chain_binding::{ConsensusFeature::*, governance_before_launch},
            governance::schedule_extension::{
                install_schedule_extension_authority_for_tests,
                install_station_registrar_pin_for_tests,
            },
            mempool::pool::Mempool,
            station_registry::{ContributionProvenanceClass, DataQualityTier},
        };
        let registrar = PrivateKey::from_bytes(&[0x31; 32]).unwrap();
        let neighbor = PrivateKey::from_bytes(&[0x32; 32]).unwrap();
        let hash = "42".repeat(32);
        install_schedule_extension_authority_for_tests(
            "owner-fixture",
            "dev",
            &hash,
            vec![PublicKey::from_private_key(&neighbor).to_hex()],
        );
        install_station_registrar_pin_for_tests(
            &hash,
            vec![PublicKey::from_private_key(&registrar).to_hex()],
        );
        refresh_feature_schedule_extensions(vec![
            (AccountAuthorizationDispatch.name().to_string(), 0),
            (CryptoAgilityV1.name().to_string(), 1),
            (PqHybridSigV1.name().to_string(), 1),
            (StationOwnerConsent.name().to_string(), 1),
            (StationRegistrationNonce.name().to_string(), 1),
            (StationRegistrarKey.name().to_string(), 1),
            (StationOwnerUpgradeGuardV1.name().to_string(), 1),
            (StateRootCheckV1.name().to_string(), 1),
        ]);
        assert!(!governance_before_launch(0));
        assert!(governance_before_launch(1) && governance_before_launch(2));
        let server = test_state(None);
        let (upgrade, _, _) = classical_to_hybrid_upgrade(false);
        crate::helpers::enqueue_protocol_transaction_with_nonce(
            server.clone(),
            TransactionType::TaggedKeyUpgrade,
            &owner_address().to_string(),
            serde_json::to_value(upgrade).unwrap(),
            0,
        )
        .await
        .unwrap();
        let switch = server.mempool.read().await.get_all_transactions()[0]
            .as_ref()
            .clone();
        let phone = |key: &PrivateKey| {
            let owner = PublicKey::from_private_key(key).to_address();
            let id = mobile_station_id(&owner, 0).unwrap();
            let mut p = StationRegistrationPayload::new(
                id.clone(),
                owner,
                0.,
                0.,
                PHONE_HARDWARE_MODEL,
                DataQualityTier::Unverified,
                ContributionProvenanceClass::Real,
            )
            .with_expected_nonce(0);
            p.sign_ownership(key);
            let tx = Transaction::new_station_registration_with_domain(
                "owner-fixture",
                "dev",
                p,
                &registrar,
            );
            assert!(matches!(
                tx.station_registration_step(1),
                Some(StateTransition::ApplyStationRegistrarRegistration { .. })
            ));
            (id, tx)
        };
        let (bad_id, bad) = phone(&owner_ed_key());
        let (good_id, good) = phone(&neighbor);
        let parent = server.blockchain.read().await.clone();
        {
            let mut pool = server.mempool.write().await;
            pool.add_owner_transaction(bad.clone(), &parent).unwrap();
            pool.add_owner_transaction(good.clone(), &parent).unwrap();
        }
        let mut pop = ProofOfPublishing::new(1, 60, 0, 16);
        pop.declare_no_genesis_oracles();
        let miner = PublicKey::from_private_key(&neighbor).to_address();
        let mined = pop
            .create_next_block(server.blockchain.clone(), server.mempool.clone(), &miner)
            .await
            .unwrap();
        let produced = server.blockchain.read().await.state.clone();
        assert!(mined.transactions.iter().any(|tx| tx.id == switch.id));
        assert!(mined.transactions.iter().any(|tx| tx.id == good.id));
        assert!(!mined.transactions.iter().any(|tx| tx.id == bad.id));
        assert!(
            server
                .mempool
                .read()
                .await
                .get_transaction(&bad.id.unwrap())
                .is_none()
        );
        assert!(produced.classical_signing_disabled(&owner_address(), 1)); // secret-leak-ok: test assertion checks boolean signing flag, no secret value
        assert!(produced.station_registry.get(&bad_id).is_none());
        assert!(produced.station_owner_ledger.get(&bad_id).is_none());
        assert_eq!(produced.station_owner_ledger[&good_id].owner_nonce, 1);
        assert!(produced.station_registry.get(&good_id).is_some());

        // A peer can carry both. Keep coinbase first and present the refused
        // phone before the valid phone in both permutations.
        for first in [true, false] {
            let mut block = mined.clone();
            block
                .transactions
                .retain(|tx| tx.id != switch.id && tx.id != good.id);
            if first {
                block.transactions.push(switch.clone());
            }
            block.transactions.extend([bad.clone(), good.clone()]);
            if !first {
                block.transactions.push(switch.clone());
            }
            block.set_hash(block.calculate_hash());
            ProofOfPublishing::verify_launch_state_invariants(&parent, &block).unwrap();
            let mut follower = parent.clone();
            pop.replay_received_block_for_test_support(&mut follower, &mut block)
                .unwrap();
            assert_eq!(follower.state.state_root, produced.state_root);
            // A stale or missing cache cannot supply instructions to WAL.
            // The independent peer metadata gate must still detect mismatch.
            let extract = |b: &wrfcoin_shared_protocol::blockchain::block::Block| {
                crate::transition_extractor::extract_transitions(
                    &parent.state,
                    b,
                    b.height,
                    b.timestamp.timestamp(),
                )
            };
            let steps = extract(&block);
            let bytes = serde_json::to_vec(&steps).unwrap();
            for cache in [None, Some("[]"), Some("broken")] {
                let mut stale = block.clone();
                stale.metadata.remove("governance_transitions");
                if let Some(value) = cache {
                    stale
                        .metadata
                        .insert("governance_transitions".into(), value.into());
                }
                assert!(
                    pop.producer_metadata_mismatches(&parent.state, &stale)
                        .iter()
                        .any(|m| m.key == "governance_transitions")
                );
                assert_eq!(serde_json::to_vec(&extract(&stale)).unwrap(), bytes);
            }
            let gov = steps
                .iter()
                .position(|step| {
                    matches!(step,
                StateTransition::ProcessGovernanceTransaction{tx,..} if tx.id==switch.id)
                })
                .unwrap();
            let stations: Vec<_> = steps
                .iter()
                .enumerate()
                .filter_map(|(i, step)| match step {
                    StateTransition::ApplyStationRegistrarRegistration { station, .. } => {
                        Some((i, station.station_id.as_str()))
                    },
                    _ => None,
                })
                .collect();
            assert_eq!(stations.len(), 1);
            assert!(gov < stations[0].0);
            assert_eq!(stations[0].1, good_id.as_str());
            let dir = tempfile::tempdir().unwrap();
            let path = dir.path().join("owner.redb");
            {
                let mut db = Storage::open(&path, 100).unwrap();
                db.persist_genesis_state(&parent.state).await.unwrap();
                db.persist_block(block, steps, None).await.unwrap();
            }
            let reopened = Storage::open(&path, 100).unwrap();
            let rows: Vec<_> = reopened
                .load_wal_transitions_range(1, 1)
                .unwrap()
                .into_iter()
                .map(|(_, step)| step)
                .collect();
            assert_eq!(serde_json::to_vec(&rows).unwrap(), bytes);
            let restored = reopened.load_state().unwrap().unwrap();
            assert_eq!(restored.state.state_root, produced.state_root);
            assert_eq!(restored.state.station_owner_ledger[&good_id].owner_nonce, 1);
            assert!(!restored.state.station_owner_ledger.contains_key(&bad_id));
        }

        // The upgrade was admitted on a different parent. It must now be
        // evicted even when the new station is inactive. Keep the neighbor.
        let mut pool = Mempool::new(&Config::default());
        pool.add_owner_transaction(switch.clone(), &parent).unwrap();
        pool.add_owner_transaction(good.clone(), &parent).unwrap();
        let mut changed = parent.clone();
        let mut existing = station(owner_address().to_string());
        existing.is_active = false;
        changed.state.register_weather_station(existing).unwrap();
        changed.state.recalculate_state_root();
        let changed_chain = Arc::new(tokio::sync::RwLock::new(changed.clone()));
        let queued = Arc::new(tokio::sync::RwLock::new(pool));
        let mut engine = ProofOfPublishing::new(1, 60, 0, 16);
        engine.declare_no_genesis_oracles();
        let mut block = engine
            .create_next_block(changed_chain.clone(), queued.clone(), &miner)
            .await
            .unwrap();
        assert!(
            queued
                .read()
                .await
                .get_transaction(&switch.id.unwrap())
                .is_none()
        );
        assert!(!block.transactions.iter().any(|tx| tx.id == switch.id));
        assert!(block.transactions.iter().any(|tx| tx.id == good.id));
        let expected = changed_chain.read().await.state.state_root;
        block.transactions.push(switch);
        block.set_hash(block.calculate_hash());
        ProofOfPublishing::verify_launch_state_invariants(&changed, &block).unwrap();
        let replay = crate::transition_extractor::extract_transitions(
            &changed.state,
            &block,
            block.height,
            block.timestamp.timestamp(),
        );
        assert!(!replay.iter().any(|s| matches!(s,
            StateTransition::ProcessGovernanceTransaction { tx, .. }
                if tx.tx_type == TransactionType::TaggedKeyUpgrade)));
        changed
            .state
            .apply_transitions_batch_at_height(block.height, replay)
            .unwrap();
        changed
            .state
            .apply_block_finalization_checked(&block)
            .unwrap();
        assert_eq!(changed.state.state_root, expected);
        assert!( // secret-leak-ok: test assertion checks boolean signing flag, no secret value
            !changed
                .state
                .classical_signing_disabled(&owner_address(), 1)
        );
    }
    #[actix_web::test]
    async fn pending_recipient_switch_and_recovery_body_orders_agree() {
        const NAME: &str = "tests::tagged_key_route::tests::pending_recipient_switch_and_recovery_body_orders_agree";
        if crate::helpers::test_env::isolated_chain_domain(
            NAME, "111", "mainnet", "0x2727272727272727272727272727272727272727", "none",
        ) {
            return;
        }
        use wrfcoin_shared_protocol::{
            blockchain::{
                block::Block,
                chain::Blockchain,
                station_owner::{
                    StationOwnerRecoveryCancelPayload, StationOwnerRecoveryExecutePayload,
                    StationOwnerRecoveryFilingPayload, STATION_OWNER_RECOVERY_NOTICE_BLOCKS,
                },
                transaction::{StationOwnerActionKind, Transaction},
            },
            consensus::proof_of_publishing::ProofOfPublishing,
            governance::schedule_extension::install_schedule_extension_authority_for_tests,
        };
        activate_owner_guard();
        let governance = PrivateKey::from_bytes(&[31; 32]).unwrap();
        install_schedule_extension_authority_for_tests(
            "111", "mainnet", &"33".repeat(32), vec![PublicKey::from_private_key(&governance).to_hex()],
        );
        let original = PrivateKey::from_bytes(&[32; 32]).unwrap();
        let a = PublicKey::from_private_key(&original);
        let b = PublicKey::from_private_key(&owner_ed_key());
        let name = "synthetic-owner";
        let mut clean = Blockchain::default();
        clean.state.register_weather_station(station(a.to_address())).unwrap();
        clean.state.apply_station_owner_action(name, &a.to_address(), StationOwnerActionKind::ReportStolen, 0, 2).unwrap();
        let envelope = |value: serde_json::Value| {
            Transaction::canonical_station_owner_tx(&value.to_string(), 1_765_000_000).unwrap()
        };
        let mut filing = StationOwnerRecoveryFilingPayload::new(
            name, a.to_address(), b.to_address(), b.to_hex(), 1,
        );
        filing.sign_as_governance_with_domain("111", "mainnet", &governance);
        let unsigned = envelope(serde_json::to_value(&filing).unwrap());
        assert!(unsigned.station_owner_ledger_transition(3).is_none());
        filing.accept_with_domain("111", "mainnet", &owner_ed_key());
        let file = envelope(serde_json::to_value(&filing).unwrap());
        let mut pending = clean.clone();
        pending.state.apply_transition(file.station_owner_ledger_transition(3).unwrap()).unwrap();
        let mut cancel = StationOwnerRecoveryCancelPayload::new(name, a.to_address(), a.to_hex(), 1);
        cancel.sign_with_domain("111", "mainnet", &original);
        let cancel = envelope(serde_json::to_value(cancel).unwrap());
        let execute = envelope(serde_json::to_value(StationOwnerRecoveryExecutePayload::new(name, 1)).unwrap());
        let server = test_state(None);
        let (payload, _, _) = classical_to_hybrid_upgrade(false);
        crate::helpers::enqueue_protocol_transaction_with_nonce(
            server.clone(), TransactionType::TaggedKeyUpgrade, &owner_address().to_string(),
            serde_json::to_value(payload).unwrap(), 0,
        ).await.unwrap();
        let switch = server.mempool.read().await.get_all_transactions()[0].as_ref().clone();
        for (kind, parent, tx, h) in [
            ("file", &clean, file, 3),
            ("cancel", &pending, cancel, 4),
            ("execute", &pending, execute, 3 + STATION_OWNER_RECOVERY_NOTICE_BLOCKS),
        ] {
            assert!(tx.station_owner_ledger_transition(h).is_some());
            let mut expected = None;
            for body in [vec![switch.clone(), tx.clone()], vec![tx.clone(), switch.clone()]] {
                let block = Block::new(1, parent.tip, body, 1, h);
                let time = block.timestamp.timestamp();
                let gov = parent.state.governance_transitions_for_block(&block.transactions, h, time);
                let (mut producer, _) =
                    ProofOfPublishing::pre_reward_state_for_replay(&parent.state, &block, &gov).unwrap();
                ProofOfPublishing::verify_launch_state_invariants(parent, &block).unwrap();
                let rows = crate::transition_extractor::extract_transitions(&parent.state, &block, h, time);
                let mut peer = parent.state.clone();
                peer.apply_transitions_batch_at_height(h, rows).unwrap();
                producer.recalculate_state_root();
                assert_eq!(producer.state_root, peer.state_root, "{kind}");
                assert_eq!(peer.classical_signing_disabled(&owner_address(), h), kind == "file"); // secret-leak-ok: test assertion checks boolean signing flag, no secret value
                let entry = &peer.station_owner_ledger[name];
                assert!(entry.pending_recovery.is_none());
                assert_eq!(entry.owner_nonce, if kind == "file" { 1 } else { 2 });
                assert_eq!(entry.frozen.is_some(), kind != "execute");
                let owner = if kind == "execute" { b.to_address() } else { a.to_address() };
                assert_eq!(peer.station_registry.get(name).unwrap().owner_address, owner);
                assert_eq!(peer.first_owner_upgrade_refusal(&owner_address(), h + 1).is_some(), kind == "execute");
                if kind == "cancel" {
                    assert_eq!(peer.governance_dropped_indices_for_block(
                        std::slice::from_ref(&switch), h + 1, time,
                    ), Vec::<usize>::new());
                }
                if let Some(root) = expected { assert_eq!(peer.state_root, root, "{kind}"); }
                expected = Some(peer.state_root);
            }
        }
    }

}
