//! `nft_mutation_v1` apply rules with the feature scheduled at `H`.
//!
//! One process-wide schedule for this binary (`nft_mutation_v1` at H = 10).
//! Every test takes the serial lock because the schedule is global.

#[path = "common/nft_mutation_fixture.rs"]
mod fixture;

use std::sync::{Mutex, MutexGuard, Once};

use fixture::*;
use wrfcoin_shared_protocol::blockchain::state::State;
use wrfcoin_shared_protocol::blockchain::state::audit_details_codec::with_positional_codec;
use wrfcoin_shared_protocol::common::types::NFTId;
use wrfcoin_shared_protocol::crypto::chain_binding::{
    ConsensusFeature, FeatureSchedule, feature_active, install_feature_schedule,
};
use wrfcoin_shared_protocol::nft::mutation::{
    MAX_MINTS_PER_CREATOR_PER_WINDOW, MINT_WINDOW_SECS, NftAction, StoredObservation,
    WEATHER_NFT_DATA_TYPE, WeatherNftProperties, state_root_section, verify_stateless, weather_nft_id,
};

const H: u64 = 10;
const T: i64 = 1_765_300_000;

static INSTALL: Once = Once::new();
static SERIAL: Mutex<()> = Mutex::new(());

fn install() -> MutexGuard<'static, ()> {
    INSTALL.call_once(|| {
        install_feature_schedule(FeatureSchedule::from_entries(vec![("nft_mutation_v1".into(), H)]).unwrap());
    });
    assert!(feature_active(ConsensusFeature::NftMutationV1, H));
    assert!(!feature_active(ConsensusFeature::NftMutationV1, H - 1));
    SERIAL.lock().unwrap_or_else(|e| e.into_inner())
}

fn obs_time() -> u64 {
    (T - 60) as u64
}

fn minted() -> (State, String) {
    let mut state = genesis_state();
    apply(&mut state, mint_by(&alice(), STATION, obs_time()), H, T).expect("mint at H");
    (state, weather_nft_id(&chain_id(), STATION, MODEL, obs_time()))
}

/// A refused action must leave the state, root included, exactly as it was.
fn assert_refused(state: &mut State, action: NftAction, height: u64, ts: i64, why: &str) {
    let root = state.state_root;
    let material = state.state_root_material();
    let err = apply(state, action, height, ts).expect_err(why);
    assert!(err.contains("SP_NFT_ACTION_REFUSED") || err.contains("nvalid"), "{why}: {err}");
    assert_eq!(state.state_root, root, "{why}: root unchanged");
    assert_eq!(state.state_root_material(), material, "{why}: pre-image unchanged");
}

#[test]
fn mint_is_refused_below_activation_and_applied_at_it() {
    let _g = install();
    let mut state = genesis_state();
    assert_refused(&mut state, mint_by(&alice(), STATION, obs_time()), H - 1, T, "below H");
    assert!(state.nfts.is_empty());
    assert!(state_root_section(&state).is_none(), "no section before any weather NFT");

    let before = state.state_root;
    apply(&mut state, mint_by(&alice(), STATION, obs_time()), H, T).expect("mint at H");
    assert_ne!(state.state_root, before, "a mint changes the root");
    let id = weather_nft_id(&chain_id(), STATION, MODEL, obs_time());
    assert!(id.starts_with("wx1-") && id.len() == 44, "{id}");
    let nft = &state.nfts[&NFTId::new(id.clone())];
    assert_eq!(nft.owner, address_of(&alice()));
    assert_eq!(nft.creator, address_of(&alice()));
    assert_eq!(nft.metadata.data_type, WEATHER_NFT_DATA_TYPE);
    assert_eq!((nft.created_at, nft.updated_at), (T as u64, T as u64), "block time, not a clock");
    assert_eq!((nft.verified, nft.verification_count, nft.avg_confidence), (false, 0, None));
    let props: WeatherNftProperties = serde_json::from_value(nft.metadata.properties.clone()).unwrap();
    assert_eq!(props.station_id, STATION);
    assert_eq!(props.observation, observation());
    assert!(props.verifications.is_empty());
    assert!(state_root_section(&state).is_some());
}

