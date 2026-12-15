//! `producer_equivocation_v1`: compact header commitment, self-proving
//! evidence, seat removal policy, replay window, signing watermark and relay
//! gate. `attester_equivocation_v1` is registration only. One process-wide
//! schedule (`producer_equivocation_v1` at H), serial lock.

use std::collections::BTreeSet;
use std::sync::{Mutex, MutexGuard, OnceLock};

use wrfcoin_shared_protocol::blockchain::block::Block;
use wrfcoin_shared_protocol::blockchain::state::{State, StateTransition};
use wrfcoin_shared_protocol::blockchain::transaction::{OracleAttestationPayload, Transaction, TransactionOutput};
use wrfcoin_shared_protocol::common::types::Address;
use wrfcoin_shared_protocol::consensus::block_producer_auth::{
    HeaderCommitment, MemoryProducerSigningGuard, ProducerSigningGuard, block_producer_preimage,
    block_producer_signing_digest, header_commitment_body, header_commitment_preimage, sign_block_producer,
};
use wrfcoin_shared_protocol::consensus::equivocation::{
    EVIDENCE_WINDOW_BLOCKS, EquivocationEvidence, SignedBlockHeader, equivocation_evidence_transaction,
    history_after_removal, roster_after_removal, verify_stateless,
};
use wrfcoin_shared_protocol::consensus::producer_authority::GovernanceProducers;
use wrfcoin_shared_protocol::consensus::producer_set::{ProducerMember, ProducerSetChange};
use wrfcoin_shared_protocol::consensus::validator_set::tagged_validators_from_producer_set;
use wrfcoin_shared_protocol::crypto::chain_binding::{
    ChainIdentity, ConsensusFeature, FeatureSchedule, install_feature_schedule, protocol_version_at,
};
use wrfcoin_shared_protocol::crypto::domain_signing::DomainSeparated;
use wrfcoin_shared_protocol::crypto::hash::{Hash, hash_bytes};
use wrfcoin_shared_protocol::crypto::protocol_support::KNOWN_FEATURES;
use wrfcoin_shared_protocol::crypto::signature::{PrivateKey, PublicKey};
use wrfcoin_shared_protocol::mempool::feature_gated_kind_inactive;

const H: u64 = 40;

fn install() -> MutexGuard<'static, ()> {
    static LOCK: OnceLock<Mutex<()>> = OnceLock::new();
    static ONCE: OnceLock<()> = OnceLock::new();
    ONCE.get_or_init(|| {
        install_feature_schedule(
            FeatureSchedule::from_entries(vec![("producer_equivocation_v1".into(), H), ("producer_set_change_v1".into(), H)]).unwrap(),
        );
        wrfcoin_shared_protocol::governance::schedule_extension::install_schedule_extension_authority_for_tests(
            "777", "testnet", &"ab".repeat(32), vec![hex::encode(pk(96))],
        );
    });
    LOCK.get_or_init(|| Mutex::new(())).lock().unwrap_or_else(|e| e.into_inner())
}

fn key(seed: u8) -> PrivateKey {
    PrivateKey::from_bytes(&[seed; 32]).unwrap()
}
fn pk(seed: u8) -> [u8; 32] {
    PublicKey::from_private_key(&key(seed)).as_bytes().try_into().unwrap()
}
fn member(seed: u8, id: &str) -> ProducerMember {
    ProducerMember { producer_id: id.into(), payout_address: Address([seed; 20]).to_string(), public_key: pk(seed) }
}

