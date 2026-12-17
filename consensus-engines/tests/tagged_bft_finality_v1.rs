//! Integration tests for `TaggedBftFinalityGadget` (`bft_finality_v1`, Slice 1).
//!
//! Verifies:
//! 1. 3-producer strict `> 2/3` quorum (2/3 never finalizes; 3/3 finalizes,
//!    emits `FinalitySignal`, populates deterministic `TaggedFinalityCertificate`,
//!    and reports truthful `participation_rate`).
//! 2. 4-validator `3/4` (`f = 1`) quorum works automatically under the same rule.
//! 3. `from_producer_set` builds a live tagged gadget directly from `ProducerSetChange`.
//! 4. Chain/network/genesis/epoch/committee binding rejects cross-chain and
//!    stale-committee votes.
//! 5. Owner Condition #1 downgrade lock: a committee member upgraded to
//!    `HybridEd25519MlDsa65` (`0x10`) or `HybridEd25519MlDsa87` (`0x11`)
//!    unconditionally rejects classical `Ed25519` (`0x01`) votes even from the
//!    same underlying Ed25519 key.
//! 6. Equivocation detection, duplicate vote handling, wire-version framing,
//!    and certificate replay / DoS guard.

use rand::{SeedableRng, rngs::StdRng};
use wrfcoin_consensus_engines::{
    BFT_WIRE_VERSION_V2, FinalityEvent, TaggedBftError, TaggedBftFinalityGadget,
    TaggedFinalityCertificate, TaggedFinalityScope, TaggedFinalityValidator, TaggedFinalityVote,
};
use wrfcoin_shared_protocol::consensus::finality::finality_signal_channel;
use wrfcoin_shared_protocol::consensus::producer_set::{ProducerMember, ProducerSetChange};
use wrfcoin_shared_protocol::crypto::agility::{
    CryptoSuiteId, ML_DSA_65_PUBKEY_LEN, ML_DSA_87_PUBKEY_LEN, TaggedPublicKey, TaggedSignature,
};
use wrfcoin_shared_protocol::crypto::signature::{PrivateKey, PublicKey};

fn keypair(seed: u64) -> (PrivateKey, PublicKey) {
    let mut rng = StdRng::seed_from_u64(seed);
    let sk = PrivateKey::generate(&mut rng);
    let pk = PublicKey::from_private_key(&sk);
    (sk, pk)
}

fn scope_888() -> TaggedFinalityScope {
    TaggedFinalityScope::new("888", "testnet", [0x55; 32])
}

fn sign_ed25519_vote(
    gadget: &TaggedBftFinalityGadget,
    sk: &PrivateKey,
    pk: &PublicKey,
    block_height: u64,
    block_hash: [u8; 32],
) -> TaggedFinalityVote {
    let tagged_pk = TaggedPublicKey::from_ed25519(pk);
    let voter_key_id = tagged_pk.key_id();
    let digest = gadget.signing_digest_for(
        CryptoSuiteId::Ed25519,
        block_hash,
        block_height,
        voter_key_id,
    );
    let sig = TaggedSignature::from_ed25519(&sk.sign(&digest));
    TaggedFinalityVote {
        version: BFT_WIRE_VERSION_V2,
        block_hash,
        block_height,
        epoch: gadget.epoch(),
        validator_set_hash: gadget.validator_set_hash(),
        voter_key_id,
        signature: sig,
    }
}

