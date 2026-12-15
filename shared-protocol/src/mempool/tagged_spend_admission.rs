//! Admission policy for transfers, stakes and unstakes authorized by a
//! `tagged_key_auth` (hybrid post-quantum) spend proof.
//!
//! The pool's own check of such a proof is stateless: it proves that the
//! proof's key signed the debit, not that the key speaks for the account the
//! transaction debits. That binding is account state (the account's
//! `TaggedKey` rule, or a native `addr_v2` address), which state apply checks.
//! [`tagged_spend_admissible`] is the half of admission that needs it: callers
//! with chain state (the peer-to-peer ingress) run it before offering a
//! transaction to the pool, as the HTTP submit route already does.
//!
//! Local policy only. Block validation and state apply never consult this, so
//! a block carrying a transaction it refuses stays valid.

use crate::{
    accounts::{authorization::DEBIT_TIME_UNPLUMBED_2168, tagged_key::tagged_key_upgrade_active},
    blockchain::{
        state::State,
        transaction::{Transaction, TransactionType},
    },
};

/// Whether `tx` may be offered to the pool, judged on `state` for the block it
/// would be mined in (`next_height`).
///
/// `true` for every transaction that carries no `tagged_key_auth` member, and
/// for one whose classical (ed25519 / passkey) authorization already binds it
/// to its account: the pool's own checks decide those. A transaction that
/// relies on its tagged proof is admitted only when the proof is in force at
/// `next_height` and authorizes the debit under the account's rule in `state`,
/// the same check state apply runs.
pub fn tagged_spend_admissible(state: &State, tx: &Transaction, next_height: u64) -> bool {
    if !matches!(
        tx.tx_type,
        TransactionType::Transfer | TransactionType::Stake | TransactionType::Unstake
    ) {
        return true;
    }
    let Some(tagged) = tx.tagged_key_spend_proof() else {
        return true;
    };
    match tx.tx_type {
        TransactionType::Transfer => {
            let Some(payload) = tx.parse_transparent_transfer_payload() else {
                // Not a transparent transfer: the pool's input-signature
                // check decides, and the tagged member authorizes nothing.
                return true;
            };
            if payload.verify_authorization_for_admission(tx.nonce) {
                return true;
            }
            tagged_key_upgrade_active(next_height)
                && payload
                    .authorize_with_view_security_and_tagged_key(
                        state,
                        tx.nonce,
                        next_height,
                        DEBIT_TIME_UNPLUMBED_2168,
                        tx.security_key_spend_proof().as_ref(),
                        Some(&tagged),
                    )
                    .is_ok()
        },
        _ => {
            if tx.verify_stake_authorization() {
                return true;
            }
            tagged_key_upgrade_active(next_height)
                && tx.verify_stake_authorization_with_view(
                    state,
                    next_height,
                    DEBIT_TIME_UNPLUMBED_2168,
                )
        },
    }
}
