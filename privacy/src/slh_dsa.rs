//! FIPS 205 `SLH-DSA-SHA2-192s` stateless hash-based signature wrapper
//! (defense-in-depth root/governance fallback for `CryptoSuiteId` `0x14`, Refs #372).
//!
//! Uses pure-Rust `slh-dsa = "=0.2.0"` with `zeroize` enabled. Wire lengths
//! match `shared-protocol/src/crypto/agility.rs` (`48`-byte public key,
//! `16,224`-byte signature).

use slh_dsa::{
    Sha2_192s, Signature, SigningKey, VerifyingKey,
    signature::{Keypair, Signer, Verifier},
};
use zeroize::{Zeroize, ZeroizeOnDrop};

use crate::error::{PrivacyError, PrivacyResult};

/// Canonical domain-separation prefix bound to WRFCoin `SLH-DSA-SHA2-192s` signatures.
pub const WRFCOIN_SLHDSA_CONTEXT: &[u8] = b"wrfcoin.slhdsa.v1|";

pub const SLH_DSA_SHA2_192S_PUBKEY_LEN: usize = 48;
pub const SLH_DSA_SHA2_192S_SIG_LEN: usize = 16_224;

fn framed_message(message: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(WRFCOIN_SLHDSA_CONTEXT.len() + message.len());
    out.extend_from_slice(WRFCOIN_SLHDSA_CONTEXT);
    out.extend_from_slice(message);
    out
}

/// Serialized `SLH-DSA-SHA2-192s` public key (`48` bytes).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SlhDsaSha2192sPublicKey {
    inner: VerifyingKey<Sha2_192s>,
    bytes: [u8; SLH_DSA_SHA2_192S_PUBKEY_LEN],
}

impl SlhDsaSha2192sPublicKey {
    pub fn from_bytes(raw: &[u8]) -> PrivacyResult<Self> {
        let arr: [u8; SLH_DSA_SHA2_192S_PUBKEY_LEN] = raw.try_into().map_err(|_| {
            PrivacyError::InvalidKey("SLH-DSA-SHA2-192s public key must be 48 bytes".into())
        })?;
        let inner = VerifyingKey::<Sha2_192s>::try_from(arr.as_slice())
            .map_err(|_| PrivacyError::InvalidKey("invalid SLH-DSA-SHA2-192s public key".into()))?;
        Ok(Self { inner, bytes: arr })
    }

    pub fn as_bytes(&self) -> &[u8; SLH_DSA_SHA2_192S_PUBKEY_LEN] {
        &self.bytes
    }

    pub fn verify(&self, message: &[u8], sig: &SlhDsaSha2192sSignature) -> PrivacyResult<()> {
        let framed = framed_message(message);
        self.inner
            .verify(&framed, &sig.inner)
            .map_err(|_| PrivacyError::Other("SLH-DSA-SHA2-192s verification failed".into()))
    }
}

/// Serialized `SLH-DSA-SHA2-192s` signature (`16,224` bytes).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SlhDsaSha2192sSignature {
    inner: Signature<Sha2_192s>,
    bytes: Box<[u8; SLH_DSA_SHA2_192S_SIG_LEN]>,
}

impl SlhDsaSha2192sSignature {
    pub fn from_bytes(raw: &[u8]) -> PrivacyResult<Self> {
        let boxed: Box<[u8; SLH_DSA_SHA2_192S_SIG_LEN]> = raw
            .try_into()
            .map(|arr: [u8; SLH_DSA_SHA2_192S_SIG_LEN]| Box::new(arr))
            .map_err(|_| {
                PrivacyError::Serialization(
                    "SLH-DSA-SHA2-192s signature must be 16224 bytes".into(),
                )
            })?;
        let inner = Signature::<Sha2_192s>::try_from(boxed.as_slice())
            .map_err(|_| PrivacyError::Serialization("invalid SLH-DSA-SHA2-192s signature".into()))?;
        Ok(Self { inner, bytes: boxed })
    }

    pub fn as_bytes(&self) -> &[u8; SLH_DSA_SHA2_192S_SIG_LEN] {
        &self.bytes
    }
}

/// `SLH-DSA-SHA2-192s` keypair (secret key zeroized on drop).
#[derive(ZeroizeOnDrop)]
pub struct SlhDsaSha2192sKeyPair {
    #[zeroize(skip)]
    pub public_key: SlhDsaSha2192sPublicKey,
    secret_key: SigningKey<Sha2_192s>,
}

impl SlhDsaSha2192sKeyPair {
    /// Construct deterministically from three 24-byte FIPS 205 seed components (`n = 24`).
    pub fn from_seeds(sk_seed: &[u8; 24], sk_prf: &[u8; 24], pk_seed: &[u8; 24]) -> Self {
        let sk = SigningKey::<Sha2_192s>::slh_keygen_internal(sk_seed, sk_prf, pk_seed);
        let vk_bytes = sk.verifying_key().to_bytes();
        let pk = SlhDsaSha2192sPublicKey::from_bytes(vk_bytes.as_slice())
            .expect("generated SLH-DSA-SHA2-192s public key must be 48 bytes");
        Self {
            public_key: pk,
            secret_key: sk,
        }
    }

    pub fn generate() -> Self {
        use rand_core::RngCore;
        let mut sk_seed = [0u8; 24];
        let mut sk_prf = [0u8; 24];
        let mut pk_seed = [0u8; 24];
        rand_core::OsRng.fill_bytes(&mut sk_seed);
        rand_core::OsRng.fill_bytes(&mut sk_prf);
        rand_core::OsRng.fill_bytes(&mut pk_seed);
        let kp = Self::from_seeds(&sk_seed, &sk_prf, &pk_seed);
        sk_seed.zeroize();
        sk_prf.zeroize();
        kp
    }

    pub fn sign(&self, message: &[u8]) -> PrivacyResult<SlhDsaSha2192sSignature> {
        let framed = framed_message(message);
        let sig = self.secret_key.sign(&framed);
        SlhDsaSha2192sSignature::from_bytes(sig.to_bytes().as_slice())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn slhdsa_192s_roundtrip_wire_lengths_and_tamper_reject() {
        let kp = SlhDsaSha2192sKeyPair::generate();
        assert_eq!(kp.public_key.as_bytes().len(), SLH_DSA_SHA2_192S_PUBKEY_LEN);
        let sig = kp.sign(b"wrfcoin-root-governance").unwrap();
        assert_eq!(sig.as_bytes().len(), SLH_DSA_SHA2_192S_SIG_LEN);
        // Round-trip from raw bytes.
        let pk2 = SlhDsaSha2192sPublicKey::from_bytes(kp.public_key.as_bytes()).unwrap();
        let sig2 = SlhDsaSha2192sSignature::from_bytes(sig.as_bytes()).unwrap();
        assert!(pk2.verify(b"wrfcoin-root-governance", &sig2).is_ok());
        assert!(pk2.verify(b"tampered-message", &sig2).is_err());
    }
}
