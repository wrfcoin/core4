//! Indexed stealth outputs (schema v2, S1 of `docs/decisions/stealth-indexed-output-schema-3413.md`).
//!
//! The legacy derivation in [`crate::stealth_addresses`] hashes `compress(rA)`
//! with no domain tag and no output index, so two outputs to one recipient
//! that share `R` get the same one-time key, and the payment-id pad is the
//! spend-offset bytes. This module is the replacement, additive and uncalled
//! by consensus; the legacy functions are unchanged.
//!
//! - `s_i = wide(SHA3-512("wrfcoin-stealth-v2/scalar" || u32le(32) || compress(rA) || u32le(i)))`
//! - `P_i = s_i G + B`, and the recipient's spend key for it is `x_i = s_i + b`
//! - pad  = `SHA3-256("wrfcoin-stealth-v2/payment-id" || same framed input)[0..8]`
//!
//! `A`, `B`, `R` and `P` must be canonical and not the identity.

use crate::error::{PrivacyError, PrivacyResult};
use curve25519_dalek::{
    constants::RISTRETTO_BASEPOINT_TABLE,
    ristretto::{CompressedRistretto, RistrettoPoint},
    scalar::Scalar,
};
use rand_core::{OsRng, RngCore};
use serde::{Deserialize, Serialize};
use sha3::{Digest, Sha3_256, Sha3_512};

const SCALAR_TAG: &[u8] = b"wrfcoin-stealth-v2/scalar";
const PAYMENT_ID_TAG: &[u8] = b"wrfcoin-stealth-v2/payment-id";

/// One indexed stealth output as it would sit on chain.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct IndexedStealthOutput {
    /// Position of the output in the transaction.
    pub output_index: u32,
    /// Sender's ephemeral public key `R = rG` (shared by every output of a tx).
    pub transaction_key: [u8; 32],
    /// One-time public key `P_i = s_i G + B`.
    pub one_time_public_key: [u8; 32],
    /// Optional 8-byte payment id, XOR-padded from its own domain.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub payment_id: Option<[u8; 8]>,
}

fn point(bytes: &[u8; 32], what: &str) -> PrivacyResult<RistrettoPoint> {
    if *bytes == [0u8; 32] {
        return Err(PrivacyError::InvalidKey(format!("{what} is the identity")));
    }
    // Ristretto decompression accepts only the canonical encoding.
    CompressedRistretto(*bytes)
        .decompress()
        .ok_or_else(|| PrivacyError::InvalidKey(format!("{what} is not a canonical point")))
}

fn framed(tag: &[u8], shared: &RistrettoPoint, output_index: u32) -> Vec<u8> {
    let shared = shared.compress();
    let mut input = Vec::with_capacity(tag.len() + 40);
    input.extend_from_slice(tag);
    input.extend_from_slice(&32u32.to_le_bytes());
    input.extend_from_slice(shared.as_bytes());
    input.extend_from_slice(&output_index.to_le_bytes());
    input
}

fn output_scalar(shared: &RistrettoPoint, output_index: u32) -> Scalar {
    let digest: [u8; 64] = Sha3_512::digest(framed(SCALAR_TAG, shared, output_index)).into();
    Scalar::from_bytes_mod_order_wide(&digest)
}

fn payment_id_pad(shared: &RistrettoPoint, output_index: u32) -> [u8; 8] {
    let digest = Sha3_256::digest(framed(PAYMENT_ID_TAG, shared, output_index));
    let mut pad = [0u8; 8];
    pad.copy_from_slice(&digest[..8]);
    pad
}

fn xor8(a: [u8; 8], b: [u8; 8]) -> [u8; 8] {
    let mut out = a;
    for (o, p) in out.iter_mut().zip(b) {
        *o ^= p;
    }
    out
}

/// A fresh ephemeral secret `r` (non-zero).
pub fn new_ephemeral_secret() -> [u8; 32] {
    loop {
        let mut wide = [0u8; 64];
        OsRng.fill_bytes(&mut wide);
        let r = Scalar::from_bytes_mod_order_wide(&wide);
        if r != Scalar::ZERO {
            return r.to_bytes();
        }
    }
}

impl IndexedStealthOutput {
    /// Sender side: derive output `output_index` for recipient `(B, A)` with
    /// the transaction's ephemeral secret `r` (one `r` per transaction).
    pub fn derive(
        public_spend_key: &[u8; 32],
        public_view_key: &[u8; 32],
        ephemeral_secret: &[u8; 32],
        output_index: u32,
        payment_id: Option<[u8; 8]>,
    ) -> PrivacyResult<Self> {
        let b = point(public_spend_key, "public spend key B")?;
        let a = point(public_view_key, "public view key A")?;
        let r = Option::<Scalar>::from(Scalar::from_canonical_bytes(*ephemeral_secret))
            .filter(|r| *r != Scalar::ZERO)
            .ok_or_else(|| PrivacyError::InvalidKey("ephemeral secret must be canonical and non-zero".into()))?;
        let shared = r * a;
        let s = output_scalar(&shared, output_index);
        let one_time = (&s * RISTRETTO_BASEPOINT_TABLE + b).compress().to_bytes();
        point(&one_time, "one-time key P")?;
        Ok(Self {
            output_index,
            transaction_key: (&r * RISTRETTO_BASEPOINT_TABLE).compress().to_bytes(),
            one_time_public_key: one_time,
            payment_id: payment_id.map(|id| xor8(id, payment_id_pad(&shared, output_index))),
        })
    }

    fn shared_for_recipient(&self, private_view_key: &[u8; 32]) -> PrivacyResult<RistrettoPoint> {
        let r = point(&self.transaction_key, "transaction key R")?;
        point(&self.one_time_public_key, "one-time key P")?;
        Ok(Scalar::from_bytes_mod_order(*private_view_key) * r)
    }

