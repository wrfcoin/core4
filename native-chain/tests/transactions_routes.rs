#[allow(dead_code, unused_imports)]
#[path = "../src/bin/launch_api/helpers.rs"]
mod helpers;
// Include the production route table so wiring regressions fail this harness.
#[allow(dead_code, unused_imports)]
#[path = "../src/bin/launch_api/routes/mod.rs"]
mod routes;
use routes::transactions;
#[allow(dead_code, unused_imports)]
#[path = "../src/bin/launch_api/transition_extractor.rs"]
mod transition_extractor;
#[cfg(feature = "p2p")]
#[allow(dead_code, unused_imports)]
#[path = "../src/bin/launch_api/peer_reputation.rs"]
mod peer_reputation;
#[cfg(feature = "p2p")]
#[allow(dead_code, unused_imports)]
#[path = "../src/bin/launch_api/da_challenge_producer.rs"]
mod da_challenge_producer;
#[allow(dead_code, unused_imports)]
#[path = "../src/bin/launch_api/state.rs"]
mod state;
#[allow(dead_code, unused_imports)]
#[path = "../src/bin/launch_api/rate_limit.rs"]
mod rate_limit;
#[allow(dead_code, unused_imports)]
#[path = "../src/bin/launch_api/websocket.rs"]
mod websocket;

use actix_web::{App, http::StatusCode, test, web};
use rand::SeedableRng;
use rand::rngs::StdRng;
use rustc_hash::{FxHashMap, FxHashSet};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64};
use tokio::sync::RwLock;
use wrfcoin_consensus_engines::{ConsensusFactory, ConsensusType, TypedConsensusManager};
use wrfcoin_native_chain::blockchain::chain::Blockchain;
use wrfcoin_native_chain::blockchain::transaction::commit_authorization_message;
use wrfcoin_shared_protocol::contributions::commit_reveal::CommitRecord;
use wrfcoin_native_chain::bridge::safety_manager::BridgeSafetyManager;
use wrfcoin_native_chain::bridge::types::BridgeSafetyConfig;
use wrfcoin_native_chain::config::settings::Config;
use wrfcoin_native_chain::crypto::signature::{PrivateKey, PublicKey};
use wrfcoin_native_chain::mempool::pool::Mempool;
use wrfcoin_native_chain::security::api_auth::{ApiRole, AuthPrincipal};
use wrfcoin_native_chain::storage::{DEFAULT_CHECKPOINT_INTERVAL, Storage};
use wrfcoin_shared_protocol::crypto::signer::{BlockSigner, EnvKeySigner};

/// Generate auth_pubkey/auth_signature for a ContributionCommit payload (#1848).
fn commit_auth_fields(station_id: &str, commit_hash: &str, seed: u64) -> (String, String) {
    let mut rng = StdRng::seed_from_u64(seed);
    let sk = PrivateKey::generate(&mut rng);
    let pk = PublicKey::from_private_key(&sk);
    let msg = commit_authorization_message(station_id, commit_hash, "contribution");
    let sig = sk.sign(&msg);
    (pk.to_hex(), sig.to_hex())
}

const TEST_CONTRIBUTOR_TOKEN: &str = "test-contributor-token";
const TEST_READER_TOKEN: &str = "test-reader-token";
const TEST_ORACLE_TOKEN: &str = "test-oracle-token";

fn test_token_store() -> Arc<FxHashMap<String, AuthPrincipal>> {
    let mut store = FxHashMap::default();
    store.insert(
        TEST_CONTRIBUTOR_TOKEN.to_string(),
        AuthPrincipal::with_role(ApiRole::Contributor),
    );
    store.insert(
        TEST_READER_TOKEN.to_string(),
        AuthPrincipal::with_role(ApiRole::Reader),
    );
    store.insert(TEST_ORACLE_TOKEN.to_string(), AuthPrincipal::with_role(ApiRole::Oracle));
    Arc::new(store)
}

fn bearer(token: &str) -> (&'static str, String) {
    ("Authorization", format!("Bearer {token}"))
}

fn test_consensus() -> Arc<TypedConsensusManager<wrfcoin_consensus_engines::PopConsensusAdapter>> {
    let pop_config = ConsensusFactory::default_config(ConsensusType::ProofOfPublishing);
    let pop_adapter = ConsensusFactory::create_pop_adapter(&pop_config);
    Arc::new(TypedConsensusManager::new(pop_adapter, pop_config))
}

fn test_state(snapshot_signing_key: Option<PrivateKey>) -> web::Data<state::AppState> {
    test_state_with_tokens(snapshot_signing_key, test_token_store())
}

/// `test_state` with a caller-supplied token store, for bearers that carry
/// identity claims (a wallet-bound forecaster, #3070, or contributor, #2148).
fn test_state_with_tokens(
    snapshot_signing_key: Option<PrivateKey>,
    token_store: Arc<FxHashMap<String, AuthPrincipal>>,
) -> web::Data<state::AppState> {
    let tmp = std::env::temp_dir().join(format!("wrfcoin-test-{}.redb", fastrand::u64(..)));
    let storage =
        Storage::open(&tmp, DEFAULT_CHECKPOINT_INTERVAL).expect("test storage should open");
    let (finality_signal_tx, _rx) =
        wrfcoin_shared_protocol::consensus::finality::finality_signal_channel();
    let snapshot_signing_key: Option<Arc<dyn BlockSigner>> = snapshot_signing_key
        .map(|pk| Arc::new(EnvKeySigner::from_private_key(pk, "test")) as Arc<dyn BlockSigner>);
    web::Data::new(state::AppState {
        consensus: test_consensus(),
        blockchain: Arc::new(RwLock::new(Blockchain::default())),
        snapshot_service: Arc::new(state::snapshot_service::SnapshotServiceState::default()),
        genesis_hash: state::GenesisHashCell::new(None),
        producer_authority_boot: Arc::new(state::ProducerAuthorityBootStatus::default()),
        p2p_startup: Arc::new(state::P2pStartupStatus::default()),
        #[cfg(feature = "p2p")]
        tx_gossip_backpressure_streak: Arc::new(std::sync::Mutex::new(0)),
        #[cfg(feature = "p2p")]
        p2p_consumer_health: state::P2pConsumerHealth::new(false),
        mempool: Arc::new(RwLock::new(Mempool::new(&Config::default()))),
        snapshot_sync_seen: Arc::new(RwLock::new(FxHashSet::default())),
        snapshot_signing_key,
        snapshot_trusted_signers: Arc::new(FxHashSet::default()),
        bridge_safety: Arc::new(RwLock::new(BridgeSafetyManager::new(
            BridgeSafetyConfig::default(),
        ))),
        token_store,
        legacy_submit_rate_limit: Arc::new(RwLock::new(FxHashMap::default())),
        permissionless_submit_rate_limit: Arc::new(RwLock::new(FxHashMap::default())),
        forecast_quotas: Arc::new(RwLock::new(Default::default())),
        contribution_commit_rate_limit: Arc::new(RwLock::new(FxHashMap::default())),
        permissionless_replay_seen: Arc::new(RwLock::new(FxHashMap::default())),
        storage: Arc::new(RwLock::new(storage)),
        evidence_store: Arc::new(
            wrfcoin_consensus_engines::equivocation::InMemoryEvidenceStore::new(),
        ),
        failed_transactions_total: Arc::new(AtomicU64::new(0)),
        zk_proofs_per_block_cache: Arc::new(std::sync::Mutex::new(FxHashMap::default())),
        trust_reward_metrics_cache: Arc::new(std::sync::Mutex::new(FxHashMap::default())),
        reward_address_index: Arc::new(Default::default()),
        mining_tx_count_cache: Arc::new(std::sync::Mutex::new(FxHashMap::default())),
        stake_metrics_cache: Arc::new(std::sync::Mutex::new(None)),
        block_production_lock: Arc::new(tokio::sync::Mutex::new(())),
        nft_mutation_api_enabled: true,
        oracle_admin_api_enabled: true,
        debug_seed_api_enabled: false,
        partition_mode: Arc::new(RwLock::new(
            wrfcoin_shared_protocol::consensus::partition_policy::PartitionMode::default(),
        )),
        node_capability: Arc::new(RwLock::new(
            wrfcoin_native_chain::network_failover::NodeCapabilitySnapshot::default(),
        )),
        failover_monitor: Arc::new(RwLock::new(
            wrfcoin_native_chain::network_failover::FailoverMonitor::new(
                wrfcoin_native_chain::network_failover::FailoverConfig::default(),
            ),
        )),
        state_diverged: Arc::new(AtomicBool::new(false)),
        event_tx: websocket::new_event_channel().0,
        finality_signal_tx,
        bft_participation_bps: Arc::new(AtomicU64::new(0)),
        #[cfg(feature = "p2p")]
        p2p: None,
        #[cfg(feature = "p2p")]
        weather_gossip_signing_key: Arc::new(
            wrfcoin_shared_protocol::crypto::signature::PrivateKey::generate(
                &mut rand::thread_rng(),
            ),
        ),
        #[cfg(feature = "p2p")]
        da_challenge_runtime: da_challenge_producer::DaChallengeRuntime::new(),
        #[cfg(feature = "privacy")]
        key_image_registry: Arc::new(wrfcoin_privacy::KeyImageRegistry::new()),
        #[cfg(feature = "privacy")]
        privacy_key_registry: Arc::new(RwLock::new(FxHashMap::default())),
        #[cfg(feature = "zk")]
        zk_verifier: Arc::new(wrfcoin_native_chain::zk_service::ArkworksZkVerifier),
        #[cfg(feature = "zk")]
        zk_prover_gate: Arc::new(tokio::sync::Semaphore::new(1)),
        #[cfg(feature = "execution")]
        execution_registry: Arc::new(wrfcoin_execution_engine::registry::default_registry()),
        #[cfg(feature = "execution")]
        execution_runtime: match wrfcoin_execution_engine::docker::DockerRunner::new() {
            Ok(runner) => Arc::new(runner),
            Err(_) => Arc::new(wrfcoin_execution_engine::docker::NoOpContainerRuntime),
        },
        #[cfg(feature = "execution")]
        execution_results: Arc::new(RwLock::new(FxHashMap::default())),
        #[cfg(feature = "execution")]
        execution_token_quotas: Arc::new(RwLock::new(FxHashMap::default())),
        #[cfg(feature = "execution")]
        execution_quota_config: state::ExecutionQuotaConfig::default(),
        #[cfg(feature = "execution")]
        forecast_task_assignments: Arc::new(RwLock::new(FxHashMap::default())),
        #[cfg(feature = "execution")]
        forecast_node_heartbeats: Arc::new(RwLock::new(FxHashMap::default())),
        #[cfg(feature = "execution")]
        forecast_task_results: Arc::new(RwLock::new(FxHashMap::default())),
    })
}

fn test_app(
    state: web::Data<state::AppState>,
) -> actix_web::App<
    impl actix_web::dev::ServiceFactory<
        actix_web::dev::ServiceRequest,
        Config = (),
        Response = actix_web::dev::ServiceResponse<impl actix_web::body::MessageBody>,
        Error = actix_web::Error,
        InitError = (),
    >,
> {
    App::new().app_data(state).service(
        web::scope("/transactions")
            .route("/contribution/commit", web::post().to(transactions::submit_contribution_commit))
            .route("/contribution/reveal", web::post().to(transactions::submit_contribution_reveal))
            .route("/forecast/commit", web::post().to(transactions::submit_forecast_commit))
            .route("/forecast/reveal", web::post().to(transactions::submit_forecast_reveal)),
    )
}

#[actix_web::test]
async fn contribution_commit_requires_auth() {
    let state = test_state(None);
    let app = test::init_service(test_app(state)).await;
    let req = test::TestRequest::post()
        .uri("/transactions/contribution/commit")
        .set_json(serde_json::json!({
            "contributor": "wrf1abc123",
            "station_id": "station-001",
            "commit_hash": "abcdef0123456789"
        }))
        .to_request();
    let resp = test::call_service(&app, req).await;
    assert_eq!(resp.status(), StatusCode::UNAUTHORIZED);
}

#[actix_web::test]
async fn contribution_commit_happy_path() {
    let state = test_state(None);
    let app = test::init_service(test_app(state.clone())).await;
    let commit_hash = "abcdef0123456789abcdef0123456789abcdef0123456789abcdef0123456789";
    let station_id = "station-001";
    let (auth_pubkey, auth_signature) = commit_auth_fields(station_id, commit_hash, 1001);
    let req = test::TestRequest::post()
        .uri("/transactions/contribution/commit")
        .insert_header(("Authorization", format!("Bearer {TEST_CONTRIBUTOR_TOKEN}")))
        .set_json(serde_json::json!({
            "contributor": "wrf1abc123",
            "station_id": station_id,
            "commit_hash": commit_hash,
            "auth_pubkey": auth_pubkey,
            "auth_signature": auth_signature,
        }))
        .to_request();
    let resp = test::call_service(&app, req).await;
    assert_eq!(resp.status(), StatusCode::CREATED);

    let body: serde_json::Value = test::read_body_json(resp).await;
    assert!(body["id"].is_string());
    assert_eq!(body["tx_type"], "ContributionCommit");
}

#[cfg(feature = "p2p")]
#[actix_web::test]
async fn contribution_commit_broadcasts_weatherdata_v2_command() {
    use libp2p::PeerId;
    use wrfcoin_p2p::{P2pClient, P2pCommand};
    use tokio::time::{timeout, Duration};

    let (p2p, mut command_rx) = P2pClient::for_testing_with_receiver(PeerId::random());
    let mut state_arc = test_state(None).into_inner();
    if let Some(inner) = std::sync::Arc::get_mut(&mut state_arc) {
        inner.p2p = Some(p2p);
    }
    let state = web::Data::from(state_arc);

    let app = test::init_service(test_app(state.clone())).await;
    let commit_hash = "abcdef0123456789abcdef0123456789abcdef0123456789abcdef0123456789".to_string();
    let station_id = "station-001";
    let (auth_pubkey, auth_signature) = commit_auth_fields(station_id, &commit_hash, 1002);
    let req = test::TestRequest::post()
        .uri("/transactions/contribution/commit")
        .insert_header(("Authorization", format!("Bearer {TEST_CONTRIBUTOR_TOKEN}")))
        .set_json(serde_json::json!({
            "contributor": "wrf1abc123",
            "station_id": station_id,
            "commit_hash": commit_hash,
            "auth_pubkey": auth_pubkey,
            "auth_signature": auth_signature,
        }))
        .to_request();
    let resp = test::call_service(&app, req).await;
    assert_eq!(resp.status(), StatusCode::CREATED);

    let mut weather_broadcast_seen = false;
    for _ in 0..4 {
        let command = timeout(Duration::from_millis(500), command_rx.recv())
            .await
            .expect("p2p command should be emitted")
            .expect("p2p command sender should still be alive");

        if let P2pCommand::BroadcastWeatherDataV2 {
            station_id,
            data,
            content_ref,
            station_signing_key,
        } = command
        {
            assert_eq!(station_id, "station-001");
            assert_eq!(
                data,
                b"abcdef0123456789abcdef0123456789abcdef0123456789abcdef0123456789".to_vec()
            );
            assert!(content_ref.is_none());
            // #1969: the node must attach a usable signing key so the V2
            // broadcast carries a verifiable station signature. Sanity-check
            // that signing with it produces a signature verifiable under the
            // derived pubkey.
            use wrfcoin_shared_protocol::crypto::signature::PublicKey;
            let sig = station_signing_key.sign(b"probe");
            let pubkey = PublicKey::from_private_key(&station_signing_key);
            assert!(
                pubkey.verify(b"probe", &sig),
                "node-supplied weather gossip key must produce verifiable signatures"
            );
            weather_broadcast_seen = true;
            break;
        }
    }
    assert!(
        weather_broadcast_seen,
        "expected BroadcastWeatherDataV2 command after contribution commit"
    );
}

