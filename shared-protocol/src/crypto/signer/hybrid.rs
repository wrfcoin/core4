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

use std::io::Read;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use anyhow::{Context, Result, bail};
use serde::{Deserialize, Serialize};
use sha3::{Digest, Sha3_256};
use wrfcoin_privacy::ml_dsa::{
    ML_DSA_SEED_LEN, PQ_SEED_AEAD_CIPHERTEXT_LEN, PQ_SEED_AEAD_NONCE_LEN, seal_pq_seed_aead,
    unseal_pq_seed_aead,
};
use zeroize::{Zeroize, Zeroizing};

use super::BlockSigner;
use crate::crypto::agility::{
    CryptoSuiteId, MlDsa65KeyPair, MlDsa65PublicKey, MlDsa65SecretKey, MlDsa65Signature,
    MlDsa87KeyPair, MlDsa87PublicKey, MlDsa87SecretKey, MlDsa87Signature, TaggedPublicKey,
    TaggedSignature, WRFCOIN_MLDSA_CONTEXT,
};
use crate::security::key_file::open_owner_only_key_file;

/// Envelope format version for hardware-sealed post-quantum ML-DSA seeds.
pub const SEALED_PQ_ENVELOPE_VERSION: u32 = 1;

/// Maximum serialized byte size of a [`SealedPqSeedEnvelope`] file on disk.
pub const MAX_SEALED_ENVELOPE_BYTES: usize = 16 * 1024;

/// Salt length bound into each sealed envelope's KEK derivation and AAD (32 bytes).
pub const SEALED_ENVELOPE_SALT_LEN: usize = 32;

/// Sealer kind string for [`YubiKeyHsmKekUnsealer`].
pub const SEALER_KIND_YUBIKEY_ED25519_KEK_V1: &str = "yubikey_ed25519_kek_v1";

/// Sealer kind string for [`Tpm2SealedKekUnsealer`].
pub const SEALER_KIND_TPM2_SEALED_KEK_V1: &str = "tpm2_sealed_kek_v1";

/// Domain separator for the 32-byte deterministic Ed25519 KEK challenge signed
/// by a YubiKey / PKCS#11 hardware token.
pub const YUBIKEY_PQ_KEK_CHALLENGE_DOMAIN: &[u8] = b"wrfcoin.pq_seed_kek_challenge.v1";

/// Domain separator for hashing the YubiKey's deterministic Ed25519 signature
/// into a 32-byte ChaCha20-Poly1305 key-encryption key.
pub const YUBIKEY_PQ_KEK_DERIVE_DOMAIN: &[u8] = b"wrfcoin.pq_seed_kek_derive.v1";

/// Domain separator for hashing a TPM 2.0 unsealed secret + per-envelope salt
/// into a 32-byte ChaCha20-Poly1305 key-encryption key.
pub const TPM2_PQ_KEK_DERIVE_DOMAIN: &[u8] = b"wrfcoin.tpm2_pq_kek_derive.v1";

/// Domain separator for AEAD associated data authenticated over envelope metadata.
const SEALED_PQ_ENVELOPE_AAD_DOMAIN: &[u8] = b"wrfcoin.sealed_pq_envelope_aad.v1";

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

    pub fn pq_provenance(&self) -> &str {
        self.pq.provenance()
    }

    pub fn classical_provenance(&self) -> &super::SignerProvenance {
        self.classical.provenance()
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

    /// Construct a [`HybridCompositeSigner`] by unsealing a hardware-encrypted
    /// [`SealedPqEnvelope`] through `unsealer`. Plaintext PQ seed material
    /// never touches disk and is zeroized immediately after keypair expansion.
    pub fn from_sealed_envelope(
        classical: Arc<dyn BlockSigner>,
        envelope: &SealedPqEnvelope,
        unsealer: &dyn PqKeyUnsealer,
    ) -> Result<Self> {
        let pq = envelope.unseal_pq_signer(unsealer)?;
        Self::new(classical, pq)
    }

    /// Convenience constructor for hosts (such as WSL2 / Windows workstations
    /// without `/dev/tpmrm0`) that bind the sealed PQ seed directly to the
    /// operator's physical YubiKey / PKCS#11 Ed25519 [`BlockSigner`].
    pub fn from_sealed_envelope_with_yubikey(
        classical: Arc<dyn BlockSigner>,
        envelope: &SealedPqEnvelope,
    ) -> Result<Self> {
        let unsealer = YubiKeyHsmKekUnsealer::new(Arc::clone(&classical));
        Self::from_sealed_envelope(classical, envelope, &unsealer)
    }

    /// Load a [`SealedPqEnvelope`] from an owner-only (`0600` / user-only DACL,
    /// non-symlink) file and unseal it into a ready [`HybridCompositeSigner`].
    pub fn from_sealed_envelope_file(
        classical: Arc<dyn BlockSigner>,
        path: &Path,
        unsealer: &dyn PqKeyUnsealer,
    ) -> Result<Self> {
        let envelope = SealedPqEnvelope::read_owner_only(path)?;
        Self::from_sealed_envelope(classical, &envelope, unsealer)
    }
}