#[test]
fn mint_rules() {
    let _g = install();
    let mut state = genesis_state();
    assert_refused(&mut state, mint_by(&mallory(), STATION, obs_time()), H, T, "not the station owner");
    assert_refused(&mut state, mint_by(&alice(), "PWS-UNKNOWN", obs_time()), H, T, "unknown station");
    assert_refused(&mut state, mint_by(&alice(), IDLE_STATION, obs_time()), H, T, "inactive station");
    assert_refused(&mut state, mint_by(&alice(), STATION, (T + 1) as u64), H, T, "future observation");
    assert_refused(
        &mut state,
        mint_by(&alice(), STATION, (T - MINT_WINDOW_SECS - 1) as u64),
        H,
        T,
        "observation older than the window",
    );
    apply(&mut state, mint_by(&alice(), STATION, (T - MINT_WINDOW_SECS) as u64), H, T).expect("window edge");
    assert_refused(&mut state, mint_by(&alice(), STATION, (T - MINT_WINDOW_SECS) as u64), H, T, "duplicate id");

    // Tampering with any signed field breaks the signature.
    let mut forged = mint_by(&alice(), STATION, obs_time());
    if let NftAction::MintWeather { observation, .. } = &mut forged {
        observation.temperature_c_x1000 = Some(40_000);
    }
    assert!(verify_stateless(&forged, &chain_id()).is_err());
    assert_refused(&mut state, forged, H, T, "forged observation");

    // Out-of-range and empty observations are refused before any signature.
    for bad in [
        StoredObservation { temperature_c_x1000: Some(70_001), ..StoredObservation::default() },
        StoredObservation { humidity_percent_x1000: Some(-1), ..StoredObservation::default() },
        StoredObservation::default(),
    ] {
        let mut action = mint_by(&alice(), STATION, obs_time());
        if let NftAction::MintWeather { observation, .. } = &mut action {
            *observation = bad;
        }
        assert!(verify_stateless(&action, &chain_id()).is_err());
    }
}

#[test]
fn mint_cap_per_creator_window() {
    let _g = install();
    let mut state = genesis_state();
    for i in 0..MAX_MINTS_PER_CREATOR_PER_WINDOW as i64 {
        apply(&mut state, mint_by(&alice(), STATION, (T - 1_000 + i) as u64), H, T + i).expect("under the cap");
    }
    let last = T + MAX_MINTS_PER_CREATOR_PER_WINDOW as i64;
    assert_refused(&mut state, mint_by(&alice(), STATION, (last - 10) as u64), H, last, "cap reached");
    // Once the first mint is a full window old, one more fits.
    let later = T + MINT_WINDOW_SECS;
    apply(&mut state, mint_by(&alice(), STATION, (later - 10) as u64), H, later).expect("window rolled");
}

#[test]
fn transfer_rules_and_replay() {
    let _g = install();
    let (mut state, id) = minted();
    let t0 = T as u64;
    assert_refused(&mut state, transfer_by(&alice(), &id, &bob(), t0), H, T, "same block as the mint");
    assert_refused(&mut state, transfer_by(&mallory(), &id, &bob(), t0), H, T + 1, "not the owner");
    assert_refused(&mut state, transfer_by(&alice(), &id, &bob(), t0 - 1), H, T + 1, "stale version");
    let to_bob = transfer_by(&alice(), &id, &bob(), t0);
    apply(&mut state, to_bob.clone(), H, T + 1).expect("owner transfers");
    let nft = &state.nfts[&NFTId::new(id.clone())];
    assert_eq!((nft.owner, nft.updated_at), (address_of(&bob()), t0 + 1));

    apply(&mut state, transfer_by(&bob(), &id, &alice(), t0 + 1), H, T + 2).expect("back to alice");
    assert_refused(&mut state, to_bob, H, T + 3, "a replayed transfer matches no version");
    assert_eq!(state.nfts[&NFTId::new(id)].owner, address_of(&alice()));
}