/// A block at `height` with `txs` transactions and `meta_bytes` of metadata,
/// signed by producer `seed`; `variant` changes its content.
fn signed_block_sized(seed: u8, height: u64, variant: &str, txs: usize, meta_bytes: usize) -> Block {
    let txs: Vec<Transaction> = (0..txs.max(1))
        .map(|i| {
            let mut t = Transaction::new(vec![], vec![TransactionOutput {
                amount: 1,
                address: format!("0x{:040x}", i),
                script: String::new(),
                nft_data: None,
            }]);
            t.data = Some(format!("tx-{i}"));
            // `Transaction::new` stamps the wall clock; fix it so the same
            // inputs always build the same block.
            t.timestamp = chrono::DateTime::<chrono::Utc>::from_timestamp(1_765_000_000, 0).unwrap();
            t
        })
        .collect();
    let mut b = Block::new(1, Hash::default(), txs, 1, height);
    b.metadata.insert("note".into(), variant.into());
    if meta_bytes > 0 {
        b.metadata.insert("bulk".into(), "x".repeat(meta_bytes));
    }
    b.timestamp = chrono::DateTime::<chrono::Utc>::from_timestamp(1_765_000_000 + height as i64 * 77, 0).unwrap();
    b.producer_pubkey = pk(seed);
    b.producer_sig = sign_block_producer(&b, &key(seed), ChainIdentity::active(), protocol_version_at(height))
        .producer_sig
        .to_vec();
    b
}
fn signed_block(seed: u8, height: u64, variant: &str) -> Block {
    signed_block_sized(seed, height, variant, 1, 0)
}
fn evidence(seed: u8, height: u64) -> EquivocationEvidence {
    EquivocationEvidence::Producer {
        a: SignedBlockHeader::from_block(&signed_block(seed, height, "one")),
        b: SignedBlockHeader::from_block(&signed_block(seed, height, "two")),
    }
}

fn house3() -> Vec<ProducerMember> {
    vec![member(1, "house-a"), member(2, "house-b"), member(3, "house-c")]
}
fn house_ids() -> BTreeSet<String> {
    ["house-a", "house-b", "house-c"].into_iter().map(String::from).collect()
}
/// Genesis {a, b, c}; from height 5 also an outsider `o` (seed 7).
fn state_with_outsider() -> State {
    let mut s = State::new();
    s.producer_set_history.push(GovernanceProducers::genesis_change(house3()));
    let mut four = house3();
    four.push(member(7, "outsider"));
    s.producer_set_history.push(ProducerSetChange::new(1, 5, four));
    s
}
fn ids(c: &ProducerSetChange) -> Vec<&str> {
    let mut v: Vec<&str> = c.members.iter().map(|m| m.producer_id.as_str()).collect();
    v.sort();
    v
}
fn apply(state: &mut State, e: EquivocationEvidence, height: u64) -> Result<(), String> {
    state
        .apply_transition(StateTransition::ApplyEquivocationEvidence { evidence: e, block_height: height })
        .map_err(|e| e.to_string())
}

#[test]
fn producer_feature_has_behaviour_and_attester_feature_is_registration_only() {
    let p = ConsensusFeature::ProducerEquivocationV1;
    assert_eq!((ConsensusFeature::ALL[53], p.name()), (p, "producer_equivocation_v1"));
    assert_eq!(bincode::serialize(&p).unwrap(), 53u32.to_le_bytes());
    assert!(p.has_behaviour());
    assert!(p.schedulable(None), "the owner signs it");
    let a = ConsensusFeature::AttesterEquivocationV1;
    assert_eq!((ConsensusFeature::ALL[54], a.name()), (a, "attester_equivocation_v1"));
    assert_eq!(bincode::serialize(&a).unwrap(), 54u32.to_le_bytes());
    assert!(!a.has_behaviour());
    assert!(!a.schedulable(None));
    assert_eq!(KNOWN_FEATURES.get(54), Some(&"attester_equivocation_v1"));
    assert_eq!(ConsensusFeature::ALL.len(), 55);
}

#[test]
fn producers_sign_the_header_commitment_from_activation_only() {
    let _g = install();
    let id = ChainIdentity::active();
    for height in [H - 1, H] {
        let b = signed_block(7, height, "one");
        let v = protocol_version_at(height);
        let digest = block_producer_signing_digest(&b, &pk(7), id, v);
        let legacy = *hash_bytes(&block_producer_preimage(&b, &pk(7), id, v)).as_bytes();
        let commitment = *hash_bytes(&header_commitment_preimage(
            &header_commitment_body(&HeaderCommitment::of(&b, &pk(7))),
            id,
            v,
        ))
        .as_bytes();
        if height < H {
            assert_eq!(digest, legacy, "below activation the full body is signed, as before");
        } else {
            assert_eq!(digest, commitment, "from activation the commitment is signed");
            assert!(SignedBlockHeader::from_block(&b).verifies(id, v));
        }
        // The two bodies can never be equal: byte 4 is the parent-hash length
        // (0x20) in the full body and 0 in the commitment body.
        assert_eq!(<Block as DomainSeparated>::canonical_body(&b)[4], 0x20);
        assert_eq!(header_commitment_body(&HeaderCommitment::of(&b, &pk(7)))[4], 0);
    }
}

