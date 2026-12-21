//! Post-quantum hybrid producer-set and block-producer attestation primitives
//! (foundation for migrating `block_producer_auth.rs`, `producer_set.rs`, and
//! governance keys from classical Ed25519 to `HybridEd25519MlDsa87` `0x11` /
//! future hash-based `HybridEd25519SlhDsa192s` `0x14`, Refs #372).
//!
//! Pure, ungated foundation types — zero changes to existing `111`/`888`
//! consensus paths or checkpoint layouts until explicitly scheduled.

use crate::crypto::agility::{CryptoSuiteId, TaggedPublicKey, TaggedSignature};
use crate::crypto::hash::{Hash, hash_bytes};
use std::collections::BTreeSet;

/// Domain tag for canonical PQ producer-set hashing.
pub const PRODUCER_SET_PQ_DOMAIN: &[u8] = b"wrfcoin.producer_set_pq.v1|";

/// Domain tag for PQ block-producer attestations.
pub const BLOCK_PRODUCER_PQ_DOMAIN: &[u8] = b"wrfcoin.block_producer_pq.v1|";

/// One authorized block producer with a conservative post-quantum `TaggedPublicKey`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ProducerMemberPq {
    pub producer_id: String,
    pub payout_address: String,
    pub public_key: TaggedPublicKey,
}

/// Errors returned when validating a PQ producer set or attestation.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ProducerPqError {
    EmptySet,
    EmptyField,
    DuplicateProducerId,
    DuplicateKeyId,
    /// Only conservative PQ suites (`0x11` ML-DSA-87 hybrid, `0x13` pure ML-DSA-87,
    /// `0x14` SLH-DSA-192s hybrid) are allowed for block-producer/governance roots.
    SuiteBelowRootThreshold(CryptoSuiteId),
    SignatureRejected,
}

/// Returns true iff `suite` is an **currently active** conservative root PQ
/// suite in `agility.rs` (`HybridEd25519MlDsa87` `0x11`). Future suites
/// (`0x13` pure ML-DSA-87, `0x14` SLH-DSA-192s hybrid) stay rejected until
/// explicitly activated in `verify_consensus_with_policy`.
pub const fn is_root_pq_suite(suite: CryptoSuiteId) -> bool {
    matches!(suite, CryptoSuiteId::HybridEd25519MlDsa87)
}

/// A full-replacement PQ producer committee with order-independent canonical hash.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ProducerSetChangePq {
    pub epoch: u64,
    pub effective_height: u64,
    pub members: Vec<ProducerMemberPq>,
}

impl ProducerSetChangePq {
    pub fn canonical_members(&self) -> Vec<&ProducerMemberPq> {
        let mut sorted: Vec<&ProducerMemberPq> = self.members.iter().collect();
        sorted.sort_by(|a, b| a.producer_id.cmp(&b.producer_id));
        sorted
    }

    pub fn validate(&self) -> Result<(), ProducerPqError> {
        if self.members.is_empty() {
            return Err(ProducerPqError::EmptySet);
        }
        let mut ids = BTreeSet::new();
        let mut keys = BTreeSet::new();
        for m in &self.members {
            if m.producer_id.is_empty() || m.payout_address.is_empty() {
                return Err(ProducerPqError::EmptyField);
            }
            if !is_root_pq_suite(m.public_key.suite()) {
                return Err(ProducerPqError::SuiteBelowRootThreshold(m.public_key.suite()));
            }
            if !ids.insert(m.producer_id.as_str()) {
                return Err(ProducerPqError::DuplicateProducerId);
            }
            if !keys.insert(m.public_key.key_id()) {
                return Err(ProducerPqError::DuplicateKeyId);
            }
        }
        Ok(())
    }

    pub fn producer_set_hash(&self) -> Hash {
        let sorted = self.canonical_members();
        let mut m = Vec::with_capacity(64 + sorted.len() * 128);
        m.extend_from_slice(PRODUCER_SET_PQ_DOMAIN);
        m.extend_from_slice(&self.epoch.to_le_bytes());
        m.extend_from_slice(&self.effective_height.to_le_bytes());
        m.extend_from_slice(&(sorted.len() as u64).to_le_bytes());
        for member in sorted {
            let id_b = member.producer_id.as_bytes();
            let addr_b = member.payout_address.as_bytes();
            let key_b = member.public_key.to_tagged_bytes();
            m.extend_from_slice(&(id_b.len() as u64).to_le_bytes());
            m.extend_from_slice(id_b);
            m.extend_from_slice(&(addr_b.len() as u64).to_le_bytes());
            m.extend_from_slice(addr_b);
            m.extend_from_slice(&(key_b.len() as u64).to_le_bytes());
            m.extend_from_slice(&key_b);
        }
        hash_bytes(&m)
    }
}