/// Hardware or external key-unsealing backend for [`SealedPqEnvelope`].
///
/// Implementations derive a 32-byte ChaCha20-Poly1305 key-encryption key (KEK)
/// from hardware that never exports its underlying root secret (for example a
/// YubiKey 5 PIV Ed25519 slot via [`YubiKeyHsmKekUnsealer`] or a bare-metal
/// Linux TPM 2.0 persistent sealed object via [`Tpm2SealedKekUnsealer`]).
pub trait PqKeyUnsealer: Send + Sync {
    /// Derive the 32-byte KEK for `envelope`, returning a zeroizing buffer.
    fn derive_kek(&self, envelope: &SealedPqEnvelope) -> Result<Zeroizing<[u8; 32]>>;

    /// Non-secret provenance label recorded on the unsealed [`PqSigner`].
    fn provenance(&self) -> &str;
}

/// On-disk AEAD-encrypted container for a 32-byte FIPS 204 ML-DSA-65 or
/// ML-DSA-87 seed.
///
/// Keeps raw post-quantum seed material out of plain files: stealing this JSON
/// file yields only ChaCha20-Poly1305 ciphertext authenticated over all metadata
/// fields (`version`, `suite`, `pq_public_key_hex`, `sealer_kind`,
/// `sealer_binding`, `salt_hex`). Unsealing requires physical access to the
/// bound hardware token (`YubiKeyHsmKekUnsealer` or `Tpm2SealedKekUnsealer`)
/// and verifies that the regenerated public key matches `pq_public_key_hex`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SealedPqEnvelope {
    pub version: u32,
    /// `"ml_dsa_65"` or `"ml_dsa_87"`.
    pub suite: String,
    /// Expected raw FIPS 204 public key hex (`1,952` B or `2,592` B), verified
    /// after unsealing so a mismatched KEK or corrupted binding fails closed.
    pub pq_public_key_hex: String,
    /// Unsealer scheme identifier (e.g. [`SEALER_KIND_YUBIKEY_ED25519_KEK_V1`]
    /// or [`SEALER_KIND_TPM2_SEALED_KEK_V1`]).
    pub sealer_kind: String,
    /// Non-secret hardware identity bound into AAD (e.g. YubiKey Ed25519 public
    /// key hex or TPM 2.0 persistent handle `0x81000001`).
    pub sealer_binding: String,
    /// 32-byte random salt (64 hex chars) bound into KEK derivation and AAD.
    pub salt_hex: String,
    /// 12-byte random ChaCha20-Poly1305 nonce (24 hex chars).
    pub nonce_hex: String,
    /// 48-byte ChaCha20-Poly1305 ciphertext (`32`-byte payload + `16`-byte tag, 96 hex chars).
    pub ciphertext_hex: String,
}

fn push_lp(out: &mut Vec<u8>, bytes: &[u8]) {
    out.extend_from_slice(&(bytes.len() as u64).to_le_bytes());
    out.extend_from_slice(bytes);
}

impl SealedPqEnvelope {
    /// Parse `self.suite` into [`CryptoSuiteId::MlDsa65`] or [`CryptoSuiteId::MlDsa87`].
    pub fn pq_suite(&self) -> Result<CryptoSuiteId> {
        match self.suite.as_str() {
            "ml_dsa_65" => Ok(CryptoSuiteId::MlDsa65),
            "ml_dsa_87" => Ok(CryptoSuiteId::MlDsa87),
            other => bail!("unsupported sealed PQ envelope suite: {other}"),
        }
    }

    /// Decode and validate the 32-byte salt.
    pub fn salt_bytes(&self) -> Result<[u8; SEALED_ENVELOPE_SALT_LEN]> {
        let raw = hex::decode(self.salt_hex.trim()).context("invalid sealed envelope salt hex")?;
        let arr: [u8; SEALED_ENVELOPE_SALT_LEN] = raw
            .try_into()
            .map_err(|_| anyhow::anyhow!("sealed envelope salt must be 32 bytes"))?;
        Ok(arr)
    }

    /// Canonical length-prefixed AEAD associated data covering all public
    /// envelope metadata so any tampering fails Poly1305 authentication.
    pub fn canonical_aad(&self) -> Result<Vec<u8>> {
        if self.version != SEALED_PQ_ENVELOPE_VERSION {
            bail!(
                "unsupported sealed PQ envelope version {} (expected {})",
                self.version,
                SEALED_PQ_ENVELOPE_VERSION
            );
        }
        let _ = self.pq_suite()?;
        let salt = self.salt_bytes()?;
        let pk_bytes = hex::decode(self.pq_public_key_hex.trim())
            .context("invalid sealed envelope pq_public_key_hex")?;
        let mut aad = Vec::with_capacity(256 + pk_bytes.len());
        push_lp(&mut aad, SEALED_PQ_ENVELOPE_AAD_DOMAIN);
        push_lp(&mut aad, &self.version.to_le_bytes());
        push_lp(&mut aad, self.suite.as_bytes());
        push_lp(&mut aad, &pk_bytes);
        push_lp(&mut aad, self.sealer_kind.as_bytes());
        push_lp(&mut aad, self.sealer_binding.as_bytes());
        push_lp(&mut aad, &salt);
        Ok(aad)
    }

