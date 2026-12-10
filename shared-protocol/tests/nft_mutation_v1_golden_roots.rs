//! `nft_mutation_v1` pre-activation byte identity: the state-root pre-image of
//! states that can exist before the activation is pinned to the bytes
//! `origin/main` a08aa32 (before this feature; re-verified on f6676ab) produces: root pre-image, snapshot
//! export (CBOR) and JSON.
//!
//! The digests below were computed by running this exact file against the
//! pre-feature tree. Any change to how an empty `nfts` map, or a map holding
//! only legacy (non-weather) NFTs, feeds `state_root` fails here.

use sha3::{Digest, Sha3_256};
use wrfcoin_shared_protocol::blockchain::state::{ComputationalNFT, State};
use wrfcoin_shared_protocol::blockchain::state_snapshot::export_state_entries;
use wrfcoin_shared_protocol::common::types::{Address, Balance, NFTId, NFTMetadata};

/// sha3-256 of `State::new().state_root_material()` on the pre-feature tree.
const EMPTY_STATE_MATERIAL_SHA3: &str = "48288b220487428320c41c699deb9570a4c5e22547511c3e1c8477deeacab564"; // pragma: allowlist secret -- state digest, not a secret
/// sha3-256 of the pre-image of a state holding two legacy NFTs.
const LEGACY_NFTS_MATERIAL_SHA3: &str = "24127f491db3422b852cdf0f0327e343e8d7eaed1943304f0a47f0f8facf5fe7"; // pragma: allowlist secret -- state digest, not a secret

/// sha3-256 of the pre-image of a state holding a legacy NFT that carries
/// the weather marker string and a weather-shaped id and properties: legacy
/// data must never enter the new root section.
const LEGACY_MARKER_MATERIAL_SHA3: &str = "72d24a4b23407b0999630a917f1c00daea563a45a011024a8a3a9cdc7e6a7f15"; // pragma: allowlist secret -- state digest, not a secret
/// sha3-256 over the snapshot export (CBOR) of the two-legacy-NFT state.
const LEGACY_NFTS_SNAPSHOT_SHA3: &str = "0822d3ad443cf3275ed833fde93ff33769e89929ee7bf8b9cce6cff4f2f5fa17"; // pragma: allowlist secret -- state digest, not a secret
/// sha3-256 over the snapshot export (CBOR) of the marker state.
const LEGACY_MARKER_SNAPSHOT_SHA3: &str = "f8acf03ec5fa79d843ecfe801930261fbd9a384b018dbe5f9ffa46a2e234ef39"; // pragma: allowlist secret -- state digest, not a secret
/// sha3-256 of the JSON of every NFT of the marker state, in id order.
const LEGACY_MARKER_JSON_SHA3: &str = "57ee2132e31fa41f4623ff4fefe3376e80af4a8aa9f550755591e5d9ae90a1f7"; // pragma: allowlist secret -- state digest, not a secret

fn snapshot_digest(state: &State) -> String {
    let mut hasher = Sha3_256::new();
    for (k, v) in export_state_entries(state).expect("export") {
        hasher.update((k.len() as u64).to_le_bytes());
        hasher.update(&k);
        hasher.update((v.len() as u64).to_le_bytes());
        hasher.update(&v);
    }
    hex::encode(hasher.finalize())
}

fn json_digest(state: &State) -> String {
    let mut ids: Vec<&NFTId> = state.nfts.keys().collect();
    ids.sort_by(|a, b| a.0.cmp(&b.0));
    let mut hasher = Sha3_256::new();
    for id in ids {
        hasher.update(serde_json::to_vec(&state.nfts[id]).unwrap());
    }
    hex::encode(hasher.finalize())
}

/// A legacy NFT shaped like a weather NFT: the marker data type, a `wx1-`
/// id and weather properties. Legacy writers choose every one of these.
fn marker_state() -> State {
    let mut state = legacy_state();
    let mut nft = legacy_nft("wx1-0123456789abcdef0123456789abcdef01234567", 0x33, 1_700_000_200);
    nft.metadata.data_type = "weather_nft_v1".into();
    nft.price = None;
    nft.metadata.properties = serde_json::json!({
        "station_id": "PWS-LEGACY",
        "model_name": "davis-vp2",
        "observed_at_unix": 1_700_000_000u64,
        "observation": {
            "temperature_c_x1000": 1000, "humidity_percent_x1000": null,
            "pressure_hpa_x1000": null, "wind_speed_ms_x1000": null,
            "precipitation_mm_x1000": null, "dewpoint_c_x1000": null
        },
        "verifications": []
    });
    state.add_nft(nft);
    state
}

fn digest(state: &State) -> String {
    hex::encode(Sha3_256::digest(state.state_root_material()))
}

