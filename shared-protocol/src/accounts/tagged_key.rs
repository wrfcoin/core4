//! On-chain account post-quantum upgrade (`TransactionType::TaggedKeyUpgrade`)
//! and hybrid account debit authorization (`tagged_key_auth`, Stage 2B).
//!
//! # Security invariants
//!
//! - **Fail-closed activation gate:** refuses every upgrade below
//!   `crypto_agility_v1 && pq_hybrid_sig_v1 && account_authorization_dispatch`.
//! - **Dual authorization:** every upgrade requires BOTH the current key's
//!   authorization over [`upgrade_current_auth_message`] AND the new hybrid
//!   key's proof of possession over [`upgrade_new_pop_message`] (bound to
//!   `chain_id`, `network_id`, `account`, `nonce`, and `new_public_key`).
//! - **Immediate classical switch-off (Owner Condition #1):** once an account
//!   upgrades to `AuthorizationRule::TaggedKey { suite, key_id }`, standalone
//!   classical Ed25519 and WebAuthn P-256 spends are permanently refused on
//!   every debit path, existing classical session keys are revoked, and the
//!   account can never downgrade back to classical-only signing.
//! - **No policy bypass:** accounts protected by `SignerPlusSecurityKey`,
//!   `SmartAccount`, or `Delegated` rules cannot be overwritten by a bare
//!   phrase-only `TaggedKeyUpgrade`.

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};

use crate::accounts::authorization::{
    AccountAuthorization, AccountAuthorizationDeclaration, AuthorizationRule, dispatch_active,
};
use crate::common::types::Address;
use crate::crypto::agility::{
    AgilityError, CryptoSuiteId, TaggedPublicKey, TaggedSignature,
};
use crate::crypto::chain_binding::{
    ConsensusFeature, crypto_agility_v1_active, feature_scheduled, pq_hybrid_sig_v1_active,
};
use crate::crypto::domain_signing::{signing_chain_id, signing_network_id};
use crate::crypto::signature::{PublicKey, Signature};

/// Domain tag signed by the account's **current** key to authorize an upgrade
/// to a hybrid post-quantum key (or rotate from one hybrid PQ key to another).
pub const TAGGED_KEY_UPGRADE_AUTH_DOMAIN_TAG: &[u8] = b"wrfcoin.tagged_key_upgrade_auth.v1";

/// Domain tag signed by the **new** hybrid post-quantum key to prove possession.
pub const TAGGED_KEY_UPGRADE_POP_DOMAIN_TAG: &[u8] = b"wrfcoin.tagged_key_upgrade_pop.v1";

/// Domain tag wrapping inner transfer/stake/unstake debit preimages with the
/// suite tag so the ML-DSA half of a hybrid debit signature cannot be stripped.
pub const TAGGED_KEY_DEBIT_DOMAIN_TAG: &[u8] = b"wrfcoin.tagged_key_debit.v1";

/// JSON member in `Transaction::data` carrying a hybrid/tagged spend proof on
/// `Transfer`, `Stake`, and `Unstake` transactions.
pub const TAGGED_KEY_AUTH_MEMBER: &str = "tagged_key_auth";

/// Whether on-chain account PQ upgrades are in force at `height`.
/// Requires `crypto_agility_v1`, `pq_hybrid_sig_v1`, AND
/// `account_authorization_dispatch` so upgraded accounts can always spend.
pub fn tagged_key_upgrade_active(height: u64) -> bool {
    crypto_agility_v1_active(height) && pq_hybrid_sig_v1_active(height) && dispatch_active(height)
}

/// Whether this chain schedules all prerequisites for `TaggedKeyUpgrade`
/// (mempool policy only; block validation and apply use
/// [`tagged_key_upgrade_active`]).
pub fn tagged_key_upgrade_scheduled() -> bool {
    feature_scheduled(ConsensusFeature::CryptoAgilityV1)
        && feature_scheduled(ConsensusFeature::PqHybridSigV1)
        && feature_scheduled(ConsensusFeature::AccountAuthorizationDispatch)
}

/// Wire form of a hybrid/tagged spend proof carried inside `Transaction::data`
/// under [`TAGGED_KEY_AUTH_MEMBER`].
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct TaggedKeySpendProofWire {
    /// Canonical tagged public key hex (`alg_tag || key_bytes`).
    pub public_key: String,
    /// Canonical tagged signature hex (`alg_tag || sig_bytes`).
    pub signature: String,
}

