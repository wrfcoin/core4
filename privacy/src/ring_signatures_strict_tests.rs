//! Strict-verifier and hardened-signer tests (`confidential_transfer_v1`).
use super::*;

fn keypair() -> ([u8; 32], [u8; 32]) {
    let x = random_scalar();
    (x.to_bytes(), (&x * RISTRETTO_BASEPOINT_TABLE).compress().to_bytes())
}

fn decoys(n: usize) -> Vec<RingMember> {
    (0..n).map(|_| RingMember { public_key: keypair().1 }).collect()
}

/// `x + l` as a 256-bit little-endian integer: the same scalar mod `l`,
/// different bytes. `l` = 2^252 + 27742317777372353535851937790883648493.
fn add_group_order(x: &[u8]) -> Vec<u8> {
    const L: [u8; 32] = [
        0xed, 0xd3, 0xf5, 0x5c, 0x1a, 0x63, 0x12, 0x58, 0xd6, 0x9c, 0xf7, 0xa2, 0xde, 0xf9,
        0xde, 0x14, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0x10,
    ];
    let mut out = vec![0u8; 32];
    let mut carry = 0u16;
    for i in 0..32 {
        let v = u16::from(x[i]) + u16::from(L[i]) + carry;
        out[i] = (v & 0xff) as u8;
        carry = v >> 8;
    }
    assert_eq!(carry, 0, "x + l fits in 256 bits for any reduced x");
    out
}

fn is_ok_true(r: &PrivacyResult<bool>) -> bool {
    matches!(r, Ok(true))
}

/// Hand-built ring of ONE member (the signer). `sign` refuses this, so the
/// test builds the signature directly.
fn hand_built_ring_of_one(message: &[u8]) -> MLSAGSignature {
    let x = random_scalar();
    let p = (&x * RISTRETTO_BASEPOINT_TABLE).compress().to_bytes();
    let hp = hash_to_point(&p);
    let key_image = KeyImage { image: (x * hp).compress().to_bytes() };
    let alpha = random_scalar();
    let l = &alpha * RISTRETTO_BASEPOINT_TABLE;
    let r = alpha * hp;
    let c0 = challenge_hash(message, &l, &r, &key_image);
    let s0 = alpha - c0 * x;
    MLSAGSignature {
        key_image,
        c: c0.to_bytes().to_vec(),
        s: vec![s0.to_bytes().to_vec()],
        ring: vec![RingMember { public_key: p }],
    }
}

#[test]
fn strict_accepts_honest_signature() {
    let (sk, _) = keypair();
    let sig = MLSAGSignature::sign(b"m", &sk, &decoys(MIN_RING_SIZE - 1)).unwrap();
    assert!(is_ok_true(&sig.verify_strict(b"m")));
    let sig = MLSAGSignature::sign(b"m", &sk, &decoys(MAX_RING_SIZE_STRICT - 1)).unwrap();
    assert!(is_ok_true(&sig.verify_strict(b"m")), "ring of exactly MAX_RING_SIZE_STRICT");
}

#[test]
fn strict_rejects_noncanonical_challenge() {
    let (sk, _) = keypair();
    let mut sig = MLSAGSignature::sign(b"m", &sk, &decoys(MIN_RING_SIZE - 1)).unwrap();
    sig.c = add_group_order(&sig.c);
    assert!(is_ok_true(&sig.verify(b"m")), "legacy verifier is malleable (documents the defect)");
    assert!(!is_ok_true(&sig.verify_strict(b"m")), "strict must refuse c + l");
}

#[test]
fn strict_rejects_noncanonical_response() {
    let (sk, _) = keypair();
    let mut sig = MLSAGSignature::sign(b"m", &sk, &decoys(MIN_RING_SIZE - 1)).unwrap();
    sig.s[3] = add_group_order(&sig.s[3]);
    assert!(is_ok_true(&sig.verify(b"m")));
    assert!(!is_ok_true(&sig.verify_strict(b"m")), "strict must refuse s_i + l");
}

#[test]
fn strict_rejects_ring_below_minimum() {
    let sig = hand_built_ring_of_one(b"m");
    assert!(is_ok_true(&sig.verify(b"m")), "legacy verifier accepts a ring of one");
    assert!(!is_ok_true(&sig.verify_strict(b"m")));
}

#[test]
fn strict_rejects_ring_above_strict_maximum() {
    let (sk, _) = keypair();
    let sig = MLSAGSignature::sign(b"m", &sk, &decoys(MAX_RING_SIZE_STRICT)).unwrap();
    assert!(is_ok_true(&sig.verify(b"m")));
    assert!(!is_ok_true(&sig.verify_strict(b"m")), "ring of MAX_RING_SIZE_STRICT + 1");
}

#[test]
fn strict_rejects_duplicate_ring_members() {
    let (sk, _) = keypair();
    let one = RingMember { public_key: keypair().1 };
    let ring = vec![one; MIN_RING_SIZE - 1];
    let sig = MLSAGSignature::sign_unchecked(b"m", &sk, &ring).unwrap();
    assert!(is_ok_true(&sig.verify(b"m")), "legacy: anonymity set of 2 passes");
    assert!(!is_ok_true(&sig.verify_strict(b"m")));
}

#[test]
fn strict_rejects_identity_ring_member() {
    let (sk, _) = keypair();
    let mut ring = decoys(MIN_RING_SIZE - 2);
    ring.push(RingMember { public_key: [0u8; 32] });
    let sig = MLSAGSignature::sign_unchecked(b"m", &sk, &ring).unwrap();
    assert!(is_ok_true(&sig.verify(b"m")));
    assert!(!is_ok_true(&sig.verify_strict(b"m")));
}

#[test]
fn strict_rejects_identity_key_image() {
    let sig = MLSAGSignature::sign_unchecked(b"m", &[0u8; 32], &decoys(MIN_RING_SIZE - 1)).unwrap();
    assert_eq!(sig.key_image.image, [0u8; 32], "zero key gives the identity key image");
    assert!(is_ok_true(&sig.verify(b"m")), "legacy: anyone can produce this");
    assert!(!is_ok_true(&sig.verify_strict(b"m")));
}

#[test]
fn sign_rejects_zero_private_key() {
    assert!(MLSAGSignature::sign(b"m", &[0u8; 32], &decoys(MIN_RING_SIZE - 1)).is_err());
    // l itself reduces to zero too.
    let l: [u8; 32] = add_group_order(&[0u8; 32]).try_into().unwrap();
    assert!(MLSAGSignature::sign(b"m", &l, &decoys(MIN_RING_SIZE - 1)).is_err());
}

#[test]
fn sign_rejects_duplicate_identity_or_self_decoys() {
    let (sk, pk) = keypair();
    let one = RingMember { public_key: keypair().1 };
    assert!(MLSAGSignature::sign(b"m", &sk, &vec![one; MIN_RING_SIZE - 1]).is_err()); // secret-leak-ok: test-only random key
    let mut ring = decoys(MIN_RING_SIZE - 2);
    ring.push(RingMember { public_key: [0u8; 32] });
    assert!(MLSAGSignature::sign(b"m", &sk, &ring).is_err()); // secret-leak-ok: test-only random key
    let mut ring = decoys(MIN_RING_SIZE - 2);
    ring.push(RingMember { public_key: pk });
    assert!(MLSAGSignature::sign(b"m", &sk, &ring).is_err(), "decoy equal to the signer"); // secret-leak-ok: test-only random key
}
