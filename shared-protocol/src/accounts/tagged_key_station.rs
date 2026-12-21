//! Station-owner verification for post-quantum hybrid (`AuthorizationRule::TaggedKey`)
//! accounts (mirroring `passkey_station.rs`, Refs #372).
//!
//! Two owner signatures exist for a weather station:
//! 1. The one-time **ownership proof** inside station registration.
//! 2. Station-owner actions (`set_submitter_key`, etc.) by an upgraded hybrid PQ account.
//!
//! Every check here is pure and ungated so callers can wire it behind a
//! post-launch feature flag without changing existing `111`/`888` replay.

use crate::accounts::authorization::AuthorizationRule;
use crate::crypto::agility::{CryptoSuiteId, TaggedPublicKey, TaggedSignature};
use crate::crypto::hash::hash_bytes;

/// Domain tag for a hybrid PQ station-ownership proof inside registration.
pub const TAGGED_KEY_STATION_OWNER_DOMAIN: &[u8] = b"wrfcoin_tagged_key_station_owner_v1";

/// Domain tag for a hybrid PQ station-owner action (e.g., `set_submitter_key`).
pub const TAGGED_KEY_STATION_ACTION_DOMAIN: &[u8] = b"wrfcoin_tagged_key_station_action_v1";

/// Domain-separated 32-byte digest: `sha3_256(domain || message)`.
pub fn tagged_key_station_digest(domain: &[u8], message: &[u8]) -> [u8; 32] {
    let mut buf = Vec::with_capacity(domain.len() + message.len());
    buf.extend_from_slice(domain);
    buf.extend_from_slice(message);
    *hash_bytes(&buf).as_bytes()
}

/// Why a hybrid PQ station-owner proof was refused.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum TaggedKeyStationRefusal {
    /// The account is not upgraded to `AuthorizationRule::TaggedKey`.
    RuleNotTaggedKey,
    /// The suite is not an active hybrid PQ suite (`0x10` or `0x11`).
    UnsupportedSuite(CryptoSuiteId),
    /// The presented public key's suite or `KeyId` does not match the account's committed rule.
    KeyMismatch,
    /// The supplied domain tag is not one of the canonical station-owner domains.
    InvalidDomain,
    /// Dual-verification (Ed25519 + FIPS 204 ML-DSA) failed or suite tags disagreed.
    BadSignature,
}

