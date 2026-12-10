//! A passkey (WebAuthn P-256) wallet owns a weather station
//! (`ConsensusFeature::PasskeyStationOwner`, unscheduled).
//!
//! Two owner signatures exist for a station, and a passkey can now give both:
//!
//! 1. the one-time **ownership proof** inside a station registration (in place
//!    of `owner_pubkey`/`owner_signature`), and
//! 2. the **`set_submitter_key`** owner action, which approves the relay or
//!    device key that signs the station's readings. Since
//!    `device_submission_limit`, a registered station's commits must be signed
//!    by its owner key or its approved submitter key, so a passkey owner needs
//!    this to earn at all; a passkey signing every reading is not practical
//!    (one user gesture per signature).
//!
//! Payout routing does not change: station rewards pay the registered
//! `owner_address`, and a passkey address is an ordinary 20-byte address.
//!
//! Each purpose has its own domain tag, so a transfer, login, notify, bond
//! payout or advisory-governance assertion can never be replayed as a station
//! proof, and an ownership proof can never be replayed as an owner action.
//! The rp_id is pinned to the station-owner relying party (owner ruling
//! 2026-11-09), unlike transfers and bond payouts.
//!
//! Every check here is ungated and pure; the callers gate on
//! [`passkey_station_owner_active`](crate::crypto::chain_binding::passkey_station_owner_active).

use crate::accounts::passkey::{
    CONSENSUS_WEBAUTHN_POLICY, PasskeyAuthorization, passkey_account_address, verify_webauthn,
};
use crate::common::types::Address;
use crate::crypto::hash::hash_bytes;
use serde::Deserialize;
use sha2::{Digest, Sha256};

/// Tag in front of the station ownership message a passkey's registration
/// assertion commits to.
pub const PASSKEY_STATION_OWNER_DOMAIN: &[u8] = b"wrfcoin_passkey_station_owner_v1";

/// Tag in front of the `set_submitter_key` owner-action message a passkey's
/// assertion commits to.
pub const PASSKEY_STATION_ACTION_DOMAIN: &[u8] = b"wrfcoin_passkey_station_action_v1";

/// The only relying party whose passkeys may own a station (owner ruling
/// 2026-11-09: pinned on chain; moving domains needs another feature).
pub const STATION_OWNER_PASSKEY_RP_ID: &str = "wrfcoin.com";

/// Marker that opens the passkey-owner tail of a governance preimage.
pub const PASSKEY_OWNER_PREIMAGE_MARKER: &[u8] = b"passkey_owner_v1";

/// `SHA-256(STATION_OWNER_PASSKEY_RP_ID)`.
pub fn station_owner_passkey_rp_id_hash() -> [u8; 32] {
    Sha256::digest(STATION_OWNER_PASSKEY_RP_ID.as_bytes()).into()
}

/// The 32-byte WebAuthn challenge for `message` under `domain`:
/// `sha3_256(domain || message)`.
pub fn passkey_station_challenge(domain: &[u8], message: &[u8]) -> [u8; 32] {
    let mut buf = Vec::with_capacity(domain.len() + message.len());
    buf.extend_from_slice(domain);
    buf.extend_from_slice(message);
    *hash_bytes(&buf).as_bytes()
}

/// Why a passkey station proof was refused.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum PasskeyStationRefusal {
    /// A hex field is malformed.
    Malformed,
    /// The credential was made for another relying party.
    WrongRelyingParty,
    /// `owner_address` is not an address, or the credential does not derive it.
    NotOwner,
    /// The WebAuthn assertion failed (type, challenge, flags, low-s, signature).
    BadAssertion,
}

/// Verify `auth` as `owner_address`'s passkey approving `message` under
/// `domain`: pinned rp_id, credential derives `owner_address`, and a full
/// WebAuthn assertion (user present AND verified, low-s) over
/// [`passkey_station_challenge`].
pub fn verify_station_owner_passkey(
    auth: &PasskeyAuthorization,
    owner_address: &str,
    domain: &[u8],
    message: &[u8],
) -> Result<(), PasskeyStationRefusal> {
    let credential = auth.credential().map_err(|_| PasskeyStationRefusal::Malformed)?;
    if credential.rp_id_hash != station_owner_passkey_rp_id_hash() {
        return Err(PasskeyStationRefusal::WrongRelyingParty);
    }
    let owner = owner_address
        .trim_start_matches("0x")
        .trim_start_matches("wrf")
        .parse::<Address>()
        .map_err(|_| PasskeyStationRefusal::NotOwner)?;
    if passkey_account_address(&credential) != owner {
        return Err(PasskeyStationRefusal::NotOwner);
    }
    let assertion = auth.assertion().map_err(|_| PasskeyStationRefusal::Malformed)?;
    let challenge = passkey_station_challenge(domain, message);
    verify_webauthn(&credential, &assertion, &challenge, CONSENSUS_WEBAUTHN_POLICY)
        .map(|_| ())
        .map_err(|_| PasskeyStationRefusal::BadAssertion)
}

/// The `owner_passkey` member of a station-registration or owner-action JSON,
/// read leniently: absent, malformed, or a payload that does not parse reads
/// as `None` (a binary without this feature ignores the member, so it must
/// never make a payload unparseable).
pub fn owner_passkey_member(data: &str) -> Option<PasskeyAuthorization> {
    #[derive(Deserialize)]
    struct Member {
        #[serde(default)]
        owner_passkey: Option<serde_json::Value>,
    }
    let member: Member = serde_json::from_str(data).ok()?;
    serde_json::from_value(member.owner_passkey?).ok()
}

