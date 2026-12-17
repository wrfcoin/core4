//! Official NIST FIPS 204 ACVP test vectors for ML-DSA-65 and ML-DSA-87.
//!
//! Fixture source: `usnistgov/ACVP-Server` (`gen-val/json-files/ML-DSA-{keyGen,sigGen,sigVer}-FIPS204`).
//! Covers keyGen (3 ML-DSA-65 + 3 ML-DSA-87), sigGen external+pure deterministic
//! & hedged (4 ML-DSA-65 + 4 ML-DSA-87), and ALL 30 external+pure sigVer vectors
//! (3 positive + 12 negative malformed/norm/hint vectors per parameter set).
//!
//! Verified against `wrfcoin_privacy::ml_dsa` (pinned `libcrux-ml-dsa =0.0.12`
//! portable-only backend) so x86_64 and aarch64 consensus legs prove identical
//! accept/reject behavior byte-for-byte.

use sha3::{Digest, Sha3_256};
use wrfcoin_privacy::ml_dsa::{
    MlDsa65KeyPair, MlDsa65PublicKey, MlDsa65SecretKey, MlDsa65Signature, MlDsa87KeyPair,
    MlDsa87PublicKey, MlDsa87SecretKey, MlDsa87Signature,
};

const FIXTURE: &[u8] = include_bytes!("fixtures/nist_acvp_fips204_vectors.bin");

const EXPECTED_FIXTURE_SHA3_256: [u8; 32] = [
    0xf9, 0xd1, 0x15, 0x77, 0x06, 0xea, 0x98, 0x68, 0xbc, 0x86, 0xff, 0x3c, 0x27, 0x44, 0x7a, 0x11,
    0xd0, 0x74, 0xa9, 0xb6, 0x88, 0x4c, 0x2f, 0xd8, 0x72, 0x35, 0x39, 0xec, 0x78, 0x62, 0x65, 0x3d,
];

struct Reader<'a> {
    data: &'a [u8],
    pos: usize,
}

impl<'a> Reader<'a> {
    fn new(data: &'a [u8]) -> Self {
        Self { data, pos: 0 }
    }

    fn take(&mut self, n: usize) -> &'a [u8] {
        let end = self.pos + n;
        assert!(end <= self.data.len(), "unexpected EOF in ACVP fixture");
        let slice = &self.data[self.pos..end];
        self.pos = end;
        slice
    }

    fn u8(&mut self) -> u8 {
        self.take(1)[0]
    }

    fn u32(&mut self) -> u32 {
        u32::from_le_bytes(self.take(4).try_into().unwrap())
    }

    fn bytes(&mut self) -> &'a [u8] {
        let len = self.u32() as usize;
        self.take(len)
    }

    fn assert_eof(&self) {
        assert_eq!(self.pos, self.data.len(), "trailing bytes in ACVP fixture");
    }
}