#[actix_web::test]
async fn contribution_commit_rejects_empty_contributor() {
    let state = test_state(None);
    let app = test::init_service(test_app(state)).await;
    let req = test::TestRequest::post()
        .uri("/transactions/contribution/commit")
        .insert_header(("Authorization", format!("Bearer {TEST_CONTRIBUTOR_TOKEN}")))
        .set_json(serde_json::json!({
            "contributor": "",
            "station_id": "station-001",
            "commit_hash": "abcdef0123456789abcdef0123456789abcdef0123456789abcdef0123456789"
        }))
        .to_request();
    let resp = test::call_service(&app, req).await;
    assert_eq!(resp.status(), StatusCode::UNPROCESSABLE_ENTITY);
}

#[actix_web::test]
async fn contribution_commit_rejects_empty_station_id() {
    let state = test_state(None);
    let app = test::init_service(test_app(state)).await;
    let req = test::TestRequest::post()
        .uri("/transactions/contribution/commit")
        .insert_header(("Authorization", format!("Bearer {TEST_CONTRIBUTOR_TOKEN}")))
        .set_json(serde_json::json!({
            "contributor": "wrf1abc123",
            "station_id": "",
            "commit_hash": "abcdef0123456789abcdef0123456789abcdef0123456789abcdef0123456789"
        }))
        .to_request();
    let resp = test::call_service(&app, req).await;
    assert_eq!(resp.status(), StatusCode::UNPROCESSABLE_ENTITY);
}

#[actix_web::test]
async fn contribution_commit_rejects_invalid_commit_hash() {
    let state = test_state(None);
    let app = test::init_service(test_app(state)).await;
    let req = test::TestRequest::post()
        .uri("/transactions/contribution/commit")
        .insert_header(("Authorization", format!("Bearer {TEST_CONTRIBUTOR_TOKEN}")))
        .set_json(serde_json::json!({
            "contributor": "wrf1abc123",
            "station_id": "station-001",
            "commit_hash": "not-hex"
        }))
        .to_request();
    let resp = test::call_service(&app, req).await;
    assert_eq!(resp.status(), StatusCode::UNPROCESSABLE_ENTITY);
}

#[actix_web::test]
async fn contribution_reveal_requires_auth() {
    let state = test_state(None);
    let app = test::init_service(test_app(state)).await;
    let req = test::TestRequest::post()
        .uri("/transactions/contribution/reveal")
        .set_json(serde_json::json!({
            "contributor": "wrf1abc123",
            "station_id": "station-001",
            "commit_hash": "abcdef0123456789",
            "nonce": "1234567890",
            "payload": { "temperature": 72.5 }
        }))
        .to_request();
    let resp = test::call_service(&app, req).await;
    assert_eq!(resp.status(), StatusCode::UNAUTHORIZED);
}

#[actix_web::test]
async fn contribution_reveal_happy_path() {
    let state = test_state(None);
    let app = test::init_service(test_app(state.clone())).await;

    let data = serde_json::json!({ "temperature": 72.5 });
    let nonce = "1234567890";
    let station_id = "station-001";
    let timestamp = chrono::Utc::now().timestamp();
    let contribution_type = "contribution";

    let computed_hash = wrfcoin_native_chain::blockchain::transaction::Transaction::compute_commit_id(
        &data,
        nonce,
        station_id,
        timestamp,
        contribution_type,
    );

    let reveal_body = serde_json::json!({
        "contributor": "wrf1abc123",
        "station_id": station_id,
        "commit_hash": computed_hash,
        "nonce": nonce,
        "payload": data,
        "timestamp": timestamp,
        "compute_receipt": {
            "task_id": "task-2026-01",
            "worker_id": "ff00000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000",
            "work_hash": "c0ffee00112233445566778899aabbccddeeff00112233445566778899aabbccddeeff",
            "work_factor": 1000,
            "completed_at": 1730500000,
            "nonce": "compute-nonce-001"
        }
    });
    let post_reveal = || {
        test::TestRequest::post()
            .uri("/transactions/contribution/reveal")
            .insert_header(("Authorization", format!("Bearer {TEST_CONTRIBUTOR_TOKEN}")))
            .set_json(&reveal_body)
            .to_request()
    };

    // A reveal whose commit this node has never seen is refused and not queued.
    let resp = test::call_service(&app, post_reveal()).await;
    assert_eq!(resp.status(), StatusCode::BAD_REQUEST);
    let error: serde_json::Value = test::read_body_json(resp).await;
    assert!(error.to_string().contains("SP_REVEAL_COMMIT_UNKNOWN"), "{error}");
    assert!(state.mempool.read().await.get_all_transactions().is_empty());

    // The client submits the commit first, then the reveal.
    let (auth_pubkey, auth_signature) = commit_auth_fields(station_id, &computed_hash, 1003);
    let req = test::TestRequest::post()
        .uri("/transactions/contribution/commit")
        .insert_header(("Authorization", format!("Bearer {TEST_CONTRIBUTOR_TOKEN}")))
        .set_json(serde_json::json!({
            "contributor": "wrf1abc123",
            "station_id": station_id,
            "commit_hash": computed_hash,
            "auth_pubkey": auth_pubkey,
            "auth_signature": auth_signature,
        }))
        .to_request();
    let resp = test::call_service(&app, req).await;
    assert_eq!(resp.status(), StatusCode::CREATED);

    let resp = test::call_service(&app, post_reveal()).await;
    assert_eq!(resp.status(), StatusCode::CREATED);

    let body: serde_json::Value = test::read_body_json(resp).await;
    assert!(body["id"].is_string());
    assert_eq!(body["tx_type"], "ContributionReveal");

    // The compute_receipt sent in the request must actually land in the queued
    // transaction's RevealPayload. Without this assertion a regression that drops
    // request.compute_receipt back to None would still pass the 201 check.
    let mempool = state.mempool.read().await;
    let reveals = mempool.get_transactions_by_type(
        wrfcoin_native_chain::blockchain::transaction::TransactionType::ContributionReveal,
        10,
    );
    assert_eq!(reveals.len(), 1, "expected exactly one reveal in mempool");
    let payload: serde_json::Value = serde_json::from_str(
        reveals[0]
            .data
            .as_deref()
            .expect("reveal tx must carry a payload"),
    )
    .expect("reveal payload must be valid JSON");
    let receipt = &payload["compute_receipt"];
    assert_eq!(receipt["task_id"], "task-2026-01");
    assert_eq!(receipt["work_factor"], 1000);
    assert_eq!(receipt["nonce"], "compute-nonce-001");
}

#[actix_web::test]
async fn contribution_reveal_rejects_mismatched_hash() {
    let state = test_state(None);
    let app = test::init_service(test_app(state)).await;
    let req = test::TestRequest::post()
        .uri("/transactions/contribution/reveal")
        .insert_header(("Authorization", format!("Bearer {TEST_CONTRIBUTOR_TOKEN}")))
        .set_json(serde_json::json!({
            "contributor": "wrf1abc123",
            "station_id": "station-001",
            "commit_hash": "wronghash0123456789",
            "nonce": "1234567890",
            "payload": { "temperature": 72.5 },
            "timestamp": chrono::Utc::now().timestamp()
        }))
        .to_request();
    let resp = test::call_service(&app, req).await;
    assert_eq!(resp.status(), StatusCode::UNPROCESSABLE_ENTITY);
}

#[actix_web::test]
async fn contribution_reveal_rejects_non_object_payload() {
    let state = test_state(None);
    let app = test::init_service(test_app(state)).await;
    let req = test::TestRequest::post()
        .uri("/transactions/contribution/reveal")
        .insert_header(("Authorization", format!("Bearer {TEST_CONTRIBUTOR_TOKEN}")))
        .set_json(serde_json::json!({
            "contributor": "wrf1abc123",
            "station_id": "station-001",
            "commit_hash": "abcdef0123456789",
            "nonce": "1234567890",
            "payload": "not an object",
            "timestamp": chrono::Utc::now().timestamp()
        }))
        .to_request();
    let resp = test::call_service(&app, req).await;
    assert_eq!(resp.status(), StatusCode::UNPROCESSABLE_ENTITY);
}

#[actix_web::test]
async fn contribution_reveal_rejects_invalid_nonce() {
    let state = test_state(None);
    let app = test::init_service(test_app(state)).await;
    let req = test::TestRequest::post()
        .uri("/transactions/contribution/reveal")
        .insert_header(("Authorization", format!("Bearer {TEST_CONTRIBUTOR_TOKEN}")))
        .set_json(serde_json::json!({
            "contributor": "wrf1abc123",
            "station_id": "station-001",
            "commit_hash": "abcdef0123456789abcdef0123456789abcdef0123456789abcdef0123456789",
            "nonce": "",
            "payload": { "temperature": 72.5 }
        }))
        .to_request();
    let resp = test::call_service(&app, req).await;
    assert_eq!(resp.status(), StatusCode::UNPROCESSABLE_ENTITY);
}

#[actix_web::test]
async fn contribution_reveal_rejects_empty_contributor() {
    let state = test_state(None);
    let app = test::init_service(test_app(state)).await;
    let req = test::TestRequest::post()
        .uri("/transactions/contribution/reveal")
        .insert_header(("Authorization", format!("Bearer {TEST_CONTRIBUTOR_TOKEN}")))
        .set_json(serde_json::json!({
            "contributor": "",
            "station_id": "station-001",
            "commit_hash": "abcdef0123456789abcdef0123456789abcdef0123456789abcdef0123456789",
            "nonce": "1234567890",
            "payload": { "temperature": 72.5 }
        }))
        .to_request();
    let resp = test::call_service(&app, req).await;
    assert_eq!(resp.status(), StatusCode::UNPROCESSABLE_ENTITY);
}

fn test_app_status(
    state: web::Data<state::AppState>,
) -> actix_web::App<
    impl actix_web::dev::ServiceFactory<
        actix_web::dev::ServiceRequest,
        Config = (),
        Response = actix_web::dev::ServiceResponse<impl actix_web::body::MessageBody>,
        Error = actix_web::Error,
        InitError = (),
    >,
> {
    App::new().app_data(state).service(
        web::scope("/transactions")
            .route(
                "/contributions/{station_id}/observations",
                web::get().to(transactions::get_station_observations),
            )
            .route(
                "/contributions/status",
                web::get().to(transactions::get_contribution_statuses),
            ),
    )
}

#[actix_web::test]
async fn contribution_statuses_returns_bounded_paginated_response() {
    let state = test_state(None);
    {
        let mut blockchain = state.blockchain.write().await;
        for (id, ts) in [("commit-charlie", 300u64), ("commit-alpha", 100), ("commit-bravo", 200)] {
            blockchain.state.pending_commits.insert(
                id.to_string(),
                CommitRecord {
                    commit_id: id.to_string(),
                    station_id: "station-001".to_string(),
                    contribution_type: "weather".to_string(),
                    provenance_class: Default::default(),
                    committed_at: ts,
                    commit_expires_at: ts + 1000,
                    reveal_expires_at: ts + 2000,
                },
            );
        }
    }
    let app = test::init_service(test_app_status(state)).await;

    // Page 1: descending-by-timestamp → charlie(300), bravo(200).
    let req = test::TestRequest::get()
        .uri("/transactions/contributions/status?limit=2&offset=0")
        .insert_header(bearer(TEST_READER_TOKEN))
        .to_request();
    let resp = test::call_service(&app, req).await;
    assert_eq!(resp.status(), StatusCode::OK);
    let body: transactions::ContributionStatusListResponse = test::read_body_json(resp).await;
    assert_eq!(body.total, 3);
    assert_eq!(body.limit, 2);
    assert_eq!(body.offset, 0);
    assert_eq!(body.items.len(), 2);
    assert_eq!(body.items[0].commit_id, "commit-charlie");
    assert_eq!(body.items[1].commit_id, "commit-bravo");

    // Page 2: offset=2 → alpha(100).
    let req2 = test::TestRequest::get()
        .uri("/transactions/contributions/status?limit=2&offset=2")
        .insert_header(bearer(TEST_READER_TOKEN))
        .to_request();
    let resp2 = test::call_service(&app, req2).await;
    assert_eq!(resp2.status(), StatusCode::OK);
    let body2: transactions::ContributionStatusListResponse = test::read_body_json(resp2).await;
    assert_eq!(body2.total, 3);
    assert_eq!(body2.items.len(), 1);
    assert_eq!(body2.items[0].commit_id, "commit-alpha");
}


#[actix_web::test]
async fn forecast_cli_payloads_are_accepted_by_routes() {
    use wrfcoin_cli::forecast_submission::{ForecastInput, commit_body, reveal_body};
    use wrfcoin_shared_protocol::crypto::domain_signing::{signing_chain_id, signing_network_id};
    use wrfcoin_native_chain::blockchain::state::StateTransition;
    let (_, fixture, signer) = forecast_route_fixture();
    let dir = tempfile::tempdir().unwrap();
    let data = dir.path().join("data.json");
    let manifest = dir.path().join("manifest.json");
    let receipt = dir.path().join("receipt.json");
    for (path, value) in [(&data, &fixture["payload"]), (&manifest, &fixture["manifest"]),
        (&receipt, &fixture["verification_receipt"])] {
        std::fs::write(path, serde_json::to_vec(value).unwrap()).unwrap();
    }
    // The CLI signs only for the forecaster its key controls (#3290), so this
    // test's forecaster is the signer's address, and a Contributor bearer is
    // bound to that wallet.
    let forecaster = wrfcoin_native_chain::common::types::Address::from_public_key(
        &PublicKey::from_private_key(&signer)).to_hex();
    let input = ForecastInput { forecaster: forecaster.clone(), station_id: "station-forecast".into(),
        data_file: data, nonce: "reveal-nonce".into(), timestamp: fixture["timestamp"].as_i64().unwrap() };
    let commit = commit_body(&input, &signer, &signing_chain_id(), &signing_network_id()).unwrap();
    let reveal = reveal_body(&input, &manifest, Some(&receipt)).unwrap();
    assert_eq!(commit["commit_hash"], reveal["commit_hash"]);
    const CLI_FORECASTER_TOKEN: &str = "test-cli-forecaster-token";
    let tokens = {
        use wrfcoin_native_chain::security::api_auth::Identity;
        let mut store = (*forecast_token_store()).clone();
        store.insert(CLI_FORECASTER_TOKEN.to_string(),
            AuthPrincipal::with_identity(ApiRole::Contributor, Identity::wallet(&forecaster)));
        Arc::new(store)
    };
    let state = test_state_with_tokens(None, tokens);
    state.blockchain.write().await.apply_state_transition(StateTransition::SetOracleConfig {
        oracle_set: vec![fixture["verification_receipt"]["oracle_id"].as_str().unwrap().into()],
        oracle_quorum: 1,
    }).unwrap();
    let app = test::init_service(test_app(state.clone())).await;
    for (route, body) in [("commit", commit), ("reveal", reveal)] {
        let request = test::TestRequest::post().uri(&format!("/transactions/forecast/{route}"))
            .insert_header(bearer(CLI_FORECASTER_TOKEN)).set_json(body).to_request();
        let response = test::call_service(&app, request).await;
        assert_eq!(response.status(), StatusCode::CREATED, "{route}");
        let body: serde_json::Value = test::read_body_json(response).await;
        assert!(body["id"].is_string(), "{body}");
    }
}

