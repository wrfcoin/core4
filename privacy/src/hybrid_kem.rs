//! FIPS 203 `ML-KEM-768` portable encapsulation + domain-separated hybrid KEM
//! (`X25519 + ML-KEM-768`) key-combiner and AEAD envelope framing (Refs #372).
//!
//! Uses `libcrux-ml-kem = "=0.0.12"` with SIMD features disabled and explicit
//! `portable::*` entry points so every architecture executes the identical
//! formally verified algorithm (matching `libcrux-ml-dsa = "=0.0.12"`).

use chacha20poly1305::{
    ChaCha20Poly1305, Nonce,
    aead::{Aead, KeyInit},
};
use libcrux_ml_kem::mlkem768::{
    self, MlKem768Ciphertext, MlKem768PrivateKey, MlKem768PublicKey,
};
use rand_core::{OsRng, RngCore};
use serde::{Deserialize, Serialize};
use sha3::{Digest, Sha3_256};
use zeroize::Zeroizing;

use crate::error::{PrivacyError, PrivacyResult};

/// Domain separator binding both classical and PQ secrets and ciphertexts.
pub const HYBRID_KEM_COMBINE_DOMAIN: &[u8] = b"wrfcoin.hybrid_kem.v1|";

pub const X25519_PUBLIC_KEY_LEN: usize = 32;
pub const ML_KEM_768_KEYGEN_SEED_LEN: usize = 64;
pub const ML_KEM_768_ENCAP_RND_LEN: usize = 32;
pub const ML_KEM_768_PUBLIC_KEY_LEN: usize = 1_184;
pub const ML_KEM_768_CIPHERTEXT_LEN: usize = 1_088;
pub const ML_KEM_768_SHARED_SECRET_LEN: usize = 32;

/// Portable FIPS 203 `ML-KEM-768` keypair wrapper.
pub struct MlKem768KeyPair {
    pub public_key: MlKem768PublicKey,
    pub private_key: MlKem768PrivateKey,
}

impl MlKem768KeyPair {
    pub fn from_seed(seed: [u8; ML_KEM_768_KEYGEN_SEED_LEN]) -> Self {
        let kp = mlkem768::portable::generate_key_pair(seed);
        let (sk, pk) = kp.into_parts();
        Self {
            public_key: pk,
            private_key: sk,
        }
    }

    pub fn generate() -> Self {
        let mut seed = Zeroizing::new([0u8; ML_KEM_768_KEYGEN_SEED_LEN]);
        OsRng.fill_bytes(seed.as_mut());
        Self::from_seed(*seed)
    }

    pub fn public_key_bytes(&self) -> &[u8; ML_KEM_768_PUBLIC_KEY_LEN] {
        self.public_key.as_slice()
    }
}

/// Encapsulate a 32-byte shared secret to a validated `ML-KEM-768` public key.
pub fn mlkem768_encapsulate(
    public_key: &MlKem768PublicKey,
) -> PrivacyResult<(Vec<u8>, Zeroizing<[u8; ML_KEM_768_SHARED_SECRET_LEN]>)> {
    if !mlkem768::portable::validate_public_key(public_key) {
        return Err(PrivacyError::InvalidKey("invalid ML-KEM-768 public key".into()));
    }
    let mut rnd = Zeroizing::new([0u8; ML_KEM_768_ENCAP_RND_LEN]);
    OsRng.fill_bytes(rnd.as_mut());
    let (ct, ss) = mlkem768::portable::encapsulate(public_key, *rnd);
    Ok((ct.as_slice().to_vec(), Zeroizing::new(ss)))
}

/// Decapsulate an `ML-KEM-768` ciphertext (implicit rejection on tamper).
pub fn mlkem768_decapsulate(
    private_key: &MlKem768PrivateKey,
    ct_bytes: &[u8],
) -> PrivacyResult<Zeroizing<[u8; ML_KEM_768_SHARED_SECRET_LEN]>> {
    let ct_arr: [u8; ML_KEM_768_CIPHERTEXT_LEN] = ct_bytes.try_into().map_err(|_| {
        PrivacyError::Encryption("invalid ML-KEM-768 ciphertext length".into())
    })?;
    let ct = MlKem768Ciphertext::from(ct_arr);
    Ok(Zeroizing::new(mlkem768::portable::decapsulate(private_key, &ct)))
}