#[test]
fn verify_rules() {
    let _g = install();
    let (mut state, id) = minted();
    let t0 = T as u64;
    assert_refused(&mut state, verify_by(&mallory(), &id, true, 9_000, t0), H, T + 1, "not an oracle");
    let mut bad_sig = verify_by(&oracle(), &id, true, 9_000, t0);
    if let NftAction::Verify { confidence_bps, .. } = &mut bad_sig {
        *confidence_bps = 9_001;
    }
    assert_refused(&mut state, bad_sig, H, T + 1, "signature over other fields");
    assert!(
        verify_stateless(&verify_by(&oracle(), &id, true, 10_001, t0), &chain_id()).is_err(),
        "confidence above 100%"
    );

    let pending_transfer = transfer_by(&alice(), &id, &bob(), t0);
    apply(&mut state, verify_by(&oracle(), &id, true, 9_000, t0), H, T + 1).expect("oracle verifies");
    let nft = &state.nfts[&NFTId::new(id.clone())];
    assert!(nft.verified, "quorum 1, approve at 90%");
    assert_eq!(nft.verification_count, 1);
    assert_eq!(nft.avg_confidence, Some(0.9));
    assert_eq!(nft.updated_at, t0 + 1);
    let props: WeatherNftProperties = serde_json::from_value(nft.metadata.properties.clone()).unwrap();
    assert_eq!(props.verifications.len(), 1);
    assert_eq!(props.verifications[0].oracle_id, oracle_id());

    assert_refused(&mut state, verify_by(&oracle(), &id, true, 9_500, t0 + 1), H, T + 2, "one verdict per oracle");
    assert_refused(&mut state, pending_transfer, H, T + 2, "a transfer signed before the verify is stale");
}

#[test]
fn oracle_cannot_verify_its_own_nft() {
    let _g = install();
    let mut state = genesis_state();
    // The oracle's key owns a station and mints from it.
    state
        .apply_transitions_batch_at_height(
            2,
            vec![wrfcoin_shared_protocol::blockchain::state::StateTransition::ApplyStationRegistration {
                station: station("PWS-ORACLE", &oracle(), true),
            }],
        )
        .unwrap();
    apply(&mut state, mint_by(&oracle(), "PWS-ORACLE", obs_time()), H, T).expect("oracle mints its own");
    let id = weather_nft_id(&chain_id(), "PWS-ORACLE", MODEL, obs_time());
    assert_refused(&mut state, verify_by(&oracle(), &id, true, 9_000, T as u64), H, T + 1, "self verification");
}

#[test]
fn weather_nft_state_survives_bincode_checkpoint_and_json_roundtrips() {
    let _g = install();
    let (mut state, id) = minted();
    apply(&mut state, verify_by(&oracle(), &id, true, 8_333, T as u64), H, T + 1).unwrap();
    let material = state.state_root_material();

    // Checkpoints are bincode(State) inside the positional codec scope;
    // `NFTMetadata.properties` is a JSON value.
    let bytes = with_positional_codec(|| bincode::serialize(&state)).expect("encode");
    let back: State = with_positional_codec(|| bincode::deserialize(&bytes)).expect("a checkpoint holding an NFT decodes");
    assert_eq!(back.state_root_material(), material, "bincode round trip keeps the pre-image");

    // WAL / snapshot JSON.
    let json = serde_json::to_string(&state.nfts[&NFTId::new(id.clone())]).unwrap();
    let nft: wrfcoin_shared_protocol::blockchain::state::ComputationalNFT = serde_json::from_str(&json).unwrap();
    assert_eq!(nft.avg_confidence, Some(0.8333), "floor(mean bps) / 10000 parses back exactly");
    let mut rebuilt = state.clone();
    rebuilt.nfts.insert(NFTId::new(id), nft);
    assert_eq!(rebuilt.state_root_material(), material, "JSON round trip keeps the pre-image");
}

#[test]
fn mint_records_the_id_as_a_weather_nft() {
    let _g = install();
    let (state, id) = minted();
    assert!(state.weather_nft_ids.contains(&id), "only a mint writes the provenance set");
    assert_eq!(state.weather_nft_ids.len(), 1);
}

