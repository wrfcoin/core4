//! Hybrid classical + post-quantum composite block/governance signer (Stage 2A).
//!
//! Pairs an existing classical [`BlockSigner`] (such as a YubiKey-backed
//! `Pkcs11Signer` wrapped in `FailClosedRemoteSigner`) with a post-quantum
//! [`PqSigner`] (ML-DSA-65 for everyday producers/oracles, ML-DSA-87 for
//! conservative governance/root keys).
//!
//! # Fail-closed guarantee
//!
//! [`HybridCompositeSigner`] never falls back to classical-only signing: if
//! either the classical hardware token or the PQ signer fails, signing returns
//! an error. A forged hybrid signature therefore requires breaking or stealing
//! **both** the physical YubiKey and the paired ML-DSA key.

use std::sync::Arc;

use anyhow::{Result, bail};

use super::BlockSigner;
use crate::crypto::agility::{
    CryptoSuiteId, MlDsa65KeyPair, MlDsa65PublicKey, MlDsa65SecretKey, MlDsa65Signature,
    MlDsa87KeyPair, MlDsa87PublicKey, MlDsa87SecretKey, MlDsa87Signature, TaggedPublicKey,
    TaggedSignature, WRFCOIN_MLDSA_CONTEXT,
};

/// Post-quantum signing half paired with a classical [`BlockSigner`] inside
/// [`HybridCompositeSigner`].
///
/// Separate from [`BlockSigner`] so hardware-sealed keys (TPM 2.0, secondary
/// HSM / PKCS#11 v3.2 `CKM_ML_DSA`) and software test/ceremony signers can
/// plug into the same fail-closed composite path.
pub trait PqSigner: Send + Sync {
    /// Post-quantum primitive suite (`MlDsa65` or `MlDsa87`).
    fn pq_suite(&self) -> CryptoSuiteId;

    /// Raw public key bytes for the PQ half (`1,952` B for ML-DSA-65, `2,592` B for ML-DSA-87).
    fn pq_public_key_bytes(&self) -> Vec<u8>;

    /// Sign `message` under FIPS 204 `context` (typically [`WRFCOIN_MLDSA_CONTEXT`]).
    fn sign_pq(&self, message: &[u8], context: &[u8]) -> Result<Vec<u8>>;

    /// Human-readable, non-secret provenance label for audit logs (for example
    /// `"tpm2-sealed-mldsa65"` or `"software-mldsa65(ceremony-test)"`).
    fn provenance(&self) -> &str;
}

/// In-memory portable FIPS 204 ML-DSA-65 signer (zeroized on drop).
pub struct SoftwareMlDsa65Signer {
    public_key: MlDsa65PublicKey,
    secret_key: MlDsa65SecretKey,
    provenance: String,
}

impl std::fmt::Debug for SoftwareMlDsa65Signer {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("SoftwareMlDsa65Signer")
            .field("public_key", &self.public_key)
            .field("provenance", &self.provenance)
            .finish_non_exhaustive()
    }
}

impl SoftwareMlDsa65Signer {
    pub fn from_keypair(kp: MlDsa65KeyPair, provenance: impl Into<String>) -> Self {
        Self {
            public_key: kp.public_key,
            secret_key: kp.secret_key,
            provenance: provenance.into(),
        }
    }

    pub fn from_seed(seed: [u8; 32], provenance: impl Into<String>) -> Self {
        Self::from_keypair(MlDsa65KeyPair::from_seed(seed), provenance)
    }

    pub fn public_key(&self) -> &MlDsa65PublicKey {
        &self.public_key
    }
}

impl PqSigner for SoftwareMlDsa65Signer {
    fn pq_suite(&self) -> CryptoSuiteId {
        CryptoSuiteId::MlDsa65
    }

    fn pq_public_key_bytes(&self) -> Vec<u8> {
        self.public_key.as_bytes().to_vec()
    }