/// The passkey-owner tail appended to a governance preimage: the marker, then
/// the canonical raw `rp_id_hash` (32 bytes) and `X || Y` key (64 bytes).
/// `None` when a key field is malformed (such a proof never verifies).
pub fn passkey_owner_preimage_tail(auth: &PasskeyAuthorization) -> Option<Vec<u8>> {
    let credential = auth.credential().ok()?;
    let mut buf = Vec::with_capacity(4 + PASSKEY_OWNER_PREIMAGE_MARKER.len() + 96);
    buf.extend_from_slice(&(PASSKEY_OWNER_PREIMAGE_MARKER.len() as u32).to_le_bytes());
    buf.extend_from_slice(PASSKEY_OWNER_PREIMAGE_MARKER);
    buf.extend_from_slice(&credential.rp_id_hash);
    buf.extend_from_slice(&credential.public_key_p256);
    Some(buf)
}

/// Fixture builders (test-only; the chain never signs P-256).
#[cfg(any(test, feature = "test-support"))]
pub mod test_support {
    use super::*;
    use crate::accounts::passkey::test_support::SoftwareAuthenticator;

    /// A software authenticator for the pinned station-owner rp_id.
    pub fn station_owner_authenticator(secret: &[u8; 32]) -> SoftwareAuthenticator {
        SoftwareAuthenticator::new(secret, STATION_OWNER_PASSKEY_RP_ID)
    }

    /// `auth`'s payload-level authorization of `message` under `domain`.
    pub fn authorize(
        auth: &SoftwareAuthenticator,
        domain: &[u8],
        message: &[u8],
    ) -> PasskeyAuthorization {
        let assertion = auth.assert(&passkey_station_challenge(domain, message));
        PasskeyAuthorization {
            public_key_p256: hex::encode(auth.key.public_key().to_raw_xy()),
            rp_id_hash: hex::encode(auth.rp_id_hash),
            authenticator_data: hex::encode(&assertion.authenticator_data),
            client_data_json: hex::encode(&assertion.client_data_json),
            signature: hex::encode(&assertion.signature),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::test_support::*;
    use super::*;
    use crate::accounts::passkey::test_support::SoftwareAuthenticator;

    const SECRET: [u8; 32] = [7u8; 32];

    #[test]
    fn a_pinned_passkey_proves_ownership_of_its_own_address_only() {
        let auth = station_owner_authenticator(&SECRET);
        let owner = auth.account().to_hex();
        let proof = authorize(&auth, PASSKEY_STATION_OWNER_DOMAIN, b"msg");
        assert_eq!(verify_station_owner_passkey(&proof, &owner, PASSKEY_STATION_OWNER_DOMAIN, b"msg"), Ok(()));
        // Another address, another message, another tag: all refused.
        let other = station_owner_authenticator(&[8u8; 32]).account().to_hex();
        assert_eq!(
            verify_station_owner_passkey(&proof, &other, PASSKEY_STATION_OWNER_DOMAIN, b"msg"),
            Err(PasskeyStationRefusal::NotOwner)
        );
        assert_eq!(
            verify_station_owner_passkey(&proof, &owner, PASSKEY_STATION_OWNER_DOMAIN, b"other"),
            Err(PasskeyStationRefusal::BadAssertion)
        );
        assert_eq!(
            verify_station_owner_passkey(&proof, &owner, PASSKEY_STATION_ACTION_DOMAIN, b"msg"),
            Err(PasskeyStationRefusal::BadAssertion)
        );
    }

    #[test]
    fn a_passkey_for_another_relying_party_is_refused() {
        let auth = SoftwareAuthenticator::new(&SECRET, "example.org");
        let owner = auth.account().to_hex();
        let proof = authorize(&auth, PASSKEY_STATION_OWNER_DOMAIN, b"msg");
        assert_eq!(
            verify_station_owner_passkey(&proof, &owner, PASSKEY_STATION_OWNER_DOMAIN, b"msg"),
            Err(PasskeyStationRefusal::WrongRelyingParty)
        );
    }

    #[test]
    fn user_verification_is_required() {
        let mut auth = station_owner_authenticator(&SECRET);
        auth.flags = crate::accounts::passkey::FLAG_USER_PRESENT;
        let owner = auth.account().to_hex();
        let proof = authorize(&auth, PASSKEY_STATION_OWNER_DOMAIN, b"msg");
        assert_eq!(
            verify_station_owner_passkey(&proof, &owner, PASSKEY_STATION_OWNER_DOMAIN, b"msg"),
            Err(PasskeyStationRefusal::BadAssertion)
        );
    }

    #[test]
    fn the_member_reads_leniently() {
        let auth = station_owner_authenticator(&SECRET);
        let proof = authorize(&auth, PASSKEY_STATION_OWNER_DOMAIN, b"msg");
        let data = serde_json::json!({ "tx_kind": "x", "owner_passkey": proof }).to_string();
        assert_eq!(owner_passkey_member(&data), Some(proof));
        assert_eq!(owner_passkey_member(r#"{"tx_kind":"x"}"#), None);
        assert_eq!(owner_passkey_member(r#"{"owner_passkey":{"public_key_p256":1}}"#), None);
        assert_eq!(owner_passkey_member("not json"), None);
    }
}