#[test]
fn nist_fips204_acvp_fixture_integrity_and_full_vectors() {
    // Pin fixture digest so tampered vectors fail immediately.
    let actual_digest = Sha3_256::digest(FIXTURE);
    assert_eq!(actual_digest.as_slice(), &EXPECTED_FIXTURE_SHA3_256);

    let mut r = Reader::new(FIXTURE);
    assert_eq!(r.take(8), b"WRFACVP1");

    // 1. KeyGen vectors (ML-DSA-65 and ML-DSA-87)
    let kg_count = r.u32();
    assert_eq!(kg_count, 6);
    let (mut kg65, mut kg87) = (0usize, 0usize);
    for _ in 0..kg_count {
        let ps = r.u8();
        let tc_id = r.u32();
        let seed: [u8; 32] = r.bytes().try_into().unwrap();
        let exp_pk = r.bytes();
        let exp_sk = r.bytes();
        match ps {
            65 => {
                let kp = MlDsa65KeyPair::from_seed(seed);
                assert_eq!(kp.public_key.as_bytes().as_slice(), exp_pk, "kg65 pk tcId={tc_id}");
                assert_eq!(kp.secret_key.as_bytes().as_slice(), exp_sk, "kg65 sk tcId={tc_id}");
                kg65 += 1;
            },
            87 => {
                let kp = MlDsa87KeyPair::from_seed(seed);
                assert_eq!(kp.public_key.as_bytes().as_slice(), exp_pk, "kg87 pk tcId={tc_id}");
                assert_eq!(kp.secret_key.as_bytes().as_slice(), exp_sk, "kg87 sk tcId={tc_id}");
                kg87 += 1;
            },
            other => panic!("unexpected parameterSet code {other}"),
        }
    }
    assert_eq!((kg65, kg87), (3, 3));

    // 2. SigGen vectors (external + pure, deterministic + hedged)
    let sg_count = r.u32();
    assert_eq!(sg_count, 8);
    let (mut sg65, mut sg87) = (0usize, 0usize);
    for _ in 0..sg_count {
        let ps = r.u8();
        let tc_id = r.u32();
        let msg = r.bytes();
        let ctx = r.bytes();
        let rnd: [u8; 32] = r.bytes().try_into().unwrap();
        let sk_bytes = r.bytes();
        let exp_sig = r.bytes();
        match ps {
            65 => {
                let sk = MlDsa65SecretKey::from_bytes(sk_bytes).unwrap();
                let sig = sk.sign_with_context_and_rnd(msg, ctx, rnd).unwrap();
                assert_eq!(sig.as_bytes().as_slice(), exp_sig, "sg65 tcId={tc_id}");
                sg65 += 1;
            },
            87 => {
                let sk = MlDsa87SecretKey::from_bytes(sk_bytes).unwrap();
                let sig = sk.sign_with_context_and_rnd(msg, ctx, rnd).unwrap();
                assert_eq!(sig.as_bytes().as_slice(), exp_sig, "sg87 tcId={tc_id}");
                sg87 += 1;
            },
            other => panic!("unexpected parameterSet code {other}"),
        }
    }
    assert_eq!((sg65, sg87), (4, 4));

    // 3. SigVer vectors (all 30 external + pure: 3 positive + 12 negative per parameter set)
    let sv_count = r.u32();
    assert_eq!(sv_count, 30);
    let (mut sv65_pos, mut sv65_neg, mut sv87_pos, mut sv87_neg) = (0usize, 0usize, 0usize, 0usize);
    for _ in 0..sv_count {
        let ps = r.u8();
        let tc_id = r.u32();
        let exp_pass = r.u8() == 1;
        let pk_bytes = r.bytes();
        let msg = r.bytes();
        let ctx = r.bytes();
        let sig_bytes = r.bytes();
        match ps {
            65 => {
                let ok = match (
                    MlDsa65PublicKey::from_bytes(pk_bytes),
                    MlDsa65Signature::from_bytes(sig_bytes),
                ) {
                    (Ok(pk), Ok(sig)) => pk.verify_with_context(msg, ctx, &sig).is_ok(),
                    _ => false,
                };
                assert_eq!(ok, exp_pass, "sv65 tcId={tc_id} expected={exp_pass}");
                if exp_pass {
                    sv65_pos += 1;
                } else {
                    sv65_neg += 1;
                }
            },
            87 => {
                let ok = match (
                    MlDsa87PublicKey::from_bytes(pk_bytes),
                    MlDsa87Signature::from_bytes(sig_bytes),
                ) {
                    (Ok(pk), Ok(sig)) => pk.verify_with_context(msg, ctx, &sig).is_ok(),
                    _ => false,
                };
                assert_eq!(ok, exp_pass, "sv87 tcId={tc_id} expected={exp_pass}");
                if exp_pass {
                    sv87_pos += 1;
                } else {
                    sv87_neg += 1;
                }
            },
            other => panic!("unexpected parameterSet code {other}"),
        }
    }
    assert_eq!((sv65_pos, sv65_neg, sv87_pos, sv87_neg), (3, 12, 3, 12));
    r.assert_eof();
}