#[tokio::test]
async fn three_producer_unanimous_quorum_emits_signal_cert_and_wire_roundtrips() {
    let (sk_ws, pk_ws) = keypair(101);
    let (sk_mango, pk_mango) = keypair(102);
    let (sk_n5, pk_n5) = keypair(103);

    let producer_set = ProducerSetChange::new(
        3,
        1,
        vec![
            ProducerMember {
                producer_id: "ws".into(),
                payout_address: "0x1111111111111111111111111111111111111111".into(),
                public_key: pk_ws.as_bytes().try_into().unwrap(),
            },
            ProducerMember {
                producer_id: "mango".into(),
                payout_address: "0x2222222222222222222222222222222222222222".into(),
                public_key: pk_mango.as_bytes().try_into().unwrap(),
            },
            ProducerMember {
                producer_id: "n5".into(),
                payout_address: "0x3333333333333333333333333333333333333333".into(),
                public_key: pk_n5.as_bytes().try_into().unwrap(),
            },
        ],
    );

    let (sink_tx, mut sink_rx) = finality_signal_channel();
    let mut gadget =
        TaggedBftFinalityGadget::from_producer_set(scope_888(), &producer_set, Some(sink_tx))
            .expect("producer-set gadget");
    gadget.set_reference_height(50_200);
    assert_eq!(gadget.epoch(), 3);
    assert_eq!(gadget.validator_count(), 3);
    assert_eq!(gadget.total_weight(), 300);
    assert_eq!(gadget.required_weight(), 201);
    assert_eq!(gadget.participation_bps(), 0);

    let h = 50_200;
    let bh = [0xAB; 32];

    // Votes 1 & 2 (200/300 = exactly 2/3): must NOT finalize.
    let v_ws = sign_ed25519_vote(&gadget, &sk_ws, &pk_ws, h, bh);
    let v_ws_wire = v_ws.to_wire().expect("vote wire encode");
    assert!(v_ws_wire.len() < 256, "Ed25519 tagged vote stays tiny");
    let v_ws_dec = TaggedFinalityVote::from_wire(&v_ws_wire).expect("vote wire decode");
    assert_eq!(v_ws_dec, v_ws);

    assert!(matches!(
        gadget.submit_vote_verified(v_ws_dec).unwrap(),
        FinalityEvent::VoteReceived { vote_count: 1, .. }
    ));

    // Duplicate same-block vote is gracefully ignored.
    let dup = sign_ed25519_vote(&gadget, &sk_ws, &pk_ws, h, bh);
    assert!(matches!(
        gadget.submit_vote_verified(dup).unwrap(),
        FinalityEvent::DuplicateVoteRejected { .. }
    ));

    // Equivocation (conflicting block hash at same height) is caught immediately.
    let equiv = sign_ed25519_vote(&gadget, &sk_ws, &pk_ws, h, [0xCD; 32]);
    assert!(matches!(
        gadget.submit_vote_verified(equiv).unwrap_err(),
        TaggedBftError::Equivocation { block_height, .. } if block_height == h
    ));

    let v_mango = sign_ed25519_vote(&gadget, &sk_mango, &pk_mango, h, bh);
    assert!(matches!(
        gadget.submit_vote_verified(v_mango).unwrap(),
        FinalityEvent::VoteReceived { vote_count: 2, .. }
    ));
    assert!(!gadget.is_finalized(h));
    assert!(sink_rx.try_recv().is_err(), "2/3 must not finalize");

    // Vote 3 (300/300 > 2/3): finalizes and emits signal + deterministic cert.
    let v_n5 = sign_ed25519_vote(&gadget, &sk_n5, &pk_n5, h, bh);
    assert!(matches!(
        gadget.submit_vote_verified(v_n5).unwrap(),
        FinalityEvent::BlockFinalized { voter_count: 3, total_vote_weight: 300, .. }
    ));
    assert!(gadget.is_finalized(h));
    assert_eq!(gadget.finalized_height(), h);
    assert_eq!(gadget.participation_bps(), 10_000);

    let signal = sink_rx.recv().await.expect("finality signal");
    assert_eq!(signal.height, h);
    assert_eq!(signal.block_hash, bh);
    assert_eq!(signal.source, "bft-gadget-v2");

    // Certificate wire round-trip and independent peer validation.
    let cert = gadget.last_certificate().expect("cert emitted").clone();
    let cert_wire = cert.to_wire().expect("cert wire encode");
    let cert_dec = TaggedFinalityCertificate::from_wire(&cert_wire).expect("cert wire decode");
    assert_eq!(cert_dec, cert);

    let peer_gadget =
        TaggedBftFinalityGadget::from_producer_set(scope_888(), &producer_set, None).unwrap();
    assert_eq!(peer_gadget.validate_certificate(&cert_dec), Ok(()));

    // A peer on a different chain/genesis MUST reject the exact same certificate!
    let other_chain = TaggedBftFinalityGadget::from_producer_set(
        TaggedFinalityScope::new("888", "testnet", [0x99; 32]),
        &producer_set,
        None,
    )
    .unwrap();
    assert!(
        other_chain.validate_certificate(&cert_dec).is_err(),
        "genesis-bound v3 preimage must prevent cross-genesis replay"
    );
}