#[test]
fn evidence_for_the_largest_block_fits_the_ordinary_transaction_path() {
    let _g = install();
    // 20,000 transactions and ~900 KiB of metadata in each header's block.
    let a = signed_block_sized(7, H, "one", 20_000, 900 * 1024);
    let b = signed_block_sized(7, H, "two", 20_000, 900 * 1024);
    let e = EquivocationEvidence::Producer { a: SignedBlockHeader::from_block(&a), b: SignedBlockHeader::from_block(&b) };
    verify_stateless(&e, H).expect("valid evidence");
    let tx = equivocation_evidence_transaction(&e);
    let bytes = serde_json::to_vec(&tx).unwrap().len();
    assert!(bytes < 4_000, "evidence transaction is {bytes} bytes");
    assert!(tx.size() < 100_000, "under the default mempool transaction limit");
}

#[test]
fn malformed_or_out_of_window_evidence_is_refused() {
    let _g = install();
    let one = SignedBlockHeader::from_block(&signed_block(7, H, "one"));
    let mut forged = SignedBlockHeader::from_block(&signed_block(7, H, "two"));
    forged.header.nonce += 1;
    for (what, e, at) in [
        ("inactive carrying height", evidence(7, H), H - 1),
        ("the same header twice", EquivocationEvidence::Producer { a: one.clone(), b: one.clone() }, H),
        (
            "two heights",
            EquivocationEvidence::Producer { a: one.clone(), b: SignedBlockHeader::from_block(&signed_block(7, H + 1, "two")) },
            H + 1,
        ),
        (
            "two keys",
            EquivocationEvidence::Producer { a: one.clone(), b: SignedBlockHeader::from_block(&signed_block(2, H, "two")) },
            H,
        ),
        ("a forged signature", EquivocationEvidence::Producer { a: one.clone(), b: forged }, H),
        ("an offence above the carrying height", evidence(7, H + 1), H),
        ("an offence older than the window", evidence(7, H), H + EVIDENCE_WINDOW_BLOCKS + 1),
    ] {
        assert!(verify_stateless(&e, at).is_err(), "{what}");
    }
    assert!(verify_stateless(&evidence(7, H), H + EVIDENCE_WINDOW_BLOCKS).is_ok(), "last height of the window");
    // Headers below activation were not signed as commitments: never evidence.
    let pre = EquivocationEvidence::Producer {
        a: SignedBlockHeader::from_block(&signed_block(7, H - 1, "one")),
        b: SignedBlockHeader::from_block(&signed_block(7, H - 1, "two")),
    };
    assert!(verify_stateless(&pre, H).is_err());
}

#[test]
fn removal_takes_effect_next_block_and_keeps_outsiders_under_a_third() {
    let _g = install();
    // An outsider equivocates: removed from H + 1.
    let mut s = state_with_outsider();
    let root = s.producer_set_history.clone();
    apply(&mut s, evidence(7, H), H).expect("outsider evidence applies");
    let last = s.producer_set_history.last().unwrap();
    assert_eq!((last.epoch, last.effective_height), (2, H + 1));
    assert_eq!(ids(last), vec!["house-a", "house-b", "house-c"]);
    assert_eq!(&s.producer_set_history[..2], &root[..], "history up to H is untouched");
    // The same evidence again finds nothing to remove.
    assert!(apply(&mut s, evidence(7, H), H + 1).unwrap_err().contains("SP_EQUIVOCATION_NOTHING_TO_DO"));

    // A house producer equivocates with an outsider seated: {a, c, o} would
    // leave the outsider at one third, so the outsider goes too.
    let mut s = state_with_outsider();
    apply(&mut s, evidence(2, H), H).expect("house evidence applies");
    assert_eq!(ids(s.producer_set_history.last().unwrap()), vec!["house-a", "house-c"]);

    // BFT committee at each effective height follows the roster.
    let at = |s: &State, h: u64| {
        let set = s.producer_set_history.iter().rev().find(|c| c.effective_height <= h).unwrap();
        tagged_validators_from_producer_set(set).unwrap().into_iter().map(|(id, _, _)| id).collect::<Vec<_>>()
    };
    assert_eq!(at(&s, H), vec!["house-a", "house-b", "house-c", "outsider"]);
    assert_eq!(at(&s, H + 1), vec!["house-a", "house-c"]);
}