    fn sign_pq(&self, message: &[u8], context: &[u8]) -> Result<Vec<u8>> {
        let mut rnd = [0u8; 32];
        // determinism-ok: FIPS 204 hedged signing randomness on the local signer side only; never called during consensus verification or replay.
        rand::RngCore::fill_bytes(&mut rand::rngs::OsRng, &mut rnd);
        let sig = self
            .secret_key
            .sign_with_context_and_rnd(message, context, rnd)?;
        Ok(sig.as_bytes().to_vec())
    }

    fn provenance(&self) -> &str {
        &self.provenance
    }
}

/// In-memory portable FIPS 204 ML-DSA-87 signer (zeroized on drop).
pub struct SoftwareMlDsa87Signer {
    public_key: MlDsa87PublicKey,
    secret_key: MlDsa87SecretKey,
    provenance: String,
}

impl std::fmt::Debug for SoftwareMlDsa87Signer {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("SoftwareMlDsa87Signer")
            .field("public_key", &self.public_key)
            .field("provenance", &self.provenance)
            .finish_non_exhaustive()
    }
}

impl SoftwareMlDsa87Signer {
    pub fn from_keypair(kp: MlDsa87KeyPair, provenance: impl Into<String>) -> Self {
        Self {
            public_key: kp.public_key,
            secret_key: kp.secret_key,
            provenance: provenance.into(),
        }
    }

    pub fn from_seed(seed: [u8; 32], provenance: impl Into<String>) -> Self {
        Self::from_keypair(MlDsa87KeyPair::from_seed(seed), provenance)
    }

    pub fn public_key(&self) -> &MlDsa87PublicKey {
        &self.public_key
    }
}

impl PqSigner for SoftwareMlDsa87Signer {
    fn pq_suite(&self) -> CryptoSuiteId {
        CryptoSuiteId::MlDsa87
    }

    fn pq_public_key_bytes(&self) -> Vec<u8> {
        self.public_key.as_bytes().to_vec()
    }

    fn sign_pq(&self, message: &[u8], context: &[u8]) -> Result<Vec<u8>> {
        let mut rnd = [0u8; 32];
        // determinism-ok: FIPS 204 hedged signing randomness on the local signer side only; never called during consensus verification or replay.
        rand::RngCore::fill_bytes(&mut rand::rngs::OsRng, &mut rnd);
        let sig = self
            .secret_key
            .sign_with_context_and_rnd(message, context, rnd)?;
        Ok(sig.as_bytes().to_vec())
    }

    fn provenance(&self) -> &str {
        &self.provenance
    }
}

/// Fail-closed composite signer pairing a classical Ed25519 [`BlockSigner`]
/// with a post-quantum [`PqSigner`] (`HybridEd25519MlDsa65` or
/// `HybridEd25519MlDsa87`).
pub struct HybridCompositeSigner {
    classical: Arc<dyn BlockSigner>,
    pq: Arc<dyn PqSigner>,
    suite: CryptoSuiteId,
    tagged_public_key: TaggedPublicKey,
}

impl std::fmt::Debug for HybridCompositeSigner {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("HybridCompositeSigner")
            .field("suite", &self.suite)
            .field("classical_provenance", &self.classical.provenance())
            .field("pq_provenance", &self.pq.provenance())
            .field("key_id", &self.tagged_public_key.key_id().to_hex())
            .finish()
    }
}

impl HybridCompositeSigner {
    /// Pair a classical Ed25519 [`BlockSigner`] and an ML-DSA-65 or ML-DSA-87
    /// [`PqSigner`], validating the combined public key eagerly.
    pub fn new(classical: Arc<dyn BlockSigner>, pq: Arc<dyn PqSigner>) -> Result<Self> {
        let ed_pk = classical.public_key();
        let pq_raw = pq.pq_public_key_bytes();
        let (suite, tagged_public_key) = match pq.pq_suite() {
            CryptoSuiteId::MlDsa65 => {
                let pq_pk = MlDsa65PublicKey::from_bytes(&pq_raw)?;
                (
                    CryptoSuiteId::HybridEd25519MlDsa65,
                    TaggedPublicKey::from_hybrid_ed25519_mldsa65(&ed_pk, &pq_pk),
                )
            },
            CryptoSuiteId::MlDsa87 => {
                let pq_pk = MlDsa87PublicKey::from_bytes(&pq_raw)?;
                (
                    CryptoSuiteId::HybridEd25519MlDsa87,
                    TaggedPublicKey::from_hybrid_ed25519_mldsa87(&ed_pk, &pq_pk),
                )
            },
            other => {
                bail!("HybridCompositeSigner supports MlDsa65 or MlDsa87 PQ halves, got {other:?}")
            },
        };
        Ok(Self {
            classical,
            pq,
            suite,
            tagged_public_key,
        })
    }