#[test]
fn four_validator_set_reaches_supermajority_at_three_of_four() {
    let pairs: Vec<_> = (201..=204).map(keypair).collect();
    let validators: Vec<_> = pairs
        .iter()
        .enumerate()
        .map(|(i, (_, pk))| {
            TaggedFinalityValidator::new(format!("v{i}"), 100, TaggedPublicKey::from_ed25519(pk))
        })
        .collect();
    let mut gadget = TaggedBftFinalityGadget::new(scope_888(), 0, validators).unwrap();
    assert_eq!(gadget.required_weight(), 267);

    let bh = [0x42; 32];
    assert!(matches!(
        gadget.submit_vote_verified(sign_ed25519_vote(&gadget, &pairs[0].0, &pairs[0].1, 10, bh)).unwrap(),
        FinalityEvent::VoteReceived { .. }
    ));
    assert!(matches!(
        gadget.submit_vote_verified(sign_ed25519_vote(&gadget, &pairs[1].0, &pairs[1].1, 10, bh)).unwrap(),
        FinalityEvent::VoteReceived { .. }
    ));
    assert!(!gadget.is_finalized(10));

    // 3rd of 4 = 300/400 > 2/3 -> finalizes with 75.00% (7_500 bps) participation.
    assert!(matches!(
        gadget.submit_vote_verified(sign_ed25519_vote(&gadget, &pairs[2].0, &pairs[2].1, 10, bh)).unwrap(),
        FinalityEvent::BlockFinalized { voter_count: 3, .. }
    ));
    assert_eq!(gadget.participation_bps(), 7_500);
}

#[test]
fn pq_upgraded_validator_unconditionally_rejects_classical_ed25519_votes() {
    let (sk, pk) = keypair(301);
    for (suite, pq_len) in [
        (CryptoSuiteId::HybridEd25519MlDsa65, ML_DSA_65_PUBKEY_LEN),
        (CryptoSuiteId::HybridEd25519MlDsa87, ML_DSA_87_PUBKEY_LEN),
    ] {
        let mut hybrid_bytes = pk.as_bytes().to_vec();
        hybrid_bytes.extend(vec![0x77u8; pq_len]);
        let hybrid_pk = TaggedPublicKey::new(suite, hybrid_bytes).unwrap();
        let voter_key_id = hybrid_pk.key_id();

        let mut gadget = TaggedBftFinalityGadget::new(
            scope_888(),
            5,
            vec![TaggedFinalityValidator::new("ws", 100, hybrid_pk)],
        )
        .unwrap();

        // Attacker signs with the validator's classical Ed25519 key under suite 0x01
        // and submits it against the upgraded PQ validator's KeyId.
        let digest = gadget.signing_digest_for(CryptoSuiteId::Ed25519, [0xEE; 32], 100, voter_key_id);
        let classical_vote = TaggedFinalityVote {
            version: BFT_WIRE_VERSION_V2,
            block_hash: [0xEE; 32],
            block_height: 100,
            epoch: 5,
            validator_set_hash: gadget.validator_set_hash(),
            voter_key_id,
            signature: TaggedSignature::from_ed25519(&sk.sign(&digest)),
        };

        let err = gadget.submit_vote_verified(classical_vote).unwrap_err();
        assert_eq!(
            err,
            TaggedBftError::ClassicalOnlyDisabledByUpgrade {
                validator_id: "ws".into(),
                required: suite,
                got: CryptoSuiteId::Ed25519,
            },
            "Owner Condition #1: classical 0x01 vote must be rejected for {suite:?}"
        );
    }
}

#[test]
fn unsupported_wire_version_and_oversized_cert_fail_closed() {
    let (sk, pk) = keypair(401);
    let gadget = TaggedBftFinalityGadget::new(
        scope_888(),
        0,
        vec![TaggedFinalityValidator::new("v0", 100, TaggedPublicKey::from_ed25519(&pk))],
    )
    .unwrap();

    let mut bad_vote = sign_ed25519_vote(&gadget, &sk, &pk, 1, [0x01; 32]);
    bad_vote.version = 0x01;
    assert_eq!(bad_vote.to_wire(), Err(TaggedBftError::UnsupportedWireVersion(0x01)));

    // Oversized cert (> committee size) rejected before signature loop (DoS guard).
    let good_vote = sign_ed25519_vote(&gadget, &sk, &pk, 1, [0x01; 32]);
    let oversized = TaggedFinalityCertificate {
        version: BFT_WIRE_VERSION_V2,
        block_hash: [0x01; 32],
        block_height: 1,
        epoch: 0,
        validator_set_hash: gadget.validator_set_hash(),
        votes: vec![good_vote.clone(), good_vote],
        total_vote_weight: 100,
        total_validator_weight: 100,
    };
    assert!(matches!(
        gadget.validate_certificate(&oversized),
        Err(TaggedBftError::InvalidCertificate(_))
    ));
}