/// A Contributor bearer whose wallet claim is the fixture's forecaster
/// (`wrf1forecast`), spelled in a different case to prove the comparison is
/// case-insensitive like the `wallet:` websocket channel (#3070).
const TEST_FORECASTER_TOKEN: &str = "test-forecaster-token";
const TEST_FORECASTER_WALLET: &str = "WRF1Forecast";
/// An Operator bearer, which acts for the node and may submit for anyone.
const TEST_OPERATOR_TOKEN: &str = "test-operator-token";

fn forecast_token_store() -> Arc<FxHashMap<String, AuthPrincipal>> {
    use wrfcoin_native_chain::security::api_auth::Identity;
    let mut store = (*test_token_store()).clone();
    store.insert(TEST_OPERATOR_TOKEN.to_string(), AuthPrincipal::with_role(ApiRole::Operator));
    store.insert(
        TEST_FORECASTER_TOKEN.to_string(),
        AuthPrincipal::with_identity(ApiRole::Contributor, Identity::wallet(TEST_FORECASTER_WALLET)),
    );
    Arc::new(store)
}

fn forecast_state() -> actix_web::web::Data<state::AppState> {
    test_state_with_tokens(None, forecast_token_store())
}

/// #3070 item 1: the bearer's wallet claim decides whom a forecast may be
/// submitted for, on both routes, through the production route table.
#[actix_web::test]
async fn forecast_routes_bind_the_forecaster_to_the_bearer_wallet() {
    let (commit, reveal, _) = forecast_route_fixture();
    let other_commit = { let mut c = commit.clone(); c["forecaster"] = serde_json::json!("wrf1other"); c };
    let other_reveal = { let mut r = reveal.clone(); r["forecaster"] = serde_json::json!("wrf1other"); r };
    // (token, body, expected status, expected error code)
    let cases: Vec<(&str, &str, serde_json::Value, StatusCode, Option<&str>)> = vec![
        // The bound bearer submits for its own wallet, case-insensitively.
        ("bound/own", TEST_FORECASTER_TOKEN, commit.clone(), StatusCode::CREATED, None),
        // The same bearer cannot submit for another forecaster on either route.
        ("bound/other-commit", TEST_FORECASTER_TOKEN, other_commit.clone(), StatusCode::FORBIDDEN, Some("FORECASTER_NOT_BOUND_TO_BEARER")),
        ("bound/other-reveal", TEST_FORECASTER_TOKEN, other_reveal, StatusCode::FORBIDDEN, Some("FORECASTER_NOT_BOUND_TO_BEARER")),
        // A Contributor bearer with no wallet claim cannot submit for anyone,
        // not even the fixture's forecaster.
        ("unbound", TEST_CONTRIBUTOR_TOKEN, commit.clone(), StatusCode::FORBIDDEN, Some("FORECASTER_BEARER_UNBOUND")),
        // An Operator bearer acts for the node and may submit for anyone.
        ("operator/other", TEST_OPERATOR_TOKEN, other_commit, StatusCode::CREATED, None),
    ];
    for (label, token, body, expected, code) in cases {
        let state = forecast_state();
        let app = test::init_service(App::new().app_data(state.clone())
            .configure(routes::configure_launch_routes)).await;
        let path = if body.get("payload").is_some() { "reveal" } else { "commit" };
        let resp = test::call_service(&app, test::TestRequest::post()
            .uri(&format!("/transactions/forecast/{path}")).insert_header(bearer(token))
            .set_json(&body).to_request()).await;
        assert_eq!(resp.status(), expected, "{label}");
        let enqueued = state.mempool.read().await.get_all_transactions().len();
        match code {
            None => assert_eq!(enqueued, 1, "{label} must enqueue"),
            Some(code) => {
                let error: serde_json::Value = test::read_body_json(resp).await;
                assert!(error.to_string().contains(code), "{label}: {error}");
                if code == "FORECASTER_BEARER_UNBOUND" {
                    // The hint must point at the key-signed relay and warn that a wallet
                    // claim on a shared Contributor token merges every contributor into
                    // one Sybil identity (8-station cap), never just say "bind it".
                    let text = error.to_string();
                    assert!(text.contains("auth_signature"), "{label}: {error}");
                    assert!(text.contains("one identity") && text.contains("8 stations"), "{label}: {error}");
                }
                assert_eq!(enqueued, 0, "{label} must not enqueue");
            },
        }
    }
}

/// A distinct, validly signed forecast commit body for `forecaster` (one per `n`).
fn distinct_forecast_commit(n: u64, forecaster: &str) -> serde_json::Value {
    use wrfcoin_native_chain::blockchain::transaction::{CommitPayload, Transaction};
    let sk = PrivateKey::generate(&mut StdRng::seed_from_u64(70_000 + n));
    let timestamp = chrono::Utc::now().timestamp();
    let data = serde_json::json!({"temperature": 20.0, "n": n});
    let commit_id = Transaction::compute_commit_id(&data, &format!("nonce-{n}"), "station-forecast", timestamp, "forecast");
    let mut commit = CommitPayload {
        commit_id: commit_id.clone(), station_id: "station-forecast".into(), timestamp,
        contribution_type: "forecast".into(), auth_pubkey: None, auth_signature: None,
    };
    commit.sign_authorization(&sk);
    serde_json::json!({
        "forecaster": forecaster, "station_id": commit.station_id, "commit_hash": commit_id,
        "auth_pubkey": commit.auth_pubkey, "auth_signature": commit.auth_signature,
    })
}

/// Review of core4#3114: the binding compares the wallet case-insensitively,
/// so everything downstream must use ONE canonical forecaster. Otherwise every
/// case or whitespace spelling of the wallet gets a fresh per-forecaster
/// rate-limit bucket and a distinct sender. The reviewer's probe sequence,
/// at the default limit (30/min; the env override is process-global, so it is
/// not changed here): fill the bucket with one spelling, then the next
/// request under that spelling AND every variant spelling must get 429.
#[actix_web::test]
async fn forecaster_case_and_whitespace_variants_share_one_rate_limit_bucket() {
    let state = forecast_state();
    let app = test::init_service(App::new().app_data(state.clone())
        .configure(routes::configure_launch_routes)).await;
    let limit = helpers::contribution_commit_max_requests() as u64;
    let post = |n: u64, forecaster: &str| test::TestRequest::post()
        .uri("/transactions/forecast/commit").insert_header(bearer(TEST_FORECASTER_TOKEN))
        .set_json(distinct_forecast_commit(n, forecaster)).to_request();
    for n in 0..limit {
        let resp = test::call_service(&app, post(n, "wrf1forecast")).await;
        assert_eq!(resp.status(), StatusCode::CREATED, "commit {n} within the limit");
    }
    // Every accepted commit is sent under the canonical identity (the
    // bearer's claim), not the request's spelling.
    for tx in state.mempool.read().await.get_all_transactions() {
        assert_eq!(tx.outputs[0].address, TEST_FORECASTER_WALLET);
    }
    for (i, variant) in ["wrf1forecast", "WRF1forecast", "wRf1FoReCaSt", " wrf1forecast ", "WRF1FORECAST\t"]
        .into_iter().enumerate()
    {
        let resp = test::call_service(&app, post(limit + i as u64, variant)).await;
        assert_eq!(resp.status(), StatusCode::TOO_MANY_REQUESTS, "{variant:?} must share the bucket");
    }
    assert_eq!(state.mempool.read().await.get_all_transactions().len() as u64, limit);
}

/// Real signatures and the production handlers; no oracle-verifier mock.
fn forecast_route_fixture() -> (serde_json::Value, serde_json::Value, PrivateKey) {
    use wrfcoin_native_chain::blockchain::transaction::{
        CommitPayload, Transaction, ForecastArtifactManifest, ForecastAccuracyMetrics,
        ForecastVerificationReceipt,
    };
    let sk = PrivateKey::generate(&mut StdRng::seed_from_u64(3063));
    let oracle_id = PublicKey::from_private_key(&sk).to_hex();
    let timestamp = chrono::Utc::now().timestamp();
    let data = serde_json::json!({"temperature": 20.0});
    let commit_id = Transaction::compute_commit_id(&data, "reveal-nonce", "station-forecast", timestamp, "forecast");
    let manifest = ForecastArtifactManifest {
        schema_version: 1, model_id: "forecast-route-test".into(),
        input_hash: "a".repeat(64), output_hash: "b".repeat(64),
        produced_at: timestamp, region: "test".into(), horizon_hours: 6,
        input_variables: vec!["temperature".into()], output_variables: vec!["temperature".into()],
    };
    let mut receipt = ForecastVerificationReceipt {
        manifest_digest: manifest.manifest_digest(), commit_id: commit_id.clone(),
        oracle_id, metrics: ForecastAccuracyMetrics { mae: 1.0, rmse: 1.0, bias: 0.0, skill_score: 0.8 },
        verified_at: timestamp, nonce: "receipt-nonce".into(), zk_proof: None, signature: None,
    };
    receipt.signature = Some(sk.sign(receipt.signing_message().as_bytes()).to_hex());
    let mut commit = CommitPayload {
        commit_id: commit_id.clone(), station_id: "station-forecast".into(), timestamp,
        contribution_type: "forecast".into(), auth_pubkey: None, auth_signature: None,
    };
    commit.sign_authorization(&sk);
    let commit_json = serde_json::json!({
        "forecaster": "wrf1forecast", "station_id": commit.station_id, "commit_hash": commit_id,
        "auth_pubkey": commit.auth_pubkey, "auth_signature": commit.auth_signature,
    });
    let reveal_json = serde_json::json!({
        "forecaster": "wrf1forecast", "station_id": "station-forecast", "commit_hash": commit_id,
        "payload": data, "nonce": "reveal-nonce", "timestamp": timestamp,
        "manifest": manifest, "verification_receipt": receipt,
    });
    (commit_json, reveal_json, sk)
}

#[actix_web::test]
async fn forecast_routes_require_contributor_role() {
    let (commit, reveal, _) = forecast_route_fixture();
    let app = test::init_service(test_app(test_state(None))).await;
    for (path, body) in [("commit", commit), ("reveal", reveal)] {
        for (token, expected) in [(None, StatusCode::UNAUTHORIZED),
            (Some(TEST_READER_TOKEN), StatusCode::FORBIDDEN),
            (Some(TEST_ORACLE_TOKEN), StatusCode::FORBIDDEN),
            // #3070: the role is necessary, not sufficient — a Contributor
            // bearer with no wallet claim cannot submit for anyone.
            (Some(TEST_CONTRIBUTOR_TOKEN), StatusCode::FORBIDDEN)] {
            let mut req = test::TestRequest::post().uri(&format!("/transactions/forecast/{path}")).set_json(&body);
            if let Some(token) = token { req = req.insert_header(bearer(token)); }
            let resp = test::call_service(&app, req.to_request()).await;
            assert_eq!(resp.status(), expected, "{path} with {token:?}");
        }
    }
}

#[actix_web::test]
async fn forecast_commit_authorization_is_required_at_activation() {
    use wrfcoin_shared_protocol::consensus::proof_of_publishing::TX_SIGNATURE_VERIFICATION_ACTIVATION_HEIGHT;
    let state = forecast_state();
    state.blockchain.write().await.height = TX_SIGNATURE_VERIFICATION_ACTIVATION_HEIGHT;
    let app = test::init_service(test_app(state.clone())).await;
    let (valid, _, _) = forecast_route_fixture();
    for kind in ["missing", "missing_key", "forged", "wrong_type"] {
        let mut body = valid.clone();
        if kind == "missing" {
            body.as_object_mut().unwrap().remove("auth_signature");
        } else if kind == "missing_key" {
            body.as_object_mut().unwrap().remove("auth_pubkey");
        } else if kind == "forged" {
            body["auth_signature"] = serde_json::json!("00".repeat(64));
        } else {
            let (pk, sig) = commit_auth_fields("station-forecast", body["commit_hash"].as_str().unwrap(), 3063);
            body["auth_pubkey"] = serde_json::json!(pk);
            body["auth_signature"] = serde_json::json!(sig);
        }
        let resp = test::call_service(&app, test::TestRequest::post()
            .uri("/transactions/forecast/commit").insert_header(bearer(TEST_FORECASTER_TOKEN))
            .set_json(body).to_request()).await;
        assert_eq!(resp.status(), StatusCode::UNPROCESSABLE_ENTITY, "{kind}");
        let error: serde_json::Value = test::read_body_json(resp).await;
        assert!(error.to_string().contains("INVALID_FORECAST_AUTHORIZATION"));
    }
    assert!(state.mempool.read().await.get_all_transactions().is_empty());
    let resp = test::call_service(&app, test::TestRequest::post()
        .uri("/transactions/forecast/commit").insert_header(bearer(TEST_FORECASTER_TOKEN))
        .set_json(valid).to_request()).await;
    assert_eq!(resp.status(), StatusCode::CREATED);
}

