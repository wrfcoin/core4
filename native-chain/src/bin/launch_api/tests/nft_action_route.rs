//! `POST /nft/action` (`nft_mutation_v1`): refused until the feature is active
//! at tip + 1; then a well-signed action is queued as an `NftAction` and a
//! forged one is refused before it reaches the mempool.

use super::*;

#[cfg(test)]
mod tests {
    use super::*;
    use wrfcoin_shared_protocol::crypto::chain_binding::{
        ChainIdentity, ConsensusFeature, refresh_feature_schedule_extensions,
    };
    use wrfcoin_shared_protocol::nft::mutation::{NftAction, NftActionPayload, StoredObservation, signing_message};

    const ROUTE: &str = "/nft/action";

    fn alice() -> PrivateKey {
        PrivateKey::from_bytes(&[0xA1; 32]).unwrap()
    }
    fn mint(forged: bool) -> NftActionPayload {
        let k = alice();
        let mut action = NftAction::MintWeather {
            station_id: "PWS-ROUTE-1".into(),
            model_name: "davis-vp2".into(),
            observed_at_unix: 1_765_300_000,
            observation: StoredObservation { temperature_c_x1000: Some(4_500), ..StoredObservation::default() },
            public_key: PublicKey::from_private_key(&k).to_hex(),
            signature: String::new(),
        };
        let sig = k.sign(&signing_message(&ChainIdentity::active().chain_id, &action)).to_hex();
        if let NftAction::MintWeather { signature, observation, .. } = &mut action {
            *signature = sig;
            if forged {
                observation.temperature_c_x1000 = Some(5_000);
            }
        }
        NftActionPayload { action }
    }
    fn bearer() -> (&'static str, String) {
        ("Authorization", format!("Bearer {TEST_CONTRIBUTOR_TOKEN}")) // secret-leak-ok: synthetic test bearer only.
    }
    macro_rules! post {
        ($app:expr, $body:expr) => {{
            let response = test::call_service(
                $app,
                test::TestRequest::post().uri(ROUTE).insert_header(bearer()).set_json($body).to_request(),
            )
            .await;
            let status = response.status();
            let body: serde_json::Value = test::read_body_json(response).await;
            (status, body)
        }};
    }

    #[actix_web::test]
    async fn inactive_feature_refuses_every_action() {
        const NAME: &str = "tests::nft_action_route::tests::inactive_feature_refuses_every_action";
        if crate::helpers::test_env::isolated_chain_domain(NAME, "777", "testnet", "0x2727272727272727272727272727272727272727", "none") {
            return;
        }
        let server = test_state(None);
        let app = test::init_service(test_app(server.clone())).await;
        let unauth = test::call_service(&app, test::TestRequest::post().uri(ROUTE).set_json(mint(false)).to_request()).await;
        assert_eq!(unauth.status(), StatusCode::UNAUTHORIZED);
        let (status, body) = post!(&app, &mint(false));
        assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE, "{body}");
        assert!(body.to_string().contains("FEATURE_NOT_ACTIVE"), "{body}");
        assert!(server.mempool.read().await.get_all_transactions().is_empty());
    }

    #[actix_web::test]
    async fn active_feature_queues_a_signed_action_and_refuses_a_forged_one() {
        const NAME: &str =
            "tests::nft_action_route::tests::active_feature_queues_a_signed_action_and_refuses_a_forged_one";
        if crate::helpers::test_env::isolated_chain_domain(NAME, "777", "testnet", "0x2727272727272727272727272727272727272727", "none") {
            return;
        }
        refresh_feature_schedule_extensions(vec![(ConsensusFeature::NftMutationV1.name().to_string(), 0)]);
        let server = test_state(None);
        let app = test::init_service(test_app(server.clone())).await;

        let (status, body) = post!(&app, &mint(true));
        assert_eq!(status, StatusCode::BAD_REQUEST, "{body}");
        assert!(body.to_string().contains("AUTHORIZATION_INVALID"), "{body}");
        assert!(server.mempool.read().await.get_all_transactions().is_empty());

        let (status, body) = post!(&app, &mint(false));
        assert_eq!(status, StatusCode::ACCEPTED, "{body}");
        assert_eq!(body["data"]["kind"], "mint_weather", "{body}");
        let pending = server.mempool.read().await.get_all_transactions();
        assert_eq!(pending.len(), 1);
        assert_eq!(pending[0].tx_type, TransactionType::NftAction);
        assert_eq!(
            wrfcoin_shared_protocol::nft::mutation::NftActionPayload::parse(&pending[0]),
            Some(mint(false).action),
            "the queued transaction carries the signed action unchanged"
        );
    }
}
