//! Domain-separated hybrid KEM (`X25519 + ML-KEM-768`) key-combiner and AEAD
//! envelope framing (foundation to close Harvest-Now-Decrypt-Later in
//! `payload_encryption.rs` and internal transport, Refs #372).
//!
//! Uses only already-locked dependencies (`sha3`, `chacha20poly1305`) so the
//! wire format and combiner can be reviewed and tested before adding a FIPS 203
//! `ML-KEM-768` crate (e.g. `libcrux-ml-kem`) to `wrfcoin-privacy`.

use chacha20poly1305::{
    ChaCha20Poly1305, Nonce,
    aead::{Aead, KeyInit},
};
use rand_core::{OsRng, RngCore};
use serde::{Deserialize, Serialize};
use sha3::{Digest, Sha3_256};

use crate::error::{PrivacyError, PrivacyResult};

/// Domain separator binding both classical and PQ secrets and ciphertexts.
pub const HYBRID_KEM_COMBINE_DOMAIN: &[u8] = b"wrfcoin.hybrid_kem.v1|";

/// Combine one 32-byte classical shared secret (`X25519`) and one 32-byte PQ
/// shared secret (`ML-KEM-768`) along with both encapsulated ciphertexts.
///
/// The derived 32-byte symmetric key stays confidential if **either** component
/// remains unbroken.
pub fn hybrid_kem_combine(
    ss_x25519: &[u8; 32],
    ss_mlkem768: &[u8; 32],
    ct_x25519: &[u8],
    ct_mlkem768: &[u8],
) -> PrivacyResult<[u8; 32]> {
    if ct_x25519.is_empty() || ct_mlkem768.is_empty() {
        return Err(PrivacyError::Encryption(
            "hybrid KEM ciphertexts must be non-empty".into(),
        ));
    }
    let mut hasher = Sha3_256::new();
    hasher.update(HYBRID_KEM_COMBINE_DOMAIN);
    for part in [
        ss_x25519.as_slice(),
        ss_mlkem768.as_slice(),
        ct_x25519,
        ct_mlkem768,
    ] {
        hasher.update((part.len() as u64).to_le_bytes());
        hasher.update(part);
    }
    Ok(hasher.finalize().into())
}

/// Wire envelope for a hybrid `X25519 + ML-KEM-768` ChaCha20-Poly1305 payload.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct HybridKemEnvelopeV1 {
    pub ct_x25519: Vec<u8>,
    pub ct_mlkem768: Vec<u8>,
    pub nonce: [u8; 12],
    pub ciphertext: Vec<u8>,
}

impl HybridKemEnvelopeV1 {
    pub fn seal(
        ss_x25519: &[u8; 32],
        ss_mlkem768: &[u8; 32],
        ct_x25519: Vec<u8>,
        ct_mlkem768: Vec<u8>,
        plaintext: &[u8],
    ) -> PrivacyResult<Self> {
        let key = hybrid_kem_combine(ss_x25519, ss_mlkem768, &ct_x25519, &ct_mlkem768)?;
        let cipher = ChaCha20Poly1305::new_from_slice(&key)
            .map_err(|e| PrivacyError::Encryption(e.to_string()))?;
        let mut nonce_bytes = [0u8; 12];
        OsRng.fill_bytes(&mut nonce_bytes);
        let ciphertext = cipher
            .encrypt(Nonce::from_slice(&nonce_bytes), plaintext)
            .map_err(|e| PrivacyError::Encryption(e.to_string()))?;
        Ok(Self {
            ct_x25519,
            ct_mlkem768,
            nonce: nonce_bytes,
            ciphertext,
        })
    }

    pub fn open(
        &self,
        ss_x25519: &[u8; 32],
        ss_mlkem768: &[u8; 32],
    ) -> PrivacyResult<Vec<u8>> {
        let key = hybrid_kem_combine(ss_x25519, ss_mlkem768, &self.ct_x25519, &self.ct_mlkem768)?;
        let cipher = ChaCha20Poly1305::new_from_slice(&key)
            .map_err(|e| PrivacyError::Encryption(e.to_string()))?;
        cipher
            .decrypt(Nonce::from_slice(&self.nonce), self.ciphertext.as_ref())
            .map_err(|e| PrivacyError::Encryption(e.to_string()))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn seal_open_roundtrip_and_binds_both_secrets() {
        let ss_x = [0x11u8; 32];
        let ss_m = [0x22u8; 32];
        let env = HybridKemEnvelopeV1::seal(
            &ss_x,
            &ss_m,
            vec![0xaa; 32],
            vec![0xbb; 1088],
            b"wrfcoin-pq-payload",
        )
        .unwrap();
        assert_eq!(env.open(&ss_x, &ss_m).unwrap(), b"wrfcoin-pq-payload");
        // Tampering either secret fails AEAD decryption.
        assert!(env.open(&[0x99u8; 32], &ss_m).is_err());
        assert!(env.open(&ss_x, &[0x99u8; 32]).is_err());
        // Tampering ciphertext metadata also fails AEAD decryption.
        let mut tampered = env.clone();
        tampered.ct_mlkem768[0] ^= 1;
        assert!(tampered.open(&ss_x, &ss_m).is_err());
    }
}
