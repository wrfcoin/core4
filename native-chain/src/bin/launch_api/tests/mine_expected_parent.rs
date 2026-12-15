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

    // ---- Route level: real JSON through the app's JSON config, and /chain/producers ----

    macro_rules! post_json {
        ($app:expr, $body:expr) => {{
            let req = test::TestRequest::post()
                .uri("/blocks/mine")
                .insert_header(("Authorization", ["Bearer ", TEST_OPERATOR_TOKEN].concat()))
                .insert_header(("Content-Type", "application/json"))
                .set_payload(String::from($body))
                .to_request();
            let resp = test::call_service($app, req).await;
            let status = resp.status();
            let bytes = test::read_body(resp).await;
            let json: serde_json::Value = serde_json::from_slice(&bytes).unwrap_or(serde_json::Value::Null);
            (status, json)
        }};
    }

    #[actix_web::test]
    #[serial_test::serial(upgrade_deadline)]
    async fn route_json_bad_heights_are_400_and_the_legacy_body_keeps_its_response_shape() {
        if isolated(
            "tests::mine_expected_parent::tests::route_json_bad_heights_are_400_and_the_legacy_body_keeps_its_response_shape",
        ) {
            return;
        }
        let (state, _dir, _commands) = fixture().await;
        let app = test::init_service(test_app(state.clone())).await;
        let (h0, t0) = tip(&state).await;
        for bad in ["-1", "\"7\"", "1.5", "18446744073709551616", "true"] {
            let body = format!(
                r#"{{"miner_address":"{MINER}","expected_parent":"{t0}","expected_parent_height":{bad}}}"#
            );
            let (status, _) = post_json!(&app, &body);
            assert_eq!(status, StatusCode::BAD_REQUEST, "expected_parent_height {bad}");
        }
        for bad in ["7", "null, \"expected_parent_height\": 3", "[1]"] {
            let body = format!(r#"{{"miner_address":"{MINER}","expected_parent":{bad}}}"#);
            let (status, _) = post_json!(&app, &body);
            assert_eq!(status, StatusCode::BAD_REQUEST, "expected_parent {bad}");
        }
        assert_eq!(tip(&state).await, (h0, t0.clone()), "no bad body built a block");
        // Explicit nulls are absent fields: today's behaviour.
        let (status, _) = post_json!(&app, &format!(r#"{{"miner_address":"{MINER}","expected_parent":null,"expected_parent_height":null}}"#));
        assert_eq!(status, StatusCode::CREATED);
        // The legacy body, exactly as callers send it today: 201 and the same three response keys.
        let (status, body) = post_json!(&app, &format!(r#"{{"miner_address":"{MINER}"}}"#));
        assert_eq!(status, StatusCode::CREATED);
        let mut keys: Vec<_> = body.as_object().unwrap().keys().cloned().collect();
        keys.sort();
        assert_eq!(keys, ["hash", "height", "transaction_count"]);
        assert_eq!(body["height"], h0 + 2);
        // The new fields through the route: right parent mines, stale parent is the stale-tip 409.
        let (h, t) = tip(&state).await;
        let (status, _) = post_json!(&app, &format!(r#"{{"miner_address":"{MINER}","expected_parent":"{t}","expected_parent_height":{h}}}"#));
        assert_eq!(status, StatusCode::CREATED);
        let (status, body) = post_json!(&app, &format!(r#"{{"miner_address":"{MINER}","expected_parent":"{t}"}}"#));
        assert_eq!(status, StatusCode::CONFLICT);
        assert_eq!(body["error"]["code"], "CONFLICT");
    }

    #[actix_web::test]
    #[serial_test::serial(upgrade_deadline)]
    async fn chain_producers_are_hash_bound_fixed_size_entries_of_the_same_blocks() {
        if isolated(
            "tests::mine_expected_parent::tests::chain_producers_are_hash_bound_fixed_size_entries_of_the_same_blocks",
        ) {
            return;
        }
        let (state, _dir, _commands) = fixture().await;
        for _ in 0..3 {
            assert_eq!(mine(&state, None, None).await.0, StatusCode::CREATED);
        }
        let app = test::init_service(test_app(state.clone())).await;
        let get = |uri: &'static str| test::TestRequest::get().uri(uri).to_request();
        let producers: serde_json::Value =
            test::call_and_read_body_json(&app, get("/chain/producers?limit=2")).await;
        let blocks: serde_json::Value =
            test::call_and_read_body_json(&app, get("/chain/blocks?limit=2")).await;
        let p = producers["data"]["blocks"].as_array().unwrap();
        let b = blocks["data"]["blocks"].as_array().unwrap();
        assert_eq!(producers["data"]["chain_height"], blocks["data"]["chain_height"]);
        assert_eq!(p.len(), 2);
        let chain = state.blockchain.read().await;
        for (entry, summary) in p.iter().zip(b) {
            let mut keys: Vec<_> = entry.as_object().unwrap().keys().cloned().collect();
            keys.sort();
            assert_eq!(keys, ["hash", "height", "prev_block_hash", "producer_pubkey"], "fixed-size entry");
            assert_eq!(entry["height"], summary["height"]);
            assert_eq!(entry["hash"], summary["hash"], "same block as /chain/blocks");
            assert_eq!(entry["prev_block_hash"], summary["prev_block_hash"]);
            let block = chain.blocks().get(&entry["height"].as_u64().unwrap()).unwrap();
            assert_eq!(entry["producer_pubkey"], hex::encode(block.producer_pubkey));
        }
        assert_eq!(p[1]["prev_block_hash"], p[0]["hash"], "oldest first, linked");
        assert_eq!(p[1]["hash"], chain.tip.to_hex());
        drop(chain);
        let one: serde_json::Value = test::call_and_read_body_json(&app, get("/chain/producers?limit=0")).await;
        assert_eq!(one["data"]["blocks"].as_array().unwrap().len(), 1, "limit clamps to at least 1");
        let all: serde_json::Value = test::call_and_read_body_json(&app, get("/chain/producers?limit=9999")).await;
        assert_eq!(all["data"]["blocks"].as_array().unwrap().len(), 3, "limit clamps; only 3 blocks exist");
    }

    #[actix_web::test]
    #[serial_test::serial(upgrade_deadline)]
    async fn chain_producers_cross_the_persisted_boundary_and_clamp_at_the_list_limit() {
        // 105 blocks, only the newest 5 in memory: the limit (100) and the persisted/in-memory seam both bite.
        let state = test_state_with_block_capacity(None, 5);
        let app = test::init_service(test_app(state.clone())).await;
        for _ in 0..105 {
            let resp = test::call_service(
                &app,
                test::TestRequest::post()
                    .uri("/blocks/mine")
                    .insert_header(("Authorization", ["Bearer ", TEST_OPERATOR_TOKEN].concat()))
                    .set_json(json!({ "miner_address": MINER }))
                    .to_request(),
            )
            .await;
            assert_eq!(resp.status(), StatusCode::CREATED);
        }
        let first_in_memory = {
            let chain = state.blockchain.read().await;
            assert_eq!(chain.height, 105);
            assert_eq!(chain.blocks().len(), 5, "only the newest 5 blocks stay in memory");
            *chain.blocks().keys().next().unwrap()
        };
        assert_eq!(first_in_memory, 101);
        let stored = state.storage.read().await.load_blocks_range(1, 105).unwrap();
        assert_eq!(stored.len(), 105);
        let expect = |h: u64| {
            let b = &stored[(h - 1) as usize];
            assert_eq!(b.height, h);
            (
                b.hash.unwrap_or_else(|| b.calculate_hash()).to_string(),
                b.prev_block_hash.to_string(),
                hex::encode(b.producer_pubkey),
            )
        };
        for (uri, lo, n) in [
            ("/chain/producers?limit=9999", 6u64, 100usize), // upper clamp: exactly 100, not all 105
            ("/chain/producers?limit=100", 6, 100),
            ("/chain/producers?limit=7", 99, 7), // 99,100 persisted + 101..105 in memory
        ] {
            let body: serde_json::Value =
                test::call_and_read_body_json(&app, test::TestRequest::get().uri(uri).to_request()).await;
            let entries = body["data"]["blocks"].as_array().unwrap();
            assert_eq!(entries.len(), n, "{uri}");
            assert_eq!(body["data"]["returned"].as_u64(), Some(n as u64), "{uri}");
            assert_eq!(body["data"]["chain_height"].as_u64(), Some(105), "{uri}");
            for (i, e) in entries.iter().enumerate() {
                let h = lo + i as u64;
                assert_eq!(e["height"].as_u64(), Some(h), "{uri}: oldest first, no gap at the seam");
                let (hash, prev, producer) = expect(h);
                assert_eq!(e["hash"], hash, "{uri} h{h}");
                assert_eq!(e["prev_block_hash"], prev, "{uri} h{h}");
                assert_eq!(e["producer_pubkey"], producer, "{uri} h{h}");
                if i > 0 {
                    assert_eq!(e["prev_block_hash"], entries[i - 1]["hash"], "{uri}: linked across h{h}");
                }
            }
        }
    }
}
