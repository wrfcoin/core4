//! What the developer kits may rely on: the real handlers' answers, captured in
//! `contract-fixtures/launch-api-responses.json`.
//!
//! - this test fails when a handler's answer changes shape (keys, JSON types,
//!   status or required role);
//! - `scripts/check_launch_api_spec.py` checks the same file against
//!   `docs/api/launch-api.openapi.yaml`;
//! - the kits' mock node (`sdks/typescript`) serves the same file.
//!
//! So neither the node, the spec nor a kit can move without the others.
//! Regenerate after a deliberate change, and review every changed line:
//! `WRFCOIN_REGEN_LAUNCH_API_FIXTURE=1 cargo test -p wrfcoin-native-chain --bin launch_api node_sdk_contract`
use super::*;

const FIXTURE: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/../contract-fixtures/launch-api-responses.json");
const TRANSFER_VECTOR: &str = include_str!("../../../../../contract-fixtures/transparent-transfer-auth-vector-777.json");
const STATION: &str = "PWS-EXAMPLE-AMBIENT-01";
const FORECAST: &str = "forecast-fixture-1";
const COMMIT: &str = "commit-fixture-1";
const UNKNOWN_TX: &str = "1111111111111111111111111111111111111111111111111111111111111111";
const T0: i64 = 1_762_646_400;

/// Same keys and same JSON types, at every depth. Values may differ (block
/// times and hashes do on every run). Arrays must have the same length.
fn same_shape(path: &str, want: &serde_json::Value, got: &serde_json::Value, errors: &mut Vec<String>) {
    use serde_json::Value::{Array, Bool, Null, Number, Object, String as Text};
    match (want, got) {
        (Object(a), Object(b)) => {
            for key in a.keys().filter(|k| !b.contains_key(*k)) {
                errors.push(format!("{path}.{key}: the node no longer sends this field"));
            }
            for (key, value) in b {
                match a.get(key) {
                    Some(expected) => same_shape(&format!("{path}.{key}"), expected, value, errors),
                    None => errors.push(format!("{path}.{key}: the node sends a field the fixture does not have")),
                }
            }
        },
        (Array(a), Array(b)) => {
            if a.len() != b.len() {
                errors.push(format!("{path}: {} items, fixture has {}", b.len(), a.len()));
            }
            for (i, (x, y)) in a.iter().zip(b).enumerate() {
                same_shape(&format!("{path}[{i}]"), x, y, errors);
            }
        },
        (Number(a), Number(b)) if a.is_f64() == b.is_f64() => {},
        (Null, Null) | (Bool(_), Bool(_)) | (Text(_), Text(_)) => {},
        _ => errors.push(format!("{path}: the JSON type changed from {want} to {got}")),
    }
}

#[::core::prelude::v1::test]
fn node_sdk_contract_shape_comparison_sees_every_kind_of_drift() {
    let want = json!({"a": 1, "b": {"c": "x"}, "d": [1]});
    let drift = |got: serde_json::Value| {
        let mut errors = Vec::new();
        same_shape("$", &want, &got, &mut errors);
        errors.len()
    };
    assert_eq!(drift(json!({"a": 2, "b": {"c": "y"}, "d": [9]})), 0);
    assert_eq!(drift(json!({"a": 2, "b": {}, "d": [9]})), 1, "field removed");
    assert_eq!(drift(json!({"a": 2, "b": {"c": "y", "n": 1}, "d": [9]})), 1, "field added");
    assert_eq!(drift(json!({"a": "2", "b": {"c": "y"}, "d": [9]})), 1, "type changed");
    // determinism-ok: test-only literal, compared as a JSON type
    assert_eq!(drift(json!({"a": 2.5, "b": {"c": "y"}, "d": [9]})), 1, "integer became a float");
    assert_eq!(drift(json!({"a": 2, "b": {"c": null}, "d": [9]})), 1, "value became null");
    assert_eq!(drift(json!({"a": 2, "b": {"c": "y"}, "d": []})), 1, "item missing");
}