#[actix_web::test]
async fn forecast_reveal_rejects_unusable_receipts_before_enqueue() {
    use wrfcoin_native_chain::blockchain::transaction::ForecastVerificationReceipt;
    use wrfcoin_native_chain::blockchain::state::StateTransition;
    let state = forecast_state();
    let (commit, valid, sk) = forecast_route_fixture();
    let oracle = valid["verification_receipt"]["oracle_id"].as_str().unwrap().to_string();
    state.blockchain.write().await.apply_state_transition(StateTransition::SetOracleConfig {
        oracle_set: vec![oracle], oracle_quorum: 1,
    }).unwrap();
    let app = test::init_service(test_app(state.clone())).await;
    for kind in ["unsigned", "malformed_signature", "wrong_signature", "foreign_binding", "commit", "manifest", "blank_nonce", "unknown_oracle", "reveal_nonce"] {
        let mut body = valid.clone();
        let mut receipt: ForecastVerificationReceipt = serde_json::from_value(body["verification_receipt"].clone()).unwrap();
        match kind {
            "unsigned" => receipt.signature = None,
            "malformed_signature" => receipt.signature = Some("not-hex".into()),
            "wrong_signature" => receipt.signature = Some("00".repeat(64)),
            "foreign_binding" => {
                let message = receipt.signing_message();
                let mut fields: Vec<_> = message.split('|').map(str::to_string).collect();
                assert_eq!(fields.len(), 8);
                fields[2] = format!("{}-foreign", fields[2]);
                receipt.signature = Some(sk.sign(fields.join("|").as_bytes()).to_hex());
            },
            "commit" => receipt.commit_id = "c".repeat(64),
            "manifest" => receipt.manifest_digest = "d".repeat(64),
            "blank_nonce" => receipt.nonce = " ".into(),
            "unknown_oracle" => {
                let other = PrivateKey::generate(&mut StdRng::seed_from_u64(3064));
                receipt.oracle_id = PublicKey::from_private_key(&other).to_hex();
                receipt.signature = Some(other.sign(receipt.signing_message().as_bytes()).to_hex());
            },
            "reveal_nonce" => body["nonce"] = serde_json::json!("tampered"),
            _ => unreachable!(),
        }
        if matches!(kind, "commit" | "manifest" | "blank_nonce") {
            receipt.signature = Some(sk.sign(receipt.signing_message().as_bytes()).to_hex());
            assert!(receipt.has_valid_signature(), "binding checks must reject even a signed receipt");
        }
        body["verification_receipt"] = serde_json::to_value(receipt).unwrap();
        let resp = test::call_service(&app, test::TestRequest::post()
            .uri("/transactions/forecast/reveal").insert_header(bearer(TEST_FORECASTER_TOKEN))
            .set_json(body).to_request()).await;
        assert_eq!(resp.status(), StatusCode::UNPROCESSABLE_ENTITY, "{kind}");
        let error: serde_json::Value = test::read_body_json(resp).await;
        assert!(error.to_string().contains("message"), "clear error body for {kind}");
        assert!(state.mempool.read().await.get_all_transactions().is_empty(), "{kind} must not enqueue");
    }
    // The commit goes in first; the usable reveal is then accepted.
    let resp = test::call_service(&app, test::TestRequest::post()
        .uri("/transactions/forecast/commit").insert_header(bearer(TEST_FORECASTER_TOKEN))
        .set_json(commit).to_request()).await;
    assert_eq!(resp.status(), StatusCode::CREATED);
    let resp = test::call_service(&app, test::TestRequest::post()
        .uri("/transactions/forecast/reveal").insert_header(bearer(TEST_FORECASTER_TOKEN))
        .set_json(&valid).to_request()).await;
    assert_eq!(resp.status(), StatusCode::CREATED);
    // A different outer transaction id must not allow replay of the same reveal.
    let resp = test::call_service(&app, test::TestRequest::post()
        .uri("/transactions/forecast/reveal").insert_header(bearer(TEST_FORECASTER_TOKEN))
        .set_json(valid).to_request()).await;
    assert_eq!(resp.status(), StatusCode::BAD_REQUEST);
}


#[actix_web::test]
async fn forecast_reveal_without_receipt_retains_baseline_submission() {
    let (commit, mut body, _) = forecast_route_fixture();
    body.as_object_mut().unwrap().remove("verification_receipt");
    let state = forecast_state();
    let app = test::init_service(test_app(state.clone())).await;
    let post_reveal = || test::TestRequest::post()
        .uri("/transactions/forecast/reveal").insert_header(bearer(TEST_FORECASTER_TOKEN))
        .set_json(&body).to_request();
    // Without its commit the reveal is refused and not queued.
    let resp = test::call_service(&app, post_reveal()).await;
    assert_eq!(resp.status(), StatusCode::BAD_REQUEST);
    let error: serde_json::Value = test::read_body_json(resp).await;
    assert!(error.to_string().contains("SP_REVEAL_COMMIT_UNKNOWN"), "{error}");
    assert!(state.mempool.read().await.get_all_transactions().is_empty());
    // Commit first, then the receipt-less reveal is accepted.
    let resp = test::call_service(&app, test::TestRequest::post()
        .uri("/transactions/forecast/commit").insert_header(bearer(TEST_FORECASTER_TOKEN))
        .set_json(commit).to_request()).await;
    assert_eq!(resp.status(), StatusCode::CREATED);
    let resp = test::call_service(&app, post_reveal()).await;
    assert_eq!(resp.status(), StatusCode::CREATED);
    assert_eq!(state.mempool.read().await.get_all_transactions().len(), 2);
}

/// Key-bound relay fixture: a forecaster whose address is derived from its
/// own key, a commit signed by that key, and the matching reveal. The reveal
/// carries the commit's `auth_pubkey`/`auth_signature`, which is how a relay
/// (one shared, unbound Contributor bearer) shows the forecaster's consent.
/// Returns (commit body, reveal body, canonical forecaster address).
fn relayed_forecast_fixture(seed: u64) -> (serde_json::Value, serde_json::Value, String) {
    relayed_forecast_fixture_n(seed, 0)
}

/// One timestamp for every relayed fixture in this test binary. The commit id
/// hashes the timestamp, so reading the wall clock per call would give the same
/// `(seed, n)` a different commit id whenever a second boundary passed between
/// calls, and a test resending "the same" commit would really send a new one.
fn relayed_fixture_timestamp() -> i64 {
    static TIMESTAMP: std::sync::OnceLock<i64> = std::sync::OnceLock::new();
    *TIMESTAMP.get_or_init(|| chrono::Utc::now().timestamp())
}

/// [`relayed_forecast_fixture`] for the `n`th distinct forecast by the same key.
fn relayed_forecast_fixture_n(seed: u64, n: u64) -> (serde_json::Value, serde_json::Value, String) {
    use wrfcoin_native_chain::blockchain::transaction::{CommitPayload, Transaction};
    use wrfcoin_native_chain::common::types::Address;
    let (_, base_reveal, _) = forecast_route_fixture();
    let sk = PrivateKey::generate(&mut StdRng::seed_from_u64(seed));
    let forecaster = Address::from_public_key(&PublicKey::from_private_key(&sk)).to_hex();
    let timestamp = relayed_fixture_timestamp();
    let data = serde_json::json!({"temperature": 21.5, "seed": seed, "n": n});
    let nonce = format!("relay-nonce-{seed}-{n}");
    let commit_id = Transaction::compute_commit_id(&data, &nonce, "station-forecast", timestamp, "forecast");
    let mut commit = CommitPayload {
        commit_id: commit_id.clone(), station_id: "station-forecast".into(), timestamp,
        contribution_type: "forecast".into(), auth_pubkey: None, auth_signature: None,
    };
    commit.sign_authorization(&sk);
    let commit_json = serde_json::json!({
        "forecaster": forecaster, "station_id": "station-forecast", "commit_hash": commit_id,
        "auth_pubkey": commit.auth_pubkey, "auth_signature": commit.auth_signature,
    });
    let reveal_json = serde_json::json!({
        "forecaster": forecaster, "station_id": "station-forecast", "commit_hash": commit_id,
        "payload": data, "nonce": nonce, "timestamp": timestamp,
        "manifest": base_reveal["manifest"],
        "auth_pubkey": commit.auth_pubkey, "auth_signature": commit.auth_signature,
    });
    (commit_json, reveal_json, forecaster)
}

async fn post_forecast(
    state: &web::Data<state::AppState>,
    route: &str,
    token: &str,
    body: &serde_json::Value,
) -> (StatusCode, serde_json::Value) {
    let app = test::init_service(App::new().app_data(state.clone())
        .configure(routes::configure_launch_routes)).await;
    let resp = test::call_service(&app, test::TestRequest::post()
        .uri(&format!("/transactions/forecast/{route}")).insert_header(bearer(token))
        .set_json(body).to_request()).await;
    let status = resp.status();
    let body: serde_json::Value = test::read_body_json(resp).await;
    (status, body)
}

/// A relay with an unbound Contributor bearer (and a bearer bound to some
/// other wallet) can submit a commit and reveal that the forecaster's own key
/// signed. Both transactions are sent as the key's address, and the commit
/// satisfies the forecaster key binding rule used at block validation.
#[actix_web::test]
async fn relayed_forecast_signed_by_forecaster_key_is_accepted() {
    use wrfcoin_native_chain::blockchain::transaction::TransactionType;
    for (seed, token) in [(81_001, TEST_CONTRIBUTOR_TOKEN), (81_002, TEST_FORECASTER_TOKEN)] {
        let (mut commit, mut reveal, forecaster) = relayed_forecast_fixture(seed);
        // Any hex spelling of the address resolves to one canonical sender.
        let upper = format!("0x{}", forecaster.trim_start_matches("0x").to_ascii_uppercase());
        commit["forecaster"] = serde_json::json!(upper);
        reveal["forecaster"] = serde_json::json!(forecaster.trim_start_matches("0x"));
        let state = forecast_state();
        let (status, body) = post_forecast(&state, "commit", token, &commit).await;
        assert_eq!(status, StatusCode::CREATED, "commit via {token}: {body}");
        let (status, body) = post_forecast(&state, "reveal", token, &reveal).await;
        assert_eq!(status, StatusCode::CREATED, "reveal via {token}: {body}");
        let txs = state.mempool.read().await.get_all_transactions();
        assert_eq!(txs.len(), 2);
        for tx in &txs {
            assert_eq!(tx.sender_address.to_hex(), forecaster);
            assert!(tx.outputs.iter().all(|o| o.address == forecaster), "{:?}", tx.outputs);
        }
        let commit_tx = txs.iter().find(|tx| tx.tx_type == TransactionType::ForecastCommit).unwrap();
        assert!(commit_tx.forecast_commit_key_bound(), "relayed commit must be key-bound");
        assert!(txs.iter().any(|tx| tx.tx_type == TransactionType::ForecastReveal));
    }
}

/// A relayed submission is refused when the key does not belong to the
/// forecaster it names, or when the signature is not the forecaster's.
#[actix_web::test]
async fn relayed_forecast_refused_when_key_does_not_match_forecaster() {
    let (commit, reveal, _) = relayed_forecast_fixture(82_001);
    let (_, _, other_forecaster) = relayed_forecast_fixture(82_002);
    let (other_commit, _, _) = relayed_forecast_fixture(82_003);
    for (route, base) in [("commit", &commit), ("reveal", &reveal)] {
        // Valid signature, but by a key whose address is not the forecaster.
        let mut wrong_forecaster = base.clone();
        wrong_forecaster["forecaster"] = serde_json::json!(other_forecaster);
        // The forecaster's own pubkey with a signature made by another key.
        let mut foreign_signature = base.clone();
        foreign_signature["auth_signature"] = other_commit["auth_signature"].clone();
        // No key at all: nothing binds the forecaster to an unbound bearer.
        let mut no_key = base.clone();
        no_key.as_object_mut().unwrap().remove("auth_pubkey");
        let mut no_signature = base.clone();
        no_signature.as_object_mut().unwrap().remove("auth_signature");
        let cases = [
            ("wrong_forecaster", wrong_forecaster, StatusCode::FORBIDDEN, "FORECASTER_BEARER_UNBOUND"),
            ("foreign_signature", foreign_signature, StatusCode::UNPROCESSABLE_ENTITY, "INVALID_FORECAST_AUTHORIZATION"),
            ("no_key", no_key, StatusCode::FORBIDDEN, "FORECASTER_BEARER_UNBOUND"),
            ("no_signature", no_signature, StatusCode::UNPROCESSABLE_ENTITY, "INVALID_FORECAST_AUTHORIZATION"),
        ];
        for (label, body, expected, code) in cases {
            let state = forecast_state();
            let (status, error) = post_forecast(&state, route, TEST_CONTRIBUTOR_TOKEN, &body).await;
            assert_eq!(status, expected, "{route}/{label}: {error}");
            assert!(error.to_string().contains(code), "{route}/{label}: {error}");
            assert!(state.mempool.read().await.get_all_transactions().is_empty(), "{route}/{label} must not enqueue");
        }
    }
    // A bearer bound to another wallet keeps its own refusal code.
    let mut wrong = commit.clone();
    wrong["forecaster"] = serde_json::json!(other_forecaster);
    let state = forecast_state();
    let (status, error) = post_forecast(&state, "commit", TEST_FORECASTER_TOKEN, &wrong).await;
    assert_eq!(status, StatusCode::FORBIDDEN);
    assert!(error.to_string().contains("FORECASTER_NOT_BOUND_TO_BEARER"), "{error}");
}

/// The relayed submission is bound to one commit id: a signature over a
/// different commit id is refused on commit, and a reveal whose data does
/// not re-derive the signed commit id is refused on reveal.
#[actix_web::test]
async fn relayed_forecast_refused_when_commit_id_does_not_rederive() {
    let (commit, reveal, _) = relayed_forecast_fixture(83_001);
    let (other_commit, _, _) = relayed_forecast_fixture(83_002);

    // Commit: the signature covers this commit_hash, so swapping it fails.
    let mut swapped = commit.clone();
    swapped["commit_hash"] = other_commit["commit_hash"].clone();
    let state = forecast_state();
    let (status, error) = post_forecast(&state, "commit", TEST_CONTRIBUTOR_TOKEN, &swapped).await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "{error}");
    assert!(error.to_string().contains("INVALID_FORECAST_AUTHORIZATION"), "{error}");
    assert!(state.mempool.read().await.get_all_transactions().is_empty());

    // Reveal: signed commit id, but the revealed data or nonce changed.
    for (label, field, value) in [
        ("payload", "payload", serde_json::json!({"temperature": 99.0})),
        ("nonce", "nonce", serde_json::json!("tampered-nonce")),
    ] {
        let mut tampered = reveal.clone();
        tampered[field] = value;
        let state = forecast_state();
        let (status, error) = post_forecast(&state, "reveal", TEST_CONTRIBUTOR_TOKEN, &tampered).await;
        assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "{label}: {error}");
        assert!(error.to_string().contains("does not match commit_hash"), "{label}: {error}");
        assert!(state.mempool.read().await.get_all_transactions().is_empty(), "{label} must not enqueue");
    }
}