impl TaggedKeySpendProofWire {
    pub fn parse(&self) -> Result<(TaggedPublicKey, TaggedSignature), AgilityError> {
        let pk = TaggedPublicKey::from_hex(self.public_key.trim())?;
        let sig = TaggedSignature::from_hex(self.signature.trim())?;
        Ok((pk, sig))
    }
}

/// Lenient extractor for [`TAGGED_KEY_AUTH_MEMBER`] from `Transaction::data`.
/// Mirrors `accounts::security_key::spend_proof_from_tx_data`: absent or
/// malformed members return `None` without breaking legacy payload parsing.
pub fn spend_proof_from_tx_data(data: Option<&str>) -> Option<TaggedKeySpendProofWire> {
    let raw = data?;
    let value: serde_json::Value = serde_json::from_str(raw).ok()?;
    let member = value.get(TAGGED_KEY_AUTH_MEMBER)?;
    if member.is_null() {
        return None;
    }
    serde_json::from_value(member.clone()).ok()
}

/// Wrap an inner debit authorization message (such as a transfer or stake
/// preimage) with [`TAGGED_KEY_DEBIT_DOMAIN_TAG`] and `suite.tag()`.
///
/// Binding `suite.tag()` inside the signed bytes prevents stripping the
/// post-quantum half of a hybrid debit signature and replaying its Ed25519
/// half under classical `0x01`.
pub fn tagged_debit_message(suite: CryptoSuiteId, inner_message: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(TAGGED_KEY_DEBIT_DOMAIN_TAG.len() + 1 + 8 + inner_message.len());
    out.extend_from_slice(TAGGED_KEY_DEBIT_DOMAIN_TAG);
    out.push(suite.tag());
    out.extend_from_slice(&(inner_message.len() as u64).to_le_bytes());
    out.extend_from_slice(inner_message);
    out
}

/// JSON payload of `TransactionType::TaggedKeyUpgrade`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct TaggedKeyUpgradePayload {
    /// Target account hex address (`0x...` or 40-char hex).
    pub account: String,
    /// Monotonic account declaration nonce (`AccountAuthorizationDeclaration::next_nonce`).
    pub nonce: u64,
    /// Canonical tagged hex (`alg_tag || key_bytes`) of the new hybrid PQ key
    /// (`HybridEd25519MlDsa65` `0x10` or `HybridEd25519MlDsa87` `0x11`).
    pub new_public_key: String,
    /// Authorizing current key: 64-hex legacy Ed25519 public key on initial
    /// classical->hybrid upgrade, or canonical tagged hex matching the active
    /// `AuthorizationRule::TaggedKey` on hybrid->hybrid rotation.
    pub current_auth_public_key: String,
    /// Signature from the current key over [`upgrade_current_auth_message`].
    pub current_auth_signature: String,
    /// Proof-of-possession signature from `new_public_key` over [`upgrade_new_pop_message`].
    pub new_key_pop_signature: String,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum TaggedKeyUpgradeError {
    NotActive { height: u64 },
    InvalidAccount,
    MalformedNewKey,
    MalformedCurrentKey,
    MalformedSignature,
    UnsupportedSuite(CryptoSuiteId),
    StaleNonce { expected: u64, actual: u64 },
    NonceExhausted,
    GenerationExhausted,
    ExistingPolicyConflict,
    ClassicalOnlyDisabledByUpgrade,
    CurrentSignerMismatch,
    InvalidCurrentAuthSignature,
    InvalidNewKeyPopSignature,
}