/// Verify that `(public_key, signature)` satisfies `account_rule`
/// (`AuthorizationRule::TaggedKey { suite, key_id }`) over
/// [`tagged_key_station_digest`]. Fails closed on any classical suite,
/// unknown domain tag, suite mismatch, key-id mismatch, or failed verification.
pub fn verify_station_owner_tagged_key(
    account_rule: &AuthorizationRule,
    public_key: &TaggedPublicKey,
    signature: &TaggedSignature,
    domain: &[u8],
    message: &[u8],
) -> Result<(), TaggedKeyStationRefusal> {
    if domain != TAGGED_KEY_STATION_OWNER_DOMAIN && domain != TAGGED_KEY_STATION_ACTION_DOMAIN {
        return Err(TaggedKeyStationRefusal::InvalidDomain);
    }
    let AuthorizationRule::TaggedKey { suite, key_id } = account_rule else {
        return Err(TaggedKeyStationRefusal::RuleNotTaggedKey);
    };
    if !matches!(
        suite,
        CryptoSuiteId::HybridEd25519MlDsa65 | CryptoSuiteId::HybridEd25519MlDsa87
    ) {
        return Err(TaggedKeyStationRefusal::UnsupportedSuite(*suite));
    }
    if public_key.suite() != *suite || public_key.key_id() != *key_id {
        return Err(TaggedKeyStationRefusal::KeyMismatch);
    }
    let digest = tagged_key_station_digest(domain, message);
    public_key
        .verify_consensus_with_policy(&digest, signature, true)
        .map_err(|_| TaggedKeyStationRefusal::BadSignature)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::crypto::agility::{MlDsa65KeyPair, derive_mldsa65_seed_from_master};
    use crate::crypto::signature::{PrivateKey, PublicKey};

    fn make_hybrid65(seed: u8) -> (PrivateKey, MlDsa65KeyPair, TaggedPublicKey) {
        let ed = PrivateKey::from_bytes(&[seed; 32]).unwrap();
        let pq_seed = derive_mldsa65_seed_from_master(&[seed; 32]);
        let pq = MlDsa65KeyPair::from_seed(pq_seed);
        let pk = TaggedPublicKey::from_hybrid_ed25519_mldsa65(&PublicKey::from_private_key(&ed), &pq.public_key);
        (ed, pq, pk)
    }

    fn sign_hybrid65(
        ed: &PrivateKey,
        pq: &MlDsa65KeyPair,
        domain: &[u8],
        message: &[u8],
    ) -> TaggedSignature {
        let digest = tagged_key_station_digest(domain, message);
        let ed_sig = ed.sign(&digest);
        let pq_sig = pq.secret_key.sign(&digest).unwrap();
        TaggedSignature::from_hybrid_ed25519_mldsa65(&ed_sig, &pq_sig)
    }

    #[test]
    fn verifies_valid_hybrid_station_proof_and_blocks_domain_replay() {
        let (ed, pq, pk) = make_hybrid65(7);
        let rule = AuthorizationRule::TaggedKey {
            suite: pk.suite(),
            key_id: pk.key_id(),
        };
        let sig = sign_hybrid65(&ed, &pq, TAGGED_KEY_STATION_ACTION_DOMAIN, b"set_submitter");
        assert_eq!(
            verify_station_owner_tagged_key(
                &rule,
                &pk,
                &sig,
                TAGGED_KEY_STATION_ACTION_DOMAIN,
                b"set_submitter",
            ),
            Ok(())
        );
        // Domain separation prevents replaying an action proof as an ownership proof.
        assert_eq!(
            verify_station_owner_tagged_key(
                &rule,
                &pk,
                &sig,
                TAGGED_KEY_STATION_OWNER_DOMAIN,
                b"set_submitter",
            ),
            Err(TaggedKeyStationRefusal::BadSignature)
        );
        // Wrong key refuses even with a valid self-signature.
        let (ed2, pq2, pk2) = make_hybrid65(9);
        let sig2 = sign_hybrid65(&ed2, &pq2, TAGGED_KEY_STATION_ACTION_DOMAIN, b"set_submitter");
        assert_eq!(
            verify_station_owner_tagged_key(
                &rule,
                &pk2,
                &sig2,
                TAGGED_KEY_STATION_ACTION_DOMAIN,
                b"set_submitter",
            ),
            Err(TaggedKeyStationRefusal::KeyMismatch)
        );
    }

    #[test]
    fn refuses_classical_rule_and_classical_suite() {
        let (ed, pq, pk) = make_hybrid65(3);
        let sig = sign_hybrid65(&ed, &pq, TAGGED_KEY_STATION_OWNER_DOMAIN, b"reg");
        assert_eq!(
            verify_station_owner_tagged_key(
                &AuthorizationRule::SignerIsSender,
                &pk,
                &sig,
                TAGGED_KEY_STATION_OWNER_DOMAIN,
                b"reg",
            ),
            Err(TaggedKeyStationRefusal::RuleNotTaggedKey)
        );
        let classical_rule = AuthorizationRule::TaggedKey {
            suite: CryptoSuiteId::Ed25519,
            key_id: pk.key_id(),
        };
        assert_eq!(
            verify_station_owner_tagged_key(
                &classical_rule,
                &pk,
                &sig,
                TAGGED_KEY_STATION_OWNER_DOMAIN,
                b"reg",
            ),
            Err(TaggedKeyStationRefusal::UnsupportedSuite(CryptoSuiteId::Ed25519))
        );
    }
}