    pub const fn suite(&self) -> CryptoSuiteId {
        self.suite
    }

    pub fn tagged_public_key(&self) -> &TaggedPublicKey {
        &self.tagged_public_key
    }

    /// Sign `message` with BOTH the classical Ed25519 signer and the PQ signer
    /// (under [`WRFCOIN_MLDSA_CONTEXT`]). Fails closed if either half errors.
    pub fn sign_tagged(&self, message: &[u8]) -> Result<TaggedSignature> {
        let ed_sig = self.classical.sign(message)?;
        let pq_raw = self.pq.sign_pq(message, WRFCOIN_MLDSA_CONTEXT)?;
        match self.suite {
            CryptoSuiteId::HybridEd25519MlDsa65 => {
                let pq_sig = MlDsa65Signature::from_bytes(&pq_raw)?;
                Ok(TaggedSignature::from_hybrid_ed25519_mldsa65(&ed_sig, &pq_sig))
            },
            CryptoSuiteId::HybridEd25519MlDsa87 => {
                let pq_sig = MlDsa87Signature::from_bytes(&pq_raw)?;
                Ok(TaggedSignature::from_hybrid_ed25519_mldsa87(&ed_sig, &pq_sig))
            },
            other => bail!("unsupported hybrid composite suite {other:?}"),
        }
    }