/// The operations the kits use, answered by the real router. The transfer is
/// the published vector, so the bytes a kit must sign are bytes a node admits.
#[actix_web::test]
async fn node_sdk_contract_matches_the_committed_fixture() {
    use wrfcoin_native_chain::blockchain::state::ContributionRewardRecord;
    use wrfcoin_native_chain::common::types::{Address, Balance};
    use wrfcoin_shared_protocol::consensus::forecast_late_score::{
        ForecastBucket, ForecastRecord, LateScoreVariable, bucket_hour, bucket_id,
    };
    use wrfcoin_shared_protocol::station_registry::ContributionProvenanceClass;

    const NAME: &str = "tests::node_sdk_contract::node_sdk_contract_matches_the_committed_fixture";
    if crate::helpers::test_env::isolated_chain_domain(
        NAME,
        "777",
        "testnet",
        "0x2727272727272727272727272727272727272727",
        "none",
    ) {
        return;
    }
    let vector: serde_json::Value = serde_json::from_str(TRANSFER_VECTOR).unwrap();
    let case = &vector["case"];
    let from = case["from"].as_str().unwrap().to_string();
    let nonce = case["nonce"].as_u64().unwrap();

    let state = test_state(None);
    let bucket;
    {
        let mut chain = state.blockchain.write().await;
        let reveal = {
            let data = json!({"temperature_c": 20.5, "humidity_percent": 45.0});
            let commit = Transaction::compute_commit_id(&data, "n", STATION, T0, "contribution");
            let mut tx = Transaction::new(vec![], vec![]);
            tx.tx_type = TransactionType::ContributionReveal;
            tx.data = Some(
                json!({"commit_id": commit, "station_id": STATION, "timestamp": T0,
                    "contribution_type": "contribution", "data": data, "nonce": "n"})
                .to_string(),
            );
            tx.set_id();
            tx
        };
        for (height, txs) in [(1, vec![]), (2, vec![reveal])] {
            let mut block = Block::new(1, chain.tip, txs, 1, height);
            block.set_hash(block.calculate_hash());
            chain.add_block(block).unwrap();
        }
        chain
            .apply_state_transition(StateTransition::ApplyStationRegistration {
                station: canonical_station_2780(&from, ContributionProvenanceClass::Real, true),
            })
            .unwrap();
        chain
            .apply_state_transition(StateTransition::ApplyContributionRewardDecision {
                record: ContributionRewardRecord {
                    address: Address([0x24; 20]),
                    amount: Balance::new(0),
                    reason: format!("contribution:{COMMIT}"),
                    station_id: STATION.to_string(),
                    provenance_class: ContributionProvenanceClass::Real,
                },
                current_block: 2,
            })
            .unwrap();
        let sender: Address = from.parse().unwrap();
        chain.state.create_account(sender, Balance::new(1_000_000_000));
        chain.state.get_account_mut(&sender).unwrap().nonce = nonce;

        let record = ForecastRecord {
            forecaster: Address([0x55; 20]),
            station_id: STATION.into(),
            variable: LateScoreVariable::TemperatureC,
            value: 1_950,
            lead_hours: 6,
            commit_height: 1,
            commit_time: T0,
            target: T0 + 6 * 3_600,
            reveal_height: 2,
            skill: None,
        };
        let hour = bucket_hour(record.target).unwrap();
        bucket = bucket_id(STATION, record.variable, record.lead_hours, hour).unwrap();
        let lane = &mut chain.state.forecast_late_score;
        lane.buckets.insert(
            bucket.clone(),
            ForecastBucket {
                station_id: STATION.into(),
                variable: record.variable,
                lead_hours: record.lead_hours,
                hour,
                observations: std::collections::BTreeMap::new(),
                commit_ids: vec![FORECAST.into()],
            },
        );
        lane.records.insert(FORECAST.into(), record);
    }
    let app = test::init_service(test_app(state.clone())).await;
    let mut captured: Vec<serde_json::Value> = Vec::new();

    // `role` is what the kit must present; the call is also made one step
    // weaker, so a route that opens up or closes down fails here.
    macro_rules! capture {
        ($name:expr, $op:expr, $method:expr, $uri:expr, $role:expr, $body:expr) => {{
            let uri: String = $uri.to_string();
            let request = |token: Option<&str>| {
                let mut request = test::TestRequest::default().method($method).uri(&uri);
                if let Some(token) = token {
                    request = request.insert_header(("Authorization", format!("Bearer {token}"))); // secret-leak-ok: synthetic test bearer only.
                }
                let body: Option<serde_json::Value> = $body;
                match body {
                    Some(body) => request.set_json(body).to_request(),
                    None => request.to_request(),
                }
            };
            let (token, weaker) = match $role {
                "public" => (None, None),
                "reader" => (Some(TEST_READER_TOKEN), Some((None, StatusCode::UNAUTHORIZED))),
                "contributor" => (Some(TEST_CONTRIBUTOR_TOKEN), Some((Some(TEST_READER_TOKEN), StatusCode::FORBIDDEN))),
                other => panic!("unknown role {other}"),
            };
            if let Some((weaker, refused)) = weaker {
                let response = test::call_service(&app, request(weaker)).await;
                assert_eq!(response.status(), refused, "{}: a weaker caller", $name);
            }
            let response = test::call_service(&app, request(token)).await;
            let status = response.status().as_u16();
            let body: serde_json::Value = test::read_body_json(response).await;
            captured.push(json!({
                "name": $name, "operation_id": $op, "method": $method.as_str(), "uri": uri,
                "role": $role, "status": status, "body": body.clone(),
            }));
            (status, body)
        }};
    }
    use actix_web::http::Method;
    let none: Option<serde_json::Value> = None;
    macro_rules! get {
        ($name:expr, $op:expr, $uri:expr, $role:expr) => {
            capture!($name, $op, Method::GET, $uri, $role, none.clone())
        };
    }

    get!("network info", "networkInfo", "/network/info", "public");
    get!("blocks", "listBlocks", "/chain/blocks?limit=2", "public");
    get!("block", "getBlock", "/chain/block/2", "public");
    assert_eq!(get!("block not found", "getBlock", "/chain/block/999", "public").0, 404);
    get!("account", "getAddress", format!("/addresses/{from}"), "reader");
    assert_eq!(get!("account not found", "getAddress", format!("/addresses/0x{}", "9".repeat(40)), "reader").0, 404);
    get!("station", "getStationRegistration", format!("/transactions/station/registrations/{STATION}"), "reader");
    let (_, observations) =
        get!("observations", "listStationObservations", format!("/transactions/contributions/{STATION}/observations"), "reader");
    assert_eq!(observations["data"]["items"].as_array().unwrap().len(), 1, "{observations}");
    get!("commit status", "getCommitStatus", format!("/transactions/commit/{COMMIT}/status"), "public");
    assert_eq!(get!("commit not found", "getCommitStatus", "/transactions/commit/none/status", "public").0, 404);
    let (_, statuses) = get!("contribution statuses", "listContributionStatuses", "/transactions/contributions/status", "reader");
    assert_eq!(statuses["items"].as_array().unwrap().len(), 1, "{statuses}");
    get!("forecasts", "forecastStatus", "/forecast/late-score", "public");
    get!("forecast bucket", "getForecastBucket", format!("/forecast/late-score/buckets/{bucket}"), "public");
    get!("forecast record", "getForecastRecord", format!("/forecast/late-score/records/{FORECAST}"), "public");
    get!("transaction unknown", "getTransactionStatus", format!("/transactions/{UNKNOWN_TX}/status"), "reader");

    let transfer = json!({
        "from": from, "to": case["to"], "amount": case["amount"], "nonce": nonce.to_string(),
        "transparent_opt_out": true,
        "auth_pubkey": vector["signer"]["ed25519_public_key_hex"],
        "auth_signature": case["signature_hex"],
    });
    let mut forged = transfer.clone();
    forged["amount"] = json!(case["amount"].as_u64().unwrap() + 1);
    let (status, body) = capture!("transfer refused", "submitTransaction", Method::POST, "/transactions/submit", "contributor", Some(forged.clone()));
    assert_eq!((status, &body["error"]["code"]), (400, &json!("AUTHORIZATION_INVALID")), "{body}");
    let (status, body) = capture!("transfer", "submitTransaction", Method::POST, "/transactions/submit", "contributor", Some(transfer.clone()));
    assert_eq!(status, 202, "the published vector must be admitted: {body}");
    let tx_id = body["data"]["tx_id"].as_str().unwrap().to_string();
    get!("transaction pending", "getTransactionStatus", format!("/transactions/{tx_id}/status"), "reader");
    {
        let pending = state.mempool.read().await.get_all_transactions();
        assert_eq!(pending.len(), 1);
        state.mempool.write().await.remove_transaction(&pending[0].hash());
        let mut chain = state.blockchain.write().await;
        let mut block = Block::new(1, chain.tip, pending.iter().map(|tx| (**tx).clone()).collect(), 1, 3);
        block.set_hash(block.calculate_hash());
        chain.add_block(block).unwrap();
    }
    let (_, included) = get!("transaction included", "getTransactionStatus", format!("/transactions/{tx_id}/status"), "reader");
    assert_eq!(included["data"]["status"], "included", "{included}");

    /// Everything about `got` that a kit could notice and `want` does not say.
    fn differences(want: &serde_json::Value, got: &serde_json::Value) -> Vec<String> {
        let name = got["name"].as_str().unwrap();
        let mut errors = Vec::new();
        for field in ["name", "operation_id", "method", "role", "status"] {
            if want[field] != got[field] {
                errors.push(format!("{name}: {field} was {}, now {}", want[field], got[field]));
            }
        }
        same_shape(name, &want["body"], &got["body"], &mut errors);
        errors
    }
    let committed: serde_json::Value =
        std::fs::read_to_string(FIXTURE).map(|text| serde_json::from_str(&text).unwrap()).unwrap_or_default();
    let empty = Vec::new();
    let want = committed["responses"].as_array().unwrap_or(&empty);
    // determinism-ok: test-only regeneration switch, never a consensus input.
    if std::env::var("WRFCOIN_REGEN_LAUNCH_API_FIXTURE").as_deref() == Ok("1") {
        // Keep an entry that still holds, so the diff shows only what changed.
        let responses: Vec<_> = captured
            .iter()
            .map(|got| want.iter().find(|want| differences(want, got).is_empty()).unwrap_or(got))
            .collect();
        let document = json!({
            "schema": "wrfcoin.launch-api-responses/1",
            "producer": "native-chain/src/bin/launch_api/tests/node_sdk_contract.rs",
            "responses": responses,
        });
        std::fs::write(FIXTURE, serde_json::to_string_pretty(&document).unwrap() + "\n").unwrap();
        return;
    }
    assert_eq!(want.len(), captured.len(), "the fixture and this test capture different calls");
    let errors: Vec<String> = want.iter().zip(&captured).flat_map(|(want, got)| differences(want, got)).collect();
    assert!(errors.is_empty(), "the node API moved away from the developer kits:\n{}", errors.join("\n"));
}
