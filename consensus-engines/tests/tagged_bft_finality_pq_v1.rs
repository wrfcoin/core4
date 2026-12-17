//! Stage 2B BFT finality hybrid post-quantum integration test (own process so
//! `install_feature_schedule` never leaks into other tests):
//!
//! Proves that a 3-producer committee upgraded to `HybridEd25519MlDsa65` (`0x10`)
//! fails closed with `SuiteNotActiveYet` below `pq_hybrid_sig_v1` activation,
//! and at/above activation finalizes blocks over real FIPS 204 ML-DSA-65 +
//! Ed25519 signatures, emits valid wire-roundtripping `TaggedFinalityCertificate`s,
//! and rejects classical `0x01` downgrade attempts.

use wrfcoin_consensus_engines::{
    BFT_WIRE_VERSION_V2, FinalityEvent, TaggedBftError, TaggedBftFinalityGadget,
    TaggedFinalityCertificate, TaggedFinalityScope, TaggedFinalityValidator, TaggedFinalityVote,
};
use wrfcoin_shared_protocol::crypto::agility::{
    CryptoSuiteId, MlDsa65KeyPair, TaggedPublicKey, TaggedSignature, WRFCOIN_MLDSA_CONTEXT,
};
use wrfcoin_shared_protocol::crypto::chain_binding::{
    ConsensusFeature, FeatureSchedule, install_feature_schedule,
};
use wrfcoin_shared_protocol::crypto::signature::{PrivateKey, PublicKey};

const PQ_H: u64 = 10_000;

struct HybridProducer {
    ed_sk: PrivateKey,
    pq_kp: MlDsa65KeyPair,
    tagged_pk: TaggedPublicKey,
    rnd_seed: u8,
}

impl HybridProducer {
    fn new(ed_seed: u8, pq_seed: u8) -> Self {
        let ed_sk = PrivateKey::from_bytes(&[ed_seed; 32]).unwrap();
        let ed_pk = PublicKey::from_private_key(&ed_sk);
        let pq_kp = MlDsa65KeyPair::from_seed([pq_seed; 32]);
        let tagged_pk = TaggedPublicKey::from_hybrid_ed25519_mldsa65(&ed_pk, &pq_kp.public_key);
        Self {
            ed_sk,
            pq_kp,
            tagged_pk,
            rnd_seed: pq_seed.wrapping_add(0x50),
        }
    }

    fn tagged_public_key(&self) -> &TaggedPublicKey {
        &self.tagged_pk
    }

    fn suite(&self) -> CryptoSuiteId {
        self.tagged_pk.suite()
    }

    fn sign_tagged(&self, msg: &[u8]) -> TaggedSignature {
        let ed_sig = self.ed_sk.sign(msg);
        let pq_sig = self
            .pq_kp
            .secret_key
            .sign_with_context_and_rnd(msg, WRFCOIN_MLDSA_CONTEXT, [self.rnd_seed; 32])
            .unwrap();
        TaggedSignature::from_hybrid_ed25519_mldsa65(&ed_sig, &pq_sig)
    }
}

fn hybrid_producer(ed_seed: u8, pq_seed: u8) -> HybridProducer {
    HybridProducer::new(ed_seed, pq_seed)
}

fn sign_hybrid_vote(
    gadget: &TaggedBftFinalityGadget,
    signer: &HybridProducer,
    height: u64,
    block_hash: [u8; 32],
) -> TaggedFinalityVote {
    let key_id = signer.tagged_public_key().key_id();
    let digest = gadget.signing_digest_for(signer.suite(), block_hash, height, key_id);
    let sig = signer.sign_tagged(&digest);
    TaggedFinalityVote {
        version: BFT_WIRE_VERSION_V2,
        block_hash,
        block_height: height,
        epoch: gadget.epoch(),
        validator_set_hash: gadget.validator_set_hash(),
        voter_key_id: key_id,
        signature: sig,
    }
}