#[test]
fn queued_changes_are_cancelled_and_one_due_next_block_is_the_base() {
    let _g = install();
    // A change queued far ahead that keeps the offender: cancelled.
    let mut s = state_with_outsider();
    s.producer_set_history.push(ProducerSetChange::new(5, H + 600, house3()));
    apply(&mut s, evidence(2, H), H).unwrap();
    assert!(s.producer_set_history.iter().all(|c| c.effective_height <= H + 1), "queued change cancelled");
    assert_eq!(s.producer_set_history.last().unwrap().epoch, 6, "epoch above every epoch used");

    // A change due exactly at H + 1 (owner adds nobody, drops the outsider):
    // the removal starts from it.
    let mut s = state_with_outsider();
    s.producer_set_history.push(ProducerSetChange::new(5, H + 1, house3()));
    apply(&mut s, evidence(1, H), H).unwrap();
    let last = s.producer_set_history.last().unwrap();
    assert_eq!((last.epoch, last.effective_height), (6, H + 1));
    assert_eq!(ids(last), vec!["house-b", "house-c"]);
}

#[test]
fn two_offenders_in_one_block_are_both_removed() {
    let _g = install();
    let mut s = state_with_outsider();
    apply(&mut s, evidence(7, H), H).unwrap();
    apply(&mut s, evidence(1, H), H).unwrap();
    let last = s.producer_set_history.last().unwrap();
    assert_eq!(last.effective_height, H + 1);
    assert_eq!(ids(last), vec!["house-b", "house-c"]);
    assert_eq!(s.producer_set_history.iter().filter(|c| c.effective_height == H + 1).count(), 1);
}

#[test]
fn the_final_producer_is_never_removed() {
    let _g = install();
    let house = house_ids();
    let solo = vec![member(1, "house-a")];
    assert_eq!(roster_after_removal(&solo, "house-a", &house), solo);
    // {a, o}: removing a would leave only an outsider; nothing is left after
    // the outsider rule, so the roster stays.
    let pair = vec![member(1, "house-a"), member(7, "outsider")];
    assert_eq!(roster_after_removal(&pair, "house-a", &house), pair);
    let history = vec![GovernanceProducers::genesis_change(solo.clone())];
    assert_eq!(history_after_removal(&history, "house-a", H, H, &house, &Default::default()), None);
    let mut s = State::new();
    s.producer_set_history = history;
    assert!(apply(&mut s, evidence(1, H), H).unwrap_err().contains("SP_EQUIVOCATION_NOTHING_TO_DO"));
}

#[test]
fn non_members_and_attester_evidence_are_refused() {
    let _g = install();
    let mut s = state_with_outsider();
    assert!(apply(&mut s, evidence(9, H), H).unwrap_err().contains("SP_EQUIVOCATION_NOT_A_PRODUCER"));
    let vote = |approved| OracleAttestationPayload {
        commit_id: "c".into(),
        oracle_id: "o".into(),
        approved,
        signature: None,
        confidence: None,
        timestamp: 0,
        nonce: None,
    };
    let attester = EquivocationEvidence::Attester { a: vote(true), b: vote(false) };
    for at in [H - 1, H, u64::MAX] {
        assert!(verify_stateless(&attester, at).is_err());
    }
    assert!(apply(&mut s, attester, H).unwrap_err().contains("SP_EQUIVOCATION_ATTESTER_PENDING"));
}

#[test]
fn relay_gate_for_evidence_opens_at_the_first_eligible_height() {
    let _g = install();
    let tx = equivocation_evidence_transaction(&evidence(7, H));
    assert!(feature_gated_kind_inactive(&tx, H - 1));
    assert!(!feature_gated_kind_inactive(&tx, H));
    let vote = OracleAttestationPayload {
        commit_id: "c".into(),
        oracle_id: "o".into(),
        approved: true,
        signature: None,
        confidence: None,
        timestamp: 0,
        nonce: None,
    };
    let attester = equivocation_evidence_transaction(&EquivocationEvidence::Attester { a: vote.clone(), b: vote });
    assert!(feature_gated_kind_inactive(&attester, H + 1), "attester evidence never travels in this release");
}