/// The direct path is unchanged: a wallet-bound bearer still submits for its
/// own wallet under the bearer's claim, whatever key signed, and the reveal
/// needs no auth fields.
#[actix_web::test]
async fn direct_forecast_path_is_unchanged_by_key_bound_relay() {
    let (commit, reveal, _) = forecast_route_fixture();
    let mut reveal = reveal;
    reveal.as_object_mut().unwrap().remove("verification_receipt");
    assert!(reveal.get("auth_pubkey").is_none());
    let state = forecast_state();
    let (status, body) = post_forecast(&state, "commit", TEST_FORECASTER_TOKEN, &commit).await;
    assert_eq!(status, StatusCode::CREATED, "{body}");
    let (status, body) = post_forecast(&state, "reveal", TEST_FORECASTER_TOKEN, &reveal).await;
    assert_eq!(status, StatusCode::CREATED, "{body}");
    for tx in state.mempool.read().await.get_all_transactions() {
        assert_eq!(tx.outputs[0].address, TEST_FORECASTER_WALLET);
    }
}

/// A second Contributor bearer with no wallet claim: another relay.
const TEST_RELAY_B_TOKEN: &str = "test-relay-b-token";
/// A Contributor bearer bound to the relayed fixture's forecaster (seed 84_000).
const TEST_RELAYED_OWNER_TOKEN: &str = "test-relayed-owner-token";

/// Forecast state with two relay bearers, a bearer bound to the forecaster of
/// `relayed_forecast_fixture_n(84_000, _)`, and a forecast quota of `limit`.
async fn relay_quota_state(limit: usize) -> (web::Data<state::AppState>, String) {
    use wrfcoin_native_chain::security::api_auth::Identity;
    let (_, _, forecaster) = relayed_forecast_fixture_n(84_000, 0);
    let mut store = (*forecast_token_store()).clone();
    store.insert(TEST_RELAY_B_TOKEN.to_string(), AuthPrincipal::with_role(ApiRole::Contributor));
    store.insert(TEST_RELAYED_OWNER_TOKEN.to_string(),
        AuthPrincipal::with_identity(ApiRole::Contributor, Identity::wallet(&forecaster)));
    let state = test_state_with_tokens(None, Arc::new(store));
    state.forecast_quotas.write().await.config.limit = limit;
    (state, forecaster)
}

/// The relayed fixture is a pure function of `(seed, n)`: rebuilding it after
/// the wall clock has moved to the next second yields the same commit id.
#[actix_web::test]
async fn relayed_forecast_fixture_is_stable_across_a_second_boundary() {
    let (first, _, _) = relayed_forecast_fixture_n(84_500, 0);
    let to_next_second = 1_000 - chrono::Utc::now().timestamp_subsec_millis().min(999) as u64;
    tokio::time::sleep(std::time::Duration::from_millis(to_next_second + 20)).await;
    let (again, _, _) = relayed_forecast_fixture_n(84_500, 0);
    assert_eq!(first["commit_hash"], again["commit_hash"]);
}

/// Relayed submissions spend the submitting bearer's budget, never the
/// forecaster's: resending an accepted authorization from another bearer is
/// refused as a duplicate without charging anyone, the forecaster's own
/// (direct) budget stays whole, and each relay bearer has its own budget.
#[actix_web::test]
async fn relayed_replay_from_another_bearer_does_not_spend_forecaster_quota() {
    let (state, _) = relay_quota_state(2).await;
    let commit = |n| relayed_forecast_fixture_n(84_000, n).0;
    let (status, body) = post_forecast(&state, "commit", TEST_CONTRIBUTOR_TOKEN, &commit(0)).await;
    assert_eq!(status, StatusCode::CREATED, "{body}");
    for token in [TEST_RELAY_B_TOKEN, TEST_CONTRIBUTOR_TOKEN] {
        for _ in 0..5 {
            let (status, body) = post_forecast(&state, "commit", token, &commit(0)).await;
            assert_eq!(status, StatusCode::CONFLICT, "{token}: {body}");
            assert!(body.to_string().contains("FORECAST_COMMIT_DUPLICATE"), "{body}");
        }
    }
    // The forecaster's own bearer (direct path) still has its whole budget,
    // and is still charged to the forecaster as before.
    for n in 1..=2 {
        let (status, body) = post_forecast(&state, "commit", TEST_RELAYED_OWNER_TOKEN, &commit(n)).await;
        assert_eq!(status, StatusCode::CREATED, "direct {n}: {body}");
    }
    let (status, _) = post_forecast(&state, "commit", TEST_RELAYED_OWNER_TOKEN, &commit(3)).await;
    assert_eq!(status, StatusCode::TOO_MANY_REQUESTS, "direct budget is the forecaster's");
    // Relay B spent nothing on its replays: its full budget is still there.
    for n in 10..=11 {
        let (status, body) = post_forecast(&state, "commit", TEST_RELAY_B_TOKEN, &commit(n)).await;
        assert_eq!(status, StatusCode::CREATED, "relay B {n}: {body}");
    }
    let (status, _) = post_forecast(&state, "commit", TEST_RELAY_B_TOKEN, &commit(12)).await;
    assert_eq!(status, StatusCode::TOO_MANY_REQUESTS, "relay B's own budget");
    // Relay A spent one (its accepted commit) and has one left.
    let (status, body) = post_forecast(&state, "commit", TEST_CONTRIBUTOR_TOKEN, &commit(20)).await;
    assert_eq!(status, StatusCode::CREATED, "{body}");
    let (status, _) = post_forecast(&state, "commit", TEST_CONTRIBUTOR_TOKEN, &commit(21)).await;
    assert_eq!(status, StatusCode::TOO_MANY_REQUESTS);
}

/// A relayed commit whose id is already on chain (committed or revealed) is
/// refused before anything is charged.
#[actix_web::test]
async fn relayed_duplicate_commit_id_is_refused_without_charging() {
    let (state, _) = relay_quota_state(1).await;
    let (pending, _, _) = relayed_forecast_fixture_n(84_000, 0);
    let (revealed, _, _) = relayed_forecast_fixture_n(84_000, 1);
    {
        let mut chain = state.blockchain.write().await;
        let record = |id: &str| CommitRecord {
            commit_id: id.to_string(), station_id: "station-forecast".into(),
            contribution_type: "forecast".into(), provenance_class: Default::default(),
            committed_at: 1, commit_expires_at: 1_000, reveal_expires_at: 2_000,
        };
        let id = pending["commit_hash"].as_str().unwrap();
        chain.state.pending_commits.insert(id.to_string(), record(id));
        let id = revealed["commit_hash"].as_str().unwrap().to_string();
        let reveal_record: wrfcoin_shared_protocol::contributions::commit_reveal::RevealRecord =
            serde_json::from_value(serde_json::json!({
                "commit_id": id, "station_id": "station-forecast", "revealed_at": 2, "reveal_id": "r",
            })).unwrap_or_else(|e| panic!("RevealRecord fixture: {e}"));
        chain.state.pending_reveals.insert(id, reveal_record);
    }
    for body in [&pending, &revealed] {
        for _ in 0..3 {
            let (status, error) = post_forecast(&state, "commit", TEST_CONTRIBUTOR_TOKEN, body).await;
            assert_eq!(status, StatusCode::CONFLICT, "{error}");
            assert!(error.to_string().contains("FORECAST_COMMIT_DUPLICATE"), "{error}");
        }
    }
    assert!(state.mempool.read().await.get_all_transactions().is_empty());
    // Nothing was charged: the bearer's single-request budget is intact.
    let (fresh, _, _) = relayed_forecast_fixture_n(84_000, 2);
    let (status, body) = post_forecast(&state, "commit", TEST_CONTRIBUTOR_TOKEN, &fresh).await;
    assert_eq!(status, StatusCode::CREATED, "{body}");
}

/// A relayed reveal whose data does not re-derive its commit_hash (or that
/// omits the timestamp) is refused before anything is charged; a relayed
/// reveal already pending is refused as a duplicate, also uncharged.
#[actix_web::test]
async fn relayed_reveal_that_does_not_rederive_charges_nothing() {
    let (state, _) = relay_quota_state(1).await;
    let (commit, reveal, _) = relayed_forecast_fixture_n(84_000, 0);
    let mut tampered = reveal.clone();
    tampered["payload"] = serde_json::json!({"temperature": -40.0});
    let mut untimed = reveal.clone();
    untimed.as_object_mut().unwrap().remove("timestamp");
    for body in [&tampered, &tampered, &tampered, &untimed, &untimed] {
        let (status, error) = post_forecast(&state, "reveal", TEST_CONTRIBUTOR_TOKEN, body).await;
        assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "{error}");
        assert!(error.to_string().contains("does not match commit_hash"), "{error}");
    }
    // Each relay submits the commit before its reveal (commit and reveal
    // budgets are separate).
    let (status, body) = post_forecast(&state, "commit", TEST_CONTRIBUTOR_TOKEN, &commit).await;
    assert_eq!(status, StatusCode::CREATED, "{body}");
    let (status, body) = post_forecast(&state, "reveal", TEST_CONTRIBUTOR_TOKEN, &reveal).await;
    assert_eq!(status, StatusCode::CREATED, "budget intact: {body}");
    // Resending the accepted reveal from another relay: duplicate, uncharged.
    for _ in 0..3 {
        let (status, error) = post_forecast(&state, "reveal", TEST_RELAY_B_TOKEN, &reveal).await;
        assert_eq!(status, StatusCode::CONFLICT, "{error}");
        assert!(error.to_string().contains("FORECAST_REVEAL_DUPLICATE"), "{error}");
    }
    let (other_commit, other, _) = relayed_forecast_fixture_n(84_000, 1);
    let (status, body) = post_forecast(&state, "commit", TEST_RELAY_B_TOKEN, &other_commit).await;
    assert_eq!(status, StatusCode::CREATED, "{body}");
    let (status, body) = post_forecast(&state, "reveal", TEST_RELAY_B_TOKEN, &other).await;
    assert_eq!(status, StatusCode::CREATED, "relay B budget intact: {body}");
}

/// #2456 — the per-commit reward-evidence read model is fail-closed: every
/// leg of `record -> quorum/credit -> block -> finality -> account` must be
/// proven before `rewarded` flips, and each missing leg is named.
#[actix_web::test]
async fn reward_evidence_is_fail_closed_until_every_leg_is_proven_2456() {
    use wrfcoin_native_chain::blockchain::block::Block;
    use wrfcoin_native_chain::blockchain::state::{ContributionRewardRecord, StateTransition};
    use wrfcoin_native_chain::common::types::{Address, Balance};

    let state = test_state(None);
    let app = test::init_service(App::new().app_data(state.clone())
        .configure(routes::configure_launch_routes)).await;
    let get = |commit: &str| test::TestRequest::get()
        .uri(&format!("/transactions/contributions/{commit}/reward-evidence"))
        .insert_header(bearer(TEST_READER_TOKEN)).to_request();

    // Unknown commit: 404, no evidence object at all.
    let resp = test::call_service(&app, get("no-such-commit")).await;
    assert_eq!(resp.status(), StatusCode::NOT_FOUND);
    // No bearer: the route is authenticated.
    let resp = test::call_service(&app, test::TestRequest::get()
        .uri("/transactions/contributions/x/reward-evidence").to_request()).await;
    assert_eq!(resp.status(), StatusCode::UNAUTHORIZED);

    let payee = Address([0x24; 20]);
    let real = "commit-real-2456";
    let synthetic = "commit-synthetic-2456";
    {
        let mut chain = state.blockchain.write().await;
        // A synthetic decision is recorded at zero and finalized immediately.
        chain.apply_state_transition(StateTransition::ApplyContributionRewardDecision {
            record: ContributionRewardRecord {
                address: payee, amount: Balance::new(0),
                reason: format!("contribution:{synthetic}"),
                station_id: "station-2456".into(),
                provenance_class: wrfcoin_shared_protocol::station_registry::ContributionProvenanceClass::Synthetic,
            },
            current_block: 0,
        }).unwrap();
        // A real decision without quorum stays pending: recorded, not credited.
        chain.apply_state_transition(StateTransition::ApplyContributionRewardDecision {
            record: ContributionRewardRecord {
                address: payee, amount: Balance::new(45),
                reason: format!("contribution:{real}"),
                station_id: "station-2456".into(),
                provenance_class: wrfcoin_shared_protocol::station_registry::ContributionProvenanceClass::Real,
            },
            current_block: 0,
        }).unwrap();
    }
    let body: serde_json::Value = test::read_body_json(test::call_service(&app, get(synthetic)).await).await;
    assert_eq!(body["rewarded"], false);
    assert_eq!(body["rewarded_blocker"], "provenance_not_reward_eligible");
    assert_eq!(body["reward"]["amount"], "0");
    assert_eq!(body["contribution"]["reward_status"], "excluded_non_real");

    let body: serde_json::Value = test::read_body_json(test::call_service(&app, get(real)).await).await;
    assert_eq!(body["rewarded"], false, "{body}");
    assert_eq!(body["rewarded_blocker"], "reward_not_finalized");
    assert_eq!(body["reward"]["finalized"], false);
    assert_eq!(body["contribution"]["reward_status"], "pending_quorum");
    assert!(body["account"].is_null(), "no credit yet: {body}");
    assert_eq!(body["chain"]["height"], 0);

    // Quorum and the credit land (the state legs), but no block carries the
    // record yet: still not rewarded, and the blocker says so.
    {
        let mut chain = state.blockchain.write().await;
        chain.state.finalized_contribution_rewards.insert(real.to_string());
        let account = chain.state.create_account(payee, Balance::new(45));
        account.earned_balance_total = Balance::new(45);
    }
    let body: serde_json::Value = test::read_body_json(test::call_service(&app, get(real)).await).await;
    assert_eq!(body["rewarded"], false, "{body}");
    assert_eq!(body["rewarded_blocker"], "block_not_found_in_scan_window");
    assert_eq!(body["account"]["earned_balance_total"], "45");
    assert_eq!(body["account"]["credit_covers_reward"], true);
    assert_eq!(body["block_search"]["complete"], true);

    // Three blocks; the second carries the record in its reward_entries.
    for height in 1..=3u64 {
        let mut chain = state.blockchain.write().await;
        let mut block = Block::new(1, chain.tip, vec![], 1, height);
        if height == 2 {
            let records = vec![ContributionRewardRecord {
                address: payee, amount: Balance::new(45),
                reason: format!("contribution:{real}"),
                station_id: "station-2456".into(),
                provenance_class: wrfcoin_shared_protocol::station_registry::ContributionProvenanceClass::Real,
            }];
            block.metadata.insert("reward_entries".into(), serde_json::to_string(&records).unwrap());
        }
        block.set_hash(block.calculate_hash());
        chain.add_block(block).unwrap();
    }
    let body: serde_json::Value = test::read_body_json(test::call_service(&app, get(real)).await).await;
    assert_eq!(body["rewarded"], false, "{body}");
    assert_eq!(body["rewarded_blocker"], "block_not_finalized");
    assert_eq!(body["block"]["height"], 2);
    assert_eq!(body["block"]["finalized"], false);
    assert_eq!(body["chain"]["height"], 3);
    assert_eq!(body["chain"]["finalized_height"], 0);
    assert_eq!(body["block_search"]["scanned_to"], 3);

    // Finality reaches the block: every leg is proven.
    state.blockchain.write().await.set_finalized_height(2);
    let body: serde_json::Value = test::read_body_json(test::call_service(&app, get(real)).await).await;
    assert_eq!(body["rewarded"], true, "{body}");
    assert!(body["rewarded_blocker"].is_null());
    assert_eq!(body["block"]["finalized"], true);
    assert_eq!(body["reward"]["amount"], "45");
    assert_eq!(body["reward"]["reason"], format!("contribution:{real}"));
    assert_eq!(body["contribution"]["reward_status"], "paid");
    assert_eq!(body["chain"]["finalized_height"], 2);
    // Registration-only evidence can never reach here: the synthetic record
    // is still not rewarded on the same chain.
    let body: serde_json::Value = test::read_body_json(test::call_service(&app, get(synthetic)).await).await;
    assert_eq!(body["rewarded"], false);
}

