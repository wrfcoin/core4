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
//! - pending owner changes authorized before the offence are cancelled.
//!   The owner can re-sign them. Later authorizations retain their signed
//!   members, effective heights and epochs. If no epoch fits before them,
//!   remove the seat immediately after the last protected change instead.
//!   In that case deferred removal overrides even a post-offence re-seat.
//!   With a free epoch, removal is immediate and a later re-seat stands.
//!   Rebuilding the queue reapplies displaced penalties in epoch order.
//!
//! **An offence acts once.** The producer key and offence height identify
//! the act, irrespective of which pair of headers supplies the proof. The
//! record survives through the inclusive evidence window. An authorization
//! earlier in the same ordered batch is visible to the first proof. One
//! made after that proof is protected by the consumption record.
//!
//! **Bond.** No producer bond exists in this release (`producer_set_tx`
//! refuses every outsider seat until it does), so evidence removes the seat
//! only. Attester equivocation evidence is registered (`Attester`) but refused
//! until bonds can be bound to an offence's height (`attester_equivocation_v1`
//! has no behaviour yet).

use std::collections::{BTreeMap, BTreeSet};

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

/// Conditional checkpoint tail. Authorization means the height the owner
/// transaction was included, independent of how far ahead it was scheduled.
#[derive(Clone, Debug, Default, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct ProducerDiscipline {
    pub authorized_at: BTreeMap<u64, u64>, // queued epoch -> inclusion height
    pub consumed: BTreeSet<(u64, [u8; 32])>, // offence height and signing key
    /// Deferred penalties by epoch. Keep stable producer IDs, not the
    /// membership of the owner row that might subsequently be cancelled.
    pub pending_removals: BTreeMap<u64, Vec<String>>,
}

impl ProducerDiscipline {
    pub fn is_empty(&self) -> bool {
        self.authorized_at.is_empty() && self.consumed.is_empty() && self.pending_removals.is_empty()
    }

    pub(crate) fn track(&mut self, change: &ProducerSetChange, height: u64) -> Result<(), StateError> {
        use crate::consensus::producer_set_tx::{PRODUCER_SET_CHANGE_MIN_LEAD_BLOCKS, producer_set_change_v1_active};
        if producer_set_change_v1_active(height) || producer_equivocation_v1_active(height) {
            // The legacy #2290 transition does not pass through signed-transaction
            // admission. Enforce the same lead before tracking either path.
            if change.effective_height.saturating_sub(height) < PRODUCER_SET_CHANGE_MIN_LEAD_BLOCKS {
                return Err(refused("SP_PRODUCER_SET_LEAD"));
            }
            self.authorized_at.insert(change.epoch, height);
        }
        Ok(())
    }

    pub(crate) fn prune(&mut self, history: &[ProducerSetChange], height: u64) {
        self.consumed.retain(|(at, _)| height.saturating_sub(*at) <= EVIDENCE_WINDOW_BLOCKS);
        let queued = |epoch: &u64| {
            history.binary_search_by_key(epoch, |row| row.epoch).ok()
                .and_then(|i| history.get(i)).is_some_and(|row| row.effective_height > height)
        };
        self.authorized_at.retain(|epoch, _| queued(epoch));
        self.pending_removals.retain(|epoch, _| queued(epoch));
    }
}

#[derive(Debug, PartialEq, Eq)]
pub struct RemovalPlan {
    history: Vec<ProducerSetChange>,
    pending: BTreeMap<u64, Vec<String>>,
}