#[test]
fn signing_watermark_refuses_a_second_block_or_a_lower_height() {
    let g = MemoryProducerSigningGuard::default();
    g.reserve(10, [1; 32]).unwrap();
    g.reserve(10, [1; 32]).expect("the identical digest again is fine");
    assert!(g.reserve(10, [2; 32]).is_err(), "a different block at the same height");
    assert!(g.reserve(9, [3; 32]).is_err(), "a lower height");
    g.reserve(11, [4; 32]).unwrap();
}

#[test]
fn the_producer_never_signs_two_blocks_at_one_height_and_needs_a_watermark_when_active() {
    use std::sync::Arc;
    use wrfcoin_shared_protocol::consensus::proof_of_publishing::ProofOfPublishing;
    use wrfcoin_shared_protocol::crypto::signer::EnvKeySigner;
    let _g = install();
    let unsigned = |height: u64, variant: &str| {
        let mut b = signed_block(7, height, variant);
        b.producer_sig.clear();
        b
    };
    let mut pop = ProofOfPublishing::new(1, 60, 0, 10);
    pop.set_producer_signer(Arc::new(EnvKeySigner::from_private_key(key(7), "TEST_PRODUCER_KEY")));

    // Inactive: no watermark needed, behaviour as before.
    let mut pre = unsigned(H - 1, "one");
    pop.attach_producer_signature(&mut pre).expect("inactive signs without a watermark");
    assert!(!pre.producer_sig.is_empty());

    // Active without a watermark: refuses to sign.
    let mut b = unsigned(H, "one");
    let err = pop.attach_producer_signature(&mut b).unwrap_err().to_string();
    assert!(err.contains("SP_CONS_PRODUCER_WATERMARK"), "{err}");
    assert!(b.producer_sig.is_empty());

    // With one: signs once, re-signs the identical block, refuses a sibling.
    pop.set_producer_signing_guard(Arc::new(MemoryProducerSigningGuard::default()));
    pop.attach_producer_signature(&mut b).unwrap();
    assert!(SignedBlockHeader::from_block(&b).verifies(ChainIdentity::active(), protocol_version_at(H)));
    let mut again = unsigned(H, "one");
    pop.attach_producer_signature(&mut again).expect("the identical block again");
    let mut sibling = unsigned(H, "two");
    assert!(pop.attach_producer_signature(&mut sibling).is_err());
    assert!(sibling.producer_sig.is_empty(), "no evidence can be made from this node");
}

/// An offence acts once: after the removal, the owner re-seats the offender
/// with an ordinary change (512-block run-up); the same evidence, inside its
/// window and in either header order, cannot cancel that change.
#[test]
fn a_consumed_offence_cannot_cancel_a_later_authorized_roster() {
    let _g = install();
    let mut s = state_with_outsider();
    apply(&mut s, evidence(1, H), H).expect("first removal");
    assert_eq!(ids(s.producer_set_history.last().unwrap()), vec!["house-b", "house-c"]);
    // At H + 1 the owner authorizes house-a's return (minimum run-up).
    let reseat = ProducerSetChange::new(3, H + 1 + 512, house3());
    s.producer_set_history.push(reseat.clone());
    let before = s.producer_set_history.clone();
    let EquivocationEvidence::Producer { a, b } = evidence(1, H) else { unreachable!() };
    for (e, what) in [
        (EquivocationEvidence::Producer { a: a.clone(), b: b.clone() }, "same order"),
        (EquivocationEvidence::Producer { a: b, b: a }, "reverse order"),
    ] {
        let err = apply(&mut s, e, H + 2).unwrap_err();
        assert!(err.contains("SP_EQUIVOCATION_NOTHING_TO_DO"), "{what}: {err}");
        assert_eq!(s.producer_set_history, before, "{what}: history untouched");
    }
    assert_eq!(s.producer_set_history.last(), Some(&reseat));
}