#[test]
fn stale_height_future_window_and_equivocation_evidence_hardening() {
    let (sk0, pk0) = keypair(501);
    let (sk1, pk1) = keypair(502);
    let (sk2, pk2) = keypair(503);
    let validators = vec![
        TaggedFinalityValidator::new("v0", 100, TaggedPublicKey::from_ed25519(&pk0)),
        TaggedFinalityValidator::new("v1", 100, TaggedPublicKey::from_ed25519(&pk1)),
        TaggedFinalityValidator::new("v2", 100, TaggedPublicKey::from_ed25519(&pk2)),
    ];
    let mut gadget = TaggedBftFinalityGadget::new(scope_888(), 0, validators)
        .unwrap()
        .with_max_future_vote_window(16);
    gadget.set_reference_height(100);

    // 1. Future-height anti-OOM window: vote at height 117 (> 100 + 16) is rejected
    //    BEFORE signature verification (even with a garbage signature!).
    let mut far_future = sign_ed25519_vote(&gadget, &sk0, &pk0, 117, [0x11; 32]);
    far_future.signature = TaggedSignature::new(CryptoSuiteId::Ed25519, vec![0xFF; 64]).unwrap();
    assert_eq!(
        gadget.submit_vote_verified(far_future),
        Err(TaggedBftError::HeightTooFarAhead {
            block_height: 117,
            max_allowed: 116,
        })
    );

    // 2. Finalize height 100 cleanly.
    let h = 100;
    let bh = [0xAA; 32];
    gadget.submit_vote_verified(sign_ed25519_vote(&gadget, &sk0, &pk0, h, bh)).unwrap();
    gadget.submit_vote_verified(sign_ed25519_vote(&gadget, &sk1, &pk1, h, bh)).unwrap();
    gadget.submit_vote_verified(sign_ed25519_vote(&gadget, &sk2, &pk2, h, bh)).unwrap();
    assert_eq!(gadget.finalized_height(), h);

    // 3. Cheap check first: a stale vote at height <= finalized_height with a
    //    GARBAGE signature MUST return AlreadyFinalized (not InvalidSignature),
    //    proving signature verification was short-circuited.
    let mut stale_garbage = sign_ed25519_vote(&gadget, &sk0, &pk0, h, bh);
    stale_garbage.signature = TaggedSignature::new(CryptoSuiteId::Ed25519, vec![0x00; 64]).unwrap();
    assert_eq!(
        gadget.submit_vote_verified(stale_garbage),
        Err(TaggedBftError::AlreadyFinalized(h))
    );

    // 4. Equivocation evidence capture:
    //    - A FORGED conflicting vote at height 101 returns InvalidSignature and
    //      records ZERO equivocation evidence.
    //    - A REAL double-signed vote at height 101 returns Equivocation AND
    //      captures a verifiable TaggedEquivocationEvidence pair!
    let v_first = sign_ed25519_vote(&gadget, &sk0, &pk0, 101, [0x01; 32]);
    gadget.submit_vote_verified(v_first.clone()).unwrap();

    let mut forged_conflict = sign_ed25519_vote(&gadget, &sk0, &pk0, 101, [0x02; 32]);
    forged_conflict.signature =
        TaggedSignature::new(CryptoSuiteId::Ed25519, vec![0xDE; 64]).unwrap();
    assert!(matches!(
        gadget.submit_vote_verified(forged_conflict),
        Err(TaggedBftError::InvalidSignature(_))
    ));
    assert!(
        gadget.equivocations().is_empty(),
        "forged conflicting vote must never synthesize equivocation evidence"
    );

    let real_conflict = sign_ed25519_vote(&gadget, &sk0, &pk0, 101, [0x02; 32]);
    assert!(matches!(
        gadget.submit_vote_verified(real_conflict.clone()),
        Err(TaggedBftError::Equivocation { block_height: 101, .. })
    ));
    let ev = gadget.take_equivocations();
    assert_eq!(ev.len(), 1);
    assert_eq!(ev[0].validator_id, "v0");
    assert_eq!(ev[0].block_height, 101);
    assert_eq!(ev[0].first_vote, v_first);
    assert_eq!(ev[0].second_vote, real_conflict);
    assert!(gadget.equivocations().is_empty());
}