/// #2148 — Sybil caps on the contribution commit edge: an identity is capped
/// at its station count through the production route, a station is capped at
/// its commits per window, the identity is the bearer's wallet claim when the
/// token carries one, and a refused commit never reaches the mempool.
#[actix_web::test]
async fn contribution_commits_are_capped_per_identity_and_per_station_2148() {
    use std::sync::Mutex;
    use wrfcoin_native_chain::security::api_auth::Identity;
    use wrfcoin_native_chain::security::sybil::SybilLimiter;

    let state = test_state(None);
    let app = test::init_service(App::new().app_data(state.clone())
        .configure(routes::configure_launch_routes)).await;
    let contributor = "wrf1sybil2148";
    let max = wrfcoin_native_chain::security::sybil::ContributionSybilPolicy::default()
        .max_stations_per_identity as usize;
    assert!(max < 30, "the per-contributor commit limiter (30/min) must not trip first");
    let post = |station: String, seed: u64| {
        let commit_hash = format!("{:064x}", seed);
        let (auth_pubkey, auth_signature) = commit_auth_fields(&station, &commit_hash, seed);
        test::TestRequest::post()
            .uri("/transactions/contribution/commit")
            .insert_header(bearer(TEST_CONTRIBUTOR_TOKEN))
            .set_json(serde_json::json!({
                "contributor": contributor,
                "station_id": station,
                "commit_hash": commit_hash,
                "auth_pubkey": auth_pubkey,
                "auth_signature": auth_signature,
            }))
            .to_request()
    };
    // Up to the cap: accepted. The cap-plus-one station: refused, nothing enqueued.
    for i in 0..max {
        let resp = test::call_service(&app, post(format!("station-2148-{i}"), 2148_00 + i as u64)).await;
        assert_eq!(resp.status(), StatusCode::CREATED, "station {i}");
    }
    let before = state.mempool.read().await.get_all_transactions().len();
    let resp = test::call_service(&app, post(format!("station-2148-{max}"), 2148_99)).await;
    assert_eq!(resp.status(), StatusCode::FORBIDDEN);
    let error: serde_json::Value = test::read_body_json(resp).await;
    assert!(error.to_string().contains("SYBIL_STATION_LIMIT"), "{error}");
    assert_eq!(state.mempool.read().await.get_all_transactions().len(), before, "refused commit must not enqueue");
    // A station this identity already commits for is still accepted.
    let resp = test::call_service(&app, post("station-2148-0".to_string(), 2148_98)).await;
    assert_eq!(resp.status(), StatusCode::CREATED);

    // Per-station cap and identity attribution, on a private limiter with a
    // tight policy (the node-wide one keeps the testnet defaults).
    let limiter = Mutex::new(SybilLimiter::new(routes::sybil::policy_from_values(Some(8), Some(2), Some(60), None)));
    let req = test::TestRequest::post().uri("/transactions/contribution/commit")
        .insert_header(bearer(TEST_CONTRIBUTOR_TOKEN)).to_http_request();
    routes::sybil::enforce_with(&limiter, &req, &state, "wrf1a", "station-shared", 1_000).unwrap();
    routes::sybil::enforce_with(&limiter, &req, &state, "wrf1b", "station-shared", 1_010).unwrap();
    let refused = routes::sybil::enforce_with(&limiter, &req, &state, "wrf1c", "station-shared", 1_020).unwrap_err();
    assert_eq!(refused.status(), StatusCode::TOO_MANY_REQUESTS);
    assert_eq!(refused.headers().get("Retry-After").and_then(|v| v.to_str().ok()), Some("40"));
    let body = actix_web::body::to_bytes(refused.into_body()).await.unwrap();
    assert!(String::from_utf8_lossy(&body).contains("SYBIL_STATION_COMMIT_CAP"));
    routes::sybil::enforce_with(&limiter, &req, &state, "wrf1c", "station-shared", 1_060).unwrap();

    // Identity: the wallet claim wins over the self-asserted contributor id,
    // case-folded; without a claim the contributor id is the identity.
    let mut store = (*test_token_store()).clone();
    store.insert("bound-2148".to_string(),
        AuthPrincipal::with_identity(ApiRole::Contributor, Identity::wallet("WRF1Wallet2148")));
    let bound_state = test_state_with_tokens(None, Arc::new(store));
    let bound_req = test::TestRequest::post().uri("/transactions/contribution/commit")
        .insert_header(bearer("bound-2148")).to_http_request();
    assert_eq!(routes::sybil::contribution_identity(&bound_req, &bound_state, "wrf1whatever"), "wallet:wrf1wallet2148");
    assert_eq!(routes::sybil::contribution_identity(&req, &state, " WRF1Self "), "contributor:wrf1self");
}

/// #2148 review F3: the shared OPERATOR token acts for many contributors, so a
/// wallet claim on it (`WRFCOIN_OPERATOR_WALLET_ADDRESS`) must not become the
/// Sybil identity. If it did, every station the node submits for would
/// collapse into one identity capped at `max_stations_per_identity` (8).
#[actix_web::test]
async fn operator_bearer_with_a_wallet_keys_the_sybil_identity_on_the_contributor_2148_f3() {
    use std::sync::Mutex;
    use wrfcoin_native_chain::security::api_auth::Identity;
    use wrfcoin_native_chain::security::sybil::SybilLimiter;

    const OPERATOR_WITH_WALLET: &str = "operator-with-wallet-2148";
    let mut store = (*test_token_store()).clone();
    store.insert(OPERATOR_WITH_WALLET.to_string(),
        AuthPrincipal::with_identity(ApiRole::Operator, Identity::wallet("WRF1OperatorWallet")));
    let state = test_state_with_tokens(None, Arc::new(store));
    let req = test::TestRequest::post().uri("/transactions/contribution/commit")
        .insert_header(bearer(OPERATOR_WITH_WALLET)).to_http_request();

    assert_eq!(routes::sybil::contribution_identity(&req, &state, " WRF1Alice "), "contributor:wrf1alice");

    // Shipped defaults (8 stations per identity): 3 x the cap of distinct
    // contributors, each with its own station, all through the operator bearer.
    let limiter = Mutex::new(SybilLimiter::new(routes::sybil::policy_from_values(None, None, None, None)));
    let cap = routes::sybil::policy_from_values(None, None, None, None).max_stations_per_identity as usize;
    assert_eq!(cap, 8);
    for i in 0..cap * 3 {
        let admitted = routes::sybil::enforce_with(
            &limiter, &req, &state, &format!("wrf1contributor{i}"), &format!("station-f3-{i}"), 10_000 + i as i64);
        assert!(admitted.is_ok(), "contributor {i} of {} refused through the operator bearer", cap * 3);
    }
}


fn observation_tx(station: &str, tag: &str) -> wrfcoin_native_chain::blockchain::transaction::Transaction {
    observation_tx_with(station, tag, serde_json::json!({"temperature_c": 20.5, "humidity_percent": 45.0,
        "ownerAddress": "must-not-leak", "totalRewards": "must-not-leak", "MAC": "must-not-leak"}))
}

fn observation_tx_with(
    station: &str,
    tag: &str,
    data: serde_json::Value,
) -> wrfcoin_native_chain::blockchain::transaction::Transaction {
    use wrfcoin_native_chain::blockchain::transaction::{Transaction, TransactionType};
    let commit = Transaction::compute_commit_id(&data, tag, station, 1700000000, "contribution");
    let mut tx = Transaction::new(vec![], vec![]);
    tx.tx_type = TransactionType::ContributionReveal;
    tx.data = Some(serde_json::to_string(&serde_json::json!({
        "commit_id": commit, "station_id": station, "timestamp": 1700000000,
        "contribution_type": "contribution", "data": data, "nonce": tag,
    })).unwrap());
    tx.set_id();
    tx
}

async fn observation_blocks(state: &web::Data<state::AppState>, count: u64, per_block: usize) {
    use wrfcoin_native_chain::blockchain::block::Block;
    for height in 1..=count {
        let mut chain = state.blockchain.write().await;
        let txs = (0..per_block).map(|i| observation_tx("station-read", &format!("{height}-{i}"))).collect();
        let mut block = Block::new(1, chain.tip, txs, 1, height);
        block.set_hash(block.calculate_hash());
        chain.add_block(block.clone()).unwrap();
        drop(chain);
        state.storage.write().await.persist_block(block, vec![], None).await.unwrap();
    }
}

#[actix_web::test]
async fn observations_require_reader_and_do_not_scan_unavailable_history_for_denied_callers() {
    let state = test_state(None);
    state.blockchain.write().await.height = 1;
    let app = test::init_service(test_app_status(state)).await;
    for (token, status) in [(None, StatusCode::UNAUTHORIZED),
        (Some("invalid-reader-token"), StatusCode::FORBIDDEN),
        // Contributor inherits Reader in the existing role policy.
        (Some(TEST_CONTRIBUTOR_TOKEN), StatusCode::SERVICE_UNAVAILABLE),
        (Some(TEST_READER_TOKEN), StatusCode::SERVICE_UNAVAILABLE)] {
        let mut req = test::TestRequest::get().uri("/transactions/contributions/station-read/observations");
        if let Some(token) = token { req = req.insert_header(bearer(token)); }
        assert_eq!(test::call_service(&app, req.to_request()).await.status(), status);
    }
}

#[actix_web::test]
async fn observations_paginate_within_height_and_redact_non_weather_data() {
    let state = test_state(None);
    observation_blocks(&state, 2, 2).await;
    let app = test::init_service(test_app_status(state)).await;
    let mut after = 0;
    let mut offset = 0;
    let mut commits = std::collections::HashSet::new();
    for expected_height in [1, 1, 2, 2] {
        let req = test::TestRequest::get()
            .uri(&format!("/transactions/contributions/station-read/observations?after={after}&offset={offset}&limit=1"))
            .insert_header(bearer(TEST_READER_TOKEN)).to_request();
        let resp = test::call_service(&app, req).await;
        assert_eq!(resp.status(), StatusCode::OK);
        let body: serde_json::Value = test::read_body_json(resp).await;
        let data = &body["data"];
        assert_eq!(data["items"].as_array().unwrap().len(), 1);
        let item = &data["items"][0];
        assert_eq!(item["height"], expected_height);
        assert_eq!(item["values"]["temperature_c"], 20.5);
        assert_eq!(item["observed_at"], 1700000000);
        assert!(item["attestation"].is_null(), "absence is unknown, not a fabricated attestation");
        assert!(item["provenance_class"].is_null());
        assert!(commits.insert(item["commit_id"].as_str().unwrap().to_owned()));
        assert!(!body.to_string().contains("must-not-leak"));
        for forbidden in ["ownerAddress", "totalRewards", "MAC", "sender_address", "radio_metadata"] {
            assert!(!body.to_string().contains(forbidden));
        }
        after = data["next_after"].as_u64().unwrap();
        offset = data["next_offset"].as_u64().unwrap();
    }
    assert_eq!((after, offset), (2, 0));
}

#[actix_web::test]
async fn observations_read_persisted_history_and_bound_pages_and_sparse_scans() {
    let state = test_state(None);
    *state.blockchain.write().await = Blockchain::with_capacity(1);
    observation_blocks(&state, 2, 101).await;
    assert!(state.blockchain.read().await.block_at_height(1).is_none());
    let app = test::init_service(test_app_status(state)).await;
    let resp = test::call_service(&app, test::TestRequest::get()
        .uri("/transactions/contributions/station-read/observations?limit=999999")
        .insert_header(bearer(TEST_READER_TOKEN)).to_request()).await;
    assert_eq!(resp.status(), StatusCode::OK);
    let body: serde_json::Value = test::read_body_json(resp).await;
    assert_eq!(body["data"]["items"].as_array().unwrap().len(), 100);
    assert_eq!(body["data"]["next_after"], 0);
    assert_eq!(body["data"]["next_offset"], 100);

    let sparse = test_state(None);
    observation_blocks(&sparse, 65, 0).await;
    let app = test::init_service(test_app_status(sparse)).await;
    let resp = test::call_service(&app, test::TestRequest::get()
        .uri("/transactions/contributions/station-read/observations")
        .insert_header(bearer(TEST_READER_TOKEN)).to_request()).await;
    let body: serde_json::Value = test::read_body_json(resp).await;
    assert_eq!(body["data"]["items"], serde_json::json!([]));
    assert_eq!(body["data"]["next_after"], 64);
    assert_eq!(body["data"]["has_more"], true);
}

