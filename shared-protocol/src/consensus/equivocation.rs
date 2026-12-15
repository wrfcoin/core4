//! Producer equivocation evidence (`producer_equivocation_v1`).
//!
//! An `EquivocationEvidence` transaction carries two signed block headers at
//! one height from one producer key that differ: proof the key signed two
//! blocks at that height. Anyone may relay it; it pays nothing to its sender.
//! No report, vote or owner action is needed.
//!
//! **What is signed.** From `producer_equivocation_v1`, producers sign a
//! compact header commitment (`block_producer_auth::HeaderCommitment`: header
//! fields, producer key, and fixed-size commitments to the transaction-hash
//! list and the metadata). So the evidence is a few hundred bytes whatever the
//! block size, and it fits the ordinary transaction path. Only headers at
//! heights where the feature is in force can be evidence.
//!
//! **Effect: the seat is removed from the next block.** The roster that would
//! be in force at the next block, minus the offender, becomes a new
//! producer-set change effective at `height + 1` (epoch above every epoch in
//! the history). Rules on the resulting roster:
//! - outsiders must stay strictly under one third; if removing the offender
//!   breaks that, every outsider is removed too (the owner re-seats);
//! - the final producer is never removed (the chain must keep a producer);
//! - every queued change (effective after `height`) is cancelled; the owner
//!   re-signs any change still wanted. A queued change taking effect at
//!   `height + 1` is the roster the removal starts from.
//!
//! **An offence acts once.** Evidence is valid only within
//! [`EVIDENCE_WINDOW_BLOCKS`] of the offence height `o`, and it acts only on
//! the roster due at the next block or on a queued change taking effect at or
//! before `o + PRODUCER_SET_CHANGE_MIN_LEAD_BLOCKS`. Every owner change needs
//! that run-up, so a change that early was authorized before the offence; a
//! change authorized after the offence takes effect later and is never touched
//! by it. The first removal cancels every queued change, so the same offence
//! (in either header order, or carried again in the same block) finds nothing
//! left to act on and is refused, whatever the owner authorizes afterwards.
//! This is derived from the history; no separate record is kept.
//!
//! **Bond.** No producer bond exists in this release (`producer_set_tx`
//! refuses every outsider seat until it does), so evidence removes the seat
//! only. Attester equivocation evidence is registered (`Attester`) but refused
//! until bonds can be bound to an offence's height (`attester_equivocation_v1`
//! has no behaviour yet).

use std::collections::BTreeSet;

use crate::blockchain::state::{State, StateError};
use crate::blockchain::transaction::{OracleAttestationPayload, Transaction, TransactionType};
use crate::consensus::block_producer_auth::{
    HeaderCommitment, header_commitment_body, header_commitment_preimage, header_commitment_signing_active,
};
use crate::consensus::producer_authority::resolve_authorized_producers_at;
use crate::consensus::producer_set::{ProducerMember, ProducerSetChange};
use crate::crypto::chain_binding::{
    ChainIdentity, ConsensusFeature, SigningProtocolVersion, feature_active, protocol_version_at,
};
use crate::crypto::signature::{PublicKey, Signature};

/// At most this many evidence transactions per block.
pub const MAX_EQUIVOCATION_EVIDENCE_PER_BLOCK: usize = 4;

/// Evidence is valid only while `carrying height - offence height` is at most
/// this. Must stay below the producer-set run-up (checked below).
pub const EVIDENCE_WINDOW_BLOCKS: u64 = 256;

const _: () = assert!(
    EVIDENCE_WINDOW_BLOCKS < crate::consensus::producer_set_tx::PRODUCER_SET_CHANGE_MIN_LEAD_BLOCKS,
    "the evidence window must be shorter than the re-seating run-up"
);

pub fn producer_equivocation_v1_active(height: u64) -> bool {
    feature_active(ConsensusFeature::ProducerEquivocationV1, height)
}

/// A signed header: the commitment plus the producer's signature over it.
#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SignedBlockHeader {
    pub header: HeaderCommitment,
    pub producer_sig: Vec<u8>,
}

