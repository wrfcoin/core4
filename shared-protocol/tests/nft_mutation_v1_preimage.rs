//! Golden pins for the `nft_mutation_v1` signing preimages and the derived
//! weather NFT id. These bytes are consensus: a wallet that signs them and a
//! node that verifies them must agree forever, so any change here is a fork.

use sha2::{Digest, Sha256};
use wrfcoin_shared_protocol::nft::mutation::{
    NftAction, StoredObservation, signing_message, weather_nft_id,
};

const CHAIN: &str = "wrfcoin-golden-chain";
const PK: &str = "AA00000000000000000000000000000000000000000000000000000000000001";

fn digest(bytes: &[u8]) -> String {
    hex::encode(Sha256::digest(bytes))
}

fn mint() -> NftAction {
    NftAction::MintWeather {
        station_id: "PWS-GOLDEN".into(),
        model_name: "davis-vp2".into(),
        observed_at_unix: 1_765_300_000,
        observation: StoredObservation {
            temperature_c_x1000: Some(-3_250),
            humidity_percent_x1000: Some(81_000),
            pressure_hpa_x1000: None,
            wind_speed_ms_x1000: Some(4_100),
            precipitation_mm_x1000: None,
            dewpoint_c_x1000: Some(-6_000),
        },
        public_key: PK.into(),
        signature: "ignored".into(),
    }
}

fn transfer() -> NftAction {
    NftAction::Transfer {
        nft_id: "wx1-golden".into(),
        to: " ABCDEF0123 ".into(),
        expected_updated_at: 1_765_300_077,
        public_key: PK.into(),
        signature: "ignored".into(),
    }
}

fn verify() -> NftAction {
    NftAction::Verify {
        nft_id: "wx1-golden".into(),
        approve: true,
        confidence_bps: 9_000,
        expected_updated_at: 1_765_300_077,
        oracle_id: "oracle-golden".into(),
        signature: "ignored".into(),
    }
}

#[test]
fn signing_preimages_are_pinned() {
    let got = [
        ("mint", digest(&signing_message(CHAIN, &mint()))),
        ("transfer", digest(&signing_message(CHAIN, &transfer()))),
        ("verify", digest(&signing_message(CHAIN, &verify()))),
    ];
    // Digests cross-checked by an independent re-implementation of the
    // byte layout (u64 LE length prefixes, kind byte, LE integers).
    let want = [
        (
            "mint",
            "a2a87c4286fc48dae836366c6d0ea8d7917c00fc9afd5fcd1e07958e94ec9123", // pragma: allowlist secret -- preimage digest, not a secret
        ),
        (
            "transfer",
            "6eb537c6a111f825628d42ee5a30fa173e066a1bd65f6a8b04a6b947a0c266d2", // pragma: allowlist secret -- preimage digest, not a secret
        ),
        (
            "verify",
            "3849e8b8d8939204e69005604850894db9d8c5477f450b2f5f1c0b081db54ba1", // pragma: allowlist secret -- preimage digest, not a secret
        ),
    ];
    for ((name, g), (_, w)) in got.iter().zip(want.iter()) {
        assert_eq!(g, w, "{name} preimage changed: this is a consensus fork");
    }
}

#[test]
fn signature_and_case_do_not_change_the_preimage() {
    // The signature is not signed; the key and recipient are normalised.
    let mut other = mint();
    if let NftAction::MintWeather {
        signature,
        public_key,
        ..
    } = &mut other
    {
        *signature = "different".into();
        *public_key = format!("  {}  ", PK.to_ascii_lowercase());
    }
    assert_eq!(
        signing_message(CHAIN, &mint()),
        signing_message(CHAIN, &other)
    );
    assert_ne!(
        signing_message(CHAIN, &mint()),
        signing_message("another-chain", &mint())
    );
}

#[test]
fn weather_nft_id_is_pinned() {
    let id = weather_nft_id(CHAIN, "PWS-GOLDEN", "davis-vp2", 1_765_300_000);
    assert_eq!(id, "wx1-97980e82b20ed88226078a40e9f363a04b1588a4");
}