/// A queued change authorized before the offence that seats the offender is
/// still cancelled, even when the offender is out of the next roster (the
/// owner had already scheduled it out and back in).
#[test]
fn a_pre_offence_queued_reseat_is_cancelled_once() {
    let _g = install();
    let mut s = State::new();
    s.producer_set_history.push(GovernanceProducers::genesis_change(house3()));
    let two = vec![member(2, "house-b"), member(3, "house-c")];
    s.producer_set_history.push(ProducerSetChange::new(1, H + 2, two.clone()));
    s.producer_set_history.push(ProducerSetChange::new(2, H + 100, house3()));
    // Offence at H (house-a seated); evidence carried at H + 5, when house-a
    // is out of the next roster but queued to return at H + 100.
    apply(&mut s, evidence(1, H), H + 5).expect("pre-offence re-seat is cancelled");
    let last = s.producer_set_history.last().unwrap();
    assert_eq!((last.epoch, last.effective_height), (3, H + 6));
    assert_eq!(ids(last), vec!["house-b", "house-c"]);
    assert!(s.producer_set_history.iter().all(|c| c.effective_height <= H + 6));
    // Consumed: carried again, it is refused.
    assert!(apply(&mut s, evidence(1, H), H + 7).unwrap_err().contains("SP_EQUIVOCATION_NOTHING_TO_DO"));
}

fn seated() -> State {
    let mut state = State::new();
    state.seed_genesis_producer_set(house3()).unwrap();
    state.recalculate_state_root();
    state
}

fn authorize(state: &mut State, at: u64, epoch: u64, effective: u64, members: Vec<ProducerMember>) -> ProducerSetChange {
    use wrfcoin_shared_protocol::consensus::{
        producer_set::ProducerSetChangeEnvelope,
        producer_set_tx::{ProducerSetChangePayload, PRODUCER_SET_SIGNING_VERSION},
    };
    let change = ProducerSetChange::new(epoch, effective, members);
    let envelope = ProducerSetChangeEnvelope::sign(
        change.clone(), &key(96), &ChainIdentity::new("777", "testnet"), PRODUCER_SET_SIGNING_VERSION,
    );
    state.apply_transition(StateTransition::ApplyProducerSetChangeTx {
        payload: ProducerSetChangePayload { envelope }, block_height: at, block_timestamp: 1_800_000_000,
    }).unwrap();
    change
}

fn assert_spent(s: &mut State, at: u64) {
    let before = s.state_root_material();
    let EquivocationEvidence::Producer { a, b } = evidence(1, 1000) else { unreachable!() };
    let third = SignedBlockHeader::from_block(&signed_block(1, 1000, "third"));
    for proof in [
        EquivocationEvidence::Producer { a: b.clone(), b: a.clone() },
        EquivocationEvidence::Producer { a: a.clone(), b },
        EquivocationEvidence::Producer { a, b: third },
    ] {
        assert!(apply(s, proof, at).unwrap_err().contains("SP_EQUIVOCATION_NOTHING_TO_DO"));
        assert_eq!(s.state_root_material(), before);
    }
}

fn queued_return(out_at: u64, back_at: u64, effective: u64) {
    let mut s = seated();
    authorize(&mut s, out_at, 1, 1002, house3()[1..].to_vec());
    authorize(&mut s, back_at, 2, effective, house3());
    let mut s: State = bincode::deserialize(&bincode::serialize(&s).unwrap()).unwrap();
    apply(&mut s, evidence(1, 1000), 1005).unwrap();
    let last = s.producer_set_history.last().unwrap();
    assert_eq!((last.epoch, last.effective_height), (3, 1006));
    assert_eq!(ids(last), vec!["house-b", "house-c"]);
    assert!(s.producer_discipline.consumed.contains(&(1000, pk(1))));
    assert!(s.producer_discipline.authorized_at.is_empty());
    // The same visible history without the spent offence must commit differently.
    let mut unspent = seated();
    unspent.producer_set_history = s.producer_set_history.clone();
    unspent.recalculate_state_root();
    assert_ne!(s.state_root, unspent.state_root);
    assert_spent(&mut s, 1006);
}

#[test]
fn long_lead_return_authorized_before_offence_is_cancelled() {
    let _guard = install();
    queued_return(400, 401, 1600);
}

#[test]
fn minimum_lead_return_authorized_before_offence_is_cancelled() {
    let _guard = install();
    queued_return(490, 495, 1007);
}

