//! Compare-and-mine: `/blocks/mine` with `expected_parent` builds only on exactly that tip.
#[cfg(test)]
mod tests {
    use super::super::*;
    use crate::routes::mining::{
        MineBlockRequest, ProducerPersistTestControl, mine_block_with_persist_control,
    };
    use actix_web::HttpRequest;

    const MINER: &str = "0x2222222222222222222222222222222222222222";

    fn isolated(name: &str) -> bool {
        crate::helpers::test_env::isolated_chain_domain(
            name,
            "wrfcoin-main",
            "mainnet",
            "0x2727272727272727272727272727272727272727",
            "none",
        )
    }

    async fn fixture() -> (
        web::Data<AppState>,
        tempfile::TempDir,
        tokio::sync::mpsc::Receiver<wrfcoin_p2p::P2pCommand>,
    ) {
        let (p2p, commands) = P2pClient::for_testing_with_commands(libp2p::PeerId::random());
        let base = test_state_with_p2p(None, p2p);
        let dir = tempfile::tempdir().unwrap();
        let mut state = base.get_ref().clone();
        state.storage = Arc::new(RwLock::new(
            Storage::open(&dir.path().join("chain.redb"), 1).unwrap(),
        ));
        state
            .blockchain
            .write()
            .await
            .state
            .recalculate_state_root();
        state
            .storage
            .read()
            .await
            .persist_genesis_state(&state.blockchain.read().await.state)
            .await
            .unwrap();
        (web::Data::new(state), dir, commands)
    }

    fn request() -> HttpRequest {
        test::TestRequest::post()
            .uri("/blocks/mine")
            .insert_header(("Authorization", ["Bearer ", TEST_OPERATOR_TOKEN].concat()))
            .to_http_request()
    }

    async fn mine(
        state: &web::Data<AppState>,
        expected_parent: Option<String>,
        expected_parent_height: Option<u64>,
    ) -> (StatusCode, serde_json::Value) {
        let ctrl = ProducerPersistTestControl {
            omit_checkpoint: false,
            barrier: None,
            candidate_bytes: Arc::new(std::sync::Mutex::new(Vec::new())),
        };
        let response = mine_block_with_persist_control(
            request(),
            state.clone(),
            web::Json(MineBlockRequest {
                miner_address: MINER.into(),
                expected_parent,
                expected_parent_height,
            }),
            Some(&ctrl),
        )
        .await;
        let status = response.status();
        let body = actix_web::body::to_bytes(response.into_body())
            .await
            .unwrap();
        (status, serde_json::from_slice(&body).unwrap_or(serde_json::Value::Null))
    }

    async fn tip(state: &web::Data<AppState>) -> (u64, String) {
        let chain = state.blockchain.read().await;
        (chain.height, chain.tip.to_hex())
    }

    #[actix_web::test]
    #[serial_test::serial(upgrade_deadline)]
    async fn mines_when_the_tip_is_the_expected_parent() {
        if isolated("tests::mine_expected_parent::tests::mines_when_the_tip_is_the_expected_parent") {
            return;
        }
        let (state, _dir, _commands) = fixture().await;
        let (h0, t0) = tip(&state).await;
        let (status, _) = mine(&state, Some(t0.to_uppercase()), Some(h0)).await;
        assert_eq!(status, StatusCode::CREATED);
        let chain = state.blockchain.read().await;
        assert_eq!(chain.height, h0 + 1);
        let block = chain.blocks().get(&(h0 + 1)).unwrap();
        assert_eq!(block.prev_block_hash.to_hex(), t0, "built on exactly the expected parent");
    }