/// The live collectors commit `humidity_pct` and `dew_point_c`, which the shared
/// parser does not know, so `values` has null for both. They are returned beside it in
/// `display_values`; `values`, which the forecast scorers read, does not change.
/// Payloads have the exact keys the collector and the phone app send; all values
/// are invented.
#[actix_web::test]
async fn observations_show_humidity_and_dew_point_under_the_collector_field_names() {
    use wrfcoin_native_chain::blockchain::block::Block;
    // tests/security/ambient-weather-comparison.cjs normalizeMetricReading, keys sorted.
    let collector = |over: serde_json::Value| {
        let mut data = serde_json::json!({
            "absolute_pressure_hpa": 992.6, "comparison_pressure_hpa": 1018.9, "dew_point_c": -10.8,
            "elevation_m": 220, "humidity_pct": 61, "indoor_humidity_pct": 33, "indoor_temperature_c": 20.4,
            "latitude": 0.1, "location": "must-not-leak", "longitude": 0.2, "precipitation_mm": 0,
            "pressure_comparison_method": "elevation_corrected_station_pressure", "pressure_hpa": 992.6,
            "pressure_kind": "station", "pressure_sea_level_hpa": 1019.2,
            "recorded_at": 1_773_299_100_000_i64, "relative_pressure_hpa": 992.6, "solar_radiation_wm2": 0,
            "source": "ambient_weather_network", "source_device": "WS-5000", "source_id": "must-not-leak",
            "temperature_c": -4.4, "upstream_device_id_hash": "must-not-leak", "uv_index": 0,
            "wind_direction_deg": 270, "wind_gust_ms": 1.4, "wind_speed_ms": 0.6
        });
        for (key, value) in over.as_object().unwrap() {
            data[key] = value.clone();
        }
        data
    };
    let null = serde_json::Value::Null;
    // (label, payload, display humidity_percent, display dewpoint_c)
    let cases = vec![
        ("collector", collector(serde_json::json!({})), serde_json::json!(61.0), serde_json::json!(-10.8)),
        ("sensor missing", collector(serde_json::json!({"humidity_pct": null, "dew_point_c": null})), null.clone(), null.clone()),
        // mobile lib/services/crypto/commit_id.dart: only the pressure is measured, the rest is a literal 0.
        ("phone filler", serde_json::json!({"humidity_pct": 0, "pressure_hpa": 1013.2, "rainfall_mm": 0,
            "temperature_c": 0, "wind_mps": 0}), null.clone(), null.clone()),
        // Both spellings, different values: the shared parser's value wins, whichever variable it is.
        ("both spellings", collector(serde_json::json!({"humidity": 40.0, "dewpoint_c": -15.0})), serde_json::json!(40.0), serde_json::json!(-15.0)),
        // A known spelling that is present but null means "no value": the other spelling still counts.
        ("known spelling null", collector(serde_json::json!({"humidity": null})), serde_json::json!(61.0), serde_json::json!(-10.8)),
        ("saturated, dew point rounded up", collector(serde_json::json!({"humidity_pct": 100, "dew_point_c": -4.3})), serde_json::json!(100.0), serde_json::json!(-4.3)),
        ("humidity out of range", collector(serde_json::json!({"humidity_pct": 100.5})), null.clone(), serde_json::json!(-10.8)),
        ("negative humidity", collector(serde_json::json!({"humidity_pct": -1})), null.clone(), serde_json::json!(-10.8)),
        ("dew point above temperature, passed through", collector(serde_json::json!({"dew_point_c": 3.0})), serde_json::json!(61.0), serde_json::json!(3.0)),
        ("not numbers", collector(serde_json::json!({"humidity_pct": "61", "dew_point_c": [1]})), null.clone(), null.clone()),
        ("dew point without a temperature", collector(serde_json::json!({"temperature_c": null})), serde_json::json!(61.0), serde_json::json!(-10.8)),
    ];
    let state = test_state(None);
    {
        let mut chain = state.blockchain.write().await;
        let txs = cases.iter().map(|(label, data, _, _)| observation_tx_with("station-read", label, data.clone())).collect();
        let mut block = Block::new(1, chain.tip, txs, 1, 1);
        block.set_hash(block.calculate_hash());
        chain.add_block(block).unwrap();
    }
    let app = test::init_service(test_app_status(state)).await;
    let resp = test::call_service(&app, test::TestRequest::get()
        .uri("/transactions/contributions/station-read/observations")
        .insert_header(bearer(TEST_READER_TOKEN)).to_request()).await;
    assert_eq!(resp.status(), StatusCode::OK);
    let body: serde_json::Value = test::read_body_json(resp).await;
    let items = body["data"]["items"].as_array().unwrap();
    assert_eq!(items.len(), cases.len());
    for (item, (label, data, humidity, dewpoint)) in items.iter().zip(&cases) {
        assert_eq!(
            item["display_values"],
            serde_json::json!({"humidity_percent": humidity, "dewpoint_c": dewpoint}),
            "{label}: display values"
        );
        // `values` is exactly what the shared parser gave: null under the collector's names.
        let parsed = wrfcoin_shared_protocol::weather::schema::parse_weather_payload(data)
            .unwrap().unwrap().observation;
        assert_eq!(item["values"]["humidity_percent"].as_f64(), parsed.humidity_percent, "{label}: scored humidity");
        assert_eq!(item["values"]["dewpoint_c"].as_f64(), parsed.dewpoint_c, "{label}: scored dew point");
        assert_eq!(parsed.humidity_percent.is_some(), *label == "both spellings", "{label}");
        for key in ["temperature_c", "pressure_hpa", "wind_speed_ms", "precipitation_mm"] {
            assert_eq!(item["values"][key].as_f64(), data.get(key).and_then(serde_json::Value::as_f64), "{label}: {key}");
        }
        assert_eq!(item["values"].as_object().unwrap().len(), 6, "{label}: the allowlist did not grow");
    }
    for forbidden in ["must-not-leak", "latitude", "indoor", "recorded_at"] {
        assert!(!body.to_string().contains(forbidden), "{forbidden}");
    }
}

#[actix_web::test]
async fn observations_validate_cursor_and_filter_station() {
    let state = test_state(None);
    observation_blocks(&state, 1, 1).await;
    let app = test::init_service(test_app_status(state)).await;
    for suffix in ["?offset=2", "?after=-1", "?limit=bad"] {
        let resp = test::call_service(&app, test::TestRequest::get()
            .uri(&format!("/transactions/contributions/station-read/observations{suffix}"))
            .insert_header(bearer(TEST_READER_TOKEN)).to_request()).await;
        assert_eq!(resp.status(), StatusCode::BAD_REQUEST);
    }
    let resp = test::call_service(&app, test::TestRequest::get()
        .uri("/transactions/contributions/another-station/observations")
        .insert_header(bearer(TEST_READER_TOKEN)).to_request()).await;
    let body: serde_json::Value = test::read_body_json(resp).await;
    assert_eq!(body["data"]["items"], serde_json::json!([]));
    assert_eq!(body["data"]["has_more"], false);
}

#[actix_web::test]
async fn forecast_routes_are_wired_through_configure_launch_routes() {
    let state = forecast_state();
    let (commit, reveal, _) = forecast_route_fixture();
    let app = test::init_service(App::new().app_data(state.clone())
        .configure(routes::configure_launch_routes)).await;
    for (path, body) in [("commit", commit.clone()), ("reveal", reveal)] {
        let resp = test::call_service(&app, test::TestRequest::post()
            .uri(&format!("/transactions/forecast/{path}"))
            .set_json(body).to_request()).await;
        assert_eq!(resp.status(), StatusCode::UNAUTHORIZED, "{path} must be wired and require bearer");
    }
    assert!(state.mempool.read().await.get_all_transactions().is_empty());
    let resp = test::call_service(&app, test::TestRequest::post()
        .uri("/transactions/forecast/commit").insert_header(bearer(TEST_FORECASTER_TOKEN))
        .set_json(commit).to_request()).await;
    assert_eq!(resp.status(), StatusCode::CREATED);
    assert_eq!(state.mempool.read().await.get_all_transactions().len(), 1);
}

#[actix_web::test]
async fn forecast_edge_tracks_the_consensus_oracle_set_after_rotation() {
    use wrfcoin_native_chain::blockchain::state::StateTransition;
    let (commit, body, _) = forecast_route_fixture();
    let oracle = body["verification_receipt"]["oracle_id"].as_str().unwrap().to_string();
    for keep_oracle in [false, true] {
        let state = forecast_state();
        {
            let mut chain = state.blockchain.write().await;
            chain.apply_state_transition(StateTransition::SetOracleConfig {
                oracle_set: vec![oracle.clone()], oracle_quorum: 1,
            }).unwrap();
            // PoP's adapter reads this current chain-managed set for each block.
            chain.apply_state_transition(StateTransition::SetOracleConfig {
                oracle_set: if keep_oracle { vec![oracle.clone()] } else {
                    let replacement = PrivateKey::generate(&mut StdRng::seed_from_u64(3070));
                    vec![PublicKey::from_private_key(&replacement).to_hex()]
                }, oracle_quorum: 1,
            }).unwrap();
            assert_eq!(chain.state.oracle_registry().oracle_set().contains(&oracle), keep_oracle);
        }
        let app = test::init_service(App::new().app_data(state.clone())
            .configure(routes::configure_launch_routes)).await;
        // The commit is pending in both cases, so only the oracle set decides the reveal.
        let resp = test::call_service(&app, test::TestRequest::post()
            .uri("/transactions/forecast/commit").insert_header(bearer(TEST_FORECASTER_TOKEN))
            .set_json(&commit).to_request()).await;
        assert_eq!(resp.status(), StatusCode::CREATED);
        let resp = test::call_service(&app, test::TestRequest::post()
            .uri("/transactions/forecast/reveal").insert_header(bearer(TEST_FORECASTER_TOKEN))
            .set_json(&body).to_request()).await;
        assert_eq!(resp.status(), if keep_oracle { StatusCode::CREATED } else { StatusCode::UNPROCESSABLE_ENTITY });
        let reveals = state.mempool.read().await.get_transactions_by_type(
            wrfcoin_native_chain::blockchain::transaction::TransactionType::ForecastReveal, 10).len();
        assert_eq!(reveals, usize::from(keep_oracle));
        assert_eq!(state.mempool.read().await.get_all_transactions().len(), 1 + usize::from(keep_oracle));
    }
}

#[actix_web::test]
async fn forecast_wallet_quotas_preserve_bodies_and_return_clear_429s() {
    let state = forecast_state();
    state.forecast_quotas.write().await.config.limit = 1;
    let app = test::init_service(test_app(state.clone())).await;
    let (commit, mut reveal, _) = forecast_route_fixture();
    reveal["verification_receipt"] = serde_json::Value::Null;
    for (kind, body) in [("commit", commit), ("reveal", reveal)] {
        let post = |body: &serde_json::Value| test::TestRequest::post()
            .uri(&format!("/transactions/forecast/{kind}"))
            .insert_header(bearer(TEST_FORECASTER_TOKEN)).set_json(body).to_request();
        assert_eq!(test::call_service(&app, post(&body)).await.status(), StatusCode::CREATED);
        let mut alias = body.clone();
        alias["forecaster"] = serde_json::json!(" WRF1FORECAST ");
        // Changing station cannot acquire a fresh wallet-wide budget.
        alias["station_id"] = serde_json::json!("another-station");
        let response = test::call_service(&app, post(&alias)).await;
        assert_eq!(response.status(), StatusCode::TOO_MANY_REQUESTS);
        assert!(response.headers().get("retry-after").unwrap().to_str().unwrap().parse::<u64>().unwrap() > 0);
        let error: serde_json::Value = test::read_body_json(response).await;
        assert!(error.to_string().contains("FORECAST_QUOTA_EXCEEDED"));
    }
    assert_eq!(state.mempool.read().await.get_all_transactions().len(), 2);
}

/// A phone's temperature, humidity, wind and rain are filler only when all four are 0. Weather
/// stations are never affected.
#[actix_web::test]
async fn phone_filler_is_not_a_temperature_and_a_measuring_phone_is() {
    use wrfcoin_native_chain::blockchain::block::Block;
    use wrfcoin_shared_protocol::station_registry::{
        ContributionProvenanceClass, DataQualityTier, StationLocation, WeatherStation,
    };
    const PHONE: &str = "mob-example0000000000000001";
    const WEATHER: &str = "PWS-EXAMPLE-01";
    let data = |temperature: f64, humidity: f64, wind: f64, rain: f64| serde_json::json!({
        "temperature_c": temperature, "humidity_pct": humidity, "pressure_hpa": 1001.2,
        "wind_mps": wind, "rainfall_mm": rain,
    });
    // (station, reading, is it filler)
    let mut no_humidity = data(0.0, 0.0, 0.0, 0.0);
    no_humidity.as_object_mut().unwrap().remove("humidity_pct");
    let cases = [
        (PHONE, data(0.0, 0.0, 0.0, 0.0), true),
        (PHONE, data(12.3, 0.0, 0.0, 0.0), false),
        (PHONE, data(0.0, 71.0, 0.0, 0.0), false),
        (PHONE, data(0.0, 0.0, 0.4, 0.0), false),
        (PHONE, data(0.0, 0.0, 0.0, 0.2), false),
        (PHONE, no_humidity, false),
        (WEATHER, data(0.0, 0.0, 0.0, 0.0), false),
    ];
    let state = test_state(None);
    {
        let mut chain = state.blockchain.write().await;
        for id in [PHONE, WEATHER] {
            chain.state.station_registry.register(WeatherStation {
                station_id: id.to_string(),
                owner_address: "0xaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa".to_string(),
                location: StationLocation { latitude: 10.0, longitude: -140.1, elevation_meters: None },
                hardware_model: "example".to_string(),
                calibration_date: None,
                is_active: true,
                reputation_score: 100,
                data_quality_tier: DataQualityTier::Gold,
                provenance_class: ContributionProvenanceClass::Real,
                ring_public_key: None,
            }).unwrap();
        }
        let txs = cases.iter().enumerate()
            .map(|(i, (station, data, _))| observation_tx_with(station, &i.to_string(), data.clone()))
            .collect();
        let mut block = Block::new(1, chain.tip, txs, 1, 1);
        block.set_hash(block.calculate_hash());
        chain.add_block(block.clone()).unwrap();
        drop(chain);
        state.storage.write().await.persist_block(block, vec![], None).await.unwrap();
    }
    let app = test::init_service(App::new().app_data(state.clone())
        .configure(routes::configure_launch_routes)).await;
    let mut answers = Vec::new();
    for path in ["observations?finalized_only=false".to_string(), format!("{PHONE}/observations"), format!("{WEATHER}/observations")] {
        let resp = test::call_service(&app, test::TestRequest::get()
            .uri(&format!("/transactions/contributions/{path}"))
            .insert_header(bearer(TEST_READER_TOKEN)).to_request()).await;
        assert_eq!(resp.status(), StatusCode::OK);
        let body: serde_json::Value = test::read_body_json(resp).await;
        assert_eq!(body["data"]["next_after"], 1, "the scan moves past filler");
        answers.push(body["data"]["items"].as_array().unwrap().clone());
    }
    // The all-stations feed has every temperature that was measured, and says it applied the rule.
    let temperatures: Vec<_> = answers[0].iter().map(|i| i["temperature_c"].as_f64().unwrap()).collect();
    assert_eq!(temperatures, [12.3, 0.0, 0.0, 0.0, 0.0, 0.0]);
    assert!(answers[0].iter().all(|i| i["phone_filler"] == false));
    // One station's own feed keeps the reading and its pressure, and marks the filler.
    let own: Vec<_> = answers[1].iter().chain(answers[2].iter()).collect();
    assert_eq!(own.len(), cases.len());
    for (item, (_, data, filler)) in own.iter().zip(&cases) {
        assert_eq!(item["phone_filler"], *filler, "{data}");
        assert_eq!(item["values"]["pressure_hpa"], 1001.2);
        let expected = if *filler { serde_json::Value::Null } else { data["temperature_c"].clone() };
        assert_eq!(item["values"]["temperature_c"], expected, "{data}");
    }
}