impl SignedBlockHeader {
    pub fn from_block(block: &crate::blockchain::block::Block) -> Self {
        Self {
            header: HeaderCommitment::of(block, &block.producer_pubkey),
            producer_sig: block.producer_sig.clone(),
        }
    }

    /// The 32-byte digest the producer signed.
    pub fn signing_digest(&self, identity: &ChainIdentity, version: SigningProtocolVersion) -> [u8; 32] {
        let preimage = header_commitment_preimage(&header_commitment_body(&self.header), identity, version);
        *crate::crypto::hash::hash_bytes(&preimage).as_bytes()
    }

    /// Whether `producer_sig` verifies over the digest under the header's key.
    pub fn verifies(&self, identity: &ChainIdentity, version: SigningProtocolVersion) -> bool {
        let (Ok(key), Ok(sig)) =
            (PublicKey::from_bytes(&self.header.producer_pubkey), Signature::from_bytes(&self.producer_sig))
        else {
            return false;
        };
        key.verify(&self.signing_digest(identity, version), &sig)
    }
}

/// The evidence kinds.
#[derive(Clone, Debug, PartialEq, serde::Serialize, serde::Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub enum EquivocationEvidence {
    Producer { a: SignedBlockHeader, b: SignedBlockHeader },
    /// Registered for `attester_equivocation_v1`; refused in this release.
    Attester { a: OracleAttestationPayload, b: OracleAttestationPayload },
}

impl EquivocationEvidence {
    pub fn parse(tx: &Transaction) -> Option<Self> {
        if tx.tx_type != TransactionType::EquivocationEvidence {
            return None;
        }
        serde_json::from_str(tx.data.as_deref()?).ok()
    }

    /// Whether this kind can be carried at `height`. Attester evidence never
    /// can in this release.
    pub fn active_at(&self, height: u64) -> bool {
        match self {
            Self::Producer { .. } => producer_equivocation_v1_active(height),
            Self::Attester { .. } => false,
        }
    }
}

/// Build the carrying transaction: one input fingerprinting the evidence and
/// one zero-value output, like the other governance carriers. No funds move.
pub fn equivocation_evidence_transaction(evidence: &EquivocationEvidence) -> Transaction {
    use crate::blockchain::transaction::{TransactionInput, TransactionOutput};
    let data = serde_json::to_string(evidence).expect("evidence serializes"); // panic-ok: plain structs of strings, bytes and integers
    let fingerprint = crate::crypto::hash::hash_bytes(data.as_bytes());
    let input = TransactionInput {
        txid: crate::crypto::hash::hash_bytes(format!("equivocation_evidence:{}", fingerprint.to_hex()).as_bytes()),
        vout: 0,
        signature: None,
        public_key: None,
        coinbase_data: None,
    };
    let output = TransactionOutput {
        amount: 0,
        address: "equivocation_evidence".to_string(),
        script: String::new(),
        nft_data: None,
    };
    let mut tx = Transaction::new(vec![input], vec![output]);
    tx.tx_type = TransactionType::EquivocationEvidence;
    tx.data = Some(data);
    tx.set_id();
    tx
}

fn refused(code: &str) -> StateError {
    StateError::Governance(code.to_string())
}

/// State-free checks, run by admission, the block classifier and apply.
pub fn verify_stateless(evidence: &EquivocationEvidence, height: u64) -> Result<(), StateError> {
    match evidence {
        EquivocationEvidence::Attester { .. } => Err(refused("SP_EQUIVOCATION_ATTESTER_PENDING")),
        EquivocationEvidence::Producer { a, b } => {
            if !producer_equivocation_v1_active(height) {
                return Err(refused("SP_EQUIVOCATION_INACTIVE"));
            }
            let (ha, hb) = (&a.header, &b.header);
            // Only headers signed as commitments (feature in force at the
            // offence height) can be evidence.
            if ha.height != hb.height
                || ha.height > height
                || height - ha.height > EVIDENCE_WINDOW_BLOCKS
                || !header_commitment_signing_active(ha.height)
            {
                return Err(refused("SP_EQUIVOCATION_WINDOW"));
            }
            let identity = ChainIdentity::active();
            let version = protocol_version_at(ha.height);
            if ha.producer_pubkey != hb.producer_pubkey
                || a.signing_digest(identity, version) == b.signing_digest(identity, version)
                || !a.verifies(identity, version)
                || !b.verifies(identity, version)
            {
                return Err(refused("SP_EQUIVOCATION_PRODUCER_PROOF"));
            }
            Ok(())
        },
    }
}