#[test]
fn consumed_offence_survives_restart_and_later_signed_return() {
    let _guard = install();
    let mut s = seated();
    apply(&mut s, evidence(1, 1000), 1000).unwrap();
    let mut unspent = seated();
    unspent.producer_set_history = s.producer_set_history.clone();
    unspent.recalculate_state_root();
    assert_ne!(s.state_root, unspent.state_root);
    let back = authorize(&mut s, 1001, 2, 1513, house3());
    let mut s: State = bincode::deserialize(&bincode::serialize(&s).unwrap()).unwrap();
    assert_spent(&mut s, 1002);
    let entries = wrfcoin_shared_protocol::blockchain::state_snapshot::export_state_entries(&s).unwrap();
    use wrfcoin_shared_protocol::blockchain::state_snapshot::import_state_entries_at_height;
    assert!(import_state_entries_at_height(&State::new(), &entries, H - 1).is_err());
    let mut s = import_state_entries_at_height(&State::new(), &entries, 1002).unwrap();
    assert_spent(&mut s, 1000 + EVIDENCE_WINDOW_BLOCKS);
    s.apply_block_finalization(1000 + EVIDENCE_WINDOW_BLOCKS);
    assert_eq!(s.producer_discipline.consumed.len(), 1);
    s.apply_block_finalization(1001 + EVIDENCE_WINDOW_BLOCKS);
    assert!(s.producer_discipline.consumed.is_empty());
    assert_eq!(s.producer_discipline.authorized_at.get(&2), Some(&1001));
    s.apply_block_finalization(1513);
    assert!(s.producer_discipline.is_empty());
    assert_eq!(s.producer_set_history.last(), Some(&back));
    apply(&mut s, evidence(1, 1514), 1514).expect("new offence after return");
}

#[test]
fn same_block_signed_return_after_removal_survives_reversed_evidence() {
    let _guard = install();
    let mut s = seated();
    apply(&mut s, evidence(1, 1000), 1000).unwrap();
    let back = authorize(&mut s, 1000, 2, 1512, house3());
    assert_spent(&mut s, 1000);
    assert_spent(&mut s, 1001);
    assert_eq!(s.producer_set_history.last(), Some(&back));
}

#[test]
fn first_late_proof_keeps_later_authorization_and_removes_now_when_epoch_free() {
    let _guard = install();
    let mut s = seated();
    let protected = authorize(&mut s, 1001, 4, 1600, house3());
    apply(&mut s, evidence(1, 1000), 1005).unwrap();
    assert_eq!(s.producer_set_history.last(), Some(&protected));
    assert_eq!(s.producer_set_history[1].effective_height, 1006);
    assert_eq!(ids(&s.producer_set_history[1]), vec!["house-b", "house-c"]);
    assert_spent(&mut s, 1006);
}

#[test]
fn protected_next_epoch_defers_removal_until_after_all_signed_changes() {
    let _guard = install();
    let mut s = seated();
    let first = authorize(&mut s, 1001, 1, 1513, house3());
    let second = authorize(&mut s, 1002, 2, 1700, house3()[..2].to_vec());
    apply(&mut s, evidence(1, 1000), 1005).unwrap();
    assert_eq!(s.producer_set_history.len(), 4);
    assert_eq!(&s.producer_set_history[1..3], &[first, second]);
    let removal = s.producer_set_history.last().unwrap();
    assert_eq!((removal.epoch, removal.effective_height), (3, 1701));
    assert_eq!(ids(removal), vec!["house-b"]);
    assert_spent(&mut s, 1006);
}

#[test]
fn identical_signed_rows_on_opposite_sides_of_offence_have_distinct_roots() {
    let _guard = install();
    let mut early = seated();
    let mut late = seated();
    for s in [&mut early, &mut late] {
        authorize(s, 400, 1, 1002, house3()[1..].to_vec());
    }
    authorize(&mut early, 401, 2, 1600, house3());
    authorize(&mut late, 1001, 2, 1600, house3());
    assert_eq!(early.producer_set_history, late.producer_set_history);
    assert_ne!(early.state_root, late.state_root);
    apply(&mut early, evidence(1, 1000), 1005).unwrap();
    let before = late.state_root;
    assert!(apply(&mut late, evidence(1, 1000), 1005).unwrap_err()
        .contains("SP_EQUIVOCATION_NOTHING_TO_DO"));
    assert_eq!(late.state_root, before);
    assert_eq!(late.producer_set_history.last().unwrap().effective_height, 1600);
}