    /// Seal a 32-byte ML-DSA-65 seed under `unsealer`.
    pub fn seal_mldsa65(
        seed: &[u8; ML_DSA_SEED_LEN],
        unsealer: &dyn PqKeyUnsealer,
        sealer_kind: impl Into<String>,
        sealer_binding: impl Into<String>,
    ) -> Result<Self> {
        let kp = MlDsa65KeyPair::from_seed(*seed);
        Self::seal_inner(
            "ml_dsa_65",
            kp.public_key.as_bytes(),
            seed,
            unsealer,
            sealer_kind.into(),
            sealer_binding.into(),
        )
    }

    /// Seal a 32-byte ML-DSA-87 seed under `unsealer`.
    pub fn seal_mldsa87(
        seed: &[u8; ML_DSA_SEED_LEN],
        unsealer: &dyn PqKeyUnsealer,
        sealer_kind: impl Into<String>,
        sealer_binding: impl Into<String>,
    ) -> Result<Self> {
        let kp = MlDsa87KeyPair::from_seed(*seed);
        Self::seal_inner(
            "ml_dsa_87",
            kp.public_key.as_bytes(),
            seed,
            unsealer,
            sealer_kind.into(),
            sealer_binding.into(),
        )
    }

    fn seal_inner(
        suite: &str,
        pq_public_key_bytes: &[u8],
        seed: &[u8; ML_DSA_SEED_LEN],
        unsealer: &dyn PqKeyUnsealer,
        sealer_kind: String,
        sealer_binding: String,
    ) -> Result<Self> {
        let mut salt = [0u8; SEALED_ENVELOPE_SALT_LEN];
        let mut nonce = [0u8; PQ_SEED_AEAD_NONCE_LEN];
        // determinism-ok: local envelope sealing randomness on signer host only; never called during consensus verification or replay.
        rand::RngCore::fill_bytes(&mut rand::rngs::OsRng, &mut salt);
        // determinism-ok: local envelope AEAD nonce generation on signer host only; never called during consensus verification or replay.
        rand::RngCore::fill_bytes(&mut rand::rngs::OsRng, &mut nonce);

        let mut env = Self {
            version: SEALED_PQ_ENVELOPE_VERSION,
            suite: suite.to_string(),
            pq_public_key_hex: hex::encode(pq_public_key_bytes),
            sealer_kind,
            sealer_binding,
            salt_hex: hex::encode(salt),
            nonce_hex: hex::encode(nonce),
            ciphertext_hex: String::new(),
        };
        let aad = env.canonical_aad()?;
        let kek = unsealer.derive_kek(&env)?;
        let ct = seal_pq_seed_aead(&kek, &nonce, &aad, seed)
            .map_err(|e| anyhow::anyhow!("failed to AEAD-seal PQ envelope: {e}"))?;
        env.ciphertext_hex = hex::encode(ct);
        Ok(env)
    }

    /// Decrypt, authenticate, and public-key-verify the sealed 32-byte ML-DSA
    /// key material into a [`Zeroizing`] buffer.
    pub fn unseal_material(&self, unsealer: &dyn PqKeyUnsealer) -> Result<Zeroizing<[u8; ML_DSA_SEED_LEN]>> {
        let suite = self.pq_suite()?;
        let aad = self.canonical_aad()?;
        let nonce_raw =
            hex::decode(self.nonce_hex.trim()).context("invalid sealed envelope nonce hex")?;
        let nonce: [u8; PQ_SEED_AEAD_NONCE_LEN] = nonce_raw
            .try_into()
            .map_err(|_| anyhow::anyhow!("sealed envelope nonce must be 12 bytes"))?;
        let ct_raw = hex::decode(self.ciphertext_hex.trim())
            .context("invalid sealed envelope ciphertext hex")?;
        let ct: [u8; PQ_SEED_AEAD_CIPHERTEXT_LEN] = ct_raw
            .try_into()
            .map_err(|_| anyhow::anyhow!("sealed envelope ciphertext must be 48 bytes"))?;

        let kek = unsealer.derive_kek(self)?;
        let material = unseal_pq_seed_aead(&kek, &nonce, &aad, &ct)
            .map_err(|e| anyhow::anyhow!("failed to unseal PQ envelope: {e}"))?;

        let expected_pk = hex::decode(self.pq_public_key_hex.trim())
            .context("invalid sealed envelope pq_public_key_hex")?;
        match suite {
            CryptoSuiteId::MlDsa65 => {
                let kp = MlDsa65KeyPair::from_seed(*material);
                if kp.public_key.as_bytes().as_slice() != expected_pk.as_slice() {
                    bail!("unsealed ML-DSA-65 material does not match envelope pq_public_key_hex");
                }
            },
            CryptoSuiteId::MlDsa87 => {
                let kp = MlDsa87KeyPair::from_seed(*material);
                if kp.public_key.as_bytes().as_slice() != expected_pk.as_slice() {
                    bail!("unsealed ML-DSA-87 material does not match envelope pq_public_key_hex");
                }
            },
            other => bail!("unsupported sealed PQ envelope suite: {other:?}"),
        }
        Ok(material)
    }