/// Determine the replacement without modifying a signed roster. A queued
/// row without an authorization predates tracking or is a derived removal.
/// The window is shorter than the minimum lead, so a protected owner row
/// cannot already be the roster due at the next height.
pub fn history_after_removal(
    history: &[ProducerSetChange],
    offender: &str,
    offence_height: u64,
    height: u64,
    house: &BTreeSet<String>,
    discipline: &ProducerDiscipline,
) -> Option<RemovalPlan> {
    let due = height.checked_add(1)?;
    let next = history.iter().rev().find(|c| c.effective_height <= due)?;
    // Signed authorizations are appended in block order. Preserve the
    // entire suffix starting with the first later authorization, including
    // any removals already deferred behind it for a different offender.
    let protected_from = history.iter().find(|row| {
        row.effective_height > height
            && discipline.authorized_at.get(&row.epoch).is_some_and(|at| *at > offence_height)
    }).map(|row| row.epoch);
    let protected = |c: &ProducerSetChange| protected_from.is_some_and(|epoch| c.epoch >= epoch);
    let queued_seat = history.iter().any(|c| {
        c.effective_height > height && !protected(c)
            && c.members.iter().any(|m| m.producer_id == offender)
    });
    let members = roster_after_removal(&next.members, offender, house);
    if members == next.members && !queued_seat {
        return None;
    }
    // Never resurrect an earlier offender just because the new offence
    // cancels the owner change that forced the first removal to wait.
    let mut pending = BTreeMap::new();
    let mut displaced = Vec::new();
    for row in history.iter().filter(|row| row.effective_height > height) {
        if let Some(ids) = discipline.pending_removals.get(&row.epoch) {
            if protected(row) {
                pending.insert(row.epoch, ids.clone());
            } else {
                displaced.extend(ids.iter().cloned());
            }
        }
    }
    displaced.push(offender.to_owned());
    let remove = |base: &[ProducerMember]| {
        displaced.iter().fold(base.to_vec(), |set, id| roster_after_removal(&set, id, house))
    };

    let mut out: Vec<_> = history.iter().filter(|c| c.effective_height <= height).cloned().collect();
    let mut keep = history.iter().filter(|c| c.effective_height > height && protected(c)).peekable();
    let Some(first) = keep.peek() else {
        let epoch = history.last()?.epoch.checked_add(1)?;
        out.push(ProducerSetChange::new(epoch, due, remove(&next.members)));
        return Some(RemovalPlan { history: out, pending });
    };
    let epoch = out.last()?.epoch.checked_add(1)?;
    if epoch < first.epoch {
        out.push(ProducerSetChange::new(epoch, due, remove(&next.members)));
        out.extend(keep.cloned());
    } else {
        // No epoch between the active set and the protected queue. Never
        // renumber or edit signed rows. Seat removal is the only penalty:
        // there is no producer bond to forfeit in this release.
        out.extend(keep.cloned());
        let last = out.last()?;
        let after = remove(&last.members);
        if after != last.members {
            out.push(ProducerSetChange::new(
                last.epoch.checked_add(1)?, last.effective_height.checked_add(1)?, after,
            ));
        }
        // Even if the protected row already excludes the offender, its
        // cancellation before it takes effect must not cancel the penalty.
        pending.entry(out.last()?.epoch).or_default().extend(displaced);
    }
    Some(RemovalPlan { history: out, pending })
}

/// Apply verified evidence at `height`. Refuses evidence that changes nothing.
pub fn apply(state: &mut State, evidence: &EquivocationEvidence, height: u64) -> Result<(), StateError> {
    verify_stateless(evidence, height)?;
    let EquivocationEvidence::Producer { a, .. } = evidence else {
        return Err(refused("SP_EQUIVOCATION_ATTESTER_PENDING"));
    };
    let offence = (a.header.height, a.header.producer_pubkey);
    if state.producer_discipline.consumed.contains(&offence) {
        return Err(refused("SP_EQUIVOCATION_NOTHING_TO_DO"));
    }
    let offender = resolve_authorized_producers_at(&state.producer_set_history, a.header.height)
        .map_err(StateError::Governance)?
        .into_iter()
        .find(|m| m.public_key == a.header.producer_pubkey)
        .ok_or_else(|| refused("SP_EQUIVOCATION_NOT_A_PRODUCER"))?
        .producer_id;
    let house = crate::consensus::producer_set_tx::house_producer_ids(&state.producer_set_history)
        .ok_or_else(|| refused("SP_EQUIVOCATION_NOT_A_PRODUCER"))?;
    let RemovalPlan { history, pending } = history_after_removal(&state.producer_set_history, &offender, a.header.height, height, &house, &state.producer_discipline)
        .ok_or_else(|| refused("SP_EQUIVOCATION_NOTHING_TO_DO"))?;
    crate::consensus::producer_set::validate_producer_set_history(&history)
        .map_err(|e| StateError::Governance(format!("SP_EQUIVOCATION_REMOVAL: {e:?}")))?;
    // Cancelled owner epochs must not transfer their authorization time
    // to a derived removal that occupies a gap before a protected epoch.
    state.producer_discipline.authorized_at.retain(|_, at| *at > a.header.height);
    state.producer_discipline.pending_removals = pending;
    state.producer_discipline.consumed.insert(offence);
    state.producer_set_history = history;
    Ok(())
}