#[actix_web::test]
async fn all_observations_cursor_requires_reader_and_matches_before_station_route() {
    let state = test_state(None);
    let app = test::init_service(
        App::new()
            .app_data(state.clone())
            .configure(routes::configure_launch_routes),
    )
    .await;
    for (token, expected) in [
        (None, StatusCode::UNAUTHORIZED),
        (Some("invalid-reader-token"), StatusCode::FORBIDDEN),
        (Some(TEST_READER_TOKEN), StatusCode::OK),
    ] {
        let mut req = test::TestRequest::get().uri("/transactions/contributions/observations");
        if let Some(t) = token {
            req = req.insert_header(bearer(t));
        }
        let resp = test::call_service(&app, req.to_request()).await;
        assert_eq!(resp.status(), expected);
        if expected == StatusCode::OK {
            let body: serde_json::Value = test::read_body_json(resp).await;
            assert_eq!(body["data"]["items"], serde_json::json!([]));
            assert_eq!(body["data"]["settled_height"], 0);
            assert!(body["data"]["settled_block_timestamp"].is_null());
            assert_eq!(body["data"]["has_more"], false);
        }
    }
}

#[actix_web::test]
async fn all_observations_cursor_scans_multiple_stations_with_tenth_degree_and_finalized_cap() {
    use wrfcoin_native_chain::blockchain::block::Block;
    use wrfcoin_shared_protocol::contributions::commit_reveal::RevealRecord;
    use wrfcoin_shared_protocol::oracle::attestation::{AttestationRecord, AttestationSet};
    use wrfcoin_shared_protocol::station_registry::{
        ContributionProvenanceClass, DataQualityTier, StationLocation, WeatherStation,
    };

    let state = test_state(None);
    let tx_a = observation_tx("station-alpha", "a-1");
    let tx_b = observation_tx("station-beta", "b-1");
    let tx_unreg = observation_tx("station-unregistered", "u-1");
    let tx_unfinalized = observation_tx("station-alpha", "a-tail");
    let commit_a = tx_a.parse_reveal_payload().unwrap().commit_id;
    let commit_b = tx_b.parse_reveal_payload().unwrap().commit_id;

    {
        let mut chain = state.blockchain.write().await;
        chain.state.oracle_quorum = 1;
        chain
            .state
            .station_registry
            .register(WeatherStation {
                station_id: "station-alpha".to_string(),
                owner_address: "0xaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa".to_string(),
                location: StationLocation {
                    latitude: 46.812345,
                    longitude: -92.14321,
                    elevation_meters: Some(210.0),
                },
                hardware_model: "WS-5000".to_string(),
                calibration_date: None,
                is_active: true,
                reputation_score: 100,
                data_quality_tier: DataQualityTier::Gold,
                provenance_class: ContributionProvenanceClass::Real,
                ring_public_key: None,
            })
            .unwrap();
        chain
            .state
            .station_registry
            .register(WeatherStation {
                station_id: "station-beta".to_string(),
                owner_address: "0xbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb".to_string(),
                location: StationLocation {
                    latitude: 46.84999,
                    longitude: -92.15001,
                    elevation_meters: None,
                },
                hardware_model: "AcuRite".to_string(),
                calibration_date: None,
                is_active: true,
                reputation_score: 100,
                data_quality_tier: DataQualityTier::Gold,
                provenance_class: ContributionProvenanceClass::Real,
                ring_public_key: None,
            })
            .unwrap();

        chain.state.pending_reveals.insert(
            commit_a.clone(),
            RevealRecord {
                commit_id: commit_a.clone(),
                station_id: "station-alpha".to_string(),
                provenance_class: ContributionProvenanceClass::Real,
                revealed_at: 1700000000,
                reveal_id: "reveal-a".to_string(),
                canonical_calibration_attestation_cid: None,
                quality_score: None,
            },
        );
        chain.state.pending_reveals.insert(
            commit_b.clone(),
            RevealRecord {
                commit_id: commit_b.clone(),
                station_id: "station-beta".to_string(),
                provenance_class: ContributionProvenanceClass::Synthetic,
                revealed_at: 1700000000,
                reveal_id: "reveal-b".to_string(),
                canonical_calibration_attestation_cid: None,
                quality_score: None,
            },
        );
        let mut att_a = AttestationSet::default();
        att_a.by_oracle.insert(
            "oracle-1".to_string(),
            AttestationRecord {
                oracle_id: "oracle-1".to_string(),
                approved: true,
                confidence: 0.95,
                timestamp: 1700000001,
            },
        );
        chain.state.attestations.insert(commit_a.clone(), att_a);

        // Block 1: tx_a + tx_unreg + tx_b.
        let mut b1 = Block::new(1, chain.tip, vec![tx_a, tx_unreg, tx_b], 1, 1);
        b1.set_hash(b1.calculate_hash());
        chain.add_block(b1.clone()).unwrap();
        // Block 2: unfinalized tail observation (not finalized when finalized_height = 1).
        let mut b2 = Block::new(1, chain.tip, vec![tx_unfinalized], 1, 2);
        b2.set_hash(b2.calculate_hash());
        chain.add_block(b2.clone()).unwrap();
        chain.set_finalized_height(1);
        drop(chain);
        state.storage.write().await.persist_block(b1, vec![], None).await.unwrap();
        state.storage.write().await.persist_block(b2, vec![], None).await.unwrap();
    }

    let app = test::init_service(
        App::new()
            .app_data(state.clone())
            .configure(routes::configure_launch_routes),
    )
    .await;

    // Default finalized_only=true stops at settled_height=1, paginates with limit=1.
    let resp1 = test::call_service(
        &app,
        test::TestRequest::get()
            .uri("/transactions/contributions/observations?limit=1")
            .insert_header(bearer(TEST_READER_TOKEN))
            .to_request(),
    )
    .await;
    assert_eq!(resp1.status(), StatusCode::OK);
    let body1: serde_json::Value = test::read_body_json(resp1).await;
    let d1 = &body1["data"];
    assert_eq!(d1["chain_height"], 2);
    assert_eq!(d1["settled_height"], 1);
    assert!(d1["settled_block_timestamp"].as_str().unwrap().contains('T'));
    assert_eq!(d1["items"].as_array().unwrap().len(), 1);
    assert_eq!(d1["items"][0]["commit_id"], commit_a);
    assert_eq!(d1["items"][0]["station_id"], "station-alpha");
    assert_eq!(
        d1["items"][0]["owner_address"],
        "0xaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa"
    );
    assert_eq!(d1["items"][0]["lat_e1"], 468);
    assert_eq!(d1["items"][0]["lon_e1"], -921);
    assert_eq!(d1["items"][0]["height"], 1);
    assert_eq!(d1["items"][0]["temperature_c"], 20.5);
    assert_eq!(d1["items"][0]["provenance_class"], "real");
    assert_eq!(d1["items"][0]["has_quorum"], true);
    assert!(d1["items"][0]["block_timestamp"].as_str().unwrap().contains('T'));
    // Fine coordinates and raw non-weather payload fields must never leak.
    let raw1 = body1.to_string();
    for forbidden in ["46.812345", "-92.14321", "must-not-leak", "MAC", "totalRewards"] {
        assert!(!raw1.contains(forbidden), "leaked forbidden field {forbidden}");
    }

    // Page 2 resumes inside block 1, skips station-unregistered, returns station-beta,
    // and stops at settled_height=1 (never returns block 2's unfinalized reveal).
    let next_after = d1["next_after"].as_u64().unwrap();
    let next_offset = d1["next_offset"].as_u64().unwrap();
    let resp2 = test::call_service(
        &app,
        test::TestRequest::get()
            .uri(&format!(
                "/transactions/contributions/observations?after={next_after}&offset={next_offset}&limit=10"
            ))
            .insert_header(bearer(TEST_READER_TOKEN))
            .to_request(),
    )
    .await;
    assert_eq!(resp2.status(), StatusCode::OK);
    let body2: serde_json::Value = test::read_body_json(resp2).await;
    let d2 = &body2["data"];
    assert_eq!(d2["items"].as_array().unwrap().len(), 1);
    assert_eq!(d2["items"][0]["commit_id"], commit_b);
    assert_eq!(d2["items"][0]["lat_e1"], 468);
    assert_eq!(d2["items"][0]["lon_e1"], -922);
    assert_eq!(d2["items"][0]["provenance_class"], "synthetic");
    assert_eq!(d2["items"][0]["has_quorum"], false);
    assert_eq!(d2["next_after"], 1);
    assert_eq!(d2["next_offset"], 0);
    assert_eq!(d2["has_more"], false);

    // finalized_only=false reaches block 2.
    let resp3 = test::call_service(
        &app,
        test::TestRequest::get()
            .uri("/transactions/contributions/observations?after=1&finalized_only=false")
            .insert_header(bearer(TEST_READER_TOKEN))
            .to_request(),
    )
    .await;
    assert_eq!(resp3.status(), StatusCode::OK);
    let body3: serde_json::Value = test::read_body_json(resp3).await;
    assert_eq!(body3["data"]["items"].as_array().unwrap().len(), 1);
    assert_eq!(body3["data"]["items"][0]["height"], 2);
}

#[actix_web::test]
async fn permissionless_whitespace_variant_is_rejected_as_replay() {
    let state = test_state(None);
    let app = test::init_service(
        App::new()
            .app_data(state.clone())
            .route(
                "/transactions/permissionless/submit",
                web::post().to(transactions::submit_permissionless_transaction),
            ),
    )
    .await;

    let mut rng = StdRng::seed_from_u64(4242);
    let sk = PrivateKey::generate(&mut rng);
    let pk = PublicKey::from_private_key(&sk).to_hex();
    let nonce = "nonce-ws-1";
    let ts = chrono::Utc::now().timestamp();
    let payload = serde_json::json!({
        "from": "0x1111111111111111111111111111111111111111",
        "to": "0x2222222222222222222222222222222222222222",
        "amount": 10
    });
    let canonical_payload = serde_json::to_string(&payload).unwrap();
    let msg = format!("permissionless-v1|{pk}|{nonce}|{ts}|data_analysis|{canonical_payload}");
    let sig = sk.sign(msg.as_bytes()).to_hex();

    let first = test::call_service(
        &app,
        test::TestRequest::post()
            .uri("/transactions/permissionless/submit")
            .set_json(serde_json::json!({
                "signer_public_key": pk,
                "signature": sig,
                "nonce": nonce,
                "timestamp": ts,
                "tx_type": "data_analysis",
                "payload": payload,
            }))
            .to_request(),
    )
    .await;
    assert_eq!(first.status(), StatusCode::CREATED);

    // Same valid signature replayed with surrounding whitespace on signer_public_key and nonce
    // must hit the exact same replay key and return 409 CONFLICT.
    let replay = test::call_service(
        &app,
        test::TestRequest::post()
            .uri("/transactions/permissionless/submit")
            .set_json(serde_json::json!({
                "signer_public_key": format!("  {pk}  "),
                "signature": sig,
                "nonce": format!(" {nonce}\t"),
                "timestamp": ts,
                "tx_type": "data_analysis",
                "payload": payload,
            }))
            .to_request(),
    )
    .await;
    assert_eq!(replay.status(), StatusCode::CONFLICT);
    let body: serde_json::Value = test::read_body_json(replay).await;
    assert_eq!(body["error"]["code"], "REPLAY_REJECTED");
}

#[actix_web::test]
async fn contribution_commit_rate_limit_normalizes_contributor_variants() {
    let state = test_state(None);
    let req = test::TestRequest::post().uri("/transactions/contribution/commit").to_http_request();
    let max = helpers::contribution_commit_max_requests();
    let lower = "0xabcdefabcdefabcdefabcdefabcdefabcdefabcd";
    let upper = "0xABCDEFABCDEFABCDEFABCDEFABCDEFABCDEFABCD";
    let padded = "  0xAbCdEfAbCdEfAbCdEfAbCdEfAbCdEfAbCdEfAbCd  ";

    for i in 0..max {
        let variant = match i % 3 {
            0 => lower,
            1 => upper,
            _ => padded,
        };
        assert!(
            helpers::enforce_contribution_commit_rate_limit(&req, &state, variant)
                .await
                .is_ok(),
            "request {i} should fit in shared bucket"
        );
    }
    let blocked = helpers::enforce_contribution_commit_rate_limit(&req, &state, upper).await;
    assert_eq!(blocked.unwrap_err().status(), StatusCode::TOO_MANY_REQUESTS);
}

#[actix_web::test]
async fn permissionless_distinct_nonces_share_normalized_rate_limit_bucket() {
    let app_state = test_state(None);
    let app = test::init_service(
        App::new()
            .app_data(app_state.clone())
            .route(
                "/transactions/permissionless/submit",
                web::post().to(transactions::submit_permissionless_transaction),
            ),
    )
    .await;

    let mut rng = StdRng::seed_from_u64(4243);
    let sk = PrivateKey::generate(&mut rng);
    let pk = PublicKey::from_private_key(&sk).to_hex();
    let ts = chrono::Utc::now().timestamp();
    let payload = serde_json::json!({
        "from": "0x1111111111111111111111111111111111111111",
        "to": "0x2222222222222222222222222222222222222222",
        "amount": 10
    });
    let canonical_payload = serde_json::to_string(&payload).unwrap();
    let max = state::PERMISSIONLESS_SUBMIT_MAX_REQUESTS;

    for i in 0..max {
        let nonce = format!("nonce-rl-{i}");
        let msg = format!("permissionless-v1|{pk}|{nonce}|{ts}|data_analysis|{canonical_payload}");
        let sig = sk.sign(msg.as_bytes()).to_hex();
        let signer_variant = if i % 2 == 0 {
            pk.clone()
        } else {
            format!("  {pk}  ")
        };
        let nonce_variant = if i % 2 == 0 {
            nonce
        } else {
            format!(" {nonce}\t")
        };
        let resp = test::call_service(
            &app,
            test::TestRequest::post()
                .uri("/transactions/permissionless/submit")
                .set_json(serde_json::json!({
                    "signer_public_key": signer_variant,
                    "signature": sig,
                    "nonce": nonce_variant,
                    "timestamp": ts,
                    "tx_type": "data_analysis",
                    "payload": payload,
                }))
                .to_request(),
        )
        .await;
        assert_eq!(
            resp.status(),
            StatusCode::CREATED,
            "distinct nonce {i} should fit in normalized signer bucket"
        );
    }

    let overflow_nonce = format!("nonce-rl-{max}");
    let overflow_msg =
        format!("permissionless-v1|{pk}|{overflow_nonce}|{ts}|data_analysis|{canonical_payload}");
    let overflow_sig = sk.sign(overflow_msg.as_bytes()).to_hex();
    let throttled = test::call_service(
        &app,
        test::TestRequest::post()
            .uri("/transactions/permissionless/submit")
            .set_json(serde_json::json!({
                "signer_public_key": format!("\t{pk} "),
                "signature": overflow_sig,
                "nonce": overflow_nonce,
                "timestamp": ts,
                "tx_type": "data_analysis",
                "payload": payload,
            }))
            .to_request(),
    )
    .await;
    assert_eq!(throttled.status(), StatusCode::TOO_MANY_REQUESTS);
    let body: serde_json::Value = test::read_body_json(throttled).await;
    assert_eq!(body["error"]["code"], "RATE_LIMITED");
}