    /// Unseal into a ready [`PqSigner`] (`SoftwareMlDsa65Signer` or
    /// `SoftwareMlDsa87Signer`) tagged with `unsealer.provenance()`.
    pub fn unseal_pq_signer(&self, unsealer: &dyn PqKeyUnsealer) -> Result<Arc<dyn PqSigner>> {
        let suite = self.pq_suite()?;
        let material = self.unseal_material(unsealer)?;
        let prov = format!("{}:{}", unsealer.provenance(), self.suite);
        match suite {
            CryptoSuiteId::MlDsa65 => Ok(Arc::new(SoftwareMlDsa65Signer::from_seed(*material, prov))),
            CryptoSuiteId::MlDsa87 => Ok(Arc::new(SoftwareMlDsa87Signer::from_seed(*material, prov))),
            other => bail!("unsupported sealed PQ envelope suite: {other:?}"),
        }
    }

    /// Write this sealed envelope to `path` with owner-only permissions (`0600`
    /// on Unix at file creation time so it is never group/world-readable).
    pub fn write_owner_only(&self, path: &Path) -> Result<()> {
        use std::io::Write;
        let json = serde_json::to_vec_pretty(self).context("serialize sealed PQ envelope")?;
        #[cfg(unix)]
        let mut file = {
            use std::os::unix::fs::OpenOptionsExt;
            std::fs::OpenOptions::new()
                .write(true)
                .create(true)
                .truncate(true)
                .mode(0o600)
                .open(path)
                .with_context(|| format!("open sealed PQ envelope for write: {}", path.display()))?
        };
        #[cfg(not(unix))]
        let mut file = std::fs::OpenOptions::new()
            .write(true)
            .create(true)
            .truncate(true)
            .open(path)
            .with_context(|| format!("open sealed PQ envelope for write: {}", path.display()))?;
        file.write_all(&json)
            .with_context(|| format!("write sealed PQ envelope: {}", path.display()))?;
        file.sync_all()
            .with_context(|| format!("sync sealed PQ envelope: {}", path.display()))?;
        Ok(())
    }

    /// Load a [`SealedPqSeedEnvelope`] using [`open_owner_only_key_file`]
    /// (rejects symlinks, non-regular files, Unix modes looser than `0600`,
    /// Windows foreign-account DACLs, and files exceeding [`MAX_SEALED_ENVELOPE_BYTES`]).
    pub fn read_owner_only(path: &Path) -> Result<Self> {
        let file = open_owner_only_key_file(path)
            .map_err(|e| anyhow::anyhow!("sealed PQ envelope permission check failed: {e}"))?;
        let mut buf = Vec::new();
        file.take((MAX_SEALED_ENVELOPE_BYTES + 1) as u64)
            .read_to_end(&mut buf)
            .with_context(|| format!("read sealed PQ envelope: {}", path.display()))?;
        if buf.len() > MAX_SEALED_ENVELOPE_BYTES {
            bail!(
                "sealed PQ envelope exceeds maximum size ({MAX_SEALED_ENVELOPE_BYTES} bytes)"
            );
        }
        let env: Self = serde_json::from_slice(&buf).context("parse sealed PQ envelope JSON")?;
        let _ = env.canonical_aad()?;
        Ok(env)
    }
}

/// Hardware-bound KEK unsealer backed by the operator's existing classical
/// YubiKey 5 / PKCS#11 Ed25519 [`BlockSigner`].
///
/// Works on workstations where Linux `/dev/tpmrm0` is unavailable (e.g. WSL2)
/// as well as bare-metal Linux/macOS/Windows hosts: derives the 32-byte AEAD
/// key-encryption key by asking the hardware token to sign a fixed 32-byte
/// SHA3-256 domain-separated challenge (which fits inside YubiKey PIV 9A's
/// input limit and produces a deterministic RFC 8032 Ed25519 signature without
/// ever exporting the hardware private key).
pub struct YubiKeyHsmKekUnsealer {
    classical: Arc<dyn BlockSigner>,
    provenance: String,
}

impl std::fmt::Debug for YubiKeyHsmKekUnsealer {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("YubiKeyHsmKekUnsealer")
            .field("classical_pubkey", &self.classical.public_key().to_hex())
            .field("provenance", &self.provenance)
            .finish()
    }
}