    /// Recipient side: is this output ours? (`P_i == s_i G + B` with `s_i` from `aR`.)
    pub fn is_for_recipient(&self, private_view_key: &[u8; 32], public_spend_key: &[u8; 32]) -> PrivacyResult<bool> {
        let b = point(public_spend_key, "public spend key B")?;
        let s = output_scalar(&self.shared_for_recipient(private_view_key)?, self.output_index);
        Ok((&s * RISTRETTO_BASEPOINT_TABLE + b).compress().to_bytes() == self.one_time_public_key)
    }

    /// Recipient side: the one-time private key `x_i = s_i + b`.
    pub fn recover_private_key(&self, private_view_key: &[u8; 32], private_spend_key: &[u8; 32]) -> PrivacyResult<[u8; 32]> {
        let s = output_scalar(&self.shared_for_recipient(private_view_key)?, self.output_index);
        Ok((s + Scalar::from_bytes_mod_order(*private_spend_key)).to_bytes())
    }

    /// Recipient side: the payment id, if any.
    pub fn decrypt_payment_id(&self, private_view_key: &[u8; 32]) -> PrivacyResult<Option<[u8; 8]>> {
        let Some(encrypted) = self.payment_id else { return Ok(None) };
        let pad = payment_id_pad(&self.shared_for_recipient(private_view_key)?, self.output_index);
        Ok(Some(xor8(encrypted, pad)))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn keypair() -> ([u8; 32], [u8; 32]) {
        let x = Scalar::from_bytes_mod_order(new_ephemeral_secret());
        (x.to_bytes(), (&x * RISTRETTO_BASEPOINT_TABLE).compress().to_bytes())
    }

    #[test]
    fn indexed_stealth_two_outputs_same_r_yield_distinct_keys_3413() {
        let (_, b) = keypair();
        let (_, a) = keypair();
        let r = new_ephemeral_secret();
        let o0 = IndexedStealthOutput::derive(&b, &a, &r, 0, None).unwrap();
        let o1 = IndexedStealthOutput::derive(&b, &a, &r, 1, None).unwrap();
        assert_eq!(o0.transaction_key, o1.transaction_key, "one R per transaction");
        assert_ne!(o0.one_time_public_key, o1.one_time_public_key);
    }

    #[test]
    fn indexed_stealth_recipient_recovers_each_output_key_3413() {
        let (b_sk, b) = keypair();
        let (a_sk, a) = keypair();
        let r = new_ephemeral_secret();
        let mut images = std::collections::BTreeSet::new();
        for i in 0..4u32 {
            let out = IndexedStealthOutput::derive(&b, &a, &r, i, Some([i as u8; 8])).unwrap();
            assert!(out.is_for_recipient(&a_sk, &b).unwrap()); // secret-leak-ok: test-only fixed key
            let x = out.recover_private_key(&a_sk, &b_sk).unwrap();
            let p = (&Scalar::from_bytes_mod_order(x) * RISTRETTO_BASEPOINT_TABLE).compress().to_bytes();
            assert_eq!(p, out.one_time_public_key, "x_i G == P_i");
            assert_eq!(out.decrypt_payment_id(&a_sk).unwrap(), Some([i as u8; 8])); // secret-leak-ok: test-only fixed key
            images.insert(crate::ring_signatures::KeyImage::generate(&x).unwrap().to_bytes());
            let (other, _) = keypair();
            assert!(!out.is_for_recipient(&other, &b).unwrap());
        }
        assert_eq!(images.len(), 4, "each output spends with its own key image");
    }

    #[test]
    fn indexed_stealth_payment_id_pad_independent_of_scalar_3413() {
        let (_, b) = keypair();
        let (a_sk, a) = keypair();
        let r = new_ephemeral_secret();
        let out = IndexedStealthOutput::derive(&b, &a, &r, 0, Some([0u8; 8])).unwrap();
        let shared = Scalar::from_bytes_mod_order(a_sk) * CompressedRistretto(out.transaction_key).decompress().unwrap();
        let pad = out.payment_id.unwrap(); // id 0 => ciphertext == pad
        assert_ne!(pad[..], output_scalar(&shared, 0).to_bytes()[..8]);
        let legacy: [u8; 32] = Sha3_256::digest(shared.compress().as_bytes()).into();
        assert_ne!(pad[..], legacy[..8], "not the legacy pad either");
    }

    #[test]
    fn indexed_stealth_rejects_identity_a_b_r_p_3413() {
        let (_, b) = keypair();
        let (a_sk, a) = keypair();
        let r = new_ephemeral_secret();
        let zero = [0u8; 32];
        assert!(IndexedStealthOutput::derive(&zero, &a, &r, 0, None).is_err(), "B");
        assert!(IndexedStealthOutput::derive(&b, &zero, &r, 0, None).is_err(), "A");
        assert!(IndexedStealthOutput::derive(&b, &a, &zero, 0, None).is_err(), "r = 0");
        let mut out = IndexedStealthOutput::derive(&b, &a, &r, 0, None).unwrap();
        out.transaction_key = zero;
        assert!(out.is_for_recipient(&a_sk, &b).is_err(), "R"); // secret-leak-ok: test-only fixed key
        let mut out = IndexedStealthOutput::derive(&b, &a, &r, 0, None).unwrap();
        out.one_time_public_key = zero;
        assert!(out.is_for_recipient(&a_sk, &b).is_err(), "P"); // secret-leak-ok: test-only fixed key
        // Non-canonical encoding (all 0xff is not a valid Ristretto encoding).
        assert!(IndexedStealthOutput::derive(&[0xff; 32], &a, &r, 0, None).is_err());
    }
}
