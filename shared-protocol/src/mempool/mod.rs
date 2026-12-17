pub mod node_admission;
pub mod pool;
pub mod tagged_spend_admission;

/// Local admission/relay policy only. Historical block verification and state
/// application deliberately do not consult this predicate (Refs #3407, #3408).
pub fn privacy_admission_disabled(kind: crate::blockchain::transaction::TransactionType) -> bool {
    matches!(
        kind,
        crate::blockchain::transaction::TransactionType::RewardClaim
            | crate::blockchain::transaction::TransactionType::ConfidentialTransfer
    )
}

/// Admission and transaction-gossip policy, never historical block validity.
/// Staking stays refused until active, state-aware admission can prove nonce
/// safety and producer/peer agreement (Refs #3430).
pub fn local_admission_disabled(kind: crate::blockchain::transaction::TransactionType) -> bool {
    privacy_admission_disabled(kind)
        || matches!(
            kind,
            crate::blockchain::transaction::TransactionType::Stake
                | crate::blockchain::transaction::TransactionType::Unstake
        )
}

/// Transaction-gossip policy for transaction kinds a scheduled feature gates:
/// `true` when `tx` is of such a kind and the feature is NOT in force at
/// `next_height` (the block the transaction could be mined in, local tip + 1).
/// The p2p layer uses it at gossip ingress (to stop relaying, without
/// penalising the forwarding peer) and before publishing its own
/// transactions, so a gated kind travels the network only from the first
/// height it can be mined at. Admission/relay policy only, never block validity.
pub fn feature_gated_kind_inactive(tx: &crate::blockchain::transaction::Transaction, next_height: u64) -> bool {
    use crate::blockchain::transaction::TransactionType;
    match tx.tx_type {
        TransactionType::ProducerSetChange => {
            !crate::consensus::producer_set_tx::producer_set_change_v1_active(next_height)
        },
        // Evidence travels only once its kind is in force (attester evidence
        // never is in this release); an unparseable body is not relayed either.
        TransactionType::EquivocationEvidence => {
            !crate::consensus::equivocation::EquivocationEvidence::parse(tx).is_some_and(|e| e.active_at(next_height))
        },
        _ => false,
    }
}