impl YubiKeyHsmKekUnsealer {
    pub fn new(classical: Arc<dyn BlockSigner>) -> Self {
        let provenance = format!("yubikey-sealed({})", classical.provenance());
        Self {
            classical,
            provenance,
        }
    }

    /// Binding string written to `SealedPqSeedEnvelope::sealer_binding`.
    pub fn binding_id(&self) -> String {
        self.classical.public_key().to_hex()
    }

    /// Build the 32-byte SHA3-256 KEK challenge signed by the YubiKey.
    pub fn challenge_digest(envelope: &SealedPqEnvelope) -> Result<[u8; 32]> {
        let salt = envelope.salt_bytes()?;
        let pk_bytes = hex::decode(envelope.pq_public_key_hex.trim())
            .context("invalid pq_public_key_hex in challenge")?;
        let mut hasher = Sha3_256::new();
        hasher.update(YUBIKEY_PQ_KEK_CHALLENGE_DOMAIN);
        hasher.update(envelope.suite.as_bytes());
        hasher.update(&(pk_bytes.len() as u64).to_le_bytes());
        hasher.update(&pk_bytes);
        hasher.update(salt);
        Ok(hasher.finalize().into())
    }
}

impl PqKeyUnsealer for YubiKeyHsmKekUnsealer {
    fn derive_kek(&self, envelope: &SealedPqEnvelope) -> Result<Zeroizing<[u8; 32]>> {
        if envelope.sealer_kind != SEALER_KIND_YUBIKEY_ED25519_KEK_V1 {
            bail!(
                "YubiKeyHsmKekUnsealer expects sealer_kind {}, got {}",
                SEALER_KIND_YUBIKEY_ED25519_KEK_V1,
                envelope.sealer_kind
            );
        }
        let expected_binding = self.binding_id();
        if envelope.sealer_binding != expected_binding {
            bail!(
                "sealed PQ envelope is bound to YubiKey {} but connected signer is {}",
                envelope.sealer_binding,
                expected_binding
            );
        }
        let salt = envelope.salt_bytes()?;
        let challenge = Self::challenge_digest(envelope)?;
        let sig = self.classical.sign(&challenge)?;
        let mut sig_bytes = sig.as_bytes();
        let mut hasher = Sha3_256::new();
        hasher.update(YUBIKEY_PQ_KEK_DERIVE_DOMAIN);
        hasher.update(sig_bytes);
        hasher.update(salt);
        sig_bytes.zeroize();
        let digest: [u8; 32] = hasher.finalize().into();
        Ok(Zeroizing::new(digest))
    }

    fn provenance(&self) -> &str {
        &self.provenance
    }
}

/// Whether this host exposes a Linux TPM 2.0 resource manager device
/// (`/dev/tpmrm0`). Returns `false` on non-Linux hosts and WSL2 without TPM
/// passthrough.
pub fn host_has_tpm2_device() -> bool {
    #[cfg(target_os = "linux")]
    {
        Path::new("/dev/tpmrm0").exists()
    }
    #[cfg(not(target_os = "linux"))]
    {
        false
    }
}

/// Validate a TPM 2.0 persistent handle string (`0x81[0-9a-fA-F]{6}` — strictly
/// hexadecimal, zero shell metacharacters).
pub fn is_valid_tpm2_persistent_handle(handle: &str) -> bool {
    let Some(rest) = handle.strip_prefix("0x81").or_else(|| handle.strip_prefix("0X81")) else {
        return false;
    };
    rest.len() == 6 && rest.bytes().all(|b| b.is_ascii_hexdigit())
}

/// Bare-metal Linux TPM 2.0 unsealer invoking `tpm2_unseal` directly (no shell)
/// against a validated persistent handle (`0x81xxxxxx`) on `/dev/tpmrm0`.
pub struct Tpm2SealedKekUnsealer {
    persistent_handle: String,
    provenance: String,
}

impl std::fmt::Debug for Tpm2SealedKekUnsealer {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Tpm2SealedKekUnsealer")
            .field("persistent_handle", &self.persistent_handle)
            .finish()
    }
}

impl Tpm2SealedKekUnsealer {
    pub fn new(persistent_handle: impl Into<String>) -> Result<Self> {
        let handle = persistent_handle.into();
        if !is_valid_tpm2_persistent_handle(&handle) {
            bail!(
                "invalid TPM 2.0 persistent handle '{handle}' (expected 0x81 followed by 6 hex digits)"
            );
        }
        let provenance = format!("tpm2-sealed({handle})");
        Ok(Self {
            persistent_handle: handle,
            provenance,
        })
    }

    pub fn persistent_handle(&self) -> &str {
        &self.persistent_handle
    }
}

