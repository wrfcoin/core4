use wrfcoin_shared_protocol::{
    blockchain::block::Block,
    crypto::{chain_binding::*, hash::Hash, signature::{PrivateKey, PublicKey}},
};

pub const REGISTRAR: &str = "station_registrar_keys";
pub const ADMISSION: &str = "bond_admission_keys";

pub fn test_public(i: u8) -> String {
    PublicKey::from_private_key(&PrivateKey::from_bytes(&[i; 32]).unwrap()).to_hex()
}

pub fn genesis() -> Block {
    let mut block = Block::new(3, Hash::default(), vec![], 1, 1);
    for (key, value) in [
        (GENESIS_CHAIN_ID_KEY, "111"), (GENESIS_NETWORK_ID_KEY, "mainnet"),
        (GENESIS_PROTOCOL_VERSION_KEY, "v2"), (GENESIS_NODE_EPOCH_KEY, "512"),
        (GENESIS_NODE_CHALLENGE_KEY, "512"),
        (GENESIS_ACTIVATION_SCHEDULE_KEY, concat!("0:v2",
            ",2:node_share_settlement",
            ",2:reward_gross_outlier_guard",
            ",2:schedule_extension",
            ",2:station_active_reward_gate",
            ",2:station_owner_actions",
            ",2:station_owner_consent",
            ",2:station_registration_nonce",
            ",2:weather_skew_block_time_allowance",
            ",2:account_authorization_dispatch",
            ",2:passkey_p256_auth",
            ",2:station_owner_slash_identity",
            ",2:verify_unit_pricing",
            ",2:passkey_bond_payout",
            ",2:security_key_spend",
            ",2:send_allowlist",
            ",2:advisory_governance",
            ",2:forecaster_key_binding",
            ",2:bond_admission_key",
            ",2:streak_replay_recipient_parity",
            ",2:attester_pay_v2",
            ",2:station_submitter_key",
            ",2:device_submission_limit",
            ",2:station_registrar_key",
            ",2:late_data_pay",
            ",2:crypto_agility_v1",
            ",2:station_owner_upgrade_guard_v1",
            ",2:pq_hybrid_sig_v1",
            ",2:bft_finality_v1",
        )),
    ] {
        block.metadata.insert(key.into(), value.into());
    }
    for (i, name) in [GENESIS_GOVERNANCE_KEYS_KEY, REGISTRAR, ADMISSION].iter().enumerate() {
        block.metadata.insert((*name).into(), test_public(i as u8 + 1));
    }
    block.metadata.insert("genesis_producer_keys".into(), producer_keys());
    block
}

fn producer_keys() -> String {
    let mut keys = [test_public(4), test_public(5), test_public(6)];
    keys.sort();
    keys.join(",")
}