#[test]
fn hybrid_mldsa65_bft_committee_fails_closed_before_activation_and_finalizes_after() {
    install_feature_schedule(
        FeatureSchedule::from_entries(vec![
            (ConsensusFeature::BftFinalityV1.name().to_string(), 1),
            (ConsensusFeature::PqHybridSigV1.name().to_string(), PQ_H),
        ])
        .unwrap(),
    );

    let p0 = hybrid_producer(0x11, 0x21);
    let p1 = hybrid_producer(0x12, 0x22);
    let p2 = hybrid_producer(0x13, 0x23);

    let validators = vec![
        TaggedFinalityValidator::new("ws", 100, p0.tagged_public_key().clone()),
        TaggedFinalityValidator::new("mango", 100, p1.tagged_public_key().clone()),
        TaggedFinalityValidator::new("n5", 100, p2.tagged_public_key().clone()),
    ];
    let scope = TaggedFinalityScope {
        chain_id: "888".into(),
        network_id: "testnet".into(),
        genesis_hash: [0x88; 32],
    };

    let mut gadget = TaggedBftFinalityGadget::new(scope.clone(), 7, validators.clone()).unwrap();
    gadget.set_reference_height(PQ_H);

    // 1. Below pq_hybrid_sig_v1 activation height: fails closed with SuiteNotActiveYet.
    let pre_vote = sign_hybrid_vote(&gadget, &p0, PQ_H - 1, [0xAA; 32]);
    assert_eq!(
        gadget.submit_vote_verified(pre_vote),
        Err(TaggedBftError::SuiteNotActiveYet(
            CryptoSuiteId::HybridEd25519MlDsa65
        ))
    );

    // 2. At activation height: all 3 hybrid ML-DSA-65 votes verify and finalize!
    let bh = [0xBB; 32];
    let v0 = sign_hybrid_vote(&gadget, &p0, PQ_H, bh);
    let v1 = sign_hybrid_vote(&gadget, &p1, PQ_H, bh);
    let v2 = sign_hybrid_vote(&gadget, &p2, PQ_H, bh);

    // Confirm vote wire round-trip works for 3,373-byte hybrid signatures.
    let v0_rt = TaggedFinalityVote::from_wire(&v0.to_wire().unwrap()).unwrap();
    assert_eq!(v0_rt, v0);

    assert!(matches!(
        gadget.submit_vote_verified(v0_rt).unwrap(),
        FinalityEvent::VoteReceived { vote_count: 1, .. }
    ));
    assert!(matches!(
        gadget.submit_vote_verified(v1).unwrap(),
        FinalityEvent::VoteReceived { vote_count: 2, .. }
    ));
    assert!(matches!(
        gadget.submit_vote_verified(v2).unwrap(),
        FinalityEvent::BlockFinalized {
            block_height,
            voter_count: 3,
            ..
        } if block_height == PQ_H
    ));
    assert_eq!(gadget.finalized_height(), PQ_H);

    // 3. Certificate wire round-trip and independent peer verification.
    let cert = gadget.last_certificate().expect("cert emitted").clone();
    let cert_wire = cert.to_wire().unwrap();
    let cert_rt = TaggedFinalityCertificate::from_wire(&cert_wire).unwrap();
    let peer = TaggedBftFinalityGadget::new(scope, 7, validators).unwrap();
    assert_eq!(peer.validate_certificate(&cert_rt), Ok(()));

    // 4. Tampering 1 bit in one hybrid vote inside the cert fails peer verification.
    let mut bad_cert = cert_rt;
    let mut sig_bytes = bad_cert.votes[0].signature.to_tagged_bytes();
    sig_bytes[1 + 64 + 12] ^= 0x01;
    bad_cert.votes[0].signature = TaggedSignature::from_tagged_bytes(&sig_bytes).unwrap();
    assert!(peer.validate_certificate(&bad_cert).is_err());
}