impl PqKeyUnsealer for Tpm2SealedKekUnsealer {
    fn derive_kek(&self, envelope: &SealedPqEnvelope) -> Result<Zeroizing<[u8; 32]>> {
        if envelope.sealer_kind != SEALER_KIND_TPM2_SEALED_KEK_V1 {
            bail!(
                "Tpm2SealedKekUnsealer expects sealer_kind {}, got {}",
                SEALER_KIND_TPM2_SEALED_KEK_V1,
                envelope.sealer_kind
            );
        }
        if envelope.sealer_binding != self.persistent_handle {
            bail!(
                "sealed PQ envelope is bound to TPM handle {} but configured handle is {}",
                envelope.sealer_binding,
                self.persistent_handle
            );
        }
        if !host_has_tpm2_device() {
            bail!("TPM 2.0 device /dev/tpmrm0 is not available on this host");
        }
        let salt = envelope.salt_bytes()?;
        let output = std::process::Command::new("tpm2_unseal")
            .arg("-c")
            .arg(&self.persistent_handle)
            .env("TPM2TOOLS_TCTI", "device:/dev/tpmrm0")
            .output()
            .context("failed to execute tpm2_unseal")?;
        if !output.status.success() {
            bail!("tpm2_unseal failed with exit status {}", output.status);
        }
        let mut raw_secret = output.stdout;
        if raw_secret.len() < 32 {
            raw_secret.zeroize();
            bail!("tpm2_unseal returned fewer than 32 secret bytes");
        }
        let mut hasher = Sha3_256::new();
        hasher.update(TPM2_PQ_KEK_DERIVE_DOMAIN);
        hasher.update(&raw_secret);
        hasher.update(salt);
        raw_secret.zeroize();
        let digest: [u8; 32] = hasher.finalize().into();
        Ok(Zeroizing::new(digest))
    }

    fn provenance(&self) -> &str {
        &self.provenance
    }
}

/// Canonical unsealer mode selector for [`HybridStartupConfig`].
pub const UNSEALER_MODE_YUBIKEY: &str = "yubikey";
pub const UNSEALER_MODE_TPM2: &str = "tpm2";

/// Startup configuration for pairing a classical [`BlockSigner`] with an
/// owner-only hardware-sealed post-quantum ML-DSA envelope (Stage 2E).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct HybridStartupConfig {
    pub envelope_path: PathBuf,
    pub unsealer_mode: String,
    pub tpm2_handle: Option<String>,
}

/// Fail-closed loader pairing `classical` with the hardware-sealed ML-DSA
/// envelope described by `cfg`.
///
/// Refuses symlinks, permissions looser than `0600`, unknown unsealer modes,
/// missing/invalid TPM handles, tampered AEAD envelopes, or hardware binding
/// mismatches. Never silently falls back to classical-only signing.
pub fn load_hybrid_composite_signer(
    classical: Arc<dyn BlockSigner>,
    cfg: &HybridStartupConfig,
) -> Result<Arc<HybridCompositeSigner>> {
    let mode = cfg.unsealer_mode.trim().to_ascii_lowercase();
    let composite = match mode.as_str() {
        UNSEALER_MODE_YUBIKEY => {
            let unsealer = YubiKeyHsmKekUnsealer::new(classical.clone());
            HybridCompositeSigner::from_sealed_envelope_file(
                classical,
                &cfg.envelope_path,
                &unsealer,
            )?
        },
        UNSEALER_MODE_TPM2 => {
            let handle = cfg
                .tpm2_handle
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .ok_or_else(|| {
                    anyhow::anyhow!(
                        "{} is required when {}={}",
                        super::env_vars::PRODUCER_PQ_TPM2_HANDLE,
                        super::env_vars::PRODUCER_PQ_UNSEALER,
                        UNSEALER_MODE_TPM2,
                    )
                })?;
            let unsealer = Tpm2SealedKekUnsealer::new(handle)?;
            HybridCompositeSigner::from_sealed_envelope_file(
                classical,
                &cfg.envelope_path,
                &unsealer,
            )?
        },
        other => {
            bail!(
                "unsupported {} value '{}' (expected '{}' or '{}')",
                super::env_vars::PRODUCER_PQ_UNSEALER,
                other,
                UNSEALER_MODE_YUBIKEY,
                UNSEALER_MODE_TPM2,
            );
        },
    };
    Ok(Arc::new(composite))
}