    #[actix_web::test]
    #[serial_test::serial(upgrade_deadline)]
    async fn refuses_when_the_tip_advanced_past_the_expected_parent() {
        if isolated(
            "tests::mine_expected_parent::tests::refuses_when_the_tip_advanced_past_the_expected_parent",
        ) {
            return;
        }
        let (state, _dir, mut commands) = fixture().await;
        let (_, observed) = tip(&state).await;
        // A peer block lands between the caller's read and its mine request.
        assert_eq!(mine(&state, None, None).await.0, StatusCode::CREATED);
        while commands.try_recv().is_ok() {}
        let before = tip(&state).await;
        let pool = state.mempool.read().await.transaction_ids();
        let (status, body) = mine(&state, Some(observed), None).await;
        assert_eq!(status, StatusCode::CONFLICT);
        assert_eq!(body["error"]["code"], "CONFLICT");
        assert!(body["error"]["message"].as_str().unwrap().contains("stale tip"));
        assert_eq!(tip(&state).await, before, "nothing built on the unchecked parent");
        assert_eq!(state.mempool.read().await.transaction_ids(), pool);
        assert!(commands.try_recv().is_err(), "nothing advertised");
    }

    #[actix_web::test]
    #[serial_test::serial(upgrade_deadline)]
    async fn refuses_a_same_height_replacement_of_the_expected_parent() {
        if isolated(
            "tests::mine_expected_parent::tests::refuses_a_same_height_replacement_of_the_expected_parent",
        ) {
            return;
        }
        let (state, _dir, mut commands) = fixture().await;
        let (h0, t0) = tip(&state).await;
        // The caller decided on a block the node no longer has at that height (reorged away): same height,
        // different hash.
        let mut other = hex::decode(&t0).unwrap();
        other[0] ^= 0xff;
        let (status, _) = mine(&state, Some(hex::encode(other)), Some(h0)).await;
        assert_eq!(status, StatusCode::CONFLICT);
        assert_eq!(tip(&state).await, (h0, t0.clone()));
        assert!(commands.try_recv().is_err());
        // Right hash, wrong height: also refused.
        let (status, _) = mine(&state, Some(t0.clone()), Some(h0 + 1)).await;
        assert_eq!(status, StatusCode::CONFLICT);
        assert_eq!(tip(&state).await, (h0, t0));
    }

    #[actix_web::test]
    #[serial_test::serial(upgrade_deadline)]
    async fn absent_expected_parent_keeps_todays_behaviour_and_bad_input_is_refused() {
        if isolated(
            "tests::mine_expected_parent::tests::absent_expected_parent_keeps_todays_behaviour_and_bad_input_is_refused",
        ) {
            return;
        }
        let (state, _dir, _commands) = fixture().await;
        let (h0, _) = tip(&state).await;
        for bad in ["zz", "", &"0".repeat(63), &"g".repeat(64)] {
            let (status, _) = mine(&state, Some(bad.to_string()), None).await;
            assert_eq!(status, StatusCode::BAD_REQUEST, "expected_parent {bad:?}");
        }
        assert_eq!(mine(&state, None, Some(h0)).await.0, StatusCode::BAD_REQUEST);
        assert_eq!(tip(&state).await.0, h0);
        assert_eq!(mine(&state, None, None).await.0, StatusCode::CREATED);
        assert_eq!(tip(&state).await.0, h0 + 1);
    }

    #[actix_web::test]
    async fn old_and_new_request_bodies_both_deserialize() {
        // Older callers send only miner_address; older nodes (whose struct lacks the new fields) ignore them,
        // because the request type does not deny unknown fields. Both directions, proven on the real type.
        let old: MineBlockRequest = serde_json::from_str(r#"{"miner_address":"0x22"}"#).unwrap();
        assert!(old.expected_parent.is_none() && old.expected_parent_height.is_none());
        let new: MineBlockRequest = serde_json::from_str(
            r#"{"miner_address":"0x22","expected_parent":"ab","expected_parent_height":7,"later_field":1}"#,
        )
        .unwrap();
        assert_eq!(new.expected_parent.as_deref(), Some("ab"));
        assert_eq!(new.expected_parent_height, Some(7));
        #[derive(serde::Deserialize)]
        struct OldNodeRequest {
            #[allow(dead_code)]
            miner_address: String,
        }
        assert!(serde_json::from_str::<OldNodeRequest>(
            r#"{"miner_address":"0x22","expected_parent":"ab","expected_parent_height":7}"#
        )
        .is_ok());
    }
}