    /// Height-enforced composite signing: delegates the classical half through
    /// [`BlockSigner::sign_at_height`] (so attached rotation plans are enforced)
    /// and pairs it with the PQ half. Fails closed if either half errors.
    pub fn sign_tagged_at_height(&self, message: &[u8], height: u64) -> Result<TaggedSignature> {
        let ed_sig = self.classical.sign_at_height(message, height)?;
        let pq_raw = self.pq.sign_pq(message, WRFCOIN_MLDSA_CONTEXT)?;
        match self.suite {
            CryptoSuiteId::HybridEd25519MlDsa65 => {
                let pq_sig = MlDsa65Signature::from_bytes(&pq_raw)?;
                Ok(TaggedSignature::from_hybrid_ed25519_mldsa65(&ed_sig, &pq_sig))
            },
            CryptoSuiteId::HybridEd25519MlDsa87 => {
                let pq_sig = MlDsa87Signature::from_bytes(&pq_raw)?;
                Ok(TaggedSignature::from_hybrid_ed25519_mldsa87(&ed_sig, &pq_sig))
            },
            other => bail!("unsupported hybrid composite suite {other:?}"),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::crypto::agility::{AgilityError, tagged_signing_preimage_v3};
    use crate::crypto::signature::{PrivateKey, PublicKey, Signature};
    use crate::crypto::signer::SignerProvenance;

    struct StaticEdSigner {
        sk: PrivateKey,
        prov: SignerProvenance,
        fail: bool,
    }

    impl std::fmt::Debug for StaticEdSigner {
        fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
            f.debug_struct("StaticEdSigner")
                .field("prov", &self.prov)
                .field("fail", &self.fail)
                .finish_non_exhaustive()
        }
    }

    impl BlockSigner for StaticEdSigner {
        fn sign(&self, payload: &[u8]) -> Result<Signature> {
            if self.fail {
                bail!("simulated YubiKey disconnect");
            }
            Ok(self.sk.sign(payload))
        }
        fn public_key(&self) -> PublicKey {
            PublicKey::from_private_key(&self.sk)
        }
        fn provenance(&self) -> &SignerProvenance {
            &self.prov
        }
    }

    struct FailingPqSigner {
        pk: MlDsa65PublicKey,
    }

    impl PqSigner for FailingPqSigner {
        fn pq_suite(&self) -> CryptoSuiteId {
            CryptoSuiteId::MlDsa65
        }
        fn pq_public_key_bytes(&self) -> Vec<u8> {
            self.pk.as_bytes().to_vec()
        }
        fn sign_pq(&self, _message: &[u8], _context: &[u8]) -> Result<Vec<u8>> {
            bail!("simulated TPM2 sealed key unavailable");
        }
        fn provenance(&self) -> &str {
            "failing-tpm2-test"
        }
    }

    #[test]
    fn hybrid_composite_signs_and_verifies_for_mldsa65_and_mldsa87() {
        let ed = Arc::new(StaticEdSigner {
            sk: PrivateKey::from_bytes(&[0x11; 32]).unwrap(),
            prov: SignerProvenance::EnvKey {
                var_name: "TEST_CLASSICAL_SIGNER".into(),
            },
            fail: false,
        });
        let pq65 = Arc::new(SoftwareMlDsa65Signer::from_seed([0x22; 32], "test-mldsa65"));
        let comp65 = HybridCompositeSigner::new(ed.clone(), pq65).unwrap();
        assert_eq!(comp65.suite(), CryptoSuiteId::HybridEd25519MlDsa65);

        let preimage65 = tagged_signing_preimage_v3(
            "888",
            "testnet",
            &[0xAA; 32],
            "wrfcoin.bft_finality_vote.v3",
            comp65.suite(),
            b"vote-body",
        );
        let sig65 = comp65.sign_tagged(&preimage65).unwrap();
        // Inactive policy fails closed.
        assert_eq!(
            comp65
                .tagged_public_key()
                .verify_consensus_with_policy(&preimage65, &sig65, false),
            Err(AgilityError::SuiteNotActiveYet(
                CryptoSuiteId::HybridEd25519MlDsa65
            ))
        );
        // Active policy passes strict dual-verify.
        assert_eq!(
            comp65
                .tagged_public_key()
                .verify_consensus_with_policy(&preimage65, &sig65, true),
            Ok(())
        );

        // ML-DSA-87 conservative governance composite.
        let pq87 = Arc::new(SoftwareMlDsa87Signer::from_seed([0x33; 32], "test-mldsa87"));
        let comp87 = HybridCompositeSigner::new(ed, pq87).unwrap();
        assert_eq!(comp87.suite(), CryptoSuiteId::HybridEd25519MlDsa87);
        let preimage87 = tagged_signing_preimage_v3(
            "888",
            "testnet",
            &[0xAA; 32],
            "wrfcoin.schedule_extension.v3",
            comp87.suite(),
            b"gov-body",
        );
        let sig87 = comp87.sign_tagged(&preimage87).unwrap();
        assert_eq!(
            comp87
                .tagged_public_key()
                .verify_consensus_with_policy(&preimage87, &sig87, true),
            Ok(())
        );
    }

    #[test]
    fn hybrid_composite_fails_closed_if_either_half_is_unavailable() {
        let ed_ok = Arc::new(StaticEdSigner {
            sk: PrivateKey::from_bytes(&[0x44; 32]).unwrap(),
            prov: SignerProvenance::EnvKey {
                var_name: "TEST_CLASSICAL_OK".into(),
            },
            fail: false,
        });
        let ed_fail = Arc::new(StaticEdSigner {
            sk: PrivateKey::from_bytes(&[0x44; 32]).unwrap(),
            prov: SignerProvenance::EnvKey {
                var_name: "TEST_CLASSICAL_FAIL".into(),
            },
            fail: true,
        });
        let pq_ok = Arc::new(SoftwareMlDsa65Signer::from_seed([0x55; 32], "test-pq-ok"));
        let pq_fail = Arc::new(FailingPqSigner {
            pk: pq_ok.public_key().clone(),
        });

        let c1 = HybridCompositeSigner::new(ed_fail, pq_ok).unwrap();
        assert!(c1.sign_tagged(b"msg").is_err());

        let c2 = HybridCompositeSigner::new(ed_ok, pq_fail).unwrap();
        assert!(c2.sign_tagged(b"msg").is_err());
    }
}