/// A legacy NFT with the weather data type, a `wx1-` id and weather-shaped
/// properties is still legacy: it cannot be transferred or verified as a
/// weather NFT, it does not count toward the mint cap, and it never enters
/// the `wrfcoin_nft_mutation_v1` root section.
#[test]
fn legacy_nft_with_the_weather_marker_is_not_a_weather_nft() {
    use wrfcoin_shared_protocol::blockchain::state::ComputationalNFT;
    use wrfcoin_shared_protocol::common::types::NFTMetadata;
    let _g = install();
    let mut state = genesis_state();
    let mut props = serde_json::to_value(WeatherNftProperties {
        station_id: STATION.into(),
        model_name: MODEL.into(),
        observed_at_unix: obs_time(),
        observation: observation(),
        verifications: Vec::new(),
    })
    .unwrap();
    // Fill Alice's whole mint window with forged legacy NFTs of hers.
    let mut forged = Vec::new();
    for i in 0..MAX_MINTS_PER_CREATOR_PER_WINDOW as u64 + 1 {
        props["observed_at_unix"] = serde_json::json!(obs_time() - 1 - i);
        let id = weather_nft_id(&chain_id(), STATION, MODEL, obs_time() - 1 - i);
        state.add_nft(ComputationalNFT {
            id: NFTId::new(id.clone()),
            owner: address_of(&alice()),
            creator: address_of(&alice()),
            metadata: NFTMetadata {
                name: "forged".into(),
                description: None,
                data_type: WEATHER_NFT_DATA_TYPE.into(),
                region: None,
                accuracy: None,
                creation_time: serde_json::from_value(serde_json::json!(obs_time())).unwrap(),
                creator: address_of(&alice()),
                metadata_uri: None,
                properties: props.clone(),
            },
            price: None,
            verified: false,
            verification_count: 0,
            avg_confidence: None,
            created_at: (T - 5) as u64,
            updated_at: (T - 5) as u64,
        });
        forged.push(id);
    }
    assert!(state_root_section(&state).is_none(), "legacy data never enters the new section");
    let up = (T - 5) as u64;
    assert_refused(&mut state, transfer_by(&alice(), &forged[0], &bob(), up), H, T, "legacy transfer");
    assert_refused(&mut state, verify_by(&oracle(), &forged[0], true, 9_000, up), H, T, "legacy verify");
    apply(&mut state, mint_by(&alice(), STATION, obs_time()), H, T).expect("forged NFTs do not fill the mint cap");
    let id = weather_nft_id(&chain_id(), STATION, MODEL, obs_time());
    assert_eq!(state.weather_nft_ids.iter().collect::<Vec<_>>(), vec![&id]);
}

/// The self-verification check binds to the key that signed, not only to
/// the oracle identity's original key: an oracle that rotated to a key that
/// owns the NFT does not verify it.
#[test]
fn oracle_with_a_rotated_key_that_owns_the_nft_cannot_verify_it() {
    use wrfcoin_shared_protocol::security::key_registry::SigningRole;
    let _g = install();
    let (mut state, id) = minted();
    let t0 = T as u64;
    apply(&mut state, transfer_by(&alice(), &id, &bob(), t0), H, T + 1).expect("alice -> bob");
    // The oracle identity rotates to Bob's key.
    state
        .signing_keys
        .register_key_epoch(&oracle_id(), SigningRole::Oracle, 2, pk_hex(&bob()), 0)
        .expect("rotate");
    let mut action = NftAction::Verify {
        nft_id: id.clone(),
        approve: true,
        confidence_bps: 9_000,
        expected_updated_at: t0 + 1,
        oracle_id: oracle_id(),
        signature: String::new(),
    };
    sign_into(&mut action, &bob());
    assert_refused(&mut state, action, H, T + 2, "the rotated oracle key owns the NFT");
}

/// A snapshot carrying `weather_nft_ids` with the feature scheduled at H:
/// imported as the state after block H or later it round-trips exactly; as
/// the state after block H - 1 (scheduled, not yet active) or with no height
/// it gets main's verdict for a field it does not know, verbatim. The gate
/// is the block path's predicate at the snapshot's height, not the schedule.
#[test]
fn snapshot_weather_nft_ids_are_accepted_only_at_an_active_height() {
    use wrfcoin_shared_protocol::blockchain::state_snapshot::{
        export_state_entries, import_state_entries, import_state_entries_at_height,
    };
    let _g = install();
    let (mut state, id) = minted();
    apply(&mut state, verify_by(&oracle(), &id, true, 8_000, T as u64), H, T + 1).unwrap();
    let entries = export_state_entries(&state).expect("export");
    assert!(entries.iter().any(|(k, _)| k.as_slice() == b"state/weather_nft_ids"), "carried while non-empty");

    // Main f6676ab's verdict on this entry (pinned in nft_mutation_v1_golden_roots).
    const MAINS_VERDICT: &str = "UnsupportedEntryType(\"state/weather_nft_ids\")";
    for refused in [
        import_state_entries_at_height(&State::new(), &entries, H - 1),
        import_state_entries(&State::new(), &entries),
    ] {
        assert_eq!(format!("{:?}", refused.map(|_| ()).expect_err("not active")), MAINS_VERDICT);
    }
    for height in [H, H + 1] {
        let mut back = import_state_entries_at_height(&State::new(), &entries, height).expect("active");
        back.recalculate_state_root();
        assert_eq!(back.weather_nft_ids, state.weather_nft_ids);
        assert_eq!(back.state_root_material(), state.state_root_material());
    }
}
