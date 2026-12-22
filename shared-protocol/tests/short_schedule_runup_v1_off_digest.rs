//! `short_schedule_runup_v1` OFF: every schedule-extension decision and the
//! resulting state root are what core4 4057d767 produced. Uses only items
//! that exist there, so the same file produced `GOLDEN` on that commit.

use rand::SeedableRng;
use rand::rngs::StdRng;
use sha2::{Digest, Sha256};

use wrfcoin_shared_protocol::blockchain::state::State;
use wrfcoin_shared_protocol::crypto::signature::{PrivateKey, PublicKey};
use wrfcoin_shared_protocol::governance::schedule_extension::{
    FeatureScheduleExtension, GovernanceSignature, SCHEDULE_EXTENSION_FEATURE, ScheduleEntry,
    ScheduleExtensionContext, SignedFeatureScheduleExtension,
};

const GOLDEN: &str = "f62a76839946b4e3015a0cab2f408cec4dc10dd50539c9aedc3b3afaf0d02e8b"; // pragma: allowlist secret
const G888: &str = "553a3758386d9631037d7469686acb4a121ced81dcf5cde256e2d05667c5f332"; // pragma: allowlist secret
const OTHER: &str = "abababababababababababababababababababababababababababababababab";
const SWITCH: &str = "short_schedule_runup_v1";

fn key() -> PrivateKey {
    PrivateKey::generate(&mut StdRng::seed_from_u64(300))
}

fn signed(
    chain: &str,
    network: &str,
    genesis: &str,
    activation: u64,
) -> SignedFeatureScheduleExtension {
    let extension = FeatureScheduleExtension {
        chain_id: chain.into(),
        network_id: network.into(),
        genesis_hash: genesis.into(),
        sequence: 0,
        entries: vec![ScheduleEntry::new("verify_unit_pricing", activation)],
        version_steps: Vec::new(),
        min_protocol_version: 3,
        release_commit: "digest".into(),
    };
    let signature = GovernanceSignature {
        signer_pubkey: PublicKey::from_private_key(&key())
            .to_hex()
            .to_ascii_lowercase(),
        signature: key().sign(&extension.preimage()).to_hex(),
    };
    SignedFeatureScheduleExtension {
        extension,
        signatures: vec![signature],
    }
}

#[test]
fn decisions_and_roots_match_the_base_commit() {
    let allow = vec![
        PublicKey::from_private_key(&key())
            .to_hex()
            .to_ascii_lowercase(),
    ];
    let mut digest = Sha256::new();
    let carry = 10_000u64;
    // (identity, base schedule): the switch absent; present but not yet active
    // at the carrying block; and active on a chain that is not 888.
    let gate = (SCHEDULE_EXTENSION_FEATURE.to_string(), 2u64);
    let cases: [(&str, &str, &str, Vec<(String, u64)>); 5] = [
        ("888", "testnet", G888, vec![gate.clone()]),
        (
            "888",
            "testnet",
            G888,
            vec![gate.clone(), (SWITCH.into(), carry + 1)],
        ),
        ("111", "mainnet", OTHER, vec![gate.clone()]),
        (
            "111",
            "mainnet",
            OTHER,
            vec![gate.clone(), (SWITCH.into(), 5)],
        ),
        (
            "888",
            "testnet",
            OTHER,
            vec![gate.clone(), (SWITCH.into(), 5)],
        ),
    ];
    let mut accepted = 0;
    for (chain, network, genesis, base) in &cases {
        for offset in [1, 299, 300, 301, 1_999, 2_000, 2_001, 500_000, 500_001] {
            let context = ScheduleExtensionContext {
                chain_id: chain,
                network_id: network,
                genesis_hash: genesis,
                allowlist: &allow,
            };
            let mut state = State::new();
            let extension = signed(chain, network, genesis, carry + offset);
            let outcome =
                state.apply_feature_schedule_extension_with(&extension, carry, &context, base);
            accepted += u32::from(outcome.is_ok());
            state.recalculate_state_root();
            digest.update(format!(
                "{chain} {genesis} {offset} {outcome:?} {}\n",
                state.state_root
            ));
        }
    }
    assert_eq!(
        accepted, 15,
        "offsets 2000, 2001 and 500000 in each of the five cases"
    );
    let got = hex::encode(digest.finalize());
    println!("DIGEST {got}");
    assert_eq!(got, GOLDEN);
}