/// `members` minus `offender`, then: if outsiders (not in `house`) would hold
/// one third or more, every outsider is removed as well; if nothing would be
/// left, `members` unchanged (the final producer is never removed).
pub fn roster_after_removal(
    members: &[ProducerMember],
    offender: &str,
    house: &BTreeSet<String>,
) -> Vec<ProducerMember> {
    let mut out: Vec<ProducerMember> = members.iter().filter(|m| m.producer_id != offender).cloned().collect();
    let outsiders = out.iter().filter(|m| !house.contains(&m.producer_id)).count();
    if outsiders > 0 && outsiders.saturating_mul(3) >= out.len() {
        out.retain(|m| house.contains(&m.producer_id));
    }
    if out.is_empty() {
        return members.to_vec();
    }
    out
}

/// The producer-set history after removing `offender` for an offence at
/// `offence_height`, carried in a block at `height` (policy in the module
/// docs). `None` when the offence has nothing to act on: the offender is not
/// in the roster due at `height + 1`, and no queued change authorized before
/// the offence (effective at or before `offence_height + PRODUCER_SET_CHANGE_MIN_LEAD_BLOCKS`)
/// seats it.
pub fn history_after_removal(
    history: &[ProducerSetChange],
    offender: &str,
    offence_height: u64,
    height: u64,
    house: &BTreeSet<String>,
) -> Option<Vec<ProducerSetChange>> {
    let next = history.iter().rev().find(|c| c.effective_height <= height.saturating_add(1))?;
    let authorized_before_offence = offence_height
        .saturating_add(crate::consensus::producer_set_tx::PRODUCER_SET_CHANGE_MIN_LEAD_BLOCKS);
    let queued_seat = history.iter().any(|c| {
        c.effective_height > height
            && c.effective_height <= authorized_before_offence
            && c.members.iter().any(|m| m.producer_id == offender)
    });
    let members = roster_after_removal(&next.members, offender, house);
    if members == next.members && !queued_seat {
        return None;
    }
    let epoch = history.iter().map(|c| c.epoch).max().unwrap_or(0).saturating_add(1);
    let mut out: Vec<ProducerSetChange> = history.iter().filter(|c| c.effective_height <= height).cloned().collect();
    out.push(ProducerSetChange::new(epoch, height.saturating_add(1), members));
    Some(out)
}

/// Apply verified evidence at `height`. Refuses evidence that changes nothing.
pub fn apply(state: &mut State, evidence: &EquivocationEvidence, height: u64) -> Result<(), StateError> {
    verify_stateless(evidence, height)?;
    let EquivocationEvidence::Producer { a, .. } = evidence else {
        return Err(refused("SP_EQUIVOCATION_ATTESTER_PENDING"));
    };
    let offender = resolve_authorized_producers_at(&state.producer_set_history, a.header.height)
        .map_err(StateError::Governance)?
        .into_iter()
        .find(|m| m.public_key == a.header.producer_pubkey)
        .ok_or_else(|| refused("SP_EQUIVOCATION_NOT_A_PRODUCER"))?
        .producer_id;
    let house = crate::consensus::producer_set_tx::house_producer_ids(&state.producer_set_history)
        .ok_or_else(|| refused("SP_EQUIVOCATION_NOT_A_PRODUCER"))?;
    let history = history_after_removal(&state.producer_set_history, &offender, a.header.height, height, &house)
        .ok_or_else(|| refused("SP_EQUIVOCATION_NOTHING_TO_DO"))?;
    crate::consensus::producer_set::validate_producer_set_history(&history)
        .map_err(|e| StateError::Governance(format!("SP_EQUIVOCATION_REMOVAL: {e:?}")))?;
    state.producer_set_history = history;
    Ok(())
}