impl std::fmt::Display for TaggedKeyUpgradeError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::NotActive { height } => {
                write!(f, "tagged key upgrade is not active at height {height}")
            },
            Self::InvalidAccount => write!(f, "invalid account address hex"),
            Self::MalformedNewKey => write!(f, "malformed tagged new_public_key"),
            Self::MalformedCurrentKey => write!(f, "malformed current_auth_public_key"),
            Self::MalformedSignature => write!(f, "malformed upgrade signature"),
            Self::UnsupportedSuite(s) => {
                write!(f, "crypto suite {s:?} is not enabled for account PQ upgrades")
            },
            Self::StaleNonce { expected, actual } => {
                write!(f, "stale upgrade nonce: expected {expected}, got {actual}")
            },
            Self::NonceExhausted => write!(f, "account declaration nonce exhausted"),
            Self::GenerationExhausted => write!(f, "account declaration generation exhausted"),
            Self::ExistingPolicyConflict => write!(
                f,
                "cannot replace existing non-default authorization policy via bare TaggedKeyUpgrade"
            ),
            Self::ClassicalOnlyDisabledByUpgrade => write!(
                f,
                "classical-only authorization is disabled after hybrid/PQ key upgrade"
            ),
            Self::CurrentSignerMismatch => {
                write!(f, "current_auth_public_key does not match account authority")
            },
            Self::InvalidCurrentAuthSignature => {
                write!(f, "current_auth_signature failed verification")
            },
            Self::InvalidNewKeyPopSignature => {
                write!(f, "new_key_pop_signature failed proof-of-possession verification")
            },
        }
    }
}

impl std::error::Error for TaggedKeyUpgradeError {}

fn push_field(out: &mut Vec<u8>, bytes: &[u8]) {
    out.extend_from_slice(&(bytes.len() as u64).to_le_bytes());
    out.extend_from_slice(bytes);
}

/// Canonical preimage signed by the **current** key to authorize upgrading
/// `account` to `new_public_key` at `nonce`.
pub fn upgrade_current_auth_message_with_domain(
    chain_id: &str,
    network_id: &str,
    account: &Address,
    nonce: u64,
    current_suite: CryptoSuiteId,
    new_public_key: &TaggedPublicKey,
) -> Vec<u8> {
    let new_bytes = new_public_key.to_tagged_bytes();
    let mut out = Vec::with_capacity(128 + new_bytes.len());
    push_field(&mut out, TAGGED_KEY_UPGRADE_AUTH_DOMAIN_TAG);
    push_field(&mut out, chain_id.as_bytes());
    push_field(&mut out, network_id.as_bytes());
    push_field(&mut out, &account.0);
    push_field(&mut out, &nonce.to_le_bytes());
    push_field(&mut out, &[current_suite.tag()]);
    push_field(&mut out, &new_bytes);
    out
}

/// Canonical preimage signed by the **new** hybrid PQ key to prove possession.
pub fn upgrade_new_pop_message_with_domain(
    chain_id: &str,
    network_id: &str,
    account: &Address,
    nonce: u64,
    new_public_key: &TaggedPublicKey,
) -> Vec<u8> {
    let new_bytes = new_public_key.to_tagged_bytes();
    let mut out = Vec::with_capacity(128 + new_bytes.len());
    push_field(&mut out, TAGGED_KEY_UPGRADE_POP_DOMAIN_TAG);
    push_field(&mut out, chain_id.as_bytes());
    push_field(&mut out, network_id.as_bytes());
    push_field(&mut out, &account.0);
    push_field(&mut out, &nonce.to_le_bytes());
    push_field(&mut out, &[new_public_key.suite().tag()]);
    push_field(&mut out, &new_bytes);
    out
}

/// Whether `suite` is an enabled Stage 2 hybrid PQ account suite.
pub const fn is_supported_account_pq_suite(suite: CryptoSuiteId) -> bool {
    matches!(
        suite,
        CryptoSuiteId::HybridEd25519MlDsa65 | CryptoSuiteId::HybridEd25519MlDsa87
    )
}