/// Rejects all-zero low-order X25519 shared secrets (RFC 7748 Section 6.1)
/// using a branchless byte fold so callers cannot silently mix a weak secret.
pub fn validate_classical_shared_secret(ss_x25519: &[u8; 32]) -> PrivacyResult<()> {
    let acc = ss_x25519.iter().fold(0u8, |a, &b| a | b);
    if acc == 0 {
        return Err(PrivacyError::Encryption(
            "rejected all-zero low-order X25519 shared secret".into(),
        ));
    }
    Ok(())
}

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
) -> PrivacyResult<Zeroizing<[u8; 32]>> {
    validate_classical_shared_secret(ss_x25519)?;
    if ct_x25519.len() != X25519_PUBLIC_KEY_LEN {
        return Err(PrivacyError::Encryption(
            "X25519 ephemeral key must be exactly 32 bytes".into(),
        ));
    }
    if ct_mlkem768.len() != ML_KEM_768_CIPHERTEXT_LEN {
        return Err(PrivacyError::Encryption(
            "ML-KEM-768 ciphertext must be exactly 1088 bytes".into(),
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
    Ok(Zeroizing::new(hasher.finalize().into()))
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
        let cipher = ChaCha20Poly1305::new_from_slice(key.as_ref())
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
        let cipher = ChaCha20Poly1305::new_from_slice(key.as_ref())
            .map_err(|e| PrivacyError::Encryption(e.to_string()))?;
        cipher
            .decrypt(Nonce::from_slice(&self.nonce), self.ciphertext.as_ref())
            .map_err(|e| PrivacyError::Encryption(e.to_string()))
    }

    /// Seal a payload using real portable FIPS 203 `ML-KEM-768` encapsulation
    /// paired with a caller-supplied classical `X25519` shared secret & ephemeral key.
    pub fn seal_with_mlkem768(
        ss_x25519: &[u8; 32],
        ct_x25519: Vec<u8>,
        recipient_mlkem_pk: &MlKem768PublicKey,
        plaintext: &[u8],
    ) -> PrivacyResult<Self> {
        let (ct_mlkem, ss_mlkem) = mlkem768_encapsulate(recipient_mlkem_pk)?;
        Self::seal(ss_x25519, &ss_mlkem, ct_x25519, ct_mlkem, plaintext)
    }

    /// Open a payload using real portable FIPS 203 `ML-KEM-768` decapsulation
    /// paired with the caller-derived classical `X25519` shared secret.
    pub fn open_with_mlkem768(
        &self,
        ss_x25519: &[u8; 32],
        recipient_mlkem_sk: &MlKem768PrivateKey,
    ) -> PrivacyResult<Vec<u8>> {
        let ss_mlkem = mlkem768_decapsulate(recipient_mlkem_sk, &self.ct_mlkem768)?;
        self.open(ss_x25519, &ss_mlkem)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn real_mlkem768_hybrid_seal_open_and_tamper_reject() {
        let kp = MlKem768KeyPair::generate();
        assert_eq!(kp.public_key_bytes().len(), ML_KEM_768_PUBLIC_KEY_LEN);
        let ss_x = [0x11u8; 32];
        let payload = b"wrfcoin-fips203-hybrid-payload";
        let env = HybridKemEnvelopeV1::seal_with_mlkem768(
            &ss_x,
            vec![0xaa; 32],
            &kp.public_key,
            payload,
        )
        .unwrap();
        assert_eq!(env.ct_mlkem768.len(), ML_KEM_768_CIPHERTEXT_LEN);
        let roundtrip_ok = match env.open_with_mlkem768(&ss_x, &kp.private_key) {
            Ok(opened) => opened.as_slice() == payload,
            Err(_) => false,
        };
        assert!(roundtrip_ok, "valid hybrid open must recover plaintext");
        // Wrong classical secret fails.
        let wrong_classical_rejected = env
            .open_with_mlkem768(&[0x99u8; 32], &kp.private_key)
            .is_err();
        assert!(wrong_classical_rejected, "wrong classical secret must fail");
        // Wrong ML-KEM private key triggers implicit rejection -> AEAD fails.
        let other_kp = MlKem768KeyPair::generate();
        let wrong_mlkem_rejected = env
            .open_with_mlkem768(&ss_x, &other_kp.private_key)
            .is_err();
        assert!(wrong_mlkem_rejected, "wrong ML-KEM private key must fail");
        // Tampered ML-KEM ciphertext fails.
        let mut tampered = env.clone();
        tampered.ct_mlkem768[0] ^= 1;
        let tampered_rejected = tampered
            .open_with_mlkem768(&ss_x, &kp.private_key)
            .is_err();
        assert!(tampered_rejected, "tampered ML-KEM ciphertext must fail");
    }
}