/// Resolve the optional producer [`HybridCompositeSigner`] from the canonical
/// `WRFCOIN_PQ_*` environment variables (Stage 2E).
///
/// - When `WRFCOIN_PQ_SEALED_ENVELOPE` is unset or empty, returns `Ok(None)`
///   so classical nodes experience zero behavior change.
/// - When `WRFCOIN_PQ_SEALED_ENVELOPE` is set, loads & unseals fail-closed:
///   any error MUST abort producer startup rather than silently downgrading.
pub fn load_producer_hybrid_signer_from_env(
    classical: Arc<dyn BlockSigner>,
) -> Result<Option<Arc<HybridCompositeSigner>>> {
    // determinism-ok: startup credential/config read, never enters consensus verification or replay.
    let raw_path = std::env::var(super::env_vars::PRODUCER_PQ_SEALED_ENVELOPE).ok();
    let Some(path_str) = raw_path.as_deref().map(str::trim).filter(|s| !s.is_empty()) else {
        return Ok(None);
    };
    // determinism-ok: startup credential/config read, never enters consensus verification or replay.
    let unsealer_mode = std::env::var(super::env_vars::PRODUCER_PQ_UNSEALER)
        .ok()
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| UNSEALER_MODE_YUBIKEY.to_string());
    // determinism-ok: startup credential/config read, never enters consensus verification or replay.
    let tpm2_handle = std::env::var(super::env_vars::PRODUCER_PQ_TPM2_HANDLE)
        .ok()
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty());

    let cfg = HybridStartupConfig {
        envelope_path: PathBuf::from(path_str),
        unsealer_mode,
        tpm2_handle,
    };
    load_hybrid_composite_signer(classical, &cfg).map(Some)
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

    #[test]
    fn yubikey_sealed_envelope_roundtrips_mldsa65_and_mldsa87_and_rejects_tamper() {
        let yk_a = Arc::new(StaticEdSigner {
            sk: PrivateKey::from_bytes(&[0x61; 32]).unwrap(),
            prov: SignerProvenance::EnvKey {
                var_name: "TEST_YK_A".into(),
            },
            fail: false,
        });
        let yk_b = Arc::new(StaticEdSigner {
            sk: PrivateKey::from_bytes(&[0x62; 32]).unwrap(),
            prov: SignerProvenance::EnvKey {
                var_name: "TEST_YK_B".into(),
            },
            fail: false,
        });
        let unsealer_a = YubiKeyHsmKekUnsealer::new(yk_a.clone());
        let unsealer_b = YubiKeyHsmKekUnsealer::new(yk_b.clone());

        let seed65 = [0xA1; 32];
        let env65 = SealedPqEnvelope::seal_mldsa65(
            &seed65,
            &unsealer_a,
            SEALER_KIND_YUBIKEY_ED25519_KEK_V1,
            unsealer_a.binding_id(),
        )
        .expect("seal mldsa65");
        let comp65 = HybridCompositeSigner::from_sealed_envelope_with_yubikey(yk_a.clone(), &env65)
            .expect("unseal mldsa65 with bound yubikey");
        let msg = tagged_signing_preimage_v3(
            "888",
            "testnet",
            &[0x88; 32],
            "wrfcoin.bft_vote.v3",
            CryptoSuiteId::HybridEd25519MlDsa65,
            b"sealed-roundtrip",
        );
        let sig65 = comp65.sign_tagged(&msg).expect("sign hybrid65");
        assert_eq!(
            comp65
                .tagged_public_key()
                .verify_consensus_with_policy(&msg, &sig65, true),
            Ok(())
        );

        // ML-DSA-87 conservative governance envelope also round-trips cleanly.
        let seed87 = [0xB2; 32];
        let env87 = SealedPqEnvelope::seal_mldsa87(
            &seed87,
            &unsealer_a,
            SEALER_KIND_YUBIKEY_ED25519_KEK_V1,
            unsealer_a.binding_id(),
        )
        .expect("seal mldsa87");
        let comp87 = HybridCompositeSigner::from_sealed_envelope_with_yubikey(yk_a.clone(), &env87)
            .expect("unseal mldsa87");
        assert_eq!(comp87.suite(), CryptoSuiteId::HybridEd25519MlDsa87);

        // Wrong YubiKey is refused both by binding check AND by Poly1305 AEAD.
        assert!(env65.unseal_material(&unsealer_b).is_err());
        let mut rebound = env65.clone();
        rebound.sealer_binding = unsealer_b.binding_id();
        assert!(rebound.unseal_material(&unsealer_b).is_err());

        // Tampering 1 bit in ciphertext or salt fails Poly1305 authentication.
        let mut bad_ct = env65.clone();
        let mut ct_bytes = hex::decode(&bad_ct.ciphertext_hex).unwrap();
        ct_bytes[5] ^= 0x01;
        bad_ct.ciphertext_hex = hex::encode(ct_bytes);
        assert!(bad_ct.unseal_material(&unsealer_a).is_err());

        let mut bad_salt = env65.clone();
        let mut salt_bytes = hex::decode(&bad_salt.salt_hex).unwrap();
        salt_bytes[0] ^= 0x80;
        bad_salt.salt_hex = hex::encode(salt_bytes);
        assert!(bad_salt.unseal_material(&unsealer_a).is_err());
    }

    #[test]
    fn sealed_envelope_file_enforces_owner_only_permissions_and_rejects_symlinks() {
        let dir = std::env::temp_dir().join(format!(
            "wrfcoin-sealed-pq-test-{}",
            uuid::Uuid::new_v4()
        ));
        std::fs::create_dir_all(&dir).expect("create temp test dir");
        let yk = Arc::new(StaticEdSigner {
            sk: PrivateKey::from_bytes(&[0x71; 32]).unwrap(),
            prov: SignerProvenance::EnvKey {
                var_name: "TEST_YK_FILE".into(),
            },
            fail: false,
        });
        let unsealer = YubiKeyHsmKekUnsealer::new(yk.clone());
        let env = SealedPqEnvelope::seal_mldsa65(
            &[0xC3; 32],
            &unsealer,
            SEALER_KIND_YUBIKEY_ED25519_KEK_V1,
            unsealer.binding_id(),
        )
        .expect("seal");

        let path = dir.join("pq_envelope.sealed.json");
        env.write_owner_only(&path).expect("write 0600");
        let loaded = HybridCompositeSigner::from_sealed_envelope_file(yk.clone(), &path, &unsealer)
            .expect("read 0600 envelope");
        assert_eq!(loaded.suite(), CryptoSuiteId::HybridEd25519MlDsa65);

        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let link_path = dir.join("pq_envelope.link.json");
            std::os::unix::fs::symlink(&path, &link_path).expect("symlink");
            assert!(SealedPqEnvelope::read_owner_only(&link_path).is_err());

            std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o644)).unwrap();
            assert!(SealedPqEnvelope::read_owner_only(&path).is_err());
        }
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn tpm2_handle_validation_rejects_non_persistent_and_shell_metacharacters() {
        assert!(is_valid_tpm2_persistent_handle("0x81000001"));
        assert!(is_valid_tpm2_persistent_handle("0x81ABCDEF"));
        assert!(!is_valid_tpm2_persistent_handle("0x80000001"));
        assert!(!is_valid_tpm2_persistent_handle("0x81000001; id"));
        assert!(!is_valid_tpm2_persistent_handle("0x8100"));
        assert!(Tpm2SealedKekUnsealer::new("0x81000001").is_ok());
        assert!(Tpm2SealedKekUnsealer::new("$(whoami)").is_err());
    }

    #[test]
    fn startup_loader_unseals_yubikey_envelope_and_fails_closed_on_misconfiguration() {
        let dir = std::env::temp_dir().join(format!(
            "wrfcoin-hybrid-startup-{}",
            uuid::Uuid::new_v4()
        ));
        std::fs::create_dir_all(&dir).expect("mkdir");

        let yk: Arc<dyn BlockSigner> = Arc::new(StaticEdSigner {
            sk: PrivateKey::from_bytes(&[0x31; 32]).unwrap(),
            prov: SignerProvenance::EnvKey {
                var_name: "TEST_YUBIKEY_PRIMARY".into(),
            },
            fail: false,
        });
        let wrong_yk: Arc<dyn BlockSigner> = Arc::new(StaticEdSigner {
            sk: PrivateKey::from_bytes(&[0x32; 32]).unwrap(),
            prov: SignerProvenance::EnvKey {
                var_name: "TEST_YUBIKEY_OTHER".into(),
            },
            fail: false,
        });
        let unsealer = YubiKeyHsmKekUnsealer::new(yk.clone());
        let env = SealedPqEnvelope::seal_mldsa65(
            &[0x66; 32],
            &unsealer,
            SEALER_KIND_YUBIKEY_ED25519_KEK_V1,
            unsealer.binding_id(),
        )
        .expect("seal");
        let path = dir.join("producer.pq.sealed.json");
        env.write_owner_only(&path).expect("write 0600");

        // Happy path: yubikey mode unseals & signs hybrid 0x10.
        let cfg = HybridStartupConfig {
            envelope_path: path.clone(),
            unsealer_mode: UNSEALER_MODE_YUBIKEY.into(),
            tpm2_handle: None,
        };
        let hybrid = load_hybrid_composite_signer(yk.clone(), &cfg).expect("load hybrid");
        assert_eq!(hybrid.suite(), CryptoSuiteId::HybridEd25519MlDsa65);
        let sig = hybrid.sign_tagged(b"stage2e-startup-check").expect("sign");
        hybrid
            .tagged_public_key()
            .verify_consensus_with_policy(b"stage2e-startup-check", &sig, true)
            .expect("verify");

        // Wrong YubiKey MUST fail closed.
        assert!(load_hybrid_composite_signer(wrong_yk, &cfg).is_err());

        // Unknown unsealer mode MUST fail closed.
        let bad_mode = HybridStartupConfig {
            envelope_path: path.clone(),
            unsealer_mode: "plaintext".into(),
            tpm2_handle: None,
        };
        assert!(load_hybrid_composite_signer(yk.clone(), &bad_mode).is_err());

        // TPM2 mode without handle MUST fail closed.
        let missing_handle = HybridStartupConfig {
            envelope_path: path.clone(),
            unsealer_mode: UNSEALER_MODE_TPM2.into(),
            tpm2_handle: None,
        };
        assert!(load_hybrid_composite_signer(yk, &missing_handle).is_err());

        let _ = std::fs::remove_dir_all(&dir);
    }
}