#[test]
fn pre_authorized_next_epoch_is_cancelled_without_renumbering_owner_rows() {
    let _guard = install();
    let mut s = seated();
    authorize(&mut s, 401, 1, 1600, house3());
    let later = authorize(&mut s, 1001, 2, 1700, house3());
    apply(&mut s, evidence(1, 1000), 1005).unwrap();
    assert_eq!(s.producer_set_history.len(), 3);
    assert_eq!(s.producer_set_history[1].effective_height, 1006);
    assert_eq!(s.producer_set_history[2], later);
    assert_eq!(s.producer_discipline.authorized_at.len(), 1);
    assert_eq!(s.producer_discipline.authorized_at.get(&2), Some(&1001));
}

#[test]
fn deferred_removals_compose_without_reinstating_the_first_offender() {
    let _guard = install();
    let mut s = seated();
    let signed = authorize(&mut s, 1001, 1, 1513, house3());
    apply(&mut s, evidence(1, 1000), 1005).unwrap();
    apply(&mut s, evidence(2, 1000), 1005).unwrap();
    assert_eq!(s.producer_set_history[1], signed);
    assert_eq!(ids(s.producer_set_history.last().unwrap()), vec!["house-c"]);
}

#[test]
fn newer_offence_cancels_owner_row_but_not_the_pending_removal() {
    let _guard = install();
    let mut s = seated();
    authorize(&mut s, 1001, 1, 1513, house3());
    apply(&mut s, evidence(1, 1000), 1005).unwrap();
    assert_eq!(s.producer_set_history.last().unwrap().effective_height, 1514);
    assert_eq!(s.producer_discipline.pending_removals[&2], ["house-a"]);
    let mut expired = s.clone();
    expired.apply_block_finalization(1257);
    assert!(expired.producer_discipline.consumed.is_empty());
    // Pending removal is independent of the shorter evidence window.
    expired.apply_block_finalization(1513);
    assert_eq!(expired.producer_discipline.pending_removals[&2], ["house-a"]);
    let mut stripped = expired.clone();
    stripped.producer_discipline.pending_removals.clear();
    assert_ne!(stripped.state_root_material(), expired.state_root_material());
    expired.apply_block_finalization(1514);
    assert!(expired.producer_discipline.is_empty());
    let mut s: State = bincode::deserialize(&bincode::serialize(&s).unwrap()).unwrap();
    apply(&mut s, evidence(2, 1002), 1006).unwrap();
    let last = s.producer_set_history.last().unwrap();
    assert_eq!((last.epoch, last.effective_height), (3, 1007));
    assert!(s.producer_discipline.pending_removals.is_empty());
    assert_eq!(ids(last), vec!["house-c"]);
    assert_spent(&mut s, 1007);
}

#[test]
fn cancelling_two_deferred_removals_applies_all_three_offences() {
    let _guard = install();
    let mut s = State::new();
    let mut four = house3();
    four.push(member(4, "house-d"));
    s.seed_genesis_producer_set(four.clone()).unwrap();
    authorize(&mut s, 1003, 1, 1515, four);
    apply(&mut s, evidence(1, 1000), 1005).unwrap();
    apply(&mut s, evidence(2, 1001), 1006).unwrap();
    assert_eq!(ids(s.producer_set_history.last().unwrap()), vec!["house-c", "house-d"]);
    let entries = wrfcoin_shared_protocol::blockchain::state_snapshot::export_state_entries(&s).unwrap();
    let mut s = wrfcoin_shared_protocol::blockchain::state_snapshot::import_state_entries_at_height(
        &State::new(), &entries, 1006,
    ).unwrap();
    apply(&mut s, evidence(3, 1004), 1007).unwrap();
    let last = s.producer_set_history.last().unwrap();
    assert_eq!((last.epoch, last.effective_height), (4, 1008));
    assert_eq!(ids(last), vec!["house-d"]);
    assert_eq!(s.producer_discipline.consumed.len(), 3);
}

#[test]
fn tracked_legacy_change_obeys_the_owner_lead() {
    let _guard = install();
    let mut s = seated();
    let change = |effective| StateTransition::ApplyProducerSetChange {
        block_height: 500, change: ProducerSetChange::new(1, effective, house3()),
    };
    let before = s.state_root;
    assert!(s.apply_transition(change(1011)).is_err());
    assert_eq!(s.state_root, before);
    assert!(s.producer_discipline.is_empty());
    s.apply_transition(change(1012)).unwrap();
    assert_eq!(s.producer_discipline.authorized_at.get(&1), Some(&500));
}