/// Stateless mempool spam filter: verifies structural validity, suite support,
/// and the new key's proof of possession (plus classical key->address match
/// when `current_auth_public_key` is a 64-hex legacy Ed25519 key). Full
/// stateful verification runs in [`apply_upgrade`].
pub fn stateless_payload_valid(payload: &TaggedKeyUpgradePayload, height: u64) -> bool {
    let Ok(account) = payload.account.trim().parse::<Address>() else {
        return false;
    };
    let Ok(new_pk) = TaggedPublicKey::from_hex(payload.new_public_key.trim()) else {
        return false;
    };
    if !is_supported_account_pq_suite(new_pk.suite()) {
        return false;
    }
    let Ok(new_pop) = TaggedSignature::from_hex(payload.new_key_pop_signature.trim()) else {
        return false;
    };
    let chain_id = signing_chain_id();
    let network_id = signing_network_id();
    let pop_msg =
        upgrade_new_pop_message_with_domain(&chain_id, &network_id, &account, payload.nonce, &new_pk);
    if new_pk
        .verify_consensus_at_height(&pop_msg, &new_pop, height)
        .is_err()
    {
        return false;
    }
    let cur_hex = payload.current_auth_public_key.trim();
    if cur_hex.len() == 64 {
        let Ok(ed_pk) = PublicKey::from_hex(cur_hex) else {
            return false;
        };
        if Address::from_public_key(&ed_pk) != account {
            return false;
        }
        let Ok(ed_sig) = Signature::from_hex(payload.current_auth_signature.trim()) else {
            return false;
        };
        let auth_msg = upgrade_current_auth_message_with_domain(
            &chain_id,
            &network_id,
            &account,
            payload.nonce,
            CryptoSuiteId::Ed25519,
            &new_pk,
        );
        ed_pk.verify(&auth_msg, &ed_sig)
    } else {
        let Ok(cur_pk) = TaggedPublicKey::from_hex(cur_hex) else {
            return false;
        };
        if !is_supported_account_pq_suite(cur_pk.suite()) {
            return false;
        }
        let Ok(cur_sig) = TaggedSignature::from_hex(payload.current_auth_signature.trim()) else {
            return false;
        };
        let auth_msg = upgrade_current_auth_message_with_domain(
            &chain_id,
            &network_id,
            &account,
            payload.nonce,
            cur_pk.suite(),
            &new_pk,
        );
        cur_pk
            .verify_consensus_at_height(&auth_msg, &cur_sig, height)
            .is_ok()
    }
}