fn legacy_nft(id: &str, owner: u8, ts: u64) -> ComputationalNFT {
    ComputationalNFT {
        id: NFTId::new(id.to_string()),
        owner: Address([owner; 20]),
        creator: Address([owner.wrapping_add(1); 20]),
        metadata: NFTMetadata {
            name: format!("legacy {id}"),
            description: Some("legacy".into()),
            data_type: "weather_model_output".into(),
            region: Some("r".into()),
            accuracy: Some(0.5),
            creation_time: serde_json::from_value(serde_json::json!(ts)).unwrap(),
            creator: Address([owner.wrapping_add(1); 20]),
            metadata_uri: None,
            properties: serde_json::json!({"k": [1, 2, {"deep": true}]}),
        },
        price: Some(Balance::new(7)),
        verified: true,
        verification_count: 2,
        avg_confidence: Some(0.75),
        created_at: ts,
        updated_at: ts + 10,
    }
}

fn legacy_state() -> State {
    let mut state = State::new();
    state.add_nft(legacy_nft("nft-b", 0x22, 1_700_000_100));
    state.add_nft(legacy_nft("nft-a", 0x11, 1_700_000_000));
    state
}

#[test]
fn empty_state_root_material_is_unchanged_from_pre_feature_tree() {
    let got = digest(&State::new());
    println!("EMPTY_STATE_MATERIAL_SHA3={got}");
    assert_eq!(got, EMPTY_STATE_MATERIAL_SHA3);
}

#[test]
fn legacy_nft_root_material_is_unchanged_from_pre_feature_tree() {
    let got = digest(&legacy_state());
    println!("LEGACY_NFTS_MATERIAL_SHA3={got}");
    assert_eq!(got, LEGACY_NFTS_MATERIAL_SHA3);
}

#[test]
fn legacy_nft_with_the_weather_marker_leaves_root_material_unchanged() {
    let got = digest(&marker_state());
    println!("LEGACY_MARKER_MATERIAL_SHA3={got}");
    assert_eq!(got, LEGACY_MARKER_MATERIAL_SHA3);
}

#[test]
fn legacy_nft_snapshot_bytes_are_unchanged_from_pre_feature_tree() {
    let legacy = snapshot_digest(&legacy_state());
    let marker = snapshot_digest(&marker_state());
    println!("LEGACY_NFTS_SNAPSHOT_SHA3={legacy}");
    println!("LEGACY_MARKER_SNAPSHOT_SHA3={marker}");
    assert_eq!(legacy, LEGACY_NFTS_SNAPSHOT_SHA3);
    assert_eq!(marker, LEGACY_MARKER_SNAPSHOT_SHA3);
}

#[test]
fn legacy_nft_json_bytes_are_unchanged_from_pre_feature_tree() {
    let got = json_digest(&marker_state());
    println!("LEGACY_MARKER_JSON_SHA3={got}");
    assert_eq!(got, LEGACY_MARKER_JSON_SHA3);
}

/// A snapshot export pinned to main's bytes (the marker state), with a
/// crafted `weather_nft_ids` entry added: empty, holding an id, and as a
/// per-item entry. With the feature unscheduled, import must answer exactly
/// as main does for an entry it does not know. The outcomes are main's
/// (this same test run there).
#[test]
fn crafted_weather_nft_ids_snapshot_entries_import_as_on_main() {
    use wrfcoin_shared_protocol::blockchain::state_snapshot::import_state_entries;
    fn cbor(value: &ciborium::value::Value) -> Vec<u8> {
        let mut out = Vec::new();
        ciborium::ser::into_writer(value, &mut out).unwrap();
        out
    }
    use ciborium::value::Value;
    let base = export_state_entries(&marker_state()).expect("export");
    assert_eq!(snapshot_digest(&marker_state()), LEGACY_MARKER_SNAPSHOT_SHA3, "main's export bytes");
    let id = Value::Text("wx1-0123456789abcdef0123456789abcdef01234567".into());
    let crafted: Vec<(Vec<u8>, Vec<u8>)> = vec![
        (b"state/weather_nft_ids".to_vec(), cbor(&Value::Array(vec![]))),
        (b"state/weather_nft_ids".to_vec(), cbor(&Value::Array(vec![id.clone()]))),
        (format!("state/weather_nft_ids/{}", hex::encode(cbor(&id))).into_bytes(), cbor(&Value::Null)),
    ];
    let outcomes: Vec<String> = crafted
        .into_iter()
        .map(|extra| {
            let mut entries = base.clone();
            entries.push(extra);
            entries.sort();
            match import_state_entries(&State::new(), &entries) {
                Ok(state) => format!("ok {}", digest(&state)),
                Err(e) => format!("err {e:?}"),
            }
        })
        .collect();
    println!("CRAFTED_SNAPSHOT={outcomes:?}");
    // Main f6676ab, verbatim: an entry for a field it does not know.
    assert_eq!(
        outcomes,
        [
            "err UnsupportedEntryType(\"state/weather_nft_ids\")",
            "err UnsupportedEntryType(\"state/weather_nft_ids\")",
            "err UnsupportedEntryType(\"state/weather_nft_ids/782c7778312d30313233343536373839616263646566303132333435363738396162636465663031323334353637\")",
        ]
    );
}