/// Verify a conservative PQ block-producer attestation over `block_digest`.
pub fn verify_producer_pq_attestation(
    member_key: &TaggedPublicKey,
    chain_id: &str,
    height: u64,
    block_digest: &[u8; 32],
    signature: &TaggedSignature,
) -> Result<(), ProducerPqError> {
    if !is_root_pq_suite(member_key.suite()) {
        return Err(ProducerPqError::SuiteBelowRootThreshold(member_key.suite()));
    }
    let mut preimage = Vec::with_capacity(80 + chain_id.len());
    preimage.extend_from_slice(BLOCK_PRODUCER_PQ_DOMAIN);
    preimage.extend_from_slice(&(chain_id.len() as u64).to_le_bytes());
    preimage.extend_from_slice(chain_id.as_bytes());
    preimage.extend_from_slice(&height.to_le_bytes());
    preimage.extend_from_slice(block_digest);
    member_key
        .verify_consensus_with_policy(&preimage, signature, true)
        .map_err(|_| ProducerPqError::SignatureRejected)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::crypto::agility::{MlDsa65KeyPair, MlDsa87KeyPair, derive_mldsa65_seed_from_master, derive_mldsa87_seed_from_master};
    use crate::crypto::signature::{PrivateKey, PublicKey};

    fn make_hybrid87(seed: u8) -> (PrivateKey, MlDsa87KeyPair, TaggedPublicKey) {
        let ed = PrivateKey::from_bytes(&[seed; 32]).unwrap();
        let pq = MlDsa87KeyPair::from_seed(derive_mldsa87_seed_from_master(&[seed; 32]));
        let pk = TaggedPublicKey::from_hybrid_ed25519_mldsa87(&PublicKey::from_private_key(&ed), &pq.public_key);
        (ed, pq, pk)
    }

    #[test]
    fn validates_root_threshold_and_order_independent_hash() {
        let (_, _, pk1) = make_hybrid87(1);
        let (_, _, pk2) = make_hybrid87(2);
        let m1 = ProducerMemberPq { producer_id: "p1".into(), payout_address: "0x01".into(), public_key: pk1 };
        let m2 = ProducerMemberPq { producer_id: "p2".into(), payout_address: "0x02".into(), public_key: pk2 };
        let s_ab = ProducerSetChangePq { epoch: 1, effective_height: 100, members: vec![m1.clone(), m2.clone()] };
        let s_ba = ProducerSetChangePq { epoch: 1, effective_height: 100, members: vec![m2, m1] };
        assert_eq!(s_ab.validate(), Ok(()));
        assert_eq!(s_ab.producer_set_hash(), s_ba.producer_set_hash());

        // ML-DSA-65 (0x10) rejected for conservative producer root set.
        let ed = PrivateKey::from_bytes(&[5; 32]).unwrap();
        let pq65 = MlDsa65KeyPair::from_seed(derive_mldsa65_seed_from_master(&[5; 32]));
        let pk65 = TaggedPublicKey::from_hybrid_ed25519_mldsa65(&PublicKey::from_private_key(&ed), &pq65.public_key);
        let bad = ProducerSetChangePq {
            epoch: 1,
            effective_height: 100,
            members: vec![ProducerMemberPq { producer_id: "p1".into(), payout_address: "0x01".into(), public_key: pk65 }],
        };
        assert_eq!(
            bad.validate(),
            Err(ProducerPqError::SuiteBelowRootThreshold(CryptoSuiteId::HybridEd25519MlDsa65))
        );
    }

    #[test]
    fn verifies_hybrid_mldsa87_producer_attestation_and_binds_chain() {
        let (ed, pq, pk) = make_hybrid87(11);
        let block_digest = [0x42u8; 32];
        let mut preimage = Vec::new();
        preimage.extend_from_slice(BLOCK_PRODUCER_PQ_DOMAIN);
        preimage.extend_from_slice(&(3u64).to_le_bytes());
        preimage.extend_from_slice(b"111");
        preimage.extend_from_slice(&50u64.to_le_bytes());
        preimage.extend_from_slice(&block_digest);
        let ed_sig = ed.sign(&preimage);
        let pq_sig = pq.secret_key.sign(&preimage).unwrap();
        let sig = TaggedSignature::from_hybrid_ed25519_mldsa87(&ed_sig, &pq_sig);
        assert_eq!(verify_producer_pq_attestation(&pk, "111", 50, &block_digest, &sig), Ok(()));
        // Wrong chain_id (888 vs 111) fails closed.
        assert_eq!(
            verify_producer_pq_attestation(&pk, "888", 50, &block_digest, &sig),
            Err(ProducerPqError::SignatureRejected)
        );
    }
}