/// Validate and apply a [`TaggedKeyUpgradePayload`] against
/// `State::authorization_declarations`.
///
/// Validation strictly precedes mutation: a refused upgrade changes nothing.
pub fn apply_upgrade(
    declarations: &mut BTreeMap<Address, AccountAuthorizationDeclaration>,
    payload: &TaggedKeyUpgradePayload,
    height: u64,
    chain_id: &str,
    network_id: &str,
) -> Result<(Address, CryptoSuiteId), TaggedKeyUpgradeError> {
    if !tagged_key_upgrade_active(height) {
        return Err(TaggedKeyUpgradeError::NotActive { height });
    }
    let account = payload
        .account
        .trim()
        .parse::<Address>()
        .map_err(|_| TaggedKeyUpgradeError::InvalidAccount)?;
    let new_pk = TaggedPublicKey::from_hex(payload.new_public_key.trim())
        .map_err(|_| TaggedKeyUpgradeError::MalformedNewKey)?;
    if !is_supported_account_pq_suite(new_pk.suite()) {
        return Err(TaggedKeyUpgradeError::UnsupportedSuite(new_pk.suite()));
    }
    let new_pop = TaggedSignature::from_hex(payload.new_key_pop_signature.trim())
        .map_err(|_| TaggedKeyUpgradeError::MalformedSignature)?;

    let existing = declarations.get(&account);
    let expected_nonce = existing.map(|d| d.next_nonce).unwrap_or(0);
    if payload.nonce != expected_nonce {
        return Err(TaggedKeyUpgradeError::StaleNonce {
            expected: expected_nonce,
            actual: payload.nonce,
        });
    }
    let next_nonce = expected_nonce
        .checked_add(1)
        .ok_or(TaggedKeyUpgradeError::NonceExhausted)?;
    let next_generation = existing
        .map(|d| d.generation)
        .unwrap_or(0)
        .checked_add(1)
        .ok_or(TaggedKeyUpgradeError::GenerationExhausted)?;

    // Verify current authority according to the account's existing rule.
    match existing.and_then(|d| d.current.as_ref()).and_then(|c| c.declared.as_ref()) {
        None if payload.current_auth_public_key.trim().len() > 64 => {
            // Fresh native `addr_v2` hybrid PQ account rotating its key for the
            // first time without an earlier `TaggedKeyUpgrade` declaration.
            let cur_pk = TaggedPublicKey::from_hex(payload.current_auth_public_key.trim())
                .map_err(|_| TaggedKeyUpgradeError::MalformedCurrentKey)?;
            if !is_supported_account_pq_suite(cur_pk.suite()) {
                return Err(TaggedKeyUpgradeError::UnsupportedSuite(cur_pk.suite()));
            }
            if cur_pk.derive_address_v2() != account {
                return Err(TaggedKeyUpgradeError::CurrentSignerMismatch);
            }
            let cur_sig = TaggedSignature::from_hex(payload.current_auth_signature.trim())
                .map_err(|_| TaggedKeyUpgradeError::MalformedSignature)?;
            let auth_msg = upgrade_current_auth_message_with_domain(
                chain_id,
                network_id,
                &account,
                payload.nonce,
                cur_pk.suite(),
                &new_pk,
            );
            cur_pk
                .verify_consensus_at_height(&auth_msg, &cur_sig, height)
                .map_err(|_| TaggedKeyUpgradeError::InvalidCurrentAuthSignature)?;
        },
        None | Some(AuthorizationRule::SignerIsSender) => {
            let cur_pk = PublicKey::from_hex(payload.current_auth_public_key.trim())
                .map_err(|_| TaggedKeyUpgradeError::MalformedCurrentKey)?;
            if Address::from_public_key(&cur_pk) != account {
                return Err(TaggedKeyUpgradeError::CurrentSignerMismatch);
            }
            let cur_sig = Signature::from_hex(payload.current_auth_signature.trim())
                .map_err(|_| TaggedKeyUpgradeError::MalformedSignature)?;
            let auth_msg = upgrade_current_auth_message_with_domain(
                chain_id,
                network_id,
                &account,
                payload.nonce,
                CryptoSuiteId::Ed25519,
                &new_pk,
            );
            if !cur_pk.verify(&auth_msg, &cur_sig) {
                return Err(TaggedKeyUpgradeError::InvalidCurrentAuthSignature);
            }
        },
        Some(AuthorizationRule::TaggedKey {
            suite: cur_suite,
            key_id: cur_key_id,
        }) => {
            let cur_hex = payload.current_auth_public_key.trim();
            if cur_hex.len() == 64 {
                return Err(TaggedKeyUpgradeError::ClassicalOnlyDisabledByUpgrade);
            }
            let cur_pk = TaggedPublicKey::from_hex(cur_hex)
                .map_err(|_| TaggedKeyUpgradeError::MalformedCurrentKey)?;
            if cur_suite.disables_classical_only_on_upgrade() && !cur_pk.suite().is_post_quantum() {
                return Err(TaggedKeyUpgradeError::ClassicalOnlyDisabledByUpgrade);
            }
            if cur_pk.suite() != *cur_suite || cur_pk.key_id() != *cur_key_id {
                return Err(TaggedKeyUpgradeError::CurrentSignerMismatch);
            }
            let cur_sig = TaggedSignature::from_hex(payload.current_auth_signature.trim())
                .map_err(|_| TaggedKeyUpgradeError::MalformedSignature)?;
            if cur_suite.disables_classical_only_on_upgrade() && !cur_sig.suite().is_post_quantum()
            {
                return Err(TaggedKeyUpgradeError::ClassicalOnlyDisabledByUpgrade);
            }
            let auth_msg = upgrade_current_auth_message_with_domain(
                chain_id,
                network_id,
                &account,
                payload.nonce,
                cur_pk.suite(),
                &new_pk,
            );
            cur_pk
                .verify_consensus_at_height(&auth_msg, &cur_sig, height)
                .map_err(|_| TaggedKeyUpgradeError::InvalidCurrentAuthSignature)?;
        },
        Some(
            AuthorizationRule::SignerPlusSecurityKey { .. }
            | AuthorizationRule::SmartAccount { .. }
            | AuthorizationRule::Delegated { .. },
        ) => {
            return Err(TaggedKeyUpgradeError::ExistingPolicyConflict);
        },
    }

    // Verify the new hybrid PQ key's proof of possession.
    let pop_msg = upgrade_new_pop_message_with_domain(
        chain_id,
        network_id,
        &account,
        payload.nonce,
        &new_pk,
    );
    new_pk
        .verify_consensus_at_height(&pop_msg, &new_pop, height)
        .map_err(|_| TaggedKeyUpgradeError::InvalidNewKeyPopSignature)?;

    let new_suite = new_pk.suite();
    let new_rule = AuthorizationRule::TaggedKey {
        suite: new_suite,
        key_id: new_pk.key_id(),
    };
    declarations.insert(
        account,
        AccountAuthorizationDeclaration {
            next_nonce,
            current: Some(AccountAuthorization::declaring(new_rule)),
            generation: next_generation,
        },
    );
    Ok((account, new_suite))
}
